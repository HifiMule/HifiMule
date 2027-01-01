//! What the workers bring back, and what follows from it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Change, Entry, HifiMule, Message, Notice, Phase, Start};
use crate::client::RpcError;
use crate::daemon::Daemon;
use crate::screens::tray::Guidance;
use crate::state::devices::Devices;
use crate::state::library::{Content, Mode, Request};
use crate::state::login::{Login, Outcome, Purpose};
use crate::state::podcasts::{self, trouble};
use crate::state::saves::{Kept, Saves};
use crate::state::servers::Servers;
use crate::state::shutdown::Shutdown;
use crate::state::tracks;
use crate::text::describe_error;

/// The code of the daemon's errors when a server no longer takes the saved login.
const LOGIN_EXPIRED: i64 = -8;
/// Between two looks at whether the daemon is quitting.
const HEALTH_EVERY: Duration = Duration::from_secs(1);
/// How long what the system was told about the person in front of it is taken to be so.
const ASK_AGAIN: Duration = Duration::from_secs(3);

/// An answer that is not what was asked for.
pub(super) fn malformed(message: String) -> RpcError {
    RpcError {
        code: "MALFORMED".into(),
        message,
        data: Value::Null,
    }
}

fn daemon_state(daemon: &dyn Daemon) -> Result<Value, RpcError> {
    daemon.call("get_daemon_state", json!({ "includeManifest": false }))
}

/// Asks the daemon for its state, and for what to open on.
pub(super) fn begin(daemon: &dyn Daemon) -> Result<Box<Start>, RpcError> {
    let state = daemon_state(daemon)?;
    let devices = Devices::read(&state).map_err(malformed)?;
    let (servers, entry) = entry(daemon, state)?;
    Ok(Box::new(Start {
        servers,
        entry,
        devices,
        kept: Kept::read(daemon.kept_save()),
    }))
}

fn load(daemon: &dyn Daemon) -> Result<(Servers, Entry), RpcError> {
    entry(daemon, daemon_state(daemon)?)
}

fn entry(daemon: &dyn Daemon, state: Value) -> Result<(Servers, Entry), RpcError> {
    let servers = Servers::read(state).map_err(malformed)?;
    if !servers.list.is_empty() {
        return Ok((servers, Entry::Main));
    }
    // Lists saved for listening are within reach even without a server.
    let first = json!({ "schemaVersion": 1, "cursor": null, "limit": 1 });
    let saved = daemon.call("playback.listSnapshots", first);
    let saved = saved.ok().and_then(|saved| {
        let snapshots = saved["data"]["snapshots"].as_array()?;
        Some(!snapshots.is_empty())
    });
    let kept = || Kept::read(daemon.kept_save());
    let entry = match saved {
        Some(true) => Entry::Main,
        Some(false) => match kept() {
            Kept::Nothing => Entry::FirstLogin,
            Kept::Pending(_) => Entry::Main,
            Kept::Broken => Entry::Unreadable,
        },
        None => Entry::Unreadable,
    };
    Ok((servers, entry))
}

/// Everything the daemon says of its health is under `data`.
fn health(daemon: &dyn Daemon) -> Result<Value, RpcError> {
    let mut answer = daemon.call("daemon.health", json!({}))?;
    Ok(answer["data"].take())
}

impl HifiMule {
    /// Applies everything the workers sent since the last call.
    pub fn receive(&mut self) {
        while let Ok(message) = self.messages.try_recv() {
            self.apply(message);
        }
    }

