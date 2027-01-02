//! The devices the daemon sees, and what it says of the one chosen.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use super::basket::BasketItem;
use super::capacity::Synced;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Artwork {
    pub enabled: bool,
    pub max_size: Option<u32>,
}

/// How the database of a player with Rockbox is kept.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Rockbox {
    pub enabled: bool,
    pub import_ratings: bool,
    pub format: String,
    pub path_prefix: String,
}

impl Default for Rockbox {
    fn default() -> Rockbox {
        Rockbox {
            enabled: false,
            import_ratings: false,
            format: "4.0".into(),
            path_prefix: "/".into(),
        }
    }
}

/// What the firmware of a player expects on it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Default,
    Rockbox,
    Apple,
}

/// A device that is set up and connected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Device {
    pub path: String,
    pub device_id: String,
    pub name: String,
    pub icon: Option<String>,
    pub managed_paths: Vec<String>,
    pub audiobook_path: Option<String>,
    pub podcast_path: Option<String>,
    pub playlist_path: Option<String>,
    pub transcoding_profile_id: Option<String>,
    pub reconcile_before_sync: bool,
    pub folder_artwork: Option<Artwork>,
    pub rockbox: Option<Rockbox>,
    pub mode: Mode,
    /// Whether the daemon offers the mode for iPods.
    pub is_apple_device: bool,
    pub device_class: String,
}

/// What is known of the device chosen. The daemon names some of this in one style, some in another.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Current {
    pub device_id: String,
    /// It only tells one sync from the next, whatever its form.
    pub last_sync_at: Value,
    pub transcoding_profile_id: Option<String>,
    pub last_synced_transcoding_profile_id: Option<String>,
    pub transcoding_profile_dirty: bool,
    #[serde(rename = "reconcileBeforeSync")]
    pub reconcile_before_sync: bool,
    #[serde(rename = "folderArtwork")]
    pub folder_artwork: Value,
    pub rockbox: Option<Rockbox>,
    #[serde(rename = "syncedByteTotals")]
    pub synced: Option<Synced>,
    #[serde(rename = "syncedItemCount")]
    pub synced_items: u64,
    #[serde(rename = "plannedBitrateKbps")]
    pub kbps: Option<u64>,
    #[serde(rename = "plannedProfileRevision")]
    pub profile_revision: Value,
    #[serde(rename = "registeredOnHost")]
    pub registered_on_host: Option<bool>,
}

/// Where a sync, or listening, can go. The list also holds listening on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    pub place: Place,
    pub name: String,
    pub icon: Option<String>,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Playback,
    /// By its path.
    Device(String),
    /// Not set up yet.
    Pending(String),
}

impl Place {
    pub fn select(&self) -> Value {
        match self {
            Place::Playback => json!({ "kind": "playback" }),
            Place::Device(path) => json!({ "kind": "device", "path": path }),
            Place::Pending(id) => json!({ "kind": "pendingDevice", "pendingId": id }),
        }
    }
}

/// A device that could not be opened.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub discovery_id: String,
    pub code: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

/// How a server's music fills what is left of the device.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pipeline {
    pub enabled: bool,
    pub max_bytes: Option<u64>,
    pub seconds: f64,
    pub falls_back: bool,
    /// All of it, to send back as it came.
    pub whole: Value,
}

impl Pipeline {
    fn read(whole: Value) -> Pipeline {
        let budget = &whole["budget"];
        let fallback = whole["fallback"].as_array();
        Pipeline {
            enabled: whole["enabled"].as_bool().unwrap_or(false),
            max_bytes: budget["maxBytes"].as_u64(),
            seconds: budget["targetDurationSecs"].as_f64().unwrap_or(0.0),
            falls_back: fallback.is_some_and(|sources| !sources.is_empty()),
            whole,
        }
    }

    /// The one the daemon had before each server got its own.
    fn legacy(enabled: bool, max_bytes: Option<u64>) -> Pipeline {
        let budget = max_bytes.map_or(json!({}), |bytes| json!({ "maxBytes": bytes }));
        Pipeline::read(json!({
            "enabled": enabled, "sources": [{ "kind": "library" }], "unit": "track",
            "ordering": ["favorite", "playCount", "dateCreated"],
            "memory": { "playedExclusion": false }, "budget": budget, "fallback": [],
        }))
    }

