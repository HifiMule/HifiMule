//! What each request of the user does.

use std::time::Instant;

use cpui::Ui;
use serde_json::{Value, json};

use super::curation::Curate;
use super::{Change, HifiMule, Message};
use crate::client::RpcError;
use crate::screens::Action;
use crate::screens::playlists::{SaveAs, ToPlaylist};
use crate::screens::servers::{Edit, Removal};
use crate::state::library::{Item, Mode};
use crate::state::login::{Login, PROBE_AFTER, Purpose, Submission, connect};
use crate::state::selection::Selection;

impl HifiMule {
    pub(super) fn act(&mut self, action: Action, ui: &mut Ui<'_>) {
        match action {
            Action::Open(mode) if self.curation.is_some() && self.library.mode == Some(mode) => {
                self.curate(Curate::Close);
            }
            Action::Open(mode) => {
                self.drop_curation();
                let request = self.library.open(mode);
                self.fetch(request);
                self.enter_mode();
            }
            Action::Filter(letter) => {
                let request = self.library.filter(letter);
                self.fetch(request);
            }
            Action::Search => {
                let query = self.library.query.clone();
                let request = self.library.search(&query);
                self.fetch(request);
            }
            Action::ClearSearch => {
                let request = self.library.search("");
                self.fetch(request);
            }
            Action::Enter(item) if item.kind == "PodcastShow" => {
                self.act(Action::OpenShow(item.id), ui);
            }
            Action::Enter(item) => {
                let request = self.library.enter(&item);
                self.fetch(request);
            }
            Action::Home => {
                let request = self.library.home();
                self.fetch(request);
            }
            Action::Crumb(index) => {
                let request = self.library.crumb(index);
                self.fetch(request);
            }
            Action::LoadMore => {
                let request = self.library.load_more();
                self.fetch(request);
            }
            Action::Retry if self.library.mode.is_none() => self.load_modes(),
            Action::Retry => {
                let request = self.library.retry();
                self.fetch(request);
            }
            Action::View(view) => {
                self.library.view = view;
                self.library.selection.clear();
            }
            Action::ToggleBasket(item) => self.toggle(item),
            Action::TakeOut(id) => {
                if self.admits() {
                    self.basket.remove(&id);
                    self.basket_changed();
                }
            }
            Action::ClearBasket => self.clearing = true,
            Action::ConfirmClear => {
                self.clearing = false;
                if self.admits() {
                    self.basket.clear();
                    self.basket_changed();
                }
            }
            Action::Choose(place) => self.choose(place),
            Action::StartSync(force) => self.start_sync(force),
            Action::RetrySync => self.retry_sync(),
            Action::CancelSync => self.cancel_sync(),
            Action::CheckSync => self.look_at_sync(true),
            Action::FinishSync => self.finish_sync(),
            Action::AcceptRisk => self.accept_risk(),
            Action::DeclineRisk => self.decline_risk(),
            Action::TurnBlocked(forward) => self.turn_blocked(forward),
            Action::OpenRepair => self.open_repair(),
            Action::CloseRepair => self.close_repair(),
            Action::Prune(ids) => self.prune(ids),
            Action::PruneAll => {
                let all = self.repair.as_ref().map(|repair| repair.all_missing());
                self.prune(all.unwrap_or_default());
            }
            Action::Relink(path) => self.link(path),
            Action::RelinkTo(id, path) => self.link_to(id, path),
            Action::ClearDirty => self.clear_dirty(),
            Action::SetUp(pending) => self.set_up(pending),
            Action::DeviceSettings => self.device_settings(),
            Action::SendSetup => self.send_setup(),
            Action::RetrySetup => self.retry_setup(),
            Action::CloseSetup => self.setup = None,
            Action::KeepFiles => self.keep_files(),
            Action::EditProfile(id) => self.open_profiles(Some(id), false),
            Action::NewProfile(near) => self.open_profiles(Some(near), true),
            Action::Manage(next) => self.manager_go(next),
            Action::KeepEditing => {
                if let Some(manager) = &mut self.manager {
                    manager.asking = None;
                }
            }
            Action::SaveProfile => self.save_profile(),
            Action::StartScan => self.start_scan(),
            Action::CancelScan => self.cancel_scan(),
            Action::FinishScan => self.finish_scan(),
            Action::CloseScan => self.close_scan(),
            Action::StopFilling(server) => self.stop_filling(server),
            Action::AutoSync(enabled) => self.auto_sync(enabled),
            Action::Fill(fill) => self.set_filling(fill),
            Action::Curate(act) => self.curate(act),
            Action::SaveBasketAs => self.start_save_as(),
            Action::ConfirmSaveAs => self.save_as(),
            Action::Check(row) => {
                let (selection, items) = self.selection();
                selection.toggle(row, items);
            }
            Action::CheckTo(row) => {
                let (selection, items) = self.selection();
                selection.extend(row, items);
            }
            Action::ClearSelection => self.selection().0.clear(),
            Action::AddSelection => self.add_selection(),
            Action::SelectionToPlaylist => {
                let (selection, items) = self.selection();
                let ids = selection.of(items).map(|item| item.id.clone()).collect();
                let name = self.text.get("library.selection.new_playlist_name");
                self.start_playlist(ids, name, true);
            }
            Action::ToPlaylist(ids, name) => self.start_playlist(ids, name, false),
            Action::PickPlaylist(id) => self.add_to_playlist(&id),
            Action::CreatePlaylist => self.create_playlist(),
            Action::PickArtist(id) => {
                for request in self.tracks.pick_artist(id) {
                    self.fetch_tracks(Some(request));
                }
            }
            Action::PickAlbum(id) => {
                for request in self.tracks.pick_album(id) {
                    self.fetch_tracks(Some(request));
                }
            }
            Action::PanelLetter(part, letter) => {
                let request = self.tracks.filter(part, letter);
                self.fetch_tracks(request);
            }
            Action::PanelMore(part) => {
                let request = self.tracks.more(part);
                self.fetch_tracks(request);
            }
            Action::PanelRetry(part) => {
                let request = self.tracks.retry(part);
                self.fetch_tracks(request);
            }
            Action::SearchPodcasts => {
                let request = self.podcasts.search();
                self.fetch_podcasts(Some(request));
            }
            Action::ClearPodcastSearch => {
                self.podcasts.draft.clear();
                let request = self.podcasts.open_shows();
                self.fetch_podcasts(Some(request));
            }
            Action::OpenShow(id) => {
                let request = self.podcasts.open_show(&id);
                self.fetch_podcasts(Some(request));
            }
            Action::CloseShow => self.podcasts.close_show(),
            Action::MoreShows => {
                let request = self.podcasts.more_shows();
                self.fetch_podcasts(request);
            }
            Action::MoreRecent => {
                let request = self.podcasts.more_recent();
                self.fetch_podcasts(request);
            }
            Action::MoreEpisodes => {
                if let Some(show) = &mut self.podcasts.show {
                    show.more();
                }
            }
            Action::RetryPodcasts => {
                let request = self.podcasts.retry();
                self.fetch_podcasts(request);
            }
            Action::Unfold(id) => {
                if !self.podcasts.unfolded.remove(&id) {
                    self.podcasts.unfolded.insert(id);
                }
            }
            Action::Link(address) => {
                let (daemon, mailbox) = (self.daemon.clone(), self.mailbox.clone());
                std::thread::spawn(move || {
                    if !daemon.open_link(&address) {
                        mailbox.send(Message::LinkFailed);
                    }
                });
            }
            Action::SelectServer(id) if !self.switching => self.select(id),
            Action::SelectServer(_) => {}
            Action::RefreshServers => self.reload_servers(),
            Action::AddServer => self.open_login(Login::new(Purpose::Add)),
            Action::EditServer(id) => {
                let server = self.servers.list.iter().find(|server| server.id == id);
                self.edit = server.map(|server| Edit::new(server, &self.text));
            }
            Action::SaveServer => self.save_server(),
            Action::RemoveServer(id) => {
                let server = self.servers.list.iter().find(|server| server.id == id);
                let busy = false;
                self.removal = server.cloned().map(|server| Removal { server, busy });
            }
            Action::ConfirmRemoval => {
                let Some(removal) = self.removal.as_mut().filter(|removal| !removal.busy) else {
                    return;
                };
                removal.busy = true;
                let server = removal.server.clone();
                let params = json!({ "id": server.id });
                self.change(Change::Remove(Box::new(server)), "server.remove", params);
            }
            Action::Logout if !self.switching => {
                self.switching = true;
                self.change(Change::Logout, "server.logout", json!({}));
            }
            Action::Logout => {}
            Action::LoginUrl => {
                let probe = self.login.as_mut().and_then(Login::url_changed);
                self.probe = probe.map(|probe| (Instant::now() + PROBE_AFTER, probe));
            }
            Action::LoginProvider => {
                if let Some(login) = &mut self.login {
                    login.provider_changed(&self.text);
                }
            }
            Action::LoginSubmit => {
                let submission = self.login.as_mut().and_then(Login::submit);
                self.sign_in(submission);
            }
            Action::LoginCommit => {
                let submission = self
                    .login
                    .as_mut()
                    .and_then(|login| login.commit(&self.text));
                self.sign_in(submission);
            }
            Action::LoginBack => {
                if let Some(setup) = self.login.as_mut().and_then(Login::back) {
                    self.cancel_setup(setup);
                }
            }
            Action::CloseLogin => {
                if let Some(setup) = self.login.take().and_then(|mut login| login.back()) {
                    self.cancel_setup(setup);
                }
            }
            Action::RetryQuit => self.retry_quit(),
            Action::ContinueRunning => {
                let quit = self.shutdown.take();
                self.dismissed_quit = quit.map(|quit| quit.id().to_owned());
                if self.is_hub() {
                    self.reopen = true;
                    self.reload_servers();
                } else {
                    self.connect();
                }
            }
            Action::RefreshQuit => self.check_health(),
            Action::CloseWindow => ui.quit(),
            Action::CheckTray => {
                if let Some(guidance) = &mut self.guidance {
                    guidance.checking = true;
                    guidance.note = None;
                }
                self.spawn(|daemon| Message::Tray(daemon.tray_support()));
            }
            Action::HideTray => self.guidance = None,
            Action::Player(act) => self.play(act),
        }
    }

