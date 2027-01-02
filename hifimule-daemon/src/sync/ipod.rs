//! The end of a sync of an iPod: its playlists and its music database, which take the place of playlist files.
use super::*;
use crate::device::apple_covers::{Covers, Found, Plan, Wanted};
use crate::device::{PlaylistManifestEntry, SyncManifestSession};
use apple_sync::{PlannedPlaylist, Session};
use futures::StreamExt;

/// What the end of a sync needs to know about it.
pub(super) struct Finish<'a> {
    pub plan: &'a crate::sync_plan::SyncPlan,
    pub target: &'a SyncTarget,
    pub devices: &'a crate::device::DeviceManager,
    pub operations: &'a SyncOperationManager,
    pub operation: &'a str,
    pub checkpoint: &'a SyncManifestSession,
    /// The server of items that name none, and the others by their id.
    pub provider: Option<&'a Arc<dyn MediaProvider>>,
    pub providers: &'a HashMap<String, Arc<dyn MediaProvider>>,
}

/// How many covers are asked for at once.
const AT_ONCE: usize = 4;
/// After so many failures in a row that took this long, a server is not asked any more.
const SILENCES: usize = 3;
const SILENCE: std::time::Duration = std::time::Duration::from_secs(2);

impl Finish<'_> {
    /// Also runs after errors and when cancelled: the files that were written should play. Then the playlists
    /// stay as they are.
    pub async fn run(&self, session: Session) -> Result<Vec<String>> {
        let device = &self.target.manifest.device_id;
        let connected = self.devices.get_sync_target_for_device(device).await;
        let connected = connected.context("The iPod was disconnected")?;
        anyhow::ensure!(
            connected.0 == self.target.path
                && connected.3 == self.target.observation
                && Arc::ptr_eq(&connected.2, &self.target.io),
            "The iPod was connected anew"
        );
        let manifest = self.devices.get_manifest_for_device(device).await;
        let manifest = manifest.context("The iPod was disconnected")?;
        let on_ipod = self.target.manifest.mode == crate::device::DeviceMode::Apple;
        let mut warnings = Vec::new();
        let (planned, records) = if self.operations.is_cancelled(self.operation).await {
            (None, None)
        } else if on_ipod {
            let (planned, new) = self.playlists(&manifest, &mut warnings)?;
            let mut kept = self.remove_playlist_files(&manifest, &mut warnings).await?;
            let ids: HashSet<_> = new.iter().map(|record| &record.jellyfin_id).collect();
            kept.retain(|record| !ids.contains(&record.jellyfin_id));
            kept.extend(new);
            // Recorded before they exist, so that none is left behind without being known.
            let mut all = kept.clone();
            let old = manifest.playlists.iter().filter(|old| {
                apple_sync::recorded_playlist(&old.filename).is_some()
                    && !kept.iter().any(|new| new.jellyfin_id == old.jellyfin_id)
            });
            all.extend(old.cloned());
            if all != manifest.playlists {
                self.checkpoint
                    .stage(0, |manifest| manifest.playlists = all)
                    .await?;
                self.checkpoint.flush_now().await?;
            }
            (Some(planned), Some(kept))
        } else {
            let mut kept = manifest.playlists.clone();
            kept.retain(|record| apple_sync::recorded_playlist(&record.filename).is_none());
            (Some(Vec::new()), Some(kept))
        };
        let known = manifest.clone();
        let updated =
            tokio::task::spawn_blocking(move || session.update(&known, planned.as_deref()));
        let updated = updated.await??;
        crate::daemon_log!(
            "[iPod] Music library: written={} described={}",
            updated.written,
            updated.tracks
        );
        if let Some(records) = records {
            self.checkpoint
                .stage(0, |manifest| manifest.playlists = records)
                .await?;
        }
        warnings.extend(updated.warnings);
        if on_ipod && !self.operations.is_cancelled(self.operation).await {
            // The music is in the library, and plays whatever happens here.
            match self.covers(manifest, updated.tracks > 0).await {
                Ok(more) => warnings.extend(more),
                Err(error) => warnings.push(format!(
                    "[iPod] The covers could not be completed. The next sync tries again: {error:#}"
                )),
            }
        }
        Ok(warnings)
    }

    /// Gives the tracks without a cover the one of their server. `is_new`: music was added.
    async fn covers(&self, manifest: DeviceManifest, is_new: bool) -> Result<Vec<String>> {
        let root = self.target.path.clone();
        let plan = tokio::task::spawn_blocking(move || Plan::new(&root, &manifest)).await??;
        let mut covers = match plan {
            Plan::Nothing => return Ok(Vec::new()),
            Plan::LeftOut(why) => {
                crate::daemon_log!("[iPod] No covers: {why}");
                // Told with new music only, not at each sync.
                let warning = is_new.then(|| format!("[iPod] The music has no covers: {why}."));
                return Ok(warning.into_iter().collect());
            }
            Plan::Covers(covers) => covers,
        };
        let wanted = std::mem::take(&mut covers.wanted);
        crate::daemon_log!("[iPod] {} tracks may need a cover", wanted.len());
        let server = super::covers::Covers::new(covers.size);
        let silent = Mutex::new(HashMap::new());
        let mut waiting = wanted.iter();
        let mut answers = futures::stream::FuturesOrdered::new();
        let (mut warnings, mut failed, mut changed) = (Vec::new(), Vec::new(), 0);
        loop {
            while answers.len() < AT_ONCE
                && let Some(wanted) = waiting.next()
            {
                answers.push_back(self.ask(&server, wanted, &silent));
            }
            let next = tokio::select! {
                next = answers.next() => next,
                _ = wait_for_operation_cancellation(self.operations, self.operation) => None,
            };
            let Some((wanted_track, found)) = next else {
                break;
            };
            let found = found.unwrap_or_else(|problem| {
                failed.extend(problem.map(|problem| (wanted_track, problem)));
                Found::Failed
            });
            if let Err(error) = covers.take(wanted_track, found) {
                failed.push((wanted_track, format!("{error:#}")));
            }
            match covers.is_part_complete(self.target.io.free_space().await?) {
                Some(false) => {}
                Some(true) => {
                    let result;
                    (covers, result) = write(covers).await?;
                    changed += result?;
                }
                None => {
                    covers.give_up(&wanted)?;
                    warnings.push(
                        "[iPod] There is no room left for more covers. The music is complete."
                            .to_owned(),
                    );
                    break;
                }
            }
        }
        changed += write(covers).await?.1?;
        crate::daemon_log!("[iPod] Covers: changed={changed} failed={}", failed.len());
        if let Some((first, problem)) = failed.first() {
            warnings.push(format!(
                "[iPod] The covers of {} tracks could not be had. The next sync tries again (first: '{}': {problem})",
                failed.len(),
                first.item.name
            ));
        }
        Ok(warnings)
    }

    /// Err: it failed, and why if that is worth telling.
    async fn ask<'w>(
        &self,
        server: &super::covers::Covers,
        wanted: &'w Wanted,
        silent: &Mutex<HashMap<Option<String>, usize>>,
    ) -> (&'w Wanted, Result<Found, Option<String>>) {
        (wanted, self.found(server, wanted, silent).await)
    }

    async fn found(
        &self,
        server: &super::covers::Covers,
        wanted: &Wanted,
        silent: &Mutex<HashMap<Option<String>, usize>>,
    ) -> Result<Found, Option<String>> {
        let id = &wanted.item.server_id;
        let Some(provider) = (match id {
            Some(id) => self.providers.get(id),
            None => self.provider,
        }) else {
            // Auto-sync knows only the selected one.
            return Err(None);
        };
        let silences = || {
            silent
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        };
        if silences().get(id).is_some_and(|count| *count >= SILENCES) {
            return Err(Some("the server does not answer".into()));
        }
        let asked = std::time::Instant::now();
        let found = server
            .ask_server(provider.as_ref(), &described(&wanted.item))
            .await;
        if found.is_ok() {
            silences().remove(id);
        } else if asked.elapsed() >= SILENCE {
            *silences().entry(id.clone()).or_default() += 1;
        }
        Ok(found.map_err(Some)?.map_or(Found::Nothing, Found::Cover))
    }

    fn playlists(
        &self,
        manifest: &DeviceManifest,
        warnings: &mut Vec<String>,
    ) -> Result<(Vec<PlannedPlaylist>, Vec<PlaylistManifestEntry>)> {
        let parts = &manifest.audiobook_exports.parts;
        let files: HashMap<_, _> = manifest
            .synced_items
            .iter()
            .map(|item| (item.jellyfin_id.as_str(), item.local_path.as_str()))
            .collect();
        let (mut planned, mut records) = (Vec::new(), Vec::new());
        for (ordinal, playlist) in self.plan.playlists.iter()?.enumerate() {
            let playlist = playlist?;
            let (mut track_ids, mut paths) = (Vec::new(), Vec::new());
            for track in self.plan.playlist_tracks(ordinal)? {
                let id = track?.jellyfin_id;
                let Some(path) = files.get(id.as_str()) else {
                    warnings.push(format!(
                        "[iPod] Track {id} is not on the device: left out of '{}'",
                        playlist.name
                    ));
                    continue;
                };
                match parts.get(*path) {
                    Some(parts) => paths.extend(parts.iter().map(|part| part.path.clone())),
                    None => paths.push((*path).to_owned()),
                }
                track_ids.push(id);
            }
            if track_ids.is_empty() {
                warnings.push(format!(
                    "[iPod] No track of playlist '{}' is on the device",
                    playlist.name
                ));
                continue;
            }
            let id = apple_sync::playlist_id(&playlist.jellyfin_id);
            let filename = apple_sync::playlist_record(id);
            let previous = manifest.playlists.iter().find(|old| {
                old.jellyfin_id == playlist.jellyfin_id
                    && old.filename == filename
                    && old.track_ids == track_ids
            });
            records.push(previous.cloned().unwrap_or_else(|| PlaylistManifestEntry {
                jellyfin_id: playlist.jellyfin_id.clone(),
                filename,
                track_count: track_ids.len() as u32,
                track_ids,
                last_modified: now_iso8601(),
            }));
            planned.push(PlannedPlaylist {
                id,
                name: playlist.name,
                files: paths,
            });
        }
        Ok((planned, records))
    }

    /// Removes those of another mode. Returns what could not be removed, to be tried again.
    async fn remove_playlist_files(
        &self,
        manifest: &DeviceManifest,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<PlaylistManifestEntry>> {
        let io = self.target.io.as_ref();
        let folder = manifest
            .resolved_playlist_path()
            .map(normalized_device_folder)
            .unwrap_or_default();
        let mut kept = Vec::new();
        for record in &manifest.playlists {
            if apple_sync::recorded_playlist(&record.filename).is_some() {
                continue;
            }
            let path = playlist_manifest_rel_path(&record.filename, &folder);
            validate_owned_manifest_delete_path(&self.target.path, &path, false)
                .map_err(anyhow::Error::msg)?;
            if let Err(error) = io.delete_file(&path).await
                && !is_missing_delete_error(&error)
            {
                warnings.push(format!(
                    "[iPod] The playlist file {path} could not be removed: {error}"
                ));
                kept.push(record.clone());
            }
        }
        if audiobook::needs_metadata_sync(manifest) {
            // Without books there are no playlists of books to keep.
            let none = DeviceManifest {
                synced_items: Vec::new(),
                ..manifest.clone()
            };
            let (path, operations) = (&self.target.path, self.operations);
            audiobook::reconcile_playlists(
                &none,
                io,
                path,
                false,
                operations,
                self.operation,
                self.checkpoint,
            )
            .await?;
        }
        Ok(kept)
    }
}

