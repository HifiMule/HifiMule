//! Setting up how a server fills what is left of a device.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use super::numeric::{self, AMOUNT, Rules};
use crate::state::basket::format_size;
use crate::text::Strings;

const GB: f64 = 1_073_741_824.0;
const HOUR: f64 = 3600.0;
const COUNT: f64 = 4_294_967_295.0;

pub const KINDS: [&str; 4] = ["library", "favorites", "history", "playlist"];
pub const UNITS: [&str; 3] = ["track", "album", "artist"];
pub const ORDERS: [&str; 8] = [
    "favorite",
    "playCount",
    "dateCreated",
    "quality",
    "excavation",
    "rediscovery",
    "random",
    "rarity",
];
pub const TRAITS: [&str; 6] = ["studio", "live", "remastered", "remix", "acoustic", "demo"];
/// When a rule applies, and the name of that in the catalogue.
pub const WINDOWS: [(&str, &str); 3] = [
    ("timeOfDay", "time_of_day"),
    ("months", "months"),
    ("dateRange", "date_range"),
];

/// Tells the entries of a list apart, wherever they move.
fn new_key() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Gigabytes,
    Hours,
    Count,
    Recent,
    Hour,
    Month,
    Day,
    Weight,
    Months,
}

impl Kind {
    fn rules(self) -> Rules {
        let whole = |min, max| Rules {
            required: true,
            integer: true,
            min,
            max,
            ..AMOUNT
        };
        match self {
            Kind::Gigabytes => Rules {
                scale: Some(GB),
                ..AMOUNT
            },
            Kind::Hours => Rules {
                scale: Some(HOUR),
                ..AMOUNT
            },
            Kind::Count => Rules {
                required: false,
                ..whole(0.0, COUNT)
            },
            Kind::Recent => whole(0.0, 100.0),
            Kind::Hour => whole(0.0, 23.0),
            Kind::Month => whole(1.0, 12.0),
            Kind::Day => whole(1.0, 31.0),
            Kind::Weight => Rules {
                single: true,
                ..AMOUNT
            },
            Kind::Months => AMOUNT,
        }
    }

    /// How a stored value reads in the field.
    fn show(self, stored: &Value) -> String {
        let number = stored.as_f64();
        let scaled = |unit: f64| number.filter(|number| *number > 0.0).map(|n| n / unit);
        let shown = match self {
            Kind::Gigabytes => scaled(GB),
            Kind::Hours => scaled(HOUR),
            Kind::Months => {
                let months = stored.as_array().into_iter().flatten();
                let months: Vec<String> = months.map(Value::to_string).collect();
                return months.join(", ");
            }
            _ => number,
        };
        shown.map_or_else(String::new, |number| number.to_string())
    }
}

/// A number as it is typed, which may not be one yet.
#[derive(Debug, Clone)]
pub struct Field {
    pub key: u64,
    kind: Kind,
    pub typed: String,
    /// What was stored, and how that reads: untouched, it goes back without a rounding.
    stored: (String, Value),
    /// Its mistakes are shown once it was changed or looked at.
    pub checked: bool,
}

impl Field {
    fn new(kind: Kind, stored: &Value) -> Field {
        let typed = kind.show(stored);
        Field {
            key: new_key(),
            kind,
            typed: typed.clone(),
            stored: (typed, stored.clone()),
            checked: false,
        }
    }

    fn or(kind: Kind, stored: &Value, otherwise: Value) -> Field {
        Field::new(kind, if stored.is_null() { &otherwise } else { stored })
    }

    fn propose(&mut self, number: u32) {
        if self.typed.trim().is_empty() {
            self.typed = number.to_string();
        }
    }

    fn error(&self, text: &Strings) -> Option<String> {
        match self.kind {
            Kind::Months => numeric::months_error(&self.typed, text),
            kind => numeric::error(&self.typed, kind.rules(), text),
        }
    }

    /// What is wrong with it, if that is to be shown.
    pub fn told(&self, text: &Strings) -> Option<String> {
        self.checked.then(|| self.error(text)).flatten()
    }

    pub fn hint(&self, text: &Strings) -> String {
        match self.kind {
            Kind::Gigabytes => text.get("numeric.gb_hint"),
            Kind::Hours => text.get("numeric.hours_hint"),
            Kind::Weight => text.get("numeric.weight_hint"),
            Kind::Months => text.get("basket.autofill.context_months_hint"),
            kind => {
                let rules = kind.rules();
                let (min, max) = (rules.min.to_string(), rules.max.to_string());
                text.with("numeric.whole_hint", &[("min", &min), ("max", &max)])
            }
        }
    }

    fn number(&self) -> Option<f64> {
        self.typed.trim().parse().ok()
    }

    /// Null if it is empty.
    fn value(&self) -> Value {
        if self.typed == self.stored.0 {
            return self.stored.1.clone();
        }
        let scaled = |unit: f64| match self.number() {
            Some(number) if number > 0.0 => json!((number * unit).round() as u64),
            _ => Value::Null,
        };
        match self.kind {
            Kind::Gigabytes => scaled(GB),
            Kind::Hours => scaled(HOUR),
            Kind::Weight => self.number().map_or(Value::Null, Value::from),
            Kind::Months => {
                let months = self.typed.split(',');
                let months = months.filter_map(|month| month.trim().parse::<f64>().ok());
                months.map(|month| month as u64).collect()
            }
            _ => self.number().map_or(Value::Null, |n| json!(n as u64)),
        }
    }
}

