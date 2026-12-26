//! Podcast shows and episodes.

use std::collections::HashSet;

use chrono::{DateTime, Local};
use serde::Deserialize;
use serde_json::{Value, json};

use super::library::Item;
use super::wire::{ESTIMATED_BYTES_PER_SECOND, UNKNOWN_SECONDS};
use crate::client::RpcError;
use crate::text::Strings;

const PAGE_SIZE: usize = 50;
/// The daemon lists at most this many episodes of a show.
const WHOLE_SHOW: usize = 5000;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Show {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub cover_art_id: Option<String>,
    pub episode_count: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Episode {
    pub id: String,
    pub show_id: String,
    pub show_title: Option<String>,
    pub title: String,
    pub description: Option<String>,
    pub duration_seconds: Option<f64>,
    pub published_at: Option<String>,
    pub cover_art_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Asked {
    Shows,
    Search(String),
    Show(String),
    Recent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    generation: u64,
    asked: Asked,
    start: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Answer {
    show: Option<Show>,
    shows: Vec<Show>,
    episodes: Vec<Episode>,
    total: usize,
    truncated: bool,
    /// How many episodes the server looked at for a page of recent ones.
    looked_at: Option<usize>,
}

/// An open show.
#[derive(Debug)]
pub struct OpenShow {
    pub show: Show,
    pub truncated: bool,
    episodes: Vec<Episode>,
    shown: usize,
}

#[derive(Debug, Default)]
pub struct Recent {
    pub episodes: Vec<Episode>,
    pub total: usize,
    /// Where the next page starts.
    pub offset: usize,
}

#[derive(Debug, Default)]
pub struct Podcasts {
    /// What is typed in the search field.
    pub draft: String,
    /// What the results shown were searched by.
    pub query: Option<String>,
    pub shows: Vec<Show>,
    pub total: usize,
    /// Episodes a search found.
    pub episodes: Vec<Episode>,
    pub truncated: bool,
    pub show: Option<OpenShow>,
    pub recent: Recent,
    /// Descriptions unfolded, by episode.
    pub unfolded: HashSet<String>,
    pub loading: bool,
    /// The catalogue key of what went wrong.
    pub error: Option<&'static str>,
    last: Option<Request>,
    generation: u64,
}

impl Show {
    pub fn item(&self) -> Item {
        Item {
            id: self.id.clone(),
            name: self.title.clone(),
            kind: "PodcastShow",
            count: self.episode_count.unwrap_or(0),
            cover: Some(self.cover_art_id.as_ref().unwrap_or(&self.id).clone()),
            ..Item::default()
        }
    }
}

impl Episode {
    pub fn date(&self, text: &Strings) -> Option<String> {
        let when = DateTime::parse_from_rfc3339(self.published_at.as_deref()?).ok()?;
        let day = when.with_timezone(&Local);
        Some(text.day(day.date_naive()))
    }

    fn size(&self) -> u64 {
        let seconds = self.duration_seconds.filter(|seconds| *seconds > 0.0);
        (seconds.unwrap_or(UNKNOWN_SECONDS) * ESTIMATED_BYTES_PER_SECOND as f64) as u64
    }

    pub fn item(&self, text: &Strings) -> Item {
        let show = self.show_title.clone().filter(|title| !title.is_empty());
        let parts: Vec<String> = show.into_iter().chain(self.date(text)).collect();
        Item {
            id: self.id.clone(),
            name: self.title.clone(),
            kind: "PodcastEpisode",
            subtitle: Some(parts.join(" · ")).filter(|parts| !parts.is_empty()),
            count: 1,
            cover: Some(self.cover_art_id.as_ref().unwrap_or(&self.show_id).clone()),
            size: self.size(),
            ..Item::default()
        }
    }
}

impl OpenShow {
    pub fn shown(&self) -> &[Episode] {
        &self.episodes[..self.shown.min(self.episodes.len())]
    }

    pub fn has_more(&self) -> bool {
        self.shown < self.episodes.len()
    }

    pub fn more(&mut self) {
        self.shown += PAGE_SIZE;
    }
}

impl Request {
    /// A whole show, to add it to the basket without opening it.
    pub fn whole(show: &str) -> Request {
        Request {
            generation: 0,
            asked: Asked::Show(show.to_owned()),
            start: 0,
        }
    }

    pub fn method(&self) -> &'static str {
        match self.asked {
            Asked::Shows => "browse.listPodcastShows",
            Asked::Search(_) => "browse.search",
            Asked::Show(_) => "browse.getPodcastShow",
            Asked::Recent => "browse.listRecentPodcastEpisodes",
        }
    }

    pub fn params(&self) -> Value {
        match &self.asked {
            Asked::Search(query) => json!({ "query": query }),
            Asked::Show(id) => json!({ "showId": id, "startIndex": 0, "limit": WHOLE_SHOW }),
            _ => json!({ "startIndex": self.start, "limit": PAGE_SIZE }),
        }
    }

    pub fn parse(&self, mut result: Value) -> Result<Answer, String> {
        fn list<T: serde::de::DeserializeOwned>(value: Value) -> Result<Vec<T>, String> {
            if value.is_null() {
                return Ok(Vec::new());
            }
            serde_json::from_value(value).map_err(|error| error.to_string())
        }
        let show = matches!(self.asked, Asked::Show(_)).then(|| result["show"].take());
        let show = show.map(serde_json::from_value::<Show>).transpose();
        let required = match self.asked {
            Asked::Shows => "shows",
            _ => "episodes",
        };
        if !result[required].is_array() {
            return Err(format!("{required}: missing"));
        }
        let number = |name: &str| result[name].as_u64().map(|number| number as usize);
        Ok(Answer {
            total: number("total").unwrap_or(0),
            looked_at: number("sourceCount"),
            truncated: result["possiblyTruncated"].as_bool().unwrap_or(false),
            show: show.map_err(|error| error.to_string())?,
            shows: list(result["shows"].take())?,
            episodes: list(result["episodes"].take())?,
        })
    }
}

impl Answer {
    /// The show as it goes into the basket, sized by its episodes. `None` if some are missing.
    pub fn into_item(self) -> Option<Item> {
        let show = self.show.filter(|_| !self.truncated)?;
        Some(Item {
            count: self.episodes.len() as u32,
            size: self.episodes.iter().map(Episode::size).sum(),
            ..show.item()
        })
    }
}

impl Podcasts {
    /// Starts over for another server.
    pub fn reset(&mut self) {
        *self = Podcasts {
            generation: self.generation + 1,
            ..Podcasts::default()
        };
    }

    fn ask(&mut self, asked: Asked, start: usize) -> Request {
        self.generation += 1;
        self.loading = true;
        self.error = None;
        let request = Request {
            generation: self.generation,
            asked,
            start,
        };
        self.last = Some(request.clone());
        request
    }

    pub fn open_shows(&mut self) -> Request {
        self.show = None;
        self.query = None;
        self.shows.clear();
        self.episodes.clear();
        self.truncated = false;
        self.total = 0;
        self.ask(Asked::Shows, 0)
    }

    /// Searches for what is typed, or lists every show again if nothing is.
    pub fn search(&mut self) -> Request {
        let query = self.draft.trim().to_owned();
        let shows = self.open_shows();
        if query.is_empty() {
            return shows;
        }
        self.query = Some(query.clone());
        self.ask(Asked::Search(query), 0)
    }

    pub fn open_show(&mut self, id: &str) -> Request {
        self.ask(Asked::Show(id.to_owned()), 0)
    }

    /// Back from a show to the list it was opened from.
    pub fn close_show(&mut self) {
        self.show = None;
        self.error = None;
        self.loading = false;
        self.generation += 1;
    }

    pub fn open_recent(&mut self) -> Request {
        self.show = None;
        self.recent = Recent::default();
        self.ask(Asked::Recent, 0)
    }

    pub fn has_more_shows(&self) -> bool {
        self.query.is_none() && self.shows.len() < self.total
    }

    pub fn more_shows(&mut self) -> Option<Request> {
        let more = !self.loading && self.has_more_shows();
        more.then(|| self.ask(Asked::Shows, self.shows.len()))
    }

    pub fn has_more_recent(&self) -> bool {
        self.recent.offset < self.recent.total
    }

    pub fn more_recent(&mut self) -> Option<Request> {
        let more = !self.loading && self.has_more_recent();
        more.then(|| self.ask(Asked::Recent, self.recent.offset))
    }

    pub fn retry(&mut self) -> Option<Request> {
        let last = self.last.clone()?;
        self.error
            .is_some()
            .then(|| self.ask(last.asked, last.start))
    }

    pub fn is_current(&self, request: &Request) -> bool {
        self.generation == request.generation
    }

    /// Applies the answer to `request`, or the key of what went wrong; false if something else is
    /// shown by now.
    pub fn apply(&mut self, request: &Request, answer: Result<Answer, &'static str>) -> bool {
        if !self.is_current(request) {
            return false;
        }
        self.loading = false;
        let answer = match answer {
            Ok(answer) => answer,
            Err(key) => {
                self.error = Some(key);
                return true;
            }
        };
        match request.asked {
            Asked::Shows => {
                // A total that promises more than the server has would offer more forever.
                let ended = answer.shows.is_empty();
                self.shows.extend(answer.shows);
                self.total = if ended {
                    self.shows.len()
                } else {
                    answer.total
                };
            }
            Asked::Search(_) => {
                self.total = answer.shows.len();
                self.shows = answer.shows;
                self.episodes = answer.episodes;
                self.truncated = answer.truncated;
            }
            Asked::Show(_) => {
                self.show = answer.show.map(|show| OpenShow {
                    show,
                    truncated: answer.truncated,
                    episodes: answer.episodes,
                    shown: PAGE_SIZE,
                });
            }
            Asked::Recent => {
                let known = self.recent.episodes.iter();
                let known: HashSet<String> = known.map(|episode| episode.id.clone()).collect();
                let new = answer.episodes.into_iter();
                let new = new.filter(|episode| !known.contains(&episode.id));
                self.recent.episodes.extend(new);
                self.recent.offset = request.start + PAGE_SIZE;
                self.recent.total = if answer.looked_at == Some(0) {
                    self.recent.episodes.len().min(self.recent.offset)
                } else {
                    answer.total
                };
            }
        }
        true
    }
}

/// The catalogue key that explains why podcasts could not be read.
pub fn trouble(error: &RpcError) -> &'static str {
    match error.data["errorCode"].as_str() {
        Some("PROVIDER_FORBIDDEN") => "library.podcast.permission",
        Some("STALE_CONFIGURATION") => "library.podcast.stale",
        _ if error.code == json!(-4) => "library.podcast.stale",
        _ => "library.podcast.unavailable",
    }
}