    /// The rows checked on the screen shown, and what they are of.
    pub(super) fn selection(&mut self) -> (&mut Selection, &[Item]) {
        if self.library.mode == Some(Mode::Tracks) {
            (&mut self.tracks.selection, &self.tracks.tracks.items)
        } else {
            (&mut self.library.selection, &self.library.shown.items)
        }
    }

    /// Names the server of items that came without one.
    fn owned(&self, item: Item) -> Item {
        let current = self.servers.current();
        let portable = current.and_then(|server| server.server_id.clone());
        Item {
            server_id: item.server_id.or(portable),
            ..item
        }
    }

    pub(super) fn add(&mut self, item: Item) {
        if self.admits() {
            let item = self.owned(item);
            if self.basket.add(&item) {
                self.basket_changed();
            }
        }
    }

    fn toggle(&mut self, item: Item) {
        if !self.admits() {
            return;
        }
        if item.kind == "PodcastShow" && !self.basket.has(&item.id) {
            return self.fetch_show(item.id);
        }
        let item = self.owned(item);
        self.basket.toggle(&item);
        self.basket_changed();
    }

    fn add_selection(&mut self) {
        if !self.admits() {
            return;
        }
        let (selection, items) = self.selection();
        let items: Vec<Item> = selection.of(items).cloned().collect();
        selection.clear();
        let all = items.len();
        let mut added = 0;
        for item in items {
            let item = self.owned(item);
            added += usize::from(self.basket.add(&item));
        }
        if added > 0 {
            self.basket_changed();
        }
        let (count, skipped) = (added.to_string(), (all - added).to_string());
        let text = &self.text;
        let mut said = text.with("library.selection.added_toast", &[("added", &count)]);
        if added < all {
            let values = [("skipped", &*skipped)];
            said += &text.with("library.selection.skipped_suffix", &values);
        }
        self.say(said);
    }

