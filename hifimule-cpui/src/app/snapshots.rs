//! Saving what is listened to, looking through what was saved, and making something of it.

use std::time::Duration;

use serde_json::{Value, json};

use super::HifiMule;
use super::desk::Going;
use super::player::{Looks, PlayerNews, Read};
use super::receive::malformed;
use crate::client::RpcError;
use crate::daemon::Daemon;
use crate::state::saves::{Outcome, Request, Saves, Summary, code, proposed_name};
use crate::state::snapshots::{
    Browser, Change, Into, Plan, Playlists, Question, Rows, Turn, View, read_page,
};

/// Between two looks at playlists that are being made.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// A change of a basket, and the basket after it if it was made.
pub type Changed = (Change, Option<Value>);

pub enum SnapshotNews {
    Page(u64, Result<(Rows, Option<String>), RpcError>),
    /// The playlists made last of what is shown.
    Last(Result<Option<Playlists>, RpcError>),
    Uncertain(Vec<Change>),
    Planned(Result<Playlists, RpcError>),
    Started(Result<Playlists, RpcError>),
    LookDue(u64),
    Looked(u64, Result<Playlists, RpcError>),
    PartDone(Result<Playlists, RpcError>),
    BasketPlanned(Result<Plan, RpcError>),
    BasketChanged(Box<Plan>, Result<Changed, RpcError>),
    BasketRecovered(String, Result<Changed, RpcError>),
}

/// What the user does with what is saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keep {
    Save,
    Recover,
    /// The session, before anything else is saved.
    LookAgain,
    Browse,
    Open(Summary),
    Live,
    Turn(Turn),
    ExportPlaylists,
    /// The playlist on this server is made again, or only looked at.
    Part(String, bool),
    Fill(Into),
    /// What became of this change of a basket?
    Settle(String),
    Answer(bool),
}

fn find(daemon: &dyn Daemon, request: &Request) -> Result<Summary, RpcError> {
    let params = json!({ "schemaVersion": 1, "operationId": request.operation_id });
    let mut answer = daemon.call("playback.getSnapshot", params)?;
    serde_json::from_value(answer["data"].take()).map_err(|error| malformed(error.to_string()))
}

fn send(daemon: &dyn Daemon, request: &Request) -> Outcome {
    Outcome::of(daemon.call("playback.saveSnapshot", request.params()))
}

/// Finds out what became of a request, and sends it again if the daemon never had it.
fn recover(daemon: &dyn Daemon, looks: &Looks, request: &Request) -> Outcome {
    let missing = |error: &RpcError| code(error) == "SNAPSHOT_NOT_FOUND";
    match find(daemon, request) {
        Ok(saved) => return Outcome::Saved(saved),
        Err(error) if !missing(&error) => return Outcome::Unknown(code(&error)),
        Err(_) => {}
    }
    match looks.read(daemon).1 {
        Err(error) => Outcome::Unknown(code(&error)),
        Ok(session) if session.instance_id == request.instance_id => send(daemon, request),
        // The daemon before this one may have saved it after the first look.
        Ok(_) => match find(daemon, request) {
            Ok(saved) => Outcome::Saved(saved),
            Err(error) if missing(&error) => Outcome::not_saved(),
            Err(error) => Outcome::Unknown(code(&error)),
        },
    }
}

/// Tells what came of a request, once its record is gone if it is over.
fn settled(daemon: &dyn Daemon, outcome: Outcome) -> PlayerNews {
    let cleared = outcome.is_known() && daemon.keep_save(None).is_ok();
    PlayerNews::Saved(outcome, cleared)
}

fn changed(answer: Result<Value, RpcError>) -> Result<Changed, RpcError> {
    let answer = answer?;
    let data = &answer["data"];
    let basket = data["basketItems"].is_array().then(|| {
        json!({
            "targetDeviceId": data["targetDeviceId"], "basketHash": data["postBasketHash"],
            "basketItems": data["basketItems"],
        })
    });
    let change = Change::read(answer).map_err(malformed)?;
    Ok((change, basket))
}

fn playlists(answer: Result<Value, RpcError>) -> Result<Playlists, RpcError> {
    answer.and_then(|answer| Playlists::read(answer).map_err(malformed))
}

