//! What was played on an iPod. It counts plays in a file beside its music library, until a program that changes the
//! library adds them to the totals in there. Only the sum of both is sure to grow by one with each play.
use super::apple_library::{open, read_bounded};
use super::apple_snapshot as snapshot;
use super::apple_sync::{itunes, managed, track_path};
use super::{DeviceManifest, MediaRole};
use anyhow::{Context, Result};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

/// In the iTunes folder: how many plays of each track were taken over, by its persistent id. Another computer
/// must not report them again.
const COUNTED: &str = "hifimule-plays";
const MAX_COUNTED_BYTES: u64 = 16 * 1024 * 1024;

/// Between the replacement of the library and the removal of the counts, plays would be counted twice.
pub(super) fn lock() -> MutexGuard<'static, ()> {
    static LIBRARY: Mutex<()> = Mutex::new(());
    LIBRARY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A song of HifiMule and how often it was played on this iPod, ever.
#[derive(Debug, Clone, PartialEq)]
pub struct Heard {
    pub track: u64,
    pub item_id: String,
    pub server_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub seconds: i64,
    pub total: u32,
    /// Unix time. 0: the iPod does not say.
    pub last_played: i64,
    /// Plays that were taken over before, as the iPod remembers it.
    pub counted: u32,
}

#[derive(Debug, Default)]
pub struct Plays {
    pub heard: Vec<Heard>,
    /// The counts of the iPod cannot be read, and why: the totals may be too low.
    pub problem: Option<String>,
}

/// Only reads, unless a write of the library was cut off: that is undone first, as by a sync, which could then
/// remove played songs. Podcasts and audiobooks are left out: iPods count them as played soon after the start.
pub fn read(root: &Path, manifest: &DeviceManifest) -> Result<Plays> {
    let _library = lock();
    let folder = itunes(root)?;
    if snapshot::exists(&folder) {
        snapshot::recover(&folder, || open(root).is_ok())?;
    }
    let (_, mut database) = open(root)?;
    let timezone = rpodlib::tzinfo::timezone_for_mountpoint(root);
    let merged =
        rpodlib::merge_playcounts_from_dir_with_timezone(&mut database.tracks, &folder, timezone);
    let problem = merged.err().map(|error| error.to_string());
    let counted = counted(&folder);
    let files = managed(manifest);
    let mut heard = BTreeMap::new();
    for track in database.tracks.iter().filter(|track| track.dbid != 0) {
        let Some(file) = track_path(track).and_then(|path| files.get(&path)) else {
            continue;
        };
        let item = file.item;
        if item.media_role != MediaRole::Music {
            continue;
        }
        heard.entry(track.dbid).or_insert_with(|| Heard {
            track: track.dbid,
            item_id: item.jellyfin_id.clone(),
            server_id: item.server_id.clone(),
            title: item.name.clone(),
            artist: item.artist.clone().unwrap_or_default(),
            album: item.album.clone().unwrap_or_default(),
            seconds: i64::from(track.duration_ms / 1000),
            total: track.play_count,
            last_played: track.time_played,
            counted: counted.get(&track.dbid).copied().unwrap_or(0),
        });
    }
    Ok(Plays {
        heard: heard.into_values().collect(),
        problem,
    })
}

fn counted(folder: &Path) -> HashMap<u64, u32> {
    let path = folder.join(COUNTED);
    if !path.exists() {
        return HashMap::new();
    }
    let counted = read_bounded(&path, MAX_COUNTED_BYTES)
        .and_then(|bytes| Ok(serde_json::from_slice::<HashMap<u64, u32>>(&bytes)?));
    counted.unwrap_or_else(|error| {
        // This computer has its own record.
        crate::daemon_log!("[iPod] {COUNTED} cannot be used: {error:#}");
        HashMap::new()
    })
}

/// Notes on the iPod what was taken over, for other computers.
pub fn remember(root: &Path, counted: &BTreeMap<u64, u32>) -> Result<()> {
    let folder = itunes(root)?;
    let mut file = tempfile::NamedTempFile::new_in(&folder)?;
    serde_json::to_writer(&mut file, counted)?;
    file.as_file().sync_all()?;
    file.persist(folder.join(COUNTED))
        .context("the iPod does not accept files")?;
    Ok(())
}

#[cfg(test)]
#[path = "apple_plays_tests.rs"]
pub(crate) mod tests;
