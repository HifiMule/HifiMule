//! Setting up devices, their settings and profiles, and looking through the music they have.

use std::time::Instant;

use serde_json::{Value, json};

use super::desk::{self, Going};
use super::{HifiMule, Message};
use crate::client::RpcError;
use crate::state::devices::Place;
use crate::state::manager::{Closed, Job, Loaded, Manager, Next};
use crate::state::profiles::{self, Constraints, Profile};
use crate::state::scan::{ANSWER_WITHIN, LOOK_EVERY, Scan, Stage as ScanStage, Step};
use crate::state::setup::{About, Purpose, Setup, Stage};
use crate::text::describe_error;

pub enum SetupNews {
    User(Result<Option<String>, RpcError>),
    Profiles(Option<Vec<Profile>>),
    Late,
    Sent(Result<Value, RpcError>),
}

pub enum ManagerNews {
    Loaded(Result<Loaded, RpcError>),
    Opened(Result<Value, RpcError>),
    Saved(Result<Value, RpcError>),
    Refreshed(Result<(Value, Vec<Profile>), RpcError>),
}

pub enum ScanNews {
    Tick,
    /// Files looked at, of all; `None` if that could not be told.
    Seen(Option<(u64, u64)>),
    Answered(u64, Result<Value, RpcError>),
    /// The answer to this request took too long.
    Late(u64),
    Finished(Result<Value, RpcError>),
    Basket(u64, Result<(Value, Option<Value>), RpcError>),
}

impl HifiMule {
    pub fn setup(&self) -> Option<&Setup> {
        self.setup.as_ref()
    }

    pub fn manager(&self) -> Option<&Manager> {
        self.manager.as_ref()
    }

    pub fn scan(&self) -> Option<&Scan> {
        self.scan.as_ref()
    }

    /// Opens the dialog for a device that was plugged in for the first time.
    pub(super) fn set_up(&mut self, pending: String) {
        let place = Place::Pending(pending.clone());
        let mut places = self.desk.devices.destinations.iter();
        let name = places.find(|to| to.place == place);
        let name = name
            .map(|to| to.name.clone())
            .filter(|name| !name.is_empty());
        let revision = self.desk.devices.revision.clone();
        let apple = self.desk.devices.apples.contains(&pending);
        self.open_setup(About::New {
            apple,
            pending,
            revision,
            name,
        });
    }

    pub(super) fn device_settings(&mut self) {
        let devices = &self.desk.devices;
        if let Some(device) = devices.selected() {
            let about = Box::new((device.clone(), devices.current.clone()));
            self.open_setup(About::Change(about));
        }
    }

    fn open_setup(&mut self, about: About) {
        self.setup_turn += 1;
        let turn = self.setup_turn;
        let setup = Setup::new(about);
        if setup.is_new() {
            self.spawn(move |daemon| {
                let answer = daemon.call("get_credentials", json!({}));
                let user = answer.map(|answer| {
                    let user = answer["userId"].as_str().filter(|user| !user.is_empty());
                    user.map(str::to_owned)
                });
                Message::Setup(turn, SetupNews::User(user))
            });
        }
        let text = self.text.clone();
        self.spawn(move |daemon| {
            let list = daemon.call("device_profiles.list", json!({})).ok();
            let list = list.map(|list| profiles::read_list(&list, &text));
            let list = list.filter(|list| !list.is_empty());
            Message::Setup(turn, SetupNews::Profiles(list))
        });
        self.later(ANSWER_WITHIN, Message::Setup(turn, SetupNews::Late));
        self.setup = Some(setup);
    }

    /// Loads what the form needs again, or shows the form again if there is one.
    pub(super) fn retry_setup(&mut self) {
        let revision = self.desk.devices.revision.clone();
        match &mut self.setup {
            Some(setup) if setup.form.is_some() => setup.again(&revision),
            Some(setup) => {
                let about = setup.about.clone();
                self.open_setup(about);
            }
            None => {}
        }
    }

    pub(super) fn send_setup(&mut self) {
        let Some(setup) = &mut self.setup else { return };
        let ready = setup.form.as_ref().is_some_and(|form| form.is_ready());
        if setup.stage != Stage::Editing || !ready {
            return;
        }
        setup.stage = Stage::Sending;
        setup.error = None;
        // Setting up a device makes it the one chosen: the one before gets its basket first.
        self.go_to(Going::Setup);
    }

    /// The basket of the device chosen before is where it belongs.
    pub(super) fn setup_can_go(&mut self) {
        let Some(setup) = self.setup.as_ref() else {
            return;
        };
        let Some(form) = &setup.form else { return };
        let (method, params) = form.request(&setup.user);
        let turn = self.setup_turn;
        self.spawn(move |daemon| {
            Message::Setup(turn, SetupNews::Sent(daemon.call(method, params)))
        });
    }