impl HifiMule {
    pub fn saves(&self) -> &Saves {
        &self.saves
    }

    pub fn browser(&self) -> &Browser {
        &self.browser
    }

    fn tell_browser(&self, work: impl FnOnce(&dyn Daemon) -> SnapshotNews + Send + 'static) {
        let turn = self.browser.turn();
        self.tell_player(move |daemon| PlayerNews::Snapshots(turn, work(daemon)));
    }

    pub(super) fn open_snapshots(&mut self) {
        self.browser.name = proposed_name(&self.text);
        self.recover_save();
    }

    /// Back to what plays, or away from it.
    pub(super) fn close_snapshots(&mut self) {
        self.export_leaves();
        self.browser.show(None);
        self.browser.entered = false;
    }

    /// What is planned for the basket of the device does not happen.
    fn export_leaves(&mut self) {
        self.desk.stop_export();
        if matches!(self.browser.exports.question, Some(Question::Basket(_))) {
            self.desk.exporting = false;
        }
    }

    fn save_session(&mut self) {
        let session = self.player.session().filter(|_| self.player.is_fresh());
        let Some(session) = session.cloned() else {
            return;
        };
        let name = self.browser.name.clone();
        let Some(request) = self.saves.save(&session, &name) else {
            return;
        };
        self.tell_player(move |daemon| {
            // It is on this computer before the daemon has it: whatever happens, it is found again.
            if daemon.keep_save(Some(&request.record())).is_err() {
                return PlayerNews::Saved(Outcome::no_record(), true);
            }
            settled(daemon, send(daemon, &request))
        });
    }

    fn recover_save(&mut self) {
        if let Some(request) = self.saves.recover() {
            let looks = self.looks.clone();
            self.tell_player(move |daemon| settled(daemon, recover(daemon, &looks, &request)));
        }
    }

    pub(super) fn saved_session(&mut self, outcome: Outcome, cleared: bool) {
        if self.saves.done(outcome, cleared) {
            self.look_before_saving();
        }
    }

    fn look_before_saving(&mut self) {
        self.saves.wants_look = true;
        let looks = self.looks.clone();
        self.tell_player(move |daemon| PlayerNews::Looked(looks.read(daemon)));
    }

    pub(super) fn looked_again(&mut self, read: Read) {
        if read.1.is_ok() {
            self.saves.wants_look = false;
        }
        self.hear(read);
    }

    fn view(&mut self, view: View) {
        self.export_leaves();
        self.browser.show(Some(view));
        self.load_saved();
        let Some(snapshot) = self.browser.of().map(|of| of.snapshot_id.clone()) else {
            return;
        };
        let last = json!({
            "schemaVersion": 1, "snapshotId": snapshot, "cursor": null, "limit": 20,
        });
        self.tell_browser(move |daemon| {
            let answer = daemon.call("playback.listSnapshotPlaylistExports", last);
            let last = answer.and_then(|answer| Playlists::read_last(answer).map_err(malformed));
            SnapshotNews::Last(last)
        });
        let own = json!({ "schemaVersion": 1, "snapshotId": snapshot });
        self.tell_browser(move |daemon| {
            let answer = daemon.call("playback.listSnapshotBasketExports", own);
            // Without them a new export can still be made.
            let uncertain = answer.map(|answer| Change::read_uncertain(answer).unwrap_or_default());
            SnapshotNews::Uncertain(uncertain.unwrap_or_default())
        });
    }

    fn load_saved(&mut self) {
        let of = self.browser.of().map(|of| of.snapshot_id.clone());
        let (page, method, params) = self.browser.load();
        self.tell_browser(move |daemon| {
            let answer = daemon.call(method, params);
            let rows =
                answer.and_then(|answer| read_page(answer, of.as_deref()).map_err(malformed));
            SnapshotNews::Page(page, rows)
        });
    }

    /// Playlists that are being made are looked at again in a second.
    fn follow_playlists(&self) {
        if let Some((look, _)) = self.browser.exports.running() {
            let news = PlayerNews::Snapshots(self.browser.turn(), SnapshotNews::LookDue(look));
            self.later(LOOK_EVERY, super::Message::Player(Box::new(news)));
        }
    }

