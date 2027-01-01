//! What the daemon plays: following it, and giving it commands.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::desk::Going;
use super::queue::QueueNews;
use super::radio::RadioNews;
use super::receive::malformed;
use super::snapshots::SnapshotNews;
use super::{HifiMule, Message};
use crate::client::RpcError;
use crate::daemon::Daemon;
use crate::screens::player::Do;
use crate::shell::log::ui_log;
use crate::state::devices::Place;
use crate::state::feedback::{Click, Opinion};
use crate::state::library::{Item, Mode};
use crate::state::player::{
    Description, Player, Press, Report, error_code, is_conflict, start_trouble, told_code,
};
use crate::state::radio::Focus;
use crate::state::saves::Outcome;
use crate::state::session::{Output, Session, Source, with};
use crate::text::describe_error;

/// Between two looks at the session.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// Without an answer for this long, what is known is too old.
const SILENCE: Duration = Duration::from_secs(2);
/// Looks between two at the reports and at the opinion of the server.
const BEAT: u32 = 10;
const OUTPUTS_EVERY: Duration = Duration::from_secs(1);
/// Tracks that can be queued at once.
pub const QUEUE_AT_ONCE: usize = 200;

/// The session as it was asked for, by the number of the look.
pub type Read = (u64, Result<Session, RpcError>);

pub enum PlayerNews {
    Heard(Read),
    Silent,
    Beat,
    Did(u64, Result<Value, RpcError>, Read),
    Sought(u64, Result<Value, RpcError>, Read),
    Chose(u64, Result<Value, RpcError>, Read),
    Started(u64, Result<Value, RpcError>, Read),
    Outputs(Result<(String, Vec<Output>), RpcError>),
    Described(Vec<String>, Result<Vec<Description>, RpcError>),
    Reports(Vec<Report>),
    Opinion(u64, Arc<Session>, Result<Value, RpcError>),
    Felt(Click, Result<Value, RpcError>),
    /// Something was asked for beside an item.
    Pressed(Ask, String, Result<(), RpcError>, Read),
    /// A radio from an item was started, or why not.
    Radio(Result<(), &'static str>, Read),
    Queue(QueueNews),
    Settings(u64, RadioNews),
    /// What came of saving the session, and whether its record is gone.
    Saved(Outcome, bool),
    /// The session, before another is saved.
    Looked(Read),
    Snapshots(u64, SnapshotNews),
}

/// What is asked for beside an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Track(Source),
    Album(String, String),
    Playlist(String, String),
    Episode(String, String),
    Preview(Source),
    Queue(Vec<Source>),
}

impl Ask {
    fn press(&self) -> Press {
        match self {
            Ask::Preview(_) => Press::Preview,
            Ask::Queue(_) => Press::Queue,
            _ => Press::Play,
        }
    }

    fn call(&self, session: &Session) -> (&'static str, Value) {
        let bound = with(
            session.bound(),
            json!({ "expectedQueueRevision": session.queue_revision }),
        );
        let generation = json!({ "expectedGenerationId": session.generation_id });
        match self {
            Ask::Track(source) => {
                let operation = json!({ "type": "playTrack", "source": source });
                let operation = json!({ "operation": operation });
                ("playback.applySession", with(bound, operation))
            }
            Ask::Queue(sources) => {
                let operation = json!({ "type": "appendQueue", "sources": sources });
                let operation = json!({ "operation": operation });
                ("playback.applySession", with(bound, operation))
            }
            Ask::Album(server, album) => {
                let source = json!({ "source": { "serverId": server, "albumId": album } });
                ("playback.playAlbum", with(with(bound, generation), source))
            }
            Ask::Playlist(server, playlist) => {
                let source = json!({ "source": { "serverId": server, "playlistId": playlist } });
                (
                    "playback.playPlaylist",
                    with(with(bound, generation), source),
                )
            }
            Ask::Episode(server, episode) => {
                let source = json!({ "serverId": server, "episodeId": episode });
                ("playback.playEpisode", with(bound, source))
            }
            Ask::Preview(source) => {
                let source = json!({ "source": source });
                (
                    "playback.previewTrack",
                    with(with(bound, generation), source),
                )
            }
        }
    }
}

/// What the threads that follow the session share with the window.
#[derive(Clone)]
pub(super) struct Looks {
    /// Numbers the looks as they are asked for.
    count: Arc<AtomicU64>,
    heard: Arc<Mutex<Instant>>,
    /// The next answer is told even if it says nothing new.
    again: Arc<AtomicBool>,
}

