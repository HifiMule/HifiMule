//! A playlist being changed: what it holds, and what of it is shown.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::wire::fold;

/// A search begins once typing has stopped for this long.
pub const SEARCH_AFTER: Duration = Duration::from_millis(300);
/// How many of the tracks found are shown.
pub const MOST_FOUND: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub id: String,
    pub title: String,
    /// Empty when the server names none, which is not the same as one called "Unknown".
    pub artist: String,
    pub album: String,
    pub seconds: u64,
    pub bytes: u64,
}

/// Where the keyboard goes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The name, which is a button until it is changed.
    Name,
    /// The button that moves a row up (true) or down.
    Move(usize, bool),
    Remove(usize),
    Artists,
    Albums,
    Add,
}

/// The tracks on their way into the playlist.
#[derive(Debug, Default)]
pub struct Adding {
    pub query: String,
    /// When to search for what was typed.
    due: Option<Instant>,
    turn: u64,
    pub loading: bool,
    /// What was found, if anything was searched for.
    pub shown: Option<Vec<Track>>,
    pub truncated: bool,
    /// In the order they were picked.
    pub picked: Vec<String>,
    pub busy: bool,
    pub error: Option<String>,
}

#[derive(Debug, Default)]
pub struct Curation {
    pub id: String,
    pub name: String,
    pub loading: bool,
    /// Why it could not be loaded.
    pub failed: Option<String>,
    pub tracks: Vec<Track>,
    pub artist: Option<String>,
    /// Its artist and its name.
    pub album: Option<(String, String)>,
    pub artists: Vec<String>,
    pub albums: Vec<(String, String)>,
    /// The tracks shown, by their place in the playlist.
    pub rows: Vec<usize>,
    /// A change is on its way; another has to wait.
    pub busy: bool,
    /// What to go back to if the server refuses the change, and where the keyboard was.
    before: Option<(Vec<Track>, Focus)>,
    /// The name typed, while it is changed.
    pub naming: Option<String>,
    pub saving_name: bool,
    /// It is asked whether to delete it; true once that is confirmed.
    pub deleting: Option<bool>,
    pub adding: Option<Adding>,
    /// How many times tracks were looked for in a dialog of its own.
    dialogs: u64,
    pub focus: Option<Focus>,
}

/// Reads the tracks of a playlist or of a search.
pub fn read(answer: &Value) -> Vec<Track> {
    let tracks = answer["tracks"].as_array().into_iter().flatten();
    let track = |track: &Value| {
        let words = |name: &str| track[name].as_str().unwrap_or_default().to_owned();
        Some(Track {
            id: track["id"].as_str()?.to_owned(),
            title: words("title"),
            artist: words("artistName"),
            album: words("albumName"),
            seconds: track["duration"].as_f64().unwrap_or(0.0) as u64,
            bytes: track["sizeBytes"].as_u64().unwrap_or(0),
        })
    };
    tracks.filter_map(track).collect()
}

pub fn duration(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match (hours, minutes) {
        (0, 0) => format!("{seconds}s"),
        (0, _) => format!("{minutes}m {seconds}s"),
        _ => format!("{hours}h {minutes}m {seconds}s"),
    }
}

pub fn size(bytes: u64) -> String {
    let of = |unit: u32| bytes as f64 / f64::from(1_u32 << unit);
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", of(10)),
        1_048_576..1_073_741_824 => format!("{:.1} MB", of(20)),
        _ => format!("{:.2} GB", of(30)),
    }
}

impl Track {
    /// Its title, artist and album.
    pub fn about(&self) -> String {
        let words = [&*self.title, &self.artist, &self.album];
        let words = words.into_iter().filter(|words| !words.is_empty());
        words.collect::<Vec<_>>().join(" · ")
    }
}

impl Curation {
    pub fn new(id: &str, name: &str) -> Curation {
        Curation {
            id: id.to_owned(),
            name: name.to_owned(),
            loading: true,
            ..Curation::default()
        }
    }

