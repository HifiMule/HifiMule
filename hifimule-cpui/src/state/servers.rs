//! The servers the daemon knows, and how each is called and pictured.

use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};

use super::library::Content;
use crate::text::Strings;

/// The icons a server can have, by the names the current UI saves.
pub const ICONS: [&str; 9] = [
    "hdd-network",
    "server",
    "music-note-list",
    "music-note-beamed",
    "headphones",
    "collection-play",
    "disc",
    "broadcast-pin",
    "book",
];

pub const NAME_LENGTH: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    /// On this computer.
    pub id: String,
    /// The same on every computer: what baskets refer to.
    pub server_id: Option<String>,
    pub url: String,
    pub server_type: String,
    pub username: String,
    pub name: Option<String>,
    pub icon: Option<String>,
    pub library_role: Option<String>,
    pub transcoding_location: Option<String>,
}

/// What the interface follows of the daemon's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Servers {
    pub list: Vec<Server>,
    pub selected: Option<String>,
    pub writes_playlists: bool,
}

/// What a kind of server is called.
pub fn type_label(server_type: &str, role: Option<&str>, text: &Strings) -> String {
    match (server_type, role) {
        ("jellyfin", _) => "Jellyfin".to_owned(),
        ("openSubsonic", _) => "OpenSubsonic".to_owned(),
        ("subsonic", _) => "Subsonic".to_owned(),
        ("audiobookshelf", Some("audiobook")) => text.get("server.audiobookshelf.books"),
        ("audiobookshelf", Some("podcast")) => text.get("server.audiobookshelf.podcasts"),
        ("audiobookshelf", _) => "Audiobookshelf".to_owned(),
        _ => text.get("server.default"),
    }
}

pub fn default_icon(server_type: &str, role: Option<&str>) -> &'static str {
    match server_type {
        "jellyfin" => "collection-play",
        "subsonic" | "openSubsonic" => "music-note-list",
        "audiobookshelf" if role == Some("podcast") => "broadcast-pin",
        "audiobookshelf" => "book",
        _ => "hdd-network",
    }
}

impl Server {
    pub fn label(&self, text: &Strings) -> String {
        let name = self.name.as_deref().map(str::trim);
        match name.filter(|name| !name.is_empty()) {
            Some(name) => name.to_owned(),
            None => type_label(&self.server_type, self.library_role.as_deref(), text),
        }
    }

    pub fn icon(&self) -> &str {
        let known = self.icon.as_deref().filter(|icon| ICONS.contains(icon));
        known.unwrap_or_else(|| default_icon(&self.server_type, self.library_role.as_deref()))
    }

    fn host(&self) -> String {
        let Ok(url) = Url::parse(&self.url) else {
            return self.url.clone();
        };
        let host = url.host_str().unwrap_or_default();
        match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        }
    }

    /// `provider - username - host`
    pub fn detail(&self, text: &Strings) -> String {
        let provider = type_label(&self.server_type, self.library_role.as_deref(), text);
        let parts = [provider, self.username.clone(), self.host()];
        let parts: Vec<String> = parts.into_iter().filter(|part| !part.is_empty()).collect();
        parts.join(" - ")
    }

    pub fn content(&self) -> Content {
        match (&*self.server_type, self.library_role.as_deref()) {
            ("audiobookshelf", Some("podcast")) => Content::Podcasts,
            ("audiobookshelf", _) => Content::Books,
            _ => Content::Music,
        }
    }

    /// Whether everything on it can be searched at once.
    pub fn searches(&self) -> bool {
        matches!(&*self.server_type, "jellyfin" | "subsonic" | "openSubsonic")
    }

    /// Whether a basket item with this server id is from here. Old baskets hold the local id.
    pub fn owns(&self, id: &str) -> bool {
        self.id == id || self.server_id.as_deref() == Some(id)
    }

    /// The parameters that save its settings.
    pub fn update(&self, name: &str, icon: &str, transcoding: &str) -> Value {
        json!({ "id": self.id, "name": name, "icon": icon, "transcodingLocation": transcoding })
    }
}

impl Servers {
    /// Reads the answer to `get_daemon_state`.
    pub fn read(mut state: Value) -> Result<Servers, String> {
        let list = state["servers"].take();
        Ok(Servers {
            list: if list.is_null() {
                Vec::new()
            } else {
                serde_json::from_value(list).map_err(|error| error.to_string())?
            },
            selected: state["selectedServerId"].as_str().map(str::to_owned),
            writes_playlists: state["supportsPlaylistWrite"].as_bool().unwrap_or(false),
        })
    }

    /// Those with music, which the player can name.
    pub fn music(&self) -> impl Iterator<Item = &Server> {
        let servers = self.list.iter();
        servers.filter(|server| server.server_id.is_some() && server.library_role.is_none())
    }

    pub fn current(&self) -> Option<&Server> {
        let id = self.selected.as_deref()?;
        self.list.iter().find(|server| server.id == id)
    }
}
