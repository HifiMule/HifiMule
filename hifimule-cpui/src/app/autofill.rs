//! Setting up how a server fills the device.

use serde_json::{Value, json};

use super::desk::Wrote;
use super::{HifiMule, Message};
use crate::client::RpcError;
use crate::daemon::Daemon;
use crate::state::autofill::{Filler, Loaded, Preview};

pub enum FillerNews {
    Loaded(Loaded),
    Previewed(u64, Result<Value, RpcError>),
    Saved(Result<Value, RpcError>),
}

/// What the user does with the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fill {
    Open,
    Preview,
    Save,
    Close,
}

/// Shows asked for at once, and the most that can be picked from.
const SHOWS: usize = 100;
const MOST_SHOWS: usize = 10_000;

fn pairs(list: &Value, name: &str) -> Vec<(String, String)> {
    let list = list.as_array().into_iter().flatten();
    let pair = |entry: &Value| {
        let id = entry["id"].as_str()?.to_owned();
        Some((id, entry[name].as_str().unwrap_or_default().to_owned()))
    };
    list.filter_map(pair).collect()
}

fn shows(daemon: &dyn Daemon) -> Vec<(String, String)> {
    let mut shows = Vec::new();
    while shows.len() < MOST_SHOWS {
        let page = json!({ "startIndex": shows.len(), "limit": SHOWS });
        let Ok(page) = daemon.call("browse.listPodcastShows", page) else {
            break;
        };
        let more = pairs(&page["shows"], "title");
        let total = page["total"].as_u64().unwrap_or(0);
        let ended = more.is_empty();
        shows.extend(more);
        if ended || shows.len() as u64 >= total {
            break;
        }
    }
    shows
}

/// What the server chosen has to fill from. What it cannot tell is not offered.
fn offers(daemon: &dyn Daemon) -> Loaded {
    let modes = daemon.call("browse.listModes", json!({}));
    let modes = modes.map_or(Value::Null, |mut modes| modes["modes"].take());
    let has = |mode: &str| {
        let mut modes = modes.as_array().into_iter().flatten();
        modes.any(|offered| offered == mode)
    };
    let playlists = has("playlists").then(|| {
        let playlists = daemon.call("browse.listPlaylists", json!({}));
        playlists.map_or_else(|_| Vec::new(), |list| pairs(&list["playlists"], "name"))
    });
    let podcasts = has("podcasts");
    Loaded {
        podcasts,
        genres: has("genres"),
        playlists,
        shows: if podcasts { shows(daemon) } else { Vec::new() },
    }
}

impl HifiMule {
    pub fn filler(&self) -> Option<&Filler> {
        self.filler.as_ref()
    }

    pub(super) fn close_filler(&mut self) {
        self.filler = None;
        self.filler_turn += 1;
        self.desk.configuring = false;
    }

    fn tell_filler(&self, work: impl FnOnce(&dyn Daemon) -> FillerNews + Send + 'static) {
        let turn = self.filler_turn;
        self.spawn(move |daemon| Message::Filler(turn, work(daemon)));
    }

    pub(super) fn set_filling(&mut self, fill: Fill) {
        match fill {
            Fill::Open => {
                if self.server().is_none() || self.desk.configuring {
                    return;
                }
                self.close_filler();
                self.desk.configuring = true;
                self.filler_device = self.desk.devices.device_id().map(str::to_owned);
                self.tell_filler(|daemon| FillerNews::Loaded(offers(daemon)));
            }
            Fill::Preview => {
                let text = self.text.clone();
                let only = self.only(self.filler_device.clone());
                let Some(filler) = &mut self.filler else {
                    return;
                };
                let excluded = self.basket.ids_on(&filler.server);
                if let Some((turn, params)) = filler.preview(&excluded, &text) {
                    self.tell_filler(move |daemon| {
                        let answer = only.call(daemon, "basket.autoFill", params);
                        FillerNews::Previewed(turn, answer)
                    });
                }
            }
            Fill::Save => {
                let text = self.text.clone();
                let Some(filler) = &mut self.filler else {
                    return;
                };
                if let Some(pipeline) = filler.save(&text) {
                    let params = json!({ "serverId": filler.server, "pipeline": pipeline });
                    let only = self.only(self.filler_device.clone());
                    self.desk.writes += 1;
                    self.tell_filler(move |daemon| {
                        FillerNews::Saved(only.call(daemon, "autoFill.setPipeline", params))
                    });
                }
            }
            Fill::Close => self.close_filler(),
        }
    }

    pub(super) fn filler_news(&mut self, turn: u64, news: FillerNews) {
        let current = self.filler_turn == turn;
        match news {
            FillerNews::Loaded(offers) if current => {
                self.desk.configuring = false;
                let device = self.desk.devices.device_id();
                if device.is_none() || device != self.filler_device.as_deref() {
                    return;
                }
                let Some(server) = self.servers.current() else {
                    return;
                };
                let id = server.server_id.clone().unwrap_or_default();
                let pipeline = self.desk.devices.pipelines.get(&id);
                let room = self.desk.capacity.map(|capacity| capacity.room());
                self.filler = Some(Filler::new(
                    &id,
                    &server.label(&self.text),
                    pipeline.map(|pipeline| &pipeline.whole),
                    offers,
                    room,
                ));
            }
            FillerNews::Previewed(asked, answer) if current => {
                let Some(filler) = &mut self.filler else {
                    return;
                };
                let shown = filler.previewed(asked, answer.as_ref().map_err(|_| ()));
                if shown && filler.shown == Preview::Failed {
                    self.complain(self.text.get("basket.autofill.preview_error"));
                }
            }
            FillerNews::Saved(Err(_)) if current && self.filler.is_some() => {
                self.desk.writes -= 1;
                if let Some(filler) = &mut self.filler {
                    filler.saving = false;
                    filler.error = Some("basket.autofill.save_failed");
                }
                self.desk.refresh();
                self.go();
            }
            FillerNews::Saved(answer) => {
                if current {
                    self.close_filler();
                }
                self.wrote(Wrote::Pipeline, answer);
            }
            _ => {}
        }
    }
}
