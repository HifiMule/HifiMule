//! The made-up devices: which are there, and what each holds. The shapes are the daemon's.
// The made-up daemon among the examples needs only a part of it.
#![allow(dead_code)]

use std::collections::HashMap;

use serde_json::{Value, json};

pub const GIB: u64 = 1 << 30;

pub struct Devices {
    pub connected: Vec<Value>,
    /// Path of the one chosen.
    pub selected: Option<String>,
    /// Id and name of those not set up yet.
    pub pending: Vec<(String, String)>,
    /// Ids of those among them that are iPods.
    pub apples: Vec<String>,
    /// By device id: the items, and how often they were saved.
    pub baskets: HashMap<String, (Vec<Value>, u64)>,
    pub total: u64,
    pub free: u64,
    pub dirty: bool,
    pub auto_sync: bool,
    pub pipelines: Value,
    pub issues: Vec<Value>,
    pub revision: u64,
    /// Put over what is told of the device chosen.
    pub current: Value,
    pub profiles: Vec<Value>,
    /// Looks through the music of a device that is set up.
    pub scans: bool,
    /// Put over the plan of the next sync.
    pub plan: Value,
    /// What cannot be synced, told in pages of two.
    pub blocked: Vec<Value>,
    /// The sync under way or done last, and whether one prepares itself.
    pub operation: Option<Value>,
    pub preparing: bool,
    /// When, in seconds since 1970.
    pub synced_at: Option<u64>,
    /// Files that are recorded but missing, and those that are there but not recorded.
    pub missing: Vec<Value>,
    pub orphaned: Vec<Value>,
}

/// A file as the repair names it.
pub fn file(id: &str) -> Value {
    json!({ "jellyfinId": id, "name": format!("Song {id}"),
            "localPath": format!("Music/Band/{id}.mp3"), "album": null, "artist": null })
}

/// A profile as it is stored.
pub fn profile(id: &str, name: &str, ownership: &str) -> Value {
    json!({
        "id": id, "name": name, "description": format!("About {name}"),
        "ownership": ownership, "revision": 1, "aliases": [],
        "defaultMusicFolder": null, "defaultPlaylistFolder": null,
        "defaultAudiobookFolder": null, "defaultPodcastFolder": null,
        "defaultFolderArtwork": false, "defaultRockbox": null, "deviceProfile": null,
    })
}

fn profiles() -> Vec<Value> {
    let mut garmin = profile("garmin", "Garmin", "system");
    garmin["defaultMusicFolder"] = "Music".into();
    garmin["defaultPlaylistFolder"] = "Lists".into();
    garmin["defaultFolderArtwork"] = true.into();
    let passthrough = profile("passthrough", "Passthrough", "system");
    vec![passthrough, garmin, profile("mine", "Mine", "custom")]
}

/// A device that is set up, at `/{id}`.
pub fn device(id: &str, name: &str) -> Value {
    json!({
        "path": format!("/{id}"), "deviceId": id, "name": name, "icon": "usb-drive",
        "managedPaths": ["Music"], "audiobookPath": null, "podcastPath": null,
        "playlistPath": null, "transcodingProfileId": "passthrough",
        "reconcileBeforeSync": false, "folderArtwork": { "enabled": false, "maxSize": 512 },
        "rockbox": null, "deviceClass": "msc",
        "mode": "default", "isAppleDevice": false, "appleModel": null,
    })
}

impl Default for Devices {
    fn default() -> Devices {
        Devices {
            connected: vec![device("player", "Player")],
            selected: Some("/player".into()),
            pending: Vec::new(),
            apples: Vec::new(),
            baskets: HashMap::new(),
            total: 64 * GIB,
            free: 40 * GIB,
            dirty: false,
            auto_sync: false,
            pipelines: json!({}),
            issues: Vec::new(),
            revision: 1,
            current: json!({}),
            profiles: profiles(),
            scans: false,
            plan: json!({}),
            blocked: Vec::new(),
            operation: None,
            preparing: false,
            synced_at: None,
            missing: Vec::new(),
            orphaned: Vec::new(),
        }
    }
}

impl Devices {
    /// Plugs in a second device, which the daemon then selects by itself.
    pub fn plug_in(&mut self, id: &str, name: &str) {
        self.connected.push(device(id, name));
        self.selected = Some(format!("/{id}"));
        self.revision += 1;
    }