    pub fn off(&self) -> Value {
        let mut whole = self.whole.clone();
        whole["enabled"] = false.into();
        whole
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Devices {
    pub connected: Vec<Device>,
    pub selected_path: Option<String>,
    pub current: Option<Current>,
    pub destinations: Vec<Destination>,
    /// Ids of the devices not set up yet that are iPods.
    pub apples: Vec<String>,
    /// Counts the changes of destinations.
    pub revision: String,
    pub issues: Vec<Issue>,
    pub pending_name: Option<String>,
    /// A sync was cut short: the device must be repaired.
    pub dirty: bool,
    pub operation: Option<String>,
    /// A sync is being prepared, by this window or by itself.
    pub preparing: bool,
    pub auto_sync: bool,
    /// By the server they take from.
    pub pipelines: BTreeMap<String, Pipeline>,
}

fn list<T: for<'a> Deserialize<'a>>(list: &Value) -> Result<Vec<T>, String> {
    let list = list.as_array().into_iter().flatten().cloned();
    let list = list.map(serde_json::from_value);
    list.collect::<Result<_, _>>()
        .map_err(|error| error.to_string())
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn destination(entry: &Value) -> Option<Destination> {
    let place = match entry["kind"].as_str()? {
        "playback" => Place::Playback,
        "device" => Place::Device(text(&entry["path"])?),
        "pendingDevice" => Place::Pending(text(&entry["pendingId"])?),
        _ => return None,
    };
    Some(Destination {
        place,
        name: text(&entry["name"]).unwrap_or_default(),
        icon: text(&entry["icon"]),
        selected: entry["selected"].as_bool().unwrap_or(false),
    })
}

impl Devices {
    /// From the daemon's state.
    pub fn read(state: &Value) -> Result<Devices, String> {
        let current = match &state["currentDevice"] {
            Value::Null => None,
            device => {
                Some(serde_json::from_value(device.clone()).map_err(|error| error.to_string())?)
            }
        };
        let destinations = state["destinations"].as_array().into_iter().flatten();
        let pending = state["pendingDevices"].as_array().into_iter().flatten();
        let apples = pending.filter(|device| device["isAppleDevice"] == true);
        let fill = &state["autoFill"];
        let pipelines = fill["pipelines"].as_object().into_iter().flatten();
        let mut pipelines: BTreeMap<String, Pipeline> = pipelines
            .map(|(server, pipeline)| (server.clone(), Pipeline::read(pipeline.clone())))
            .collect();
        let (enabled, max) = (fill["enabled"] == true, fill["maxBytes"].as_u64());
        if pipelines.is_empty()
            && (enabled || max.is_some())
            && let Some(server) = text(&state["selectedServerPortableId"])
        {
            pipelines.insert(server, Pipeline::legacy(enabled, max));
        }
        if state["currentDevice"].is_null() {
            pipelines.clear();
        }
        Ok(Devices {
            connected: list(&state["connectedDevices"])?,
            selected_path: text(&state["selectedDevicePath"]),
            current,
            destinations: destinations.filter_map(destination).collect(),
            apples: apples
                .filter_map(|device| text(&device["pendingId"]))
                .collect(),
            revision: text(&state["destinationRevision"]).unwrap_or_default(),
            issues: list(&state["deviceDiscoveryIssues"])?,
            pending_name: text(&state["pendingDeviceFriendlyName"]),
            dirty: state["dirtyManifest"] == true,
            operation: text(&state["activeOperationId"]),
            preparing: state["syncPipelineActive"] == true,
            auto_sync: state["autoSyncOnConnect"] == true,
            pipelines,
        })
    }

    /// The device chosen, as listed among those connected.
    pub fn selected(&self) -> Option<&Device> {
        let path = self.selected_path.as_ref()?;
        self.connected.iter().find(|device| device.path == *path)
    }

    pub fn device_id(&self) -> Option<&str> {
        self.current
            .as_ref()
            .map(|device| &*device.device_id)
            .filter(|id| !id.is_empty())
    }

    pub fn synced(&self) -> Synced {
        self.current
            .as_ref()
            .and_then(|device| device.synced)
            .unwrap_or_default()
    }

    /// The device being set up: the one chosen, else the first.
    pub fn pending(&self) -> Option<&Destination> {
        let is_pending = |to: &&Destination| matches!(to.place, Place::Pending(_));
        let mut pending = self.destinations.iter().filter(is_pending);
        let first = pending.clone().next();
        pending.find(|to| to.selected).or(first)
    }

    /// Whether a sync can do something although nothing is chosen.
    pub fn syncs_without_items(&self) -> bool {
        let current = self.current.as_ref();
        let rockbox = current.and_then(|device| device.rockbox.as_ref());
        self.pipelines.values().any(|pipeline| pipeline.enabled)
            || rockbox.is_some_and(|rockbox| rockbox.enabled || rockbox.import_ratings)
            || current.is_some_and(|device| device.synced_items > 0)
    }

    /// Stands for everything a size on the device depends on.
    pub fn size_key(&self, server: Option<&str>, items: &[BasketItem], force: bool) -> String {
        let items: Vec<_> = items
            .iter()
            .map(|item| (item.server_id.as_deref().or(server), &item.id, &item.kind))
            .collect();
        json!([self.size_terms(force), server, items]).to_string()
    }

    /// Stands for what the size of any item depends on, whatever else is chosen.
    pub fn size_terms(&self, force: bool) -> String {
        let device = self.current.clone().unwrap_or_default();
        json!([
            self.selected_path,
            device.device_id,
            device.transcoding_profile_id,
            device.profile_revision,
            device.transcoding_profile_dirty,
            device.last_synced_transcoding_profile_id,
            device.last_sync_at,
            device.reconcile_before_sync,
            device.folder_artwork,
            device.rockbox,
            force,
        ])
        .to_string()
    }
}

/// A folder at the root of the device.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    pub name: String,
    pub is_managed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Folders {
    pub device_path: String,
    pub has_manifest: bool,
    #[serde(default)]
    pub folders: Vec<Folder>,
    #[serde(default)]
    pub managed_count: usize,
    #[serde(default)]
    pub unmanaged_count: usize,
}

impl Folders {
    pub fn over_mtp(&self) -> bool {
        self.device_path.to_ascii_lowercase().starts_with("mtp://")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the daemon answers: the device in mixed style, the list beside it in camel case.
    fn state() -> Value {
        json!({
            "currentDevice": {
                "device_id": "dev", "name": "Player", "managed_paths": ["Music"],
                "last_sync_at": 1_798_314_517, "transcoding_profile_id": "mp3",
                "last_synced_transcoding_profile_id": null, "transcoding_profile_dirty": false,
                "reconcileBeforeSync": true, "folderArtwork": {"enabled": true},
                "rockbox": {"enabled": false, "importRatings": false, "format": "4.0", "pathPrefix": "/"},
                "syncedItemCount": 0, "syncedByteTotals": {"selectedBytes": 2, "autofillBytes": 7},
                "plannedBitrateKbps": 256, "plannedProfileRevision": "abc", "registeredOnHost": false,
            },
            "dirtyManifest": false, "autoSyncOnConnect": true,
            "autoFill": {"enabled": false, "maxBytes": null, "pipelines": {
                "s": {"enabled": true, "budget": {"maxBytes": 900, "targetDurationSecs": 7200},
                      "fallback": [{"kind": "library"}], "memory": {"reserved": 1}},
            }},
            "activeOperationId": null, "syncPipelineActive": false,
            "connectedDevices": [
                {"path": "/a", "deviceId": "dev", "name": "Player", "icon": null,
                 "managedPaths": ["Music"], "audiobookPath": null, "podcastPath": null,
                 "playlistPath": "Lists", "transcodingProfileId": "mp3", "reconcileBeforeSync": true,
                 "folderArtwork": {"enabled": true}, "rockbox": null, "deviceClass": "msc"},
                {"path": "/b", "deviceId": "two", "name": "Phone", "icon": "phone-fill",
                 "managedPaths": [], "deviceClass": "mtp"},
            ],
            "selectedDevicePath": "/a", "destinationRevision": "12",
            "destinations": [
                {"kind": "playback", "id": "playback", "selected": false},
                {"kind": "device", "path": "/a", "deviceId": "dev", "name": "Player", "icon": null, "selected": true},
                {"kind": "pendingDevice", "pendingId": "p", "name": "New", "selected": false},
                {"kind": "from the future", "selected": false},
            ],
            "deviceDiscoveryIssues": [
                {"discoveryId": "d", "code": "DEVICE_OPEN_FAILED", "displayName": "Old", "retryable": true},
            ],
        })
    }

    #[test]
    fn the_daemons_state_is_read_in_both_its_styles() {
        let devices = Devices::read(&state()).unwrap();
        assert_eq!(devices.device_id(), Some("dev"));
        assert_eq!(devices.synced().autofill_bytes, 7);
        assert_eq!(devices.selected().unwrap().name, "Player");
        assert!(devices.auto_sync && !devices.dirty && !devices.preparing);
        let current = devices.current.as_ref().unwrap();
        assert!(current.reconcile_before_sync);
        assert_eq!(
            (current.kbps, current.registered_on_host),
            (Some(256), Some(false))
        );
        let places: Vec<Value> = devices
            .destinations
            .iter()
            .map(|to| to.place.select())
            .collect();
        assert_eq!(
            places,
            [
                json!({"kind": "playback"}),
                json!({"kind": "device", "path": "/a"}),
                json!({"kind": "pendingDevice", "pendingId": "p"}),
            ]
        );
        assert_eq!(devices.pending().unwrap().name, "New");
        assert_eq!(devices.issues[0].code, "DEVICE_OPEN_FAILED");
    }

    #[test]
    fn nothing_connected_is_no_error() {
        let nothing =
            Devices::read(&json!({"currentDevice": null, "selectedDevicePath": null})).unwrap();
        assert_eq!((nothing.device_id(), nothing.selected()), (None, None));
        assert!(!nothing.syncs_without_items());
    }

    #[test]
    fn turning_a_pipeline_off_changes_nothing_else_in_it() {
        let devices = Devices::read(&state()).unwrap();
        let pipeline = &devices.pipelines["s"];
        assert_eq!((pipeline.max_bytes, pipeline.seconds), (Some(900), 7200.0));
        assert!(pipeline.enabled && pipeline.falls_back);
        let mut expected = state()["autoFill"]["pipelines"]["s"].clone();
        expected["enabled"] = false.into();
        assert_eq!(pipeline.off(), expected);
    }

    #[test]
    fn a_fill_from_before_servers_had_their_own_is_the_selected_servers() {
        let mut old = state();
        old["autoFill"] = json!({"enabled": true, "maxBytes": 5, "pipelines": {}});
        old["selectedServerPortableId"] = "s".into();
        let devices = Devices::read(&old).unwrap();
        assert_eq!(devices.pipelines["s"].max_bytes, Some(5));
        assert!(devices.pipelines["s"].enabled);
    }

    #[test]
    fn a_sync_without_items_needs_a_reason() {
        let mut idle = state();
        idle["autoFill"]["pipelines"]["s"]["enabled"] = false.into();
        let reasons = |state: &Value| Devices::read(state).unwrap().syncs_without_items();
        assert!(!reasons(&idle));
        assert!(reasons(&state()), "auto-fill");
        let mut synced = idle.clone();
        synced["currentDevice"]["syncedItemCount"] = 1.into();
        assert!(reasons(&synced), "files to take away");
        idle["currentDevice"]["rockbox"]["importRatings"] = true.into();
        assert!(reasons(&idle), "ratings");
    }

    #[test]
    fn a_size_depends_on_the_profile_and_the_items_but_not_on_free_space() {
        let item = |id: &str| BasketItem {
            id: id.into(),
            kind: "Playlist".into(),
            ..BasketItem::default()
        };
        let key = |state: &Value, items: &[BasketItem], force| {
            Devices::read(state)
                .unwrap()
                .size_key(Some("s"), items, force)
        };
        let before = key(&state(), &[item("a")], false);
        let mut measured = item("a");
        measured.size_bytes = 99;
        assert_eq!(before, key(&state(), &[measured], false));
        assert_ne!(before, key(&state(), &[item("b")], false));
        assert_ne!(before, key(&state(), &[item("a")], true));
        for field in [
            "plannedProfileRevision",
            "last_sync_at",
            "transcoding_profile_id",
        ] {
            let mut other = state();
            other["currentDevice"][field] = "other".into();
            assert_ne!(before, key(&other, &[item("a")], false), "{field}");
        }
    }
}
