//! The queue as it is shown: what comes next and what was heard, each a page at a time.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Value, json};

use super::player::Description;
use super::session::{Session, Source};

/// Rows of a page.
const PAGE: usize = 100;
/// How often a page that does not come is asked for again without being told to.
const RETRIES: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Upcoming,
    History,
}

impl Section {
    pub fn wire(self) -> &'static str {
        match self {
            Section::Upcoming => "upcoming",
            Section::History => "history",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub occurrence: String,
    pub source: Source,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    occurrence_id: String,
}

/// What the daemon says of one page, before its rows are described.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    occurrences: Vec<Entry>,
    next_cursor: Option<String>,
    section: String,
    section_count: usize,
    main_current_occurrence_id: Option<String>,
    preceding_occurrence_id: Option<String>,
    #[serde(default)]
    following_occurrence_ids: Vec<String>,
    end_of_section: bool,
}

impl Page {
    pub fn read(mut answer: Value) -> Result<Page, String> {
        serde_json::from_value(answer["data"].take()).map_err(|error| error.to_string())
    }

    /// Whether this is what was asked for.
    pub fn is_for(&self, section: Section, session: &Session) -> bool {
        self.section == section.wire()
            && self.main_current_occurrence_id.as_deref() == session.main_occurrence()
    }

    pub fn ids(&self) -> Vec<&str> {
        let entries = self.occurrences.iter();
        entries.map(|entry| &*entry.occurrence_id).collect()
    }
}

/// Where a page starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    Start,
    Cursor(String),
    /// The page with this one in it.
    Around(String),
}

/// What to ask for a page with.
#[derive(Debug, Clone)]
pub struct Request {
    pub section: Section,
    pub turn: u64,
    pub params: Value,
}

#[derive(Debug, Default)]
pub struct Region {
    pub rows: Vec<Row>,
    /// How many there are on all pages, once that is known.
    pub count: Option<usize>,
    pub loading: bool,
    pub failed: bool,
    /// Something of it is not as it should be.
    pub wants_retry: bool,
    page: Page,
    place: Place,
    before: Vec<Place>,
    turn: u64,
    retries: u32,
}

impl Region {
    pub fn has_previous(&self) -> bool {
        !self.before.is_empty() || self.page.preceding_occurrence_id.is_some()
    }

    pub fn has_next(&self) -> bool {
        self.page.next_cursor.is_some()
    }

    fn reset(&mut self) {
        self.turn += 1;
        self.loading = false;
        self.failed = false;
        self.wants_retry = false;
        self.page = Page::default();
        self.place = Place::Start;
        self.before.clear();
        self.retries = 0;
    }

    pub fn can_move_up(&self, index: usize) -> bool {
        !self.loading && (index > 0 || self.page.preceding_occurrence_id.is_some())
    }

    pub fn can_move_down(&self, index: usize) -> bool {
        !self.loading && (index + 1 < self.rows.len() || !self.page.end_of_section)
    }

    /// What to put the row in front of. `None` if it cannot be moved, `Some(None)` for the end.
    fn target(&self, index: usize, up: bool) -> Option<Option<String>> {
        let row = |index: usize| self.rows.get(index).map(|row| row.occurrence.clone());
        if up {
            let before = match index.checked_sub(1) {
                Some(before) => row(before),
                None => self.page.preceding_occurrence_id.clone(),
            };
            return before.map(Some);
        }
        if !self.can_move_down(index) {
            return None;
        }
        let following = (index + 2).checked_sub(self.rows.len());
        Some(match following {
            Some(after) => self.page.following_occurrence_ids.get(after).cloned(),
            None => row(index + 2),
        })
    }

