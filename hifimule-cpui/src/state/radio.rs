//! What a radio picks its music from, as the user sets it.

use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use super::numeric::{self, Rules};
use crate::text::Strings;

pub const KINDS: [&str; 3] = ["playlist", "artist", "genre"];
pub const LIBRARY: &str = "library";
pub const ORDERS: [&str; 8] = [
    "random",
    "favorite",
    "playCount",
    "dateCreated",
    "quality",
    "excavation",
    "rediscovery",
    "rarity",
];
/// Sources that can be set at once.
pub const MOST: usize = 8;
/// After the last letter, before it is looked for.
const PAUSE: Duration = Duration::from_millis(250);
const SEED: Rules = Rules {
    required: true,
    integer: true,
    min: 0.0,
    max: 4_294_967_295.0,
    ..numeric::AMOUNT
};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Choice {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedSource {
    server_id: String,
    kind: String,
    #[serde(default, rename = "ref")]
    reference: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    sources: Vec<SavedSource>,
    ordering: Vec<String>,
    seed: u64,
    max_tracks: u64,
}

impl Config {
    pub fn read(mut answer: Value) -> Result<Config, String> {
        serde_json::from_value(answer["data"].take()).map_err(|error| error.to_string())
    }
}

/// What a server offers for what was typed.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    supported: bool,
    #[serde(default)]
    options: Vec<Choice>,
    #[serde(default)]
    has_more: bool,
    selected: Option<Choice>,
    reason: Option<String>,
}

impl Offer {
    pub fn read(mut answer: Value) -> Result<Offer, String> {
        serde_json::from_value(answer["data"].take()).map_err(|error| error.to_string())
    }
}

/// One source, and what is offered for it.
#[derive(Debug, Default)]
pub struct Source {
    /// Tells it from the others for as long as it is shown.
    pub key: u64,
    pub server: String,
    pub kind: String,
    /// Which one, or empty while none is chosen.
    pub reference: String,
    /// What the field shows.
    pub typed: String,
    pub options: Vec<Choice>,
    pub has_more: bool,
    pub loading: bool,
    /// Why nothing is offered, by its key.
    pub told: Option<&'static str>,
    /// The offers are listed below the field.
    pub open: bool,
    pub active: Option<usize>,
    pub focused: bool,
    /// One was just chosen: the field gets the keyboard back, but does not list the offers again.
    pub chosen: bool,
    query: String,
    turn: u64,
    due: Option<Instant>,
}

impl Source {
    pub fn is_library(&self) -> bool {
        self.kind == LIBRARY
    }

    fn is_complete(&self) -> bool {
        self.is_library() || !self.reference.is_empty()
    }

    /// The text of an offer. Several can have the same name.
    pub fn label(&self, index: usize) -> String {
        let choice = &self.options[index];
        let same = self.options.iter();
        let same = same.filter(|other| other.name == choice.name).count();
        if same > 1 {
            format!("{} ({})", choice.name, choice.id)
        } else {
            choice.name.clone()
        }
    }

    /// Moves to the next offer or the one before, round and round.
    pub fn step(&mut self, down: bool) {
        let count = self.options.len();
        if count == 0 {
            return;
        }
        self.open = true;
        self.active = Some(match (self.active, down) {
            (Some(active), true) => (active + 1) % count,
            (None, true) => 0,
            (None | Some(0), false) => count - 1,
            (Some(active), false) => active - 1,
        });
    }

    fn forget_offers(&mut self) {
        self.turn += 1;
        self.due = None;
        self.options.clear();
        self.active = None;
        self.has_more = false;
        self.loading = false;
        self.told = None;
    }
}

/// What to ask a server for.
#[derive(Debug, Clone)]
pub struct Request {
    pub key: u64,
    pub turn: u64,
    pub params: Value,
    offset: usize,
    resolve: bool,
}

/// Where the keyboard goes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Source(u64),
    Input(u64),
    Add,
    Seed,
}

#[derive(Debug, Default)]
pub struct Settings {
    pub sources: Vec<Source>,
    pub order: String,
    pub seed: String,
    pub seed_error: Option<String>,
    pub dirty: bool,
    pub busy: bool,
    pub cancelling: bool,
    pub saving: bool,
    /// What there is to say, by its key.
    pub told: Option<&'static str>,
    pub focus: Option<Focus>,
    ordering: Vec<String>,
    max_tracks: u64,
    loaded: bool,
    /// Counts the changes, to tell whether all of them were saved.
    edits: u64,
    keys: u64,
    /// Counts the starts from here.
    starts: u64,
    /// Counts how often the page was opened.
    turn: u64,
}