impl Default for Looks {
    fn default() -> Looks {
        Looks {
            count: Arc::default(),
            heard: Arc::new(Mutex::new(Instant::now())),
            again: Arc::default(),
        }
    }
}

impl Looks {
    pub(super) fn read(&self, daemon: &dyn Daemon) -> Read {
        let ticket = self.count.fetch_add(1, Ordering::SeqCst) + 1;
        let answer = daemon.call("playback.getSession", json!({ "schemaVersion": 1 }));
        let answer = answer.and_then(|answer| Session::read(answer).map_err(malformed));
        if let Ok(mut heard) = self.heard.lock() {
            *heard = Instant::now();
        }
        (ticket, answer)
    }

    /// For how long nothing was heard.
    fn silence(&self) -> Duration {
        self.heard
            .lock()
            .map_or(Duration::ZERO, |heard| heard.elapsed())
    }
}

fn outputs(daemon: &dyn Daemon) -> Result<(String, Vec<Output>), RpcError> {
    let mut answer = daemon.call("playback.listOutputs", json!({ "schemaVersion": 1 }))?;
    let instance = answer["data"]["instanceId"].as_str().unwrap_or_default();
    let instance = instance.to_owned();
    let list = answer["data"]["outputs"].take();
    let list = serde_json::from_value(list).map_err(|error| malformed(error.to_string()))?;
    Ok((instance, list))
}

/// Makes a radio of one source only. Everything else about it stays as it was set.
fn start_radio(daemon: &dyn Daemon, source: &Value) -> Result<(), &'static str> {
    let own = json!({ "schemaVersion": 1 });
    let config = daemon.call("playback.getSelectionConfig", own.clone());
    let mut config = config.map_err(|_| "playback.selection.load_failed")?;
    let config = with(config["data"].take(), json!({ "sources": [source] }));
    daemon
        .call("playback.saveSelectionConfig", config)
        .map_err(|_| "playback.selection.save_failed")?;
    let started = daemon.call("playback.startSelection", own);
    started.map(|_| ()).map_err(|error| start_trouble(&error).0)
}

impl HifiMule {
    pub fn player(&self) -> &Player {
        &self.player
    }

    pub(super) fn tell_player(
        &self,
        work: impl FnOnce(&dyn Daemon) -> PlayerNews + Send + 'static,
    ) {
        self.spawn(move |daemon| Message::Player(Box::new(work(daemon))));
    }

    /// Looks at the session twice a second, and tells what is new. Ends with the window.
    pub(super) fn watch_player(&self) {
        let (daemon, mailbox, looks) = (
            self.daemon.clone(),
            self.mailbox.clone(),
            self.looks.clone(),
        );
        let alive = Arc::downgrade(&self.alive);
        std::thread::spawn(move || {
            let mut told = None;
            while alive.strong_count() > 0 {
                let read = looks.read(&*daemon);
                let new = Some(read.1.as_ref().ok().cloned());
                if looks.again.swap(false, Ordering::SeqCst) || told != new {
                    told = new;
                    mailbox.send(Message::Player(Box::new(PlayerNews::Heard(read))));
                }
                std::thread::sleep(LOOK_EVERY);
            }
        });
        let (mailbox, looks) = (self.mailbox.clone(), self.looks.clone());
        let alive = Arc::downgrade(&self.alive);
        std::thread::spawn(move || {
            let mut silent = false;
            for beat in 1_u32.. {
                std::thread::sleep(LOOK_EVERY);
                if alive.strong_count() == 0 {
                    return;
                }
                let now = looks.silence() >= SILENCE;
                if now && !silent {
                    mailbox.send(Message::Player(Box::new(PlayerNews::Silent)));
                }
                silent = now;
                if beat.is_multiple_of(BEAT) {
                    mailbox.send(Message::Player(Box::new(PlayerNews::Beat)));
                }
            }
        });
    }

