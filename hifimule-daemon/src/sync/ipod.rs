//! The end of a sync of an iPod: its playlists and its music database, which take the place of playlist files.
use super::*;
use crate::device::{PlaylistManifestEntry, SyncManifestSession};
use apple_sync::{PlannedPlaylist, Session};

/// What the end of a sync needs to know about it.
pub(super) struct Finish<'a> {
    pub plan: &'a crate::sync_plan::SyncPlan,
    pub target: &'a SyncTarget,
    pub devices: &'a crate::device::DeviceManager,
    pub operations: &'a SyncOperationManager,
    pub operation: &'a str,
    pub checkpoint: &'a SyncManifestSession,
}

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
        let updated =
            tokio::task::spawn_blocking(move || session.update(&manifest, planned.as_deref()));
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
        Ok(warnings)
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

#[cfg(test)]
#[path = "ipod_tests.rs"]
mod tests;