    pub fn loaded(&mut self, answer: Result<Vec<Track>, String>) {
        self.loading = false;
        self.busy = false;
        match answer {
            Ok(tracks) => {
                self.failed = None;
                self.tracks = tracks;
                self.sort();
            }
            Err(error) => self.failed = Some(error),
        }
    }

    /// Works out what is shown. What was picked and is gone is picked no more.
    fn sort(&mut self) {
        let mut artists: Vec<String> = self.tracks.iter().map(|t| t.artist.clone()).collect();
        artists.sort_by_cached_key(|artist| (fold(artist), artist.clone()));
        artists.dedup();
        self.artists = artists;
        if (self.artist.as_ref()).is_some_and(|artist| !self.artists.contains(artist)) {
            self.artist = None;
        }
        let of_artist = |track: &&Track| self.artist.as_ref().is_none_or(|by| *by == track.artist);
        let shown = self.tracks.iter().filter(of_artist);
        let mut albums: Vec<_> = shown.map(|t| (t.artist.clone(), t.album.clone())).collect();
        albums.sort_by_cached_key(|(artist, album)| {
            (fold(album), album.clone(), fold(artist), artist.clone())
        });
        albums.dedup();
        self.albums = albums;
        if (self.album.as_ref()).is_some_and(|album| !self.albums.contains(album)) {
            self.album = None;
        }
        let shown = |track: &Track| {
            let of_album = |(artist, album): &(String, String)| {
                *artist == track.artist && *album == track.album
            };
            of_artist(&track) && self.album.as_ref().is_none_or(of_album)
        };
        let rows = self.tracks.iter().enumerate();
        let rows = rows.filter(|(_, track)| shown(track)).map(|(row, _)| row);
        self.rows = rows.collect();
    }

    pub fn pick_artist(&mut self, artist: Option<String>) {
        self.artist = artist;
        self.album = None;
        self.sort();
    }

    /// Shows one album only, or all again if it is the one shown.
    pub fn pick_album(&mut self, album: Option<(String, String)>) {
        self.album = album.filter(|album| self.album.as_ref() != Some(album));
        self.sort();
    }

    pub fn seconds(&self) -> u64 {
        self.tracks.iter().map(|track| track.seconds).sum()
    }

    pub fn bytes(&self) -> u64 {
        self.tracks.iter().map(|track| track.bytes).sum()
    }

    /// Shows a change before the server has made it. Returns what to ask of it.
    fn change(&mut self, tracks: Vec<Track>, was: Focus) {
        self.busy = true;
        self.before = Some((std::mem::replace(&mut self.tracks, tracks), was));
        self.sort();
    }

    /// Moves a track past the next one shown; those between them stay where they are.
    pub fn move_row(&mut self, row: usize, up: bool) -> Option<Value> {
        let to = if up { row.checked_sub(1)? } else { row + 1 };
        let (from, past) = (*self.rows.get(row)?, *self.rows.get(to)?);
        if self.busy {
            return None;
        }
        let mut tracks = self.tracks.clone();
        tracks.swap(from, past);
        self.change(tracks, Focus::Move(row, up));
        let ended = to == if up { 0 } else { self.rows.len() - 1 };
        // A button with nothing more to do cannot keep the keyboard.
        self.focus = Some(Focus::Move(to, up != ended));
        let ids: Vec<_> = self.tracks.iter().map(|track| &track.id).collect();
        Some(json!({ "playlistId": self.id, "trackIds": ids }))
    }

    fn places(&self, which: impl Fn(&Track) -> bool) -> Vec<usize> {
        let tracks = self.tracks.iter().enumerate();
        let tracks = tracks.filter(|(_, track)| which(track));
        tracks.map(|(place, _)| place).collect()
    }

    fn remove(&mut self, was: Focus, gone: Vec<usize>) -> Option<Value> {
        if self.busy || gone.is_empty() {
            return None;
        }
        // One for each that goes: the server counts them.
        let ids: Vec<_> = gone.iter().map(|&place| &self.tracks[place].id).collect();
        let ids = json!(ids);
        let left = self.tracks.iter().enumerate();
        let left = left.filter(|(place, _)| !gone.contains(place));
        self.change(left.map(|(_, track)| track.clone()).collect(), was);
        self.focus = Some(match (was, self.rows.len()) {
            (_, 0) => Focus::Add,
            (Focus::Remove(row), left) => Focus::Remove(row.min(left - 1)),
            _ => was,
        });
        Some(json!({ "playlistId": self.id, "trackIds": ids }))
    }