/// Where tracks are taken from.
#[derive(Debug, Clone)]
pub struct Source {
    pub key: u64,
    pub kind: String,
    /// The playlist, if it is one.
    pub playlist: String,
    /// From 0 to 1.
    pub share: Option<f64>,
}

impl Source {
    pub fn new(kind: &str) -> Source {
        Source {
            key: new_key(),
            kind: kind.to_owned(),
            playlist: String::new(),
            share: None,
        }
    }

    fn read(stored: &Value) -> Source {
        Source {
            playlist: words(&stored["ref"]).unwrap_or_default(),
            share: stored["share"].as_f64(),
            ..Source::new(stored["kind"].as_str().unwrap_or(KINDS[0]))
        }
    }

    pub fn is_playlist(&self) -> bool {
        self.kind == "playlist"
    }

    fn build(&self, shared: bool) -> Value {
        let mut built = json!({ "kind": self.kind });
        if self.is_playlist() && !self.playlist.is_empty() {
            built["ref"] = self.playlist.clone().into();
        }
        if let Some(share) = self.share.filter(|_| shared) {
            built["share"] = share.clamp(0.0, 1.0).into();
        }
        built
    }
}

/// What is added at some time of the day or year.
#[derive(Debug, Clone)]
pub struct Rule {
    pub key: u64,
    /// One of `WINDOWS`.
    pub window: String,
    pub start_hour: Field,
    pub end_hour: Field,
    pub months: Field,
    pub start_month: Field,
    pub start_day: Field,
    pub end_month: Field,
    pub end_day: Field,
    pub sources: String,
    pub weight: Field,
    pub include_genres: String,
    pub exclude_genres: String,
    pub include_tags: String,
    pub exclude_tags: String,
}

impl Rule {
    pub fn read(stored: &Value) -> Rule {
        let window = &stored["window"];
        let named = |(name, _): &(&str, &str)| window[*name].is_object();
        let named = WINDOWS.into_iter().find(named);
        let (hours, range) = (&window["timeOfDay"], &window["dateRange"]);
        let (start, end) = (&range["start"], &range["end"]);
        Rule {
            key: new_key(),
            window: named.unwrap_or(WINDOWS[0]).0.to_owned(),
            start_hour: Field::or(Kind::Hour, &hours["startHour"], 6.into()),
            end_hour: Field::or(Kind::Hour, &hours["endHour"], 11.into()),
            months: Field::or(Kind::Months, &window["months"]["months"], json!([12])),
            start_month: Field::or(Kind::Month, &start[0], 12.into()),
            start_day: Field::or(Kind::Day, &start[1], 15.into()),
            end_month: Field::or(Kind::Month, &end[0], 1.into()),
            end_day: Field::or(Kind::Day, &end[1], 5.into()),
            sources: listed(&stored["sourceRefs"]),
            weight: Field::new(Kind::Weight, &stored["weight"]),
            include_genres: listed(&stored["includeGenres"]),
            exclude_genres: listed(&stored["excludeGenres"]),
            include_tags: listed(&stored["includeTags"]),
            exclude_tags: listed(&stored["excludeTags"]),
        }
    }

    /// Those that are asked for.
    fn fields(&mut self) -> Vec<&mut Field> {
        let mut fields = match &*self.window {
            "months" => vec![&mut self.months],
            "dateRange" => vec![
                &mut self.start_month,
                &mut self.start_day,
                &mut self.end_month,
                &mut self.end_day,
            ],
            _ => vec![&mut self.start_hour, &mut self.end_hour],
        };
        fields.push(&mut self.weight);
        fields
    }

    fn build(&self) -> Value {
        let window = match &*self.window {
            "months" => json!({ "months": { "months": self.months.value() } }),
            "dateRange" => json!({ "dateRange": {
                "start": [self.start_month.value(), self.start_day.value()],
                "end": [self.end_month.value(), self.end_day.value()],
            } }),
            _ => json!({ "timeOfDay": {
                "startHour": self.start_hour.value(), "endHour": self.end_hour.value(),
            } }),
        };
        let mut built = json!({
            "window": window,
            "sourceRefs": split(&self.sources),
            "includeTags": split(&self.include_tags),
            "excludeTags": split(&self.exclude_tags),
            "includeGenres": split(&self.include_genres),
            "excludeGenres": split(&self.exclude_genres),
        });
        put(&mut built, "weight", self.weight.value());
        built
    }
}