    fn start_playlist(&mut self, items: Vec<String>, proposed: String, from_selection: bool) {
        self.playlist_turn += 1;
        self.to_playlist = Some(ToPlaylist {
            items,
            playlists: None,
            name: None,
            proposed,
            from_selection,
            busy: false,
            error: None,
        });
        let turn = self.playlist_turn;
        self.spawn(move |daemon| {
            let answer = daemon.call("browse.listPlaylists", json!({}));
            Message::Playlists(turn, answer.map(|answer| named(&answer["playlists"])))
        });
    }

    fn write_playlist(&mut self, made: bool, method: &'static str, params: Value) {
        let turn = self.playlist_turn;
        self.spawn(move |daemon| {
            let answer = daemon.call(method, params);
            Message::PlaylistDone(turn, made, answer.map(|_| ()))
        });
    }

    fn add_to_playlist(&mut self, playlist: &str) {
        let state = self.to_playlist.as_mut();
        let Some(state) = state.filter(|state| !state.busy) else {
            return;
        };
        state.busy = true;
        state.error = None;
        let params = json!({ "playlistId": playlist, "itemIds": state.items });
        self.write_playlist(false, "playlist.addItems", params);
    }

    fn create_playlist(&mut self) {
        let state = self.to_playlist.as_mut();
        let Some(state) = state.filter(|state| !state.busy) else {
            return;
        };
        let name = state.name.as_deref().unwrap_or_default().trim().to_owned();
        if name.is_empty() {
            state.error = Some(self.text.get("basket.playlist.name_required"));
            return;
        }
        state.busy = true;
        state.error = None;
        let params = json!({ "name": name, "itemIds": state.items });
        self.write_playlist(true, "playlist.create", params);
    }

