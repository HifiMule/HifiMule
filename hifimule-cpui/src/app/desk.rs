//! The device chosen: what the daemon says of it, and its basket.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::receive::malformed;
use super::{HifiMule, Message};
use crate::client::RpcError;
use crate::daemon::Daemon;
use crate::shell::log::ui_log;
use crate::state::basket::BasketItem;
use crate::state::capacity::{Capacity, Size, Storage};
use crate::state::devices::{Devices, Folders, Pipeline, Place};
use crate::state::estimate::{Estimate, Estimates};
use crate::state::keeper::{Keeper, Rescue, Saved};
use crate::state::snapshots::Into;
use crate::text::describe_error;

/// Between two looks at the devices.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// After a failure to read a basket or to measure it.
const BASKET_AGAIN: Duration = Duration::from_secs(2);
const MEASURE_AGAIN: Duration = Duration::from_secs(30);
/// How long closing the window waits for the last save.
const LAST_SAVE: Duration = Duration::from_secs(2);

/// What waits for the basket to be saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Going {
    To(Place),
    /// The device in the setup dialog.
    Setup,
    Sync,
    /// Something saved goes into the basket of this device.
    Export(String, Into),
}

/// What a request that changes the device was for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wrote {
    Place(Place),
    Pipeline,
    AutoSync,
}

#[derive(Default)]
pub struct Desk {
    pub devices: Devices,
    pub storage: Option<Storage>,
    pub folders: Option<Folders>,
    /// All of the selection, as well as it is known.
    pub size: Size,
    pub capacity: Option<Capacity>,
    /// Every file is to be copied again by the next sync.
    pub force: bool,
    /// The path of a device whose folders moved: the next sync cleans up.
    pub relocated: Option<String>,
    pub folders_open: bool,
    keeper: Keeper,
    estimates: Estimates,
    /// The last estimate, and the terms it holds on: of use while the next one is awaited.
    measured: Option<(String, Estimate)>,
    /// The terms now.
    terms: String,
    /// The size that preparing a sync found out, for one state of the selection.
    prepared: Option<(String, Size)>,
    /// Stands for all that the size depends on.
    key: String,
    /// The basket of this device is being read.
    reading: Option<String>,
    going: Option<Going>,
    /// The basket is being made from something saved: nothing else changes it.
    pub(super) exporting: bool,
    /// What was chosen here, while the basket is read again after a conflict.
    rescue: Option<Rescue>,
    /// Requests under way that change what the daemon says.
    pub(super) writes: usize,
    save_timed: bool,
    /// Counts what makes earlier looks at the devices outdated.
    turn: Arc<AtomicU64>,
    /// What a server can fill from is being looked up, to set it.
    pub configuring: bool,
    look: Option<Sender<()>>,
    copies: Option<Sender<Value>>,
    writer: Option<JoinHandle<()>>,
}

impl Desk {
    /// Whether the basket of the device is still to come.
    pub fn is_loading(&self) -> bool {
        self.reading.is_some()
    }

    /// Whether the device has everything that was chosen.
    pub fn is_settled(&self) -> bool {
        self.keeper.is_settled()
    }

    pub fn is_going(&self) -> bool {
        matches!(self.going, Some(Going::To(_)))
    }

    /// What waits to go into the basket stays out of it.
    pub(super) fn stop_export(&mut self) {
        let waits = |going: &mut Going| matches!(going, Going::Export(..));
        if self.going.take_if(waits).is_some() {
            self.exporting = false;
        }
    }

    pub fn is_exporting(&self) -> bool {
        self.exporting
    }

    /// Stands for the present selection and all that its size depends on.
    pub(super) fn key(&self) -> &str {
        &self.key
    }

    /// Whether there is a basket to put something into.
    pub fn is_open(&self) -> bool {
        self.keeper.device().is_some()
    }

    pub fn item_size(&self, item: &BasketItem, server: Option<&str>) -> Size {
        self.last_estimate()
            .and_then(|estimate| estimate.of(item, server))
            .unwrap_or_else(|| Size::planned([item], self.kbps()))
    }

