//! What was saved, as it is looked through, and what is made of it: playlists on its servers, or
//! the basket of a device.

use serde::Deserialize;
use serde_json::{Value, json};

use super::saves::{Summary, code, told};
use super::session::{Source, new_id};
use crate::client::RpcError;
use crate::text::Strings;

const PAGE: usize = 50;
/// Pages to go back to.
const BACK: usize = 64;
pub const NAME: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub ordinal: String,
    pub source: Source,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    #[serde(default)]
    pub source_label: String,
    pub source_icon: Option<String>,
    #[serde(default)]
    pub source_available: bool,
}

impl Entry {
    /// Its place, counted from one.
    pub fn number(&self) -> String {
        let ordinal = self.ordinal.parse::<u64>();
        ordinal.map_or_else(|_| self.ordinal.clone(), |n| (n + 1).to_string())
    }

    pub fn about(&self) -> String {
        let parts = [&self.artist, &self.album].into_iter().flatten();
        let parts: Vec<&str> = parts
            .map(String::as_str)
            .filter(|p| !p.is_empty())
            .collect();
        parts.join(" · ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rows {
    Lists(Vec<Summary>),
    Entries(Vec<Entry>),
}

impl Default for Rows {
    fn default() -> Rows {
        Rows::Lists(Vec::new())
    }
}

impl Rows {
    pub fn is_empty(&self) -> bool {
        match self {
            Rows::Lists(rows) => rows.is_empty(),
            Rows::Entries(rows) => rows.is_empty(),
        }
    }
}

fn parsed<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// The rows of a page, and where the next one starts. `of` is what the entries are asked for of.
pub fn read_page(mut answer: Value, of: Option<&str>) -> Result<(Rows, Option<String>), String> {
    let data = &mut answer["data"];
    let next = data["nextCursor"].as_str().map(str::to_owned);
    let rows = match of {
        Some(id) if data["snapshotId"] != id => return Err("the entries are of another".into()),
        Some(_) => Rows::Entries(parsed(data["entries"].take())?),
        None => Rows::Lists(parsed(data["snapshots"].take())?),
    };
    Ok((rows, next))
}

/// What is to become of the playlist on one server.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub server_id: String,
    pub source_label: String,
    pub state: String,
    pub expected_count: String,
    pub confirmed_count: String,
    pub playlist_id: Option<String>,
    pub reason: Option<String>,
    #[serde(default)]
    pub safe_to_retry: bool,
}

impl Part {
    fn reason(&self, text: &Strings) -> String {
        let reason = self.reason.as_ref().map(|reason| {
            let reason = text.get(&format!("playback.snapshots.export.reason.{reason}"));
            format!(" · {reason}")
        });
        reason.unwrap_or_default()
    }

    fn state(&self, text: &Strings) -> String {
        text.get(&format!("playback.snapshots.export.state.{}", self.state))
    }

    /// Before anything is made.
    fn planned(&self, text: &Strings) -> String {
        format!(
            "{}: {} · {}{}",
            self.source_label,
            self.expected_count,
            self.state(text),
            self.reason(text)
        )
    }

    pub fn line(&self, text: &Strings) -> String {
        let playlist = self.playlist_id.as_ref();
        let playlist = playlist.map(|id| format!(" · {id}")).unwrap_or_default();
        format!(
            "{}: {} · {}/{}{playlist}{}",
            self.source_label,
            self.state(text),
            self.confirmed_count,
            self.expected_count,
            self.reason(text)
        )
    }