    pub(super) fn snapshot_news(&mut self, turn: u64, news: SnapshotNews) {
        // These concern the device, whatever is shown by now.
        if let SnapshotNews::BasketPlanned(_) | SnapshotNews::BasketChanged(..) = news {
            self.desk.writes -= 1;
        }
        let current = self.browser.is_current(turn);
        let text = self.text.clone();
        let exports = &mut self.browser.exports;
        match news {
            SnapshotNews::BasketPlanned(answer) => {
                if current {
                    exports.basket_planned(answer, &text);
                }
                let asks = matches!(&self.browser.exports.question, Some(Question::Basket(_)));
                self.desk.exporting = current && asks;
                self.go();
            }
            SnapshotNews::BasketChanged(plan, answer) => {
                self.desk.exporting = false;
                match answer {
                    Ok((change, basket)) => {
                        if current {
                            exports.basket_changed(&plan, change.clone(), &text);
                        }
                        self.take_change(&change, basket);
                    }
                    Err(error) => {
                        if current {
                            exports.basket_failed(&error, &text);
                        }
                        // It may have been changed all the same.
                        if self.desk.devices.device_id() == Some(&plan.target_device_id) {
                            self.read_again();
                        }
                    }
                }
                self.go();
            }
            SnapshotNews::BasketRecovered(operation, answer) => {
                let (told, basket) = match answer {
                    Ok((change, basket)) => (Ok(change), basket),
                    Err(error) => (Err(error), None),
                };
                if let Ok(change) = &told {
                    self.take_change(&change.clone(), basket);
                }
                if current {
                    let exports = &mut self.browser.exports;
                    exports.basket_recovered(&operation, told, &text);
                }
            }
            _ if !current => {}
            SnapshotNews::Page(page, answer) => self.browser.take(page, answer, &text),
            SnapshotNews::Last(answer) => {
                // Unless new ones were started meanwhile.
                if exports.looks_at(0) {
                    match answer {
                        Ok(None) => {}
                        Ok(Some(last)) => exports.show_playlists(Ok(last), "loadError", &text),
                        Err(error) => exports.show_playlists(Err(error), "loadError", &text),
                    }
                    self.follow_playlists();
                }
            }
            SnapshotNews::Uncertain(changes) => exports.found_uncertain(changes),
            SnapshotNews::Planned(answer) => {
                exports.playlists_planned(answer, &text);
                self.follow_playlists();
            }
            SnapshotNews::Started(answer) => {
                exports.playlists_started(answer, &text);
                self.follow_playlists();
            }
            SnapshotNews::PartDone(answer) => {
                exports.part_recovered(answer, &text);
                self.follow_playlists();
            }
            SnapshotNews::LookDue(look) => {
                let running = exports.running().filter(|(current, _)| *current == look);
                if let Some((look, operation)) = running {
                    let own = json!({ "schemaVersion": 1, "operationId": operation });
                    self.tell_browser(move |daemon| {
                        let answer = daemon.call("playback.getSnapshotPlaylistExport", own);
                        SnapshotNews::Looked(look, playlists(answer))
                    });
                }
            }
            SnapshotNews::Looked(look, answer) => {
                if exports.looks_at(look) {
                    let heard = answer.is_ok();
                    exports.show_playlists(answer, "loadError", &text);
                    if heard {
                        self.follow_playlists();
                    }
                }
            }
        }
    }

    /// The basket of a device is not what it was: shows what it is now.
    fn take_change(&mut self, change: &Change, basket: Option<Value>) {
        let device = &change.target_device_id;
        if !change.is_done() || self.desk.devices.device_id() != Some(device) {
            return;
        }
        match basket {
            Some(basket) if self.desk.is_settled() => {
                self.show_basket(device.clone(), (basket, None));
                self.keep_copy();
            }
            // Something was chosen here since: it is told apart from what the device holds.
            _ => self.read_again(),
        }
    }

    /// The device that is chosen, if a basket can be made on it.
    pub(super) fn target(&self) -> Option<(String, String)> {
        let name = self.desk.devices.selected()?.name.clone();
        let id = self.desk.devices.device_id()?;
        Some((name, id.to_owned()))
    }

