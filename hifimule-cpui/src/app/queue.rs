//! Reading the queue and changing it.

use std::time::Duration;

use serde_json::{Value, json};

use super::HifiMule;
use super::player::{PlayerNews, Read};
use super::receive::malformed;
use crate::client::RpcError;
use crate::daemon::Daemon;
use crate::state::player::{Description, is_conflict};
use crate::state::queue::{Edit, Failed, Page, Queue, Request, Section};
use crate::state::session::{Session, with};

pub enum QueueNews {
    Page(Section, u64, Result<(Page, Vec<Description>), RpcError>),
    /// The session was looked at so that this page can be asked for again.
    Looked(Section, u64, Read),
    /// It is time to ask for this page again.
    Again(Section, u64),
    Edited(Edit, Result<Value, RpcError>, Read),
    RadioRetried(Result<Value, RpcError>, Read),
}

/// Reads a page, and what is known of its rows.
fn read(
    daemon: &dyn Daemon,
    session: &Session,
    request: &Request,
) -> Result<(Page, Vec<Description>), RpcError> {
    let page = daemon.call("playback.listOccurrences", request.params.clone())?;
    let page = Page::read(page).map_err(malformed)?;
    if !page.is_for(request.section, session) {
        return Err(malformed("another page than was asked for".into()));
    }
    let ids = page.ids();
    if ids.is_empty() {
        return Ok((page, Vec::new()));
    }
    let params = json!({
        "schemaVersion": 1, "sessionId": session.session_id,
        "expectedQueueRevision": session.queue_revision, "occurrenceIds": ids,
    });
    let rows = daemon.call("playback.describeOccurrences", params)?;
    let rows = Description::read_all(rows).map_err(malformed)?;
    Ok((page, rows))
}

impl HifiMule {
    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    fn tell_queue(&self, work: impl FnOnce(&dyn Daemon) -> QueueNews + Send + 'static) {
        self.tell_player(move |daemon| PlayerNews::Queue(work(daemon)));
    }

    /// Shows the queue as it is now, while it is shown at all.
    pub(super) fn follow_queue(&mut self) {
        if !self.player.shown || !self.player.is_fresh() {
            return;
        }
        if let Some(session) = self.player.session().cloned() {
            for request in self.queue.follow(&session) {
                self.read_page(request);
            }
        }
    }

    fn read_page(&self, request: Request) {
        if let Some(session) = self.player.session().cloned() {
            self.tell_queue(move |daemon| {
                let answer = read(daemon, &session, &request);
                QueueNews::Page(request.section, request.turn, answer)
            });
        }
    }

    fn load_page(&mut self, section: Section) {
        if let Some(session) = self.player.session().cloned() {
            let request = self.queue.load(section, &session);
            self.read_page(request);
        }
    }

    /// Looks at the session, then asks for the page again.
    fn look_again(&self, section: Section, turn: u64) {
        let looks = self.looks.clone();
        self.tell_queue(move |daemon| QueueNews::Looked(section, turn, looks.read(daemon)));
    }

    pub(super) fn queue_news(&mut self, news: QueueNews) {
        match news {
            QueueNews::Page(section, turn, Ok((page, rows))) => {
                self.queue.take(section, turn, page, rows);
            }
            QueueNews::Page(section, turn, Err(error)) => {
                match self.queue.failed(section, turn, is_conflict(&error)) {
                    Failed::Now => self.look_again(section, turn),
                    Failed::After(seconds) => {
                        let news = PlayerNews::Queue(QueueNews::Again(section, turn));
                        let message = super::Message::Player(Box::new(news));
                        self.later(Duration::from_secs(seconds), message);
                    }
                    Failed::Late | Failed::Rest => {}
                }
            }
            QueueNews::Again(section, turn) => {
                if self.queue.wants_again(section, turn) {
                    self.look_again(section, turn);
                }
            }
            QueueNews::Looked(section, turn, read) => {
                let known = read.1.is_ok();
                self.hear(read);
                // What was heard may have brought another queue, which is then read already.
                if !self.queue.is_current(section, turn) || !self.player.shown {
                    return;
                }
                if !known {
                    self.queue.told = Some("playback.queue.conflict_refresh_failed");
                }
                self.load_page(section);
            }
            QueueNews::Edited(edit, answer, read) => {
                let known = read.1.is_ok();
                let conflict = answer.as_ref().is_err_and(is_conflict);
                let told = match (&answer, edit) {
                    (Ok(_), Edit::Remove) => "playback.queue.removed",
                    (Ok(_), _) => "playback.queue.moved",
                    (Err(_), _) if conflict => "playback.queue.conflict",
                    (Err(_), _) => "playback.command_error",
                };
                self.queue.edited(told, answer.is_ok());
                if !known {
                    self.queue.lost(conflict);
                }
                self.hear(read);
            }
            QueueNews::RadioRetried(answer, read) => {
                self.queue.retrying_radio = false;
                if answer.is_err() {
                    self.queue.told = Some("playback.radio.retryFailed");
                }
                self.hear(read);
            }
        }
    }

    pub(super) fn turn_queue(&mut self, section: Section, next: bool) {
        let Some(session) = self.player.session().cloned() else {
            return;
        };
        if let Some(request) = self.queue.turn_page(section, next, &session) {
            self.read_page(request);
        }
    }

    pub(super) fn retry_queue(&mut self) {
        for section in self.queue.again() {
            let turn = self.queue.load(
                section,
                &self.player.session().expect("rows of one").clone(),
            );
            self.look_again(section, turn.turn);
        }
    }

    pub(super) fn edit_queue(&mut self, occurrence: &str, edit: Edit) {
        let session = self.player.session().filter(|_| self.player.is_fresh());
        let Some(session) = session.cloned() else {
            return;
        };
        let Some(operation) = self.queue.edit(occurrence, edit) else {
            return;
        };
        let more = json!({
            "expectedQueueRevision": session.queue_revision, "operation": operation,
        });
        let params = with(session.bound(), more);
        let looks = self.looks.clone();
        self.tell_queue(move |daemon| {
            let answer = daemon.call("playback.applySession", params);
            QueueNews::Edited(edit, answer, looks.read(daemon))
        });
    }

    pub(super) fn retry_radio(&mut self) {
        let Some(params) = self.aimed().filter(|_| !self.queue.retrying_radio) else {
            return;
        };
        self.queue.retrying_radio = true;
        let params = with(params, json!({ "action": "retry" }));
        let looks = self.looks.clone();
        self.tell_queue(move |daemon| {
            let answer = daemon.call("playback.control", params);
            QueueNews::RadioRetried(answer, looks.read(daemon))
        });
    }
}
