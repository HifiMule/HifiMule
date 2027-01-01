//! A sync from the press of the button to what came of it.

use std::collections::{BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use super::basket::{BasketItem, format_size};
use super::capacity::Size;
use super::devices::Pipeline;
use crate::text::Strings;

/// Between two looks at how far it is.
pub const LOOK_EVERY: Duration = Duration::from_millis(500);
/// Looks that fail before it is told.
const FAILURES: u32 = 3;

/// How far a sync is that did not begin to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The device gets the basket first, then one looks for a sync already under way.
    Looking,
    Measuring,
    Preparing,
    Asking,
    Executing,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Stage {
    #[default]
    Idle,
    Starting(Step),
    Running,
    Complete(Summary),
    Failed(Vec<String>),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub files: u64,
    pub bytes: u64,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Trouble {
    pub jellyfin_id: String,
    pub filename: String,
    pub error_message: String,
}

/// What the daemon tells of a sync under way.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Operation {
    pub status: String,
    pub started_at: String,
    pub current_file: Option<String>,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    #[serde(rename = "averageReadingSpeedMbS")]
    pub reading: Option<f64>,
    #[serde(rename = "averageWritingSpeedMbS")]
    pub writing: Option<f64>,
    pub files_completed: u64,
    pub files_total: u64,
    pub errors: Vec<Trouble>,
    pub warnings: Vec<String>,
}

impl Operation {
    pub fn percent(&self) -> u64 {
        if self.files_total == 0 {
            return 0;
        }
        (self.files_completed as f64 / self.files_total as f64 * 100.0).round() as u64
    }

    /// The name of the file without its folders.
    pub fn file(&self) -> Option<&str> {
        let file = self.current_file.as_deref()?.rsplit(['/', '\\']).next()?;
        Some(file).filter(|file| !file.is_empty())
    }

    pub fn time_left(&self, now: DateTime<Utc>, text: &Strings) -> String {
        let calculating = || text.get("basket.sync.calculating");
        let Ok(started) = DateTime::parse_from_rfc3339(&self.started_at) else {
            return calculating();
        };
        let elapsed = (now - started.to_utc()).as_seconds_f64();
        if self.total_bytes == 0 || self.bytes_transferred == 0 || elapsed <= 0.0 {
            return calculating();
        }
        let left = self.total_bytes.saturating_sub(self.bytes_transferred);
        let seconds = left as f64 / (self.bytes_transferred as f64 / elapsed);
        if seconds < 10.0 {
            return text.get("basket.sync.almost_done");
        }
        if seconds < 60.0 {
            let count = seconds.round().to_string();
            return text.with("basket.sync.seconds_left", &[("count", &count)]);
        }
        let all = (seconds / 60.0).round() as u64;
        if seconds < 3600.0 {
            return text.with("basket.sync.minutes_left", &[("count", &all.to_string())]);
        }
        let (hours, minutes) = ((all / 60).to_string(), (all % 60).to_string());
        let values = [("hours", &*hours), ("minutes", &minutes)];
        let key = if all.is_multiple_of(60) {
            "basket.sync.hours_left"
        } else {
            "basket.sync.hours_minutes_left"
        };
        text.with(key, &values)
    }

    pub fn speeds(&self, text: &Strings) -> Option<String> {
        let speeds = self.reading.zip(self.writing);
        let (read, write) = speeds.filter(|(read, write)| *read > 0.0 && *write > 0.0)?;
        let (read, write) = (format!("{read:.1}"), format!("{write:.1}"));
        let values = [("read", &*read), ("write", &write)];
        Some(text.with("basket.sync.average_speeds", &values))
    }

    fn troubles(&self, text: &Strings) -> Vec<String> {
        if self.errors.is_empty() {
            return vec![text.get("basket.sync.failed_retry")];
        }
        let or = |told: &str, key: &str| {
            if told.is_empty() {
                text.get(key)
            } else {
                told.to_owned()
            }
        };
        let told = self.errors.iter().map(|error| {
            let what = [&error.filename, &error.jellyfin_id];
            let what = what.into_iter().find(|what| !what.is_empty());
            let what = or(what.map_or("", |what| what), "basket.sync.unknown_file");
            let message = or(&error.error_message, "basket.sync.unknown_file_error");
            format!("{what}: {message}")
        });
        told.collect()
    }
}

/// What the daemon would do.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    #[serde(rename = "planId")]
    pub id: String,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub available_bytes: Option<u64>,
    #[serde(default)]
    pub blocked_count: u64,
    #[serde(default)]
    pub destructive_cleanup_count: u64,
    #[serde(default)]
    pub destructive_cleanup_threshold: Option<u64>,
    #[serde(default)]
    pub change_reasons: Vec<Reason>,
    #[serde(default)]
    pub selected_bytes: Option<u64>,
    #[serde(default)]
    pub selected_expected_bytes: Option<u64>,
    #[serde(default)]
    pub selected_reserve_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Reason {
    pub reason: String,
    pub count: u64,
}

impl Plan {
    /// The size of the selection as it was found out.
    pub fn size(&self) -> Option<Size> {
        let (expected, reserve) = (self.selected_expected_bytes, self.selected_reserve_bytes);
        self.selected_bytes
            .map(|bytes| Size::new(bytes, expected, reserve))
    }

    fn questions(&self) -> VecDeque<Question> {
        let mut questions = VecDeque::new();
        if let Some(available) = self.available_bytes.filter(|room| self.total_bytes > *room) {
            let required = self.total_bytes;
            questions.push_back(Question::Capacity {
                required,
                available,
            });
        }
        if self.blocked_count > 0 {
            questions.push_back(Question::Blocked(Blocked {
                total: self.blocked_count,
                ..Blocked::default()
            }));
        }
        let count = self.destructive_cleanup_count;
        if self
            .destructive_cleanup_threshold
            .is_some_and(|most| count > most)
        {
            let reasons = self.change_reasons.iter();
            let reasons = reasons.filter(|entry| entry.count > 0 && !entry.reason.is_empty());
            let reasons = reasons.cloned().collect();
            questions.push_back(Question::Cleanup { count, reasons });
        }
        questions
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Question {
    Capacity { required: u64, available: u64 },
    Blocked(Blocked),
    Cleanup { count: u64, reasons: Vec<Reason> },
}

/// What cannot be synced, a page at a time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Blocked {
    pub total: u64,
    /// `None` while the page loads.
    pub page: Option<BlockedPage>,
    offset: u64,
    before: Vec<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BlockedPage {
    pub items: Vec<BlockedItem>,
    pub next_offset: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BlockedItem {
    pub name: String,
    pub reason: Option<String>,
    pub reason_code: Option<String>,
}

impl BlockedItem {
    pub fn why(&self, text: &Strings) -> String {
        let key = match self.reason_code.as_deref() {
            Some("incompatible-direct-format") => "incompatible_direct",
            Some("provider-auth") => "provider_auth",
            Some("remote-item-missing") => "remote_missing",
            Some("direct-media-unavailable") => "direct_unavailable",
            Some("server-unavailable") => "server_unavailable",
            _ => {
                let reason = self.reason.clone();
                return reason.unwrap_or_else(|| text.get("library.books.compatibility_unknown"));
            }
        };
        text.get(&format!("basket.sync.reason.{key}"))
    }
}

impl Blocked {
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Which of all are shown.
    pub fn range(&self) -> String {
        let count = self.page.as_ref().map_or(0, |page| page.items.len() as u64);
        let first = self.offset + u64::from(count > 0);
        format!("{first}–{} / {}", self.offset + count, self.total)
    }

    pub fn has_before(&self) -> bool {
        !self.before.is_empty() && self.page.is_some()
    }

    pub fn has_next(&self) -> bool {
        self.page
            .as_ref()
            .is_some_and(|page| page.next_offset.is_some())
    }

    /// Turns the page. Returns where the one to load begins.
    pub fn turn(&mut self, forward: bool) -> Option<u64> {
        let page = self.page.as_ref()?;
        if forward {
            let next = page.next_offset?;
            self.before.push(self.offset);
            self.offset = next;
        } else {
            self.offset = self.before.pop()?;
        }
        self.page = None;
        Some(self.offset)
    }
}

/// What a look at the sync brought.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Looked {
    Nothing,
    /// It could not be told for a while how far it is.
    Restored,
    Complete,
    Failed,
    Cancelled,
}

/// What a look or an answer leaves to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Answered {
    /// The next question is up.
    Ask,
    /// `sync_execute`, with these.
    Execute(Value),
}

#[derive(Debug, Default)]
pub struct Sync {
    pub stage: Stage,
    /// Every file is copied again.
    pub force: bool,
    /// Counts the syncs, to tell late answers.
    pub turn: u64,
    pub operation: Option<String>,
    pub shown: Option<Operation>,
    pub cancelling: bool,
    pub plan: Option<Plan>,
    questions: VecDeque<Question>,
    cleanup: bool,
    /// What was chosen when it began.
    snapshot: BTreeSet<String>,
    failures: u32,
    looking: bool,
    again: Option<Instant>,
    lost: bool,
    /// The sync followed last: it is not to be followed again.
    last: Option<String>,
}

impl Sync {
    pub fn is_idle(&self) -> bool {
        self.stage == Stage::Idle
    }

    /// Whether one is starting or under way.
    pub fn is_busy(&self) -> bool {
        matches!(self.stage, Stage::Starting(_) | Stage::Running)
    }

    pub fn begin(&mut self, force: bool) -> bool {
        if self.is_busy() {
            return false;
        }
        self.reset(Stage::Starting(Step::Looking));
        self.force = force;
        true
    }

    fn reset(&mut self, stage: Stage) {
        *self = Sync {
            stage,
            turn: self.turn + 1,
            last: self.operation.take().or(self.last.take()),
            ..Sync::default()
        };
    }

    /// Over, with nothing to show.
    pub fn end(&mut self) {
        self.reset(Stage::Idle);
    }

    pub fn fail(&mut self, messages: Vec<String>) {
        let force = self.force;
        self.reset(Stage::Failed(messages));
        self.force = force;
    }

    pub fn step(&mut self, step: Step) {
        self.stage = Stage::Starting(step);
    }

    pub fn is_at(&self, step: Step) -> bool {
        self.stage == Stage::Starting(step)
    }

    /// Whether to follow this one, that something else started.
    pub fn joins(&self, operation: &str) -> bool {
        self.is_idle() && self.last.as_deref() != Some(operation)
    }

    pub fn follow(&mut self, operation: String) {
        self.stage = Stage::Running;
        self.operation = Some(operation);
        self.shown = None;
        self.failures = 0;
        self.looking = false;
        self.again = None;
        self.lost = false;
    }

    /// What to ask the daemon to prepare. `room` is what auto-fill can take, if that is certain.
    pub fn prepare(
        &mut self,
        items: &[BasketItem],
        fills: &[(&str, &Pipeline)],
        server: Option<&str>,
        room: Option<u64>,
    ) -> Value {
        self.stage = Stage::Starting(Step::Preparing);
        self.snapshot = items.iter().map(|item| item.id.clone()).collect();
        let of = |item: &BasketItem| item.server_id.clone().or(server.map(str::to_owned));
        let mut params = json!({
            "itemIds": items
                .iter()
                .map(|item| json!({ "id": item.id, "serverId": of(item) }))
                .collect::<Vec<_>>(),
            "basketItems": items,
            "force": self.force,
        });
        if !fills.is_empty() {
            let fills = fills.iter().map(|(server, pipeline)| {
                let own = items
                    .iter()
                    .filter(|item| of(item).as_deref() == Some(server));
                let own: Vec<&str> = own.map(|item| &*item.id).collect();
                let most = match (pipeline.max_bytes, room) {
                    (Some(most), Some(room)) => Some(most.min(room)),
                    (most, room) => most.or(room),
                };
                let mut fill =
                    json!({ "serverId": server, "enabled": true, "excludeItemIds": own });
                if let Some(most) = most {
                    fill["maxBytes"] = most.into();
                }
                fill
            });
            params["autoFill"] = fills.collect();
        }
        params
    }

    pub fn planned(&mut self, plan: Plan) -> Answered {
        self.questions = plan.questions();
        self.plan = Some(plan);
        self.cleanup = false;
        self.next()
    }

    pub fn question(&self) -> Option<&Question> {
        self.questions.front().filter(|_| self.is_at(Step::Asking))
    }

    pub fn blocked(&mut self) -> Option<&mut Blocked> {
        match self.questions.front_mut() {
            Some(Question::Blocked(blocked)) => Some(blocked),
            _ => None,
        }
    }

    pub fn accept(&mut self) -> Answered {
        let accepted = self.questions.pop_front();
        self.cleanup |= matches!(accepted, Some(Question::Cleanup { .. }));
        self.next()
    }

    fn next(&mut self) -> Answered {
        if !self.questions.is_empty() {
            self.stage = Stage::Starting(Step::Asking);
            return Answered::Ask;
        }
        self.stage = Stage::Starting(Step::Executing);
        Answered::Execute(json!({
            "planId": self.plan.as_ref().map(|plan| &plan.id),
            "confirmDestructiveCleanup": self.cleanup,
            "force": self.force,
        }))
    }

    /// Whether it cannot be told how far it is.
    pub fn is_lost(&self) -> bool {
        self.stage == Stage::Running && self.lost
    }

    pub fn is_looking(&self) -> bool {
        self.looking
    }

    /// Whether to look how far it is now. If so, that counts as begun.
    pub fn look(&mut self, now: Instant, asked: bool) -> bool {
        let due = asked || self.again.is_none_or(|again| again <= now);
        let look = self.stage == Stage::Running && !self.looking && due;
        self.looking |= look;
        look
    }

    pub fn looked(&mut self, answer: Option<Operation>, now: Instant, text: &Strings) -> Looked {
        self.looking = false;
        let Some(operation) = answer else {
            self.failures += 1;
            if self.failures >= FAILURES || self.lost {
                // That nothing can be told does not mean that nothing is written.
                self.lost = true;
                let more = self.failures.saturating_sub(FAILURES).min(4);
                let wait = Duration::from_secs(2 << more).min(Duration::from_secs(30));
                self.again = Some(now + wait);
            }
            return Looked::Nothing;
        };
        self.failures = 0;
        self.again = None;
        let restored = std::mem::take(&mut self.lost);
        match &*operation.status {
            "complete" => {
                let snapshot = std::mem::take(&mut self.snapshot);
                self.reset(Stage::Complete(Summary {
                    files: operation.files_completed,
                    bytes: operation.bytes_transferred,
                    warnings: operation.warnings,
                }));
                self.snapshot = snapshot;
                Looked::Complete
            }
            "failed" => {
                self.fail(operation.troubles(text));
                Looked::Failed
            }
            "cancelled" => {
                self.end();
                Looked::Cancelled
            }
            _ => {
                self.shown = Some(operation);
                if restored {
                    Looked::Restored
                } else {
                    Looked::Nothing
                }
            }
        }
    }

    /// What was chosen when the sync began that is complete now.
    pub fn synced(&self) -> &BTreeSet<String> {
        &self.snapshot
    }
}

impl Summary {
    pub fn told(&self, text: &Strings) -> Option<String> {
        let (files, size) = (self.files.to_string(), format_size(self.bytes));
        let values = [("files", &*files), ("size", &size)];
        (self.files > 0).then(|| text.with("basket.sync.complete_summary", &values))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: Strings = Strings::ENGLISH;

    fn item(id: &str, server: Option<&str>) -> BasketItem {
        serde_json::from_value(json!({
            "id": id, "name": id, "type": "MusicAlbum", "serverId": server,
            "childCount": 1, "sizeTicks": 0, "sizeBytes": 0,
        }))
        .unwrap()
    }

    fn plan(more: Value) -> Plan {
        let mut plan = json!({ "planId": "p", "totalBytes": 10 });
        let more = more.as_object().unwrap().clone();
        plan.as_object_mut().unwrap().extend(more);
        serde_json::from_value(plan).unwrap()
    }

    fn started() -> Sync {
        let mut sync = Sync::default();
        assert!(sync.begin(false));
        sync
    }

    fn running() -> Sync {
        let mut sync = started();
        sync.follow("op".into());
        sync
    }

    fn operation(status: &str) -> Operation {
        Operation {
            status: status.into(),
            ..Operation::default()
        }
    }

    #[test]
    fn a_plan_that_harms_nothing_is_carried_out_at_once() {
        let mut sync = started();
        assert!(!sync.begin(true), "one at a time");
        let quiet = json!({"availableBytes": 10, "destructiveCleanupCount": 5, "destructiveCleanupThreshold": 5});
        let expected = json!({"planId": "p", "confirmDestructiveCleanup": false, "force": false});
        assert_eq!(sync.planned(plan(quiet)), Answered::Execute(expected));
    }

    #[test]
    fn each_risk_is_asked_about_in_turn() {
        let mut sync = started();
        let risky = json!({
            "availableBytes": 9, "blockedCount": 2, "destructiveCleanupCount": 6,
            "destructiveCleanupThreshold": 5,
            "changeReasons": [{"reason": "gone", "count": 6}, {"reason": "none", "count": 0}],
        });
        assert_eq!(sync.planned(plan(risky)), Answered::Ask);
        assert_eq!(
            sync.question(),
            Some(&Question::Capacity {
                required: 10,
                available: 9
            })
        );
        assert_eq!(sync.accept(), Answered::Ask);
        assert!(matches!(sync.question(), Some(Question::Blocked(blocked)) if blocked.total == 2));
        assert_eq!(sync.accept(), Answered::Ask);
        let reasons = vec![Reason {
            reason: "gone".into(),
            count: 6,
        }];
        assert_eq!(
            sync.question(),
            Some(&Question::Cleanup { count: 6, reasons })
        );
        let Answered::Execute(params) = sync.accept() else {
            panic!("nothing left to ask")
        };
        assert_eq!(params["confirmDestructiveCleanup"], true);
    }

    #[test]
    fn what_is_blocked_is_told_page_by_page() {
        let mut blocked = Blocked {
            total: 5,
            ..Blocked::default()
        };
        assert_eq!(blocked.turn(true), None, "still loading");
        let page = |count, next_offset| {
            let items = vec![BlockedItem::default(); count];
            Some(BlockedPage { items, next_offset })
        };
        blocked.page = page(3, Some(3));
        assert_eq!(blocked.range(), "1–3 / 5");
        assert!(blocked.has_next() && !blocked.has_before());
        assert_eq!(blocked.turn(true), Some(3));
        blocked.page = page(2, None);
        assert_eq!(blocked.range(), "4–5 / 5");
        assert!(!blocked.has_next() && blocked.has_before());
        assert_eq!(blocked.turn(false), Some(0));
        let known = BlockedItem {
            reason_code: Some("provider-auth".into()),
            ..Default::default()
        };
        assert!(known.why(&TEXT).starts_with("Reconnect"));
        assert!(
            BlockedItem::default()
                .why(&TEXT)
                .starts_with("Compatibility unknown")
        );
    }

    #[test]
    fn auto_fill_is_bound_by_its_limit_and_by_the_room() {
        let pipeline = |max_bytes| Pipeline {
            max_bytes,
            ..Pipeline::default()
        };
        let (free, bound) = (pipeline(None), pipeline(Some(100)));
        let items = [item("a", Some("one")), item("b", None)];
        let fills = [("one", &free), ("two", &bound)];
        let params = started().prepare(&items, &fills, Some("two"), Some(40));
        assert_eq!(
            params["itemIds"][1],
            json!({ "id": "b", "serverId": "two" })
        );
        assert_eq!(
            params["autoFill"],
            json!([
                {"serverId": "one", "enabled": true, "excludeItemIds": ["a"], "maxBytes": 40},
                {"serverId": "two", "enabled": true, "excludeItemIds": ["b"], "maxBytes": 40},
            ])
        );
        // An uncertain size limits nothing.
        let params = started().prepare(&items, &fills, Some("two"), None);
        assert!(params["autoFill"][0].get("maxBytes").is_none());
        assert_eq!(params["autoFill"][1]["maxBytes"], 100);
        assert!(
            started()
                .prepare(&items, &[], None, Some(1))
                .get("autoFill")
                .is_none()
        );
    }

    #[test]
    fn a_connection_lost_is_no_end() {
        let mut sync = running();
        let start = Instant::now();
        for _ in 0..2 {
            assert!(sync.look(start, false));
            assert!(!sync.look(start, true), "one at a time");
            sync.looked(None, start, &TEXT);
            assert!(!sync.is_lost());
        }
        assert!(sync.look(start, false));
        sync.looked(None, start, &TEXT);
        assert!(sync.is_lost() && sync.is_busy());
        let mut waits = Vec::new();
        for _ in 0..6 {
            waits.push((sync.again.unwrap() - start).as_secs());
            assert!(!sync.look(start, false));
            assert!(sync.look(start, true), "asked for");
            sync.looked(None, start, &TEXT);
        }
        assert_eq!(waits, [2, 4, 8, 16, 30, 30]);
        assert!(sync.look(start, true));
        assert_eq!(
            sync.looked(Some(operation("running")), start, &TEXT),
            Looked::Restored
        );
        assert!(!sync.is_lost() && sync.look(start, false));
    }

    #[test]
    fn a_sync_ends_in_one_of_three_ways() {
        let now = Instant::now();
        let mut done = running();
        let mut last = operation("complete");
        (last.files_completed, last.bytes_transferred) = (2, 1 << 20);
        assert_eq!(done.looked(Some(last), now, &TEXT), Looked::Complete);
        let Stage::Complete(summary) = &done.stage else {
            panic!("complete")
        };
        assert_eq!(summary.told(&TEXT).unwrap(), "2 files transferred (1 MB)");
        done.end();
        assert!(!done.joins("op") && done.joins("other"), "not once more");

        let mut failed = running();
        let mut last = operation("failed");
        last.errors = vec![Trouble {
            filename: "a.mp3".into(),
            ..Trouble::default()
        }];
        assert_eq!(failed.looked(Some(last), now, &TEXT), Looked::Failed);
        assert_eq!(
            failed.stage,
            Stage::Failed(vec!["a.mp3: Unknown file error".into()])
        );

        let mut cancelled = running();
        cancelled.cancelling = true;
        assert_eq!(
            cancelled.looked(Some(operation("cancelled")), now, &TEXT),
            Looked::Cancelled
        );
        assert!(cancelled.is_idle() && !cancelled.cancelling);
    }

    #[test]
    fn the_time_left_is_told_roughly() {
        let started: DateTime<Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
        let after = |seconds, done, total| {
            let operation = Operation {
                started_at: "2026-01-01T00:00:00+00:00".into(),
                bytes_transferred: done,
                total_bytes: total,
                ..Operation::default()
            };
            operation.time_left(started + chrono::TimeDelta::seconds(seconds), &TEXT)
        };
        assert_eq!(after(10, 0, 100), "Calculating...");
        assert_eq!(after(0, 5, 100), "Calculating...");
        assert_eq!(after(10, 60, 100), "Almost done...");
        assert_eq!(after(10, 20, 100), "~40 sec left");
        assert_eq!(after(10, 1, 100), "~17 min left");
        assert_eq!(after(36, 1, 101), "~1 h left");
        assert_eq!(after(54, 1, 101), "~1 h 30 min left");
        assert_eq!(
            Operation::default().time_left(started, &TEXT),
            "Calculating..."
        );
    }

    #[test]
    fn progress_is_told_by_files() {
        let answer = json!({
            "id": "op", "status": "running", "startedAt": "x", "currentFile": "Music\\A/b.mp3",
            "bytesCurrent": 0, "bytesTotal": 0, "bytesTransferred": 5, "totalBytes": 9,
            "averageReadingSpeedMbS": 12.34, "averageWritingSpeedMbS": 5.0,
            "filesCompleted": 1, "filesTotal": 3, "errors": [], "warnings": [],
        });
        let operation: Operation = serde_json::from_value(answer).unwrap();
        assert_eq!((operation.percent(), operation.file()), (33, Some("b.mp3")));
        assert_eq!(
            operation.speeds(&TEXT).unwrap(),
            "Read 12.3 MB/s - Write 5.0 MB/s"
        );
        assert_eq!(Operation::default().percent(), 0);
        assert_eq!(Operation::default().speeds(&TEXT), None);
    }
}