    pub(super) fn setup_cannot_go(&mut self) {
        if let Some(setup) = &mut self.setup {
            setup.failed(self.text.get("basket.save_failed"));
        }
    }

    /// Declares that the files on the device are the originals.
    pub(super) fn keep_files(&mut self) {
        let Some(setup) = &mut self.setup else { return };
        let Some(form) = setup
            .form
            .as_ref()
            .filter(|form| form.can_keep() && form.originals)
        else {
            return;
        };
        let Purpose::Change { device, .. } = &form.purpose else {
            return;
        };
        if setup.stage != Stage::Editing {
            return;
        }
        let params = json!({ "deviceId": device, "confirmed": true });
        setup.stage = Stage::Sending;
        setup.error = None;
        let turn = self.setup_turn;
        self.spawn(move |daemon| {
            let answer = daemon.call("device.confirm_passthrough_profile", params);
            Message::Setup(turn, SetupNews::Sent(answer))
        });
    }

    pub(super) fn setup_news(&mut self, turn: u64, news: SetupNews) {
        if self.setup_turn != turn {
            return;
        }
        let text = self.text.clone();
        let Some(setup) = &mut self.setup else { return };
        match news {
            SetupNews::User(user) => {
                let user = user.map_err(|error| describe_error(&error, &text));
                setup.take_user(user, &text);
            }
            SetupNews::Profiles(list) => setup.take_profiles(list, &text),
            SetupNews::Late => setup.late(&text),
            SetupNews::Sent(Err(error)) => {
                setup.failed(describe_error(&error, &text));
                self.desk.refresh();
            }
            SetupNews::Sent(Ok(answer)) => self.setup_done(&answer),
        }
    }

    fn setup_done(&mut self, answer: &Value) {
        let Some(setup) = &mut self.setup else { return };
        self.desk.refresh();
        let data = &answer["data"];
        if let Some(warning) = data["musicScanWarning"].as_str() {
            let told = self.text.get("device.scan.discoveryWarning");
            setup.stage = Stage::Warned(format!("{told} {warning}"));
            return;
        }
        if let About::Change(about) = &setup.about {
            let moved = answer["relocationRequired"] == true;
            self.desk.relocated = moved.then(|| about.0.path.clone());
        }
        self.setup = None;
        if let (Some(scan), Some(device)) =
            (data["musicScanId"].as_str(), data["deviceId"].as_str())
        {
            self.scan_turn += 1;
            self.scan = Some(Scan::new(scan.to_owned(), device.to_owned()));
        }
    }

    // Profiles

    /// `for_form`: the profile saved is the one the device dialog then uses.
    pub(super) fn open_profiles(&mut self, selected: Option<String>, create: bool) {
        if self.manager.is_some() {
            return;
        }
        let (manager, job) = Manager::new(selected, create, &self.text);
        self.manager_turn += 1;
        self.manager = Some(manager);
        self.manage(job);
    }

    fn manage(&self, job: Job) {
        let (turn, text) = (self.manager_turn, self.text.clone());
        self.spawn(move |daemon| {
            let list = || {
                let list = daemon.call("device_profiles.list", json!({}))?;
                Ok(profiles::read_list(&list, &text))
            };
            let get = |id: &str| daemon.call("device_profiles.get", json!({ "id": id }));
            let load = |selected: Option<String>| {
                // An older daemon has no limits to tell. It still checks what it saves.
                let constraints = daemon.call("device_profiles.constraints", json!({}));
                let list: Vec<Profile> = list()?;
                let known = selected.and_then(|id| profiles::find(&list, &id));
                let first = known.or(list.first());
                let profile = first.map(|profile| get(&profile.id)).transpose()?;
                let constraints = Constraints(constraints.unwrap_or_default());
                Ok(Loaded {
                    constraints,
                    list,
                    profile,
                })
            };
            let news = match job {
                Job::Load(selected) => ManagerNews::Loaded(load(selected)),
                Job::Open(id) => ManagerNews::Opened(get(&id)),
                Job::Save(method, params) => ManagerNews::Saved(daemon.call(method, params)),
                Job::Refresh(id) => {
                    ManagerNews::Refreshed(get(&id).and_then(|profile| Ok((profile, list()?))))
                }
            };
            Message::Manager(turn, news)
        });
    }

    pub(super) fn manager_go(&mut self, next: Next) {
        let Some(manager) = &mut self.manager else {
            return;
        };
        match manager.go(next, &self.text) {
            Ok(Some(job)) => self.manage(job),
            Ok(None) => {}
            Err(Closed) => self.manager = None,
        }
    }

    pub(super) fn save_profile(&mut self) {
        let manager = self.manager.as_mut();
        if let Some(job) = manager.and_then(|manager| manager.save(&self.text)) {
            self.manage(job);
        }
    }

