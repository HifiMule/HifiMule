//! Setting what a radio picks its music from, and starting it.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::HifiMule;
use super::player::{PlayerNews, Read};
use super::receive::malformed;
use crate::client::RpcError;
use crate::daemon::Daemon;
use crate::state::player::start_trouble;
use crate::state::radio::{Config, Focus, Offer, Request, Settings};

pub enum RadioNews {
    Config(Result<Config, RpcError>),
    Offered(Request, Result<Offer, RpcError>),
    Saved(u64, Result<Value, RpcError>),
    Started(u64, Result<Value, RpcError>, Box<Read>),
    Cancelled(Result<Value, RpcError>),
}

/// What the user does with the settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Set {
    Add,
    Remove(u64),
    /// Another server or kind.
    Restart(u64),
    Typed(u64),
    Choose(u64, usize),
    More(u64),
    Changed,
    Seed,
    Save,
    Start,
    Cancel,
}

impl HifiMule {
    pub fn radio(&self) -> &Settings {
        &self.radio
    }

    fn tell_radio(&self, work: impl FnOnce(&dyn Daemon) -> RadioNews + Send + 'static) {
        let turn = self.radio.turn();
        self.tell_player(move |daemon| PlayerNews::Settings(turn, work(daemon)));
    }

    /// The servers a radio can pick from.
    fn first_source(&self) -> Option<String> {
        self.servers.music().next()?.server_id.clone()
    }

    pub(super) fn open_radio(&mut self) {
        self.radio.close();
        self.tell_radio(|daemon| {
            let own = json!({ "schemaVersion": 1 });
            let config = daemon.call("playback.getSelectionConfig", own);
            RadioNews::Config(config.and_then(|config| Config::read(config).map_err(malformed)))
        });
    }

    /// The page is left: a start from it is not wanted any more.
    pub(super) fn close_radio(&mut self) {
        if self.radio.busy {
            self.cancel_start();
        }
        self.radio.close();
    }

    fn ask(&self, request: Request) {
        self.tell_radio(move |daemon| {
            let answer = daemon.call("playback.selectionOptions", request.params.clone());
            let offer = answer.and_then(|answer| Offer::read(answer).map_err(malformed));
            RadioNews::Offered(request, offer)
        });
    }

    fn cancel_start(&self) {
        self.tell_radio(|daemon| {
            let own = json!({ "schemaVersion": 1 });
            RadioNews::Cancelled(daemon.call("playback.cancelSelectionStart", own))
        });
    }

    /// Looks for what was typed a while ago. Returns when to come back.
    pub(super) fn radio_due(&mut self) -> Option<Duration> {
        let (requests, next) = self.radio.due(Instant::now());
        for request in requests {
            self.ask(request);
        }
        next
    }

    pub(super) fn radio_news(&mut self, turn: u64, news: RadioNews) {
        if !self.radio.is_current(turn) {
            // The page is gone, but the session it started is not.
            if let RadioNews::Started(_, _, read) = news {
                self.hear(*read);
            }
            return;
        }
        match news {
            RadioNews::Config(Ok(config)) => {
                let has_servers = self.first_source().is_some();
                for request in self.radio.show(config, has_servers) {
                    self.ask(request);
                }
                if std::mem::take(&mut self.settings_wanted) {
                    self.radio.focus = Some(Focus::Add);
                }
            }
            RadioNews::Config(Err(_)) => {
                self.radio.told = Some("playback.selection.load_failed");
            }
            RadioNews::Offered(request, offer) => self.radio.offered(&request, offer.ok()),
            RadioNews::Saved(edits, answer) => self.radio.saved(edits, answer.is_ok()),
            RadioNews::Started(start, answer, read) => {
                let told = match &answer {
                    Ok(_) => "playback.selection.started",
                    Err(error) => start_trouble(error).0,
                };
                self.radio.started(start, told);
                self.hear(*read);
            }
            RadioNews::Cancelled(answer) => self.radio.cancelled(answer.is_ok()),
        }
    }

    pub(super) fn set_radio(&mut self, set: Set) {
        let request = match set {
            Set::Add => {
                let server = self.first_source();
                let server = server.filter(|_| self.radio.can_add(true));
                server.map(|server| self.radio.add(&server))
            }
            Set::Remove(key) => {
                self.radio.remove(key);
                None
            }
            Set::Restart(key) => self.radio.restart(key),
            Set::Typed(key) => {
                self.radio.typed(key, Instant::now());
                None
            }
            Set::Choose(key, index) => {
                self.radio.choose(key, index);
                None
            }
            Set::More(key) => self.radio.more(key),
            Set::Changed => {
                self.radio.changed();
                None
            }
            Set::Seed => {
                self.radio.changed();
                self.radio.check_seed(&self.text);
                None
            }
            Set::Save => {
                if let Some((edits, config)) = self.radio.save(&self.text) {
                    self.tell_radio(move |daemon| {
                        let answer = daemon.call("playback.saveSelectionConfig", config);
                        RadioNews::Saved(edits, answer)
                    });
                }
                None
            }
            Set::Start => {
                if let Some(start) = self.radio.start() {
                    let looks = self.looks.clone();
                    self.tell_radio(move |daemon| {
                        let own = json!({ "schemaVersion": 1 });
                        let answer = daemon.call("playback.startSelection", own);
                        RadioNews::Started(start, answer, Box::new(looks.read(daemon)))
                    });
                }
                None
            }
            Set::Cancel => {
                if self.radio.can_cancel() {
                    self.radio.cancelling = true;
                    self.cancel_start();
                }
                None
            }
        };
        if let Some(request) = request {
            self.ask(request);
        }
    }
}
