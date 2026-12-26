//! What the user thinks of the track that plays, as its server keeps it.

use std::collections::VecDeque;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use super::session::{Session, Source, new_id};
use crate::client::RpcError;

/// Clicks that can wait their turn.
const AT_MOST: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opinion {
    Like,
    Dislike,
    Neutral,
}

impl Opinion {
    pub fn wire(self) -> &'static str {
        match self {
            Opinion::Like => "like",
            Opinion::Dislike => "dislike",
            Opinion::Neutral => "neutral",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    session_id: String,
    logical_session_id: String,
    occurrence_id: String,
    source: Source,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct Capabilities {
    like: bool,
    dislike: bool,
    clear: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Operation {
    sequence: String,
    status: String,
    target: Target,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Known {
    target: Target,
    #[serde(default)]
    capabilities: Capabilities,
    preference: Option<String>,
    read_status: String,
    operation: Option<Operation>,
    #[serde(default)]
    rejected: bool,
}

/// One click, for what was playing then.
#[derive(Debug, Clone)]
pub struct Click {
    pub observed: Arc<Session>,
    pub value: Opinion,
    number: u64,
}

impl Click {
    pub fn params(&self) -> Value {
        json!({
            "schemaVersion": 1, "expectedSessionId": self.observed.session_id,
            "occurrenceId": self.observed.occurrence(), "operationId": new_id(),
            "value": self.value.wire(),
        })
    }
}

/// How a button of this looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub enabled: bool,
    pub on: bool,
}

#[derive(Debug, Default)]
pub struct Feedback {
    known: Option<Known>,
    /// Counts what makes earlier answers of no use.
    turn: u64,
    reading: bool,
    clicks: VecDeque<Click>,
    /// The turn and number of the click being sent.
    sending: Option<(u64, u64)>,
    count: u64,
    issue: Option<&'static str>,
    /// What this computer could not keep is told until something else is chosen.
    failure: Option<Operation>,
}

impl Target {
    fn is(&self, session: &Session) -> bool {
        let logical = session.radio.as_ref().map(|radio| &radio.logical_id);
        let current = session.current.as_ref();
        self.session_id == session.session_id
            && &self.logical_session_id == logical.unwrap_or(&session.session_id)
            && current.is_some_and(|current| {
                current.occurrence_id == self.occurrence_id && current.source == self.source
            })
    }
}

/// The data of an answer.
fn data<T: serde::de::DeserializeOwned>(answer: Result<Value, RpcError>) -> Result<T, RpcError> {
    answer.and_then(|mut answer| {
        serde_json::from_value(answer["data"].take()).map_err(|error| RpcError {
            code: Value::Null,
            message: error.to_string(),
            data: Value::Null,
        })
    })
}

impl Feedback {
    /// Something else plays, or the connection was lost. The buttons stay if it may still be the
    /// same.
    pub fn reset(&mut self, keep_buttons: bool) {
        self.turn += 1;
        self.reading = false;
        self.clicks.clear();
        self.issue = None;
        self.failure = None;
        match &mut self.known {
            Some(known) if keep_buttons => known.forget(),
            known => *known = None,
        }
    }

    fn waits(&self) -> bool {
        let sent_now = self.sending.is_some_and(|(turn, _)| turn == self.turn);
        !self.clicks.is_empty() || sent_now
    }

    /// Starts to read; the number goes with the answer.
    pub fn read(&mut self) -> Option<u64> {
        if self.reading || self.waits() {
            return None;
        }
        self.reading = true;
        Some(self.turn)
    }

    pub fn take(&mut self, turn: u64, observed: &Session, answer: Result<Value, RpcError>) {
        if self.turn != turn || !self.reading {
            return;
        }
        self.reading = false;
        match data::<Known>(answer) {
            Ok(mut known) => {
                if !known.target.is(observed) {
                    return;
                }
                if let (true, Some(before)) = (known.read_status == "unknown", &self.known) {
                    known.capabilities = before.capabilities;
                }
                if let Some(failure) = &self.failure {
                    known.operation = Some(failure.clone());
                }
                self.known = Some(known);
                self.issue = None;
            }
            Err(_) => {
                // What was read before says nothing about now.
                if let Some(known) = &mut self.known {
                    known.forget();
                }
                self.issue = Some("unknown");
            }
        }
    }

    /// Keeps a click until its turn. False if it does not count.
    pub fn click(&mut self, observed: Arc<Session>, value: Opinion) -> bool {
        if !self.mark(value, true).is_some_and(|mark| mark.enabled) {
            return false;
        }
        // An answer still to come was asked for before the click.
        self.reading = false;
        self.turn += u64::from(!self.waits());
        self.failure = None;
        self.issue = None;
        self.count += 1;
        let number = self.count;
        self.clicks.push_back(Click {
            observed,
            value,
            number,
        });
        true
    }

    /// The next click to send. They go one after the other, and none goes twice.
    pub fn next_click(&mut self) -> Option<Click> {
        if self.sending.is_some() {
            return None;
        }
        let click = self.clicks.pop_front()?;
        self.sending = Some((self.turn, click.number));
        Some(click)
    }

    pub fn sent(&mut self, click: &Click, answer: Result<Value, RpcError>) {
        let sent = self.sending.take();
        if sent != Some((self.turn, click.number)) || self.count != click.number {
            return;
        }
        match data::<Operation>(answer) {
            Ok(operation) => {
                if !operation.target.is(&click.observed) {
                    return;
                }
                if operation.sequence == "0" {
                    self.failure = Some(operation.clone());
                }
                if let Some(known) = &mut self.known {
                    known.operation = Some(operation);
                    if click.value != Opinion::Neutral {
                        known.rejected = click.value == Opinion::Dislike;
                    }
                }
            }
            Err(error) => {
                // An answer that was lost may hide that it was kept: it is read, not sent again.
                let refused = error.data["code"].is_string();
                self.issue = Some(if refused { "failed" } else { "ambiguous" });
            }
        }
    }

    /// How the button for this looks, if the server takes it.
    pub fn mark(&self, value: Opinion, fresh: bool) -> Option<Mark> {
        let known = self.known.as_ref()?;
        let can = match value {
            Opinion::Like => known.capabilities.like,
            Opinion::Dislike => known.capabilities.dislike,
            Opinion::Neutral => known.capabilities.clear,
        };
        let read = fresh && known.read_status == "known";
        can.then(|| Mark {
            enabled: read && self.clicks.len() + usize::from(self.sending.is_some()) < AT_MOST,
            on: read && known.preference.as_deref() == Some(value.wire()),
        })
    }

    /// The catalogue keys of what there is to say.
    pub fn status(&self, fresh: bool) -> Vec<String> {
        let state = if !fresh {
            Some("unknown")
        } else if self.waits() {
            Some("pending")
        } else {
            let loading = self.reading && self.known.is_none();
            self.issue.or(loading.then_some("loading"))
        };
        let known = self.known.as_ref();
        let read = known.map_or("unknown", |known| match &*known.read_status {
            "known" => known.preference.as_deref().unwrap_or("unknown"),
            other => other,
        });
        let operation = known.and_then(|known| known.operation.as_ref());
        let operation = operation.filter(|_| state.is_none());
        let rejected = known.is_some_and(|known| known.rejected);
        let parts = [
            Some(state.unwrap_or(read)),
            operation.map(|operation| &*operation.status),
            rejected.then_some("rejected"),
        ];
        let parts = parts.into_iter().flatten();
        parts
            .map(|part| format!("playback.feedback.{part}"))
            .collect()
    }

    /// Whether what there is to say should be seen without being asked for.
    pub fn wants_attention(&self) -> bool {
        let operation = self.known.as_ref().map(|known| known.operation.is_some());
        self.waits() || self.issue.is_some() || operation.unwrap_or(self.reading)
    }

    pub fn needs_refresh(&self) -> bool {
        let known = self.known.as_ref();
        self.issue.is_some()
            || known.is_some_and(|known| {
                let operation = known.operation.as_ref();
                known.read_status == "unknown"
                    || operation.is_some_and(|operation| {
                        matches!(&*operation.status, "failed" | "ambiguous" | "conflict")
                    })
            })
    }
}

impl Known {
    fn forget(&mut self) {
        self.preference = None;
        self.read_status = "unknown".into();
    }
}

#[cfg(test)]
mod tests {
    use super::super::session::tests::session;
    use super::*;

    fn target() -> Value {
        json!({ "sessionId": "a", "logicalSessionId": "a", "occurrenceId": "one",
                "source": { "serverId": "s", "trackId": "t" } })
    }

    fn view(preference: &str) -> Result<Value, RpcError> {
        Ok(json!({ "data": {
            "target": target(), "capabilities": { "like": true, "dislike": false, "clear": true },
            "preference": preference, "readStatus": "known", "operation": null, "rejected": false,
        } }))
    }

    fn operation(sequence: &str, status: &str) -> Result<Value, RpcError> {
        Ok(json!({ "data": { "sequence": sequence, "status": status, "target": target() } }))
    }

    fn refused(code: Value) -> Result<Value, RpcError> {
        Err(RpcError {
            code: json!(-1),
            message: String::new(),
            data: json!({ "code": code }),
        })
    }

    fn read() -> (Feedback, Arc<Session>) {
        let playing = Arc::new(session(1, |_| {}));
        let mut feedback = Feedback::default();
        let turn = feedback.read().unwrap();
        assert_eq!(feedback.status(true), ["playback.feedback.loading"]);
        assert!(feedback.wants_attention());
        feedback.take(turn, &playing, view("like"));
        (feedback, playing)
    }

    #[test]
    fn it_shows_what_the_server_says_and_can_do() {
        let (feedback, _) = read();
        assert_eq!(feedback.status(true), ["playback.feedback.like"]);
        assert!(!feedback.wants_attention() && !feedback.needs_refresh());
        let on = Mark {
            enabled: true,
            on: true,
        };
        assert_eq!(feedback.mark(Opinion::Like, true), Some(on));
        assert_eq!(feedback.mark(Opinion::Dislike, true), None);
        let off = Mark {
            enabled: false,
            on: false,
        };
        assert_eq!(feedback.mark(Opinion::Like, false), Some(off));
        assert_eq!(feedback.status(false), ["playback.feedback.unknown"]);
    }

    #[test]
    fn an_answer_about_something_else_is_dropped() {
        let (mut feedback, playing) = read();
        feedback.reset(false);
        let turn = feedback.read().unwrap();
        feedback.take(turn - 1, &playing, view("like"));
        assert_eq!(feedback.mark(Opinion::Like, true), None);
        let other = session(2, |data| data["current"]["occurrenceId"] = "two".into());
        feedback.take(turn, &other, view("like"));
        assert_eq!(feedback.mark(Opinion::Like, true), None);
    }

    #[test]
    fn a_failed_read_keeps_the_buttons_but_not_the_preference() {
        let (mut feedback, playing) = read();
        let turn = feedback.read().unwrap();
        feedback.take(turn, &playing, refused(Value::Null));
        assert!(!feedback.mark(Opinion::Like, true).unwrap().enabled);
        assert_eq!(feedback.status(true), ["playback.feedback.unknown"]);
        assert!(feedback.needs_refresh());
    }

    #[test]
    fn clicks_go_one_after_the_other_and_the_last_one_tells() {
        let (mut feedback, playing) = read();
        assert!(feedback.click(playing.clone(), Opinion::Neutral));
        assert!(feedback.click(playing.clone(), Opinion::Like));
        let first = feedback.next_click().unwrap();
        assert_eq!(first.params()["value"], "neutral");
        assert!(feedback.next_click().is_none());
        assert!(feedback.read().is_none(), "what it says is about to change");
        assert_eq!(feedback.status(true), ["playback.feedback.pending"]);
        feedback.sent(&first, refused(json!("FEEDBACK_BUSY")));
        let second = feedback.next_click().unwrap();
        feedback.sent(&second, operation("2", "confirmed"));
        assert_eq!(
            feedback.status(true),
            ["playback.feedback.like", "playback.feedback.confirmed"]
        );
    }

    #[test]
    fn a_click_that_may_have_been_kept_is_said_to_be_uncertain() {
        for (code, says) in [
            (json!("FEEDBACK_BUSY"), "playback.feedback.failed"),
            (Value::Null, "playback.feedback.ambiguous"),
        ] {
            let (mut feedback, playing) = read();
            feedback.click(playing, Opinion::Neutral);
            let click = feedback.next_click().unwrap();
            feedback.sent(&click, refused(code));
            assert_eq!(feedback.status(true), [says]);
            assert!(feedback.needs_refresh());
        }
    }

    #[test]
    fn what_could_not_be_kept_here_is_told_until_the_next_choice() {
        let (mut feedback, playing) = read();
        feedback.click(playing.clone(), Opinion::Neutral);
        let click = feedback.next_click().unwrap();
        feedback.sent(&click, operation("0", "failed"));
        let turn = feedback.read().unwrap();
        feedback.take(turn, &playing, view("like"));
        assert_eq!(
            feedback.status(true),
            ["playback.feedback.like", "playback.feedback.failed"]
        );
    }

    #[test]
    fn a_click_does_not_outlive_what_it_was_for() {
        let (mut feedback, playing) = read();
        feedback.click(playing.clone(), Opinion::Neutral);
        feedback.click(playing, Opinion::Like);
        let click = feedback.next_click().unwrap();
        feedback.reset(false);
        assert_eq!(feedback.status(true), ["playback.feedback.unknown"]);
        feedback.sent(&click, operation("1", "confirmed"));
        assert!(feedback.next_click().is_none());
        assert_eq!(feedback.status(true), ["playback.feedback.unknown"]);
    }
}