fn words(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn strings(value: &Value) -> Vec<String> {
    let all = value.as_array().into_iter().flatten();
    all.filter_map(words).collect()
}

fn listed(value: &Value) -> String {
    strings(value).join(", ")
}

fn split(typed: &str) -> Vec<&str> {
    let parts = typed.split(',').map(str::trim);
    parts.filter(|part| !part.is_empty()).collect()
}

/// Leaves out what is null.
fn put(object: &mut Value, name: &str, value: Value) {
    if !value.is_null() {
        object[name] = value;
    }
}

/// A share of the whole, unless it is none.
fn part(share: f64) -> Value {
    let share = share.clamp(0.0, 1.0);
    if share > 0.0 {
        share.into()
    } else {
        Value::Null
    }
}

fn positive(value: Value) -> Value {
    if value.as_f64().is_some_and(|number| number > 0.0) {
        value
    } else {
        Value::Null
    }
}

/// All of a pipeline, as it is being changed.
#[derive(Debug, Clone)]
pub struct Draft {
    pub enabled: bool,
    /// Only episodes of the shows picked.
    pub picks_shows: bool,
    shows: BTreeSet<String>,
    pub recent: Field,
    pub unplayed: bool,
    /// Genres left out, separated by commas; the other filters have no field.
    pub exclude_genres: String,
    filter: Value,
    pub sources: Vec<Source>,
    pub fallback: Vec<Source>,
    pub unit: String,
    pub ordering: Vec<String>,
    pub cooldown: Field,
    pub played_exclusion: bool,
    pub stable_core: f64,
    pub repeat_tolerance: f64,
    pub tiers: Vec<Source>,
    pub size: Field,
    pub hours: Field,
    pub headroom: Field,
    pub encoding: bool,
    pub best_version: bool,
    pub versions: Vec<String>,
    pub rarity: bool,
    pub legendary: Field,
    pub rare: Field,
    pub common: Field,
    pub rare_plays: Field,
    pub pity: bool,
    pub threshold: Field,
    pub pity_ratio: f64,
    pub discovery: Field,
    pub context: bool,
    pub rules: Vec<Rule>,
    pub spotlight: bool,
    pub spotlight_share: f64,
    pub album_ratio: f64,
    pub min_favorites: Field,
    pub coherence: bool,
}

/// A part of the advanced settings that can be folded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Sources,
    Unit,
    Promotion,
    Ordering,
    Memory,
    Quality,
    Rarity,
    Pity,
    Context,
}

impl Draft {
    pub fn read(stored: &Value) -> Draft {
        let on = |value: &Value| value.as_bool().unwrap_or(false);
        let part = |value: &Value| value.as_f64().unwrap_or(0.0);
        let sources = |value: &Value| -> Vec<Source> {
            let all = value.as_array().into_iter().flatten();
            all.map(Source::read).collect()
        };
        let count = |value: &Value| Field::new(Kind::Count, value);
        let weight = |value: &Value| Field::new(Kind::Weight, value);
        let podcasts = &stored["podcastRetention"];
        let (memory, budget) = (&stored["memory"], &stored["budget"]);
        let (rarity, pity) = (&stored["rarity"], &stored["pity"]);
        let promotion = &stored["promotion"];
        let mut taken = sources(&stored["sources"]);
        if taken.is_empty() {
            taken.push(Source::new(KINDS[0]));
        }
        let mut ordering = strings(&stored["ordering"]);
        if ordering.is_empty() {
            ordering = ORDERS[..3].iter().map(|key| (*key).to_owned()).collect();
        }
        let rules = stored["context"]["rules"].as_array();
        let mut versions = Vec::new();
        for version in strings(&stored["quality"]["versionPreference"]) {
            if !versions.contains(&version) {
                versions.push(version);
            }
        }
        let cooldown = positive(memory["cooldownWeeks"].clone());
        Draft {
            enabled: on(&stored["enabled"]),
            picks_shows: podcasts["mode"] == "selectedShows",
            shows: strings(&podcasts["showIds"]).into_iter().collect(),
            recent: Field::or(Kind::Recent, &podcasts["recentCount"], 10.into()),
            unplayed: on(&podcasts["unplayedOnly"]),
            exclude_genres: listed(&stored["filter"]["excludeGenres"]),
            filter: stored["filter"].clone(),
            sources: taken,
            fallback: sources(&stored["fallback"]),
            unit: words(&stored["unit"]).unwrap_or_else(|| UNITS[0].to_owned()),
            ordering,
            cooldown: Field::new(Kind::Count, &cooldown),
            played_exclusion: on(&memory["playedExclusion"]),
            stable_core: part(&memory["stableCorePct"]),
            repeat_tolerance: part(&memory["repeatTolerance"]),
            tiers: sources(&memory["tiers"]),
            size: Field::new(Kind::Gigabytes, &budget["maxBytes"]),
            hours: Field::new(Kind::Hours, &budget["targetDurationSecs"]),
            headroom: Field::new(Kind::Gigabytes, &budget["headroomBytes"]),
            encoding: on(&budget["encodingFromGoals"]),
            best_version: on(&stored["quality"]["bestVersion"]),
            versions,
            rarity: on(&rarity["enabled"]),
            legendary: weight(&rarity["legendaryWeight"]),
            rare: weight(&rarity["rareWeight"]),
            common: weight(&rarity["commonWeight"]),
            rare_plays: count(&rarity["rareMaxPlays"]),
            pity: on(&pity["enabled"]),
            threshold: count(&pity["thresholdSyncs"]),
            pity_ratio: pity["guaranteedRatio"].as_f64().unwrap_or(0.25),
            discovery: count(&pity["discoveryMaxPlays"]),
            context: on(&stored["context"]["enabled"]),
            rules: rules.into_iter().flatten().map(Rule::read).collect(),
            spotlight: on(&promotion["spotlight"]),
            spotlight_share: promotion["spotlightShare"].as_f64().unwrap_or(0.5),
            album_ratio: part(&promotion["albumTrackRatio"]),
            min_favorites: count(&promotion["promoteAlbumMinFavorites"]),
            coherence: on(&promotion["coherence"]),
        }
    }