    pub fn is_uncertain(&self) -> bool {
        matches!(&*self.state, "ambiguous" | "partial")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playlists {
    pub operation_id: Option<String>,
    pub snapshot_id: String,
    pub name: String,
    pub status: String,
    pub parts: Vec<Part>,
}

impl Playlists {
    pub fn read(mut answer: Value) -> Result<Playlists, String> {
        parsed(answer["data"].take())
    }

    /// The one started last, from the list of them.
    pub fn read_last(mut answer: Value) -> Result<Option<Playlists>, String> {
        let all: Vec<Playlists> = parsed(answer["data"].take())?;
        Ok(all.into_iter().next())
    }

    fn makes_any(&self) -> bool {
        self.parts.iter().any(|part| part.state == "planned")
    }

    fn question(&self, text: &Strings) -> String {
        let parts: Vec<String> = self.parts.iter().map(|part| part.planned(text)).collect();
        let values = [("name", &*self.name), ("parts", &*parts.join("\n"))];
        text.with("playback.snapshots.export.confirm", &values)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Limitation {
    pub code: String,
}

/// What the basket of a device would become.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub snapshot_id: String,
    pub target_device_id: String,
    pub target_name: String,
    pub action: String,
    pub target_connection_revision: String,
    pub observed_basket_hash: String,
    pub snapshot_entry_count: String,
    pub faithful: bool,
    #[serde(default)]
    pub limitations: Vec<Limitation>,
}

impl Plan {
    pub fn read(mut answer: Value) -> Result<Plan, String> {
        parsed(answer["data"].take())
    }

    fn question(&self, text: &Strings) -> String {
        let key = if self.action == "replace" {
            "playback.snapshots.basket.confirmReplace"
        } else {
            "playback.snapshots.basket.confirmAdd"
        };
        let count = &*self.snapshot_entry_count;
        text.with(key, &[("name", &self.target_name), ("count", count)])
    }

    fn blocked(&self, text: &Strings) -> String {
        let reasons = self.limitations.iter();
        let reasons = reasons
            .map(|limit| text.get(&format!("playback.snapshots.basket.reason.{}", limit.code)));
        let reasons: Vec<String> = reasons.collect();
        let values = [("reasons", &*reasons.join(", "))];
        text.with("playback.snapshots.basket.blocked", &values)
    }

    fn commit(&self) -> Value {
        json!({
            "schemaVersion": 1, "operationId": new_id(), "snapshotId": self.snapshot_id,
            "targetDeviceId": self.target_device_id, "action": self.action,
            "targetConnectionRevision": self.target_connection_revision,
            "expectedBasketHash": self.observed_basket_hash,
        })
    }
}

/// What became of the basket of a device.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub operation_id: String,
    pub target_device_id: String,
    pub state: String,
}

impl Change {
    pub fn read(mut answer: Value) -> Result<Change, String> {
        parsed(answer["data"].take())
    }

    /// Those nobody knows the result of.
    pub fn read_uncertain(mut answer: Value) -> Result<Vec<Change>, String> {
        let mut all: Vec<Change> = parsed(answer["data"].take())?;
        all.retain(|change| change.state == "commitUncertain");
        Ok(all)
    }

    pub fn is_uncertain(&self) -> bool {
        self.state == "commitUncertain"
    }

    pub fn is_done(&self) -> bool {
        self.state == "commitConfirmed"
    }

    pub fn status(&self, text: &Strings) -> String {
        // A basket that was changed after all has no words of its own.
        if self.is_done() {
            return String::new();
        }
        text.get(&format!("playback.snapshots.basket.state.{}", self.state))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Into {
    Add,
    Replace,
}

impl Into {
    pub fn wire(self) -> &'static str {
        match self {
            Into::Add => "add",
            Into::Replace => "replace",
        }
    }
}

/// What the user has to agree to first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    Playlists(Playlists),
    Basket(Plan),
}

impl Question {
    pub fn ask(&self, text: &Strings) -> String {
        match self {
            Question::Playlists(plan) => plan.question(text),
            Question::Basket(plan) => plan.question(text),
        }
    }

    /// Whether what the basket holds now is lost.
    pub fn is_loss(&self) -> bool {
        matches!(self, Question::Basket(plan) if plan.action == "replace")
    }

    pub fn title(&self) -> &'static str {
        match self {
            Question::Playlists(_) => "playback.snapshots.export.action",
            Question::Basket(plan) if plan.action == "replace" => {
                "playback.snapshots.basket.replace"
            }
            Question::Basket(_) => "playback.snapshots.basket.add",
        }
    }
}

/// What can be made of the one shown.
#[derive(Debug, Default)]
pub struct Exports {
    pub name: String,
    /// The playlists are being planned or started.
    pub exporting: bool,
    pub playlists: Option<Playlists>,
    pub playlists_told: Option<String>,
    /// One part is being tried again: what was heard meanwhile is not shown.
    pub recovering: bool,
    /// Counts what makes earlier looks at the playlists outdated.
    looks: u64,
    /// The basket is being planned or changed.
    pub filling: bool,
    pub basket_told: Option<String>,
    /// With what came of asking about each, or `None` while it is being asked.
    pub uncertain: Vec<(Change, Option<String>)>,
    pub question: Option<Question>,
}

/// What is shown in place of the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    Lists,
    Of(Summary),
}

#[derive(Debug, Default)]
pub struct Browser {
    pub view: Option<View>,
    pub rows: Rows,
    pub loading: bool,
    pub error: Option<String>,
    pub exports: Exports,
    /// The heading is to be shown from its start.
    pub entered: bool,
    /// The field for the name of what is saved next.
    pub name: String,
    cursor: Option<String>,
    next: Option<String>,
    before: Vec<Option<String>>,
    turn: u64,
    page: u64,
}

impl Browser {
    pub fn turn(&self) -> u64 {
        self.turn
    }

