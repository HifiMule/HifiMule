//! What the daemon plays, as it tells it, and how far that can be trusted.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub server_id: String,
    pub track_id: String,
}

/// One place in the queue. The same track can have several.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Occurrence {
    pub occurrence_id: String,
    pub source: Source,
    pub availability: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Fault {
    pub code: String,
    #[serde(default)]
    pub retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Output {
    pub output_id: String,
    pub display_name: String,
    #[serde(default)]
    pub detail: String,
    pub available: bool,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub identity_confidence: String,
    #[serde(default)]
    pub is_virtual: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    #[serde(default)]
    pub revision: String,
    pub selected: Option<Output>,
    pub pending: Option<Output>,
    pub active: Option<Output>,
    #[serde(default)]
    pub status: String,
    pub error: Option<Fault>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Metadata {
    pub title: Option<String>,
    pub artist: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Quality {
    #[serde(default)]
    pub reduced: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Seekable {
    #[serde(default)]
    pub available: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Outcome {
    pub status: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transport {
    pub status: String,
    #[serde(default)]
    pub can_go_next: bool,
    #[serde(default)]
    pub can_go_back: bool,
    pub back_unavailable_reason: Option<String>,
    pub metadata: Option<Metadata>,
    pub duration_ms: Option<u64>,
    pub selected_quality: Option<Quality>,
    #[serde(default)]
    pub seek: Seekable,
    pub pending_seek: Option<Value>,
    pub seek_outcome: Option<Outcome>,
    pub error: Option<Fault>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Transition {
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Radio {
    pub logical_id: String,
    pub status: String,
    pub reason: Option<String>,
    pub transition: Option<Transition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    #[serde(default)]
    pub has_main_session: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub instance_id: String,
    pub session_id: String,
    pub queue_revision: String,
    pub state_sequence: String,
    pub generation_id: String,
    pub mode: String,
    pub queue_kind: String,
    pub radio: Option<Radio>,
    pub preview: Option<Preview>,
    pub state: String,
    #[serde(default)]
    pub position_ms: u64,
    pub current: Option<Occurrence>,
    pub main_current: Option<Occurrence>,
    pub continuity_status: Option<String>,
    pub playback: Transport,
    #[serde(default)]
    pub output: Route,
}

/// What a command is for: none of it may change between the look and the command.
pub type Seat<'a> = (&'a str, &'a str, &'a str, Option<&'a str>);

impl Session {
    /// Reads the answer to `playback.getSession`.
    pub fn read(mut answer: Value) -> Result<Session, String> {
        serde_json::from_value(answer["data"].take()).map_err(|error| error.to_string())
    }

    fn sequence(&self) -> u64 {
        self.state_sequence.parse().unwrap_or(0)
    }

    pub fn is_main(&self) -> bool {
        self.mode == "main"
    }

    pub fn is_radio(&self) -> bool {
        self.queue_kind == "radio"
    }

    pub fn occurrence(&self) -> Option<&str> {
        Some(&self.current.as_ref()?.occurrence_id)
    }

    /// The one selected in the queue, also while something else is previewed.
    pub fn main_occurrence(&self) -> Option<&str> {
        Some(&self.main_current.as_ref()?.occurrence_id)
    }

    pub fn seat(&self) -> Seat<'_> {
        (
            &self.instance_id,
            &self.session_id,
            &self.generation_id,
            self.occurrence(),
        )
    }

    /// The track itself, wherever it is in it and however often it was started anew.
    pub fn track(&self) -> impl PartialEq + '_ {
        (
            (&self.instance_id, &self.session_id),
            self.radio.as_ref().map(|radio| &radio.logical_id),
            self.current
                .as_ref()
                .map(|current| (&current.occurrence_id, &current.source)),
        )
    }

    /// The parameters every command names what it is for with.
    pub fn bound(&self) -> Value {
        json!({
            "schemaVersion": 1,
            "instanceId": self.instance_id,
            "sessionId": self.session_id,
            "commandId": new_id(),
        })
    }
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Adds to the parameters of a command.
pub fn with(mut params: Value, more: Value) -> Value {
    if let (Value::Object(params), Value::Object(more)) = (&mut params, more) {
        params.extend(more);
    }
    params
}

/// Whether what is known of the session is what it is now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Link {
    #[default]
    Connecting,
    Fresh,
    Disconnected,
    /// It has not been heard of for a while.
    Stale,
}

impl Link {
    pub fn key(self) -> &'static str {
        match self {
            Link::Connecting => "playback.connection.connecting",
            Link::Fresh => "",
            Link::Disconnected => "playback.connection.disconnected",
            Link::Stale => "playback.connection.stale",
        }
    }
}

/// What came of an answer.
#[derive(Debug, PartialEq)]
pub enum Heard {
    /// Asked for before something that is known already.
    Late,
    Failed,
    /// Nothing new.
    Same,
    /// What was known before.
    New(Option<Arc<Session>>),
}

/// The session known last. Answers are numbered as they are asked for.
#[derive(Debug, Default)]
pub struct Store {
    session: Option<Arc<Session>>,
    link: Link,
    applied: u64,
}

impl Store {
    pub fn session(&self) -> Option<&Arc<Session>> {
        self.session.as_ref()
    }

    pub fn link(&self) -> Link {
        self.link
    }

    pub fn is_fresh(&self) -> bool {
        self.link == Link::Fresh
    }

    pub fn hear(&mut self, ticket: u64, answer: Option<Session>) -> Heard {
        if ticket <= self.applied {
            return Heard::Late;
        }
        self.applied = ticket;
        let Some(next) = answer else {
            self.link = Link::Disconnected;
            return Heard::Failed;
        };
        self.link = Link::Fresh;
        let known = self.session.as_ref().is_some_and(|known| {
            known.instance_id == next.instance_id
                && known.session_id == next.session_id
                && known.sequence() >= next.sequence()
        });
        if known {
            return Heard::Same;
        }
        Heard::New(self.session.replace(Arc::new(next)))
    }

    /// Nothing came for a while. A lost connection stays lost.
    pub fn silence(&mut self) -> bool {
        let new = matches!(self.link, Link::Fresh | Link::Connecting);
        if new {
            self.link = Link::Stale;
        }
        new
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A session that plays the second of three.
    pub(crate) fn session(sequence: u64, change: impl FnOnce(&mut Value)) -> Session {
        let source = json!({ "serverId": "s", "trackId": "t" });
        let mut data = json!({
            "instanceId": "i", "sessionId": "a", "queueRevision": "1",
            "stateSequence": sequence.to_string(), "generationId": "1", "mode": "main",
            "queueKind": "manual", "state": "playing", "positionMs": 30_000,
            "current": { "occurrenceId": "one", "source": source },
            "mainCurrent": { "occurrenceId": "one", "ordinal": 1, "source": source,
                             "availability": "unknown" },
            "playback": {
                "status": "active", "canGoNext": true, "canGoBack": true, "durationMs": 180_000,
                "metadata": { "source": source, "title": "Song", "artist": "Band" },
                "seek": { "available": true },
            },
            "output": {
                "revision": "1", "status": "available",
                "selected": { "outputId": "o", "displayName": "Speakers", "available": true },
            },
        });
        change(&mut data);
        Session::read(json!({ "data": data })).unwrap()
    }

    fn plain(sequence: u64) -> Option<Session> {
        Some(session(sequence, |_| {}))
    }

    #[test]
    fn answers_count_in_the_order_they_were_asked_for() {
        let mut store = Store::default();
        assert_eq!(store.link(), Link::Connecting);
        assert_eq!(store.hear(2, plain(5)), Heard::New(None));
        assert_eq!(store.hear(1, plain(9)), Heard::Late);
        assert_eq!(store.hear(1, None), Heard::Late);
        assert!(store.is_fresh());
        assert_eq!(store.hear(3, plain(5)), Heard::Same);
        assert!(matches!(store.hear(4, plain(6)), Heard::New(Some(_))));
        // An older state of the same session is not news; another session is.
        assert_eq!(store.hear(5, plain(4)), Heard::Same);
        let other = session(1, |data| data["sessionId"] = "b".into());
        assert!(matches!(store.hear(6, Some(other)), Heard::New(_)));
    }

    #[test]
    fn a_lost_connection_stays_lost_until_something_is_heard() {
        let mut store = Store::default();
        store.hear(1, plain(1));
        assert!(store.silence());
        assert_eq!(store.link(), Link::Stale);
        assert!(!store.silence());
        store.hear(2, None);
        assert!(!store.silence());
        assert_eq!(store.link(), Link::Disconnected);
        store.hear(3, plain(1));
        assert!(store.is_fresh());
    }
}
