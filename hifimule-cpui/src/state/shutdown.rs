//! What is known of the daemon while it quits.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::text::Strings;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Health {
    status: String,
    instance_id: Option<String>,
    error_code: Option<String>,
    shutdown: Option<Progress>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    shutdown_id: String,
    phase: String,
    #[serde(default)]
    deadline_exceeded: bool,
    #[serde(default)]
    active_operation_count: u64,
    #[serde(default)]
    pending_mutation_count: u64,
    session_checkpoint: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shutdown {
    status: String,
    instance: Option<String>,
    error: Option<String>,
    progress: Progress,
    unreachable: bool,
    /// A retry or a refresh is under way.
    pub busy: bool,
}

impl Shutdown {
    /// Reads the answer to `daemon.health`; `None` if the daemon is not quitting.
    pub fn observe(health: &Value) -> Option<Shutdown> {
        let health = Health::deserialize(health).ok()?;
        Some(Shutdown {
            status: health.status,
            instance: health.instance_id,
            error: health.error_code,
            progress: health.shutdown?,
            unreachable: false,
            busy: false,
        })
    }

    pub fn id(&self) -> &str {
        &self.progress.shutdown_id
    }

    pub fn stopping(&self) -> bool {
        self.status == "stopping"
    }

    /// Takes a newer answer, unless it is about another daemon or another quit.
    pub fn update(&mut self, health: &Value) {
        let Some(newer) = Shutdown::observe(health) else {
            return;
        };
        // A quit that could not begin is replaced by the next attempt.
        let replaceable = matches!(&*self.progress.phase, "fencing" | "fenceFailed");
        if newer.instance == self.instance && (newer.id() == self.id() || replaceable) {
            let busy = self.busy;
            *self = Shutdown { busy, ..newer };
        }
    }

    /// The daemon did not answer.
    pub fn lost(&mut self) {
        self.unreachable = true;
    }

    fn has_error(&self, code: &str) -> bool {
        self.error.as_deref() == Some(code)
    }

    fn checkpoint_failed(&self) -> bool {
        self.stopping()
            && self.instance.is_some()
            && self.progress.session_checkpoint.as_deref() == Some("failed")
    }

    /// The quit never began, so that HifiMule can be used as before.
    pub fn can_continue(&self) -> bool {
        self.progress.phase == "fenceFailed" && self.has_error("QUIT_PERSISTENCE_FAILED")
    }

    /// The call that tries again what failed.
    pub fn retry(&self) -> Option<(&'static str, Value)> {
        if self.checkpoint_failed() {
            let params = json!({
                "schemaVersion": 1, "instanceId": self.instance, "shutdownId": self.id(),
            });
            return Some(("playback.retryCheckpoint", params));
        }
        self.can_continue().then(|| ("daemon.retryQuit", json!({})))
    }

    pub fn retry_label(&self) -> &'static str {
        if self.checkpoint_failed() {
            "lifecycle.retry_saving_session"
        } else {
            "lifecycle.retry_quit"
        }
    }

    pub fn message(&self, text: &Strings) -> String {
        let progress = &self.progress;
        let checkpoint = progress.session_checkpoint.as_deref();
        let late = progress.deadline_exceeded;
        text.get(if self.unreachable {
            "lifecycle.shutdown_unreachable"
        } else if self.has_error("PLAYBACK_OWNER_FAILED") {
            "lifecycle.playback_owner_failed"
        } else if checkpoint == Some("failed") || self.has_error("PLAYBACK_CHECKPOINT_FAILED") {
            "lifecycle.playback_checkpoint_failed"
        } else if checkpoint == Some("pending") {
            "lifecycle.playback_checkpoint_pending"
        } else if self.has_error("QUIT_PERSISTENCE_FAILED") {
            "lifecycle.quit_persistence_failed"
        } else if progress.phase == "fencing" && late {
            "lifecycle.fencing_delayed"
        } else if progress.phase == "fencing" {
            "lifecycle.fencing_waiting"
        } else if late || self.has_error("SHUTDOWN_TIMEOUT") {
            "lifecycle.shutdown_delayed"
        } else {
            let operations = progress.active_operation_count.to_string();
            let mutations = progress.pending_mutation_count.to_string();
            let counts = [("operations", &*operations), ("mutations", &*mutations)];
            return text.with("lifecycle.shutdown_progress", &counts);
        })
    }
}