    /// What was measured last, if each item would still be measured the same.
    fn last_estimate(&self) -> Option<&Estimate> {
        let (terms, estimate) = self.measured.as_ref()?;
        (*terms == self.terms).then_some(estimate)
    }

    pub fn kbps(&self) -> Option<u64> {
        self.devices.current.as_ref()?.kbps
    }

    /// What auto-fill will add from a server: its limit, or what is left.
    pub fn fill_size(&self, pipeline: &Pipeline) -> u64 {
        let room = self.capacity.map_or(0, |capacity| capacity.room());
        match pipeline.max_bytes {
            Some(max) if self.capacity.is_some() => max.min(room),
            Some(max) => max,
            None => room,
        }
    }

    /// The pipelines that fill the device, by server.
    pub fn fills(&self) -> BTreeMap<&str, &Pipeline> {
        let pipelines = self.devices.pipelines.iter();
        let pipelines = pipelines.filter(|(_, pipeline)| pipeline.enabled);
        pipelines
            .map(|(server, pipeline)| (&**server, pipeline))
            .collect()
    }

    pub(super) fn prepared(&mut self, size: Option<Size>) {
        self.prepared = size.map(|size| (self.key.clone(), size));
    }

    /// What to ask to have the selection measured, if there is a device for it.
    pub(super) fn estimate_params(&self, items: &[BasketItem]) -> Option<Value> {
        let device = self.keeper.device()?;
        let current = self.devices.current.as_ref();
        Some(json!({
            "targetDeviceId": device,
            "basketItems": items,
            "force": self.force,
            "expectedProfileId": current.and_then(|device| device.transcoding_profile_id.as_ref()),
            "expectedProfileRevision": current.map(|device| &device.profile_revision),
        }))
    }

    /// Outdates what was looked up before now, and looks again.
    pub(super) fn refresh(&self) {
        self.turn.fetch_add(1, Ordering::SeqCst);
        if let Some(look) = &self.look {
            let _ = look.send(());
        }
    }
}

/// Reads the basket of the device chosen, and what was kept of it here.
pub(super) fn read_basket(daemon: &dyn Daemon) -> Result<(Value, Option<Value>), RpcError> {
    let answer = daemon.call("manifest_get_basket", json!({}))?;
    Ok((answer, daemon.kept_basket()))
}

/// Lets a request through only while this device is the one the daemon has chosen. The daemon
/// chooses one that is plugged in by itself, and requests without a device's name go to that.
#[derive(Clone)]
pub(super) struct Only {
    device: Option<String>,
    refusal: String,
}

impl Only {
    pub(super) fn check(&self, daemon: &dyn Daemon) -> Result<(), RpcError> {
        let state = daemon.call("get_daemon_state", json!({ "includeManifest": false }))?;
        let chosen = state["currentDevice"]["device_id"].as_str();
        if chosen.is_some() && chosen == self.device.as_deref() {
            Ok(())
        } else {
            Err(malformed(self.refusal.clone()))
        }
    }

    pub(super) fn call(
        &self,
        daemon: &dyn Daemon,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError> {
        self.check(daemon)?;
        daemon.call(method, params)
    }
}

fn look(daemon: &dyn Daemon) -> Result<Devices, RpcError> {
    let state = daemon.call("get_daemon_state", json!({ "includeManifest": false }))?;
    Devices::read(&state).map_err(malformed)
}

/// The room on the device and its folders. A device that cannot tell has none.
fn facts(daemon: &dyn Daemon) -> Result<(Option<Storage>, Option<Folders>), RpcError> {
    let storage = daemon.call("device_get_storage_info", json!({}))?;
    let folders = daemon.call("device_list_root_folders", json!({}))?;
    let storage = serde_json::from_value(storage).map_err(|e| malformed(e.to_string()))?;
    let folders = serde_json::from_value(folders).map_err(|e| malformed(e.to_string()))?;
    Ok((storage, folders))
}

impl HifiMule {
    pub fn desk(&self) -> &Desk {
        &self.desk
    }