    fn fill(&mut self, into: Into) {
        let Some((_, device)) = self.target() else {
            return;
        };
        let free = !self.desk.exporting && !self.sync.is_busy();
        if free && self.browser.exports.plan_basket(&self.text) {
            self.desk.exporting = true;
            // What was chosen reaches the device first: the plan goes by what it holds.
            self.go_to(Going::Export(device, into));
        }
    }

    /// The device has everything that was chosen.
    pub(super) fn export_can_go(&mut self, device: &str, into: Into) {
        let snapshot = self.browser.of().map(|of| of.snapshot_id.clone());
        let same = self.target().is_some_and(|(_, chosen)| chosen == device);
        let Some(snapshot) = snapshot.filter(|_| same) else {
            return self.export_cannot_go("playback.snapshots.basket.unavailable");
        };
        let params = json!({
            "schemaVersion": 1, "snapshotId": snapshot, "targetDeviceId": device,
            "action": into.wire(),
        });
        self.desk.writes += 1;
        self.tell_browser(move |daemon| {
            let answer = daemon.call("playback.planSnapshotBasketExport", params);
            let plan = answer.and_then(|answer| Plan::read(answer).map_err(malformed));
            SnapshotNews::BasketPlanned(plan)
        });
    }

    pub(super) fn export_cannot_go(&mut self, told: &str) {
        self.desk.exporting = false;
        let told = self.text.get(told);
        self.browser.exports.basket_stopped(Some(told));
    }

    fn answer(&mut self, agreed: bool) {
        let basket = matches!(self.browser.exports.question, Some(Question::Basket(_)));
        match self.browser.exports.answer(agreed, &self.text) {
            None if basket => self.desk.exporting = false,
            None => {}
            Some((Question::Playlists(_), params)) => self.tell_browser(move |daemon| {
                let answer = daemon.call("playback.startSnapshotPlaylistExport", params);
                SnapshotNews::Started(playlists(answer))
            }),
            Some((Question::Basket(plan), params)) => {
                self.desk.writes += 1;
                self.tell_browser(move |daemon| {
                    let answer = daemon.call("playback.commitSnapshotBasketExport", params);
                    SnapshotNews::BasketChanged(Box::new(plan), changed(answer))
                });
            }
        }
    }

    pub(super) fn keep(&mut self, act: Keep) {
        match act {
            Keep::Save => self.save_session(),
            Keep::Recover => self.recover_save(),
            Keep::LookAgain => self.look_before_saving(),
            Keep::Browse => self.view(View::Lists),
            Keep::Open(summary) => self.view(View::Of(summary)),
            Keep::Live => self.close_snapshots(),
            Keep::Turn(to) => {
                if self.browser.go(to) {
                    self.load_saved();
                }
            }
            Keep::ExportPlaylists => {
                let snapshot = self.browser.of().map(|of| of.snapshot_id.clone());
                let Some(snapshot) = snapshot else { return };
                if let Some(params) = self.browser.exports.plan_playlists(&snapshot, &self.text) {
                    self.tell_browser(move |daemon| {
                        let answer = daemon.call("playback.planSnapshotPlaylistExport", params);
                        SnapshotNews::Planned(playlists(answer))
                    });
                }
            }
            Keep::Part(server, again) => {
                if let Some(operation) = self.browser.exports.recover_part(&self.text) {
                    let params = json!({
                        "schemaVersion": 1, "operationId": operation, "serverId": server,
                    });
                    let method = if again {
                        "playback.retrySnapshotPlaylistExport"
                    } else {
                        "playback.reconcileSnapshotPlaylistExport"
                    };
                    self.tell_browser(move |daemon| {
                        SnapshotNews::PartDone(playlists(daemon.call(method, params)))
                    });
                }
            }
            Keep::Fill(into) => self.fill(into),
            Keep::Settle(operation) => {
                if self.browser.exports.recover_basket(&operation) {
                    let own = json!({ "schemaVersion": 1, "operationId": operation });
                    self.tell_browser(move |daemon| {
                        let answer = daemon.call("playback.recoverSnapshotBasketExport", own);
                        SnapshotNews::BasketRecovered(operation, changed(answer))
                    });
                }
            }
            Keep::Answer(agreed) => self.answer(agreed),
        }
    }
}