    pub(super) fn player_news(&mut self, news: PlayerNews) {
        match news {
            PlayerNews::Heard(read) => self.hear(read),
            PlayerNews::Silent => {
                self.player.silence();
                self.looks.again.store(true, Ordering::SeqCst);
            }
            PlayerNews::Beat => {
                self.read_reports();
                self.read_opinion();
            }
            PlayerNews::Did(turn, answer, read) => {
                if self.player.turn == turn {
                    self.player.busy = false;
                    self.player.error = None;
                    if let Err(error) = &answer {
                        self.refused(error);
                    }
                }
                self.hear(read);
            }
            PlayerNews::Sought(turn, answer, read) => {
                let next = (self.player.seek_turn == turn).then(|| {
                    let refusal = answer.err();
                    self.player.sought(refusal.as_ref(), &self.text)
                });
                self.hear(read);
                // The next position was meant for this track, not for one that follows it.
                if let Some(Some(next)) = next
                    && self.player.seek_turn == turn
                {
                    self.seek(next);
                }
            }
            PlayerNews::Chose(turn, answer, read) => {
                if self.player.turn == turn {
                    self.player.busy = false;
                    match &answer {
                        Ok(_) => self.player.outputs.reset = false,
                        Err(error) => {
                            let told = told_code(error, &self.text);
                            self.player.outputs.refused = Some(told);
                        }
                    }
                }
                self.hear(read);
                self.list_outputs();
            }
            PlayerNews::Started(turn, answer, read) => {
                // What plays now is the radio that was asked for: it keeps what is told of it.
                self.hear(read);
                if self.player.start_turn == turn {
                    self.player.start.busy = false;
                    let (told, remedy) = match &answer {
                        Ok(_) => ("playback.selection.started", None),
                        Err(error) => start_trouble(error),
                    };
                    self.player.start.told = Some(told);
                    self.player.start.remedy = remedy;
                }
            }
            PlayerNews::Outputs(answer) => {
                let instance = self.player.session();
                let instance = instance.map(|session| session.instance_id.clone());
                match answer {
                    Ok((from, list)) => {
                        if instance.is_none_or(|instance| instance == from) {
                            self.player.outputs.list = list;
                            self.player.outputs.error = None;
                        }
                    }
                    Err(error) => {
                        self.player.outputs.error = Some(told_code(&error, &self.text));
                    }
                }
            }
            PlayerNews::Described(key, answer) => {
                // The title is then said to be unknown.
                if let Ok(rows) = answer {
                    self.player.take_description(&key, rows);
                }
            }
            PlayerNews::Reports(reports) => self.player.take_reports(reports),
            PlayerNews::Opinion(turn, observed, answer) => {
                self.player.feedback.take(turn, &observed, answer);
            }
            PlayerNews::Felt(click, answer) => {
                self.player.feedback.sent(&click, answer);
                self.send_opinion();
            }
            PlayerNews::Pressed(ask, id, answer, read) => self.pressed(&ask, id, answer, read),
            PlayerNews::Queue(news) => self.queue_news(news),
            PlayerNews::Settings(turn, news) => self.radio_news(turn, news),
            PlayerNews::Saved(outcome, cleared) => self.saved_session(outcome, cleared),
            PlayerNews::Looked(read) => self.looked_again(read),
            PlayerNews::Snapshots(turn, news) => self.snapshot_news(turn, news),
            PlayerNews::Radio(answer, read) => {
                self.player.radio_starting = false;
                self.hear(read);
                match answer {
                    Ok(()) => self.say(self.text.get("playback.selection.started")),
                    Err(key) => self.complain(self.text.get(key)),
                }
            }
        }
    }

    pub(super) fn hear(&mut self, (ticket, answer): Read) {
        let news = self.player.hear(ticket, answer.ok(), Instant::now());
        if !self.player.is_fresh() {
            self.looks.again.store(true, Ordering::SeqCst);
        }
        if news.moved || news.back {
            self.read_reports();
            self.read_opinion();
        }
        if news.restarted {
            self.list_outputs();
        }
        self.describe(false);
        self.follow_queue();
    }

    /// Asks for the title of what plays, where the player does not know it.
    fn describe(&mut self, again: bool) {
        let Some(params) = self.player.describe(again) else {
            return;
        };
        let key = self.player.described.clone();
        self.tell_player(move |daemon| {
            let answer = daemon.call("playback.describeOccurrences", params);
            let answer = answer.and_then(|answer| Description::read_all(answer).map_err(malformed));
            PlayerNews::Described(key, answer)
        });
    }

    fn read_reports(&self) {
        let session = self.player.session();
        let session = session.filter(|session| session.current.is_some());
        let Some(session) = session.filter(|_| self.player.is_fresh()) else {
            return;
        };
        let params = json!({ "schemaVersion": 1, "sessionId": session.session_id });
        self.tell_player(move |daemon| {
            let answer = daemon.call("playback.listLiveReports", params);
            // They are told of in passing: without them there is nothing to do.
            let reports = answer.unwrap_or_default()["data"]["reports"].take();
            PlayerNews::Reports(serde_json::from_value(reports).unwrap_or_default())
        });
    }

