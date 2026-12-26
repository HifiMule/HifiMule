//! Saving what is listened to: one request at a time, kept on this computer until it is known
//! what came of it.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::session::{Session, new_id};
use crate::client::RpcError;
use crate::text::Strings;

const NAME: usize = 120;
/// What is kept can be no longer than this, in bytes.
pub const KEPT: usize = 4096;
/// The record of the request cannot be read or written.
pub const NO_RECORD: &str = "SNAPSHOT_RECOVERY_STORAGE";
const NOT_SAVED: &str = "SNAPSHOT_NOT_SAVED";
/// The player is not what it was when saving was asked for.
const STALE: [&str; 5] = [
    "STALE_INSTANCE",
    "STALE_SESSION",
    "QUEUE_CONFLICT",
    "STALE_MAIN_OCCURRENCE",
    NOT_SAVED,
];
/// After these nothing was saved. After any other error it may have been.
const REJECTED: [&str; 9] = [
    "INVALID_SNAPSHOT_REQUEST",
    "INVALID_SNAPSHOT_NAME",
    "STALE_INSTANCE",
    "STALE_SESSION",
    "QUEUE_CONFLICT",
    "STALE_MAIN_OCCURRENCE",
    "RESTORE_FAILED",
    "TERMINAL_PENDING",
    "SNAPSHOT_OPERATION_REUSED",
];

/// The code of an error about what is saved.
pub fn code(error: &RpcError) -> String {
    let data = &error.data;
    let code = data["code"].as_str().or(data["errorCode"].as_str());
    code.unwrap_or("SNAPSHOT_UNKNOWN").to_owned()
}

/// The words for such a code, or those of `otherwise`.
pub fn told(code: &str, otherwise: &str, text: &Strings) -> String {
    let key = match code {
        "INVALID_SNAPSHOT_NAME" => "invalidName",
        "INVALID_SNAPSHOT_REQUEST" => "invalidRequest",
        "INVALID_SNAPSHOT_CURSOR" => "invalidCursor",
        "STALE_INSTANCE" | "STALE_SESSION" | "QUEUE_CONFLICT" | "STALE_MAIN_OCCURRENCE" => "stale",
        "SNAPSHOT_OPERATION_REUSED" => "operationReused",
        "SNAPSHOT_NOT_FOUND" => "notFound",
        "SNAPSHOT_STORAGE_FAILED" => "storage",
        "SNAPSHOT_CORRUPT" => "corrupt",
        "UNSUPPORTED_SNAPSHOT_VERSION" => "version",
        "PLAYBACK_BUSY" => "busy",
        "TERMINAL_PENDING" => "terminal",
        "RESTORE_FAILED" => "restore",
        "DAEMON_STOPPED" => "shutdown",
        NO_RECORD => "recoveryStorage",
        NOT_SAVED => "notSaved",
        _ => otherwise,
    };
    text.get(&format!("playback.snapshots.{key}"))
}

/// What is told of something saved, without what is in it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub snapshot_id: String,
    pub name: String,
    pub created_at: String,
    /// The daemon writes such numbers as text.
    pub entry_count: String,
}

impl Summary {
    pub fn count(&self, text: &Strings) -> String {
        text.with("playback.snapshots.count", &[("count", &self.entry_count)])
    }

    pub fn when(&self) -> String {
        let when = DateTime::parse_from_rfc3339(&self.created_at);
        when.map_or_else(
            |_| self.created_at.clone(),
            |when| shown(&when.with_timezone(&Local)),
        )
    }
}

fn shown(when: &DateTime<Local>) -> String {
    when.format("%Y-%m-%d %H:%M").to_string()
}

/// The name proposed for what is saved now.
pub fn proposed_name(text: &Strings) -> String {
    let name = text.get("playback.snapshots.defaultName");
    format!("{name} {}", shown(&Local::now()))
}

/// What the daemon is asked to save. Sent again it still is the same request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    schema_version: u32,
    pub operation_id: String,
    pub instance_id: String,
    session_id: String,
    expected_queue_revision: String,
    #[serde(default)]
    expected_main_occurrence_id: Option<String>,
    name: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    request: Request,
}

impl Request {
    fn new(session: &Session, name: &str) -> Request {
        Request {
            schema_version: 1,
            operation_id: new_id(),
            instance_id: session.instance_id.clone(),
            session_id: session.session_id.clone(),
            expected_queue_revision: session.queue_revision.clone(),
            expected_main_occurrence_id: session.main_occurrence().map(str::to_owned),
            name: name.trim().to_owned(),
        }
    }

