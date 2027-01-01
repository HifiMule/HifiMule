//! Starting a sync, following it, and what it leaves behind.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::desk::Going;
use super::receive::malformed;
use super::{HifiMule, Message, Notice};
use crate::client::RpcError;
use crate::daemon::Daemon;
use crate::state::estimate::Estimate;
use crate::state::sync::{
    Answered, BlockedPage, LOOK_EVERY, Looked, Operation, Plan, Stage, Step, Sync,
};
use crate::text::describe_error;

/// Between two looks at whether a sync that prepares itself has begun.
const JOIN_EVERY: Duration = Duration::from_millis(500);
/// What the daemon says when another sync was faster.
const TAKEN: &str = "A sync operation is already in progress";

pub enum SyncNews {
    /// The sync that is under way already, if one is. True: ask for another if none is.
    Joined(bool, Option<String>),
    Measured(Result<Estimate, RpcError>),
    Prepared(Result<Plan, RpcError>),
    Blocked(u64, Result<BlockedPage, RpcError>),
    Started(Result<String, RpcError>),
    Tick,
    Looked(Result<Operation, RpcError>),
    Cancelled(Result<(), RpcError>),
}

fn parsed<T: serde::de::DeserializeOwned>(answer: Value) -> Result<T, RpcError> {
    serde_json::from_value(answer).map_err(|error| malformed(error.to_string()))
}

/// Finds a sync something else started, waiting while it prepares itself.
fn join(daemon: &dyn Daemon, mut starting: bool) -> Option<String> {
    loop {
        let params = if starting {
            json!({ "includeManifest": false, "syncStart": true })
        } else {
            json!({ "includeManifest": false })
        };
        starting = false;
        // The daemon refuses a second sync itself: a failure here stops nothing.
        let state = daemon.call("get_daemon_state", params).ok()?;
        if let Some(operation) = state["activeOperationId"].as_str() {
            return Some(operation.to_owned());
        }
        if state["syncPipelineActive"] != true {
            return None;
        }
        std::thread::sleep(JOIN_EVERY);
    }
}

fn cancel(daemon: &dyn Daemon, operation: Option<String>) -> Result<(), RpcError> {
    let operation = match operation {
        Some(operation) => Some(operation),
        None => {
            let state = daemon.call("get_daemon_state", json!({ "includeManifest": false }))?;
            state["activeOperationId"].as_str().map(str::to_owned)
        }
    };
    let params = operation.map_or(json!({}), |id| json!({ "operationId": id }));
    daemon.call("sync_cancel", params).map(|_| ())
}

impl HifiMule {
    pub fn sync(&self) -> &Sync {
        &self.sync
    }

    fn sync_worker(&self, work: impl FnOnce(&dyn Daemon) -> SyncNews + Send + 'static) {
        let turn = self.sync.turn;
        self.spawn(move |daemon| Message::Sync(turn, work(daemon)));
    }

    pub(super) fn retry_sync(&mut self) {
        // One that failed while it wrote leaves the device to be repaired. Syncing again does that
        // too.
        self.begin_sync(self.sync.force);
    }

    pub(super) fn start_sync(&mut self, force: bool) {
        if !self.desk.devices.dirty {
            self.begin_sync(force);
        }
    }

    fn begin_sync(&mut self, force: bool) {
        let ready = !self.desk.is_loading();
        let device = self.desk.devices.device_id().map(str::to_owned);
        let ready = ready && !self.desk.is_exporting();
        if !ready || device.is_none() || !self.sync.begin(force) {
            return;
        }
        self.sync_device = device;
        self.desk.force = force;
        // What was chosen reaches the device first: the sync goes by what it holds.
        self.go_to(Going::Sync);
    }

    pub(super) fn sync_can_go(&mut self) {
        if self.sync.is_at(Step::Looking) {
            self.sync_worker(|daemon| SyncNews::Joined(true, join(daemon, true)));
        }
    }

    pub(super) fn sync_cannot_go(&mut self) {
        self.sync_failed(&self.text.get("basket.save_failed"));
    }

    /// Something else was asked for before it began.
    pub(super) fn sync_gives_way(&mut self) {
        self.end_sync();
    }

    fn sync_failed(&mut self, message: &str) {
        let values = [("message", message)];
        let told = self.text.with("basket.sync.failed_to_start", &values);
        self.discard_plan();
        self.sync.fail(vec![told]);
        self.desk.force = false;
        self.desk.refresh();
    }

    /// Leaves the sync with nothing to show.
    fn end_sync(&mut self) {
        self.discard_plan();
        self.sync.end();
        self.desk.force = false;
        self.desk.refresh();
        self.measure();
    }