    pub fn has_show(&self, id: &str) -> bool {
        self.shows.contains(id)
    }

    pub fn pick_show(&mut self, id: &str, picked: bool) {
        if picked {
            self.shows.insert(id.to_owned());
        } else {
            self.shows.remove(id);
        }
    }

    pub fn set_rarity(&mut self, on: bool) {
        self.rarity = on;
        if on {
            self.legendary.propose(3);
            self.rare.propose(2);
            self.common.propose(1);
            self.rare_plays.propose(5);
        }
    }

    pub fn set_pity(&mut self, on: bool) {
        self.pity = on;
        if on {
            self.threshold.propose(3);
            self.discovery.propose(0);
        }
    }

    pub fn set_context(&mut self, on: bool) {
        self.context = on;
        if on && self.rules.is_empty() {
            self.rules.push(Rule::read(&Value::Null));
        }
    }

    pub fn set_spotlight(&mut self, on: bool) {
        self.spotlight = on;
        if on && self.spotlight_share == 0.0 {
            self.spotlight_share = 0.5;
        }
    }

    pub fn move_order(&mut self, index: usize, up: bool) {
        let other = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1)
        };
        if let Some(other) = other.filter(|other| *other < self.ordering.len()) {
            self.ordering.swap(index, other);
        }
    }

    pub fn move_version(&mut self, index: usize, up: bool) {
        let other = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1)
        };
        if let Some(other) = other.filter(|other| *other < self.versions.len()) {
            self.versions.swap(index, other);
        }
    }

    pub fn orders_left(&self) -> Vec<&'static str> {
        let used = |order: &&str| !self.ordering.iter().any(|used| used == order);
        ORDERS.into_iter().filter(used).collect()
    }

    pub fn versions_left(&self) -> Vec<&'static str> {
        let used = |version: &&str| !self.versions.iter().any(|used| used == version);
        TRAITS.into_iter().filter(used).collect()
    }

    /// The numbers that count, from top to bottom, and where those of the advanced settings are.
    fn fields(&mut self, podcasts: bool) -> Vec<(Option<Option<Stage>>, &mut Field)> {
        if podcasts {
            return vec![(None, &mut self.recent), (None, &mut self.size)];
        }
        let within = |stage: Stage| Some(Some(stage));
        let mut fields = vec![
            (within(Stage::Promotion), &mut self.min_favorites),
            (within(Stage::Memory), &mut self.cooldown),
        ];
        if self.rarity {
            let all = [
                &mut self.legendary,
                &mut self.rare,
                &mut self.common,
                &mut self.rare_plays,
            ];
            fields.extend(all.map(|field| (within(Stage::Rarity), field)));
        }
        if self.pity {
            let all = [&mut self.threshold, &mut self.discovery];
            fields.extend(all.map(|field| (within(Stage::Pity), field)));
        }
        if self.context {
            let all = self.rules.iter_mut().flat_map(Rule::fields);
            fields.extend(all.map(|field| (within(Stage::Context), field)));
        }
        fields.push((None, &mut self.size));
        fields.push((Some(None), &mut self.hours));
        fields.push((Some(None), &mut self.headroom));
        fields
    }

    /// What the daemon keeps.
    pub fn build(&self) -> Value {
        let share = |list: &[Source]| -> Vec<Value> {
            let shared = list.len() > 1;
            list.iter().map(|source| source.build(shared)).collect()
        };
        let on = |on: bool| if on { Value::Bool(true) } else { Value::Null };
        let mut memory = Value::Object(Map::new());
        put(
            &mut memory,
            "cooldownWeeks",
            positive(self.cooldown.value()),
        );
        put(&mut memory, "playedExclusion", on(self.played_exclusion));
        put(&mut memory, "stableCorePct", part(self.stable_core));
        put(&mut memory, "repeatTolerance", part(self.repeat_tolerance));
        let tiers = self.tiers.iter();
        let tiers = tiers.filter(|tier| !tier.is_playlist() || !tier.playlist.is_empty());
        let tiers: Vec<Value> = tiers.map(|tier| tier.build(false)).collect();
        if !tiers.is_empty() {
            memory["tiers"] = tiers.into();
        }
        let mut budget = Value::Object(Map::new());
        put(&mut budget, "maxBytes", self.size.value());
        put(
            &mut budget,
            "targetDurationSecs",
            positive(self.hours.value()),
        );
        put(
            &mut budget,
            "headroomBytes",
            positive(self.headroom.value()),
        );
        put(&mut budget, "encodingFromGoals", on(self.encoding));
        let mut quality = Value::Object(Map::new());
        put(&mut quality, "bestVersion", on(self.best_version));
        if !self.versions.is_empty() {
            quality["versionPreference"] = self.versions.clone().into();
        }
        let mut rarity = Value::Object(Map::new());
        if self.rarity {
            rarity["enabled"] = true.into();
            put(&mut rarity, "legendaryWeight", self.legendary.value());
            put(&mut rarity, "rareWeight", self.rare.value());
            put(&mut rarity, "commonWeight", self.common.value());
            put(&mut rarity, "rareMaxPlays", self.rare_plays.value());
        }
        let mut pity = Value::Object(Map::new());
        if self.pity {
            pity["enabled"] = true.into();
            put(&mut pity, "thresholdSyncs", self.threshold.value());
            pity["guaranteedRatio"] = self.pity_ratio.clamp(0.0, 1.0).into();
            put(&mut pity, "discoveryMaxPlays", self.discovery.value());
        }
        let mut context = Value::Object(Map::new());
        if self.context {
            let rules: Vec<Value> = self.rules.iter().map(Rule::build).collect();
            context = json!({ "enabled": true, "rules": rules });
        }
        let mut promotion = Value::Object(Map::new());
        if self.spotlight {
            promotion["spotlight"] = true.into();
            put(&mut promotion, "spotlightShare", part(self.spotlight_share));
        }
        put(&mut promotion, "albumTrackRatio", part(self.album_ratio));
        let favorites = positive(self.min_favorites.value());
        put(&mut promotion, "promoteAlbumMinFavorites", favorites);
        put(&mut promotion, "coherence", on(self.coherence));
        let recent = self.recent.value().as_f64().unwrap_or(10.0);
        json!({
            "enabled": self.enabled,
            "podcastRetention": {
                "recentCount": recent.clamp(0.0, 100.0) as u64,
                "unplayedOnly": self.unplayed,
                "mode": if self.picks_shows { "selectedShows" } else { "latest" },
                "showIds": self.shows,
            },
            "filter": {
                "includeTags": strings(&self.filter["includeTags"]),
                "excludeTags": strings(&self.filter["excludeTags"]),
                "includeGenres": strings(&self.filter["includeGenres"]),
                "excludeGenres": split(&self.exclude_genres),
            },
            "sources": share(&self.sources),
            "unit": self.unit,
            "ordering": self.ordering,
            "memory": memory,
            "budget": budget,
            "fallback": share(&self.fallback),
            "quality": quality,
            "rarity": rarity,
            "pity": pity,
            "context": context,
            "promotion": promotion,
        })
    }
}