    fn apply(&mut self, message: Message) {
        match message {
            Message::StartupChanged => self.startup_changed(),
            Message::Loaded(Ok(start)) => self.open_hub(*start),
            Message::Loaded(Err(error)) => {
                let code = error.code.as_str().unwrap_or("STATE_LOAD_TIMEOUT");
                self.fail(code.to_owned());
            }
            Message::Reloaded(turn, answer) => self.reloaded(turn, answer),
            Message::Changed(change, answer) => self.changed(change, answer),
            Message::Modes(generation, answer) => self.take_modes(generation, answer),
            Message::Page(request, answer) => {
                if self.library.is_current(request.generation) {
                    let page = answer.map_err(|error| self.explain(&error));
                    self.library.apply(&request, page);
                }
            }
            Message::Tracks(request, answer) => {
                if self.tracks.is_current(&request) {
                    let page = answer.map_err(|error| self.explain(&error));
                    self.tracks.apply(&request, page);
                }
            }
            Message::Podcasts(request, answer) => {
                if self.podcasts.is_current(&request) {
                    let answer = answer.map_err(|error| {
                        self.explain(&error);
                        trouble(&error)
                    });
                    self.podcasts.apply(&request, answer);
                }
            }
            Message::Show(generation, id, answer) => {
                self.adding.remove(&id);
                if self.server_turn != generation {
                    return;
                }
                match answer {
                    Ok(Some(item)) => self.add(item),
                    Ok(None) => self.complain(self.text.get("library.podcast.truncated")),
                    Err(error) => {
                        self.explain(&error);
                        self.complain(self.text.get(trouble(&error)));
                    }
                }
            }
            Message::Probed(turn, probe, found) => {
                if let Some(login) = self.login.as_mut().filter(|_| self.login_turn == turn) {
                    login.detected(probe, found, &self.text);
                }
            }
            Message::Login(turn, outcome) => self.signed_in(turn, outcome),
            Message::Playlists(turn, answer) => {
                if self.playlist_turn != turn || self.to_playlist.is_none() {
                    return;
                }
                let answer = answer.map_err(|error| self.explain(&error));
                if let Some(state) = &mut self.to_playlist {
                    match answer {
                        Ok(playlists) => state.playlists = Some(playlists),
                        Err(error) => state.error = Some(error),
                    }
                }
            }
            Message::PlaylistDone(turn, made, answer) => self.playlist_done(turn, made, answer),
            Message::Devices(turn, devices) => self.take_devices(turn, *devices),
            Message::Facts(turn, storage, folders) => self.take_facts(turn, storage, folders),
            Message::Basket(device, answer) => self.take_basket(device, answer),
            Message::BasketAgain(device) => self.basket_again(device),
            Message::SaveDue => self.save_due(),
            Message::Saved(turn, answer) => self.saved(turn, answer),
            Message::Estimated(key, answer) => self.estimated(&key, answer),
            Message::Measure => self.measure(),
            Message::Wrote(wrote, answer) => self.wrote(wrote, answer),
            Message::SavedAs(turn, answer) => self.saved_as(turn, answer),
            Message::Image(generation, id, bitmap) => {
                self.images.insert(generation, &id, bitmap);
            }
            Message::Health(answer) => self.observe(answer),
            Message::QuitRetried(answer) => {
                if let Some(quit) = &mut self.shutdown {
                    quit.busy = false;
                }
                if let Err(error) = answer {
                    self.complain(describe_error(&error, &self.text));
                }
                self.check_health();
            }
            Message::Tray(found) => self.guidance = Guidance::after(self.guidance.take(), found),
            Message::Comfort(comfort) => {
                self.comfort = comfort;
                self.comfort_due = Some(Instant::now() + ASK_AGAIN);
            }
            Message::LinkFailed => match &mut self.guidance {
                Some(guidance) => guidance.note = Some("traySetup.linkFailed"),
                None => self.complain(self.text.get("error.unknown_rpc")),
            },
            Message::Setup(turn, news) => self.setup_news(turn, news),
            Message::Manager(turn, news) => self.manager_news(turn, news),
            Message::Scan(turn, news) => self.scan_news(turn, news),
            Message::Sync(turn, news) => self.sync_news(turn, news),
            Message::Repair(turn, news) => self.repair_news(turn, news),
            Message::Curation(turn, news) => self.curation_news(turn, news),
            Message::Filler(turn, news) => self.filler_news(turn, news),
            Message::Player(news) => self.player_news(*news),
            Message::OpenedFor(destination) => {
                self.wanted = destination.or(self.wanted);
            }
            Message::Activate(request, destination) => {
                self.activations.push(request);
                self.wanted = destination.or(self.wanted);
            }
        }
    }

