//! The playback bar: what it tells of the session, and what the user is doing with it.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use super::feedback::Feedback;
use super::session::{Heard, Link, Output, Session, Source, Store};
use crate::client::RpcError;
use crate::text::Strings;

/// Between two looks, the position goes on by itself for so long at most.
const AHEAD: u64 = 750;

/// What the daemon knows about one place in the queue.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Description {
    pub occurrence_id: String,
    pub source: Source,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub status: String,
}

impl Description {
    pub fn read_all(mut answer: Value) -> Result<Vec<Description>, String> {
        let rows = answer["data"]["occurrences"].take();
        serde_json::from_value(rows).map_err(|error| error.to_string())
    }
}

/// How one report of what was heard fares.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub occurrence_id: String,
    pub server_id: String,
    pub status: String,
}

/// What a button beside an item starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Press {
    Play,
    Preview,
    Queue,
}

/// The button of a problem with starting a radio leads to what is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remedy {
    Settings,
    Output,
}

/// The outputs there are, and which one is wanted.
#[derive(Debug, Default)]
pub struct Outputs {
    pub list: Vec<Output>,
    pub error: Option<String>,
    /// Why the last choice was refused.
    pub refused: Option<String>,
    pub open: bool,
    /// The next choice replaces a setting that cannot be read.
    pub reset: bool,
    pub asked: Option<Instant>,
}

/// Where the user puts the track.
#[derive(Debug, Default)]
pub struct Seek {
    /// Shown in place of the position until the track is there.
    pub preview: Option<u64>,
    /// The one asked for now, and the one to ask for next.
    pub sent: Option<u64>,
    next: Option<u64>,
    /// The user is dragging it.
    held: bool,
    pub error: Option<String>,
}

/// A radio being started, or what came of it.
#[derive(Debug, Default)]
pub struct Start {
    pub busy: bool,
    /// What to say, by its key.
    pub told: Option<&'static str>,
    pub remedy: Option<Remedy>,
}

#[derive(Debug, Default)]
pub struct Player {
    store: Store,
    /// When the position was heard.
    since: Option<Instant>,
    /// Counts what makes the answer to an earlier command outdated.
    pub turn: u64,
    pub busy: bool,
    pub error: Option<String>,
    pub start: Start,
    pub start_turn: u64,
    pub seek: Seek,
    pub seek_turn: u64,
    pub outputs: Outputs,
    pub feedback: Feedback,
    pub description: Option<Description>,
    /// What the description was asked for with.
    pub described: Vec<String>,
    pub reports: Vec<Report>,
    /// Whether the messages are shown, once the user has said so.
    guidance: Option<bool>,
    guided: String,
    /// What was pressed beside an item, until something comes of it.
    pub pressed: HashSet<(Press, String)>,
    pub radio_starting: bool,
    /// The queue is shown in place of the library.
    pub shown: bool,
}

/// What follows from an answer about the session.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct News {
    /// Something else plays, by someone else or in another place.
    pub moved: bool,
    /// And it is another track, not the same one started or placed anew.
    pub other: bool,
    /// The daemon was started again.
    pub restarted: bool,
    /// It can be relied on again.
    pub back: bool,
    pub lost: bool,
}

impl Player {
    pub fn session(&self) -> Option<&Arc<Session>> {
        self.store.session()
    }

    pub fn is_fresh(&self) -> bool {
        self.store.is_fresh()
    }

    pub fn link(&self) -> Link {
        self.store.link()
    }

    pub fn is_starting_any(&self) -> bool {
        !self.pressed.is_empty()
    }

    /// Whether a command can be given.
    pub fn is_ready(&self) -> bool {
        self.is_fresh() && !self.busy
    }