    fn read_opinion(&mut self) {
        let session = self.player.session().cloned();
        let session = session.filter(|session| session.current.is_some());
        let Some(session) = session.filter(|_| self.player.is_fresh()) else {
            return;
        };
        let Some(turn) = self.player.feedback.read() else {
            return;
        };
        self.tell_player(move |daemon| {
            let params = json!({
                "schemaVersion": 1, "expectedSessionId": session.session_id,
                "occurrenceId": session.occurrence(),
            });
            let answer = daemon.call("playback.getFeedback", params);
            PlayerNews::Opinion(turn, session, answer)
        });
    }

    fn send_opinion(&mut self) {
        if let Some(click) = self.player.feedback.next_click() {
            self.tell_player(move |daemon| {
                let answer = daemon.call("playback.setFeedback", click.params());
                PlayerNews::Felt(click, answer)
            });
        }
    }

    pub(super) fn list_outputs(&mut self) {
        self.player.outputs.asked = Some(Instant::now());
        self.tell_player(|daemon| PlayerNews::Outputs(outputs(daemon)));
    }

    /// While the outputs are shown they are looked up again every second. Returns when next.
    pub(super) fn outputs_due(&mut self) -> Option<Duration> {
        if !self.player.outputs.open || !self.player.is_fresh() {
            return None;
        }
        let asked = self.player.outputs.asked;
        let since = asked.map_or(OUTPUTS_EVERY, |asked| asked.elapsed());
        if since >= OUTPUTS_EVERY {
            self.list_outputs();
            return Some(OUTPUTS_EVERY);
        }
        Some(OUTPUTS_EVERY - since)
    }

    pub(super) fn show_outputs(&mut self, open: bool) {
        self.player.outputs.open = open;
        if open {
            self.list_outputs();
        }
    }

    fn refused(&mut self, error: &RpcError) {
        if is_conflict(error) {
            // The session that comes with the answer shows what it is now.
            return;
        }
        let code = error_code(error);
        let key = if code.contains("PERSISTENCE_FAILED") {
            "playback.command_error.persistence"
        } else if code.contains("BACK_UNAVAILABLE") {
            let session = self.player.session();
            let reason =
                session.and_then(|session| session.playback.back_unavailable_reason.as_deref());
            reason.unwrap_or("playback.error.BACK_UNAVAILABLE")
        } else {
            "playback.command_error"
        };
        self.player.error = Some(key.to_owned());
    }

    /// The parameters of a command for what plays now, if one can be given.
    pub(super) fn aimed(&self) -> Option<Value> {
        let session = self.player.session().filter(|_| self.player.is_fresh())?;
        let occurrence = session.occurrence()?;
        let more = json!({
            "expectedGenerationId": session.generation_id, "occurrenceId": occurrence,
        });
        Some(with(session.bound(), more))
    }

    fn control(&mut self, action: &'static str) {
        let Some(params) = self.aimed().filter(|_| !self.player.busy) else {
            return;
        };
        self.player.busy = true;
        self.player.error = None;
        let params = with(params, json!({ "action": action }));
        let (turn, looks) = (self.player.turn, self.looks.clone());
        self.tell_player(move |daemon| {
            let answer = daemon.call("playback.control", params);
            PlayerNews::Did(turn, answer, looks.read(daemon))
        });
    }

    fn seek(&mut self, position: u64) {
        let Some(params) = self.aimed() else {
            return;
        };
        let params = with(params, json!({ "positionMs": position }));
        let (turn, looks) = (self.player.seek_turn, self.looks.clone());
        self.tell_player(move |daemon| {
            let answer = daemon.call("playback.seek", params);
            PlayerNews::Sought(turn, answer, looks.read(daemon))
        });
    }

    fn choose_output(&mut self, id: &str) {
        let session = self.player.session().filter(|_| self.player.is_ready());
        let Some(session) = session else { return };
        let params = with(
            session.bound(),
            json!({
                "expectedOutputRevision": session.output.revision,
                "expectedGenerationId": session.generation_id, "outputId": id,
                "replaceInvalidConfig": self.player.outputs.reset,
            }),
        );
        self.player.busy = true;
        self.player.outputs.refused = None;
        let (turn, looks) = (self.player.turn, self.looks.clone());
        self.tell_player(move |daemon| {
            let answer = daemon.call("playback.selectOutput", params);
            PlayerNews::Chose(turn, answer, looks.read(daemon))
        });
    }

