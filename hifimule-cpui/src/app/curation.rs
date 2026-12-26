//! Changing a playlist of the server selected.

use std::time::Instant;

use cpui::Ui;
use serde_json::{Value, json};

use super::{HifiMule, Message};
use crate::client::RpcError;
use crate::daemon::Daemon;
use crate::state::curation::{Curation, Track, read};
use crate::state::library::Item;

pub enum CurationNews {
    Loaded(Result<Vec<Track>, RpcError>),
    /// Tracks were moved (true) or taken out, or not.
    Changed(bool, Result<Value, RpcError>),
    Renamed(String, Result<Value, RpcError>),
    Deleted(Result<Value, RpcError>),
    Found(u64, Result<Vec<Track>, RpcError>),
    Added(Result<Value, RpcError>),
}

/// What the user does with the playlist opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Curate {
    Open(Item),
    Retry,
    Close,
    Rename,
    Delete,
    Move(usize, bool),
    Remove(usize),
    RemoveArtist(String),
    RemoveAlbum(String, String),
    StartAdding,
    Search,
    Add,
}

impl HifiMule {
    pub fn curation(&self) -> Option<&Curation> {
        self.curation.as_ref()
    }

    /// Without looking at the playlists again.
    pub(super) fn drop_curation(&mut self) {
        self.curation = None;
        self.curation_turn += 1;
    }

    fn tell_curation(&self, work: impl FnOnce(&dyn Daemon) -> CurationNews + Send + 'static) {
        let turn = self.curation_turn;
        self.spawn(move |daemon| Message::Curation(turn, work(daemon)));
    }

    fn load_curation(&self, id: &str) {
        let params = json!({ "playlistId": id });
        self.tell_curation(move |daemon| {
            let answer = daemon.call("browse.getPlaylist", params);
            CurationNews::Loaded(answer.map(|answer| read(&answer)))
        });
    }

    fn close_curation(&mut self) {
        self.drop_curation();
        self.library.forget_playlists();
        let request = self.library.home();
        self.fetch(request);
    }

    fn change_playlist(&self, moved: bool, params: Option<Value>) {
        let Some(params) = params else { return };
        let method = if moved {
            "playlist.reorder"
        } else {
            "playlist.removeTracks"
        };
        self.tell_curation(move |daemon| CurationNews::Changed(moved, daemon.call(method, params)));
    }

    pub(super) fn curate(&mut self, act: Curate) {
        if let Curate::Open(item) = act {
            self.drop_curation();
            self.curation = Some(Curation::new(&item.id, &item.name));
            return self.load_curation(&item.id);
        }
        let Some(curation) = &mut self.curation else {
            return;
        };
        match act {
            Curate::Open(_) => {}
            Curate::Retry => {
                curation.loading = true;
                curation.failed = None;
                let id = curation.id.clone();
                self.load_curation(&id);
            }
            Curate::Close => self.close_curation(),
            Curate::Rename => {
                if let Some(params) = curation.rename() {
                    let name = params["name"].as_str().unwrap_or_default().to_owned();
                    self.tell_curation(move |daemon| {
                        CurationNews::Renamed(name, daemon.call("playlist.rename", params))
                    });
                }
            }
            Curate::Delete => {
                if curation.deleting == Some(false) {
                    curation.deleting = Some(true);
                    let params = json!({ "playlistId": curation.id });
                    self.tell_curation(|daemon| {
                        CurationNews::Deleted(daemon.call("playlist.delete", params))
                    });
                }
            }
            Curate::Move(row, up) => {
                let params = curation.move_row(row, up);
                self.change_playlist(true, params);
            }
            Curate::Remove(row) => {
                let params = curation.remove_row(row);
                self.change_playlist(false, params);
            }
            Curate::RemoveArtist(artist) => {
                let params = curation.remove_artist(&artist);
                self.change_playlist(false, params);
            }
            Curate::RemoveAlbum(artist, album) => {
                let params = curation.remove_album(&artist, &album);
                self.change_playlist(false, params);
            }
            Curate::StartAdding => curation.start_adding(),
            Curate::Search => {
                if let Some(adding) = &mut curation.adding {
                    adding.typed(Instant::now());
                }
            }
            Curate::Add => {
                let adding = curation.adding.as_mut();
                let adding = adding.filter(|adding| !adding.busy && !adding.picked.is_empty());
                if let (Some(adding), false) = (adding, curation.busy) {
                    adding.busy = true;
                    adding.error = None;
                    curation.busy = true;
                    let params = json!({
                        "playlistId": curation.id, "trackIds": adding.picked,
                    });
                    self.tell_curation(|daemon| {
                        CurationNews::Added(daemon.call("playlist.addTracks", params))
                    });
                }
            }
        }
    }

