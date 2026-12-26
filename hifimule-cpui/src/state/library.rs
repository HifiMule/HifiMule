//! The browsed library: which list is shown, its pages, and what is still loading.

use serde::Deserialize;

pub const PAGE_SIZE: usize = 50;
/// The A–Z bar appears from this many entries.
const QUICK_NAV_FROM: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Artists,
    Albums,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub server_id: Option<String>,
    pub name: String,
    pub kind: &'static str,
    pub subtitle: Option<String>,
    pub year: Option<i32>,
    pub count: u32,
    pub cover: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub items: Vec<Item>,
    pub total: usize,
}

/// A page to fetch. Its generation comes back with the answer, so that an answer for a list no
/// longer shown is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub generation: u64,
    pub mode: Mode,
    pub letter: Option<char>,
    pub start: usize,
}

#[derive(Debug, Default)]
pub struct Library {
    pub modes: Vec<String>,
    pub mode: Option<Mode>,
    pub letter: Option<char>,
    pub items: Vec<Item>,
    pub total: usize,
    pub loading: bool,
    pub error: Option<String>,
    unfiltered_total: usize,
    generation: u64,
}

#[derive(Deserialize)]
struct ArtistsPage {
    artists: Vec<Artist>,
    total: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Artist {
    id: String,
    name: String,
    album_count: Option<u32>,
    cover_art_id: Option<String>,
}

#[derive(Deserialize)]
struct AlbumsPage {
    albums: Vec<Album>,
    total: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Album {
    id: String,
    server_id: Option<String>,
    name: String,
    artist_name: Option<String>,
    year: Option<i32>,
    track_count: Option<u32>,
    cover_art_id: Option<String>,
}

impl From<Artist> for Item {
    fn from(artist: Artist) -> Item {
        Item {
            // Some servers name no artwork, but have it under the item.
            cover: artist.cover_art_id.or_else(|| Some(artist.id.clone())),
            id: artist.id,
            server_id: None,
            name: artist.name,
            kind: "MusicArtist",
            subtitle: None,
            year: None,
            count: artist.album_count.unwrap_or(0),
        }
    }
}

impl From<Album> for Item {
    fn from(album: Album) -> Item {
        Item {
            // Some servers name no artwork, but have it under the item.
            cover: album.cover_art_id.or_else(|| Some(album.id.clone())),
            id: album.id,
            server_id: album.server_id,
            name: album.name,
            kind: "MusicAlbum",
            subtitle: album.artist_name,
            year: album.year,
            count: album.track_count.unwrap_or(0),
        }
    }
}

impl Mode {
    pub fn from_wire(name: &str) -> Option<Mode> {
        match name {
            "artists" => Some(Mode::Artists),
            "albums" => Some(Mode::Albums),
            _ => None,
        }
    }

    pub fn wire(self) -> &'static str {
        match self {
            Mode::Artists => "artists",
            Mode::Albums => "albums",
        }
    }
}

impl Request {
    pub fn method(&self) -> &'static str {
        match self.mode {
            Mode::Artists => "browse.listArtists",
            Mode::Albums => "browse.listAlbums",
        }
    }

    pub fn params(&self) -> serde_json::Value {
        let mut params = serde_json::json!({ "startIndex": self.start, "limit": PAGE_SIZE });
        if let Some(letter) = self.letter {
            params["letter"] = letter.to_string().into();
        }
        params
    }

    pub fn parse(&self, result: serde_json::Value) -> Result<Page, String> {
        let failed = |error: serde_json::Error| error.to_string();
        match self.mode {
            Mode::Artists => serde_json::from_value::<ArtistsPage>(result)
                .map(|page| Page {
                    items: page.artists.into_iter().map(Item::from).collect(),
                    total: page.total,
                })
                .map_err(failed),
            Mode::Albums => serde_json::from_value::<AlbumsPage>(result)
                .map(|page| Page {
                    items: page.albums.into_iter().map(Item::from).collect(),
                    total: page.total,
                })
                .map_err(failed),
        }
    }
}

impl Library {
    /// Starts over for a newly selected server; answers for the previous one no longer apply.
    pub fn reset(&mut self) -> u64 {
        *self = Library {
            generation: self.generation + 1,
            ..Library::default()
        };
        self.generation
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }

    /// Takes the server's browse modes and opens Artists, else the first one supported.
    pub fn set_modes(&mut self, modes: Vec<String>) -> Option<Request> {
        let supported = || modes.iter().filter_map(|name| Mode::from_wire(name));
        let first = supported()
            .find(|mode| *mode == Mode::Artists)
            .or_else(|| supported().next());
        self.modes = modes;
        first.map(|mode| self.open(mode, None))
    }

    /// Shows a list from its first page.
    pub fn open(&mut self, mode: Mode, letter: Option<char>) -> Request {
        if self.mode != Some(mode) {
            self.unfiltered_total = 0;
        }
        self.generation += 1;
        self.mode = Some(mode);
        self.letter = letter;
        self.items.clear();
        self.total = 0;
        self.request(mode)
    }

