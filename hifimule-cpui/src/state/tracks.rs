//! The Tracks mode: every artist and album, and the tracks of those picked.

use std::collections::HashSet;

use serde_json::{Value, json};

use super::library::{Content, Item, Mode, Page, QUICK_NAV_FROM};
use super::selection::Selection;
use super::wire::Reader;
use crate::text::Strings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Artists,
    Albums,
    Tracks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub part: Part,
    generation: u64,
    artist: Option<String>,
    album: Option<String>,
    letter: Option<char>,
    start: usize,
}

#[derive(Debug, Default)]
pub struct Panel {
    pub items: Vec<Item>,
    pub letter: Option<char>,
    pub loading: bool,
    pub failed: bool,
    total: usize,
    /// How many the server has sent, repeated ones included.
    received: usize,
    ended: bool,
    generation: u64,
}

#[derive(Debug, Default)]
pub struct Tracks {
    pub artist: Option<String>,
    pub album: Option<String>,
    pub artists: Panel,
    pub albums: Panel,
    pub tracks: Panel,
    pub selection: Selection,
    opened: bool,
    /// Never repeats, so that an answer from before a reset is known.
    generation: u64,
}

impl Request {
    pub fn method(&self) -> &'static str {
        match self.part {
            Part::Artists => "browse.listArtists",
            Part::Albums if self.artist.is_some() => "browse.getArtist",
            Part::Albums => "browse.listAlbums",
            Part::Tracks => "browse.listTracks",
        }
    }

    fn limit(&self) -> usize {
        if self.part == Part::Albums { 50 } else { 200 }
    }

    pub fn params(&self) -> Value {
        if let (Part::Albums, Some(artist)) = (self.part, &self.artist) {
            return json!({ "artistId": artist });
        }
        let mut params = json!({ "startIndex": self.start, "limit": self.limit() });
        if let Some(letter) = self.letter {
            params["letter"] = letter.to_string().into();
        }
        if self.part == Part::Tracks {
            let picked = [("artistId", &self.artist), ("albumId", &self.album)];
            for (name, id) in picked {
                if let Some(id) = id {
                    params[name] = id.clone().into();
                }
            }
        }
        params
    }

    pub fn parse(&self, result: Value, text: &Strings) -> Result<Page, String> {
        let read = Reader {
            content: Content::Music,
            text,
        };
        match self.part {
            Part::Artists => read.artists(result),
            Part::Albums => read.albums(result, self.artist.is_none()),
            Part::Tracks => read.tracks(result, Mode::Tracks, true),
        }
    }
}

impl Tracks {
    /// Starts over for another server.
    pub fn reset(&mut self) {
        *self = Tracks {
            generation: self.generation,
            ..Tracks::default()
        };
    }

    /// Loads all three lists the first time; afterwards everything is as it was left.
    pub fn open(&mut self) -> Vec<Request> {
        self.selection.clear();
        if self.opened {
            return Vec::new();
        }
        self.opened = true;
        let parts = [Part::Artists, Part::Albums, Part::Tracks];
        parts.map(|part| self.renew(part)).into()
    }

    pub fn panel(&self, part: Part) -> &Panel {
        match part {
            Part::Artists => &self.artists,
            Part::Albums => &self.albums,
            Part::Tracks => &self.tracks,
        }
    }

    fn panel_mut(&mut self, part: Part) -> &mut Panel {
        match part {
            Part::Artists => &mut self.artists,
            Part::Albums => &mut self.albums,
            Part::Tracks => &mut self.tracks,
        }
    }

    /// Empties a list and asks for its first page.
    fn renew(&mut self, part: Part) -> Request {
        self.generation += 1;
        let generation = self.generation;
        if part == Part::Tracks {
            self.selection.clear();
        }
        let panel = self.panel_mut(part);
        *panel = Panel {
            letter: panel.letter,
            generation,
            ..Panel::default()
        };
        self.request(part)
    }

    fn request(&mut self, part: Part) -> Request {
        let picked = part != Part::Artists;
        let artist = self.artist.clone().filter(|_| picked);
        let album = self.album.clone().filter(|_| part == Part::Tracks);
        let panel = self.panel_mut(part);
        panel.loading = true;
        panel.failed = false;
        Request {
            part,
            generation: panel.generation,
            artist,
            album,
            letter: panel.letter,
            start: panel.received,
        }
    }

    /// Picks an artist, or all of them.
    pub fn pick_artist(&mut self, artist: Option<String>) -> Vec<Request> {
        if self.artist == artist {
            return Vec::new();
        }
        self.artist = artist;
        self.album = None;
        self.albums.letter = None;
        vec![self.renew(Part::Albums), self.renew(Part::Tracks)]
    }

    /// Picks an album, or all of them.
    pub fn pick_album(&mut self, album: Option<String>) -> Vec<Request> {
        if self.album == album {
            return Vec::new();
        }
        self.album = album;
        vec![self.renew(Part::Tracks)]
    }

    pub fn shows_letters(&self, part: Part) -> bool {
        let panel = self.panel(part);
        let whole = part == Part::Artists || (part == Part::Albums && self.artist.is_none());
        whole && (panel.letter.is_some() || panel.total >= QUICK_NAV_FROM)
    }

    /// Filters artists or albums by a letter, or by none if it is the one in use.
    pub fn filter(&mut self, part: Part, letter: char) -> Option<Request> {
        if !self.shows_letters(part) {
            return None;
        }
        let panel = self.panel_mut(part);
        panel.letter = (panel.letter != Some(letter)).then_some(letter);
        Some(self.renew(part))
    }

    /// The next page, as the list is scrolled near its end.
    pub fn more(&mut self, part: Part) -> Option<Request> {
        let panel = self.panel(part);
        let idle = !panel.loading && !panel.failed && !panel.ended;
        idle.then(|| self.request(part))
    }

    pub fn retry(&mut self, part: Part) -> Option<Request> {
        self.panel(part).failed.then(|| self.request(part))
    }

    pub fn is_current(&self, request: &Request) -> bool {
        self.panel(request.part).generation == request.generation
    }

    /// Applies the answer to `request`; false if something else was picked meanwhile.
    pub fn apply(&mut self, request: &Request, answer: Result<Page, String>) -> bool {
        if !self.is_current(request) {
            return false;
        }
        let panel = self.panel_mut(request.part);
        panel.loading = false;
        let Ok(page) = answer else {
            panel.failed = true;
            return true;
        };
        let count = page.items.len();
        panel.received += count;
        panel.total = page.total;
        panel.ended = panel.received >= page.total || count < request.limit();
        let known: HashSet<String> = panel.items.iter().map(|item| item.id.clone()).collect();
        let new = page.items.into_iter();
        panel
            .items
            .extend(new.filter(|item| !known.contains(&item.id)));
        true
    }
}