    fn is_valid(&self) -> bool {
        let ids = [&self.operation_id, &self.instance_id, &self.session_id];
        let ids = ids.into_iter().chain(&self.expected_main_occurrence_id);
        let revision = &self.expected_queue_revision;
        let plain = revision.bytes().all(|byte| byte.is_ascii_digit())
            && (revision == "0" || !revision.starts_with('0'))
            && revision.parse::<i64>().is_ok();
        self.schema_version == 1
            && ids.map(|id| uuid::Uuid::try_parse(id)).all(|id| id.is_ok())
            && plain
            && self.name.trim().chars().count() <= NAME
            && !self.name.chars().any(char::is_control)
    }

    /// How it is kept on this computer.
    pub fn record(&self) -> Value {
        json!({ "version": 1, "request": self })
    }

    pub fn params(&self) -> Value {
        json!(self)
    }

    fn read(record: Value) -> Option<Request> {
        let record: Record = serde_json::from_value(record).ok()?;
        (record.version == 1 && record.request.is_valid()).then_some(record.request)
    }
}

/// What this computer knows of a request from before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    Nothing,
    Pending(Request),
    /// There may be one, but it cannot be read.
    Broken,
}

impl Kept {
    pub fn read(record: Result<Option<Value>, String>) -> Kept {
        match record {
            Ok(None) => Kept::Nothing,
            Ok(Some(record)) => Request::read(record).map_or(Kept::Broken, Kept::Pending),
            Err(_) => Kept::Broken,
        }
    }
}

/// What came of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Saved(Summary),
    /// Nothing was saved, for this reason.
    Empty(String),
    Rejected(String),
    /// It may have been saved.
    Unknown(String),
}

impl Outcome {
    pub fn of(answer: Result<Value, RpcError>) -> Outcome {
        let unknown = || Outcome::Unknown("SNAPSHOT_UNKNOWN".into());
        match answer {
            Ok(mut answer) => match answer["data"]["status"].as_str() {
                Some("saved") => {
                    let saved = answer["data"]["snapshot"].take();
                    serde_json::from_value(saved).map_or_else(|_| unknown(), Outcome::Saved)
                }
                Some("empty") => {
                    let reason = answer["data"]["reason"].as_str().unwrap_or_default();
                    Outcome::Empty(reason.to_owned())
                }
                _ => unknown(),
            },
            Err(error) => {
                let code = code(&error);
                if REJECTED.contains(&&*code) {
                    Outcome::Rejected(code)
                } else {
                    Outcome::Unknown(code)
                }
            }
        }
    }

    pub fn not_saved() -> Outcome {
        Outcome::Rejected(NOT_SAVED.into())
    }

    pub fn no_record() -> Outcome {
        Outcome::Rejected(NO_RECORD.into())
    }