impl Settings {
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn turn(&self) -> u64 {
        self.turn
    }

    pub fn is_current(&self, turn: u64) -> bool {
        self.turn == turn
    }

    /// Forgets all of it. What is on its way counts no more.
    pub fn close(&mut self) {
        *self = Settings {
            turn: self.turn + 1,
            keys: self.keys,
            ..Settings::default()
        };
    }

    /// Shows what was saved. Returns what to ask the servers for the names with.
    pub fn show(&mut self, config: Config, has_servers: bool) -> Vec<Request> {
        self.loaded = true;
        self.sources = config
            .sources
            .into_iter()
            .map(|saved| {
                self.keys += 1;
                Source {
                    key: self.keys,
                    server: saved.server_id,
                    kind: saved.kind,
                    reference: saved.reference,
                    ..Source::default()
                }
            })
            .collect();
        self.order = config
            .ordering
            .first()
            .map_or_else(|| ORDERS[0].to_owned(), String::clone);
        self.ordering = config.ordering;
        self.seed = config.seed.to_string();
        self.max_tracks = config.max_tracks;
        self.told = (!has_servers).then_some("playback.selection.no_servers");
        let named = self
            .sources
            .iter_mut()
            .filter(|source| !source.is_library());
        named.map(|source| request(source, 0, true)).collect()
    }

    pub fn can_add(&self, has_servers: bool) -> bool {
        self.loaded && !self.busy && !self.saving && self.sources.len() < MOST && has_servers
    }

    pub fn can_save(&self) -> bool {
        self.loaded
            && !self.busy
            && !self.saving
            && self.dirty
            && self.sources.iter().all(Source::is_complete)
    }

    pub fn can_start(&self) -> bool {
        self.loaded && !self.busy && !self.cancelling && !self.saving && !self.dirty
    }

    pub fn can_cancel(&self) -> bool {
        self.busy && !self.cancelling
    }

    pub fn changed(&mut self) {
        self.edits += 1;
        self.dirty = true;
    }

    pub fn add(&mut self, server: &str) -> Request {
        self.keys += 1;
        self.sources.push(Source {
            key: self.keys,
            server: server.to_owned(),
            kind: KINDS[0].to_owned(),
            ..Source::default()
        });
        self.changed();
        request(self.sources.last_mut().expect("just added"), 0, false)
    }

    pub fn remove(&mut self, key: u64) {
        let Some(index) = self.sources.iter().position(|source| source.key == key) else {
            return;
        };
        self.sources.remove(index);
        self.changed();
        let next = index.min(self.sources.len().saturating_sub(1));
        let next = self.sources.get(next);
        self.focus = Some(next.map_or(Focus::Add, |next| Focus::Source(next.key)));
    }

    pub fn source(&mut self, key: u64) -> Option<&mut Source> {
        self.sources.iter_mut().find(|source| source.key == key)
    }

    /// Another server or kind: what was chosen is not there.
    pub fn restart(&mut self, key: u64) -> Option<Request> {
        self.changed();
        let source = self.source(key)?;
        source.reference.clear();
        source.typed.clear();
        source.query.clear();
        source.open = false;
        source.forget_offers();
        (!source.is_library()).then(|| request(source, 0, false))
    }

    /// Something was typed, and is looked for once no more is.
    pub fn typed(&mut self, key: u64, now: Instant) {
        self.changed();
        if let Some(source) = self.source(key) {
            source.query = source.typed.trim().to_owned();
            source.reference.clear();
            source.forget_offers();
            source.open = true;
            source.due = Some(now + PAUSE);
        }
    }

    /// What is to be looked for now, and when to come back.
    pub fn due(&mut self, now: Instant) -> (Vec<Request>, Option<Duration>) {
        let mut requests = Vec::new();
        let mut next: Option<Duration> = None;
        for source in &mut self.sources {
            match source.due {
                Some(due) if due <= now => requests.push(request(source, 0, false)),
                Some(due) => next = Some(next.map_or(due - now, |next| next.min(due - now))),
                None => {}
            }
        }
        (requests, next)
    }

    pub fn more(&mut self, key: u64) -> Option<Request> {
        let source = self.source(key)?;
        let offset = source.options.len();
        (source.has_more && !source.loading).then(|| request(source, offset, false))
    }