    fn chosen(&self) -> Option<&Value> {
        let path = self.selected.as_deref()?;
        self.connected.iter().find(|device| device["path"] == path)
    }

    fn id(&self) -> Option<String> {
        self.chosen()?["deviceId"].as_str().map(str::to_owned)
    }

    fn hash(&self, id: &str) -> String {
        let saves = self.baskets.get(id).map_or(0, |(_, saves)| *saves);
        format!("{id}-{saves}")
    }

    fn running(&self) -> Option<&Value> {
        let operation = self.operation.as_ref()?;
        (operation["status"] == "running").then_some(&operation["id"])
    }

    /// Changes what is told of the sync under way.
    pub fn progress(&mut self, more: Value) {
        if more["status"] == "complete" {
            self.dirty = false;
        }
        let operation = self.operation.get_or_insert_with(|| {
            json!({
                "id": "op", "status": "running", "startedAt": "2026-01-01T00:00:00Z",
                "currentFile": null, "bytesCurrent": 0, "bytesTotal": 0, "bytesTransferred": 0,
                "totalBytes": 0, "filesCompleted": 0, "filesTotal": 0, "errors": [],
                "warnings": [],
            })
        });
        operation
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
    }

    /// What the daemon adds to its state.
    pub fn state(&self) -> Value {
        let current = self.chosen().map(|device| {
            let mut current = json!({
                "device_id": device["deviceId"], "name": device["name"], "icon": device["icon"],
                "managed_paths": device["managedPaths"], "last_sync_at": self.synced_at,
                "transcoding_profile_id": device["transcodingProfileId"],
                "last_synced_transcoding_profile_id": null, "transcoding_profile_dirty": false,
                "reconcileBeforeSync": device["reconcileBeforeSync"],
                "folderArtwork": device["folderArtwork"], "rockbox": device["rockbox"],
                "syncedItemCount": 0, "registeredOnHost": true,
                "syncedByteTotals": { "selectedBytes": 0, "autofillBytes": 0 },
            });
            let more = self.current.as_object().unwrap().clone();
            current.as_object_mut().unwrap().extend(more);
            current
        });
        let mut places = vec![json!({
            "kind": "playback", "id": "playback", "selected": self.selected.is_none(),
        })];
        places.extend(self.connected.iter().map(|device| {
            json!({
                "kind": "device", "path": device["path"], "deviceId": device["deviceId"],
                "name": device["name"], "icon": device["icon"],
                "selected": device["path"].as_str() == self.selected.as_deref(),
            })
        }));
        places.extend(self.pending.iter().map(|(id, name)| {
            json!({ "kind": "pendingDevice", "pendingId": id, "name": name, "selected": false })
        }));
        let pending = self.pending.iter().map(|(id, name)| {
            json!({ "pendingId": id, "name": name, "isAppleDevice": self.apples.contains(id), "appleModel": null })
        });
        json!({
            "pendingDevices": pending.collect::<Vec<_>>(),
            "currentDevice": current, "dirtyManifest": self.dirty,
            "autoSyncOnConnect": self.auto_sync,
            "autoFill": { "enabled": false, "maxBytes": null, "pipelines": self.pipelines },
            "activeOperationId": self.running(), "syncPipelineActive": self.preparing,
            "connectedDevices": self.connected, "selectedDevicePath": self.selected,
            "destinationRevision": self.revision.to_string(), "destinations": places,
            "deviceDiscoveryIssues": self.issues,
            "pendingDeviceFriendlyName": self.pending.first().map(|(_, name)| name),
        })
    }

    /// Sets the basket of a device, and returns what now stands for it.
    pub fn put(&mut self, id: &str, items: Vec<Value>) -> Value {
        let basket = self.baskets.entry(id.to_owned()).or_default();
        *basket = (items, basket.1 + 1);
        json!(self.hash(id))
    }