    /// The next page, unless one is loading or none is left.
    pub fn load_more(&mut self) -> Option<Request> {
        let mode = self.mode?;
        if self.loading || self.remaining() == 0 {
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
                // A total that promises more than the server has would offer "Load more" forever.
                let ended = page.items.is_empty();
                self.items.extend(page.items);
                self.total = if ended { self.items.len() } else { page.total };
                if request.letter.is_none() {
                    self.unfiltered_total = self.total;
                }
            }
            Err(error) => self.error = Some(error),
        }
        true
    }

    fn request(&mut self, mode: Mode) -> Request {
        self.loading = true;
        self.error = None;
        Request {
            generation: self.generation,
            mode,
            letter: self.letter,
            start: self.items.len(),
        }
    }

    pub fn remaining(&self) -> usize {
        self.total.saturating_sub(self.items.len())
    }

    pub fn shows_quick_nav(&self) -> bool {
        self.unfiltered_total >= QUICK_NAV_FROM
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page(start: usize, count: usize, total: usize) -> Page {
        let items = (start..start + count).map(|i| Item {
            id: format!("id{i}"),
            server_id: None,
            name: format!("Name {i}"),
            kind: "MusicAlbum",
            subtitle: None,
            year: None,
            count: 1,
            cover: None,
        });
        Page {
            items: items.collect(),
            total,
        }
    }

    fn modes(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn opens_artists_first_and_otherwise_the_first_supported_mode() {
        let mut library = Library::default();
        let request = library.set_modes(modes(&["albums", "artists"])).unwrap();
        assert_eq!(request.mode, Mode::Artists);
        let request = library.set_modes(modes(&["genres", "albums"])).unwrap();
        assert_eq!(request.mode, Mode::Albums);
        assert_eq!(library.set_modes(modes(&["genres"])), None);
    }

    #[test]
    fn pages_append_until_the_total() {
        let mut library = Library::default();
        let first = library.open(Mode::Albums, None);
        assert!(library.loading);
        assert!(library.load_more().is_none(), "one page at a time");
        assert!(library.apply(&first, Ok(page(0, 50, 70))));
        assert_eq!(library.remaining(), 20);
        let second = library.load_more().unwrap();
        assert_eq!(second.start, 50);
        assert!(library.apply(&second, Ok(page(50, 20, 70))));
        assert_eq!(library.items.len(), 70);
        assert!(library.load_more().is_none());
    }

    #[test]
    fn an_answer_for_a_list_no_longer_shown_is_dropped() {
        let mut library = Library::default();
        let albums = library.open(Mode::Albums, None);
        let artists = library.open(Mode::Artists, None);
        assert!(!library.apply(&albums, Ok(page(0, 50, 50))));
        assert!(library.items.is_empty() && library.loading);
        library.reset();
        assert!(!library.apply(&artists, Ok(page(0, 50, 50))));
        assert!(library.items.is_empty());
    }

    #[test]
    fn a_failed_page_keeps_what_is_shown_and_can_be_retried() {
        let mut library = Library::default();
        let first = library.open(Mode::Albums, None);
        library.apply(&first, Ok(page(0, 50, 70)));
        let second = library.load_more().unwrap();
        library.apply(&second, Err("offline".into()));
        assert_eq!(library.error.as_deref(), Some("offline"));
        assert_eq!(library.items.len(), 50);
        let again = library.retry().unwrap();
        assert_eq!(again.start, 50);
        assert!(library.error.is_none() && library.loading);
    }

    #[test]
    fn an_empty_page_ends_the_list_whatever_the_total_says() {
        let mut library = Library::default();
        let first = library.open(Mode::Albums, None);
        library.apply(&first, Ok(page(0, 50, 70)));
        let second = library.load_more().unwrap();
        library.apply(&second, Ok(page(0, 0, 70)));
        assert_eq!(library.remaining(), 0);
    }

    #[test]
    fn the_letter_bar_stays_while_a_short_letter_is_shown() {
        let mut library = Library::default();
        let all = library.open(Mode::Albums, None);
        library.apply(&all, Ok(page(0, 50, 70)));
        assert!(library.shows_quick_nav());
        let letter = library.open(Mode::Albums, Some('Z'));
        library.apply(&letter, Ok(page(0, 2, 2)));
        assert!(library.shows_quick_nav());
        let artists = library.open(Mode::Artists, None);
        library.apply(&artists, Ok(page(0, 5, 5)));
        assert!(!library.shows_quick_nav());
    }

    #[test]
    fn requests_and_answers_match_the_daemon() {
        let mut library = Library::default();
        let request = library.open(Mode::Albums, Some('B'));
        assert_eq!(request.method(), "browse.listAlbums");
        assert_eq!(
            request.params(),
            json!({"letter": "B", "startIndex": 0, "limit": 50})
        );
        let page = request
            .parse(json!({"total": 9, "albums": [{
                "id": "a", "serverId": "s", "name": "Blue", "artistId": "j",
                "artistName": "Joni", "year": 1971, "trackCount": 10, "coverArtId": "c"
            }, {
                "id": "b", "name": "Bare", "artistId": null, "artistName": null,
                "year": null, "trackCount": null, "coverArtId": null
            }]}))
            .unwrap();
        assert_eq!(page.total, 9);
        assert_eq!(page.items[0].subtitle.as_deref(), Some("Joni"));
        assert_eq!((page.items[0].year, page.items[0].count), (Some(1971), 10));
        assert_eq!(page.items[0].kind, "MusicAlbum");
        assert_eq!((page.items[1].year, page.items[1].count), (None, 0));

        let request = library.open(Mode::Artists, None);
        assert_eq!(request.method(), "browse.listArtists");
        assert_eq!(request.params(), json!({"startIndex": 0, "limit": 50}));
        let page = request
            .parse(json!({"total": 1, "artists": [
                {"id": "j", "name": "Joni", "albumCount": 3, "coverArtId": null}
            ]}))
            .unwrap();
        assert_eq!(
            (page.items[0].kind, page.items[0].count),
            ("MusicArtist", 3)
        );
        assert!(request.parse(json!({"albums": []})).is_err());
    }
}
