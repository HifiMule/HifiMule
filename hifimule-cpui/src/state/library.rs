//! The browsed library: which list is shown, how it was reached, its pages, and what is loading.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};

use super::selection::Selection;
use super::wire::{self, Favorites};
use crate::text::Strings;

const PAGE_SIZE: usize = 50;
/// A filtered list, and a list that loads as it scrolls, come in larger pages.
const LARGE_PAGE: usize = 200;
/// The A–Z bar appears from this many entries.
pub const QUICK_NAV_FROM: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    Artists,
    Authors,
    Albums,
    Podcasts,
    RecentEpisodes,
    Playlists,
    Series,
    Collections,
    Tracks,
    Genres,
    RecentlyAdded,
    FrequentlyPlayed,
    RecentlyPlayed,
    Favorites,
    Search,
}

/// What the selected server holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Content {
    #[default]
    Music,
    Books,
    Podcasts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Grid,
    List,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Item {
    pub id: String,
    pub server_id: Option<String>,
    pub name: String,
    pub kind: &'static str,
    pub subtitle: Option<String>,
    pub year: Option<i32>,
    pub count: u32,
    pub cover: Option<String>,
    /// How it goes into the basket, when not as itself.
    pub basket: Option<(String, &'static str)>,
    /// Zero while unknown.
    pub size: u64,
    /// How long it plays, in ten millionths of a second. Zero while unknown.
    pub ticks: i64,
}

/// What a list holds, together with its mode.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    Root,
    Search(String),
    Artist(String),
    Album(String),
    Playlist(String),
    Genre(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crumb {
    pub name: String,
    pub target: Target,
}

#[derive(Debug, Clone, Default)]
pub struct Page {
    pub items: Vec<Item>,
    pub total: usize,
    /// From and to, in seconds.
    pub chapters: Vec<(f64, f64)>,
    /// The server may know more than it returned.
    pub truncated: bool,
    /// The groups of a search, in order, and how many items each has. Empty for a plain list.
    pub sections: Vec<(Mode, usize)>,
    pub(super) favorites: Option<Arc<Favorites>>,
}

/// A page to fetch. Its generation comes back with the answer, so that an answer for a list no
/// longer shown is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub generation: u64,
    content: Content,
    mode: Mode,
    target: Target,
    letter: Option<char>,
    start: usize,
    limit: usize,
}

/// A list and the letter it is filtered by.
type Place = (Mode, Target, Option<char>);

#[derive(Debug, Default)]
pub struct Library {
    pub content: Content,
    pub modes: Vec<Mode>,
    pub mode: Option<Mode>,
    pub path: Vec<Crumb>,
    pub letter: Option<char>,
    pub shown: Page,
    pub view: View,
    pub selection: Selection,
    /// What is typed in the search field.
    pub query: String,
    pub loading: bool,
    pub error: Option<String>,
    /// False until the first answer for the list shown.
    pub loaded: bool,
    /// What was last searched, per mode: a search stays until it is cleared.
    searched: HashMap<Mode, String>,
    favorites: Option<Arc<Favorites>>,
    unfiltered_total: usize,
    kept: HashMap<(Mode, Target), Page>,
    scrolls: HashMap<Place, (usize, f32)>,
    /// Where to scroll the list when it is next drawn.
    scroll_to: Option<(usize, f32)>,
    generation: u64,
}

impl Mode {
    pub const ALL: [(Mode, &'static str); 15] = [
        (Mode::Artists, "artists"),
        (Mode::Authors, "authors"),
        (Mode::Albums, "albums"),
        (Mode::Podcasts, "podcasts"),
        (Mode::RecentEpisodes, "recentEpisodes"),
        (Mode::Playlists, "playlists"),
        (Mode::Series, "series"),
        (Mode::Collections, "collections"),
        (Mode::Tracks, "tracks"),
        (Mode::Genres, "genres"),
        (Mode::RecentlyAdded, "recentlyAdded"),
        (Mode::FrequentlyPlayed, "frequentlyPlayed"),
        (Mode::RecentlyPlayed, "recentlyPlayed"),
        (Mode::Favorites, "favorites"),
        (Mode::Search, "search"),
    ];

    pub fn from_wire(name: &str) -> Option<Mode> {
        let mut all = Mode::ALL.into_iter();
        all.find(|(_, wire)| *wire == name).map(|(mode, _)| mode)
    }

    pub fn wire(self) -> &'static str {
        let mut all = Mode::ALL.into_iter();
        all.find(|(mode, _)| *mode == self)
            .map_or("", |(_, wire)| wire)
    }

    /// Lists that are filtered by letter.
    fn alphabetical(self) -> bool {
        matches!(self, Mode::Artists | Mode::Authors | Mode::Albums)
    }
}

impl Item {
    pub fn basket_id(&self) -> &str {
        self.basket.as_ref().map_or(&self.id, |(id, _)| id)
    }

    pub fn basket_kind(&self) -> &'static str {
        self.basket.as_ref().map_or(self.kind, |(_, kind)| kind)
    }

    /// Whether its row has a checkbox.
    pub fn selectable(&self) -> bool {
        matches!(
            self.basket_kind(),
            "MusicArtist" | "BookAuthor" | "MusicAlbum" | "Audio" | "Book" | "BookPart"
        )
    }

    /// Whether it can be added to a playlist of its server.
    pub fn goes_in_playlists(&self) -> bool {
        matches!(self.kind, "MusicArtist" | "MusicAlbum" | "Audio")
            && self.basket_kind() != "BookAuthor"
    }

    /// The list inside it, if there is one.
    pub fn target(&self) -> Option<Target> {
        let id = self.id.clone();
        match self.kind {
            "MusicArtist" => Some(Target::Artist(id)),
            "MusicAlbum" | "Book" => Some(Target::Album(id)),
            "Playlist" => Some(Target::Playlist(id)),
            "MusicGenre" => Some(Target::Genre(id)),
            _ => None,
        }
    }
}