    pub(super) fn manager_news(&mut self, turn: u64, news: ManagerNews) {
        if self.manager_turn != turn {
            return;
        }
        let text = self.text.clone();
        let Some(manager) = &mut self.manager else {
            return;
        };
        match news {
            ManagerNews::Loaded(answer) => manager.loaded(answer, &text),
            ManagerNews::Opened(answer) => manager.opened(answer, &text),
            ManagerNews::Saved(answer) => {
                let Some((profile, job)) = manager.saved(answer, &text) else {
                    return;
                };
                // What a device plays may have changed, and with it what its files take.
                self.desk.refresh();
                if let Some(form) = self.setup.as_mut().and_then(|setup| setup.form.as_mut()) {
                    form.saved(profile);
                }
                self.manage(job);
            }
            ManagerNews::Refreshed(answer) => {
                manager.refreshed(answer, &text);
                let form = self.setup.as_mut().and_then(|setup| setup.form.as_mut());
                if let Some(form) = form.filter(|_| manager.error.is_none()) {
                    form.profiles.clone_from(&manager.list);
                }
            }
        }
    }

    // The music of a new device

    /// Gives the scan up, before it starts or while it runs.
    pub(super) fn cancel_scan(&mut self) {
        let Some(scan) = &mut self.scan else { return };
        let Some(asked) = scan.ask() else { return };
        let params = json!({ "scanId": scan.id });
        let turn = self.scan_turn;
        self.spawn(move |daemon| {
            let answer = daemon.call("device.music_scan_cancel", params);
            Message::Scan(turn, ScanNews::Answered(asked, answer))
        });
        self.later(ANSWER_WITHIN, Message::Scan(turn, ScanNews::Late(asked)));
    }

    pub(super) fn start_scan(&mut self) {
        let Some(scan) = self.scan.as_mut() else {
            return;
        };
        if !scan.start() {
            return;
        }
        let params = json!({ "scanId": scan.id });
        // What came of an earlier try does not count for this one.
        self.scan_turn += 1;
        let turn = self.scan_turn;
        self.spawn(move |daemon| {
            let answer = daemon.call("device.music_scan_start", params);
            Message::Scan(turn, ScanNews::Finished(answer))
        });
        self.later(LOOK_EVERY, Message::Scan(turn, ScanNews::Tick));
    }

    /// Shows what the scan put into the basket, and closes.
    pub(super) fn finish_scan(&mut self) {
        let Some(asked) = self.scan.as_mut().and_then(Scan::ask) else {
            return;
        };
        let turn = self.scan_turn;
        self.spawn(move |daemon| {
            Message::Scan(turn, ScanNews::Basket(asked, desk::read_basket(daemon)))
        });
        self.later(ANSWER_WITHIN, Message::Scan(turn, ScanNews::Late(asked)));
    }

    pub(super) fn close_scan(&mut self) {
        self.scan = None;
        self.desk.refresh();
    }

    pub(super) fn scan_news(&mut self, turn: u64, news: ScanNews) {
        if self.scan_turn != turn {
            return;
        }
        let text = self.text.clone();
        let told = |error: RpcError| describe_error(&error, &text);
        let Some(scan) = &mut self.scan else { return };
        let step = match news {
            ScanNews::Tick => {
                if scan.stage == ScanStage::Running {
                    if scan.look(Instant::now()) {
                        let params = json!({ "scanId": scan.id });
                        self.spawn(move |daemon| {
                            let answer = daemon.call("device.music_scan_status", params).ok();
                            let seen = answer.and_then(|answer| {
                                answer["scanned"].as_u64().zip(answer["total"].as_u64())
                            });
                            Message::Scan(turn, ScanNews::Seen(seen))
                        });
                    }
                    self.later(LOOK_EVERY, Message::Scan(turn, ScanNews::Tick));
                }
                Step::Stay
            }
            ScanNews::Seen(seen) => {
                scan.seen(seen);
                Step::Stay
            }
            ScanNews::Answered(asked, answer) if scan.awaits(asked) => {
                scan.answered(answer.map_err(told), &text)
            }
            ScanNews::Late(asked) if scan.awaits(asked) => {
                let late = text.get("device.scan.requestTimeout");
                if matches!(scan.stage, ScanStage::Done(_)) {
                    scan.unread(&late, &text);
                    Step::Stay
                } else {
                    scan.answered(Err(late), &text)
                }
            }
            ScanNews::Finished(answer) => scan.finished(answer.map_err(told), &text),
            ScanNews::Basket(asked, answer) if scan.awaits(asked) => match answer {
                Ok(answer) => {
                    let device = scan.device.clone();
                    if answer.0["targetDeviceId"] == *device {
                        self.show_basket(device, answer);
                    }
                    Step::Close
                }
                Err(error) => {
                    scan.unread(&told(error), &text);
                    Step::Stay
                }
            },
            ScanNews::Answered(..) | ScanNews::Late(_) | ScanNews::Basket(..) => Step::Stay,
        };
        if step == Step::Close {
            self.close_scan();
        }
    }
}
