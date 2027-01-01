//! What the daemon answers when it is asked to browse, and the items made of it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Datelike, Local, NaiveDate};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::library::{Content, Item, Mode, Page};
use crate::text::Strings;

/// Books and episodes are sized by their length when the server does not say.
pub const ESTIMATED_BYTES_PER_SECOND: u64 = 16_000;
pub const UNKNOWN_SECONDS: f64 = 3600.0;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Artist {
    id: String,
    name: String,
    album_count: Option<u32>,
    song_count: Option<u32>,
    cover_art_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Album {
    id: String,
    server_id: Option<String>,
    name: String,
    artist_id: Option<String>,
    artist_name: Option<String>,
    year: Option<i32>,
    track_count: Option<u32>,
    cover_art_id: Option<String>,
    #[serde(default)]
    presentation_credits: Vec<Credit>,
}

#[derive(Debug, Clone, Deserialize)]
struct Credit {
    name: String,
    role: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Track {
    id: String,
    server_id: Option<String>,
    title: String,
    artist_id: Option<String>,
    artist_name: Option<String>,
    album_id: Option<String>,
    album_name: Option<String>,
    track_number: Option<u32>,
    duration: Option<f64>,
    size_bytes: Option<u64>,
    cover_art_id: Option<String>,
    last_played_at: Option<String>,
    play_count: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Playlist {
    id: String,
    server_id: Option<String>,
    name: String,
    track_count: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Genre {
    id: String,
    name: String,
    track_count: Option<u32>,
    cover_art_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chapter {
    start_seconds: f64,
    end_seconds: f64,
}

pub(super) struct Reader<'a> {
    pub content: Content,
    pub text: &'a Strings,
}

fn field<T: DeserializeOwned>(result: &mut Value, name: &str) -> Result<T, String> {
    serde_json::from_value(result[name].take()).map_err(|error| format!("{name}: {error}"))
}

/// A field some answers leave out.
fn optional<T: DeserializeOwned + Default>(result: &mut Value, name: &str) -> Result<T, String> {
    if result[name].is_null() {
        return Ok(T::default());
    }
    field(result, name)
}

/// Some servers name no artwork, but have it under the item.
fn cover(named: Option<String>, id: &str) -> Option<String> {
    named.or_else(|| Some(id.to_owned()))
}

/// Zero while unknown.
fn ticks(seconds: Option<f64>) -> i64 {
    (seconds.unwrap_or(0.0).max(0.0) * 10_000_000.0) as i64
}

fn estimated_size(seconds: Option<f64>) -> u64 {
    let seconds = seconds.filter(|seconds| *seconds > 0.0);
    (seconds.unwrap_or(UNKNOWN_SECONDS) * ESTIMATED_BYTES_PER_SECOND as f64) as u64
}

/// `Today`, `3 days ago`, or the date, with its year unless it is this one.
fn played(when: &str, today: NaiveDate, text: &Strings) -> Option<String> {
    let when = DateTime::parse_from_rfc3339(when).ok()?;
    let day = when.with_timezone(&Local).date_naive();
    Some(match (today - day).num_days() {
        0 => text.get("library.played.today"),
        1 => text.get("library.played.yesterday"),
        days @ 2..7 => text.with("library.played.days_ago", &[("count", &days.to_string())]),
        _ if day.year() == today.year() => text.day_of_year(day),
        _ => text.day(day),
    })
}

impl Reader<'_> {
    fn books(&self) -> bool {
        self.content == Content::Books
    }

    fn artist(&self, artist: Artist) -> Item {
        let albums = artist.album_count.unwrap_or(0);
        Item {
            cover: cover(artist.cover_art_id, &artist.id),
            basket: self.books().then(|| (artist.id.clone(), "BookAuthor")),
            count: if self.books() {
                artist.song_count.unwrap_or(albums)
            } else {
                albums
            },
            id: artist.id,
            name: artist.name,
            kind: "MusicArtist",
            ..Item::default()
        }
    }

    fn album_item(&self, album: Album) -> Item {
        let subtitle = if self.books() {
            self.credits(&album)
        } else {
            album.artist_name
        };
        Item {
            cover: cover(album.cover_art_id, &album.id),
            id: album.id,
            server_id: album.server_id,
            name: album.name,
            kind: if self.books() { "Book" } else { "MusicAlbum" },
            subtitle: subtitle.filter(|subtitle| !subtitle.is_empty()),
            year: album.year,
            count: album.track_count.unwrap_or(0),
            ..Item::default()
        }
    }

    /// `By … · Narrated by …`
    fn credits(&self, book: &Album) -> Option<String> {
        let role = |role: &'static str| {
            let credits = book.presentation_credits.iter();
            credits.filter(move |credit| credit.role == role)
        };
        let mut authors: Vec<&str> = Vec::new();
        let named = book.artist_name.as_deref().into_iter();
        for name in named.chain(role("author").map(|credit| &*credit.name)) {
            if !name.is_empty() && !authors.contains(&name) {
                authors.push(name);
            }
        }
        let narrators: Vec<&str> = role("narrator").map(|credit| &*credit.name).collect();
        let lines = [
            ("library.books.by", authors),
            ("library.books.narrated_by", narrators),
        ];
        let lines = lines.into_iter().filter(|(_, names)| !names.is_empty());
        let lines = lines.map(|(key, names)| {
            let names = names.join(", ");
            self.text.with(key, &[("names", &names)])
        });
        Some(lines.collect::<Vec<_>>().join(" · "))
    }

    fn track(&self, track: Track, subtitle: String) -> Item {
        let size = match track.size_bytes {
            Some(size) => size,
            None if self.books() => estimated_size(track.duration),
            None => 0,
        };
        Item {
            cover: cover(track.cover_art_id, &track.id),
            id: track.id,
            server_id: track.server_id,
            name: track.title,
            kind: if self.books() { "BookPart" } else { "Audio" },
            subtitle: Some(subtitle).filter(|subtitle| !subtitle.is_empty()),
            count: 1,
            size,
            ticks: ticks(track.duration),
            ..Item::default()
        }
    }

    /// A track away from its album: names both artist and album.
    fn loose_track(&self, track: Track, mode: Mode) -> Item {
        let album = track.album_name.as_deref().unwrap_or_default();
        let artist = track.artist_name.as_deref().unwrap_or_default();
        let subtitle = if self.books() {
            let unknown = self.text.get("library.books.compatibility_unknown");
            format!("{album} · {unknown}")
        } else {
            let more = match mode {
                Mode::FrequentlyPlayed => track.play_count.map(|count| match count {
                    1 => self.text.get("library.plays_one"),
                    _ => (self.text).with("library.plays_other", &[("count", &count.to_string())]),
                }),
                Mode::RecentlyPlayed => {
                    let when = track.last_played_at.as_deref();
                    when.and_then(|when| played(when, Local::now().date_naive(), self.text))
                }
                _ => None,
            };
            let more = more.map_or(String::new(), |more| format!(" · {more}"));
            let between = if mode == Mode::Tracks { "·" } else { "—" };
            format!("{artist} {between} {album}{more}")
        };
        self.track(track, subtitle)
    }

    pub fn artists(&self, mut result: Value) -> Result<Page, String> {
        let artists: Vec<Artist> = field(&mut result, "artists")?;
        Ok(Page {
            items: artists.into_iter().map(|a| self.artist(a)).collect(),
            total: field(&mut result, "total")?,
            ..Page::default()
        })
    }

    pub fn albums(&self, mut result: Value, paged: bool) -> Result<Page, String> {
        let albums: Vec<Album> = field(&mut result, "albums")?;
        let items = albums.into_iter().map(|a| self.album_item(a)).collect();
        let mut page = Page::whole(items);
        if paged {
            page.total = field(&mut result, "total")?;
        }
        Ok(page)
    }

    /// The tracks of an album, or the parts and chapters of a book.
    pub fn album(&self, mut result: Value) -> Result<Page, String> {
        let tracks: Vec<Track> = field(&mut result, "tracks")?;
        let chapters: Vec<Chapter> = optional(&mut result, "chapters")?;
        let alone = tracks.len() == 1;
        let items = tracks.into_iter().enumerate().map(|(index, track)| {
            let subtitle = if self.books() {
                let number = track.track_number.unwrap_or(index as u32 + 1).to_string();
                let part = if alone {
                    self.text.get("library.books.complete")
                } else {
                    self.text.with("library.books.part", &[("number", &number)])
                };
                let unknown = self.text.get("library.books.compatibility_unknown");
                format!("{part} · {unknown}")
            } else {
                track.artist_name.clone().unwrap_or_default()
            };
            self.track(track, subtitle)
        });
        let mut page = Page::whole(items.collect());
        let chapters = chapters.iter().map(|c| (c.start_seconds, c.end_seconds));
        page.chapters = chapters.collect();
        Ok(page)
    }

    pub fn tracks(&self, mut result: Value, mode: Mode, paged: bool) -> Result<Page, String> {
        let tracks: Vec<Track> = field(&mut result, "tracks")?;
        let items = tracks.into_iter().map(|t| self.loose_track(t, mode));
        let mut page = Page::whole(items.collect());
        if paged {
            page.total = field(&mut result, "total")?;
        }
        Ok(page)
    }

    pub fn playlists(&self, mut result: Value) -> Result<Page, String> {
        let playlists: Vec<Playlist> = field(&mut result, "playlists")?;
        let items = playlists.into_iter().map(|playlist| {
            let subtitle = self.books().then(|| {
                let series = playlist.id.starts_with("abs-series-");
                self.text.get(if series {
                    "library.books.series_read_only"
                } else {
                    "library.books.collection_read_only"
                })
            });
            Item {
                cover: Some(playlist.id.clone()),
                id: playlist.id,
                server_id: playlist.server_id,
                name: playlist.name,
                kind: "Playlist",
                subtitle,
                count: playlist.track_count.unwrap_or(0),
                ..Item::default()
            }
        });
        Ok(Page::whole(items.collect()))
    }

    pub fn genres(&self, mut result: Value) -> Result<Page, String> {
        let genres: Vec<Genre> = field(&mut result, "genres")?;
        let items = genres.into_iter().map(|genre| Item {
            cover: cover(genre.cover_art_id, &genre.id),
            id: genre.id,
            name: genre.name,
            kind: "MusicGenre",
            subtitle: genre.track_count.map(|count| match count {
                1 => self.text.get("playlist.stats.tracks_one"),
                _ => (self.text).with(
                    "playlist.stats.tracks_other",
                    &[("count", &count.to_string())],
                ),
            }),
            count: genre.track_count.unwrap_or(0),
            ..Item::default()
        });
        Ok(Page {
            items: items.collect(),
            total: field(&mut result, "total")?,
            ..Page::default()
        })
    }

    pub fn search(&self, mut result: Value) -> Result<Page, String> {
        let truncated = result["possiblyTruncated"].as_bool().unwrap_or(false);
        let albums: Vec<Album> = optional(&mut result, "albums")?;
        let albums: Vec<Item> = albums.into_iter().map(|a| self.album_item(a)).collect();
        if self.books() {
            let mut page = Page::whole(albums);
            page.truncated = truncated;
            return Ok(page);
        }
        let artists: Vec<Artist> = optional(&mut result, "artists")?;
        let tracks: Vec<Track> = optional(&mut result, "tracks")?;
        let mut items: Vec<Item> = artists.into_iter().map(|a| self.artist(a)).collect();
        let mut sections = vec![(Mode::Artists, items.len()), (Mode::Albums, albums.len())];
        sections.push((Mode::Tracks, tracks.len()));
        sections.retain(|(_, count)| *count > 0);
        items.extend(albums);
        let tracks = tracks.into_iter();
        items.extend(tracks.map(|t| self.loose_track(t, Mode::Search)));
        let mut page = Page::whole(items);
        page.truncated = truncated;
        page.sections = sections;
        Ok(page)
    }

    pub fn favorites(&self, mut result: Value) -> Result<Page, String> {
        let favorites = Favorites {
            artists: field(&mut result, "artists")?,
            albums: field(&mut result, "albums")?,
            tracks: field(&mut result, "tracks")?,
        };
        let mut page = Page::whole(favorites.by_artist(self.text));
        page.favorites = Some(Arc::new(favorites));
        Ok(page)
    }
}

/// Everything marked as a favorite, which is browsed by artist.
#[derive(Debug)]
pub(super) struct Favorites {
    artists: Vec<Artist>,
    albums: Vec<Album>,
    tracks: Vec<Track>,
}

/// For music, of which nothing is told in words.
const MUSIC: Reader<'static> = Reader {
    content: Content::Music,
    text: &Strings::ENGLISH,
};

/// What a name is sorted by: neither its case nor its accents count.
pub fn fold(name: &str) -> String {
    let mut folded = String::with_capacity(name.len());
    for letter in name.chars().flat_map(char::to_lowercase) {
        let letter = match letter {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' | 'ě' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'ī' => 'i',
            'ł' => 'l',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => 'o',
            'ř' => 'r',
            'ś' | 'š' | 'ş' => 's',
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            'æ' => {
                folded.push('a');
                'e'
            }
            'œ' => {
                folded.push('o');
                'e'
            }
            'ß' => {
                folded.push('s');
                's'
            }
            // An accent on its own, after its letter.
            '\u{300}'..='\u{36f}' => continue,
            other => other,
        };
        folded.push(letter);
    }
    folded
}

fn by_name(mut items: Vec<Item>) -> Vec<Item> {
    items.sort_by_cached_key(|item| fold(&item.name));
    items
}

impl Favorites {
    fn is_artist(&self, id: &str) -> bool {
        self.artists.iter().any(|artist| artist.id == id)
    }

    /// The artists of every favorite, whether they are one themselves or not.
    fn by_artist(&self, text: &Strings) -> Vec<Item> {
        let mut items: Vec<Item> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for artist in &self.artists {
            if seen.insert(&artist.id) {
                items.push(MUSIC.artist(artist.clone()));
            }
        }
        // For the others: their favorite albums, and the size of their favorite tracks.
        let mut inside: HashMap<&str, (HashSet<&str>, u64, i64)> = HashMap::new();
        for album in &self.albums {
            let artist = album.artist_id.as_deref().unwrap_or_default();
            inside.entry(artist).or_default().0.insert(&album.id);
        }
        for track in &self.tracks {
            let artist = track.artist_id.as_deref().unwrap_or_default();
            let (albums, size, length) = inside.entry(artist).or_default();
            albums.extend(track.album_id.as_deref());
            *size += track.size_bytes.unwrap_or(0);
            *length += ticks(track.duration);
        }
        let albums = self
            .albums
            .iter()
            .map(|a| (&a.artist_id, &a.artist_name, &a.cover_art_id));
        let tracks = self
            .tracks
            .iter()
            .map(|t| (&t.artist_id, &t.artist_name, &t.cover_art_id));
        for (id, name, art) in albums.chain(tracks) {
            let (Some(id), Some(name)) = (id.as_deref(), name.as_deref()) else {
                continue;
            };
            if id.is_empty() || name.is_empty() || !seen.insert(id) {
                continue;
            }
            let (albums, size, ticks) = inside.remove(id).unwrap_or_default();
            items.push(Item {
                id: id.to_owned(),
                name: name.to_owned(),
                kind: "MusicArtist",
                subtitle: Some(text.get("library.favorites.inside")),
                count: albums.len() as u32,
                cover: cover(art.clone(), id),
                basket: Some((format!("favorites:artist:{id}"), "FavoriteArtist")),
                size,
                ticks,
                ..Item::default()
            });
        }
        by_name(items)
    }

    /// The favorite albums of an artist, and those of their favorite tracks. `None` if the artist
    /// is a favorite: then all their albums are wanted.
    pub fn albums_of(&self, artist: &str) -> Option<Page> {
        if self.is_artist(artist) {
            return None;
        }
        let own = |album: &&Album| album.artist_id.as_deref() == Some(artist);
        let albums = self.albums.iter().filter(own).cloned();
        let mut items: Vec<Item> = albums.map(|album| MUSIC.album_item(album)).collect();
        let mut seen: HashSet<String> = items.iter().map(|item| item.id.clone()).collect();
        for track in &self.tracks {
            let (Some(id), Some(name)) = (&track.album_id, &track.album_name) else {
                continue;
            };
            let own = track.artist_id.as_deref() == Some(artist);
            if !own || name.is_empty() || !seen.insert(id.clone()) {
                continue;
            }
            let inside = self.tracks.iter();
            let inside = inside.filter(|other| other.album_id.as_ref() == Some(id));
            let (count, size, ticks) = inside.fold((0, 0, 0), |(count, size, length), track| {
                let size = size + track.size_bytes.unwrap_or(0);
                (count + 1, size, length + ticks(track.duration))
            });
            items.push(Item {
                id: id.clone(),
                server_id: track.server_id.clone(),
                name: name.clone(),
                kind: "MusicAlbum",
                subtitle: track.artist_name.clone(),
                count,
                cover: cover(track.cover_art_id.clone(), id),
                basket: Some((format!("favorites:album:{id}"), "FavoriteAlbum")),
                size,
                ticks,
                ..Item::default()
            });
        }
        Some(Page::whole(by_name(items)))
    }

    /// The favorite tracks of an album. `None` if it, or its artist, is a favorite as a whole.
    pub fn tracks_of(&self, album: &str, artist: Option<&str>) -> Option<Page> {
        if self.albums.iter().any(|favorite| favorite.id == album)
            || artist.is_some_and(|artist| self.is_artist(artist))
        {
            return None;
        }
        let tracks = self.tracks.iter();
        let tracks = tracks.filter(|track| track.album_id.as_deref() == Some(album));
        let items = tracks.cloned();
        let items = items.map(|track| MUSIC.loose_track(track, Mode::Favorites));
        Some(Page::whole(items.collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recent_play_is_told_by_the_day() {
        let day = |day| NaiveDate::from_ymd_opt(2026, 5, day).unwrap();
        // Noon, so that no time zone in use moves it to another day here.
        let at = |date: &str, today| {
            played(&format!("{date}T12:00:00+00:00"), today, &Strings::ENGLISH).unwrap()
        };
        assert_eq!(at("2026-05-20", day(20)), "Today");
        assert_eq!(at("2026-05-20", day(21)), "Yesterday");
        assert_eq!(at("2026-05-20", day(24)), "4 days ago");
        assert_eq!(at("2026-05-03", day(24)), "May 3");
        assert_eq!(at("2025-12-31", day(24)), "Dec 31, 2025");
        assert_eq!(played("yesterday", day(1), &Strings::ENGLISH), None);
    }
}
