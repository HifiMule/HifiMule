//! What a made-up daemon knows and answers: servers of three kinds, and what is on them.

use std::sync::Mutex;

use serde_json::{Value, json};

#[path = "devices.rs"]
pub mod devices;
#[path = "player.rs"]
pub mod player;
use devices::Devices;
use player::Player;

pub struct World {
    pub albums: usize,
    pub artists: usize,
    /// What an address turns out to be.
    pub server_type: &'static str,
    /// Answers every artist and album at once instead of page by page.
    pub at_once: bool,
    pub servers: Mutex<Vec<Value>>,
    pub selected: Mutex<Option<String>>,
    pub writes_playlists: bool,
    /// What every playlist holds, if not five tracks of one artist.
    pub playlist: Mutex<Vec<Value>>,
    pub devices: Mutex<Devices>,
    pub player: Mutex<Player>,
}

/// A server, by what it holds: `music`, `books` or `podcasts`.
pub fn server(id: &str, holds: &str) -> Value {
    let (kind, role) = match holds {
        "books" => ("audiobookshelf", json!("audiobook")),
        "podcasts" => ("audiobookshelf", json!("podcast")),
        _ => ("jellyfin", Value::Null),
    };
    json!({
        "id": id, "serverId": format!("portable-{id}"), "url": "https://media.example.com",
        "serverType": kind, "libraryRole": role, "username": "ann", "name": format!("My {holds}"),
        "icon": null, "transcodingLocation": "server",
    })
}

impl Default for World {
    fn default() -> World {
        World {
            albums: 120,
            artists: 3,
            server_type: "jellyfin",
            at_once: false,
            servers: Mutex::new(vec![server("1", "music")]),
            selected: Mutex::new(Some("1".into())),
            writes_playlists: true,
            playlist: Mutex::new(all(5, track)),
            devices: Mutex::default(),
            player: Mutex::default(),
        }
    }
}

fn album(i: usize) -> Value {
    json!({
        "id": format!("album{i}"), "serverId": "s", "name": format!("Album {i}"),
        "artistId": "artist0", "artistName": format!("Artist {}", i % 17),
        "year": 1960 + i % 60, "trackCount": 10, "coverArtId": format!("cover{i}"),
    })
}

fn artist(i: usize) -> Value {
    json!({ "id": format!("artist{i}"), "name": format!("Artist {i}"), "albumCount": 4, "coverArtId": null })
}

fn track(i: usize) -> Value {
    json!({
        "id": format!("track{i}"), "serverId": "s", "title": format!("Track {i}"),
        "artistId": "artist0", "artistName": "Artist 0", "albumId": "album0",
        "albumName": "Album 0", "trackNumber": i + 1, "duration": 180.0,
        "sizeBytes": 1_048_576, "coverArtId": "cover0", "playCount": 3,
        "lastPlayedAt": "2020-05-04T12:00:00Z",
    })
}

fn book(i: usize) -> Value {
    json!({
        "id": format!("book{i}"), "serverId": "s", "name": format!("Book {i}"),
        "artistId": "author", "artistName": "Ann Author", "year": 2001, "trackCount": 3,
        "coverArtId": format!("cover{i}"),
        "presentationCredits": [{ "name": "Ned Narrator", "role": "narrator" }],
    })
}

fn show(i: usize) -> Value {
    json!({
        "id": format!("show{i}"), "title": format!("Show {i}"), "episodeCount": 60,
        "description": "<p>All about <b>things</b>. <a href=\"https://example.com/\">More</a></p>",
        "coverArtId": format!("show{i}"),
    })
}

fn episode(i: usize) -> Value {
    json!({
        "id": format!("episode{i}"), "showId": "show0", "showTitle": "Show 0",
        "title": format!("Episode {i}"), "description": "<p>We talk about <i>it</i>.</p>",
        "durationSeconds": 1800.0, "publishedAt": "2026-02-03T08:00:00Z", "coverArtId": "show0",
    })
}

/// Items are made up for the server `s`; they are the selected one's.
fn own(value: &mut Value, server: &str) {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                if name == "serverId" && value == "s" {
                    *value = server.into();
                } else {
                    own(value, server);
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(|value| own(value, server)),
        _ => {}
    }
}

fn all(count: usize, entry: fn(usize) -> Value) -> Vec<Value> {
    (0..count).map(entry).collect()
}

fn page(params: &Value, total: usize, entry: fn(usize) -> Value) -> Vec<Value> {
    let start = params["startIndex"].as_u64().unwrap() as usize;
    let limit = params["limit"].as_u64().unwrap() as usize;
    (start..total.min(start + limit)).map(entry).collect()
}

