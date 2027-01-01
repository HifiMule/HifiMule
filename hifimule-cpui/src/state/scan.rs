//! Looking through the music that is already on a device that was just set up.

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::text::Strings;

/// Between two looks at how far it is, and how long one may take.
pub const LOOK_EVERY: Duration = Duration::from_secs(1);
const LOOK_FOR: Duration = Duration::from_secs(5);
/// How long the other requests may take.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(15);
/// Looks that fail before it is told.
const FAILURES: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// Whether to look at all.
    Asking,
    Running,
    /// With what came of it.
    Done(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Stay,
    /// The dialog is finished.
    Close,
}

#[derive(Debug)]
pub struct Scan {
    pub id: String,
    pub device: String,
    pub stage: Stage,
    /// Files looked at, of all.
    pub progress: Option<(u64, u64)>,
    pub error: Option<String>,
    /// The scan or the device may be gone: the dialog can be closed without an answer.
    pub stuck: bool,
    /// Giving up, or reading the basket, is under way.
    pub waiting: bool,
    /// The daemon said that it gives up.
    cancelled: bool,
    /// The scan failed, while it was not known yet whether that was asked for.
    failure: Option<String>,
    /// Numbers the requests that have a time limit.
    asked: u64,
    looked: Option<Instant>,
    failures: u32,
}

impl Scan {
    pub fn new(id: String, device: String) -> Scan {
        Scan {
            id,
            device,
            stage: Stage::Asking,
            progress: None,
            error: None,
            stuck: false,
            waiting: false,
            cancelled: false,
            failure: None,
            asked: 0,
            looked: None,
            failures: 0,
        }
    }

    pub fn is_cancelling(&self) -> bool {
        self.stage == Stage::Running && (self.waiting || self.cancelled)
    }

    pub fn is_stale(&self) -> bool {
        self.failures >= FAILURES
    }

    /// Notes a request that has a time limit, by its number. `None` if one is under way.
    pub fn ask(&mut self) -> Option<u64> {
        if self.waiting || self.cancelled {
            return None;
        }
        self.waiting = true;
        self.error = None;
        self.asked += 1;
        Some(self.asked)
    }

    /// Whether the answer to this request is still waited for.
    pub fn awaits(&self, asked: u64) -> bool {
        self.waiting && self.asked == asked
    }

    pub fn start(&mut self) -> bool {
        if self.waiting || self.stage != Stage::Asking {
            return false;
        }
        self.stage = Stage::Running;
        self.error = None;
        self.progress = None;
        self.failures = 0;
        self.looked = None;
        true
    }

    /// Whether to look how far it is now.
    pub fn look(&mut self, now: Instant) -> bool {
        if let Some(looked) = self.looked {
            if now < looked + LOOK_FOR {
                return false;
            }
            self.failures += 1;
        }
        self.looked = Some(now);
        true
    }

    pub fn seen(&mut self, answer: Option<(u64, u64)>) {
        if self.stage != Stage::Running {
            return;
        }
        self.looked = None;
        match answer {
            Some(progress) => {
                self.progress = Some(progress);
                self.failures = 0;
            }
            None => self.failures += 1,
        }
    }

    /// The daemon's word on giving up.
    pub fn answered(&mut self, answer: Result<Value, String>, text: &Strings) -> Step {
        self.waiting = false;
        let trouble = match answer {
            Ok(answer) if answer["cancelled"] == true => {
                self.cancelled = true;
                let over = self.stage == Stage::Asking || self.failure.is_some();
                return if over { Step::Close } else { Step::Stay };
            }
            Ok(_) => text.get("device.scan.cancelNotConfirmed"),
            Err(error) => error,
        };
        if let Some(failure) = self.failure.take() {
            self.back(failure);
        } else {
            self.error = Some(format!(
                "{} {trouble}",
                text.get("device.scan.cancelFailed")
            ));
            self.stuck |= self.stage == Stage::Asking;
        }
        Step::Stay
    }

    /// The scan is over. That it was finished counts more than that it was to be given up.
    pub fn finished(&mut self, answer: Result<Value, String>, text: &Strings) -> Step {
        if self.stage != Stage::Running {
            return Step::Stay;
        }
        match answer {
            Ok(found) => {
                let count = |field: &str| found[field].as_u64().unwrap_or(0).to_string();
                let [imported, unmatched, ambiguous, incompatible] =
                    ["imported", "unmatched", "ambiguous", "incompatible"].map(count);
                let values = [
                    ("imported", &*imported),
                    ("unmatched", &unmatched),
                    ("ambiguous", &ambiguous),
                    ("incompatible", &incompatible),
                ];
                self.stage = Stage::Done(text.with("device.scan.result", &values));
                self.error = None;
                self.waiting = false;
                self.cancelled = false;
            }
            Err(_) if self.cancelled => return Step::Close,
            Err(error) => {
                let failure = format!("{} {error}", text.get("device.scan.failed"));
                if self.waiting {
                    self.failure = Some(failure);
                } else {
                    self.back(failure);
                }
            }
        }
        Step::Stay
    }