/// Takes the covers along, since writing them is slow.
async fn write(mut covers: Covers) -> Result<(Covers, Result<usize>)> {
    let work = move || {
        let result = covers.write();
        (covers, result)
    };
    Ok(tokio::task::spawn_blocking(work).await?)
}

/// What is known about an item of the device, for the search of its cover.
fn described(item: &crate::device::SyncedItem) -> SyncAddItem {
    SyncAddItem {
        artwork: None,
        source_audio: Default::default(),
        disc_number: None,
        duration_seconds: 0,
        media_role: item.media_role,
        jellyfin_id: item.jellyfin_id.clone(),
        name: item.name.clone(),
        album: item.album.clone(),
        artist: item.artist.clone(),
        album_artist: None,
        size_bytes: item.size_bytes,
        etag: item.etag.clone(),
        provider_album_id: item.provider_album_id.clone(),
        provider_content_type: item.provider_content_type.clone(),
        provider_suffix: item.provider_suffix.clone(),
        original_bitrate: item.original_bitrate,
        track_number: item.track_number,
        reason_code: None,
        reason: None,
        server_id: item.server_id.clone(),
        tier: None,
        is_auto_fill: item.is_auto_fill,
        max_bitrate_override_kbps: None,
    }
}

#[cfg(test)]
#[path = "ipod_tests.rs"]
mod tests;