    fn discard_plan(&mut self) {
        // One that was carried out is no longer there.
        if self.sync.is_at(Step::Asking)
            && let Some(plan) = &self.sync.plan
        {
            let params = json!({ "planId": plan.id });
            self.spawn(move |daemon| {
                let _ = daemon.call("sync_plan_discard", params);
                Message::Measure
            });
        }
    }

    fn follow_sync(&mut self, operation: String) {
        self.sync.follow(operation);
        self.desk.relocated = None;
        self.look_at_sync(false);
        self.later(LOOK_EVERY, Message::Sync(self.sync.turn, SyncNews::Tick));
    }

    /// Follows a sync that something else started, such as plugging in the device.
    pub(super) fn join_sync(&mut self) {
        let operation = self.desk.devices.operation.clone();
        if let Some(operation) = operation.filter(|operation| self.sync.joins(operation)) {
            self.sync.turn += 1;
            self.follow_sync(operation);
        }
    }

    pub(super) fn look_at_sync(&mut self, asked: bool) {
        let Some(operation) = self.sync.operation.clone() else {
            return;
        };
        if self.sync.look(Instant::now(), asked) {
            self.sync_worker(move |daemon| {
                let params = json!({ "operationId": operation });
                let answer = daemon.call("sync_get_operation_status", params);
                SyncNews::Looked(answer.and_then(parsed))
            });
        }
    }

    pub(super) fn cancel_sync(&mut self) {
        if !self.sync.is_busy() || self.sync.cancelling {
            return;
        }
        self.sync.cancelling = true;
        self.send_cancel();
    }

    fn send_cancel(&self) {
        let operation = self.sync.operation.clone();
        self.sync_worker(|daemon| SyncNews::Cancelled(cancel(daemon, operation)));
    }

    pub(super) fn finish_sync(&mut self) {
        if !self.sync.is_busy() {
            self.end_sync();
        }
    }

    pub(super) fn accept_risk(&mut self) {
        if self.sync.is_at(Step::Asking) {
            let answered = self.sync.accept();
            self.go_on(answered);
        }
    }

    pub(super) fn decline_risk(&mut self) {
        if self.sync.is_at(Step::Asking) {
            self.end_sync();
        }
    }

    pub(super) fn turn_blocked(&mut self, forward: bool) {
        let blocked = self.sync.blocked();
        if let Some(offset) = blocked.and_then(|blocked| blocked.turn(forward)) {
            self.load_blocked(offset);
        }
    }

    fn load_blocked(&self, offset: u64) {
        let plan = self.sync.plan.as_ref().map(|plan| plan.id.clone());
        self.sync_worker(move |daemon| {
            let params = json!({ "planId": plan, "offset": offset });
            let answer = daemon.call("sync_plan_details", params);
            SyncNews::Blocked(offset, answer.and_then(parsed))
        });
    }

    fn go_on(&mut self, answered: Answered) {
        match answered {
            Answered::Ask => {
                if self
                    .sync
                    .blocked()
                    .is_some_and(|blocked| blocked.page.is_none())
                {
                    self.load_blocked(0);
                }
            }
            Answered::Execute(params) => self.sync_worker(move |daemon| {
                let answer = daemon.call("sync_execute", params);
                SyncNews::Started(answer.and_then(|answer| {
                    let operation = answer["operationId"].as_str().map(str::to_owned);
                    operation.ok_or_else(|| malformed("no operation".into()))
                }))
            }),
        }
    }

    pub(super) fn sync_news(&mut self, turn: u64, news: SyncNews) {
        if self.sync.turn != turn {
            // A plan nobody waits for any more is not left behind.
            if let SyncNews::Prepared(Ok(plan)) = news {
                let params = json!({ "planId": plan.id });
                self.spawn(move |daemon| {
                    let _ = daemon.call("sync_plan_discard", params);
                    Message::Measure
                });
            }
            return;
        }
        match news {
            SyncNews::Joined(_, Some(operation)) => self.follow_sync(operation),
            SyncNews::Joined(..) if self.sync.cancelling => self.end_sync(),
            SyncNews::Joined(true, None) => self.measure_for_sync(),
            SyncNews::Joined(false, None) => self.sync_failed(TAKEN),
            SyncNews::Measured(_) if self.sync.cancelling => self.end_sync(),
            SyncNews::Measured(answer) => self.prepare_sync(answer),
            SyncNews::Prepared(answer) => self.prepared(answer),
            SyncNews::Blocked(offset, answer) => self.show_blocked(offset, answer),
            SyncNews::Started(Ok(operation)) => {
                self.desk.force = false;
                let cancelling = self.sync.cancelling;
                self.follow_sync(operation);
                if cancelling {
                    // What was cancelled was the preparation. This is what came of it.
                    self.send_cancel();
                }
            }
            SyncNews::Started(Err(error)) => self.not_started(&error),
            SyncNews::Tick => {
                self.look_at_sync(false);
                if self.sync.stage == Stage::Running {
                    self.later(LOOK_EVERY, Message::Sync(turn, SyncNews::Tick));
                }
            }
            SyncNews::Looked(answer) => self.sync_looked(answer),
            SyncNews::Cancelled(Ok(())) => {}
            // There was nothing to cancel yet: what comes of it is thrown away.
            SyncNews::Cancelled(Err(_)) if self.sync.is_at(Step::Executing) => {}
            SyncNews::Cancelled(Err(_)) if self.sync.stage != Stage::Running => self.end_sync(),
            SyncNews::Cancelled(Err(_)) => self.sync.cancelling = false,
        }
    }