/// What the server offers to fill from.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub podcasts: bool,
    pub genres: bool,
    /// Id and name; `None` if the server has no playlists.
    pub playlists: Option<Vec<(String, String)>>,
    pub shows: Vec<(String, String)>,
}

/// What the pipeline would add now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    Nothing,
    Computing,
    NoRoom,
    Failed,
    /// Tracks and bytes.
    Found(usize, u64),
}

impl Preview {
    pub fn told(&self, text: &Strings) -> Option<String> {
        let key = match self {
            Preview::Nothing => return None,
            Preview::Computing => "preview_loading",
            Preview::NoRoom => "preview_no_space",
            Preview::Failed => "preview_error",
            Preview::Found(0, _) => "preview_empty",
            Preview::Found(count, size) => {
                let (count, size) = (count.to_string(), format_size(*size));
                let values = [("count", &*count), ("size", &*size)];
                return Some(text.with("basket.autofill.preview_result", &values));
            }
        };
        Some(text.get(&format!("basket.autofill.{key}")))
    }
}

/// The lists that entries are added to and taken out of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List {
    Sources,
    Fallback,
    Ordering,
    Tiers,
    Versions,
    Rules,
}

/// Where the keyboard goes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Field(u64),
    Remove(List, usize),
    /// The button that moves an entry up (true) or down.
    Move(List, usize, bool),
    Add(List),
}

/// Where the keyboard goes when an entry is gone, and `left` are left.
pub fn after_removal(list: List, index: usize, left: usize) -> Focus {
    match left.checked_sub(1) {
        Some(last) => Focus::Remove(list, index.min(last)),
        None => Focus::Add(list),
    }
}

/// The same when an entry has moved: along with it, and off a button that has no more to do.
pub fn after_move(list: List, index: usize, up: bool, count: usize) -> Focus {
    let now = if up { index - 1 } else { index + 1 };
    let ended = if up { now == 0 } else { now + 1 == count };
    Focus::Move(list, now, up != ended)
}

/// The dialog that sets a server's pipeline.
#[derive(Debug, Clone)]
pub struct Filler {
    pub server: String,
    pub name: String,
    pub draft: Draft,
    pub offers: Loaded,
    pub advanced: bool,
    /// Which stages are unfolded.
    pub open: [bool; 9],
    /// What is left of the device, if that is known.
    room: Option<u64>,
    pub shown: Preview,
    /// A preview is under way, even if nobody waits for it any more.
    pub busy: bool,
    turn: u64,
    pub saving: bool,
    pub error: Option<&'static str>,
    /// The field that the keyboard goes to next.
    pub focus: Option<Focus>,
}

impl Filler {
    pub fn new(
        server: &str,
        name: &str,
        pipeline: Option<&Value>,
        offers: Loaded,
        room: Option<u64>,
    ) -> Filler {
        Filler {
            server: server.to_owned(),
            name: name.to_owned(),
            draft: Draft::read(pipeline.unwrap_or(&Value::Null)),
            offers,
            advanced: false,
            open: [true; 9],
            room,
            shown: Preview::Nothing,
            busy: false,
            turn: 0,
            saving: false,
            error: None,
            focus: None,
        }
    }

    /// Something was changed: what was found out before does not hold any more.
    pub fn changed(&mut self) {
        self.turn += 1;
        self.shown = Preview::Nothing;
        self.error = None;
    }