    pub fn answer(&mut self, method: &str, params: &Value) -> Option<Value> {
        Some(match method {
            "destination.select" => {
                self.selected = params["path"].as_str().map(str::to_owned);
                self.revision += 1;
                json!({})
            }
            "manifest_get_basket" => {
                let id = self.id();
                let items = id.as_ref().and_then(|id| self.baskets.get(id));
                json!({
                    "basketItems": items.map_or(json!([]), |(items, _)| json!(items)),
                    "targetDeviceId": id, "basketHash": id.as_ref().map(|id| self.hash(id)),
                })
            }
            "manifest_save_basket" => {
                let id = params["targetDeviceId"].as_str().unwrap().to_owned();
                assert_eq!(
                    params["expectedBasketHash"],
                    self.hash(&id),
                    "the basket saved last"
                );
                let items = params["basketItems"].as_array().unwrap().clone();
                for item in &items {
                    // The daemon refuses items without these.
                    for field in ["childCount", "sizeTicks", "sizeBytes"] {
                        assert!(item[field].is_i64() || item[field].is_u64(), "{item}");
                    }
                }
                let basket = self.baskets.entry(id.clone()).or_default();
                *basket = (items.clone(), basket.1 + 1);
                json!({ "basketItems": items, "targetDeviceId": id, "basketHash": self.hash(&id) })
            }
            "basket.estimate" => {
                let items = params["basketItems"].as_array().unwrap().iter();
                let items: Vec<Value> = items
                    .map(|item| {
                        let tracks = item["childCount"].as_u64().unwrap().max(1);
                        let bytes = tracks * (8 << 20);
                        json!({
                            "id": item["id"], "serverId": item["serverId"], "childCount": tracks,
                            "sizeTicks": tracks * 1_800_000_000, "sizeBytes": bytes,
                            "plannedBytes": bytes, "expectedBytes": bytes, "reserveBytes": 0,
                        })
                    })
                    .collect();
                let sum = |field: &str| -> u64 {
                    items.iter().map(|item| item[field].as_u64().unwrap()).sum()
                };
                json!({
                    "targetDeviceId": params["targetDeviceId"],
                    "selectedBytes": sum("plannedBytes"), "expectedBytes": sum("plannedBytes"),
                    "reserveBytes": 0, "trackCount": sum("childCount"), "items": items,
                })
            }
            "device_get_storage_info" => self.selected.as_ref().map_or(Value::Null, |path| {
                json!({
                    "totalBytes": self.total, "freeBytes": self.free,
                    "usedBytes": self.total - self.free, "devicePath": path,
                })
            }),
            "device_list_root_folders" => match self.chosen() {
                None if self.pending.is_empty() => Value::Null,
                None => json!({
                    "deviceName": self.pending[0].1, "devicePath": "/new", "hasManifest": false,
                    "folders": [], "managedCount": 0, "unmanagedCount": 0,
                }),
                Some(device) => json!({
                    "deviceName": device["name"], "devicePath": device["path"],
                    "hasManifest": true, "managedCount": 1, "unmanagedCount": 1,
                    "folders": [
                        { "name": "Music", "relativePath": "Music", "isManaged": true },
                        { "name": "Photos", "relativePath": "Photos", "isManaged": false },
                    ],
                }),
            },
            "device_set_auto_sync_on_connect" => {
                self.auto_sync = params["enabled"].as_bool().unwrap();
                json!({})
            }
            "autoFill.setPipeline" => {
                let server = params["serverId"].as_str().unwrap();
                self.pipelines[server] = params["pipeline"].clone();
                json!({})
            }
            "get_credentials" => json!({ "userId": "ann-id", "url": "https://media.example.com" }),
            "device_profiles.list" => json!(self.profiles),
            "device_profiles.constraints" => json!({
                "fields": {}, "codecs": {},
                "covers": {
                    "sizes": [128, 256, 512, 1024], "converting": 128, "originals": 0,
                    "thumbnail": 512,
                },
            }),
            "device_profiles.get" => {
                let mut profiles = self.profiles.iter();
                let mut profile = profiles
                    .find(|profile| profile["id"] == params["id"])
                    .unwrap()
                    .clone();
                profile["usage"] = json!([]);
                profile
            }
            "device_profiles.create" | "device_profiles.clone" => {
                let mut profile = params["profile"].clone();
                profile["id"] = "made".into();
                profile["revision"] = 1.into();
                self.profiles.push(profile.clone());
                profile
            }
            "device_profiles.update" => {
                let mut profile = params["profile"].clone();
                let mut profiles = self.profiles.iter_mut();
                let known = profiles.find(|known| known["id"] == profile["id"]).unwrap();
                assert_eq!(params["revision"], known["revision"]);
                profile["revision"] = (known["revision"].as_u64().unwrap() + 1).into();
                *known = profile.clone();
                profile
            }
            "device_initialize" => {
                assert_eq!(
                    params["observedDestinationRevision"],
                    self.revision.to_string()
                );
                self.pending.retain(|(id, _)| params["pendingId"] != **id);
                self.connected
                    .push(device("new", params["name"].as_str().unwrap()));
                self.selected = Some("/new".into());
                self.revision += 1;
                json!({ "status": "success", "data": {
                    "deviceId": "new", "musicScanWarning": null,
                    "musicScanId": self.scans.then_some("scan"),
                } })
            }
            "device.update_manifest" => {
                let id = self.id();
                assert_eq!(
                    params["deviceId"].as_str(),
                    id.as_deref(),
                    "the device chosen"
                );
                let mut devices = self.connected.iter_mut();
                let device = devices.find(|device| device["deviceId"] == params["deviceId"]);
                let device = device.unwrap();
                let moved = params["musicFolderPath"] != device["managedPaths"][0];
                device["name"] = params["name"].clone();
                device["icon"] = params["icon"].clone();
                device["transcodingProfileId"] = params["transcodingProfileId"].clone();
                device["managedPaths"] = json!([params["musicFolderPath"]]);
                json!({ "status": "success", "relocationRequired": moved })
            }
            "device.confirm_passthrough_profile" => {
                self.current = json!({});
                json!(true)
            }
            "device.music_scan_status" => json!({ "scanned": 3, "total": 12, "running": true }),
            "device.music_scan_cancel" => json!({ "cancelled": true, "committed": false }),
            "device.music_scan_start" => {
                let found = json!({
                    "id": "found", "name": "Found", "type": "MusicAlbum",
                    "serverId": "portable-1", "childCount": 9, "sizeTicks": 0, "sizeBytes": 0,
                });
                self.baskets.insert("new".into(), (vec![found], 1));
                json!({ "imported": 9, "unmatched": 2, "ambiguous": 0, "incompatible": 1 })
            }
            "sync_prepare" => {
                let mut plan = json!({
                    "planId": "plan", "addsCount": 1, "deletesCount": 0, "idChangesCount": 0,
                    "blockedCount": self.blocked.len(), "playlistsCount": 0, "unchanged": 0,
                    "totalBytes": 1000, "destructiveCleanupCount": 0,
                    "destructiveCleanupThreshold": 10, "changeReasons": [], "selectedBytes": 1000,
                    "selectedExpectedBytes": 1000, "selectedReserveBytes": 0,
                    "availableBytes": self.free, "outputSizeEstimated": false,
                });
                plan.as_object_mut()
                    .unwrap()
                    .extend(self.plan.as_object().unwrap().clone());
                plan
            }
            "sync_plan_details" => {
                assert_eq!(params["planId"], "plan");
                let offset = params["offset"].as_u64().unwrap() as usize;
                let end = (offset + 2).min(self.blocked.len());
                json!({ "items": self.blocked[offset..end], "total": self.blocked.len(),
                        "nextOffset": (end < self.blocked.len()).then_some(end) })
            }
            "sync_plan_discard" => {
                assert_eq!(params["planId"], "plan");
                json!(true)
            }
            "sync_execute" => {
                self.operation = None;
                // Until everything is written.
                self.dirty = true;
                self.progress(json!({}));
                json!({ "operationId": "op" })
            }
            "sync_get_operation_status" => self.operation.clone().unwrap(),
            "sync_cancel" => {
                assert_eq!(
                    params["operationId"].as_str(),
                    self.running().and_then(Value::as_str)
                );
                self.progress(json!({ "status": "cancelled" }));
                json!({ "cancelled": true })
            }
            "manifest_get_discrepancies" => {
                json!({ "missing": self.missing, "orphaned": self.orphaned })
            }
            "manifest_prune" => {
                let ids = params["itemIds"].as_array().unwrap();
                self.missing
                    .retain(|file| !ids.contains(&file["jellyfinId"]));
                json!({ "removed": ids.len() })
            }
            "manifest_relink" => {
                self.missing
                    .retain(|file| file["jellyfinId"] != params["jellyfinId"]);
                self.orphaned
                    .retain(|file| file["localPath"] != params["newLocalPath"]);
                json!({ "success": true })
            }
            "manifest_clear_dirty" => {
                self.dirty = false;
                json!({ "success": true })
            }
            _ => return None,
        })
    }
}