    /// The start failed. If that is because the daemon is quitting, its progress is shown.
    pub(super) fn fail(&mut self, code: String) {
        if code == "DAEMON_STOPPED" {
            self.check_health();
        }
        self.phase = Phase::Failed(code);
    }

    /// What went wrong, in words. An expired login is asked for again.
    pub(super) fn explain(&mut self, error: &RpcError) -> String {
        if error.code == json!(LOGIN_EXPIRED)
            && self.login.is_none()
            && let Some(server) = self.servers.current()
        {
            let mut login = Login::new(Purpose::Renew {
                id: server.id.clone(),
                server_type: server.server_type.clone(),
            });
            login.url.clone_from(&server.url);
            login.username.clone_from(&server.username);
            self.open_login(login);
        }
        describe_error(error, &self.text)
    }

    pub(super) fn say(&mut self, text: String) {
        let failed = false;
        self.notices.push(Notice { text, failed });
    }

    pub(super) fn complain(&mut self, text: String) {
        let failed = true;
        self.notices.push(Notice { text, failed });
    }

    pub(super) fn open_login(&mut self, login: Login) {
        self.login_turn += 1;
        self.login = Some(login);
        self.probe = None;
    }

    fn open_hub(&mut self, start: Start) {
        self.phase = Phase::Hub;
        self.shutdown = None;
        // Another start of the daemon does not change what this window asked for.
        if !self.saves.is_pending() && !self.saves.is_busy() {
            self.saves = Saves::new(start.kept);
        }
        self.enter((start.servers, start.entry));
        self.set_devices(start.devices);
        if !self.watching {
            self.watching = true;
            self.watch_health();
            self.watch_devices();
            self.watch_player();
            self.spawn(|daemon| Message::Tray(daemon.tray_support()));
        }
    }

    /// Shows the servers known now, and the library of the one selected from its start.
    fn enter(&mut self, (servers, entry): (Servers, Entry)) {
        let had_servers = !self.servers.list.is_empty();
        self.servers = servers;
        self.entry = entry;
        self.server_turn += 1;
        self.images.clear();
        self.adding.clear();
        self.to_playlist = None;
        self.save_as = None;
        self.close_filler();
        self.drop_curation();
        self.tracks.reset();
        self.podcasts.reset();
        if entry == Entry::FirstLogin {
            self.open_login(Login::new(Purpose::First));
        } else if matches!(&self.login, Some(login) if login.purpose == Purpose::First) {
            self.login = None;
        }
        // Without a server what was saved is all there is.
        if entry == Entry::Main && self.servers.list.is_empty() {
            self.show_playing();
        } else if self.player.shown && !had_servers {
            self.show_library();
        }
        self.load_modes();
        // Which items can be changed, and whose they are, depends on the server.
        self.measure();
    }

    pub(super) fn load_modes(&mut self) {
        let server = self.servers.current();
        let content = server.map_or(Content::Music, |server| server.content());
        let selected = server.is_some();
        let generation = self.library.reset(content);
        if !selected {
            return;
        }
        self.library.loading = true;
        self.spawn(move |daemon| {
            let answer = daemon.call("browse.listModes", json!({}));
            let modes = answer.and_then(|mut result| {
                serde_json::from_value(result["modes"].take()).map_err(|e| malformed(e.to_string()))
            });
            Message::Modes(generation, modes)
        });
    }

    fn take_modes(&mut self, generation: u64, answer: Result<Vec<String>, RpcError>) {
        if !self.library.is_current(generation) {
            return;
        }
        self.library.loading = false;
        match answer {
            Ok(mut modes) => {
                if self
                    .servers
                    .current()
                    .is_some_and(|server| server.searches())
                {
                    modes.push("search".to_owned());
                }
                let first = self.library.set_modes(modes);
                self.fetch(first);
                self.enter_mode();
            }
            Err(error) => self.library.error = Some(self.explain(&error)),
        }
    }