    pub fn hear(&mut self, ticket: u64, answer: Option<Session>, now: Instant) -> News {
        let was_fresh = self.is_fresh();
        let heard = self.store.hear(ticket, answer);
        let mut news = News::default();
        match heard {
            Heard::Late => return news,
            Heard::Failed => {
                news.lost = was_fresh;
                if was_fresh {
                    self.lose();
                }
                return news;
            }
            Heard::Same => {}
            Heard::New(before) => {
                self.since = Some(now);
                let next = self.session().expect("one was just heard").clone();
                let before = before.as_deref();
                news.moved = before.is_none_or(|before| before.seat() != next.seat());
                news.restarted = before.is_none_or(|before| before.instance_id != next.instance_id);
                news.other = before.is_none_or(|before| before.track() != next.track());
                if news.moved {
                    self.move_on(next.is_radio());
                }
                if news.other {
                    self.leave_track();
                }
                if news.restarted {
                    self.outputs.list.clear();
                    self.outputs.reset = false;
                }
            }
        }
        news.back = !was_fresh;
        if news.back {
            self.since = Some(now);
        }
        self.settle_seek();
        news
    }

    pub fn silence(&mut self) -> bool {
        let new = self.store.silence();
        if new {
            self.lose();
        }
        new
    }

    /// Nothing asked for before counts any more, but what failed is still told.
    fn lose(&mut self) {
        self.turn += 1;
        self.busy = false;
        self.seek_turn += 1;
        self.seek = Seek::default();
        self.feedback.reset(true);
    }

    fn move_on(&mut self, to_radio: bool) {
        self.turn += 1;
        self.busy = false;
        self.error = None;
        self.outputs.refused = None;
        // The radio being started is what plays now: what is told of it still counts.
        if !(self.start.busy && to_radio) {
            self.start_turn += 1;
            self.start = Start::default();
        }
    }

    /// What concerns the track does not concern the next one.
    fn leave_track(&mut self) {
        self.seek_turn += 1;
        self.seek = Seek::default();
        self.reports.clear();
        self.description = None;
        self.feedback.reset(false);
    }

    /// The position now. It goes on between two looks, but not far.
    pub fn position(&self, now: Instant) -> u64 {
        let Some(session) = self.session() else {
            return 0;
        };
        let since = self.since.map_or(Duration::ZERO, |since| now - since);
        let more = if self.advances() {
            (since.as_millis() as u64).min(AHEAD)
        } else {
            0
        };
        let position = session.position_ms + more;
        position.min(session.playback.duration_ms.unwrap_or(u64::MAX))
    }

    pub fn advances(&self) -> bool {
        self.is_fresh()
            && self.session().is_some_and(|session| {
                session.playback.status == "active" && session.playback.pending_seek.is_none()
            })
    }

    pub fn seeks(&self) -> bool {
        self.is_fresh()
            && self.session().is_some_and(|session| {
                session.playback.seek.available
                    && session.playback.duration_ms.is_some_and(|all| all > 0)
            })
    }

    /// The track will be put here once the user lets go.
    pub fn scrub(&mut self, position: u64) {
        self.seek.held = true;
        self.seek.preview = Some(position);
    }

    /// The position to ask for now, if none is being asked for. The last one wanted goes next.
    pub fn seek_to(&mut self, position: u64) -> Option<u64> {
        self.seek.held = false;
        self.seek.preview = Some(position);
        self.seek.error = None;
        if self.seek.sent.is_some() {
            self.seek.next = Some(position);
            return None;
        }
        self.seek.sent = Some(position);
        Some(position)
    }

    /// The position asked for was taken or refused; returns the next one to ask for.
    pub fn sought(&mut self, refusal: Option<&RpcError>, text: &Strings) -> Option<u64> {
        let sent = self.seek.sent.take();
        let next = self.seek.next.take();
        if let Some(refusal) = refusal {
            self.seek.error = Some(told_code(refusal, text));
            if is_conflict(refusal) {
                self.seek.preview = None;
                return None;
            }
        }
        let next = next.filter(|next| Some(*next) != sent);
        self.seek.sent = next;
        self.settle_seek();
        next
    }