    /// Whether every number is one. Goes to the first that is not.
    fn check(&mut self, text: &Strings) -> bool {
        let mut wrong = None;
        for (place, field) in self.draft.fields(self.offers.podcasts) {
            field.checked = true;
            if wrong.is_none() && field.error(text).is_some() {
                wrong = Some((place, field.key));
            }
        }
        let Some((place, key)) = wrong else {
            return true;
        };
        self.focus = Some(Focus::Field(key));
        self.advanced |= place.is_some();
        if let Some(stage) = place.flatten() {
            self.open[stage as usize] = true;
        }
        false
    }

    /// The pipeline to save, if there is nothing wrong with it.
    pub fn save(&mut self, text: &Strings) -> Option<Value> {
        self.error = None;
        if self.saving || !self.check(text) {
            return None;
        }
        if self.offers.podcasts && self.draft.picks_shows {
            let shows = &self.offers.shows;
            if !shows.is_empty() {
                // One the server has no more could not be unpicked.
                let known = |id: &String| shows.iter().any(|(known, _)| known == id);
                self.draft.shows.retain(known);
            }
            if self.draft.shows.is_empty() {
                self.error = Some("basket.autofill.podcast_select_required");
                return None;
            }
        }
        self.saving = true;
        Some(self.draft.build())
    }

    /// What to ask to find out what would be added, if that has to be asked.
    pub fn preview(&mut self, excluded: &[&str], text: &Strings) -> Option<(u64, Value)> {
        if self.busy || !self.check(text) {
            return None;
        }
        if !self.draft.enabled {
            self.shown = Preview::Found(0, 0);
            return None;
        }
        let pipeline = self.draft.build();
        let max = pipeline["budget"]["maxBytes"].as_u64();
        let max = max.into_iter().chain(self.room).min();
        if max == Some(0) {
            self.shown = Preview::NoRoom;
            return None;
        }
        let mut params = json!({
            "serverId": self.server, "pipeline": pipeline, "excludeItemIds": excluded,
        });
        put(&mut params, "maxBytes", json!(max));
        self.busy = true;
        self.shown = Preview::Computing;
        Some((self.turn, params))
    }