    /// Searches for what was typed, once typing has stopped for a moment.
    pub(super) fn search_when_due(&mut self, ui: &mut Ui<'_>) {
        let adding = self.curation.as_mut();
        let Some(adding) = adding.and_then(|curation| curation.adding.as_mut()) else {
            return;
        };
        match adding.due(Instant::now()) {
            Ok((turn, query)) => self.tell_curation(move |daemon| {
                let answer = daemon.call("browse.search", json!({ "query": query }));
                CurationNews::Found(turn, answer.map(|answer| read(&answer)))
            }),
            Err(Some(wait)) => ui.request_repaint_after(wait),
            Err(None) => {}
        }
    }

    fn complain_of(&mut self, key: &str, error: &RpcError) {
        let message = self.explain(error);
        self.complain(self.text.with(key, &[("message", &message)]));
    }

    pub(super) fn curation_news(&mut self, turn: u64, news: CurationNews) {
        let current = self.curation_turn == turn && self.curation.is_some();
        match news {
            CurationNews::Loaded(answer) if current => {
                let answer = answer.map_err(|error| self.explain(&error));
                if let Some(curation) = &mut self.curation {
                    curation.loaded(answer);
                }
            }
            CurationNews::Changed(moved, answer) => {
                if let Some(curation) = self.curation.as_mut().filter(|_| current) {
                    curation.changed(answer.is_ok());
                }
                if let Err(error) = answer {
                    let key = if moved { "reorder_error" } else { "error" };
                    self.complain_of(&format!("playlist.curation.{key}"), &error);
                }
                self.library.forget_playlists();
            }
            CurationNews::Renamed(name, answer) => {
                let made = answer.is_ok().then_some(name);
                if let Some(curation) = self.curation.as_mut().filter(|_| current) {
                    curation.renamed(made);
                }
                if let Err(error) = answer {
                    self.complain_of("playlist.curation.rename_error", &error);
                }
                self.library.forget_playlists();
            }
            CurationNews::Deleted(Ok(_)) if current => self.close_curation(),
            CurationNews::Deleted(Ok(_)) => self.library.forget_playlists(),
            CurationNews::Deleted(Err(error)) => {
                if let Some(curation) = self.curation.as_mut().filter(|_| current) {
                    curation.deleting = Some(false);
                }
                self.complain_of("playlist.curation.delete_error", &error);
            }
            CurationNews::Found(search, answer) if current => {
                let answer = answer.map_err(|error| self.explain(&error));
                let adding = self.curation.as_mut();
                if let Some(adding) = adding.and_then(|curation| curation.adding.as_mut()) {
                    adding.found(search, answer);
                }
            }
            CurationNews::Added(Ok(_)) => {
                self.say(self.text.get("playlist.context.added_success"));
                self.library.forget_playlists();
                if let Some(curation) = self.curation.as_mut().filter(|_| current) {
                    curation.adding = None;
                    let id = curation.id.clone();
                    self.load_curation(&id);
                }
            }
            CurationNews::Added(Err(error)) => {
                let message = self.explain(&error);
                let key = "playlist.curation.add_tracks_error";
                let message = self.text.with(key, &[("message", &message)]);
                let curation = self.curation.as_mut().filter(|_| current);
                let Some(curation) = curation else {
                    return self.complain(message);
                };
                curation.busy = false;
                if let Some(adding) = &mut curation.adding {
                    adding.busy = false;
                    adding.error = Some(message);
                }
            }
            CurationNews::Loaded(_) | CurationNews::Found(..) => {}
        }
    }
}