impl World {
    fn holds(&self) -> &'static str {
        let selected = self.selected.lock().unwrap();
        let servers = self.servers.lock().unwrap();
        let server = servers
            .iter()
            .find(|server| server["id"].as_str() == selected.as_deref());
        match server.and_then(|server| server["libraryRole"].as_str()) {
            Some("audiobook") => "books",
            Some(_) => "podcasts",
            None => "music",
        }
    }

    fn list_servers(&self) -> Value {
        let selected = self.selected.lock().unwrap();
        let mut servers = self.servers.lock().unwrap().clone();
        for server in &mut servers {
            server["selected"] = (server["id"].as_str() == selected.as_deref()).into();
        }
        servers.into()
    }

    fn list(&self, params: &Value, total: usize, entry: fn(usize) -> Value) -> Vec<Value> {
        if self.at_once {
            all(total, entry)
        } else {
            page(params, total, entry)
        }
    }

    fn change(&self, params: &Value, change: impl Fn(&mut Vec<Value>, usize)) {
        let mut servers = self.servers.lock().unwrap();
        let place = servers
            .iter()
            .position(|server| server["id"] == params["id"]);
        change(&mut servers, place.expect("a server of that id"));
    }

    /// `None` for a method nothing is made up for.
    pub fn answer(&self, method: &str, params: &Value) -> Option<Value> {
        if method == "playback.commitSnapshotBasketExport" {
            return Some(json!({ "data": self.commit(params) }));
        }
        let devices = self.devices.lock().unwrap().answer(method, params);
        let player = || self.player.lock().unwrap().answer(method, params);
        devices.or_else(player).or_else(|| {
            let mut answer = self.library(method, params)?;
            let selected = self.selected.lock().unwrap().clone().unwrap_or_default();
            own(&mut answer, &format!("portable-{selected}"));
            Some(answer)
        })
    }

    /// Puts one saved item into the basket of the device chosen.
    fn commit(&self, params: &Value) -> Value {
        let mut devices = self.devices.lock().unwrap();
        let id = params["targetDeviceId"].as_str().unwrap();
        let item = json!({
            "id": "saved", "name": "Saved song", "type": "Audio", "serverId": "portable-1",
            "childCount": 1, "sizeTicks": 1, "sizeBytes": 1_048_576,
        });
        let hash = devices.put(id, vec![item.clone()]);
        json!({
            "operationId": params["operationId"], "snapshotId": params["snapshotId"],
            "targetDeviceId": id, "action": params["action"], "state": "commitConfirmed",
            "preBasketHash": params["expectedBasketHash"], "postBasketHash": hash,
            "basketItems": [item], "reason": null,
        })
    }

    fn library(&self, method: &str, params: &Value) -> Option<Value> {
        let books = self.holds() == "books";
        let total = |all: usize| if params["letter"].is_null() { all } else { 2 };
        Some(match method {
            "get_daemon_state" => {
                let mut state = self.devices.lock().unwrap().state();
                let selected = self.selected.lock().unwrap().clone();
                let portable = selected.as_ref().map(|id| format!("portable-{id}"));
                state["servers"] = self.list_servers();
                state["selectedServerId"] = json!(selected);
                state["selectedServerPortableId"] = json!(portable);
                state["supportsPlaylistWrite"] =
                    (self.writes_playlists && self.holds() == "music").into();
                state
            }
            "server.list" => self.list_servers(),
            "server.probe" => json!({ "serverType": self.server_type }),
            "server.connect" | "server.audiobookshelf.commit" => {
                let mut servers = self.servers.lock().unwrap();
                let mut added = server("new", "music");
                if params["name"].is_string() {
                    added["name"] = params["name"].clone();
                }
                servers.retain(|server| server["id"] != "new");
                servers.push(added);
                let mut selected = self.selected.lock().unwrap();
                if selected.is_none() {
                    *selected = Some("new".into());
                }
                json!({ "localId": "new" })
            }
            "server.audiobookshelf.discover" => json!({ "setupId": "setup", "libraries": [
                { "choiceId": "novels", "name": "Novels", "role": "audiobook" },
                { "choiceId": "talks", "name": "Talks", "role": "podcast" },
                { "choiceId": "odd", "role": "audiobook" },
            ] }),
            "server.audiobookshelf.cancelSetup" | "server.reauthenticate" => json!({}),
            "server.select" => {
                *self.selected.lock().unwrap() = params["id"].as_str().map(str::to_owned);
                json!({})
            }
            "server.logout" => {
                *self.selected.lock().unwrap() = None;
                json!({})
            }
            "server.update" => {
                self.change(params, |servers, place| {
                    for field in ["name", "icon", "transcodingLocation"] {
                        servers[place][field] = params[field].clone();
                    }
                });
                json!({})
            }
            "server.remove" => {
                self.change(params, |servers, place| {
                    servers.remove(place);
                });
                let mut selected = self.selected.lock().unwrap();
                if selected.as_deref() == params["id"].as_str() {
                    *selected = None;
                }
                json!({})
            }
            "browse.listModes" => json!({ "modes": match self.holds() {
                "books" => json!(["albums", "authors", "series", "collections"]),
                "podcasts" => json!(["podcasts", "recentEpisodes"]),
                _ => json!([
                    "artists", "albums", "tracks", "playlists", "genres", "recentlyAdded",
                    "frequentlyPlayed", "recentlyPlayed", "favorites",
                ]),
            } }),
            "browse.listAlbums" | "browse.listRecentlyAdded" => {
                let total = total(self.albums);
                let entry = if books { book } else { album };
                json!({ "albums": self.list(params, total, entry), "total": total })
            }
            "browse.listArtists" => {
                let total = total(self.artists);
                json!({ "artists": self.list(params, total, artist), "total": total })
            }
            "browse.getArtist" => {
                let entry = if books { book } else { album };
                json!({ "artist": artist(0), "albums": all(4, entry) })
            }
            "browse.getAlbum" => json!({
                "album": album(0), "tracks": all(10, track),
                "chapters": if books {
                    json!([{ "startSeconds": 0.0, "endSeconds": 600.0, "title": "One" }])
                } else {
                    Value::Null
                },
            }),
            "browse.listTracks" | "browse.listFrequentlyPlayed" | "browse.listRecentlyPlayed" => {
                let total = total(450);
                json!({ "tracks": page(params, total, track), "total": total })
            }
            "browse.listPlaylists" | "browse.listSeries" | "browse.listCollections" => {
                json!({ "playlists": [
                    { "id": "road", "serverId": "s", "name": "Road trip", "trackCount": 30 },
                    { "id": "calm", "serverId": "s", "name": "Calm", "trackCount": 12 },
                ] })
            }
            "browse.getPlaylist" => json!({ "tracks": *self.playlist.lock().unwrap() }),
            "browse.listGenres" => json!({ "genres": [
                { "id": "jazz", "name": "Jazz", "trackCount": 40, "coverArtId": null },
            ], "total": 1 }),
            "browse.getGenre" => json!({ "tracks": page(params, 40, track), "total": 40 }),
            "browse.listFavoriteItems" => json!({
                "artists": [artist(1)], "albums": [album(3)], "tracks": [track(2)],
            }),
            "browse.search" if self.holds() == "podcasts" => json!({
                "shows": [show(1)], "episodes": all(2, episode), "possiblyTruncated": true,
            }),
            "browse.search" if books => {
                json!({ "albums": [book(7)], "possiblyTruncated": true })
            }
            "browse.search" => json!({
                "artists": [artist(2)], "albums": all(2, album), "tracks": all(3, track),
                "possiblyTruncated": false,
            }),
            "browse.listPodcastShows" => json!({ "shows": page(params, 55, show), "total": 55 }),
            "browse.getPodcastShow" => json!({
                "show": show(0), "episodes": all(60, episode), "total": 60,
                "possiblyTruncated": false,
            }),
            "browse.listRecentPodcastEpisodes" => json!({
                "episodes": page(params, 60, episode), "total": 60, "sourceCount": 50,
            }),
            "playlist.addItems" | "playlist.create" => json!({ "id": "made" }),
            "playlist.rename" | "playlist.delete" => {
                assert!(params["playlistId"].is_string());
                json!({ "ok": true })
            }
            "playlist.addTracks" | "playlist.removeTracks" | "playlist.reorder" => {
                let ids: Vec<_> = params["trackIds"].as_array().unwrap().clone();
                let mut held = self.playlist.lock().unwrap();
                match method {
                    "playlist.removeTracks" => held.retain(|track| !ids.contains(&track["id"])),
                    "playlist.reorder" => {
                        assert_eq!(ids.len(), held.len());
                        held.sort_by_key(|track| ids.iter().position(|id| *id == track["id"]));
                    }
                    _ => held.extend(ids.iter().map(|id| json!({ "id": id, "title": id }))),
                }
                json!({ "ok": true })
            }
            // As the daemon does, it takes nothing but a server and what to fill from.
            "basket.autoFill" => {
                assert!(params["serverId"].is_string() && params["pipeline"]["sources"].is_array());
                let tracks = all(7, track).into_iter();
                tracks
                    .map(|track| json!({ "id": track["id"], "sizeBytes": track["sizeBytes"] }))
                    .collect()
            }
            _ => return None,
        })
    }
}