    pub(super) fn only(&self, device: Option<String>) -> Only {
        Only {
            device,
            refusal: self.text.get("basket.device_changed"),
        }
    }

    pub(super) fn server(&self) -> Option<&str> {
        self.servers.current()?.server_id.as_deref()
    }

    /// Sends the message after a while.
    pub(super) fn later(&self, wait: Duration, message: Message) {
        let mailbox = self.mailbox.clone();
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            mailbox.send(message);
        });
    }

    /// Looks at the devices every second, and tells what is new. Ends with the window.
    pub(super) fn watch_devices(&mut self) {
        let (look_now, asked) = channel();
        self.desk.look = Some(look_now);
        let (daemon, mailbox, turns) = (
            self.daemon.clone(),
            self.mailbox.clone(),
            self.desk.turn.clone(),
        );
        std::thread::spawn(move || {
            let mut told = None;
            let mut detailed = None;
            loop {
                let turn = turns.load(Ordering::SeqCst);
                if let Ok(devices) = look(&*daemon) {
                    let last_sync = devices.current.as_ref();
                    let last_sync = last_sync.map(|device| device.last_sync_at.clone());
                    let about = (
                        turn,
                        devices.selected_path.clone(),
                        devices.device_id().map(str::to_owned),
                        devices.revision.clone(),
                        devices.dirty,
                        last_sync,
                    );
                    let new = (turn, devices);
                    if told.as_ref() != Some(&new) {
                        mailbox.send(Message::Devices(turn, Box::new(new.1.clone())));
                        told = Some(new);
                    }
                    if detailed.as_ref() != Some(&about)
                        && let Ok((storage, folders)) = facts(&*daemon)
                    {
                        mailbox.send(Message::Facts(turn, storage, folders));
                        detailed = Some(about);
                    }
                }
                match asked.recv_timeout(LOOK_EVERY) {
                    Err(RecvTimeoutError::Disconnected) => return,
                    _ => while asked.try_recv().is_ok() {},
                }
            }
        });
    }

    /// Keeps copies of the basket on this computer, the latest at least.
    pub(super) fn start_copies(&mut self) {
        let (copies, taken): (Sender<Value>, Receiver<Value>) = channel();
        let daemon = self.daemon.clone();
        self.desk.copies = Some(copies);
        self.desk.writer = Some(std::thread::spawn(move || {
            while let Ok(mut copy) = taken.recv() {
                while let Ok(later) = taken.try_recv() {
                    copy = later;
                }
                daemon.keep_basket(&copy);
            }
        }));
    }

    pub(super) fn keep_copy(&self) {
        if let (Some(copies), Some(copy)) = (&self.desk.copies, self.desk.keeper.copy(&self.basket))
        {
            let _ = copies.send(copy);
        }
    }

    /// `turn` is that of the look: what was changed since then is not in it.
    pub(super) fn take_devices(&mut self, turn: u64, devices: Devices) {
        if self.desk.writes == 0 && self.desk.turn.load(Ordering::SeqCst) == turn {
            self.set_devices(devices);
        }
    }

    pub(super) fn set_devices(&mut self, devices: Devices) {
        let before = std::mem::replace(&mut self.desk.devices, devices);
        let desk = &mut self.desk;
        if before.selected_path != desk.devices.selected_path {
            desk.relocated = None;
            desk.storage = None;
            desk.folders = None;
        }
        self.follow_device();
        self.leave_repair();
        self.measure();
        self.join_sync();
    }

    pub(super) fn take_facts(
        &mut self,
        turn: u64,
        storage: Option<Storage>,
        folders: Option<Folders>,
    ) {
        if self.desk.turn.load(Ordering::SeqCst) == turn {
            self.desk.storage = storage;
            self.desk.folders = folders;
            self.measure();
        }
    }

    /// Shows the basket of the device chosen, or none without a device.
    fn follow_device(&mut self) {
        let device = self.desk.devices.device_id().map(str::to_owned);
        let shown = self.desk.keeper.device();
        let known = shown.or(self.desk.reading.as_deref());
        if device.as_deref() == known {
            return;
        }
        self.desk.keeper.forget();
        self.basket.forget();
        self.desk.reading.clone_from(&device);
        if let Some(device) = device {
            self.spawn(move |daemon| Message::Basket(device, read_basket(daemon)));
        }
        // What waited for the basket of the device before waits for nothing now.
        self.go();
    }

    /// The basket of the device chosen, read again.
    /// What was chosen here and did not get to the device is looked at against what it holds.
    pub(super) fn read_again(&mut self) {
        self.desk.rescue = self.desk.keeper.rescue(&self.basket);
        self.reread();
    }

    fn reread(&mut self) {
        self.desk.keeper.forget();
        self.basket.forget();
        self.desk.reading = None;
        self.follow_device();
    }

    pub(super) fn take_basket(
        &mut self,
        device: String,
        answer: Result<(Value, Option<Value>), RpcError>,
    ) {
        if self.desk.reading.as_ref() != Some(&device) {
            return;
        }
        let opened = answer
            .map_err(|error| error.message)
            .and_then(|(answer, copy)| {
                let (keeper, basket) = (&mut self.desk.keeper, &mut self.basket);
                keeper.open(basket, &device, answer, copy, Instant::now())
            });
        match opened {
            Ok(()) => {
                self.desk.reading = None;
                self.take_up();
                self.save_when_due();
                self.measure();
            }
            Err(error) => {
                ui_log(&format!("Could not read the basket: {error}"));
                self.later(BASKET_AGAIN, Message::BasketAgain(device));
            }
        }
    }

    /// Goes on with what was chosen here before the basket had to be read again.
    fn take_up(&mut self) {
        let Some(rescue) = self.desk.rescue.take() else {
            return;
        };
        let keeper = &mut self.desk.keeper;
        if keeper.take_up(&mut self.basket, rescue, Instant::now()) {
            self.keep_copy();
        } else {
            self.complain(self.text.get("basket.changed_elsewhere"));
        }
    }

    /// Shows a basket that was read for another reason than the device being chosen.
    pub(super) fn show_basket(&mut self, device: String, answer: (Value, Option<Value>)) {
        if self.desk.devices.device_id() == Some(&device) || self.desk.is_open() {
            self.desk.reading = Some(device.clone());
            self.take_basket(device, Ok(answer));
        }
    }

    pub(super) fn basket_again(&mut self, device: String) {
        if self.desk.reading.as_ref() == Some(&device) {
            self.spawn(move |daemon| Message::Basket(device, read_basket(daemon)));
        }
    }

    /// Whether something can be chosen; says why if not.
    pub(super) fn admits(&mut self) -> bool {
        if self.desk.exporting {
            self.say(self.text.get("playback.snapshots.basket.planning"));
            return false;
        }
        let open = self.desk.is_open();
        if !open {
            self.complain(self.text.get("basket.no_device_connected"));
        }
        open
    }

    /// Follows every change of the basket made here.
    pub(super) fn basket_changed(&mut self) {
        self.desk.keeper.changed(Instant::now());
        self.keep_copy();
        self.save_when_due();
        self.measure();
    }

    pub(super) fn save_when_due(&mut self) {
        let now = Instant::now();
        if let Some((turn, params)) = self.desk.keeper.next(&self.basket, now) {
            self.spawn(move |daemon| {
                Message::Saved(turn, daemon.call("manifest_save_basket", params))
            });
        } else if let Some(due) = self.desk.keeper.due()
            && !self.desk.save_timed
        {
            self.desk.save_timed = true;
            self.later(due - now, Message::SaveDue);
        }
    }

    pub(super) fn save_due(&mut self) {
        self.desk.save_timed = false;
        self.save_when_due();
    }

    pub(super) fn saved(&mut self, turn: u64, answer: Result<Value, RpcError>) {
        match self.desk.keeper.saved(turn, answer) {
            Saved::Late => return,
            Saved::Conflict => {
                if self
                    .desk
                    .going
                    .take_if(|going| *going == Going::Sync)
                    .is_some()
                {
                    // What the device holds is not what was seen when the sync was asked for.
                    self.sync_cannot_go();
                }
                if matches!(self.desk.going, Some(Going::Export(..))) {
                    self.desk.going = None;
                    self.export_cannot_go("basket.changed_elsewhere");
                }
                return self.read_again();
            }
            Saved::Failed => match self.desk.going.take() {
                Some(Going::Setup) => self.setup_cannot_go(),
                Some(Going::Sync) => self.sync_cannot_go(),
                Some(Going::Export(..)) => self.export_cannot_go("basket.save_failed"),
                _ => self.complain(self.text.get("basket.save_failed")),
            },
            Saved::Done => {}
        }
        self.keep_copy();
        self.save_when_due();
        self.go();
    }

    /// Sizes the selection, and asks the daemon for what is not known.
    pub(super) fn measure(&mut self) {
        let server = self.server().map(str::to_owned);
        let server = server.as_deref();
        let desk = &mut self.desk;
        if desk.keeper.device().is_none() {
            (desk.key, desk.size, desk.capacity) = (String::new(), Size::default(), None);
            return;
        }
        let items = self.basket.items();
        desk.key = desk.devices.size_key(server, items, desk.force);
        desk.terms = desk.devices.size_terms(desk.force);
        if let Some(estimate) = desk.estimates.get(&desk.key) {
            desk.measured = Some((desk.terms.clone(), estimate.clone()));
        }
        let known = desk.estimates.get(&desk.key).map(Estimate::size);
        let prepared = desk.prepared.as_ref().filter(|(key, _)| *key == desk.key);
        let known = prepared.map(|(_, size)| *size).or(known);
        desk.size = known.unwrap_or_else(|| match desk.last_estimate() {
            Some(last) => last.carried(items, server, desk.kbps()),
            None => Size::planned(items, desk.kbps()),
        });
        let storage = desk.storage.as_ref();
        desk.capacity = storage
            .and_then(|storage| Capacity::of(storage, desk.devices.synced(), desk.size.bytes));
        if items.is_empty() || !desk.estimates.wants(&desk.key, Instant::now()) {
            return;
        }
        let Some(params) = desk.estimate_params(items) else {
            return;
        };
        let key = desk.key.clone();
        self.spawn(move |daemon| {
            let answer = daemon.call("basket.estimate", params);
            let answer = answer.and_then(|answer| {
                serde_json::from_value::<Estimate>(answer).map_err(|e| malformed(e.to_string()))
            });
            Message::Estimated(key, answer)
        });
    }

    /// Takes an estimate that was asked for afresh, of the selection that `key` stands for.
    /// Returns false if that is not the present one.
    pub(super) fn remeasured(&mut self, key: &str, estimate: Estimate) -> bool {
        if self.desk.key != key || self.desk.keeper.device() != Some(&*estimate.target_device_id) {
            return false;
        }
        let server = self.server().map(str::to_owned);
        self.basket.measure(&estimate.items, server.as_deref());
        self.desk.prepared = None;
        self.desk.estimates.put(self.desk.key.clone(), estimate);
        self.measure();
        true
    }

    pub(super) fn estimated(&mut self, key: &str, answer: Result<Estimate, RpcError>) {
        let device = self.desk.keeper.device();
        let answer = answer.ok();
        let answer = answer.filter(|answer| Some(&*answer.target_device_id) == device);
        let items = answer.as_ref().map(|answer| answer.items.clone());
        if !self.desk.estimates.apply(key, answer, Instant::now()) {
            return;
        }
        if let Some(items) = items {
            let server = self.server().map(str::to_owned);
            self.basket.measure(&items, server.as_deref());
            self.measure();
        } else {
            self.later(MEASURE_AGAIN, Message::Measure);
        }
    }

    /// Makes another device the one chosen, once this one has its basket.
    pub(super) fn choose(&mut self, place: Place) {
        self.go_to(Going::To(place));
    }

    pub(super) fn go_to(&mut self, going: Going) {
        match self.desk.going.replace(going) {
            Some(Going::Export(..)) => {
                self.export_cannot_go("playback.snapshots.basket.unavailable");
            }
            Some(Going::Setup) => self.setup_cannot_go(),
            Some(Going::Sync) => self.sync_gives_way(),
            Some(Going::To(_)) | None => {}
        }
        self.go();
    }

    /// Does what waits, if it can be done now.
    pub(super) fn go(&mut self) {
        // One change at a time: the last one asked for is the one that stays.
        if self.desk.going.is_none() || self.desk.writes > 0 {
            return;
        }
        if self.desk.is_open() && !self.desk.is_settled() {
            self.desk.keeper.hurry(Instant::now());
            return self.save_when_due();
        }
        match self.desk.going.take() {
            Some(Going::To(place)) => {
                let params = place.select();
                self.write(Wrote::Place(place), "destination.select", params);
            }
            Some(Going::Setup) => self.setup_can_go(),
            Some(Going::Sync) => self.sync_can_go(),
            Some(Going::Export(device, into)) => self.export_can_go(&device, into),
            None => {}
        }
    }

    pub(super) fn write(&mut self, wrote: Wrote, method: &'static str, params: Value) {
        self.desk.writes += 1;
        self.spawn(move |daemon| Message::Wrote(wrote, daemon.call(method, params)));
    }

    pub(super) fn wrote(&mut self, wrote: Wrote, answer: Result<Value, RpcError>) {
        self.desk.writes -= 1;
        if let Err(error) = answer {
            self.complain(match wrote {
                Wrote::Place(_) => self.text.get("destination.selection_failed"),
                Wrote::Pipeline => self.text.get("basket.autofill.save_failed"),
                Wrote::AutoSync => describe_error(&error, &self.text),
            });
        } else if let Wrote::Place(place) = wrote {
            match place {
                Place::Playback => self.show_playing(),
                // The device was chosen to put what is shown into its basket.
                _ if self.player.shown && self.browser.of().is_some() => {}
                _ => self.show_library(),
            }
        }
        self.desk.refresh();
        self.go();
    }

    pub(super) fn stop_filling(&mut self, server: String) {
        if let Some(pipeline) = self.desk.devices.pipelines.get(&server) {
            let params = json!({ "serverId": server, "pipeline": pipeline.off() });
            let only = self.only(self.desk.devices.device_id().map(str::to_owned));
            self.desk.writes += 1;
            self.spawn(move |daemon| {
                let answer = only.call(daemon, "autoFill.setPipeline", params);
                Message::Wrote(Wrote::Pipeline, answer)
            });
        }
    }

    pub(super) fn auto_sync(&mut self, enabled: bool) {
        let Some(device) = self.desk.devices.device_id() else {
            return;
        };
        let params = json!({ "deviceId": device, "enabled": enabled });
        self.desk.devices.auto_sync = enabled;
        self.write(Wrote::AutoSync, "device_set_auto_sync_on_connect", params);
    }

    /// The window closes: the device gets what it does not have yet, unless that takes too long.
    /// Then the copy on this computer keeps it.
    pub(super) fn close_desk(&mut self) {
        self.desk.keeper.hurry(Instant::now());
        self.save_when_due();
        let until = Instant::now() + LAST_SAVE;
        while self.desk.keeper.is_busy() {
            let left = until.saturating_duration_since(Instant::now());
            match self.messages.recv_timeout(left) {
                Ok(Message::Saved(turn, answer)) => {
                    let saved = self.desk.keeper.saved(turn, answer);
                    self.keep_copy();
                    if matches!(saved, Saved::Failed | Saved::Conflict) {
                        break;
                    }
                    self.desk.keeper.hurry(Instant::now());
                    self.save_when_due();
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        self.desk.copies = None;
        if let Some(writer) = self.desk.writer.take() {
            let _ = writer.join();
        }
    }
}