    pub fn choose(&mut self, key: u64, index: usize) {
        let Some(source) = self.source(key) else {
            return;
        };
        let Some(choice) = source.options.get(index).cloned() else {
            return;
        };
        source.reference = choice.id;
        source.typed = choice.name;
        source.query.clear();
        source.open = false;
        source.active = None;
        source.chosen = !source.focused;
        // What is still on its way was for something else.
        source.turn += 1;
        source.due = None;
        source.loading = false;
        source.has_more = false;
        self.changed();
        self.focus = Some(Focus::Input(key));
    }

    pub fn offered(&mut self, request: &Request, offer: Option<Offer>) {
        let Some(source) = self.source(request.key) else {
            return;
        };
        if source.turn != request.turn {
            return;
        }
        source.loading = false;
        let Some(offer) = offer else {
            source.told = Some("playback.selection.unavailable");
            return;
        };
        if !offer.supported {
            let reason = offer.reason.as_deref();
            source.has_more = false;
            source.told = Some(if reason == Some("UNSUPPORTED_CAPABILITY") {
                "playback.selection.unsupported"
            } else {
                "playback.selection.unavailable"
            });
            if source.typed.is_empty() {
                source.typed.clone_from(&source.reference);
            }
            return;
        }
        if request.resolve && !source.reference.is_empty() {
            let known = offer.options.iter();
            let known = known.clone().find(|choice| choice.id == source.reference);
            let selected = offer.selected.as_ref().or(known);
            source.typed = selected.map_or_else(
                || source.reference.clone(),
                |selected| selected.name.clone(),
            );
        }
        source.told = offer
            .options
            .is_empty()
            .then_some("playback.selection.no_inputs");
        source.has_more = offer.has_more;
        if request.offset == 0 {
            source.options.clear();
        }
        for choice in offer.options {
            if !source.options.iter().any(|known| known.id == choice.id) {
                source.options.push(choice);
            }
        }
    }

    pub fn check_seed(&mut self, text: &Strings) -> bool {
        self.seed_error = numeric::error(&self.seed, SEED, text);
        self.seed_error.is_none()
    }

    /// What to save, and which changes that is.
    pub fn save(&mut self, text: &Strings) -> Option<(u64, Value)> {
        if !self.can_save() {
            return None;
        }
        if !self.check_seed(text) {
            self.focus = Some(Focus::Seed);
            return None;
        }
        // It may be written with an exponent, but it is a whole number.
        let seed = self.seed.trim().parse::<f64>().ok()? as u64;
        if self.ordering.first() != Some(&self.order) {
            self.ordering = vec![self.order.clone()];
        }
        let sources = self.sources.iter().map(|source| {
            json!({ "serverId": source.server, "kind": source.kind, "ref": source.reference })
        });
        self.saving = true;
        let config = json!({
            "schemaVersion": 1, "sources": sources.collect::<Vec<_>>(),
            "ordering": self.ordering, "seed": seed, "maxTracks": self.max_tracks,
        });
        Some((self.edits, config))
    }

    pub fn saved(&mut self, edits: u64, done: bool) {
        self.saving = false;
        self.told = Some(if !done {
            "playback.selection.save_failed"
        } else if self.edits == edits {
            self.dirty = false;
            "playback.selection.saved"
        } else {
            "playback.selection.save_again"
        });
    }

    /// Returns the turn of the start.
    pub fn start(&mut self) -> Option<u64> {
        if !self.can_start() {
            return None;
        }
        self.busy = true;
        self.told = Some("playback.selection.starting");
        self.starts += 1;
        Some(self.starts)
    }

    pub fn started(&mut self, start: u64, told: &'static str) {
        if self.busy && self.starts == start {
            self.busy = false;
            self.told = Some(told);
        }
    }

    pub fn cancelled(&mut self, done: bool) {
        self.cancelling = false;
        if !done {
            self.told = Some("playback.selection.cancel_failed");
        } else if self.busy {
            self.busy = false;
            self.told = Some("playback.selection.cancelled");
        }
    }
}

fn request(source: &mut Source, offset: usize, resolve: bool) -> Request {
    source.turn += 1;
    source.due = None;
    source.loading = true;
    if offset == 0 {
        source.options.clear();
        source.active = None;
        source.has_more = false;
        source.told = Some("playback.selection.loading");
    }
    let mut params = json!({
        "schemaVersion": 1, "serverId": source.server, "kind": source.kind, "offset": offset,
        "query": source.query,
    });
    if resolve && !source.reference.is_empty() {
        params["ref"] = json!(source.reference);
    }
    Request {
        key: source.key,
        turn: source.turn,
        params,
        offset,
        resolve,
    }
}