    pub fn start_adding(&mut self) {
        self.dialogs += 1;
        // An answer to a search of an earlier dialog is not one to a search of this.
        let turn = self.dialogs << 32;
        self.adding = Some(Adding {
            turn,
            ..Adding::default()
        });
    }

    pub fn remove_row(&mut self, row: usize) -> Option<Value> {
        let id = &self.tracks[*self.rows.get(row)?].id;
        // The server takes out the first of those that are the same, whichever was meant.
        let first = self.tracks.iter().position(|track| track.id == *id)?;
        self.remove(Focus::Remove(row), vec![first])
    }

    pub fn remove_artist(&mut self, artist: &str) -> Option<Value> {
        let gone = self.places(|track| track.artist == artist);
        self.remove(Focus::Artists, gone)
    }

    pub fn remove_album(&mut self, artist: &str, album: &str) -> Option<Value> {
        let gone = self.places(|track| track.artist == artist && track.album == album);
        self.remove(Focus::Albums, gone)
    }

    /// The server has made the last change, or not: then it is as before.
    pub fn changed(&mut self, made: bool) {
        self.busy = false;
        if let Some((tracks, focus)) = self.before.take().filter(|_| !made) {
            self.tracks = tracks;
            self.focus = Some(focus);
            self.sort();
        }
    }

    pub fn name_it(&mut self) {
        self.naming = Some(self.name.clone());
    }

    /// Leaves the name as it is.
    pub fn keep_name(&mut self) {
        self.naming = None;
        self.focus = Some(Focus::Name);
    }

    /// What to ask to give it the name typed, if that is another one.
    pub fn rename(&mut self) -> Option<Value> {
        let name = self.naming.as_ref().filter(|_| !self.saving_name)?.trim();
        if name.is_empty() || name == self.name {
            self.keep_name();
            return None;
        }
        let asked = json!({ "playlistId": self.id, "name": name });
        self.saving_name = true;
        Some(asked)
    }

    /// It has this name now, or could not get it.
    pub fn renamed(&mut self, name: Option<String>) {
        self.saving_name = false;
        if let Some(name) = name {
            self.name = name;
            self.keep_name();
        }
    }
}

impl Adding {
    /// Which search this is; no other has the same, in this dialog or an earlier one.
    pub fn turn(&self) -> u64 {
        self.turn
    }

    /// What to search for has changed: what was picked was picked from something else.
    pub fn typed(&mut self, now: Instant) {
        self.due = Some(now + SEARCH_AFTER);
        self.picked.clear();
    }

    /// What to search for now; or else how long until then, if there is anything to wait for.
    pub fn due(&mut self, now: Instant) -> Result<(u64, String), Option<Duration>> {
        let due = self.due.ok_or(None)?;
        if now < due {
            return Err(Some(due - now));
        }
        self.due = None;
        self.turn += 1;
        self.shown = None;
        self.picked.clear();
        self.error = None;
        let query = self.query.trim();
        self.loading = !query.is_empty();
        if self.loading {
            Ok((self.turn, query.to_owned()))
        } else {
            Err(None)
        }
    }

    /// Returns false for the answer to an earlier search.
    pub fn found(&mut self, turn: u64, answer: Result<Vec<Track>, String>) -> bool {
        if self.turn != turn {
            return false;
        }
        self.loading = false;
        match answer {
            Ok(mut tracks) => {
                self.truncated = tracks.len() > MOST_FOUND;
                tracks.truncate(MOST_FOUND);
                self.shown = Some(tracks);
            }
            Err(error) => self.error = Some(error),
        }
        true
    }