    /// Fills the modes that have a screen of their own.
    pub(super) fn enter_mode(&mut self) {
        match self.library.mode {
            Some(Mode::Tracks) => {
                for request in self.tracks.open() {
                    self.fetch_tracks(Some(request));
                }
            }
            Some(Mode::Podcasts) => {
                self.podcasts.draft.clear();
                let request = self.podcasts.open_shows();
                self.fetch_podcasts(Some(request));
            }
            Some(Mode::RecentEpisodes) => {
                let request = self.podcasts.open_recent();
                self.fetch_podcasts(Some(request));
            }
            _ => {}
        }
    }

    pub(super) fn fetch(&mut self, request: Option<Request>) {
        let Some(request) = request else { return };
        let text = self.text.clone();
        self.spawn(move |daemon| {
            let answer = daemon.call(request.method(), request.params());
            let page = answer.and_then(|result| request.parse(result, &text).map_err(malformed));
            Message::Page(request, page)
        });
    }

    pub(super) fn fetch_tracks(&mut self, request: Option<tracks::Request>) {
        let Some(request) = request else { return };
        let text = self.text.clone();
        self.spawn(move |daemon| {
            let answer = daemon.call(request.method(), request.params());
            let page = answer.and_then(|result| request.parse(result, &text).map_err(malformed));
            Message::Tracks(request, page)
        });
    }

    pub(super) fn fetch_podcasts(&mut self, request: Option<podcasts::Request>) {
        let Some(request) = request else { return };
        self.spawn(move |daemon| {
            let answer = daemon.call(request.method(), request.params());
            let answer = answer.and_then(|result| request.parse(result).map_err(malformed));
            Message::Podcasts(request, answer)
        });
    }

    /// Looks up a whole show, which then goes into the basket.
    pub(super) fn fetch_show(&mut self, id: String) {
        if !self.adding.insert(id.clone()) {
            return;
        }
        let turn = self.server_turn;
        self.spawn(move |daemon| {
            let request = podcasts::Request::whole(&id);
            let answer = daemon.call(request.method(), request.params());
            let answer = answer.and_then(|result| request.parse(result).map_err(malformed));
            Message::Show(turn, id, answer.map(podcasts::Answer::into_item))
        });
    }

    /// Asks for the servers again.
    pub(super) fn reload_servers(&mut self) {
        self.reload += 1;
        let turn = self.reload;
        self.spawn(move |daemon| Message::Reloaded(turn, load(daemon)));
    }

    fn reloaded(&mut self, turn: u64, answer: Result<(Servers, Entry), RpcError>) {
        if self.reload != turn {
            return;
        }
        self.switching = false;
        match answer {
            Ok((servers, entry)) => {
                self.refresh_failed = false;
                let same = servers.selected == self.servers.selected && entry == self.entry;
                if same && !self.reopen {
                    self.servers = servers;
                } else {
                    self.enter((servers, entry));
                }
                self.reopen = false;
            }
            Err(error) => {
                self.refresh_failed = true;
                let message = describe_error(&error, &self.text);
                match &mut self.login {
                    // It waited for this answer, and is all there is to see.
                    Some(login) if login.purpose == Purpose::First => {
                        login.busy = false;
                        login.error = Some(message);
                    }
                    _ => self.complain(message),
                }
            }
        }
    }

    fn changed(&mut self, change: Change, answer: Result<Value, RpcError>) {
        let failure = answer.err().map(|error| describe_error(&error, &self.text));
        match (change, failure) {
            (Change::Update, Some(message)) => {
                if let Some(edit) = &mut self.edit {
                    let values = [("message", &*message)];
                    edit.error = Some(self.text.with("serverHub.identity_error", &values));
                    edit.busy = false;
                }
                return;
            }
            (Change::Update, None) => self.edit = None,
            (Change::Remove(_), Some(message)) => {
                self.removal = None;
                self.complain(message);
            }
            (Change::Remove(server), None) => {
                self.removal = None;
                let count = self.basket.remove_from(&server);
                if count > 0 {
                    self.basket_changed();
                    let (count, name) = (count.to_string(), server.label(&self.text));
                    let values = [("count", &*count), ("server", &name)];
                    self.say(self.text.with("serverHub.items_removed", &values));
                }
            }
            (Change::Select | Change::Logout, Some(message)) => self.complain(message),
            (Change::Select | Change::Logout, None) => {}
        }
        // Also after a failure: what the daemon says is what is shown.
        self.reload_servers();
    }