    /// The one nearest to a row that goes away.
    fn survivor(&self, index: usize) -> Option<String> {
        let row = |index: usize| self.rows.get(index).map(|row| row.occurrence.clone());
        row(index + 1)
            .or_else(|| self.page.following_occurrence_ids.first().cloned())
            .or_else(|| row(index.checked_sub(1)?))
            .or_else(|| self.page.preceding_occurrence_id.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Up,
    Down,
    Remove,
}

/// The button to come back to: its row if there still is one, and which it was.
pub type Focus = (Option<String>, Edit);

/// What follows from a page that did not come.
#[derive(Debug, PartialEq, Eq)]
pub enum Failed {
    /// An answer to an earlier question.
    Late,
    /// Look at the session, then ask again at once.
    Now,
    /// The same after so many seconds.
    After(u64),
    /// Not without being told to.
    Rest,
}

#[derive(Debug, Default)]
pub struct Queue {
    pub upcoming: Region,
    pub history: Region,
    /// What the pages are of.
    identity: Option<String>,
    pub editing: bool,
    /// Where the edited row is to be found on the page that comes next.
    around: Option<String>,
    /// What came of the last change, by its key.
    pub told: Option<&'static str>,
    pub focus: Option<Focus>,
    pub retrying_radio: bool,
}

fn identity(session: &Session) -> String {
    let occurrence = session.main_occurrence().unwrap_or("-");
    format!(
        "{}:{}:{}:{occurrence}",
        session.instance_id, session.session_id, session.queue_revision
    )
}

impl Queue {
    pub fn region(&self, section: Section) -> &Region {
        match section {
            Section::Upcoming => &self.upcoming,
            Section::History => &self.history,
        }
    }

    fn region_mut(&mut self, section: Section) -> &mut Region {
        match section {
            Section::Upcoming => &mut self.upcoming,
            Section::History => &mut self.history,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.editing || self.upcoming.loading || self.history.loading
    }

    /// Nothing of it is shown any more.
    pub fn close(&mut self) {
        let turns = (self.upcoming.turn + 1, self.history.turn + 1);
        *self = Queue::default();
        (self.upcoming.turn, self.history.turn) = turns;
    }

    /// Follows the session. Returns the pages to ask for if they are of something else now.
    pub fn follow(&mut self, session: &Session) -> Vec<Request> {
        let now = identity(session);
        if self.identity.as_ref() == Some(&now) || self.editing {
            return Vec::new();
        }
        self.identity = Some(now);
        self.upcoming.reset();
        self.history.reset();
        if let Some(around) = self.around.take() {
            self.upcoming.place = Place::Around(around);
        }
        self.load_all(session)
    }

    fn load_all(&mut self, session: &Session) -> Vec<Request> {
        vec![
            self.load(Section::Upcoming, session),
            self.load(Section::History, session),
        ]
    }

    pub fn load(&mut self, section: Section, session: &Session) -> Request {
        let region = self.region_mut(section);
        region.turn += 1;
        region.loading = true;
        let (cursor, around) = match &region.place {
            Place::Start => (None, None),
            Place::Cursor(cursor) => (Some(cursor), None),
            Place::Around(id) => (None, Some(id)),
        };
        let params = json!({
            "schemaVersion": 1, "sessionId": session.session_id,
            "expectedQueueRevision": session.queue_revision, "section": section.wire(),
            "cursor": cursor, "aroundOccurrenceId": around,
            "expectedMainOccurrenceId": session.main_occurrence(),
            "limit": PAGE,
        });
        Request {
            section,
            turn: region.turn,
            params,
        }
    }

    pub fn turn_page(
        &mut self,
        section: Section,
        next: bool,
        session: &Session,
    ) -> Option<Request> {
        if self.is_busy() {
            return None;
        }
        let region = self.region_mut(section);
        let to = if next {
            let to = Place::Cursor(region.page.next_cursor.clone()?);
            region.before.push(region.place.clone());
            to
        } else {
            let preceding = region.page.preceding_occurrence_id.clone();
            region.before.pop().or(preceding.map(Place::Around))?
        };
        region.place = to;
        Some(self.load(section, session))
    }

    pub fn is_current(&self, section: Section, turn: u64) -> bool {
        self.region(section).turn == turn
    }

    /// Whether a page that did not come is still missing. A change under way reads all of it anyway.
    pub fn wants_again(&self, section: Section, turn: u64) -> bool {
        self.is_current(section, turn) && !self.region(section).loading
    }

    /// The page will be asked for once the session is known.
    pub fn wait(&mut self, section: Section) -> u64 {
        let region = self.region_mut(section);
        region.turn += 1;
        region.loading = true;
        region.turn
    }

    pub fn take(&mut self, section: Section, turn: u64, page: Page, rows: Vec<Description>) {
        if !self.is_current(section, turn) {
            return;
        }
        let region = self.region_mut(section);
        let mut described: HashMap<String, Description> = rows
            .into_iter()
            .map(|row| (row.occurrence_id.clone(), row))
            .collect();
        let rows = page.occurrences.iter();
        region.rows = rows
            .filter_map(|entry| described.remove(&entry.occurrence_id))
            .map(|row| Row {
                occurrence: row.occurrence_id,
                source: row.source,
                title: row.title,
                artist: row.artist,
                status: row.status,
            })
            .collect();
        region.count = Some(page.section_count);
        region.page = page;
        region.loading = false;
        region.failed = false;
        region.wants_retry = region.rows.iter().any(|row| row.status != "available");
        region.retries = 0;
    }

    pub fn failed(&mut self, section: Section, turn: u64, conflict: bool) -> Failed {
        if !self.is_current(section, turn) {
            return Failed::Late;
        }
        let region = self.region_mut(section);
        region.loading = false;
        region.failed = true;
        region.wants_retry = true;
        region.retries += 1;
        let retries = region.retries;
        if conflict {
            // The place may not be there any more.
            region.place = Place::Start;
            region.before.clear();
            region.page = Page::default();
            self.told = Some("playback.queue.conflict");
            if let (Section::Upcoming, Some(focus)) = (section, &mut self.focus) {
                focus.0 = None;
            }
            if retries == 1 {
                return Failed::Now;
            }
        }
        if retries <= RETRIES {
            Failed::After(1 << retries)
        } else {
            Failed::Rest
        }
    }

    /// The user asks for what is missing: it may be tried for as long again.
    pub fn again(&mut self) -> Vec<Section> {
        let sections = [Section::Upcoming, Section::History];
        let wanted = sections.into_iter().filter(|section| {
            let region = self.region(*section);
            region.wants_retry && !region.loading
        });
        let wanted: Vec<Section> = wanted.collect();
        for section in &wanted {
            self.region_mut(*section).retries = 0;
        }
        wanted
    }

    /// The change of a row, as the daemon takes it.
    pub fn edit(&mut self, occurrence: &str, edit: Edit) -> Option<Value> {
        if self.is_busy() {
            return None;
        }
        let region = &self.upcoming;
        let index = region
            .rows
            .iter()
            .position(|row| row.occurrence == occurrence)?;
        let (operation, around) = match edit {
            Edit::Up | Edit::Down => {
                let before = region.target(index, edit == Edit::Up)?;
                let operation = json!({
                    "type": "moveUpcoming", "occurrenceId": occurrence,
                    "beforeOccurrenceId": before,
                });
                (operation, Some(occurrence.to_owned()))
            }
            Edit::Remove => {
                let operation = json!({ "type": "removeUpcoming", "occurrenceIds": [occurrence] });
                (operation, region.survivor(index))
            }
        };
        self.focus = Some((around.clone(), edit));
        self.around = around;
        self.editing = true;
        Some(operation)
    }

    /// The change was made, or was refused with what is told. The pages follow the session next.
    pub fn edited(&mut self, told: &'static str, made: bool) {
        self.editing = false;
        self.told = Some(told);
        // Also where the session looks the same, the pages are read again.
        self.identity = None;
        if !made {
            self.around = None;
        }
    }

    /// The session could not be looked at after a change.
    pub fn lost(&mut self, conflict: bool) {
        self.around = None;
        self.upcoming.failed = true;
        self.upcoming.wants_retry = true;
        if conflict {
            self.told = Some("playback.queue.conflict_refresh_failed");
        }
    }
}

/// What there is to say of the radio that plays, and whether it can be told to try again.
pub fn radio(session: &Session) -> Option<(Vec<String>, bool)> {
    let radio = session.radio.as_ref().filter(|_| session.is_radio())?;
    let transition = radio.transition.as_ref();
    let transition = transition.and_then(|transition| transition.reason.as_ref());
    let reason = radio.reason.as_ref();
    let waiting = radio.status == "waiting";
    let mut keys = Vec::new();
    if let (true, Some(transition), Some(reason)) = (waiting, transition, reason)
        && transition != reason
    {
        keys.push(format!("playback.{transition}"));
    }
    keys.push(match reason.or(transition) {
        Some(reason) => format!("playback.{reason}"),
        None => format!("playback.radio.{}", radio.status),
    });
    Some((keys, waiting && session.playback.status != "error"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::session::tests::session;

    #[test]
    fn one_list_does_not_keep_the_other_from_being_read_again() {
        let mut queue = Queue::default();
        let session = session(1, |_| {});
        let asked = queue.follow(&session);
        assert_eq!(asked.len(), 2);
        for request in &asked {
            let failed = queue.failed(request.section, request.turn, false);
            assert_eq!(failed, Failed::After(2));
        }
        // Both are due at once, and one is on its way when the other comes up.
        queue.load(asked[0].section, &session);
        assert!(!queue.wants_again(asked[0].section, asked[0].turn));
        assert!(queue.wants_again(asked[1].section, asked[1].turn));
    }

    #[test]
    fn a_page_is_not_asked_for_again_for_ever() {
        let mut queue = Queue::default();
        let session = session(1, |_| {});
        let mut turn = queue.follow(&session)[0].turn;
        let mut waits = Vec::new();
        for _ in 0..5 {
            waits.push(queue.failed(Section::Upcoming, turn, true));
            turn = queue.load(Section::Upcoming, &session).turn;
        }
        let expected = [
            Failed::Now,
            Failed::After(4),
            Failed::After(8),
            Failed::Rest,
            Failed::Rest,
        ];
        assert_eq!(waits, expected);
    }
}