impl Page {
    /// A list that came whole.
    pub(super) fn whole(items: Vec<Item>) -> Page {
        Page {
            total: items.len(),
            items,
            ..Page::default()
        }
    }
}

impl Request {
    pub fn method(&self) -> &'static str {
        match self.target {
            Target::Search(_) => return "browse.search",
            Target::Artist(_) => return "browse.getArtist",
            Target::Album(_) => return "browse.getAlbum",
            Target::Playlist(_) => return "browse.getPlaylist",
            Target::Genre(_) => return "browse.getGenre",
            Target::Root => {}
        }
        match self.mode {
            Mode::Artists | Mode::Authors => "browse.listArtists",
            Mode::Playlists => "browse.listPlaylists",
            Mode::Series => "browse.listSeries",
            Mode::Collections => "browse.listCollections",
            Mode::Genres => "browse.listGenres",
            Mode::RecentlyAdded => "browse.listRecentlyAdded",
            Mode::FrequentlyPlayed => "browse.listFrequentlyPlayed",
            Mode::RecentlyPlayed => "browse.listRecentlyPlayed",
            Mode::Favorites => "browse.listFavoriteItems",
            // The other modes have no list here, and `open` asks for none.
            _ => "browse.listAlbums",
        }
    }

    pub fn params(&self) -> Value {
        let mut params = match &self.target {
            Target::Search(query) => return json!({ "query": query }),
            Target::Artist(id) => return json!({ "artistId": id }),
            Target::Album(id) => return json!({ "albumId": id }),
            Target::Playlist(id) => return json!({ "playlistId": id }),
            Target::Genre(id) => json!({ "genreId": id }),
            Target::Root => match self.mode {
                Mode::Playlists | Mode::Series | Mode::Collections | Mode::Favorites => {
                    return json!({});
                }
                _ => json!({}),
            },
        };
        params["startIndex"] = self.start.into();
        params["limit"] = self.limit.into();
        if let Some(letter) = self.letter {
            params["letter"] = letter.to_string().into();
        }
        params
    }

    /// Reads the answer. Costly for a long list: call it from a worker thread.
    pub fn parse(&self, result: Value, text: &Strings) -> Result<Page, String> {
        let read = wire::Reader {
            content: self.content,
            text,
        };
        match (&self.target, self.mode) {
            (Target::Search(_), _) => read.search(result),
            (Target::Artist(_), _) => read.albums(result, false),
            (Target::Album(_), _) => read.album(result),
            (Target::Playlist(_), _) => read.tracks(result, self.mode, false),
            (Target::Genre(_), _) => read.tracks(result, self.mode, true),
            (Target::Root, Mode::Artists | Mode::Authors) => read.artists(result),
            (Target::Root, Mode::Playlists | Mode::Series | Mode::Collections) => {
                read.playlists(result)
            }
            (Target::Root, Mode::Genres) => read.genres(result),
            (Target::Root, Mode::FrequentlyPlayed | Mode::RecentlyPlayed) => {
                read.tracks(result, self.mode, true)
            }
            (Target::Root, Mode::Favorites) => read.favorites(result),
            (Target::Root, _) => read.albums(result, true),
        }
    }
}