    fn play_something(&mut self) {
        if self.player.start.busy || !self.player.is_fresh() {
            return;
        }
        self.player.start_turn += 1;
        self.player.start.busy = true;
        self.player.start.told = Some("playback.selection.starting");
        self.player.start.remedy = None;
        let (turn, looks) = (self.player.start_turn, self.looks.clone());
        self.tell_player(move |daemon| {
            let answer = daemon.call("playback.startSelection", json!({ "schemaVersion": 1 }));
            PlayerNews::Started(turn, answer, looks.read(daemon))
        });
    }

    /// Looks at everything again.
    fn refresh_player(&mut self) {
        let looks = self.looks.clone();
        self.tell_player(move |daemon| PlayerNews::Heard(looks.read(daemon)));
        self.describe(true);
        self.reload_servers();
        self.list_outputs();
        self.read_opinion();
    }

    pub(super) fn play(&mut self, act: Do) {
        match act {
            Do::Control(action) => self.control(action),
            Do::Seek(position) => {
                if self.player.seeks()
                    && let Some(position) = self.player.seek_to(position)
                {
                    self.seek(position);
                }
            }
            Do::Scrub(position) => self.player.scrub(position),
            Do::PlaySomething => self.play_something(),
            Do::ShowOutputs(open) => self.show_outputs(open),
            Do::ListOutputs => self.list_outputs(),
            Do::ResetOutput => self.player.outputs.reset = true,
            Do::ChooseOutput(id) => self.choose_output(&id),
            Do::ShowPlaying => self.go_playing(),
            Do::ShowLibrary => self.show_library(),
            Do::Guide(shown) => self.player.guide(shown),
            Do::Refresh => self.refresh_player(),
            Do::Feel(opinion) => self.feel(opinion),
            Do::Play(item) => self.play_item(item),
            Do::Preview(item) => {
                if let Some(source) = self.source(&item) {
                    self.press(Ask::Preview(source), item.id);
                }
            }
            Do::Queue(item) => {
                if let Some(source) = self.source(&item) {
                    self.press(Ask::Queue(vec![source]), item.id);
                }
            }
            Do::QueueSelection => {
                let (selection, items) = self.selection();
                let items: Vec<Item> = selection.of(items).cloned().collect();
                let sources: Option<Vec<Source>> =
                    items.iter().map(|item| self.source(item)).collect();
                if let Some(sources) = sources
                    && (1..=QUEUE_AT_ONCE).contains(&sources.len())
                    && items.iter().all(|item| item.kind == "Audio")
                {
                    self.press(Ask::Queue(sources), String::new());
                }
            }
            Do::ShowSettings => {
                self.settings_wanted = true;
                self.go_playing();
            }
            Do::Set(set) => self.set_radio(set),
            Do::Keep(act) => self.keep(act),
            Do::RetryRadio => self.retry_radio(),
            Do::RetryQueue => self.retry_queue(),
            Do::TurnQueue(section, next) => self.turn_queue(section, next),
            Do::EditQueue(occurrence, edit) => self.edit_queue(&occurrence, edit),
            Do::Radio(item) => self.radio_from(item),
        }
    }

    /// Leaves the queue for the library.
    pub(super) fn show_library(&mut self) {
        self.player.shown = false;
        self.settings_wanted = false;
        self.queue.close();
        self.close_radio();
        self.close_snapshots();
    }

    /// Makes the player the destination, as a device could be, and then shows the queue.
    fn go_playing(&mut self) {
        // Without a device chosen it already is.
        if self.desk.devices.selected_path.is_none() && !self.desk.is_going() {
            return self.show_playing();
        }
        self.go_to(Going::To(Place::Playback));
    }

    /// The queue takes the place of the library.
    pub(super) fn show_playing(&mut self) {
        if !std::mem::replace(&mut self.player.shown, true) {
            self.open_radio();
            self.open_snapshots();
        } else if std::mem::take(&mut self.settings_wanted) {
            self.radio.focus = Some(Focus::Add);
        }
        self.follow_queue();
    }

    fn feel(&mut self, opinion: Opinion) {
        let Some(session) = self.player.session().cloned() else {
            return;
        };
        if self.player.is_fresh() && self.player.feedback.click(session, opinion) {
            self.send_opinion();
        }
    }