    /// Offers to make a playlist of what is chosen on the server browsed.
    fn start_save_as(&mut self) {
        let Some(server) = self.servers.current() else {
            return;
        };
        let portable = server.server_id.clone().unwrap_or_default();
        let ids = self.basket.ids_on(&portable);
        self.playlist_turn += 1;
        self.save_as = Some(SaveAs {
            items: ids.iter().map(|id| (*id).to_owned()).collect(),
            others: (ids.len() < self.basket.items().len()).then(|| server.label(&self.text)),
            server: portable,
            fills: !self.desk.fills().is_empty(),
            name: String::new(),
            busy: false,
            error: None,
        });
    }

    fn save_as(&mut self) {
        let Some(state) = self.save_as.as_mut().filter(|state| !state.busy) else {
            return;
        };
        let name = state.name.trim();
        let missing = if name.is_empty() {
            Some("basket.playlist.name_required")
        } else if state.items.is_empty() {
            Some("basket.playlist.empty_error")
        } else {
            None
        };
        if let Some(missing) = missing {
            state.error = Some(self.text.get(missing));
            return;
        }
        let owned = state.items.iter();
        let owned = owned.map(|id| json!({ "id": id, "serverId": state.server }));
        let params = json!({
            "name": name, "itemIds": state.items, "items": owned.collect::<Vec<_>>(),
        });
        state.busy = true;
        state.error = None;
        let turn = self.playlist_turn;
        self.spawn(move |daemon| Message::SavedAs(turn, daemon.call("playlist.create", params)));
    }

    pub(super) fn saved_as(&mut self, turn: u64, answer: Result<Value, RpcError>) {
        if answer.is_ok() {
            self.library.forget_playlists();
        }
        if self.playlist_turn != turn || self.save_as.is_none() {
            return;
        }
        match answer.map_err(|error| self.explain(&error)) {
            Ok(_) => {
                self.save_as = None;
                self.say(self.text.get("playlist.context.created_success"));
            }
            Err(message) => {
                if let Some(state) = &mut self.save_as {
                    let values = [("message", &*message)];
                    state.error = Some(self.text.with("basket.playlist.error", &values));
                    state.busy = false;
                }
            }
        }
    }

    fn save_server(&mut self) {
        let Some(edit) = self.edit.as_mut().filter(|edit| !edit.busy) else {
            return;
        };
        let name = edit.name.trim();
        if name.is_empty() {
            edit.error = Some(self.text.get("serverHub.identity_name_required"));
            return;
        }
        let params = edit.server.update(name, &edit.icon, &edit.transcoding);
        edit.busy = true;
        edit.error = None;
        self.change(Change::Update, "server.update", params);
    }

    fn sign_in(&mut self, submission: Option<Submission>) {
        let Some(submission) = submission else { return };
        let (turn, text) = (self.login_turn, self.text.clone());
        self.spawn(move |daemon| Message::Login(turn, connect(daemon, submission, &text)));
    }

    /// Looks at the address typed, once it has been left alone for a moment.
    pub(super) fn probe_when_due(&mut self, ui: &mut Ui<'_>) {
        let Some((due, probe)) = self.probe else {
            return;
        };
        let now = Instant::now();
        if now < due {
            return ui.request_repaint_after(due - now);
        }
        self.probe = None;
        let Some(login) = self.login.as_ref().filter(|login| login.awaits(probe)) else {
            return;
        };
        let (turn, url) = (self.login_turn, login.url.trim().to_owned());
        self.spawn(move |daemon| {
            let answer = daemon.call("server.probe", json!({ "url": url }));
            let found = answer.ok();
            let found = found.and_then(|found| Some(found["serverType"].as_str()?.to_owned()));
            Message::Probed(turn, probe, found)
        });
    }

    fn retry_quit(&mut self) {
        let Some(quit) = self.shutdown.as_mut().filter(|quit| !quit.busy) else {
            return;
        };
        let Some((method, params)) = quit.retry() else {
            return;
        };
        quit.busy = true;
        self.spawn(move |daemon| Message::QuitRetried(daemon.call(method, params).map(|_| ())));
    }
}

/// Id and name of each.
fn named(playlists: &Value) -> Vec<(String, String)> {
    let playlists = playlists.as_array().into_iter().flatten();
    let playlists = playlists.filter_map(|playlist| {
        let field = |name: &str| playlist[name].as_str().map(str::to_owned);
        Some((field("id")?, field("name")?))
    });
    playlists.collect()
}