    /// Takes the answer; false if something was changed since it was asked for.
    pub fn previewed(&mut self, turn: u64, answer: Result<&Value, ()>) -> bool {
        self.busy = false;
        if self.turn != turn {
            return false;
        }
        self.shown = match answer.map(Value::as_array) {
            Ok(Some(tracks)) => {
                let sizes = tracks
                    .iter()
                    .filter_map(|track| track["sizeBytes"].as_u64());
                Preview::Found(tracks.len(), sizes.sum())
            }
            _ => Preview::Failed,
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn draft(pipeline: Value) -> Draft {
        Draft::read(&pipeline)
    }

    fn built(pipeline: Value) -> Value {
        draft(pipeline).build()
    }

    fn filler(pipeline: Value) -> Filler {
        let loaded = Loaded {
            podcasts: false,
            genres: true,
            playlists: Some(vec![("p".into(), "Road".into())]),
            shows: Vec::new(),
        };
        Filler::new(
            "s",
            "My music",
            Some(&pipeline),
            loaded,
            Some(5_000_000_000),
        )
    }

    const TEXT: Strings = Strings::ENGLISH;

    /// What the daemon keeps for a server that was just turned on.
    fn plain() -> Value {
        json!({
            "enabled": false,
            "podcastRetention":
                {"recentCount": 10, "unplayedOnly": false, "mode": "latest", "showIds": []},
            "filter":
                {"includeTags": [], "excludeTags": [], "includeGenres": [], "excludeGenres": []},
            "sources": [{"kind": "library"}], "unit": "track",
            "ordering": ["favorite", "playCount", "dateCreated"],
            "memory": {}, "budget": {}, "fallback": [], "quality": {}, "rarity": {}, "pity": {},
            "context": {}, "promotion": {},
        })
    }

    #[test]
    fn a_pipeline_that_says_nothing_is_the_plain_one_turned_off() {
        assert_eq!(built(json!({})), plain());
        assert_eq!(built(json!({"sources": [], "ordering": []})), plain());
        assert_eq!(built(plain()), plain());
    }

    #[test]
    fn everything_that_is_set_goes_back_as_it_came() {
        let whole = json!({
            "enabled": true,
            "podcastRetention":
                {"recentCount": 4, "unplayedOnly": true, "mode": "selectedShows", "showIds": ["a", "b"]},
            "filter":
                {"includeTags": ["x"], "excludeTags": ["y"], "includeGenres": ["z"], "excludeGenres": ["Pop", "Rap"]},
            "sources": [{"kind": "playlist", "ref": "p", "share": 0.25}, {"kind": "favorites", "share": 0.75}],
            "unit": "album", "ordering": ["rarity", "random"],
            "memory": {"cooldownWeeks": 6, "playedExclusion": true, "stableCorePct": 0.3,
                "repeatTolerance": 0.1, "tiers": [{"kind": "playlist", "ref": "p"}, {"kind": "library"}]},
            "budget": {"maxBytes": 2_000_000_001, "targetDurationSecs": 5_001, "headroomBytes": 7,
                "encodingFromGoals": true},
            "fallback": [{"kind": "history"}],
            "quality": {"bestVersion": true, "versionPreference": ["live", "studio"]},
            "rarity": {"enabled": true, "legendaryWeight": 3.0, "rareWeight": 0.5, "commonWeight": 1.0,
                "rareMaxPlays": 5},
            "pity": {"enabled": true, "thresholdSyncs": 3, "guaranteedRatio": 0.25, "discoveryMaxPlays": 0},
            "context": {"enabled": true, "rules": [
                {"window": {"timeOfDay": {"startHour": 22, "endHour": 5}}, "sourceRefs": ["p"], "weight": 2.0,
                    "includeTags": [], "excludeTags": [], "includeGenres": ["Jazz"], "excludeGenres": []},
                {"window": {"months": {"months": [12, 1]}}, "sourceRefs": [],
                    "includeTags": [], "excludeTags": [], "includeGenres": [], "excludeGenres": []},
                {"window": {"dateRange": {"start": [12, 15], "end": [1, 5]}}, "sourceRefs": [],
                    "includeTags": [], "excludeTags": [], "includeGenres": [], "excludeGenres": []},
            ]},
            "promotion": {"spotlight": true, "spotlightShare": 0.4, "albumTrackRatio": 0.6,
                "promoteAlbumMinFavorites": 2, "coherence": true},
        });
        assert_eq!(built(whole.clone()), whole);
    }

    #[test]
    fn what_has_no_effect_is_left_out() {
        let mut odd = plain();
        odd["podcastRetention"]["recentCount"] = 200.into();
        odd["sources"] = json!([{"kind": "playlist", "ref": "", "share": 0.5}]);
        odd["memory"] = json!({"stableCorePct": 0, "repeatTolerance": 2.0, "playedExclusion": false,
            "tiers": [{"kind": "playlist", "ref": ""}]});
        odd["budget"] = json!({"targetDurationSecs": 0, "headroomBytes": 0});
        odd["rarity"] = json!({"legendaryWeight": 3});
        odd["pity"] = json!({"enabled": false, "thresholdSyncs": 3});
        odd["context"] = json!({"rules": []});
        odd["promotion"] = json!({"spotlightShare": 0.5});
        odd["quality"] = json!({"versionPreference": ["live", "live"]});
        let mut clean = plain();
        clean["podcastRetention"]["recentCount"] = 100.into();
        clean["sources"] = json!([{"kind": "playlist"}]);
        clean["memory"] = json!({"repeatTolerance": 1.0});
        clean["quality"] = json!({"versionPreference": ["live"]});
        assert_eq!(built(odd), clean);
    }

    #[test]
    fn limits_are_typed_in_gigabytes_and_hours() {
        let mut draft =
            draft(json!({"budget": {"maxBytes": 1_610_612_736_u64, "targetDurationSecs": 5400}}));
        assert_eq!((&*draft.size.typed, &*draft.hours.typed), ("1.5", "1.5"));
        draft.size.typed = "0.5".into();
        draft.hours.typed = String::new();
        draft.headroom.typed = " 2 ".into();
        let budget = draft.build()["budget"].clone();
        assert_eq!(
            budget,
            json!({"maxBytes": 536_870_912, "headroomBytes": 2_147_483_648_u64})
        );
        draft.size.typed = "0".into();
        assert!(draft.build()["budget"].get("maxBytes").is_none());
        // Nothing at all was kept as such, and is not taken for "no limit".
        assert_eq!(
            built(json!({"budget": {"maxBytes": 0}}))["budget"],
            json!({"maxBytes": 0})
        );
        draft.cooldown.typed = "0".into();
        assert_eq!(draft.build()["memory"], json!({}));
    }

    #[test]
    fn a_wrong_number_is_shown_where_it_is() {
        let mut filler = filler(plain());
        filler.draft.cooldown.typed = "1.5".into();
        assert_eq!(
            filler.draft.cooldown.told(&TEXT),
            None,
            "not before it is looked at"
        );
        filler.open[Stage::Memory as usize] = false;
        assert!(filler.save(&TEXT).is_none());
        assert!(filler.advanced && filler.open[Stage::Memory as usize]);
        assert_eq!(filler.focus, Some(Focus::Field(filler.draft.cooldown.key)));
        assert!(filler.draft.cooldown.told(&TEXT).is_some());
        filler.draft.cooldown.typed = "2".into();
        let saved = filler.save(&TEXT).unwrap();
        assert_eq!(saved["memory"]["cooldownWeeks"], 2);
        assert!(filler.saving);
    }

    #[test]
    fn what_is_turned_off_is_not_looked_at() {
        let mut filler = filler(plain());
        filler.draft.set_rarity(true);
        filler.draft.rare.typed = "-1".into();
        filler.draft.set_pity(true);
        filler.draft.threshold.typed = "x".into();
        filler.draft.set_context(true);
        filler.draft.rules[0].start_hour.typed = "24".into();
        assert!(filler.save(&TEXT).is_none());
        filler.draft.set_rarity(false);
        assert_eq!(filler.focus, Some(Focus::Field(filler.draft.rare.key)));
        filler.draft.set_pity(false);
        // Another kind of rule leaves the hour where it was typed.
        filler.draft.rules[0].window = "months".into();
        assert!(filler.save(&TEXT).is_some());
        assert_eq!(filler.draft.rules[0].start_hour.typed, "24");
        filler.saving = false;
        filler.draft.rules[0].months.typed = "12,,1".into();
        assert!(filler.save(&TEXT).is_none());
    }

    #[test]
    fn turning_a_stage_on_proposes_numbers() {
        let mut draft = draft(plain());
        draft.set_rarity(true);
        draft.set_pity(true);
        draft.set_spotlight(true);
        draft.set_context(true);
        let built = draft.build();
        assert_eq!(
            built["rarity"],
            json!({"enabled": true, "legendaryWeight": 3.0, "rareWeight": 2.0,
            "commonWeight": 1.0, "rareMaxPlays": 5})
        );
        assert_eq!(
            built["pity"],
            json!({"enabled": true, "thresholdSyncs": 3, "guaranteedRatio": 0.25,
            "discoveryMaxPlays": 0})
        );
        assert_eq!(
            built["promotion"],
            json!({"spotlight": true, "spotlightShare": 0.5})
        );
        let window = &built["context"]["rules"][0]["window"];
        assert_eq!(
            *window,
            json!({"timeOfDay": {"startHour": 6, "endHour": 11}})
        );
        draft.common.typed = "7".into();
        draft.set_rarity(false);
        draft.set_rarity(true);
        assert_eq!(draft.common.typed, "7");
    }

    #[test]
    fn a_preview_stays_within_the_room() {
        let mut filler = filler(plain());
        assert_eq!(filler.preview(&["a"], &TEXT), None, "off means nothing");
        assert_eq!(filler.shown, Preview::Found(0, 0));
        filler.draft.enabled = true;
        let (_, params) = filler.preview(&["a"], &TEXT).unwrap();
        assert_eq!(params["serverId"], "s");
        assert_eq!(params["excludeItemIds"], json!(["a"]));
        assert_eq!(params["maxBytes"], 5_000_000_000_u64);
        assert_eq!(params["pipeline"], filler.draft.build());
        assert_eq!(filler.preview(&[], &TEXT), None, "one at a time");
        filler.busy = false;
        filler.draft.size.typed = "1".into();
        let (turn, params) = filler.preview(&[], &TEXT).unwrap();
        assert_eq!(params["maxBytes"], 1_073_741_824);
        filler.previewed(turn, Ok(&json!([{"sizeBytes": 5}, {"sizeBytes": 6}, {}])));
        assert_eq!(filler.shown, Preview::Found(3, 11));
        filler.room = Some(0);
        assert_eq!(filler.preview(&[], &TEXT), None);
        assert_eq!(filler.shown, Preview::NoRoom);
        filler.room = None;
        filler.draft.size.typed.clear();
        let (_, params) = filler.preview(&[], &TEXT).unwrap();
        assert!(params.get("maxBytes").is_none());
    }

    #[test]
    fn a_change_outdates_the_preview() {
        let mut filler = filler(plain());
        filler.draft.enabled = true;
        let (turn, _) = filler.preview(&[], &TEXT).unwrap();
        filler.changed();
        assert_eq!(filler.shown, Preview::Nothing);
        assert_eq!(
            filler.preview(&[], &TEXT),
            None,
            "the last one is still under way"
        );
        assert!(!filler.previewed(turn, Err(())), "nobody waits for it");
        assert_eq!(filler.shown, Preview::Nothing);
        let (turn, _) = filler.preview(&[], &TEXT).unwrap();
        assert!(filler.previewed(turn, Err(())));
        assert_eq!(filler.shown, Preview::Failed);
    }

    #[test]
    fn podcasts_are_picked_among_those_there_are() {
        let loaded = Loaded {
            podcasts: true,
            genres: false,
            playlists: None,
            shows: vec![("a".into(), "Show A".into()), ("b".into(), "Show B".into())],
        };
        let stored = json!({"podcastRetention": {"mode": "selectedShows", "showIds": ["gone"]},
            "rarity": {"enabled": true, "rareWeight": -1}});
        let mut filler = Filler::new("s", "Shows", Some(&stored), loaded, None);
        assert!(filler.save(&TEXT).is_none());
        assert_eq!(
            filler.error,
            Some("basket.autofill.podcast_select_required")
        );
        filler.draft.pick_show("b", true);
        filler.draft.recent.typed = "101".into();
        assert!(filler.save(&TEXT).is_none());
        filler.draft.recent.typed = "3".into();
        let saved = filler.save(&TEXT).unwrap();
        assert_eq!(saved["podcastRetention"]["showIds"], json!(["b"]));
        assert_eq!(saved["podcastRetention"]["recentCount"], 3);
    }

    #[test]
    fn a_new_server_starts_turned_off() {
        let loaded = Loaded::default();
        let filler = Filler::new("s", "", None, loaded, None);
        assert_eq!(filler.draft.build(), plain());
    }

    #[test]
    fn order_can_be_changed() {
        let mut draft = draft(plain());
        draft.move_order(1, true);
        assert_eq!(draft.ordering, ["playCount", "favorite", "dateCreated"]);
        draft.move_order(1, false);
        assert_eq!(draft.ordering, ["playCount", "dateCreated", "favorite"]);
        draft.move_order(0, true);
        draft.move_order(2, false);
        assert_eq!(draft.ordering, ["playCount", "dateCreated", "favorite"]);
        assert_eq!(
            draft.orders_left(),
            ["quality", "excavation", "rediscovery", "random", "rarity"]
        );
    }
}