    /// The track is where it was put, or will not be.
    fn settle_seek(&mut self) {
        let pending = self.session().is_some_and(|session| {
            let outcome = session.playback.seek_outcome.as_ref();
            session.playback.pending_seek.is_some()
                || outcome.is_some_and(|outcome| outcome.status == "pending")
        });
        if self.seek.sent.is_none() && !pending && !self.seek.held {
            self.seek.preview = None;
        }
    }

    /// Whether what plays is no longer where it came from.
    fn source_is_gone(&self, session: &Session) -> bool {
        session.is_main()
            && (session
                .main_current
                .as_ref()
                .is_some_and(|main| main.availability.as_deref() == Some("notConfigured"))
                || self
                    .description
                    .as_ref()
                    .is_some_and(|row| row.status == "sourceUnavailable"))
    }

    fn output_is_gone(&self, session: &Session) -> bool {
        let output = &session.output;
        let there = output
            .selected
            .as_ref()
            .is_some_and(|output| output.available);
        !there || output.pending.is_some()
    }

    /// Whether playing can go on from here.
    pub fn resumes(&self) -> bool {
        self.session()
            .is_some_and(|session| !self.source_is_gone(session) && !self.output_is_gone(session))
    }

    pub fn title(&self, text: &Strings) -> String {
        let current = self.session().filter(|session| session.current.is_some());
        let Some(session) = current else {
            return text.get("playback.nothing_selected");
        };
        let metadata = session.playback.metadata.as_ref();
        let title = metadata.and_then(|metadata| metadata.title.clone());
        let title = title.or_else(|| self.description.as_ref()?.title.clone());
        title.unwrap_or_else(|| text.get("playback.unknown_track"))
    }

    pub fn artist(&self) -> Option<String> {
        let metadata = self.session()?.playback.metadata.as_ref();
        let artist = metadata.and_then(|metadata| metadata.artist.clone());
        artist.or_else(|| self.description.as_ref()?.artist.clone())
    }

    /// Whether the title in the bar is what it should be.
    pub fn is_described(&self) -> bool {
        let metadata = self
            .session()
            .is_some_and(|session| session.playback.metadata.is_some());
        let row = self.description.as_ref();
        metadata || row.is_some_and(|row| row.status == "available")
    }

    fn transport(session: &Session) -> String {
        let output = session.output.error.as_ref();
        match output.or(session.playback.error.as_ref()) {
            Some(fault) => format!("playback.error.{}", fault.code),
            None => format!("playback.status.{}", session.playback.status),
        }
    }

    /// What there is to say of what plays.
    pub fn status(&self, text: &Strings) -> String {
        let link = self.link();
        let connection = (link != Link::Fresh).then(|| text.get(link.key()));
        let Some(session) = self.session() else {
            return connection.unwrap_or_default();
        };
        let mut status = if session.current.is_none() {
            text.get("playback.idle_guidance")
        } else if self.source_is_gone(session) {
            text.get("playback.queue.source_unavailable")
        } else if self.output_is_gone(session) && session.output.error.is_none() {
            text.get("playback.output.choose")
        } else {
            let status = text.get(&Player::transport(session));
            if session.mode == "preview" {
                text.with("playback.status.preview", &[("status", &status)])
            } else {
                status
            }
        };
        let quality = session.playback.selected_quality.as_ref();
        if let Some(quality) = quality.filter(|quality| quality.reduced) {
            let reason = quality.reason.as_deref();
            let reason = reason.unwrap_or("reducedBufferPressure");
            status = format!(
                "{status} · {}",
                text.get(&format!("playback.quality.{reason}"))
            );
        }
        connection.unwrap_or(status)
    }