    /// Sizes the selection afresh: what a playlist holds may have changed.
    fn measure_for_sync(&mut self) {
        self.sync.step(Step::Measuring);
        self.sync_key = self.desk.key().to_owned();
        let params = self.desk.estimate_params(self.basket.items());
        match params.filter(|_| !self.basket.items().is_empty()) {
            Some(params) => self.sync_worker(move |daemon| {
                let answer = daemon.call("basket.estimate", params);
                SyncNews::Measured(answer.and_then(parsed))
            }),
            None => self.prepare_sync(Err(malformed("nothing to measure".into()))),
        }
    }

    fn prepare_sync(&mut self, answer: Result<Estimate, RpcError>) {
        if self.desk.devices.device_id() != self.sync_device.as_deref() || !self.desk.is_open() {
            // What was chosen for one device is not put on another.
            let told = self.text.get("basket.device_changed");
            return self.sync_failed(&told);
        }
        // A size that is not certain must not limit what auto-fill adds.
        let certain = {
            let key = self.sync_key.clone();
            answer.is_ok_and(|estimate| self.remeasured(&key, estimate))
        };
        let room = self
            .desk
            .capacity
            .filter(|_| certain)
            .map(|capacity| capacity.room());
        let fills: Vec<_> = self.desk.fills().into_iter().collect();
        let server = self.server().map(str::to_owned);
        let params = self
            .sync
            .prepare(self.basket.items(), &fills, server.as_deref(), room);
        self.sync_key = self.desk.key().to_owned();
        let only = self.only(self.sync_device.clone());
        self.sync_worker(move |daemon| {
            let plan = only.call(daemon, "sync_prepare", params);
            SyncNews::Prepared(plan.and_then(parsed).and_then(|plan: Plan| {
                // From here on the daemon itself refuses a plan that is of another device.
                only.check(daemon).map(|()| plan.clone()).inspect_err(|_| {
                    let _ = daemon.call("sync_plan_discard", json!({ "planId": plan.id }));
                })
            }))
        });
    }

    fn prepared(&mut self, answer: Result<Plan, RpcError>) {
        match answer {
            Ok(plan) => {
                if self.desk.key() == self.sync_key {
                    self.desk.prepared(plan.size());
                }
                self.measure();
                if self.sync.cancelling {
                    self.sync.plan = Some(plan);
                    self.sync.step(Step::Asking);
                    return self.end_sync();
                }
                let answered = self.sync.planned(plan);
                self.go_on(answered);
            }
            Err(error) => self.not_started(&error),
        }
    }

    fn not_started(&mut self, error: &RpcError) {
        if self.sync.cancelling {
            return self.end_sync();
        }
        if error.message.starts_with(TAKEN) {
            self.sync.step(Step::Looking);
            return self.sync_worker(|daemon| SyncNews::Joined(false, join(daemon, false)));
        }
        self.sync_failed(&describe_error(error, &self.text));
    }

    fn show_blocked(&mut self, offset: u64, answer: Result<BlockedPage, RpcError>) {
        let Some(blocked) = self.sync.blocked().filter(|page| page.offset() == offset) else {
            return;
        };
        match answer {
            Ok(page) => blocked.page = Some(page),
            Err(error) => self.sync_failed(&describe_error(&error, &self.text)),
        }
    }

    fn sync_looked(&mut self, answer: Result<Operation, RpcError>) {
        match self.sync.looked(answer.ok(), Instant::now(), &self.text) {
            Looked::Nothing => {}
            Looked::Restored => {
                let text = self.text.get("basket.sync.status_restored");
                self.notices.push(Notice {
                    text,
                    failed: false,
                });
            }
            Looked::Complete => {
                // What was chosen during the sync is not on the device yet.
                if self.basket.is_same(self.sync.synced()) {
                    self.basket.proposed = false;
                    self.keep_copy();
                }
                self.desk.force = false;
                self.desk.refresh();
            }
            Looked::Failed | Looked::Cancelled => {
                self.desk.force = false;
                self.desk.refresh();
                self.measure();
            }
        }
    }
}