    fn signed_in(&mut self, turn: u64, outcome: Outcome) {
        let Some(login) = self.login.as_mut().filter(|_| self.login_turn == turn) else {
            // Closed meanwhile: nobody will choose a library any more.
            if let Outcome::Choose(setup, _) = outcome {
                self.cancel_setup(setup);
            }
            return;
        };
        let connected = matches!(outcome, Outcome::Connected(_));
        login.answer(outcome.clone());
        if !connected {
            return;
        }
        let adding = login.purpose == Purpose::Add;
        // The first login stays until the daemon says what to show instead.
        if login.purpose == Purpose::First {
            login.busy = true;
        } else {
            self.login = None;
        }
        self.reopen = true;
        match outcome {
            Outcome::Connected(Some(id)) if adding => self.select(id),
            _ => self.reload_servers(),
        }
    }

    pub(super) fn select(&mut self, id: String) {
        self.switching = true;
        self.change(Change::Select, "server.select", json!({ "id": id }));
    }

    pub(super) fn change(&mut self, change: Change, method: &'static str, params: Value) {
        self.spawn(move |daemon| Message::Changed(change, daemon.call(method, params)));
    }

    pub(super) fn cancel_setup(&self, setup: String) {
        let daemon = self.daemon.clone();
        // It expires by itself if this fails.
        std::thread::spawn(move || {
            let _ = daemon.call(
                "server.audiobookshelf.cancelSetup",
                json!({ "setupId": setup }),
            );
        });
    }

    fn playlist_done(&mut self, turn: u64, made: bool, answer: Result<(), RpcError>) {
        if made && answer.is_ok() {
            self.library.forget_playlists();
        }
        if self.playlist_turn != turn || self.to_playlist.is_none() {
            return;
        }
        let answer = answer.map_err(|error| self.explain(&error));
        let Some(state) = &mut self.to_playlist else {
            return;
        };
        state.busy = false;
        match answer {
            Ok(()) => {
                if state.from_selection {
                    self.library.selection.clear();
                    self.tracks.selection.clear();
                }
                self.to_playlist = None;
                self.say(self.text.get(if made {
                    "playlist.context.created_success"
                } else {
                    "playlist.context.added_success"
                }));
            }
            Err(message) => {
                let key = if made {
                    "basket.playlist.error"
                } else {
                    "playlist.curation.add_tracks_error"
                };
                state.error = Some(self.text.with(key, &[("message", &message)]));
            }
        }
    }

    /// Looks once a second at whether the daemon is quitting, and tells when it is.
    fn watch_health(&self) {
        let (daemon, mailbox) = (self.daemon.clone(), self.mailbox.clone());
        let alive = Arc::downgrade(&self.alive);
        std::thread::spawn(move || {
            let mut quitting = false;
            loop {
                std::thread::sleep(HEALTH_EVERY);
                if alive.strong_count() == 0 {
                    return;
                }
                let answer = health(&*daemon);
                let now = answer
                    .as_ref()
                    .ok()
                    .map(|health| !health["shutdown"].is_null());
                let told = quitting || now == Some(true);
                quitting = now.unwrap_or(quitting);
                if told {
                    mailbox.send(Message::Health(answer));
                }
            }
        });
    }

    pub(super) fn check_health(&self) {
        self.spawn(|daemon| Message::Health(health(daemon)));
    }

    fn observe(&mut self, answer: Result<Value, RpcError>) {
        match (answer, &mut self.shutdown) {
            (Ok(health), Some(quit)) => quit.update(&health),
            (Ok(health), None) => {
                let quit = Shutdown::observe(&health);
                let dismissed = self.dismissed_quit.as_deref();
                self.shutdown =
                    quit.filter(|quit| !quit.can_continue() || dismissed != Some(quit.id()));
            }
            (Err(_), Some(quit)) => quit.lost(),
            (Err(_), None) => {}
        }
    }
}