    /// What there is to say of moving the track.
    pub fn seek_status(&self, text: &Strings) -> Option<String> {
        if let Some(error) = &self.seek.error {
            return Some(error.clone());
        }
        let session = self.session()?;
        let playback = &session.playback;
        let outcome = playback.seek_outcome.as_ref();
        let outcome = outcome.map(|outcome| &*outcome.status);
        let key = if self.seek.sent.is_some()
            || playback.pending_seek.is_some()
            || outcome == Some("pending")
        {
            "playback.seek.pending"
        } else if outcome == Some("failed") {
            "playback.seek.failed"
        } else if session.current.is_some() && self.is_fresh() && !playback.seek.available {
            let reason = playback.seek.reason.as_deref();
            reason.unwrap_or("playback.seek.unavailable")
        } else {
            return None;
        };
        Some(text.get(key))
    }

    /// What went wrong with a command or with the progress of a book.
    pub fn failure(&self, text: &Strings) -> Option<String> {
        let progress = self.session().filter(|session| session.is_main());
        let progress = progress.filter(|session| session.current.is_some());
        let progress = progress.and_then(|session| session.continuity_status.as_ref());
        let progress = progress.map(|status| format!("playback.book_progress.{status}"));
        let command = self.error.clone();
        let parts: Vec<String> = [command, progress]
            .into_iter()
            .flatten()
            .map(|key| text.get(&key))
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    /// Why Back can or cannot be pressed.
    pub fn back_help(&self) -> &str {
        match self.session() {
            Some(session) if session.playback.can_go_back => "playback.back_help",
            Some(session) => {
                let reason = session.playback.back_unavailable_reason.as_deref();
                reason.unwrap_or("playback.back_unavailable")
            }
            None => "playback.back_unavailable",
        }
    }

    /// The status is worth showing without being asked for.
    fn status_matters(&self) -> bool {
        let Some(session) = self.session() else {
            return true;
        };
        let playback = &session.playback;
        !self.is_fresh()
            || session.current.is_none()
            || self.source_is_gone(session)
            || self.output_is_gone(session)
            || self.start.told.is_some()
            || session.mode == "preview"
            || session.output.error.is_some()
            || playback.error.is_some()
            || playback.status == "loading"
            || session.state == "buffering"
    }

    pub fn feedback_matters(&self) -> bool {
        let current = self
            .session()
            .is_some_and(|session| session.current.is_some());
        current && self.feedback.wants_attention()
    }

    /// Whether the messages are shown. What the user said holds until there is something new.
    pub fn guides(&mut self, told: &[Option<String>]) -> bool {
        let matters = self.status_matters();
        let told = format!("{matters}{told:?}");
        if self.guided != told {
            self.guided = told;
            self.guidance = None;
        }
        self.guidance.unwrap_or(
            matters
                || self.feedback_matters()
                || self.start.told.is_some()
                || self.seek_status(&Strings::ENGLISH).is_some()
                || self.failure(&Strings::ENGLISH).is_some(),
        )
    }

    pub fn guide(&mut self, shown: bool) {
        self.guidance = Some(shown);
    }

    /// Whether looking again could tell more.
    pub fn wants_refresh(&self) -> bool {
        let current = self
            .session()
            .is_some_and(|session| session.current.is_some());
        !self.is_fresh() || current && (self.feedback.needs_refresh() || !self.is_described())
    }

    /// What to ask for the title with, if that is not what was asked with last.
    pub fn describe(&mut self, again: bool) -> Option<Value> {
        let session = self.session()?.clone();
        let current = session.current.as_ref()?;
        if !session.is_main() {
            return None;
        }
        let key = vec![
            session.instance_id.clone(),
            session.session_id.clone(),
            session.queue_revision.clone(),
            session.generation_id.clone(),
            current.occurrence_id.clone(),
            session.playback.metadata.is_some().to_string(),
        ];
        if key == self.described && !again {
            return None;
        }
        self.described = key;
        Some(json!({
            "schemaVersion": 1, "sessionId": session.session_id,
            "expectedQueueRevision": session.queue_revision,
            "occurrenceIds": [current.occurrence_id],
        }))
    }

    pub fn take_description(&mut self, key: &[String], rows: Vec<Description>) {
        if self.described != key {
            return;
        }
        let current = self.session().and_then(|session| session.current.clone());
        self.description = rows.into_iter().find(|row| {
            current.as_ref().is_some_and(|current| {
                current.occurrence_id == row.occurrence_id && current.source == row.source
            })
        });
    }

    /// The last reports of what plays.
    pub fn take_reports(&mut self, reports: Vec<Report>) {
        let Some(current) = self.session().and_then(|session| session.current.clone()) else {
            return;
        };
        let mut reports = reports;
        reports.retain(|report| {
            report.occurrence_id == current.occurrence_id
                && report.server_id == current.source.server_id
        });
        reports.truncate(3);
        self.reports = reports;
    }
}

/// The name of what the daemon refused with.
pub fn error_code(error: &RpcError) -> &str {
    error.data["code"].as_str().unwrap_or_default()
}

/// The session was not what the command was given for.
pub fn is_conflict(error: &RpcError) -> bool {
    let code = error_code(error);
    code.contains("CONFLICT")
        || code.contains("MISMATCH")
        || matches!(code, "OCCURRENCE_NOT_UPCOMING" | "INVALID_CURSOR")
        // Other refusals come with this number too, but they have a name.
        || error.code == json!(409) && code.is_empty()
}

/// The catalogue has a sentence for many of the codes.
pub fn told_code(error: &RpcError, text: &Strings) -> String {
    let key = format!("playback.error.{}", error_code(error));
    let told = text.get(&key);
    if told == key {
        text.get("playback.command_error")
    } else {
        told
    }
}

/// Why a radio could not be started, and what to do about it.
pub fn start_trouble(error: &RpcError) -> (&'static str, Option<Remedy>) {
    let code = match error_code(error) {
        "" => &error.message,
        code => code,
    };
    let known = [
        ("OUTPUT_", "playback.output.choose", Some(Remedy::Output)),
        (
            "PLAYBACK_SELECTION_CANCELLED",
            "playback.selection.cancelled",
            None,
        ),
        ("PLAYBACK_BUSY", "playback.selection.busy", None),
        (
            "PERSISTENCE_FAILED",
            "playback.command_error.persistence",
            None,
        ),
        (
            "SAVE_FAILED",
            "playback.selection.load_failed",
            Some(Remedy::Settings),
        ),
        (
            "PREPARATION_FAILED",
            "playback.selection.preparation_failed",
            Some(Remedy::Settings),
        ),
        (
            "PLAYBACK_SELECTION_EMPTY",
            "playback.selection.empty",
            Some(Remedy::Settings),
        ),
        (
            "NO_MUSIC_SERVER",
            "playback.selection.no_music_server",
            Some(Remedy::Settings),
        ),
        (
            "PLAYBACK_SELECTION_SETUP",
            "playback.selection.invalid",
            Some(Remedy::Settings),
        ),
    ];
    let known = known.into_iter().find(|(part, ..)| code.contains(part));
    known.map_or(
        ("playback.selection.unavailable", Some(Remedy::Settings)),
        |(_, key, remedy)| (key, remedy),
    )
}

/// `m:ss`
pub fn clock(ms: u64) -> String {
    let seconds = ms / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// What an output is, in one line.
pub fn describe_output(output: &Output, text: &Strings) -> String {
    let marks = [
        (output.is_default, "playback.output.default"),
        (!output.available, "playback.output.unavailable"),
        (
            output.identity_confidence == "unsupported",
            "playback.error.OUTPUT_SHARED_UNSUPPORTED",
        ),
        (
            output.identity_confidence == "fallback",
            "playback.output.fallback",
        ),
        (output.is_virtual, "playback.output.virtual"),
    ];
    let marks = marks.into_iter().filter(|(on, _)| *on);
    let names = [&output.display_name, &output.detail].map(Clone::clone);
    let parts = names.into_iter().filter(|part| !part.is_empty());
    let parts: Vec<String> = parts.chain(marks.map(|(_, key)| text.get(key))).collect();
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::super::session::tests::session;
    use super::*;

    const TEXT: Strings = Strings::ENGLISH;

    fn hearing(change: impl FnOnce(&mut Value)) -> (Player, Instant) {
        let mut player = Player::default();
        let now = Instant::now();
        player.hear(1, Some(session(1, change)), now);
        (player, now)
    }

    fn refusal(code: i64, name: &str) -> RpcError {
        RpcError {
            code: json!(code),
            message: "refused".into(),
            data: json!({ "code": name }),
        }
    }

    #[test]
    fn the_position_goes_on_between_two_looks_but_not_far() {
        let (player, now) = hearing(|_| {});
        let after = |ms| player.position(now + Duration::from_millis(ms));
        assert_eq!(
            (after(0), after(500), after(5000)),
            (30_000, 30_500, 30_750)
        );
        let (player, now) = hearing(|data| data["playback"]["status"] = "paused".into());
        assert_eq!(player.position(now + Duration::from_secs(5)), 30_000);
        let (player, now) = hearing(|data| data["playback"]["durationMs"] = 30_100.into());
        assert_eq!(player.position(now + Duration::from_secs(5)), 30_100);
    }

    #[test]
    fn a_lost_connection_stops_the_clock_and_starts_it_afresh() {
        let (mut player, now) = hearing(|_| {});
        assert!(player.silence());
        assert_eq!(player.position(now + Duration::from_secs(1)), 30_000);
        assert!(
            player
                .status(&TEXT)
                .starts_with("Playback status is out of date.")
        );
        let later = now + Duration::from_secs(9);
        assert!(player.hear(2, Some(session(1, |_| {})), later).back);
        assert_eq!(player.position(later), 30_000);
    }

    #[test]
    fn what_was_asked_of_one_track_is_nothing_to_the_next() {
        let (mut player, now) = hearing(|_| {});
        player.busy = true;
        player.error = Some("playback.command_error".into());
        let turn = player.turn;
        let still = session(2, |data| data["state"] = "paused".into());
        assert!(!player.hear(2, Some(still), now).moved);
        assert!(player.busy && player.turn == turn);
        let next = session(3, |data| data["generationId"] = "2".into());
        assert!(player.hear(3, Some(next), now).moved);
        assert!(!player.busy && player.turn != turn && player.error.is_none());
    }

    #[test]
    fn the_radio_being_started_is_still_told_of_when_it_plays() {
        let (mut player, now) = hearing(|_| {});
        player.start.busy = true;
        let radio = session(1, |data| {
            data["sessionId"] = "b".into();
            data["queueKind"] = "radio".into();
        });
        player.hear(2, Some(radio), now);
        assert!(player.start.busy);
        let other = session(1, |data| data["sessionId"] = "c".into());
        player.hear(3, Some(other), now);
        assert!(!player.start.busy);
    }

    #[test]
    fn positions_are_asked_for_one_at_a_time_and_the_last_one_stays() {
        let (mut player, _) = hearing(|_| {});
        assert_eq!(player.seek_to(10), Some(10));
        assert_eq!(player.seek_to(20), None);
        assert_eq!(player.seek_to(30), None);
        assert_eq!(player.sought(None, &TEXT), Some(30));
        assert_eq!(player.seek.preview, Some(30));
        assert_eq!(player.sought(None, &TEXT), None);
        assert_eq!(player.seek.preview, None);
        // The same place is not asked for twice.
        player.seek_to(40);
        player.seek_to(40);
        assert_eq!(player.sought(None, &TEXT), None);
        // Another track: what waits was not meant for it.
        player.seek_to(50);
        player.seek_to(60);
        let conflict = refusal(409, "GENERATION_CONFLICT");
        assert_eq!(player.sought(Some(&conflict), &TEXT), None);
        assert_eq!(player.seek.preview, None);
    }

    #[test]
    fn a_look_does_not_let_go_of_what_is_being_dragged() {
        let (mut player, now) = hearing(|_| {});
        player.scrub(70_000);
        player.hear(2, Some(session(2, |_| {})), now);
        assert_eq!(player.seek.preview, Some(70_000));
        assert_eq!(player.seek_to(70_000), Some(70_000));
        player.sought(None, &TEXT);
        assert_eq!(player.seek.preview, None);
    }

    #[test]
    fn the_same_track_elsewhere_keeps_what_waits() {
        let (mut player, now) = hearing(|_| {});
        player.seek_to(10);
        player.seek_to(20);
        let turn = player.seek_turn;
        let moved = session(2, |data| data["generationId"] = "2".into());
        let news = player.hear(2, Some(moved), now);
        assert!(news.moved && !news.other && player.seek_turn == turn);
        assert_eq!(player.sought(None, &TEXT), Some(20));
        let next = session(3, |data| {
            data["generationId"] = "3".into();
            data["current"]["occurrenceId"] = "other".into();
        });
        assert!(player.hear(3, Some(next), now).other);
        assert!(player.seek_turn != turn && player.seek.sent.is_none());
    }

    #[test]
    fn the_status_is_that_of_what_matters_most() {
        type Change = fn(&mut Value);
        let cases: [(Change, &str); 8] = [
            (|_| {}, "Playing"),
            (
                |data| data["current"] = Value::Null,
                "Play something to start Radio",
            ),
            (
                |data| data["mainCurrent"]["availability"] = "notConfigured".into(),
                "Unavailable source",
            ),
            (
                |data| data["output"]["selected"] = Value::Null,
                "Choose an audio output",
            ),
            (
                |data| data["output"]["error"] = json!({ "code": "OUTPUT_LOST" }),
                "Audio output was lost",
            ),
            (
                |data| data["playback"]["error"] = json!({ "code": "DECODE_FAILED" }),
                "Audio could not be decoded",
            ),
            (|data| data["mode"] = "preview".into(), "Preview · Playing"),
            (
                |data| {
                    data["playback"]["selectedQuality"] = json!({ "reduced": true });
                },
                "Playing · Quality reduced for connection stability",
            ),
        ];
        for (change, says) in cases {
            let (player, _) = hearing(change);
            let status = player.status(&TEXT);
            assert!(status.starts_with(says), "{status}");
        }
    }

    #[test]
    fn messages_stay_hidden_until_there_is_something_new() {
        let (mut player, _) = hearing(|_| {});
        assert!(!player.guides(&[]));
        player.guide(true);
        assert!(player.guides(&[]));
        assert!(!player.guides(&[Some("new".into())]));
        player.error = Some("playback.command_error".into());
        assert!(player.guides(&[Some("failed".into())]));
    }

    #[test]
    fn a_failed_start_names_what_is_missing() {
        for (code, key, remedy) in [
            (
                "OUTPUT_UNAVAILABLE",
                "playback.output.choose",
                Some(Remedy::Output),
            ),
            ("PLAYBACK_BUSY", "playback.selection.busy", None),
            (
                "PLAYBACK_SELECTION_EMPTY",
                "playback.selection.empty",
                Some(Remedy::Settings),
            ),
            (
                "SOMETHING",
                "playback.selection.unavailable",
                Some(Remedy::Settings),
            ),
        ] {
            assert_eq!(start_trouble(&refusal(-1, code)), (key, remedy));
        }
    }

    #[test]
    fn an_error_without_a_sentence_of_its_own_is_told_in_general() {
        assert_eq!(
            told_code(&refusal(-1, "SEEK_FAILED"), &TEXT),
            "The track could not be moved to that position."
        );
        let general = told_code(&refusal(-1, "NEW_CODE"), &TEXT);
        assert!(general.starts_with("The playback action failed."));
    }
}