    /// Picks a track, or does not any more.
    pub fn pick(&mut self, id: &str) {
        match self.picked.iter().position(|picked| picked == id) {
            Some(place) => drop(self.picked.remove(place)),
            None => self.picked.push(id.to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn track(id: &str, artist: &str, album: &str) -> Value {
        json!({
            "id": id, "title": id.to_uppercase(), "artistName": artist, "albumName": album,
            "duration": 61.4, "sizeBytes": 1_572_864,
        })
    }

    fn playlist() -> Curation {
        let mut curation = Curation::new("road", "Road trip");
        let tracks = json!({ "tracks": [
            track("a", "Miles", "Kind of Blue"), track("b", "Éliane", "Live"),
            track("c", "Miles", "Live"), { "id": "d", "title": "D" },
            track("e", "Unknown artist", "Live"),
        ] });
        curation.loaded(Ok(read(&tracks)));
        curation
    }

    fn rows(curation: &Curation) -> String {
        let rows = curation.rows.iter();
        rows.map(|row| &*curation.tracks[*row].id).collect()
    }

    fn whole(curation: &Curation) -> String {
        curation.tracks.iter().map(|track| &*track.id).collect()
    }

    #[test]
    fn it_is_told_by_artist_and_album() {
        let mut curation = playlist();
        // Without accents, and the one without a name first.
        assert_eq!(curation.artists, ["", "Éliane", "Miles", "Unknown artist"]);
        let albums = |curation: &Curation| -> Vec<String> {
            let albums = curation.albums.iter();
            albums.map(|(by, album)| format!("{album}/{by}")).collect()
        };
        assert_eq!(
            albums(&curation),
            [
                "/",
                "Kind of Blue/Miles",
                "Live/Éliane",
                "Live/Miles",
                "Live/Unknown artist"
            ]
        );
        curation.pick_artist(Some("Miles".into()));
        assert_eq!(albums(&curation), ["Kind of Blue/Miles", "Live/Miles"]);
        assert_eq!(rows(&curation), "ac");
        curation.pick_album(Some(("Miles".into(), "Live".into())));
        assert_eq!(rows(&curation), "c");
        // Once more shows them all again.
        curation.pick_album(Some(("Miles".into(), "Live".into())));
        assert_eq!(rows(&curation), "ac");
        // One without a name is not the one called that.
        curation.pick_artist(Some(String::new()));
        assert_eq!(rows(&curation), "d");
        curation.pick_artist(None);
        assert_eq!(rows(&curation), "abcde");
    }

    #[test]
    fn its_size_is_told() {
        let curation = playlist();
        assert_eq!(curation.seconds(), 244);
        assert_eq!(duration(244), "4m 4s");
        assert_eq!(duration(3661), "1h 1m 1s");
        assert_eq!(duration(7), "7s");
        assert_eq!(size(curation.bytes()), "6.0 MB");
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1536), "1.5 KB");
        assert_eq!(size(1_610_612_736), "1.50 GB");
    }

    #[test]
    fn a_track_moves_past_the_next_one_shown() {
        let mut curation = playlist();
        curation.pick_artist(Some("Miles".into()));
        assert_eq!(curation.move_row(0, true), None);
        assert_eq!(curation.move_row(1, false), None);
        let asked = curation.move_row(1, true).unwrap();
        assert_eq!(asked["trackIds"], json!(["c", "b", "a", "d", "e"]));
        assert_eq!(asked["playlistId"], "road");
        assert_eq!(rows(&curation), "ca");
        // It went to the top: nothing is above it any more.
        assert_eq!(curation.focus, Some(Focus::Move(0, false)));
        // One thing at a time.
        assert_eq!(curation.move_row(0, false), None);
        curation.changed(true);
        assert_eq!(whole(&curation), "cbade");
        assert!(curation.move_row(0, false).is_some());
        curation.changed(false);
        assert_eq!(whole(&curation), "cbade");
        assert_eq!(curation.focus, Some(Focus::Move(0, false)));
    }

    #[test]
    fn what_is_taken_out_comes_back_if_it_could_not_be() {
        let mut curation = playlist();
        curation.pick_artist(Some("Miles".into()));
        curation.pick_album(Some(("Miles".into(), "Live".into())));
        let asked = curation.remove_artist("Miles").unwrap();
        assert_eq!(asked["trackIds"], json!(["a", "c"]));
        // Nothing of it is left to be picked.
        assert_eq!((&curation.artist, &curation.album), (&None, &None));
        assert_eq!(rows(&curation), "bde");
        assert_eq!(curation.remove_row(0), None);
        curation.changed(false);
        assert_eq!(rows(&curation), "abcde");
        let asked = curation.remove_album("Miles", "Live").unwrap();
        assert_eq!(asked["trackIds"], json!(["c"]));
        curation.changed(true);
        assert_eq!(curation.remove_row(3).unwrap()["trackIds"], json!(["e"]));
        assert_eq!(curation.focus, Some(Focus::Remove(2)));
        curation.changed(true);
        assert_eq!(whole(&curation), "abd");
        assert_eq!(curation.remove_artist("Nobody"), None);
    }

    /// The server takes out as many of a track as it is told, from the top.
    #[test]
    fn a_track_that_is_there_twice_is_gone_from_both_sides_alike() {
        let twice = |order: &[&str]| {
            let mut curation = playlist();
            let tracks = order.iter().map(|id| track(id, "Miles", "Live"));
            let answer = json!({ "tracks": tracks.collect::<Vec<_>>() });
            curation.loaded(Ok(read(&answer)));
            curation
        };
        let mut curation = twice(&["a", "a", "b"]);
        let asked = curation.remove_artist("Miles").unwrap();
        assert_eq!(asked["trackIds"], json!(["a", "a", "b"]));
        assert_eq!(whole(&curation), "");
        // One row is one track, not all like it.
        let mut curation = twice(&["a", "b", "a"]);
        let asked = curation.remove_row(2).unwrap();
        assert_eq!(asked["trackIds"], json!(["a"]));
        assert_eq!(whole(&curation), "ba");
    }

    #[test]
    fn a_name_is_changed_or_kept() {
        let mut curation = playlist();
        curation.name_it();
        assert_eq!(curation.naming.as_deref(), Some("Road trip"));
        assert_eq!(curation.rename(), None);
        assert_eq!(curation.naming, None);
        for typed in ["  ", " Road trip "] {
            curation.naming = Some(typed.into());
            assert_eq!(curation.rename(), None);
            assert_eq!(curation.naming, None);
        }
        curation.naming = Some(" Way home ".into());
        let asked = curation.rename().unwrap();
        assert_eq!(asked, json!({ "playlistId": "road", "name": "Way home" }));
        assert_eq!(curation.rename(), None);
        curation.renamed(None);
        assert_eq!(curation.naming.as_deref(), Some(" Way home "));
        assert!(curation.rename().is_some());
        curation.renamed(Some("Way home".into()));
        assert_eq!((&*curation.name, &curation.naming), ("Way home", &None));
    }

    #[test]
    fn a_search_begins_when_typing_stops() {
        let mut adding = Adding::default();
        let start = Instant::now();
        adding.query = "blue".into();
        adding.typed(start);
        assert_eq!(adding.due(start), Err(Some(SEARCH_AFTER)));
        let (turn, query) = adding.due(start + SEARCH_AFTER).unwrap();
        assert_eq!(query, "blue");
        assert!(adding.loading);
        let many: Vec<_> = (0..101)
            .map(|i| track(&format!("t{i}"), "Miles", ""))
            .collect();
        let many = read(&json!({ "tracks": many }));
        assert!(!adding.found(turn - 1, Ok(many.clone())));
        assert!(adding.found(turn, Ok(many)));
        assert_eq!(adding.shown.as_ref().unwrap().len(), 100);
        assert!(adding.truncated);
        assert_eq!(adding.shown.as_ref().unwrap()[0].about(), "T0 · Miles");
        adding.pick("t1");
        adding.pick("t0");
        adding.pick("t1");
        assert_eq!(adding.picked, ["t0"]);
        // Another search starts over, and so does none.
        adding.query = " ".into();
        adding.typed(start);
        assert!(adding.picked.is_empty());
        assert_eq!(adding.due(start + SEARCH_AFTER), Err(None));
        assert!(adding.shown.is_none() && !adding.loading);
    }
}