    pub fn is_current(&self, turn: u64) -> bool {
        self.turn == turn
    }

    pub fn is_open(&self) -> bool {
        self.view.is_some()
    }

    pub fn of(&self) -> Option<&Summary> {
        match &self.view {
            Some(View::Of(summary)) => Some(summary),
            _ => None,
        }
    }

    pub fn show(&mut self, view: Option<View>) {
        let name = std::mem::take(&mut self.name);
        *self = Browser {
            turn: self.turn + 1,
            entered: true,
            name,
            ..Browser::default()
        };
        if let Some(View::Of(summary)) = &view {
            self.exports.name.clone_from(&summary.name);
        }
        self.view = view;
    }

    /// What to ask for the page that is shown with, and its number.
    pub fn load(&mut self) -> (u64, &'static str, Value) {
        self.page += 1;
        self.loading = true;
        self.error = None;
        let params = json!({ "schemaVersion": 1, "cursor": self.cursor, "limit": PAGE });
        match self.of() {
            Some(summary) => {
                let mut params = params;
                params["snapshotId"] = json!(summary.snapshot_id);
                (self.page, "playback.listSnapshotEntries", params)
            }
            None => (self.page, "playback.listSnapshots", params),
        }
    }

    pub fn take(
        &mut self,
        page: u64,
        answer: Result<(Rows, Option<String>), RpcError>,
        text: &Strings,
    ) {
        if self.page != page {
            return;
        }
        self.loading = false;
        match answer {
            Ok((rows, next)) => (self.rows, self.next) = (rows, next),
            Err(error) => {
                (self.rows, self.next) = (Rows::default(), None);
                self.error = Some(told(&code(&error), "loadError", text));
            }
        }
    }

    pub fn has_first(&self) -> bool {
        !self.loading && self.cursor.is_some()
    }

    pub fn has_previous(&self) -> bool {
        !self.loading && !self.before.is_empty()
    }

    pub fn has_next(&self) -> bool {
        !self.loading && self.next.is_some()
    }

    pub fn go(&mut self, to: Turn) -> bool {
        match to {
            Turn::First if self.has_first() => {
                self.cursor = None;
                self.before.clear();
            }
            Turn::Previous if self.has_previous() => {
                self.cursor = self.before.pop().flatten();
            }
            Turn::Next if self.has_next() => {
                self.before.push(self.cursor.take());
                if self.before.len() > BACK {
                    self.before.remove(0);
                }
                self.cursor = self.next.take();
            }
            Turn::Again if !self.loading => {}
            _ => return false,
        }
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    First,
    Previous,
    Next,
    /// The same, that could not be read.
    Again,
}

impl Exports {
    pub fn plan_playlists(&mut self, snapshot: &str, text: &Strings) -> Option<Value> {
        if self.exporting {
            return None;
        }
        self.exporting = true;
        self.looks += 1;
        self.playlists = None;
        self.playlists_told = Some(text.get("playback.snapshots.export.planning"));
        Some(json!({ "schemaVersion": 1, "snapshotId": snapshot, "name": self.name }))
    }

    pub fn playlists_planned(&mut self, answer: Result<Playlists, RpcError>, text: &Strings) {
        match answer {
            Ok(plan) if plan.makes_any() => self.question = Some(Question::Playlists(plan)),
            answer => self.playlists_started(answer, text),
        }
    }

    pub fn playlists_started(&mut self, answer: Result<Playlists, RpcError>, text: &Strings) {
        self.exporting = false;
        self.show_playlists(answer, "loadError", text);
    }

    pub fn show_playlists(
        &mut self,
        answer: Result<Playlists, RpcError>,
        otherwise: &str,
        text: &Strings,
    ) {
        self.playlists_told = None;
        match answer {
            Ok(playlists) => self.playlists = Some(playlists),
            Err(error) => self.playlists_told = Some(told(&code(&error), otherwise, text)),
        }
    }

