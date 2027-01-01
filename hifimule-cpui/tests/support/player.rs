//! The made-up player: what is queued and playing, the outputs, and what was saved of it. The
//! shapes are the daemon's.
// The made-up daemon among the examples needs only a part of it.
#![allow(dead_code)]

use chrono::{Local, TimeZone};
use serde_json::{Value, json};

/// An id in the form the daemon gives them.
pub fn uuid(n: u64) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

/// Nine o'clock wherever the tests run: dates are shown in local time.
fn morning() -> String {
    let morning = Local.with_ymd_and_hms(2026, 2, 3, 9, 0, 0);
    morning.unwrap().to_rfc3339()
}

#[derive(Clone)]
pub struct Entry {
    pub occurrence: String,
    pub server: String,
    pub track: String,
    pub title: String,
    pub artist: String,
}

pub fn entry(n: usize) -> Entry {
    Entry {
        occurrence: uuid(1000 + n as u64),
        server: "portable-1".into(),
        track: format!("track{n}"),
        title: format!("Song {n}"),
        artist: "Band".into(),
    }
}

impl Entry {
    fn source(&self) -> Value {
        json!({ "serverId": self.server, "trackId": self.track })
    }
}

pub struct Player {
    pub instance: String,
    pub session: String,
    pub revision: u64,
    pub sequence: u64,
    pub generation: u64,
    pub kind: &'static str,
    pub queue: Vec<Entry>,
    /// The place in the queue of the one selected.
    pub current: Option<usize>,
    pub preview: Option<Entry>,
    pub state: &'static str,
    pub position: u64,
    pub duration: Option<u64>,
    pub outputs: Vec<Value>,
    pub output: Option<String>,
    pub radio: Value,
    /// Put over what is told of the session.
    pub over: Value,
    pub preference: Value,
    pub likes: bool,
    pub reports: Vec<Value>,
    pub config: Value,
    /// What was saved: what is told of each, and what is in it.
    pub snapshots: Vec<(Value, Vec<Value>)>,
    pub limitations: Vec<Value>,
    pub playlist_exports: Vec<Value>,
    pub basket_exports: Vec<Value>,
    pub made: u64,
}

pub fn output(id: &str, name: &str) -> Value {
    json!({
        "outputId": id, "displayName": name, "detail": "Built in", "backend": "coreaudio",
        "available": true, "isDefault": id == "speakers", "identityConfidence": "stable",
        "isVirtual": false,
    })
}

impl Default for Player {
    fn default() -> Player {
        Player {
            instance: uuid(1),
            session: uuid(2),
            revision: 1,
            sequence: 1,
            generation: 1,
            kind: "manual",
            queue: Vec::new(),
            current: None,
            preview: None,
            state: "idle",
            position: 0,
            duration: Some(180_000),
            outputs: vec![output("speakers", "Speakers"), output("dac", "DAC")],
            output: Some("speakers".into()),
            radio: Value::Null,
            over: json!({}),
            preference: "neutral".into(),
            likes: true,
            reports: Vec::new(),
            config: json!({
                "schemaVersion": 1, "sources": [], "ordering": ["random"], "seed": 7,
                "maxTracks": 16,
            }),
            snapshots: Vec::new(),
            limitations: Vec::new(),
            playlist_exports: Vec::new(),
            basket_exports: Vec::new(),
            made: 5000,
        }
    }
}

/// Puts what `over` says in place of what `value` says.
fn put(value: &mut Value, over: &Value) {
    match (value, over) {
        (Value::Object(fields), Value::Object(over)) => {
            for (name, over) in over {
                put(fields.entry(name.clone()).or_insert(Value::Null), over);
            }
        }
        (value, over) => *value = over.clone(),
    }
}

impl Player {
    /// Plays the one at `current` of a queue `count` long.
    pub fn playing(count: usize, current: usize) -> Player {
        Player {
            queue: (0..count).map(entry).collect(),
            current: Some(current),
            state: "playing",
            position: 30_000,
            ..Player::default()
        }
    }

    pub fn changed(&mut self) {
        self.sequence += 1;
    }