    /// The server of an item: its own, or the one browsed.
    fn server_of(&self, item: &Item) -> Option<String> {
        let own = item.server_id.clone();
        own.or_else(|| self.server().map(str::to_owned))
    }

    fn source(&self, item: &Item) -> Option<Source> {
        let (server_id, track_id) = (self.server_of(item)?, item.id.clone());
        Some(Source {
            server_id,
            track_id,
        })
    }

    fn play_item(&mut self, item: Item) {
        let Some(server) = self.server_of(&item) else {
            return;
        };
        let id = item.id.clone();
        let ask = match item.kind {
            "MusicAlbum" | "Book" => Ask::Album(server, item.id),
            "Playlist" => Ask::Playlist(server, item.id),
            "PodcastEpisode" => Ask::Episode(server, item.id),
            _ => Ask::Track(Source {
                server_id: server,
                track_id: item.id,
            }),
        };
        self.press(ask, id);
    }

    fn press(&mut self, ask: Ask, id: String) {
        if !self.player.pressed.insert((ask.press(), id.clone())) {
            return;
        }
        let looks = self.looks.clone();
        self.tell_player(move |daemon| {
            // What is seen may be half a second old: it is for the session as it is now.
            let (ticket, session) = looks.read(daemon);
            let session = match session {
                Ok(session) => session,
                Err(error) => {
                    return PlayerNews::Pressed(ask, id, Err(error.clone()), (ticket, Err(error)));
                }
            };
            let (method, params) = ask.call(&session);
            let answer = daemon.call(method, params).map(|_| ());
            PlayerNews::Pressed(ask, id, answer, looks.read(daemon))
        });
    }

    fn pressed(&mut self, ask: &Ask, id: String, answer: Result<(), RpcError>, read: Read) {
        self.player.pressed.remove(&(ask.press(), id));
        let known = read.1.is_ok();
        self.hear(read);
        if let Ask::Queue(sources) = ask {
            return self.queued(sources.len(), answer, known);
        }
        let Err(error) = answer else { return };
        // Another album was asked for before this one was ready.
        if error_code(&error) == "ALBUM_SUPERSEDED" {
            return;
        }
        if let Ask::Episode(..) = ask {
            let key = if error.data["errorCode"] == "PROVIDER_FORBIDDEN" {
                "library.podcast.permission"
            } else if error.code == json!(-4) {
                "library.podcast.stale"
            } else {
                "library.podcast.unavailable"
            };
            return self.complain(self.text.get(key));
        }
        self.complain(describe_error(&error, &self.text));
    }

    fn queued(&mut self, count: usize, answer: Result<(), RpcError>, known: bool) {
        let count = count.to_string();
        let values = [("count", &*count)];
        match answer {
            Ok(()) if known => self.say(self.text.with("playback.queue_add_success", &values)),
            Ok(()) => {
                let key = "playback.queue.added_refresh_failed";
                self.complain(self.text.with(key, &values));
            }
            Err(error) => {
                let key = if is_conflict(&error) {
                    if known {
                        "playback.queue.conflict"
                    } else {
                        "playback.queue.conflict_refresh_failed"
                    }
                } else if error_code(&error) == "QUEUE_LIMIT_EXCEEDED" {
                    "playback.queue.limit_exceeded"
                } else {
                    "playback.command_error"
                };
                self.complain(self.text.get(key));
            }
        }
    }

    fn radio_from(&mut self, item: Item) {
        let kind = match item.kind {
            "MusicArtist" => "artist",
            "Playlist" => "playlist",
            _ => "genre",
        };
        let Some(server) = self.server_of(&item) else {
            return;
        };
        if std::mem::replace(&mut self.player.radio_starting, true) {
            return;
        }
        self.say(self.text.get("playback.selection.starting"));
        let source = json!({ "serverId": server, "kind": kind, "ref": item.id });
        let looks = self.looks.clone();
        self.tell_player(move |daemon| {
            let answer = start_radio(daemon, &source);
            if let Err(key) = answer {
                ui_log(&format!("Could not start a radio: {key}"));
            }
            PlayerNews::Radio(answer, looks.read(daemon))
        });
    }

    /// Whether the playlists shown can be played: those of a music server.
    pub(super) fn plays_playlists(&self) -> bool {
        self.library.mode == Some(Mode::Playlists)
            && self.library.content == crate::state::library::Content::Music
    }
}