    fn back(&mut self, failure: String) {
        self.stage = Stage::Asking;
        self.error = Some(failure);
    }

    /// The basket could not be read again after the scan.
    pub fn unread(&mut self, error: &str, text: &Strings) {
        self.waiting = false;
        self.error = Some(format!("{} {error}", text.get("device.scan.refreshFailed")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TEXT: Strings = Strings::ENGLISH;

    fn scan() -> Scan {
        Scan::new("s1".into(), "player".into())
    }

    fn running() -> Scan {
        let mut scan = scan();
        assert!(scan.start() && !scan.start());
        scan
    }

    fn done() -> Result<Value, String> {
        Ok(json!({"imported": 3, "unmatched": 1, "ambiguous": 0, "incompatible": 2}))
    }

    fn cancelled(yes: bool) -> Result<Value, String> {
        Ok(json!({ "cancelled": yes, "committed": !yes }))
    }

    #[test]
    fn skipping_closes_once_the_daemon_agrees() {
        let mut one = scan();
        assert_eq!(one.ask(), Some(1));
        assert_eq!(one.ask(), None, "once");
        assert!(!one.start(), "not while skipping");
        assert_eq!(one.answered(cancelled(true), &TEXT), Step::Close);

        let mut two = scan();
        two.ask();
        assert_eq!(two.answered(Err("gone".into()), &TEXT), Step::Stay);
        assert!(two.stuck && two.error.as_ref().unwrap().ends_with("gone"));
        assert!(two.start(), "it can still be tried");
        assert!(two.error.is_none());
    }

    #[test]
    fn a_scan_that_is_given_up_closes_when_it_stops() {
        let mut scan = running();
        scan.ask();
        assert!(scan.is_cancelling());
        assert_eq!(scan.answered(cancelled(true), &TEXT), Step::Stay);
        assert!(scan.is_cancelling());
        assert_eq!(scan.finished(Err("cancelled".into()), &TEXT), Step::Close);
    }

    #[test]
    fn a_scan_that_stops_before_the_answer_waits_for_it() {
        let mut scan = running();
        scan.ask();
        assert_eq!(scan.finished(Err("x".into()), &TEXT), Step::Stay);
        assert_eq!(scan.stage, Stage::Running);
        assert_eq!(scan.answered(cancelled(true), &TEXT), Step::Close);
    }

    #[test]
    fn a_scan_that_failed_can_be_started_again() {
        let mut one = running();
        one.finished(Err("disk".into()), &TEXT);
        assert_eq!(one.stage, Stage::Asking);
        assert!(one.error.as_ref().unwrap().contains("disk"));
        let mut two = running();
        two.ask();
        two.finished(Err("disk".into()), &TEXT);
        two.answered(cancelled(false), &TEXT);
        assert_eq!(two.stage, Stage::Asking);
        assert!(two.error.as_ref().unwrap().contains("disk"));
    }

    #[test]
    fn what_is_finished_stays_finished() {
        let mut scan = running();
        let asked = scan.ask().unwrap();
        scan.finished(done(), &TEXT);
        let told = "Imported: 3. Unmatched: 1. Ambiguous: 0. Incompatible: 2.";
        assert_eq!(scan.stage, Stage::Done(told.into()));
        assert!(!scan.awaits(asked), "a late answer does not count");
        scan.seen(Some((1, 2)));
        assert_eq!(scan.progress, None);
        assert!(scan.ask().is_some(), "to read the basket");
        scan.unread("busy", &TEXT);
        assert!(scan.error.is_some() && scan.ask().is_some());
    }

    #[test]
    fn progress_that_cannot_be_had_is_told_after_a_while() {
        let mut scan = running();
        let start = Instant::now();
        for _ in 0..2 {
            assert!(scan.look(start));
            scan.seen(None);
        }
        assert!(!scan.is_stale());
        assert!(scan.look(start));
        assert!(!scan.look(start + LOOK_EVERY), "one at a time");
        assert!(scan.look(start + LOOK_FOR), "it took too long");
        assert!(scan.is_stale());
        scan.seen(Some((4, 9)));
        assert!(!scan.is_stale());
        assert_eq!(scan.progress, Some((4, 9)));
    }
}