impl Library {
    /// Starts over for a newly selected server; answers for the previous one no longer apply.
    pub fn reset(&mut self, content: Content) -> u64 {
        *self = Library {
            content,
            view: self.view,
            generation: self.generation + 1,
            ..Library::default()
        };
        self.generation
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }

    /// Takes the server's browse modes, but for those of a newer daemon, and opens Artists, else
    /// the first.
    pub fn set_modes(&mut self, modes: Vec<String>) -> Option<Request> {
        self.modes = modes.iter().filter_map(|m| Mode::from_wire(m)).collect();
        let artists = self.modes.contains(&Mode::Artists);
        let first = artists
            .then_some(Mode::Artists)
            .or(self.modes.first().copied());
        self.open(first?)
    }

    /// The list shown.
    pub fn target(&self) -> Target {
        if let Some(crumb) = self.path.last() {
            return crumb.target.clone();
        }
        let query = self.mode.and_then(|mode| self.searched.get(&mode));
        query.map_or(Target::Root, |query| Target::Search(query.clone()))
    }

    pub fn place(&self) -> Option<Place> {
        Some((self.mode?, self.target(), self.letter))
    }

    /// Whether the list shown is what its mode opens on, unsearched.
    pub fn at_root(&self) -> bool {
        self.target() == Target::Root
    }

    /// Shows another mode. Returns the page to fetch, unless it is known or the mode has a screen
    /// of its own.
    pub fn open(&mut self, mode: Mode) -> Option<Request> {
        if self.mode == Some(mode) {
            return None;
        }
        self.leave();
        self.mode = Some(mode);
        self.query = self.searched.get(&mode).cloned().unwrap_or_default();
        self.unfiltered_total = 0;
        self.show(Vec::new())
    }

    /// Back to what the mode opens on.
    pub fn home(&mut self) -> Option<Request> {
        self.leave();
        self.show(Vec::new())
    }

    /// Shows what is inside an item.
    pub fn enter(&mut self, item: &Item) -> Option<Request> {
        let target = item.target()?;
        self.leave();
        let mut path = std::mem::take(&mut self.path);
        path.push(Crumb {
            name: item.name.clone(),
            target,
        });
        self.show(path)
    }

    /// Back to the entry `index` of the path.
    pub fn crumb(&mut self, index: usize) -> Option<Request> {
        self.leave();
        let mut path = std::mem::take(&mut self.path);
        path.truncate(index + 1);
        self.show(path)
    }

    /// Searches the mode, or clears its search if `query` is blank.
    pub fn search(&mut self, query: &str) -> Option<Request> {
        let mode = self.mode?;
        self.leave();
        let query = query.trim();
        self.query = query.to_owned();
        if query.is_empty() {
            self.searched.remove(&mode);
        } else {
            self.kept.remove(&(mode, Target::Search(query.to_owned())));
            self.searched.insert(mode, query.to_owned());
        }
        self.show(Vec::new())
    }

    /// Filters by a letter, or shows everything again if it is the one shown.
    pub fn filter(&mut self, letter: char) -> Option<Request> {
        let mode = self.mode?;
        self.leave();
        if self.letter == Some(letter) {
            return self.show(Vec::new());
        }
        self.start_list();
        self.letter = Some(letter);
        Some(self.request(mode))
    }

    /// Keeps the list shown, to come back to it.
    fn leave(&mut self) {
        let keep = self.loaded
            && self.letter.is_none()
            && !matches!(self.target(), Target::Playlist(_) | Target::Search(_));
        if let Some(mode) = self.mode.filter(|_| keep || self.loaded_search()) {
            let page = std::mem::take(&mut self.shown);
            self.kept.insert((mode, self.target()), page);
        }
    }

    fn loaded_search(&self) -> bool {
        self.loaded && matches!(self.target(), Target::Search(_))
    }

    fn start_list(&mut self) {
        self.generation += 1;
        self.letter = None;
        self.shown = Page::default();
        self.loaded = false;
        self.loading = false;
        self.error = None;
        self.selection.clear();
        self.scroll_to = None;
    }