    fn requeued(&mut self) {
        self.revision += 1;
        self.changed();
    }

    fn id(&mut self) -> String {
        self.made += 1;
        uuid(self.made)
    }

    fn status(&self) -> &'static str {
        match self.state {
            "playing" => "active",
            "buffering" => "loading",
            "idle" if self.current.is_some() => "stopped",
            other => other,
        }
    }

    fn selected(&self) -> Value {
        let mut outputs = self.outputs.iter();
        let selected = outputs.find(|output| output["outputId"].as_str() == self.output.as_deref());
        selected.cloned().unwrap_or(Value::Null)
    }

    pub fn session(&self) -> Value {
        let main = self.current.map(|current| (current, &self.queue[current]));
        let playing = self.preview.as_ref().or(main.map(|(_, entry)| entry));
        let mut session = json!({
            "schemaVersion": 1, "instanceId": self.instance, "sessionId": self.session,
            "queueRevision": self.revision.to_string(),
            "stateSequence": self.sequence.to_string(),
            "generationId": self.generation.to_string(),
            "mode": if self.preview.is_some() { "preview" } else { "main" },
            "queueKind": self.kind,
            "state": self.state, "positionMs": self.position,
            "totalOccurrenceCount": self.queue.len(), "occurrences": [], "nextCursor": null,
            "current": playing.map(|entry| {
                json!({ "occurrenceId": entry.occurrence, "source": entry.source() })
            }),
            "mainCurrent": main.map(|(ordinal, entry)| json!({
                "occurrenceId": entry.occurrence, "ordinal": ordinal, "source": entry.source(),
                "availability": "unknown",
            })),
            "preview": self.preview.as_ref().map(|_| json!({
                "auditionId": uuid(3), "hasMainSession": main.is_some(),
            })),
            "playback": {
                "status": self.status(),
                "canGoNext": self.current.is_some_and(|current| current + 1 < self.queue.len()),
                "canGoBack": self.current.is_some(), "durationMs": self.duration,
                "metadata": playing.map(|entry| json!({
                    "source": entry.source(), "title": entry.title, "artist": entry.artist,
                })),
                "seek": { "available": self.current.is_some() },
            },
            "output": {
                "revision": "1", "selected": self.selected(), "active": null,
                "status": if self.output.is_some() { "available" } else { "unselected" },
            },
        });
        if !self.radio.is_null() {
            session["radio"] = self.radio.clone();
        }
        put(&mut session, &self.over);
        session
    }

    fn page(&self, params: &Value) -> Value {
        let current = self.current.map_or(0, |current| current + 1);
        let section = params["section"].as_str().unwrap();
        let range = match section {
            "upcoming" => current..self.queue.len(),
            "history" => 0..current.saturating_sub(1),
            _ => 0..self.queue.len(),
        };
        let all = &self.queue[range.clone()];
        let limit = params["limit"].as_u64().unwrap() as usize;
        let around = params["aroundOccurrenceId"].as_str();
        let around = around.map(|id| all.iter().position(|entry| entry.occurrence == id));
        let from = match (params["cursor"].as_str(), around) {
            (Some(cursor), _) => cursor.parse().unwrap(),
            (None, Some(place)) => place.expect("an occurrence of the section") / limit * limit,
            (None, None) => 0,
        };
        let to = all.len().min(from + limit);
        let ids = |entries: &[Entry]| -> Vec<String> {
            entries
                .iter()
                .map(|entry| entry.occurrence.clone())
                .collect()
        };
        json!({
            "occurrences": all[from..to].iter().enumerate().map(|(i, entry)| json!({
                "occurrenceId": entry.occurrence, "ordinal": range.start + from + i,
                "source": entry.source(), "availability": "unknown",
            })).collect::<Vec<_>>(),
            "nextCursor": (to < all.len()).then(|| to.to_string()),
            "totalOccurrenceCount": self.queue.len(), "section": section,
            "sectionCount": all.len(),
            "mainCurrentOccurrenceId": self.current.map(|current| &self.queue[current].occurrence),
            "precedingOccurrenceId": from.checked_sub(1).map(|before| &all[before].occurrence),
            "followingOccurrenceIds": ids(&all[to..all.len().min(to + 2)]),
            "endOfSection": to == all.len(),
        })
    }

    fn apply(&mut self, operation: &Value) {
        match operation["type"].as_str().unwrap() {
            "playTrack" => {
                let source = &operation["source"];
                let id = self.id();
                self.queue = vec![Entry {
                    occurrence: id,
                    server: source["serverId"].as_str().unwrap().into(),
                    track: source["trackId"].as_str().unwrap().into(),
                    title: "Asked for".into(),
                    artist: "Band".into(),
                }];
                self.current = Some(0);
                self.state = "playing";
                self.generation += 1;
            }
            "appendQueue" => {
                for source in operation["sources"].as_array().unwrap() {
                    let id = self.id();
                    self.queue.push(Entry {
                        occurrence: id,
                        server: source["serverId"].as_str().unwrap().into(),
                        track: source["trackId"].as_str().unwrap().into(),
                        title: "Added".into(),
                        artist: "Band".into(),
                    });
                }
            }
            "removeUpcoming" => {
                let ids = operation["occurrenceIds"].as_array().unwrap();
                self.queue
                    .retain(|entry| !ids.contains(&json!(entry.occurrence)));
            }
            "moveUpcoming" => {
                let place = |queue: &[Entry], id: &Value| {
                    queue
                        .iter()
                        .position(|entry| id == &json!(entry.occurrence))
                };
                let from = place(&self.queue, &operation["occurrenceId"]).unwrap();
                let moved = self.queue.remove(from);
                let to = place(&self.queue, &operation["beforeOccurrenceId"]);
                self.queue.insert(to.unwrap_or(self.queue.len()), moved);
            }
            other => panic!("unexpected {other}"),
        }
        self.requeued();
    }

    fn control(&mut self, action: &str) {
        match action {
            "pause" => self.state = "paused",
            "resume" | "retry" => self.state = "playing",
            "stop" => {
                self.generation += 1;
                self.state = "idle";
                self.position = 0;
            }
            "next" | "back" => {
                let step = if action == "next" { 1 } else { -1 };
                self.current = self.current.map(|current| {
                    let last = self.queue.len() as isize - 1;
                    (current as isize + step).clamp(0, last) as usize
                });
                self.generation += 1;
                self.position = 0;
            }
            "returnToSession" => {
                self.preview = None;
                self.generation += 1;
            }
            other => panic!("unexpected {other}"),
        }
        self.changed();
    }

    pub fn save(&mut self, name: &str, operation: &str) -> Value {
        let id = self.id();
        let header = json!({
            "snapshotId": id, "operationId": operation, "name": name,
            "createdAt": morning(), "logicalSessionId": self.session,
            "queueRevision": self.revision.to_string(),
            "mainOccurrenceId": self.current.map(|current| &self.queue[current].occurrence),
            "entryCount": self.queue.len().to_string(),
        });
        let entries = self.queue.iter().enumerate();
        let entries = entries.map(|(i, entry)| {
            json!({
                "ordinal": i.to_string(), "occurrenceId": entry.occurrence,
                "source": entry.source(), "title": entry.title, "artist": entry.artist,
                "album": "Album", "sourceLabel": "My music", "sourceIcon": "disc",
                "sourceAvailable": true,
            })
        });
        self.snapshots
            .insert(0, (header.clone(), entries.collect()));
        header
    }

    fn playlist_export(&self, params: &Value, status: &str, state: &str) -> Value {
        let count = self.queue.len();
        json!({
            "operationId": params.get("operationId"), "snapshotId": params["snapshotId"],
            "name": params["name"], "status": status, "createdAt": "2026-02-03T08:00:00Z",
            "parts": [{
                "serverId": "portable-1", "sourceLabel": "My music", "state": state,
                "expectedCount": count.to_string(),
                "confirmedCount": if state == "planned" { "0".into() } else { count.to_string() },
                "playlistId": null, "reason": null, "attempt": 0, "safeToRetry": false,
            }],
        })
    }

    /// `None` for a method nothing is made up for. All of it is told under `data`.
    pub fn answer(&mut self, method: &str, params: &Value) -> Option<Value> {
        assert!(
            !method.starts_with("playback.") || params["schemaVersion"] == 1,
            "{method}: {params}"
        );
        let answer = match method {
            "playback.getSession" => self.session(),
            "playback.control" => {
                assert_eq!(params["expectedGenerationId"], self.generation.to_string());
                self.control(params["action"].as_str().unwrap());
                json!({})
            }
            "playback.seek" => {
                assert_eq!(params["expectedGenerationId"], self.generation.to_string());
                self.position = params["positionMs"].as_u64().unwrap();
                self.generation += 1;
                self.changed();
                self.session()
            }
            "playback.listOutputs" => json!({
                "instanceId": self.instance, "outputRevision": "1", "outputs": self.outputs,
                "output": self.session()["output"],
            }),
            "playback.selectOutput" => {
                self.output = params["outputId"].as_str().map(str::to_owned);
                self.changed();
                self.session()
            }
            "playback.listLiveReports" => json!({ "reports": self.reports }),
            "playback.getFeedback" => json!({
                "schemaVersion": 1, "target": self.target(), "preference": self.preference,
                "capabilities": {
                    "like": self.likes, "dislike": self.likes, "clear": self.likes,
                },
                "readStatus": if self.likes { "known" } else { "unsupported" },
                "operation": null, "rejected": false,
            }),
            "playback.setFeedback" => {
                self.preference = params["value"].clone();
                json!({
                    "operationId": params["operationId"], "sequence": "1", "status": "confirmed",
                    "target": self.target(), "requestedValue": params["value"],
                })
            }
            "playback.describeOccurrences" => {
                let ids = params["occurrenceIds"].as_array().unwrap();
                let queued = self.queue.iter();
                json!({ "occurrences": queued
                    .filter(|entry| ids.contains(&json!(entry.occurrence)))
                    .map(|entry| json!({
                        "occurrenceId": entry.occurrence, "source": entry.source(),
                        "title": entry.title, "artist": entry.artist, "album": null,
                        "durationMs": 180_000, "status": "available",
                    })).collect::<Vec<_>>() })
            }
            "playback.listOccurrences" => {
                assert_eq!(params["expectedQueueRevision"], self.revision.to_string());
                let main = self.current.map(|current| &self.queue[current].occurrence);
                assert_eq!(params["expectedMainOccurrenceId"], json!(main));
                self.page(params)
            }
            "playback.applySession" => {
                assert_eq!(params["expectedQueueRevision"], self.revision.to_string());
                self.apply(&params["operation"]);
                json!({})
            }
            "playback.playAlbum" | "playback.playPlaylist" | "playback.playEpisode" => {
                self.queue = (0..3).map(entry).collect();
                (self.current, self.state, self.kind) = (Some(0), "playing", "album");
                self.generation += 1;
                self.requeued();
                json!({})
            }
            "playback.previewTrack" => {
                let mut heard = entry(77);
                heard.track = params["source"]["trackId"].as_str().unwrap().into();
                self.preview = Some(heard);
                self.state = "playing";
                self.generation += 1;
                self.changed();
                json!({})
            }
            "playback.getSelectionConfig" => self.config.clone(),
            "playback.saveSelectionConfig" => {
                self.config = params.clone();
                json!({ "saved": true })
            }
            "playback.startSelection" => {
                self.session = self.id();
                self.queue = (0..4).map(entry).collect();
                (self.current, self.state, self.kind) = (Some(0), "playing", "radio");
                self.radio = json!({
                    "logicalId": uuid(4), "center": null, "status": "ready", "reason": null,
                    "cycle": 1,
                });
                self.generation += 1;
                self.requeued();
                json!({ "started": true })
            }
            "playback.cancelSelectionStart" => json!({ "cancelled": true }),
            "playback.selectionOptions" => {
                let query = params["query"].as_str().unwrap().to_lowercase();
                let offset = params["offset"].as_u64().unwrap() as usize;
                let kind = params["kind"].as_str().unwrap();
                let names = (0..5).map(|i| (format!("{kind}{i}"), format!("The {kind} {i}")));
                let found: Vec<Value> = names
                    .filter(|(_, name)| name.to_lowercase().contains(&query))
                    .map(|(id, name)| json!({ "id": id, "name": name }))
                    .collect();
                let chosen = params["ref"].as_str();
                let page: Vec<_> = found.iter().skip(offset).take(3).collect();
                json!({
                    "supported": true, "options": page, "hasMore": offset + 3 < found.len(),
                    "selected": chosen
                        .map(|id| json!({ "id": id, "name": format!("Chosen {id}") })),
                })
            }
            "playback.saveSnapshot" => {
                if self.current.is_none() {
                    json!({ "status": "empty", "reason": "noMainSelection" })
                } else {
                    let name = params["name"].as_str().unwrap();
                    let saved = self.save(name, params["operationId"].as_str().unwrap());
                    json!({ "status": "saved", "snapshot": saved })
                }
            }
            "playback.listSnapshots" => {
                let from = params["cursor"]
                    .as_str()
                    .map_or(0, |at| at.parse().unwrap());
                let to = from + params["limit"].as_u64().unwrap() as usize;
                let headers = self.snapshots.iter().map(|(header, _)| header);
                json!({
                    "snapshots": headers.skip(from).take(to - from).collect::<Vec<_>>(),
                    "nextCursor": (to < self.snapshots.len()).then(|| to.to_string()),
                })
            }
            "playback.getSnapshot" => {
                let mut headers = self.snapshots.iter().map(|(header, _)| header);
                headers
                    .find(|header| header["operationId"] == params["operationId"])?
                    .clone()
            }
            "playback.listSnapshotEntries" => {
                let mut saved = self.snapshots.iter();
                let (header, entries) =
                    saved.find(|(header, _)| header["snapshotId"] == params["snapshotId"])?;
                let from = params["cursor"]
                    .as_str()
                    .map_or(0, |at| at.parse().unwrap());
                let to = entries.len().min(from + 50);
                json!({
                    "snapshotId": header["snapshotId"], "entries": entries[from..to],
                    "nextCursor": (to < entries.len()).then(|| to.to_string()),
                    "totalCount": entries.len().to_string(),
                })
            }
            "playback.planSnapshotPlaylistExport" => {
                self.playlist_export(params, "planned", "planned")
            }
            "playback.startSnapshotPlaylistExport" => {
                let running = self.playlist_export(params, "running", "creating");
                self.playlist_exports.insert(0, running.clone());
                running
            }
            "playback.getSnapshotPlaylistExport"
            | "playback.retrySnapshotPlaylistExport"
            | "playback.reconcileSnapshotPlaylistExport" => {
                let export = &mut self.playlist_exports[0];
                export["status"] = "succeeded".into();
                export["parts"][0]["state"] = "succeeded".into();
                export["parts"][0]["safeToRetry"] = false.into();
                export.clone()
            }
            "playback.listSnapshotPlaylistExports" => json!(self.playlist_exports),
            "playback.planSnapshotBasketExport" => json!({
                "snapshotId": params["snapshotId"], "targetDeviceId": params["targetDeviceId"],
                "targetName": "Player", "targetIcon": null, "action": params["action"],
                "targetConnectionRevision": "5", "observedBasketHash": "before",
                "snapshotEntryCount": self.queue.len().to_string(),
                "projectedEntryCount": self.queue.len().to_string(),
                "faithful": self.limitations.is_empty(), "limitations": self.limitations,
            }),
            "playback.listSnapshotBasketExports" => json!(self.basket_exports),
            "playback.recoverSnapshotBasketExport" => {
                let export = &mut self.basket_exports[0];
                export["state"] = "failed".into();
                export.clone()
            }
            _ => return None,
        };
        Some(json!({ "data": answer }))
    }

    pub fn target(&self) -> Value {
        let session = self.session();
        let logical = &session["radio"]["logicalId"];
        json!({
            "sessionId": session["sessionId"],
            "logicalSessionId": if logical.is_null() { &session["sessionId"] } else { logical },
            "occurrenceId": session["current"]["occurrenceId"],
            "source": session["current"]["source"],
        })
    }
}