    /// The operation to look at again, and the number of the look.
    pub fn running(&self) -> Option<(u64, String)> {
        let playlists = self.playlists.as_ref()?;
        let running = playlists.status == "running" && !self.recovering && !self.exporting;
        let operation = playlists.operation_id.clone().filter(|_| running)?;
        Some((self.looks, operation))
    }

    pub fn looks_at(&self, look: u64) -> bool {
        self.looks == look
    }

    /// One part is tried again or looked at. Returns the operation.
    pub fn recover_part(&mut self, text: &Strings) -> Option<String> {
        if self.recovering {
            return None;
        }
        let operation = self.playlists.as_ref()?.operation_id.clone()?;
        self.recovering = true;
        self.looks += 1;
        self.playlists_told = Some(text.get("playback.snapshots.recoveryPending"));
        Some(operation)
    }

    pub fn part_recovered(&mut self, answer: Result<Playlists, RpcError>, text: &Strings) {
        self.recovering = false;
        self.show_playlists(answer, "recoveryFailed", text);
    }

    pub fn plan_basket(&mut self, text: &Strings) -> bool {
        if self.filling {
            return false;
        }
        self.filling = true;
        self.basket_told = Some(text.get("playback.snapshots.basket.planning"));
        true
    }

    pub fn basket_planned(&mut self, answer: Result<Plan, RpcError>, text: &Strings) {
        match answer {
            Ok(plan) if plan.faithful => self.question = Some(Question::Basket(plan)),
            Ok(plan) => self.basket_stopped(Some(plan.blocked(text))),
            Err(error) => self.basket_failed(&error, text),
        }
    }

    pub fn basket_stopped(&mut self, told: Option<String>) {
        self.filling = false;
        self.basket_told = told;
    }

    pub fn basket_failed(&mut self, error: &RpcError, text: &Strings) {
        self.basket_stopped(Some(told(&code(error), "loadError", text)));
    }

    pub fn basket_changed(&mut self, plan: &Plan, change: Change, text: &Strings) {
        let told = if change.is_done() {
            let key = format!("playback.snapshots.basket.success.{}", plan.action);
            text.with(&key, &[("name", &plan.target_name)])
        } else {
            change.status(text)
        };
        self.basket_stopped(Some(told));
        if change.is_uncertain() {
            self.uncertain.push((change, Some(String::new())));
        }
    }

    /// Those of before that nobody knows the result of. One made meanwhile is there already.
    pub fn found_uncertain(&mut self, changes: Vec<Change>) {
        for change in changes {
            let mut known = self.uncertain.iter();
            if !known.any(|(known, _)| known.operation_id == change.operation_id) {
                self.uncertain.push((change, Some(String::new())));
            }
        }
    }

    /// Asks about a change nobody knows the result of. Returns false if that is being asked.
    pub fn recover_basket(&mut self, operation: &str) -> bool {
        let mut changes = self.uncertain.iter_mut();
        let change = changes.find(|(change, _)| change.operation_id == operation);
        change.is_some_and(|(_, told)| told.take().is_some())
    }

    pub fn basket_recovered(
        &mut self,
        operation: &str,
        answer: Result<Change, RpcError>,
        text: &Strings,
    ) {
        let mut changes = self.uncertain.iter_mut();
        let change = changes.find(|(change, _)| change.operation_id == operation);
        if let Some((change, said)) = change {
            *said = Some(match answer {
                Ok(new) => {
                    *change = new;
                    String::new()
                }
                Err(error) => told(&code(&error), "recoveryFailed", text),
            });
        }
    }

    /// The user agreed, or did not: then nothing is made.
    pub fn answer(&mut self, agreed: bool, text: &Strings) -> Option<(Question, Value)> {
        let question = self.question.take()?;
        if !agreed {
            match question {
                Question::Playlists(_) => {
                    self.exporting = false;
                    self.playlists_told = None;
                }
                Question::Basket(_) => self.basket_stopped(None),
            }
            return None;
        }
        let params = match &question {
            Question::Playlists(plan) => {
                self.playlists_told = Some(text.get("playback.snapshots.export.planning"));
                json!({
                    "schemaVersion": 1, "operationId": new_id(),
                    "snapshotId": plan.snapshot_id, "name": plan.name,
                })
            }
            Question::Basket(plan) => plan.commit(),
        };
        Some((question, params))
    }
}