    fn show(&mut self, path: Vec<Crumb>) -> Option<Request> {
        self.path = path;
        self.start_list();
        let mode = self.mode?;
        let target = self.target();
        self.scroll_to = self.scrolls.get(&(mode, target.clone(), None)).copied();
        let known = self.kept.remove(&(mode, target.clone()));
        if let Some(page) = known.or_else(|| self.favorites_inside(mode, &target)) {
            self.shown = page;
            self.loaded = true;
            if self.at_root() {
                self.unfiltered_total = self.shown.total;
            }
            return None;
        }
        let own_screen = matches!(
            mode,
            Mode::Search | Mode::Tracks | Mode::Podcasts | Mode::RecentEpisodes
        );
        if own_screen && target == Target::Root {
            return None;
        }
        Some(self.request(mode))
    }

    /// The favorites inside an artist or album that is not a favorite as a whole.
    fn favorites_inside(&self, mode: Mode, target: &Target) -> Option<Page> {
        if mode != Mode::Favorites {
            return None;
        }
        let favorites = self.favorites.as_ref()?;
        let artist = self.path.iter().find_map(|crumb| match &crumb.target {
            Target::Artist(id) => Some(&**id),
            _ => None,
        });
        match target {
            Target::Artist(id) => favorites.albums_of(id),
            Target::Album(id) => favorites.tracks_of(id, artist),
            _ => None,
        }
    }

    /// The next page, unless one is loading or none is left.
    pub fn load_more(&mut self) -> Option<Request> {
        let mode = self.mode?;
        if self.loading || self.error.is_some() || self.remaining() == 0 {
            return None;
        }
        Some(self.request(mode))
    }

    pub fn retry(&mut self) -> Option<Request> {
        let mode = self.mode?;
        (!self.loading).then(|| self.request(mode))
    }

    /// Applies the answer to `request`; false if the list changed meanwhile.
    pub fn apply(&mut self, request: &Request, answer: Result<Page, String>) -> bool {
        if !self.is_current(request.generation) {
            return false;
        }
        self.loading = false;
        match answer {
            Ok(page) => {
                self.loaded = true;
                // A total that promises more than the server has would offer "Load more" forever.
                let ended = page.items.is_empty();
                self.shown.items.extend(page.items);
                self.shown.total = if ended {
                    self.shown.items.len()
                } else {
                    page.total
                };
                self.shown.chapters = page.chapters;
                self.shown.truncated = page.truncated;
                self.shown.sections = page.sections;
                if page.favorites.is_some() {
                    self.favorites = page.favorites;
                }
                if request.letter.is_none() && self.at_root() {
                    self.unfiltered_total = self.shown.total;
                }
            }
            Err(error) => self.error = Some(error),
        }
        true
    }

    fn request(&mut self, mode: Mode) -> Request {
        self.loading = true;
        self.error = None;
        let start = self.shown.items.len();
        let as_it_scrolls = self.view == View::List && start > 0 && mode.alphabetical();
        // The daemon refuses books from a start that is not a multiple of the size.
        let books = self.content == Content::Books && mode == Mode::Albums;
        let large = self.letter.is_some() || (as_it_scrolls && self.at_root() && !books);
        Request {
            generation: self.generation,
            content: self.content,
            mode,
            target: self.target(),
            letter: self.letter,
            start,
            limit: if large { LARGE_PAGE } else { PAGE_SIZE },
        }
    }

    pub fn remaining(&self) -> usize {
        self.shown.total.saturating_sub(self.shown.items.len())
    }

    pub fn shows_quick_nav(&self) -> bool {
        let books = self.content == Content::Books && self.mode == Some(Mode::Albums);
        self.at_root()
            && !books
            && self.mode.is_some_and(Mode::alphabetical)
            && self.unfiltered_total >= QUICK_NAV_FROM
    }

    /// Asks for the playlists again when they are next shown: one was made or changed.
    pub fn forget_playlists(&mut self) {
        self.kept.remove(&(Mode::Playlists, Target::Root));
        if self.mode == Some(Mode::Playlists) && self.target() == Target::Root {
            // Not worth keeping when it is left.
            self.loaded = false;
        }
    }

    /// Remembers where the list shown is scrolled.
    pub fn keep_scroll(&mut self, top: (usize, f32)) {
        if let Some(place) = self.place() {
            self.scrolls.insert(place, top);
        }
    }

    /// Where to scroll a list that has just come back, once.
    pub fn take_scroll(&mut self) -> Option<(usize, f32)> {
        if !self.loaded {
            return None;
        }
        self.scroll_to.take().filter(|top| *top != (0, 0.0))
    }
}