    pub fn is_known(&self) -> bool {
        !matches!(self, Outcome::Unknown(_))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Saving {
    #[default]
    Idle,
    Saving,
    Done(Outcome),
}

/// The one request there can be. It belongs to the window, not to the page it was made on.
#[derive(Debug, Default)]
pub struct Saves {
    pending: Option<Request>,
    pub saving: Saving,
    broken: bool,
    /// The session has to be looked at before anything else is saved.
    pub wants_look: bool,
}

impl Saves {
    pub fn new(kept: Kept) -> Saves {
        let mut saves = Saves::default();
        match kept {
            Kept::Nothing => {}
            Kept::Pending(request) => {
                saves.pending = Some(request);
                let unknown = "SNAPSHOT_UNKNOWN".to_owned();
                saves.saving = Saving::Done(Outcome::Unknown(unknown));
            }
            Kept::Broken => {
                saves.broken = true;
                saves.saving = Saving::Done(Outcome::no_record());
            }
        }
        saves
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn is_busy(&self) -> bool {
        self.saving == Saving::Saving
    }

    pub fn can_save(&self) -> bool {
        !self.broken && self.pending.is_none() && !self.is_busy() && !self.wants_look
    }

    pub fn save(&mut self, session: &Session, name: &str) -> Option<Request> {
        if !self.can_save() {
            return None;
        }
        let request = Request::new(session, name);
        if !request.is_valid() {
            let invalid = "INVALID_SNAPSHOT_NAME".to_owned();
            self.saving = Saving::Done(Outcome::Rejected(invalid));
            return None;
        }
        self.pending = Some(request.clone());
        self.saving = Saving::Saving;
        Some(request)
    }

    /// The request to find out about, or to send again.
    pub fn recover(&mut self) -> Option<Request> {
        if self.is_busy() {
            return None;
        }
        let request = self.pending.clone()?;
        self.saving = Saving::Saving;
        Some(request)
    }

    /// `cleared` tells whether its record is gone. Returns true if the session is to be looked at.
    pub fn done(&mut self, outcome: Outcome, cleared: bool) -> bool {
        if cleared {
            self.pending = None;
        }
        let stale = matches!(&outcome, Outcome::Rejected(code) if STALE.contains(&&**code));
        self.wants_look |= stale;
        self.saving = Saving::Done(outcome);
        stale
    }

    pub fn saved(&self) -> Option<&Summary> {
        match &self.saving {
            Saving::Done(Outcome::Saved(summary)) => Some(summary),
            _ => None,
        }
    }

    pub fn failed(&self) -> bool {
        matches!(self.saving, Saving::Done(Outcome::Rejected(_)))
    }

    pub fn status(&self, text: &Strings) -> Option<String> {
        let outcome = match &self.saving {
            Saving::Idle => return None,
            Saving::Saving => return Some(text.get("playback.snapshots.saving")),
            Saving::Done(outcome) => outcome,
        };
        Some(match outcome {
            Outcome::Saved(saved) => {
                let values = [("name", &*saved.name), ("count", &*saved.entry_count)];
                text.with("playback.snapshots.saved", &values)
            }
            Outcome::Empty(reason) => text.get(&format!("playback.snapshots.{reason}")),
            Outcome::Unknown(_) => text.get("playback.snapshots.unknown"),
            Outcome::Rejected(code) => told(code, "loadError", text),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::session::tests::session;

    const ID: &str = "00000000-0000-4000-8000-000000000001";

    fn at_home(change: impl FnOnce(&mut Value)) -> Session {
        session(1, |data| {
            data["instanceId"] = ID.into();
            data["sessionId"] = ID.into();
            data["mainCurrent"]["occurrenceId"] = ID.into();
            change(data);
        })
    }

    #[test]
    fn a_record_is_read_as_it_was_kept() {
        let mut saves = Saves::default();
        let request = saves.save(&at_home(|_| {}), "  Evening  ").unwrap();
        assert_eq!(request.params()["name"], "Evening");
        assert_eq!(request.params()["expectedMainOccurrenceId"], ID);
        let kept = Kept::read(Ok(Some(request.record())));
        assert_eq!(kept, Kept::Pending(request));
    }

    #[test]
    fn a_record_that_is_not_ours_is_not_sent() {
        let request = Saves::default().save(&at_home(|_| {}), "Evening").unwrap();
        for (field, value) in [
            ("operationId", json!("x")),
            ("expectedQueueRevision", json!("9223372036854775808")),
            ("expectedQueueRevision", json!("01")),
            ("schemaVersion", json!(2)),
            ("name", json!("a\nb")),
            ("more", json!(1)),
        ] {
            let mut record = request.record();
            record["request"][field] = value;
            assert_eq!(Kept::read(Ok(Some(record))), Kept::Broken, "{field}");
        }
        assert_eq!(Kept::read(Err("no".into())), Kept::Broken);
        assert!(!Saves::new(Kept::Broken).can_save());
    }

    #[test]
    fn a_name_that_cannot_be_is_not_sent() {
        let mut saves = Saves::default();
        assert!(saves.save(&at_home(|_| {}), &"é".repeat(121)).is_none());
        assert!(saves.failed() && saves.can_save());
        assert!(saves.save(&at_home(|_| {}), &"é".repeat(120)).is_some());
        assert!(!saves.can_save());
    }

    #[test]
    fn nothing_new_is_saved_until_the_session_was_looked_at() {
        let mut saves = Saves::default();
        saves.save(&at_home(|_| {}), "Evening");
        let mut error = RpcError {
            code: json!(409),
            message: String::new(),
            data: json!({ "code": "STALE_SESSION" }),
        };
        assert!(saves.done(Outcome::of(Err(error.clone())), true));
        assert!(!saves.can_save() && !saves.is_pending());
        saves.wants_look = false;
        assert!(saves.can_save());
        error.data = json!({ "code": "PLAYBACK_BUSY" });
        assert!(!Outcome::of(Err(error)).is_known());
    }
}
