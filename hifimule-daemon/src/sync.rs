pub(crate) mod artwork;
mod ipod;
mod covers;
pub(crate) mod audiobook;
use anyhow::{Context, Result};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use crate::device::apple_sync;

pub(crate) mod protection;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, OwnedSemaphorePermit, RwLock, Semaphore, mpsc};

use crate::device::{DeviceManifest, SyncedItem};
use crate::providers::{MediaProvider, TranscodeProfile};

pub const DESTRUCTIVE_CLEANUP_THRESHOLD: usize = 25;
const MAX_FILE_BUFFER_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GB hard cap
const MAX_PROVIDER_STAGING_COMPONENT_CHARS: usize = 80;
#[cfg(test)]
const PROVIDER_READY_QUEUE_MAX_TRACKS: usize = 8;

fn now_iso8601() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[derive(Debug, Clone, Copy)]
struct TransferTiming {
    elapsed_ms: f64,
    speed_mb_s: f64,
}

fn transfer_timing(size_bytes: u64, elapsed: Duration) -> TransferTiming {
    let elapsed_secs = elapsed.as_secs_f64();
    let speed_mb_s = if elapsed_secs > 0.0 {
        size_bytes as f64 / elapsed_secs / 1_000_000.0
    } else {
        0.0
    };

    TransferTiming {
        elapsed_ms: elapsed_secs * 1000.0,
        speed_mb_s,
    }
}

#[derive(Debug, Default)]
struct TransferTotals {
    bytes: u64,
    elapsed: Duration,
}

impl TransferTotals {
    fn record(&mut self, bytes: u64, elapsed: Duration) {
        self.bytes += bytes;
        self.elapsed += elapsed;
    }

    fn timing(&self) -> TransferTiming {
        transfer_timing(self.bytes, self.elapsed)
    }
}

fn provider_source_label(server_id: Option<String>) -> String {
    server_id.unwrap_or_else(|| "<default>".to_string())
}

/// An item desired for sync (from the UI basket / Jellyfin API).
#[derive(Debug, Clone)]
pub struct DesiredItem {
    pub artwork: Option<artwork::TrackArtwork>,
    pub source_audio: crate::domain::models::SourceAudioProperties,
    pub disc_number: Option<u32>,
    pub duration_seconds: u32,
    pub media_role: crate::device::MediaRole,
    pub jellyfin_id: String,
    pub name: String,
    pub album: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub size_bytes: u64,
    pub etag: Option<String>,
    pub provider_album_id: Option<String>,
    pub provider_content_type: Option<String>,
    pub provider_suffix: Option<String>,
    /// Current server-side bitrate in bps. Used to detect quality upgrades since last sync.
    pub original_bitrate: Option<u32>,
    pub track_number: Option<u32>,
    /// Originating server UUID (Story 2.11), set during per-server delta calc.
    pub server_id: Option<String>,
}

/// An item to be added to the device.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SyncAddItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artwork: Option<artwork::TrackArtwork>,
    #[serde(default)]
    pub source_audio: crate::domain::models::SourceAudioProperties,
    #[serde(default)]
    pub disc_number: Option<u32>,
    #[serde(default)]
    pub duration_seconds: u32,
    #[serde(default)]
    pub media_role: crate::device::MediaRole,
    pub jellyfin_id: String,
    pub name: String,
    pub album: Option<String>,
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_artist: Option<String>,
    pub size_bytes: u64,
    pub etag: Option<String>,
    #[serde(default)]
    pub provider_album_id: Option<String>,
    #[serde(default)]
    pub provider_content_type: Option<String>,
    #[serde(default)]
    pub provider_suffix: Option<String>,
    #[serde(default)]
    pub original_bitrate: Option<u32>,
    #[serde(default)]
    pub track_number: Option<u32>,
    #[serde(default)]
    pub reason_code: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    /// Originating server UUID (Story 2.11). Drives multi-provider download
    /// routing in execute; `None` for single-server / legacy items.
    #[serde(default)]
    pub server_id: Option<String>,
    /// Story 13.1: auto-fill rotation-tier index (string) when this add came from a Memory-tiered
    /// slot. Survives the delta round-trip to sync-execute, where it is recorded into
    /// `autofill_history.tier`. `None` for manual items and non-tiered fills.
    #[serde(default)]
    pub tier: Option<String>,
    /// True only for items selected by the per-sync Auto-Fill expansion. This
    /// is deliberately independent from optional rotation tiers.
    #[serde(default)]
    pub is_auto_fill: bool,
    /// Story 13.5 #20: encoding-from-goals derived per-slot max-bitrate (kbps) override. Set only on
    /// auto-fill tracks of a slot whose pipeline enabled encoding-from-goals AND for which a transcode
    /// profile is active. At sync-execute it overrides `TranscodeProfile.max_bitrate_kbps` for this
    /// item only — never for manual items, never mutating the device-wide profile. `None` otherwise.
    #[serde(default)]
    pub max_bitrate_override_kbps: Option<u32>,
}

/// An item to be deleted from the device.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SyncDeleteItem {
    pub jellyfin_id: String,
    pub local_path: String,
    pub name: String,
    #[serde(default)]
    pub reason_code: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SyncBlockedItem {
    pub provider_item_id: String,
    pub name: String,
    pub server_id: Option<String>,
    pub media_role: crate::device::MediaRole,
    pub reason_code: String,
    pub reason: String,
}

/// An item whose Jellyfin ID changed but file remains identical.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SyncIdChangeItem {
    /// None on legacy deltas preserves the previous manifest origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_auto_fill: Option<bool>,
    #[serde(default)]
    pub media_role: crate::device::MediaRole,
    pub old_jellyfin_id: String,
    pub new_jellyfin_id: String,
    pub old_local_path: String,
    pub name: String,
    pub album: Option<String>,
    pub artist: Option<String>,
    pub size_bytes: u64,
    pub etag: Option<String>,
    #[serde(default)]
    pub provider_album_id: Option<String>,
    #[serde(default)]
    pub provider_content_type: Option<String>,
    #[serde(default)]
    pub provider_suffix: Option<String>,
    /// Preserved from the old manifest entry — set if the filename was previously truncated.
    #[serde(default)]
    pub original_name: Option<String>,
    #[serde(default)]
    pub reason_code: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    /// Originating server UUID (Story 2.11), preserved across id changes.
    #[serde(default)]
    pub source_server_id: Option<String>,
}

/// Metadata for a single track within a playlist, for M3U generation.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistTrackInfo {
    pub jellyfin_id: String,
    pub artist: Option<String>,
    pub run_time_seconds: i64, // RunTimeTicks / 10_000_000; -1 if unknown
}

/// A Jellyfin playlist from the basket, with its ordered track list for M3U generation.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistSyncItem {
    pub jellyfin_id: String,
    pub name: String,
    pub tracks: Vec<PlaylistTrackInfo>,
}

/// The result of a delta calculation between desired items and current manifest.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SyncDelta {
    /// Origin changes for retained tracks; previews never apply these to the manifest.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub provenance_updates: HashMap<String, bool>,
    pub adds: Vec<SyncAddItem>,
    #[serde(default)]
    pub blocked: Vec<SyncBlockedItem>,
    pub deletes: Vec<SyncDeleteItem>,
    pub id_changes: Vec<SyncIdChangeItem>,
    pub unchanged: usize,
    #[serde(default)]
    pub playlists: Vec<PlaylistSyncItem>, // playlist basket items with ordered tracks
    /// Story 13.4: portable server ids whose pity discovery reserve *genuinely fired* this run (the
    /// shared `pity_reserve_bytes` gate was satisfied at fill time — enabled, dry streak ≥ threshold,
    /// bounded budget, positive reserve). Carried through the delta JSON round-trip so the
    /// sync-completion path resets the dry-streak only for servers where the guarantee actually fired
    /// (not merely because the streak crossed the threshold). Populated by the auto-fill expansion
    /// paths after `calculate_delta`, mirroring `patch_delta_tiers`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pity_fired_servers: Vec<String>,
}

/// Classify the complete resolved selection after manual-first deduplication.
/// Missing entries on old/client deltas preserve retained manifest provenance.
pub fn classify_provenance(
    delta: &mut SyncDelta,
    desired_items: &[DesiredItem],
    manifest: &DeviceManifest,
    auto_fill_ids: &HashSet<String>,
) {
    for add in &mut delta.adds {
        add.is_auto_fill = auto_fill_ids.contains(&add.jellyfin_id);
    }
    for change in &mut delta.id_changes {
        change.is_auto_fill = Some(auto_fill_ids.contains(&change.new_jellyfin_id));
    }
    let resolved: HashSet<&str> = desired_items
        .iter()
        .map(|item| item.jellyfin_id.as_str())
        .collect();
    let transferring: HashSet<&str> = delta
        .adds
        .iter()
        .map(|item| item.jellyfin_id.as_str())
        .collect();
    delta.provenance_updates = manifest
        .synced_items
        .iter()
        .filter(|item| {
            resolved.contains(item.jellyfin_id.as_str())
                && !transferring.contains(item.jellyfin_id.as_str())
        })
        .filter_map(|item| {
            let origin = auto_fill_ids.contains(&item.jellyfin_id);
            (item.is_auto_fill != origin).then(|| (item.jellyfin_id.clone(), origin))
        })
        .collect();
}

fn change_reason(code: &str) -> String {
    match code {
        "new-selection" => "new selection".to_string(),
        "removed-selection" => "removed from sync selection".to_string(),
        "transcoding-profile-change" => "transcoding profile changed".to_string(),
        "music-folder-change" => "music folder changed".to_string(),
        "bitrate-increase" => "source bitrate increased".to_string(),
        "bitrate-missing" => "previous sync did not record source bitrate".to_string(),
        "device-file-missing" => "device file is missing".to_string(),
        "server-id-change" => "server item ID changed".to_string(),
        "force-sync" => "force sync requested".to_string(),
        other => other.replace('-', " "),
    }
}

fn bitrate_stale_reason(server: Option<u32>, local: Option<u32>) -> Option<&'static str> {
    match (server, local) {
        (Some(server), Some(local)) if server > local => Some("bitrate-increase"),
        _ => None,
    }
}

fn annotate_add(mut item: SyncAddItem, code: &str) -> SyncAddItem {
    item.reason_code = Some(code.to_string());
    item.reason = Some(change_reason(code));
    item
}

fn annotate_delete(mut item: SyncDeleteItem, code: &str) -> SyncDeleteItem {
    item.reason_code = Some(code.to_string());
    item.reason = Some(change_reason(code));
    item
}

fn annotate_id_change(mut item: SyncIdChangeItem, code: &str) -> SyncIdChangeItem {
    item.reason_code = Some(code.to_string());
    item.reason = Some(change_reason(code));
    item
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SyncReasonSummary {
    pub reason_code: String,
    pub reason: String,
    pub count: usize,
}

pub fn change_reason_summary(delta: &SyncDelta) -> Vec<SyncReasonSummary> {
    let mut counts: HashMap<String, usize> = HashMap::new();

    let delete_reasons_by_id: HashMap<&str, &str> = delta
        .deletes
        .iter()
        .filter_map(|item| {
            item.reason_code
                .as_deref()
                .map(|code| (item.jellyfin_id.as_str(), code))
        })
        .collect();
    let mut paired_delete_ids: HashSet<&str> = HashSet::new();

    for add in &delta.adds {
        let Some(code) = add.reason_code.as_deref() else {
            continue;
        };
        if delete_reasons_by_id.contains_key(add.jellyfin_id.as_str()) {
            paired_delete_ids.insert(add.jellyfin_id.as_str());
        }
        *counts.entry(code.to_string()).or_insert(0) += 1;
    }
    for delete in &delta.deletes {
        if paired_delete_ids.contains(delete.jellyfin_id.as_str()) {
            continue;
        }
        if let Some(code) = delete.reason_code.as_deref() {
            *counts.entry(code.to_string()).or_insert(0) += 1;
        }
    }
    for id_change in &delta.id_changes {
        if let Some(code) = id_change.reason_code.as_deref() {
            *counts.entry(code.to_string()).or_insert(0) += 1;
        }
    }

    let mut summary: Vec<SyncReasonSummary> = counts
        .into_iter()
        .map(|(reason_code, count)| SyncReasonSummary {
            reason: change_reason(&reason_code),
            reason_code,
            count,
        })
        .collect();
    summary.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.reason.cmp(&right.reason))
    });
    summary
}

pub fn format_change_reason_summary(delta: &SyncDelta) -> String {
    let summary = change_reason_summary(delta);
    if summary.is_empty() {
        return "none".to_string();
    }
    summary
        .iter()
        .map(|entry| format!("{} {}", entry.count, entry.reason))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn format_id_change_diagnostics(delta: &SyncDelta, limit: usize) -> String {
    if delta.id_changes.is_empty() || limit == 0 {
        return "none".to_string();
    }

    let shown = delta
        .id_changes
        .iter()
        .take(limit)
        .map(|change| {
            format!(
                "{} -> {} name={:?} album={:?} artist={:?} provider_album_id={:?} format={:?}/{:?} source_size={} old_path={:?}",
                change.old_jellyfin_id,
                change.new_jellyfin_id,
                change.name,
                change.album,
                change.artist,
                change.provider_album_id,
                change.provider_content_type,
                change.provider_suffix,
                change.size_bytes,
                change.old_local_path
            )
        })
        .collect::<Vec<_>>()
        .join("; ");

    let omitted = delta.id_changes.len().saturating_sub(limit);
    if omitted > 0 {
        format!("{shown}; ... {omitted} more")
    } else {
        shown
    }
}

fn compatible_optional_eq<T: PartialEq>(left: &Option<T>, right: &Option<T>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left == right,
        _ => true,
    }
}

fn id_change_candidate_matches(add: &SyncAddItem, old: &SyncedItem) -> bool {
    // Music tags cannot distinguish movements or other distinct recordings.
    add.media_role != crate::device::MediaRole::Music
        && add.media_role == old.media_role
        && compatible_optional_eq(&add.server_id, &old.server_id)
        && bitrate_stale_reason(add.original_bitrate, old.original_bitrate).is_none()
        && compatible_optional_eq(&add.provider_album_id, &old.provider_album_id)
        && compatible_optional_eq(&add.provider_content_type, &old.provider_content_type)
        && compatible_optional_eq(&add.provider_suffix, &old.provider_suffix)
        && compatible_optional_eq(&add.track_number, &old.track_number)
}

async fn cleanup_replaced_file_after_write(
    delete_item: &SyncDeleteItem,
    new_local_path: &str,
    device_path: &Path,
    managed_path: &Path,
    managed_subfolder: Option<&str>,
    is_mtp: bool,
    owned_manifest_paths: &HashSet<String>,
    device_io: &Arc<dyn crate::device_io::DeviceIO>,
    operation_manager: &Arc<SyncOperationManager>,
    operation_id: &str,
) -> Option<SyncFileError> {
    if delete_item.local_path == new_local_path {
        if let Some(mut operation) = operation_manager.get_operation(operation_id).await {
            operation.files_completed += 1;
            operation_manager
                .update_operation(operation_id, operation)
                .await;
        }
        return None;
    }

    if let Err(error_message) = validate_delete_path_for_managed_zone(
        device_path,
        managed_path,
        managed_subfolder,
        &delete_item.local_path,
        is_mtp,
        owned_manifest_paths,
    ) {
        return Some(SyncFileError {
            jellyfin_id: delete_item.jellyfin_id.clone(),
            filename: delete_item.name.clone(),
            error_message,
        });
    }

    match device_io.delete_file(&delete_item.local_path).await {
        Ok(_) => {
            if let Some(mut operation) = operation_manager.get_operation(operation_id).await {
                operation.files_completed += 1;
                operation_manager
                    .update_operation(operation_id, operation)
                    .await;
            }
            None
        }
        Err(e) if is_missing_delete_error(&e) => {
            if let Some(mut operation) = operation_manager.get_operation(operation_id).await {
                operation.files_completed += 1;
                operation_manager
                    .update_operation(operation_id, operation)
                    .await;
            }
            None
        }
        Err(e) => Some(SyncFileError {
            jellyfin_id: delete_item.jellyfin_id.clone(),
            filename: delete_item.name.clone(),
            error_message: format!("Failed to remove replaced file: {}", e),
        }),
    }
}

/// Status of a sync operation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum SyncStatus {
    Running,
    Complete,
    Failed,
    #[serde(rename = "cancelled")]
    Cancelled,
}

/// Error details for a failed file operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncFileError {
    pub jellyfin_id: String,
    pub filename: String,
    pub error_message: String,
}

/// Tracks the state of an active sync operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncOperation {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub status: SyncStatus,
    pub started_at: String,
    pub current_file: Option<String>,
    pub bytes_current: u64,
    pub bytes_total: u64,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_reading_speed_mb_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_writing_speed_mb_s: Option<f64>,
    pub files_completed: usize,
    pub files_total: usize,
    pub errors: Vec<SyncFileError>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

// Note: Push-based SyncProgress events deferred to future story.
// Progress is available via polling sync_get_operation_status RPC method.

/// Progress callback function signature for streaming file writes.
pub type ProgressCallback = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// RAII guard that releases the pipeline lock when dropped.
/// Obtained via [`SyncOperationManager::try_start_pipeline`].
pub struct PipelineGuard(Arc<AtomicBool>);
impl Drop for PipelineGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct MutationGuard(Arc<AtomicUsize>);
impl Drop for MutationGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

const SHUTDOWN_DEADLINE_MS: u64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ShutdownPhase {
    Fencing,
    FenceFailed,
    Cancelling,
    Draining,
    Waiting,
    Finalizing,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShutdownBlocker {
    pub operation_id: Option<String>,
    pub device_id: Option<String>,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShutdownSnapshot {
    pub schema_version: u8,
    pub shutdown_id: String,
    pub phase: ShutdownPhase,
    pub elapsed_ms: u64,
    pub deadline_ms: u64,
    pub deadline_exceeded: bool,
    pub active_operation_count: usize,
    pub pending_mutation_count: usize,
    pub blockers: Vec<ShutdownBlocker>,
    pub blockers_truncated: bool,
    pub session_checkpoint: SessionCheckpointState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionCheckpointState {
    NotRequired,
    Pending,
    Failed,
    Succeeded,
}

struct ShutdownTracker {
    shutdown_id: String,
    phase: ShutdownPhase,
    requested_at: std::time::Instant,
    committed_at: Option<std::time::Instant>,
    error_code: Option<String>,
    session_checkpoint: SessionCheckpointState,
    checkpoint_retry: bool,
}

/// Manager for tracking active sync operations in memory.
pub struct SyncOperationManager {
    pub(crate) pending_plan: Mutex<Option<crate::sync_plan::PreparedPlan>>,
    warning_journals: Mutex<HashMap<String, Arc<SyncWarningJournal>>>,
    operations: Arc<RwLock<HashMap<String, SyncOperation>>>,
    /// True while a sync pipeline (delta calculation or execution) is active.
    /// Covers the window between pipeline start and the first `create_operation` call,
    /// where `has_active_operation` would otherwise return false.
    pipeline_active: Arc<AtomicBool>,
    pipeline_cancelled: Arc<AtomicBool>,
    /// Closed before an accepted daemon Quit so no new pipeline can race teardown.
    admission_closed: Arc<AtomicBool>,
    active_mutations: Arc<AtomicUsize>,
    shutdown_committed: Arc<AtomicBool>,
    shutdown: Mutex<Option<ShutdownTracker>>,
    quit_retry_requested: AtomicBool,
    quit_requested: AtomicBool,
    checkpoint_retry_requested: AtomicBool,
    finalization_gate: tokio::sync::Mutex<()>,
    /// Per-operation cancellation flags. Set to `true` by `request_cancel`; polled by
    /// the sync loop between files via `is_cancelled`. Never removed — old entries for
    /// completed operations are harmless and naturally sized (one AtomicBool per UUID).
    cancel_tokens: Arc<RwLock<HashMap<String, Arc<AtomicBool>>>>,
}

impl SyncOperationManager {
    pub fn new() -> Self {
        Self {
            pending_plan: Mutex::new(None),
            warning_journals: Mutex::new(HashMap::new()),
            operations: Arc::new(RwLock::new(HashMap::new())),
            pipeline_active: Arc::new(AtomicBool::new(false)),
            pipeline_cancelled: Arc::new(AtomicBool::new(false)),
            admission_closed: Arc::new(AtomicBool::new(false)),
            active_mutations: Arc::new(AtomicUsize::new(0)),
            shutdown_committed: Arc::new(AtomicBool::new(false)),
            shutdown: Mutex::new(None),
            quit_retry_requested: AtomicBool::new(false),
            quit_requested: AtomicBool::new(false),
            checkpoint_retry_requested: AtomicBool::new(false),
            finalization_gate: tokio::sync::Mutex::new(()),
            cancel_tokens: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn warning_journal(&self, operation_id: &str) -> Result<Arc<SyncWarningJournal>> {
        let mut journals = self.warning_journals.lock().unwrap_or_else(|e|e.into_inner());
        if let Some(journal) = journals.get(operation_id) { return Ok(Arc::clone(journal)); }
        let journal = Arc::new(SyncWarningJournal { state:Mutex::new(WarningJournalState::default()), count:AtomicUsize::new(0) });
        journals.insert(operation_id.into(),Arc::clone(&journal));
        Ok(journal)
    }

    pub fn warning_details(&self, operation_id: &str, offset:usize) -> Result<(Vec<String>,usize)> {
        use std::io::BufRead;
        let journal = self.warning_journals.lock().unwrap_or_else(|e|e.into_inner()).get(operation_id).cloned().ok_or_else(||anyhow::anyhow!("Sync operation warnings are no longer available"))?;
        let guard = journal.state.lock().unwrap_or_else(|e|e.into_inner());
        let Some(path)=guard.path.as_ref() else {return Ok((Vec::new(),0));};
        let file=std::fs::File::open(path)?;
        let total=journal.count.load(Ordering::Acquire);
        drop(guard);
        // Read only lines committed before opening the snapshot, so a concurrent
        // append cannot expose a partial JSON line while historical pages scan.
        let limit=crate::sync_plan::PAGE_SIZE.min(total.saturating_sub(offset));
        let lines = std::io::BufReader::new(file).lines().skip(offset).take(limit);
        let items = lines.map(|line|Ok(serde_json::from_str::<String>(&line?)?)).collect::<Result<Vec<_>>>()?;
        Ok((items,total))
    }

    /// Atomically claim the sync pipeline. Returns a [`PipelineGuard`] that releases
    /// the lock on drop. Returns `None` if a pipeline is already active — the caller
    /// must treat this as a concurrency conflict and abort.
    pub fn try_start_pipeline(&self) -> Option<PipelineGuard> {
        if self.admission_closed.load(Ordering::Acquire) {
            return None;
        }
        let flag = Arc::clone(&self.pipeline_active);
        if flag
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        // Serialize admission with Quit. If Quit closed the gate after our first
        // read, surrender the pipeline before any device/provider work begins.
        if self.admission_closed.load(Ordering::Acquire) {
            flag.store(false, Ordering::Release);
            return None;
        }
        // Never reset a cancellation committed by Quit. This closes the
        // prepare/create-operation race for already-admitted work.
        self.pipeline_cancelled.store(
            self.shutdown_committed.load(Ordering::Acquire),
            Ordering::Release,
        );
        Some(PipelineGuard(flag))
    }

    pub fn request_pipeline_cancel(&self) -> bool {
        if self.pipeline_active.load(Ordering::Acquire) {
            self.pipeline_cancelled.store(true, Ordering::Release);
            // A publisher checks cancellation under this same lock. If it saw
            // the old flag, wait for its publication and release that plan here;
            // otherwise its check rejects publication. Cancellation owns both
            // outcomes before returning success to the caller.
            self.pending_plan.lock().unwrap_or_else(|e|e.into_inner()).take();
            true
        } else {
            false
        }
    }

    pub fn is_pipeline_cancelled(&self) -> bool {
        self.pipeline_cancelled.load(Ordering::Acquire)
    }

    pub fn is_pipeline_active(&self) -> bool {
        self.pipeline_active.load(Ordering::Acquire)
    }

    pub fn is_shutdown_committed(&self) -> bool {
        self.shutdown_committed.load(Ordering::Acquire)
    }

    /// Begin the serialized pre-commit launch fence. This closes admission but
    /// deliberately does not cancel existing work until generation persistence succeeds.
    pub fn begin_shutdown_fence(&self) -> ShutdownSnapshot {
        self.admission_closed.store(true, Ordering::Release);
        let mut shutdown = self.shutdown.lock().unwrap_or_else(|e| e.into_inner());
        let replace = shutdown
            .as_ref()
            .is_none_or(|tracker| tracker.phase == ShutdownPhase::FenceFailed);
        if replace {
            *shutdown = Some(ShutdownTracker {
                shutdown_id: uuid::Uuid::new_v4().to_string(),
                phase: ShutdownPhase::Fencing,
                requested_at: std::time::Instant::now(),
                committed_at: None,
                error_code: None,
                session_checkpoint: SessionCheckpointState::NotRequired,
                checkpoint_retry: false,
            });
        }
        self.snapshot_from_tracker(
            shutdown.as_ref().expect("shutdown tracker exists"),
            0,
            vec![],
        )
    }

    pub fn fail_shutdown_fence(&self) {
        let mut shutdown = self.shutdown.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tracker) = shutdown.as_mut()
            && tracker.committed_at.is_none()
        {
            tracker.phase = ShutdownPhase::FenceFailed;
            tracker.error_code = Some("QUIT_PERSISTENCE_FAILED".into());
            self.admission_closed.store(false, Ordering::Release);
        }
    }

    /// A retry is only meaningful after the previous persistence attempt returned
    /// an error. A pending write must never be retried because it may still commit.
    pub fn request_quit_retry(&self) -> bool {
        let shutdown = self.shutdown.lock().unwrap_or_else(|e| e.into_inner());
        if !shutdown
            .as_ref()
            .is_some_and(|s| s.phase == ShutdownPhase::FenceFailed)
        {
            return false;
        }
        self.quit_retry_requested.store(true, Ordering::Release);
        true
    }

    pub fn take_quit_retry(&self) -> bool {
        self.quit_retry_requested.swap(false, Ordering::AcqRel)
    }

    pub fn request_quit(&self) {
        self.quit_requested.store(true, Ordering::Release);
    }

    pub fn take_quit_request(&self) -> bool {
        self.quit_requested.swap(false, Ordering::AcqRel)
    }

    pub fn begin_session_checkpoint(&self) {
        if let Some(tracker) = self
            .shutdown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            tracker.session_checkpoint = SessionCheckpointState::Pending;
        }
    }

    pub fn finish_session_checkpoint(&self, succeeded: bool) {
        if let Some(tracker) = self
            .shutdown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            tracker.session_checkpoint = if succeeded {
                SessionCheckpointState::Succeeded
            } else {
                SessionCheckpointState::Failed
            };
            if succeeded {
                if tracker.error_code.as_deref() == Some("PLAYBACK_CHECKPOINT_FAILED") {
                    tracker.error_code = None;
                }
            } else {
                tracker.error_code = Some("PLAYBACK_CHECKPOINT_FAILED".into());
            }
        }
    }

    /// Concurrent requests join the already queued/in-flight attempt; only a
    /// completed failure may start a new attempt. Identity/deadline never rotate.
    pub fn request_checkpoint_retry(&self, shutdown_id: &str) -> bool {
        let mut shutdown = self.shutdown.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tracker) = shutdown.as_mut() else {
            return false;
        };
        if tracker.shutdown_id != shutdown_id || tracker.committed_at.is_none() {
            return false;
        }
        match tracker.session_checkpoint {
            SessionCheckpointState::Failed => {
                tracker.session_checkpoint = SessionCheckpointState::Pending;
                tracker.checkpoint_retry = true;
                tracker.error_code = None;
                self.checkpoint_retry_requested
                    .store(true, Ordering::Release);
                true
            }
            SessionCheckpointState::Pending => tracker.checkpoint_retry,
            _ => false,
        }
    }

    pub fn take_checkpoint_retry(&self) -> bool {
        self.checkpoint_retry_requested
            .swap(false, Ordering::AcqRel)
    }

    pub fn fail_playback_teardown(&self) {
        if let Some(tracker) = self
            .shutdown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            // The save already succeeded; its retry cannot recover a failed join.
            tracker.error_code = Some("PLAYBACK_OWNER_FAILED".into());
            tracker.phase = ShutdownPhase::Waiting;
        }
    }

    /// Synchronous tray observation never waits on operation or device locks.
    pub fn shutdown_tray_snapshot(&self) -> Option<ShutdownSnapshot> {
        self.shutdown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|tracker| self.snapshot_from_tracker(tracker, 0, vec![]))
    }

    pub async fn commit_shutdown(&self) {
        // Serialize the cancellation decision against the final clean-manifest
        // commit. Whichever acquires this gate first owns the outcome boundary.
        let _finalization = self.finalization_gate.lock().await;
        self.shutdown_committed.store(true, Ordering::Release);
        self.pipeline_cancelled.store(true, Ordering::Release);
        self.pending_plan.lock().unwrap_or_else(|e|e.into_inner()).take();
        self.warning_journals.lock().unwrap_or_else(|e|e.into_inner()).clear();
        {
            let mut shutdown = self.shutdown.lock().unwrap_or_else(|e| e.into_inner());
            let tracker = shutdown.get_or_insert_with(|| ShutdownTracker {
                shutdown_id: uuid::Uuid::new_v4().to_string(),
                phase: ShutdownPhase::Cancelling,
                requested_at: std::time::Instant::now(),
                committed_at: None,
                error_code: None,
                session_checkpoint: SessionCheckpointState::NotRequired,
                checkpoint_retry: false,
            });
            tracker
                .committed_at
                .get_or_insert_with(std::time::Instant::now);
            tracker.phase = ShutdownPhase::Cancelling;
            tracker.error_code = None;
        }
        for token in self.cancel_tokens.read().await.values() {
            token.store(true, Ordering::Release);
        }
        if let Some(tracker) = self
            .shutdown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            tracker.phase = ShutdownPhase::Draining;
        }
    }

    #[cfg(test)]
    pub async fn finalization_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.finalization_gate.lock().await
    }

    pub async fn wait_for_shutdown_drain(&self) {
        loop {
            if !self.pipeline_active.load(Ordering::Acquire)
                && self.active_mutations.load(Ordering::Acquire) == 0
                && self
                    .shutdown
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .is_none_or(|t| {
                        matches!(
                            t.session_checkpoint,
                            SessionCheckpointState::NotRequired | SessionCheckpointState::Succeeded
                        )
                    })
            {
                if let Some(tracker) = self
                    .shutdown
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_mut()
                {
                    tracker.phase = ShutdownPhase::Finalizing;
                }
                return;
            }
            let deadline_exceeded = self
                .shutdown
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .and_then(|tracker| tracker.committed_at)
                .is_some_and(|started| {
                    started.elapsed() >= Duration::from_millis(SHUTDOWN_DEADLINE_MS)
                });
            if deadline_exceeded
                && let Some(tracker) = self
                    .shutdown
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_mut()
            {
                tracker.phase = ShutdownPhase::Waiting;
                if tracker.session_checkpoint != SessionCheckpointState::Failed {
                    tracker.error_code = Some("SHUTDOWN_TIMEOUT".into());
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub async fn shutdown_snapshot(&self) -> Option<ShutdownSnapshot> {
        let operations = self.get_all_operations().await;
        let active: Vec<_> = operations
            .into_iter()
            .filter(|operation| operation.status == SyncStatus::Running)
            .collect();
        let mut blockers = Vec::new();
        if self.pipeline_active.load(Ordering::Acquire) && active.is_empty() {
            blockers.push(ShutdownBlocker {
                operation_id: None,
                device_id: None,
                reason: "preparing",
            });
        }
        blockers.extend(
            active
                .iter()
                .take(32usize.saturating_sub(blockers.len()))
                .map(|operation| ShutdownBlocker {
                    operation_id: Some(operation.id.clone()),
                    device_id: None,
                    reason: "transfer",
                }),
        );
        let pending = self.active_mutations.load(Ordering::Acquire);
        if pending > 0 && blockers.len() < 32 {
            blockers.push(ShutdownBlocker {
                operation_id: None,
                device_id: None,
                reason: "mutation",
            });
        }
        let total_blockers = active.len()
            + usize::from(self.pipeline_active.load(Ordering::Acquire) && active.is_empty())
            + usize::from(pending > 0);
        let shutdown = self.shutdown.lock().unwrap_or_else(|e| e.into_inner());
        shutdown
            .as_ref()
            .map(|tracker| self.snapshot_from_tracker(tracker, active.len(), blockers))
            .map(|mut snapshot| {
                snapshot.blockers_truncated |= total_blockers > snapshot.blockers.len();
                snapshot
            })
    }

    fn snapshot_from_tracker(
        &self,
        tracker: &ShutdownTracker,
        active_operation_count: usize,
        mut blockers: Vec<ShutdownBlocker>,
    ) -> ShutdownSnapshot {
        let started = tracker.committed_at.unwrap_or(tracker.requested_at);
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let checkpoint_blocks = matches!(
            tracker.session_checkpoint,
            SessionCheckpointState::Pending | SessionCheckpointState::Failed
        );
        let truncated = checkpoint_blocks && blockers.len() >= 32;
        if checkpoint_blocks {
            if blockers.len() >= 32 {
                blockers.pop();
            }
            blockers.push(ShutdownBlocker {
                operation_id: None,
                device_id: None,
                reason: "sessionCheckpoint",
            });
        }
        ShutdownSnapshot {
            schema_version: 1,
            shutdown_id: tracker.shutdown_id.clone(),
            phase: tracker.phase,
            elapsed_ms,
            deadline_ms: SHUTDOWN_DEADLINE_MS,
            deadline_exceeded: elapsed_ms >= SHUTDOWN_DEADLINE_MS,
            active_operation_count,
            pending_mutation_count: self.active_mutations.load(Ordering::Acquire),
            blockers,
            blockers_truncated: truncated,
            session_checkpoint: tracker.session_checkpoint,
            error_code: tracker.error_code.clone(),
        }
    }

    pub fn try_admit_mutation(&self) -> Option<MutationGuard> {
        if self.admission_closed.load(Ordering::Acquire) {
            return None;
        }
        let counter = Arc::clone(&self.active_mutations);
        counter.fetch_add(1, Ordering::AcqRel);
        if self.admission_closed.load(Ordering::Acquire) {
            counter.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(MutationGuard(counter))
    }

    #[cfg(test)]
    pub async fn create_operation(
        &self,
        operation_id: String,
        files_total: usize,
    ) -> SyncOperation {
        self.create_targeted_operation(operation_id, files_total, None)
            .await
    }

    async fn create_targeted_operation(
        &self,
        operation_id: String,
        files_total: usize,
        device_id: Option<String>,
    ) -> SyncOperation {
        let timestamp = now_iso8601();

        let operation = SyncOperation {
            id: operation_id.clone(),
            device_id,
            status: SyncStatus::Running,
            started_at: timestamp,
            current_file: None,
            bytes_current: 0,
            bytes_total: 0,
            bytes_transferred: 0,
            total_bytes: 0,
            average_reading_speed_mb_s: None,
            average_writing_speed_mb_s: None,
            files_completed: 0,
            files_total,
            errors: vec![],
            warnings: vec![],
        };

        let mut ops = self.operations.write().await;
        ops.insert(operation_id.clone(), operation.clone());

        let mut tokens = self.cancel_tokens.write().await;
        tokens.insert(
            operation_id,
            Arc::new(AtomicBool::new(
                self.shutdown_committed.load(Ordering::Acquire),
            )),
        );
        operation
    }

    pub async fn create_operation_for_device(
        &self,
        operation_id: String,
        files_total: usize,
        device_id: String,
    ) -> SyncOperation {
        self.create_targeted_operation(operation_id, files_total, Some(device_id))
            .await
    }

    /// Signals the sync loop for the given operation to stop after the current file.
    /// Returns `true` if the operation was found (whether running or already terminal),
    /// `false` if the operation ID is unknown.
    pub async fn request_cancel(&self, id: &str) -> bool {
        let tokens = self.cancel_tokens.read().await;
        if let Some(token) = tokens.get(id) {
            token.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Returns `true` if cancellation has been requested for the given operation.
    pub async fn is_cancelled(&self, id: &str) -> bool {
        let tokens = self.cancel_tokens.read().await;
        tokens
            .get(id)
            .map(|t| t.load(Ordering::Acquire))
            .unwrap_or(false)
    }

    pub async fn update_operation(&self, operation_id: &str, operation: SyncOperation) {
        let _finalization = self.finalization_gate.lock().await;
        let mut ops = self.operations.write().await;
        // Progress and removal handlers may hold snapshots taken before a terminal
        // outcome was published. Such snapshots cannot rewrite the outcome.
        if ops
            .get(operation_id)
            .is_some_and(|current| current.status != SyncStatus::Running)
        {
            return;
        }
        ops.insert(operation_id.to_string(), operation);
    }

    /// One decision boundary for failure, committed Quit and durable completion.
    /// Device I/O never holds the operations lock, so health remains responsive.
    pub async fn finalize_operation<F, Fut>(
        &self,
        operation_id: &str,
        mut errors: Vec<SyncFileError>,
        commit_manifest: F,
    ) -> (SyncStatus, Vec<SyncFileError>)
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<()>>,
    {

        let mut lifecycle = crate::sync_logging::Step::current("finalization");
        let result = async {
        let _finalization = self.finalization_gate.lock().await;
        let Some(existing) = self.get_operation(operation_id).await else {
            return (SyncStatus::Failed, errors);
        };
        if existing.status != SyncStatus::Running {
            errors.extend(existing.errors);
            if existing.status == SyncStatus::Failed
                && let Some(operation) = self.operations.write().await.get_mut(operation_id)
            {
                operation.errors = errors.clone();
            }
            return (existing.status, errors);
        }
        let cancelled = self.is_cancelled(operation_id).await;
        errors.extend(existing.errors);
        if !cancelled
            && errors.is_empty()
            && let Err(error) = commit_manifest().await
        {
            errors.push(SyncFileError {
                jellyfin_id: String::new(),
                filename: ".hifimule.json.zst".into(),
                error_message: format!("Failed to commit final manifest: {error}"),
            });
        }
        let status = if !errors.is_empty() {
            SyncStatus::Failed
        } else if cancelled {
            SyncStatus::Cancelled
        } else {
            SyncStatus::Complete
        };
        if let Some(operation) = self.operations.write().await.get_mut(operation_id) {
            operation.status = status.clone();
            operation.errors = errors.clone();
        }
        (status, errors)
        }.await;
        lifecycle.finish(crate::sync_logging::status(&result.0), result.1.len());
        result

    }

    pub async fn modify_operation(
        &self,
        operation_id: &str,
        modify: impl FnOnce(&mut SyncOperation),
    ) {
        if let Some(operation) = self.operations.write().await.get_mut(operation_id) {
            modify(operation);
        }
    }

    pub async fn get_operation(&self, operation_id: &str) -> Option<SyncOperation> {
        let ops = self.operations.read().await;
        ops.get(operation_id).cloned()
    }

    pub async fn has_active_operation(&self) -> bool {
        // Check pipeline flag first (covers the delta-calculation phase before any
        // operation is registered) then fall back to the operations map.
        self.pipeline_active.load(Ordering::Acquire)
            || self.get_active_operation_id().await.is_some()
    }

    pub async fn get_active_operation_id(&self) -> Option<String> {
        let ops = self.operations.read().await;
        ops.values()
            .find(|op| op.status == SyncStatus::Running)
            .map(|op| op.id.clone())
    }

    pub async fn get_all_operations(&self) -> Vec<SyncOperation> {
        let ops = self.operations.read().await;
        ops.values().cloned().collect()
    }
}

/// Maximum characters per path component enforced for FAT32/Rockbox legacy hardware.
pub const MAX_PATH_COMPONENT_LEN: usize = 255;

/// Windows MAX_PATH limit (260). We use a conservative 250 to allow for drive letters and slight overhead.
pub const WINDOWS_MAX_PATH: usize = 250;

/// The result of constructing a file path from Jellyfin metadata.
///
/// Contains the resolved filesystem path and an optional mapping of the
/// original Jellyfin track name if truncation was applied.
#[derive(Debug, Clone)]
pub struct PathConstructionResult {
    /// The final path where the file will be written (truncated as necessary).
    pub path: std::path::PathBuf,
    /// The original Jellyfin track name, set only if the filename component
    /// was truncated due to legacy hardware path length constraints.
    pub original_name: Option<String>,
}

/// As [`construct_desired_file_path`], or where an iPod with that many folders looks for it.
fn construct_destination(
    ipod_folders: Option<usize>,
    managed_path: &Path,
    item: &SyncAddItem,
    extension_override: Option<&str>,
) -> Result<PathConstructionResult> {
    let Some(folders) = ipod_folders else {
        return construct_desired_file_path(managed_path, item, extension_override);
    };
    let extension = extension_override.or(item.provider_suffix.as_deref()).unwrap_or("mp3");
    let identity = (&item.server_id, &item.jellyfin_id);
    Ok(PathConstructionResult {
        path: managed_path.join(apple_sync::file_name(folders, &identity, extension)),
        original_name: None,
    })
}

fn construct_desired_file_path(
    managed_path: &Path,
    item: &SyncAddItem,
    extension_override: Option<&str>,
) -> Result<PathConstructionResult> {
    let artist = match item.media_role {
        crate::device::MediaRole::Music => item
            .album_artist
            .as_deref()
            .map(str::trim)
            .filter(|artist| !artist.is_empty())
            .or_else(|| {
                item.artist
                    .as_deref()
                    .filter(|artist| !artist.trim().is_empty())
            }),
        _ => item.artist.as_deref(),
    }
    .unwrap_or("Unknown Artist");
    let album = item.album.as_deref().unwrap_or("Unknown Album");
    let track_name = &item.name;
    let extension = extension_override
        .or(item.provider_suffix.as_deref())
        .unwrap_or("mp3");

    let is_podcast = item.media_role == crate::device::MediaRole::Podcast;
    let artist_clean = sanitize_path_component(artist);
    let album_clean = sanitize_path_component(album);
    let track_name_clean = sanitize_path_component(track_name);
    let mut current_max_component = MAX_PATH_COMPONENT_LEN;

    loop {
        let artist_final = truncate_component(&artist_clean, current_max_component);
        let album_final = truncate_component(&album_clean, current_max_component);
        let track_num = if is_podcast {
            item.track_number
                .map(|n| format!("{n:08}"))
                .unwrap_or_else(|| "Undated".to_string())
        } else {
            item.track_number
                .map(|n| format!("{n:02}"))
                .unwrap_or_else(|| "00".to_string())
        };
        let filename_base = if item.media_role == crate::device::MediaRole::Music {
            let disc = item.disc_number.filter(|disc| *disc > 0).unwrap_or(1);
            format!("{disc}-{track_num} {track_name_clean}")
        } else {
            format!("{} - {}", track_num, track_name_clean)
        };
        let filename_candidate = format!("{}.{}", filename_base, extension);
        let (filename, original_name) =
            if filename_candidate.chars().count() > current_max_component {
                let truncated = truncate_filename(&filename_base, extension, current_max_component);
                (truncated, Some(item.name.clone()))
            } else {
                (filename_candidate, None)
            };
        let path = if is_podcast {
            managed_path.join(&album_final).join(&filename)
        } else {
            managed_path
                .join(&artist_final)
                .join(&album_final)
                .join(&filename)
        };
        let approx_abs_len = match path.canonicalize() {
            Ok(p) => p.to_string_lossy().chars().count(),
            Err(_) => match std::env::current_dir() {
                Ok(cwd) => cwd.join(&path).to_string_lossy().chars().count(),
                Err(_) => path.to_string_lossy().chars().count() + 30,
            },
        };
        if approx_abs_len > WINDOWS_MAX_PATH {
            if current_max_component > 30 {
                current_max_component = (current_max_component * 3) / 4;
                continue;
            }
            return Err(anyhow::anyhow!(
                "Resulting path is too long for Windows MAX_PATH ({}), even after minimal truncation: {}",
                WINDOWS_MAX_PATH,
                path.display()
            ));
        }

        return Ok(PathConstructionResult {
            path,
            original_name,
        });
    }
}

#[derive(Debug, Clone, Default)]
struct AudioCompatibilityProfile {
    direct_formats: Vec<AudioFormatRequirement>,
    output_formats: Vec<AudioFormatRequirement>,
    transcode_profile: Option<TranscodeProfile>,
    limits: TranscodeProfile,
    direct_bitrate_kbps: Option<u32>,
}

#[derive(Debug, Clone, Default)]
struct AudioFormat {
    containers: HashSet<String>,
    codecs: HashSet<String>,
    extension: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct AudioFormatRequirement {
    containers: HashSet<String>,
    codecs: HashSet<String>,
}

impl AudioFormat {
    fn is_empty(&self) -> bool {
        self.containers.is_empty() && self.codecs.is_empty()
    }
}

impl AudioFormatRequirement {
    fn is_empty(&self) -> bool {
        self.containers.is_empty() && self.codecs.is_empty()
    }

    fn matches(&self, format: &AudioFormat) -> bool {
        // MP4 MIME describes M4B bytes too, but does not authorize its extension.
        if format.extension.as_deref() == Some("m4b") && !self.containers.contains("m4b") {
            return false;
        }
        let container_matches =
            self.containers.is_empty() || !format.containers.is_disjoint(&self.containers);
        let codec_matches = self.codecs.is_empty() || !format.codecs.is_disjoint(&self.codecs);
        container_matches && (codec_matches || self.matches_ambiguous_mp4_audio(format))
    }

    fn matches_ambiguous_mp4_audio(&self, format: &AudioFormat) -> bool {
        if format.extension.as_deref() == Some("m4b")
            || !format.codecs.is_empty() || self.codecs.is_empty() {
            return false;
        }
        let source_is_mp4_audio =
            format.containers.contains("m4a") || format.containers.contains("mp4");
        let requirement_is_mp4_audio =
            self.containers.contains("m4a") || self.containers.contains("mp4");
        let requirement_accepts_common_mp4_audio = self
            .codecs
            .iter()
            .all(|codec| matches!(codec.as_str(), "aac" | "alac"));

        source_is_mp4_audio && requirement_is_mp4_audio && requirement_accepts_common_mp4_audio
    }
}

impl AudioCompatibilityProfile {
    fn is_constrained(&self) -> bool {
        !self.output_formats.is_empty() || self.transcode_profile.is_some()
    }

    fn source_is_direct_compatible(&self, source: &AudioFormat) -> bool {
        if !self.is_constrained() {
            return true;
        }
        !source.is_empty()
            && self
                .direct_formats
                .iter()
                .any(|requirement| requirement.matches(source))
    }

    fn output_is_compatible(&self, output: &AudioFormat) -> bool {
        if !self.is_constrained() {
            return true;
        }
        !output.is_empty()
            && self
                .output_formats
                .iter()
                .any(|requirement| requirement.matches(output))
    }

    fn transcode_target_label(&self) -> String {
        self.transcode_profile
            .as_ref()
            .and_then(|profile| profile.container.as_deref())
            .unwrap_or("requested profile")
            .to_string()
    }
}

fn audio_compatibility_profile(
    device_profile: Option<&serde_json::Value>,
    preferred_audio_container: Option<&str>,
) -> AudioCompatibilityProfile {
    if let Some(profile) = device_profile {
        let mut direct_formats = Vec::new();
        if let Some(profiles) = profile["DirectPlayProfiles"].as_array() {
            for direct in profiles {
                if direct["Type"]
                    .as_str()
                    .is_some_and(|kind| !kind.eq_ignore_ascii_case("Audio"))
                {
                    continue;
                }
                if let Some(requirement) =
                    audio_requirement(direct["Container"].as_str(), direct["AudioCodec"].as_str())
                {
                    direct_formats.push(requirement);
                }
            }
        }

        let transcode_profile = transcode_profile_from_device_profile(profile);
        let mut output_formats = direct_formats.clone();
        if let Some(profile) = &transcode_profile
            && let Some(requirement) =
                audio_requirement(profile.container.as_deref(), profile.audio_codec.as_deref())
        {
            output_formats.push(requirement);
        }

        return AudioCompatibilityProfile {
            direct_formats,
            output_formats,
            transcode_profile,
            limits: audio_limits_from_device_profile(profile),
            direct_bitrate_kbps: bitrate_kbps(&profile["MaxStreamingBitrate"])
                .or_else(|| target_bitrate_kbps(profile)),
        };
    }

    if let Some(container) = preferred_audio_container {
        let direct_requirement: Vec<AudioFormatRequirement> =
            audio_requirement(Some(container), Some(container))
                .into_iter()
                .collect();
        let output_formats = direct_requirement.clone();
        return AudioCompatibilityProfile {
            direct_formats: direct_requirement,
            output_formats,
            transcode_profile: Some(TranscodeProfile {max_sample_rate_hz: None, max_bit_depth: None, max_channels: None,
                container: Some(container.to_string()),
                audio_codec: Some(container.to_string()),
                max_bitrate_kbps: Some(if container.eq_ignore_ascii_case("mp3") {
                    320
                } else {
                    256
                }),
            }),
            limits: TranscodeProfile::default(),
            direct_bitrate_kbps: Some(if container.eq_ignore_ascii_case("mp3") { 320 } else { 256 }),
        };
    }

    AudioCompatibilityProfile::default()
}

/// Compare only verified source properties; absent evidence never invents a conversion.
fn source_within_limits(source: crate::domain::models::SourceAudioProperties, profile: &TranscodeProfile) -> bool {
    let within = |value: Option<u32>, max: Option<u32>| max.is_none_or(|max| value.is_none_or(|v| v <= max));
    within(source.sample_rate_hz, profile.max_sample_rate_hz)
        && within(source.bit_depth, profile.max_bit_depth)
        && within(source.channels, profile.max_channels)
}

fn direct_for_bitrate(compatibility: &AudioCompatibilityProfile, format: &AudioFormat, source_bps: Option<u32>, override_kbps: Option<u32>, source: crate::domain::models::SourceAudioProperties) -> bool {
    if !compatibility.is_constrained() {
        return source_within_limits(source, &compatibility.limits);
    }
    compatibility.source_is_direct_compatible(format)
        && source_within_limits(source, &compatibility.limits)
        && lower_bitrate_ceiling(compatibility.direct_bitrate_kbps, override_kbps)
            .is_none_or(|ceiling| source_bps.is_none_or(|bps| bps <= ceiling.saturating_mul(1000)))
}

fn lower_bitrate_ceiling(profile: Option<u32>, override_kbps: Option<u32>) -> Option<u32> {
    match (profile, override_kbps) {
        (Some(profile), Some(requested)) => Some(profile.min(requested)),
        (profile, requested) => profile.or(requested),
    }
}

pub fn song_audio_bitrate_bps(song: &crate::domain::models::Song) -> Option<u32> {
    song.provider_metadata.source_audio.audio_bitrate_bps.filter(|value| *value > 0)
        .or_else(|| song.bitrate_kbps.and_then(|value| value.checked_mul(1000)).filter(|value| *value > 0))
}

pub fn source_audio_for_song(song: &crate::domain::models::Song) -> crate::domain::models::SourceAudioProperties {
    let mut source = song.provider_metadata.source_audio;
    source.original_size_bytes = source.original_size_bytes.or(song.size_bytes.filter(|v| *v > 0));
    source.audio_bitrate_bps = song_audio_bitrate_bps(song);
    source.average_bitrate_bps = source.average_bitrate_bps.or_else(|| song.bitrate_kbps.and_then(|v| v.checked_mul(1000)).filter(|v| *v > 0));
    source
}

fn planned_duration_seconds(item: &SyncAddItem) -> u64 {
    effective_duration_seconds(item.duration_seconds, item.source_audio)
}

pub fn effective_duration_seconds(duration: u32, source: crate::domain::models::SourceAudioProperties) -> u64 {
    if duration > 0 { return u64::from(duration); }
    // Never infer from size_bytes: publication has already replaced it on a
    // second planning pass. Original evidence makes this operation idempotent.
    match (source.original_size_bytes, source.average_bitrate_bps) {
        (Some(bytes), Some(bps)) if bytes > 0 && bps > 0 =>
            (u128::from(bytes) * 8).div_ceil(u128::from(bps)).min(u128::from(u64::MAX)) as u64,
        _ => 3600,
    }
}

/// Expected output and its full capacity reservation. The difference is the
/// safety reserve; deriving it after saturation keeps all three values coherent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OutputSizeEstimate {
    pub expected_bytes: u64,
    pub reserved_bytes: u64,
}

impl OutputSizeEstimate {
    pub fn exact(bytes: u64) -> Self { Self { expected_bytes: bytes, reserved_bytes: bytes } }

    fn converted(payload: u64) -> Self {
        Self { expected_bytes: payload, reserved_bytes: payload.saturating_add(payload / 100).saturating_add(65_536) }
    }

    pub fn reserve_bytes(self) -> u64 { self.reserved_bytes - self.expected_bytes }

    pub fn saturating_add(self, other: Self) -> Self {
        Self { expected_bytes: self.expected_bytes.saturating_add(other.expected_bytes),
            reserved_bytes: self.reserved_bytes.saturating_add(other.reserved_bytes) }
    }
}

/// Converted output reserves one percent of payload plus 64 KiB per track.
/// Lossless expected bytes use effective PCM (a conservative upper bound, not a
/// compression prediction). Missing resolution uses the configured maximum or
/// 24/192 stereo. Direct copies retain exact bytes without reserve.
pub fn planned_audio_size(item: &SyncAddItem, profile: Option<&serde_json::Value>, preferred: Option<&str>) -> OutputSizeEstimate {
    let local_media_conversion = item.reason_code.as_deref() == Some(LOCAL_MEDIA_ENCODING_REASON);
    if item.media_role != crate::device::MediaRole::Music && !local_media_conversion {
        return OutputSizeEstimate::exact(item.size_bytes);
    }
    let compatibility = audio_compatibility_profile(profile, preferred);
    let format = provider_audio_format(item.provider_suffix.as_deref(), item.provider_content_type.as_deref());
    if !local_media_conversion && direct_for_bitrate(&compatibility, &format, item.original_bitrate, item.max_bitrate_override_kbps, item.source_audio) {
        return OutputSizeEstimate::exact(item.source_audio.original_size_bytes.unwrap_or(item.size_bytes));
    }
    let duration = planned_duration_seconds(item);
    let mut target = compatibility.transcode_profile.clone().unwrap_or_default();
    target.max_bitrate_kbps = lower_bitrate_ceiling(target.max_bitrate_kbps, item.max_bitrate_override_kbps);
    let target = if local_media_conversion {
        crate::transcoding::local::normalized_for_source(&target, item.source_audio)
    } else {
        target.normalized_for_source(item.source_audio)
    };
    let payload = if target.is_lossless() {
        // A legacy Subsonic server may preserve the original resolution even
        // when the device profile asks for a lower maximum. Never reserve only
        // that maximum unless the provider can actually request it.
        let (rate, depth, channels) = if local_media_conversion || item.source_audio.transcode_limits_supported {
            (target.max_sample_rate_hz, target.max_bit_depth, target.max_channels)
        } else { (item.source_audio.sample_rate_hz, item.source_audio.bit_depth.filter(|depth| *depth >= 4), item.source_audio.channels) };
        u128::from(duration).saturating_mul(u128::from(rate.unwrap_or(192_000)))
            .saturating_mul(u128::from(target.pcm_bit_depth().or(depth).unwrap_or(24)))
            .saturating_mul(u128::from(channels.unwrap_or(2))).div_ceil(8)
    } else {
        u128::from(duration).saturating_mul(u128::from(target.max_bitrate_kbps.unwrap_or(320))).saturating_mul(125)
    };
    OutputSizeEstimate::converted(payload.min(u128::from(u64::MAX)) as u64)
}

pub fn planned_audio_bytes(item: &SyncAddItem, profile: Option<&serde_json::Value>, preferred: Option<&str>) -> u64 {
    planned_audio_size(item, profile, preferred).reserved_bytes
}

#[cfg(test)]
pub fn planned_song_bytes(song: &crate::domain::models::Song, profile: Option<&serde_json::Value>, override_kbps: Option<u32>) -> u64 {
    planned_song_bytes_with_preferred(song, profile, None, override_kbps)
}

pub fn planned_song_bytes_with_preferred(song: &crate::domain::models::Song, profile: Option<&serde_json::Value>, preferred: Option<&str>, override_kbps: Option<u32>) -> u64 {
    let item = SyncAddItem { album_artist: song.album_artist.clone(), artwork: Some(artwork::TrackArtwork::from(song)),source_audio: source_audio_for_song(song), disc_number: song.disc_number,duration_seconds:song.duration_seconds,media_role:crate::device::MediaRole::Music,jellyfin_id:song.id.clone(),name:song.title.clone(),album:song.album_title.clone(),artist:song.artist_name.clone(),size_bytes:song.size_bytes.unwrap_or_else(||u64::from(song.bitrate_kbps.unwrap_or(0))*125*u64::from(song.duration_seconds)),etag:None,provider_album_id:song.album_id.clone(),provider_content_type:song.content_type.clone(),provider_suffix:song.suffix.clone(),original_bitrate:crate::sync::song_audio_bitrate_bps(&song),track_number:song.track_number,reason_code:None,reason:None,server_id:None,tier:None,is_auto_fill:true,max_bitrate_override_kbps:override_kbps};
    planned_audio_bytes(&item, profile, preferred)
}

pub fn planned_selection_bytes(items: &[DesiredItem], manifest: &DeviceManifest, profile: Option<&serde_json::Value>, preferred: Option<&str>) -> u64 {
    planned_selection_size(items, manifest, profile, preferred).reserved_bytes
}

pub fn planned_selection_size(items: &[DesiredItem], manifest: &DeviceManifest, profile: Option<&serde_json::Value>, preferred: Option<&str>) -> OutputSizeEstimate {
    let resident: std::collections::HashMap<_,_> = manifest.synced_items.iter().map(|s| ((s.jellyfin_id.as_str(),s.server_id.as_deref()),s)).collect();
    let mut unique_resident = HashMap::new();
    for item in &manifest.synced_items {
        unique_resident.entry(item.jellyfin_id.as_str()).and_modify(|value| *value = None).or_insert(Some(item));
    }
    let mut owners = HashMap::new();
    let mut ambiguous = HashSet::new();
    for item in items {
        if let Some(previous) = owners.insert(item.jellyfin_id.as_str(), item.server_id.as_deref())
            && previous != item.server_id.as_deref() { ambiguous.insert(item.jellyfin_id.as_str()); }
    }
    let metadata_key = |name: &str, album: &Option<String>, artist: &Option<String>|
        (name.to_lowercase(), album.as_ref().map(|v| v.to_lowercase()), artist.as_ref().map(|v| v.to_lowercase()));
    let mut rekeys: HashMap<_, Vec<&SyncedItem>> = HashMap::new();
    if !manifest.needs_transcoding_profile_rewrite() {
        for old in &manifest.synced_items {
            if !owners.contains_key(old.jellyfin_id.as_str())
                && manifest.is_in_place(&old.local_path, old.media_role) {
                rekeys.entry(metadata_key(&old.name, &old.album, &old.artist)).or_default().push(old);
            }
        }
    }
    let mut used_rekeys = HashSet::new();
    let mut seen = HashSet::new();
    items.iter().filter(|item| seen.insert((item.jellyfin_id.as_str(), item.server_id.as_deref())))
        .map(|i| {
            if !manifest.needs_transcoding_profile_rewrite() {
                let measured = resident.get(&(i.jellyfin_id.as_str(), i.server_id.as_deref())).copied()
                    .or_else(|| unique_resident.get(i.jellyfin_id.as_str()).copied().flatten()
                        .filter(|item| !ambiguous.contains(i.jellyfin_id.as_str())
                            && (i.server_id.is_none() || item.server_id.is_none())));
                if let Some(item) = measured
                    && item.media_role == i.media_role
                    && bitrate_stale_reason(i.original_bitrate, item.original_bitrate).is_none()
                    && manifest.is_in_place(&item.local_path, i.media_role) {
                    return OutputSizeEstimate::exact(item.size_bytes);
                }
            }
            let item = add_from_desired(i);
            if let Some(old) = rekeys.get(&metadata_key(&i.name, &i.album, &i.artist)).and_then(|candidates|
                candidates.iter().find(|old| !used_rekeys.contains(&(old.jellyfin_id.as_str(), old.server_id.as_deref()))
                    && id_change_candidate_matches(&item, old))) {
                used_rekeys.insert((old.jellyfin_id.as_str(), old.server_id.as_deref()));
                return OutputSizeEstimate::exact(old.size_bytes);
            }
            planned_audio_size(&item, profile, preferred)
        }).fold(OutputSizeEstimate::default(), OutputSizeEstimate::saturating_add)
}

pub async fn capacity_manifest_with_existing_files(manifest: &DeviceManifest, io: &dyn crate::device_io::DeviceIO)
    -> anyhow::Result<DeviceManifest> {
    let mut verified = manifest.clone();
    let mut present = Vec::with_capacity(manifest.synced_items.len());
    for item in &manifest.synced_items {
        if audiobook::resident_exists(manifest, &item.local_path, io).await? { present.push(item.clone()); }
    }
    verified.synced_items = present;
    Ok(verified)
}

fn add_from_desired(item: &DesiredItem) -> SyncAddItem {
    SyncAddItem { artwork: item.artwork.clone(),
        album_artist: item.album_artist.clone(),
        source_audio: item.source_audio, disc_number: item.disc_number, duration_seconds: item.duration_seconds,
        media_role: item.media_role, jellyfin_id: item.jellyfin_id.clone(), name: item.name.clone(),
        album: item.album.clone(), artist: item.artist.clone(), size_bytes: item.size_bytes, etag: item.etag.clone(),
        provider_album_id: item.provider_album_id.clone(), provider_content_type: item.provider_content_type.clone(),
        provider_suffix: item.provider_suffix.clone(), original_bitrate: item.original_bitrate, track_number: item.track_number,
        reason_code: None, reason: None, server_id: item.server_id.clone(), tier: None, is_auto_fill: false,
        max_bitrate_override_kbps: None,
    }
}

pub fn estimate_delta_outputs(delta: &mut SyncDelta, profile: Option<&serde_json::Value>, preferred: Option<&str>) {
    for item in &mut delta.adds { item.size_bytes = planned_audio_bytes(item, profile, preferred); }
}

/// Goal encoding may reserve less than a retained file actually occupies. In
/// that case replace the file; keeping it would violate the selection budget.
pub fn replace_oversized_goal_residents(delta: &mut SyncDelta, desired: &[DesiredItem], manifest: &DeviceManifest,
    overrides: &HashMap<(String, Option<String>), u32>) {
    let existing: HashSet<_> = delta.adds.iter().map(|item| (item.jellyfin_id.clone(), item.server_id.clone())).collect();
    for item in desired {
        let key = (item.jellyfin_id.clone(), item.server_id.clone());
        if !overrides.contains_key(&key) || existing.contains(&key) { continue; }
        let rekey = delta.id_changes.iter().find(|change| change.new_jellyfin_id == item.jellyfin_id
            && compatible_optional_eq(&change.source_server_id, &item.server_id));
        let old_id = rekey.map(|change| change.old_jellyfin_id.as_str()).unwrap_or(&item.jellyfin_id);
        let resident = manifest.synced_items.iter().find(|old| old.jellyfin_id == old_id
            && compatible_optional_eq(&old.server_id, &item.server_id));
        if resident.is_none_or(|old| old.size_bytes <= item.size_bytes) { continue; }
        let mut replacement = add_from_desired(item);
        replacement.is_auto_fill = true;
        replacement.max_bitrate_override_kbps = overrides.get(&key).copied();
        delta.adds.push(annotate_add(replacement, "encoding-budget-change"));
        let old = resident.expect("resident size was checked above");
        if !delta.deletes.iter().any(|delete| delete.local_path == old.local_path) {
            delta.deletes.push(annotate_delete(SyncDeleteItem {
                jellyfin_id: old.jellyfin_id.clone(), local_path: old.local_path.clone(), name: old.name.clone(),
                reason_code: None, reason: None,
            }, "encoding-budget-change"));
        }
        if rekey.is_none() { delta.unchanged = delta.unchanged.saturating_sub(1); }
    }
}

#[cfg(test)]
pub fn scanned_audio_compatible(profile: Option<&serde_json::Value>, preferred: Option<&str>, extension: &str, codec: &str, bitrate: Option<u32>) -> bool {
    scanned_audio_compatible_with_properties(profile, preferred, extension, codec, bitrate, Default::default())
}

pub fn scanned_audio_compatible_with_properties(profile: Option<&serde_json::Value>, preferred: Option<&str>, extension: &str, codec: &str, bitrate: Option<u32>, source: crate::domain::models::SourceAudioProperties) -> bool {
    let compatibility = audio_compatibility_profile(profile, preferred);
    let mut format = provider_audio_format(Some(extension), None);
    format.codecs = [codec.to_ascii_lowercase()].into_iter().collect();
    let ceiling = if compatibility.source_is_direct_compatible(&format) {
        compatibility.direct_bitrate_kbps
    } else {
        compatibility.transcode_profile.as_ref()
            .and_then(|profile| profile.normalized_for_source(source).max_bitrate_kbps)
    };
    compatibility.output_is_compatible(&format)
        && source_within_limits(source, &compatibility.limits)
        && ceiling
            .is_none_or(|ceiling| bitrate.is_some_and(|bps| bps <= ceiling.saturating_mul(1050)))
}

fn audio_limits_from_device_profile(profile: &serde_json::Value) -> TranscodeProfile {
    let value = |key: &str| profile[key].as_u64().and_then(|v| u32::try_from(v).ok()).filter(|v| *v > 0);
    TranscodeProfile { max_sample_rate_hz: value("MaxAudioSampleRate"), max_bit_depth: value("MaxAudioBitDepth"),
        max_channels: value("MaxAudioChannels"), ..Default::default() }
}

pub(crate) fn transcode_profile_from_device_profile(profile: &serde_json::Value) -> Option<TranscodeProfile> {
    let transcode = profile["TranscodingProfiles"]
        .as_array()?
        .iter()
        .find(|candidate| {
            candidate["Type"]
                .as_str()
                .is_none_or(|kind| kind.eq_ignore_ascii_case("Audio"))
        })?;
    let container = transcode["Container"]
        .as_str()
        .map(|container| container.to_string());
    let audio_codec = transcode["AudioCodec"]
        .as_str()
        .map(|codec| codec.to_string());

    Some(TranscodeProfile {
        container,
        audio_codec,
        max_bitrate_kbps: target_bitrate_kbps(profile),
        ..audio_limits_from_device_profile(profile)
    })
}

pub fn target_bitrate_kbps(profile: &serde_json::Value) -> Option<u32> {
    bitrate_kbps(&profile["MusicStreamingTranscodingBitrate"])
        .or_else(|| bitrate_kbps(&profile["MaxStreamingBitrate"]))
}

fn bitrate_kbps(value: &serde_json::Value) -> Option<u32> {
    let bitrate = value.as_u64()?;
    if bitrate >= 1000 {
        u32::try_from(bitrate / 1000).ok().filter(|v| *v > 0)
    } else {
        u32::try_from(bitrate).ok().filter(|v| *v > 0)
    }
}

fn provider_audio_format(suffix: Option<&str>, content_type: Option<&str>) -> AudioFormat {
    let mut format = AudioFormat::default();
    if let Some(suffix) = suffix {
        add_source_suffix_format(&mut format, suffix);
        format.extension = clean_audio_extension(suffix);
    }
    if let Some(content_type) = content_type {
        add_content_type_format(&mut format, content_type);
        if format.extension.is_none() {
            format.extension = extension_from_content_type(content_type).map(str::to_string);
        }
    }
    format
}

fn sync_media_audio_format(media: &crate::providers::SyncMediaRepresentation) -> AudioFormat {
    let mut format = provider_audio_format(Some(&media.container), None);
    add_audio_codec_keys(&mut format.codecs, &media.codec);
    format
}

pub fn sync_direct_media_compatible(
    device_profile: Option<&serde_json::Value>,
    preferred_audio_container: Option<&str>,
    media: &crate::providers::SyncMediaRepresentation,
    max_bitrate_override_kbps: Option<u32>,
) -> bool {
    direct_for_bitrate(
        &audio_compatibility_profile(device_profile, preferred_audio_container),
        &sync_media_audio_format(media), media.source_audio.audio_bitrate_bps,
        max_bitrate_override_kbps, media.source_audio,
    )
}

pub(crate) const LOCAL_MEDIA_ENCODING_REASON: &str = "local-encoding";

pub(crate) fn sync_local_media_compatible(
    device_profile: Option<&serde_json::Value>,
    preferred_audio_container: Option<&str>,
    media: &crate::providers::SyncMediaRepresentation,
    max_bitrate_override_kbps: Option<u32>,
) -> bool {
    validate_local_conversion(
        &audio_compatibility_profile(device_profile, preferred_audio_container),
        device_profile,
        media.source_audio,
        max_bitrate_override_kbps,
    )
    .is_ok()
}

fn validate_local_conversion(
    compatibility: &AudioCompatibilityProfile,
    device_profile: Option<&serde_json::Value>,
    source_audio: crate::domain::models::SourceAudioProperties,
    max_bitrate_override_kbps: Option<u32>,
) -> Result<TranscodeProfile> {
    let mut profile = compatibility
        .transcode_profile
        .clone()
        .context("Local conversion requires an audio target")?;
    if let Some(device_profile) = device_profile {
        crate::transcoding::local::validate_profile(device_profile)?;
    }
    profile.max_bitrate_kbps = lower_bitrate_ceiling(profile.max_bitrate_kbps, max_bitrate_override_kbps);
    let normalized = crate::transcoding::local::normalized_for_source(&profile, source_audio);
    anyhow::ensure!(profile.max_bitrate_kbps.is_none_or(|ceiling| normalized.max_bitrate_kbps.is_none_or(|rate| rate <= ceiling)), "No local encoder bitrate meets the requested ceiling");
    crate::transcoding::local::resolve(&normalized)?;
    Ok(normalized)
}

fn audio_requirement(
    container: Option<&str>,
    codec: Option<&str>,
) -> Option<AudioFormatRequirement> {
    let mut requirement = AudioFormatRequirement::default();
    if let Some(container) = container {
        add_audio_container_keys(&mut requirement.containers, container);
    }
    if let Some(codec) = codec {
        add_audio_codec_keys(&mut requirement.codecs, codec);
    }
    (!requirement.is_empty()).then_some(requirement)
}

fn add_source_suffix_format(format: &mut AudioFormat, value: &str) {
    for part in value.split(',') {
        let Some(key) = normalized_audio_key(part) else {
            continue;
        };
        add_audio_container_key(&mut format.containers, &key);
        if is_self_describing_audio_key(&key) {
            add_audio_codec_key(&mut format.codecs, &key);
        }
    }
}

fn add_content_type_format(format: &mut AudioFormat, value: &str) {
    for part in value.split(',') {
        let Some(key) = normalized_audio_key(part) else {
            continue;
        };
        match key.as_str() {
            "mp3" | "flac" | "aac" | "opus" | "wav" => {
                add_audio_container_key(&mut format.containers, &key);
                add_audio_codec_key(&mut format.codecs, &key);
            }
            "m4a" | "mp4" | "ogg" | "oga" => {
                add_audio_container_key(&mut format.containers, &key);
            }
            "vorbis" => {
                add_audio_codec_key(&mut format.codecs, &key);
            }
            _ => {}
        }
    }
}

fn add_audio_container_keys(keys: &mut HashSet<String>, value: &str) {
    for part in value.split(',') {
        if let Some(key) = normalized_audio_key(part) {
            add_audio_container_key(keys, &key);
        }
    }
}

fn add_audio_codec_keys(keys: &mut HashSet<String>, value: &str) {
    for part in value.split(',') {
        if let Some(key) = normalized_audio_key(part) {
            add_audio_codec_key(keys, &key);
        }
    }
}

fn add_audio_container_key(keys: &mut HashSet<String>, key: &str) {
    match key {
        "mp3" | "mpeg" => {
            keys.insert("mp3".to_string());
        }
        "flac" | "x-flac" => {
            keys.insert("flac".to_string());
        }
        "mp4" | "m4a" => {
            keys.insert("mp4".to_string());
            keys.insert("m4a".to_string());
        }
        "ogg" | "oga" => {
            keys.insert("ogg".to_string());
            keys.insert("oga".to_string());
        }
        "aac" => {
            keys.insert("aac".to_string());
        }
        "opus" => {
            keys.insert("opus".to_string());
        }
        "wav" | "wave" | "audio/wav" | "audio/x-wav" => {
            keys.insert("wav".to_string());
        }
        other => {
            keys.insert(other.to_string());
        }
    }
}

fn add_audio_codec_key(keys: &mut HashSet<String>, key: &str) {
    match key {
        "mp3" | "mpeg" => {
            keys.insert("mp3".to_string());
        }
        "flac" | "x-flac" => {
            keys.insert("flac".to_string());
        }
        "aac" => {
            keys.insert("aac".to_string());
        }
        "vorbis" => {
            keys.insert("vorbis".to_string());
        }
        "opus" => {
            keys.insert("opus".to_string());
        }
        "wav" | "wave" | "audio/wav" | "audio/x-wav" | "pcm_s16le" | "pcm" => {
            keys.insert("pcm_s16le".to_string());
            keys.insert("pcm".to_string());
        }
        other => {
            keys.insert(other.to_string());
        }
    }
}

fn is_self_describing_audio_key(key: &str) -> bool {
    matches!(key, "mp3" | "flac" | "aac" | "opus" | "wav" | "wave")
}

fn normalized_audio_key(value: &str) -> Option<String> {
    let normalized = value
        .split(';')
        .next()
        .unwrap_or(value)
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }

    Some(
        match normalized.as_str() {
            "audio/mpeg" | "audio/mp3" | "mpeg" | "mpga" => "mp3",
            "audio/flac" | "audio/x-flac" | "x-flac" => "flac",
            "audio/mp4" | "audio/x-m4a" => "m4a",
            "audio/aac" | "audio/aacp" => "aac",
            "audio/ogg" | "application/ogg" => "ogg",
            "audio/opus" => "opus",
            "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "wav",
            "application/octet-stream" | "binary/octet-stream" => return None,
            other => other,
        }
        .to_string(),
    )
}

fn clean_audio_extension(value: &str) -> Option<String> {
    let extension = value.trim().trim_start_matches('.').to_ascii_lowercase();
    if extension.is_empty() || extension.contains('/') {
        None
    } else {
        Some(extension)
    }
}

fn extension_from_content_type(content_type: &str) -> Option<&'static str> {
    match normalized_audio_key(content_type)?.as_str() {
        "mp3" | "mpeg" => Some("mp3"),
        "flac" | "x-flac" => Some("flac"),
        "ogg" | "oga" | "vorbis" => Some("ogg"),
        "opus" => Some("opus"),
        "wav" | "wave" => Some("wav"),
        "mp4" | "m4a" | "aac" => Some("m4a"),
        _ => None,
    }
}

fn is_generic_binary_content_type(content_type: &str) -> bool {
    let content_type = content_type
        .split(';')
        .next()
        .unwrap_or(content_type)
        .trim()
        .to_ascii_lowercase();
    matches!(
        content_type.as_str(),
        "application/octet-stream" | "binary/octet-stream"
    )
}

/// Original inputs only need permission to enter native probing. Their formats
/// need not be playable on the device; the encoded output is validated separately.
fn local_original_content_type_is_allowed(content_type: Option<&str>) -> bool {
    let Some(content_type) = content_type else {
        return true;
    };
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    media_type
        .strip_prefix("audio/")
        .is_some_and(|subtype| !subtype.is_empty())
        || media_type == "application/ogg"
        || is_generic_binary_content_type(&media_type)
}

/// Match the path the response-based logic will choose, or defer until its format is known.
fn predictable_music_extension(
    compatibility: &AudioCompatibilityProfile,
    source: &AudioFormat,
    profile: Option<&TranscodeProfile>,
) -> Option<String> {
    let Some(profile) = profile else { return source.extension.clone(); };
    let expected = profile.container.as_deref().and_then(clean_audio_extension)?;
    // A requested transcode can legally return any compatible output. Do not
    // predict from the requested container when another response extension is possible.
    for requirement in &compatibility.output_formats {
        if requirement.containers.is_empty() { return None; }
        for container in &requirement.containers {
            if extension_from_content_type(container) != Some(expected.as_str()) {
                return None;
            }
        }
    }
    (!compatibility.output_formats.is_empty()).then_some(expected)
}

async fn mark_operation_item_handled(
    operation_manager: &Arc<SyncOperationManager>,
    operation_id: &str,
    skipped_bytes: u64,
) {
    operation_manager
        .modify_operation(operation_id, |operation| {
            operation.files_completed += 1;
            let adjusted_total = operation.total_bytes.saturating_sub(skipped_bytes);
            operation.total_bytes = adjusted_total.max(operation.bytes_transferred);
        })
        .await;
}

async fn mark_operation_preparing_file(
    operation_manager: &Arc<SyncOperationManager>,
    operation_id: &str,
    file_name: &str,
    bytes_total: u64,
) {
    operation_manager
        .modify_operation(operation_id, |operation| {
            operation.current_file = Some(file_name.to_string());
            operation.bytes_current = 0;
            operation.bytes_total = bytes_total;
        })
        .await;
}

async fn wait_for_operation_cancellation(
    operation_manager: &SyncOperationManager,
    operation_id: &str,
) {
    while !operation_manager.is_cancelled(operation_id).await {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Sanitizes a path component by removing/replacing invalid filesystem characters.
///
/// Also strips trailing dots and spaces — forbidden by FAT32/Windows for both
/// files and folders (e.g. `"Once upon a..."` → `"Once upon a"`).
fn sanitize_path_component(component: &str) -> String {
    component
        .chars()
        .map(|c| match c {
            // Invalid characters for Windows/FAT32
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            // Control characters
            c if c.is_control() => '_',
            // Valid character
            c => c,
        })
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .to_string()
}

/// Truncates a path component (artist or album folder) to `max_len` characters.
///
/// Uses `chars().count()` for character-aware length (not byte length), safe for Unicode.
/// Always strips trailing spaces and dots — forbidden by FAT32 regardless of truncation.
/// Falls back to `"_"` if the result would be empty (all chars stripped), preventing
/// invalid empty path components like `Music//Album/track.flac`.
fn truncate_component(component: &str, max_len: usize) -> String {
    let source: String = if component.chars().count() <= max_len {
        component.to_string()
    } else {
        component.chars().take(max_len).collect()
    };
    let cleaned = source.trim_end_matches([' ', '.']);
    if cleaned.is_empty() {
        "_".to_string()
    } else {
        cleaned.to_string()
    }
}

/// Truncates a filename (base + extension) to `max_len` characters, preserving the extension.
///
/// The extension is always preserved — only the base name is truncated.
/// Strips trailing spaces and dots from the base after truncation (FAT32 requirement).
/// In the pathological case where the extension itself is ≥ max_len characters, the extension
/// is truncated to fit (dot + first N-1 chars) rather than dropping it — preserving extension
/// is more important than strict length compliance for device compatibility.
fn truncate_filename(base: &str, extension: &str, max_len: usize) -> String {
    let ext_len = extension.chars().count() + 1; // +1 for the '.' separator
    if ext_len >= max_len {
        // Pathological: extension itself fills the limit.
        // Return a truncated extension rather than dropping it entirely.
        let truncated_ext: String = extension.chars().take(max_len.saturating_sub(1)).collect();
        let clean_ext = truncated_ext.trim_end_matches([' ', '.']);
        return format!(".{}", clean_ext);
    }
    let max_base_len = max_len - ext_len;
    let truncated_base: String = base.chars().take(max_base_len).collect();
    let clean_base = truncated_base.trim_end_matches([' ', '.']);
    format!("{}.{}", clean_base, extension)
}

fn is_missing_delete_error(error: &anyhow::Error) -> bool {
    if error
        .downcast_ref::<std::io::Error>()
        .map(|io| io.kind() == std::io::ErrorKind::NotFound)
        .unwrap_or(false)
    {
        return true;
    }

    let message = error.to_string().to_ascii_lowercase();
    message.contains("os error 2")
        || message.contains("mtp path component not found:")
        || message.contains("libmtp: path component") && message.contains("not found")
}

fn component_looks_like_windows_drive(component: &str) -> bool {
    component.len() == 2
        && component.as_bytes()[1] == b':'
        && component.as_bytes()[0].is_ascii_alphabetic()
}

fn normalized_relative_components_are_safe(path: &str) -> bool {
    path.split('/').enumerate().all(|(index, component)| {
        !component.is_empty()
            && component != "."
            && component != ".."
            && !(index == 0 && component_looks_like_windows_drive(component))
    })
}

fn normalize_delete_relative_path(path: &str) -> Option<String> {
    let candidate = Path::new(path);
    if candidate.is_absolute()
        || candidate.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::Prefix(_)
                    | std::path::Component::RootDir
            )
        })
    {
        return None;
    }

    let normalized_path = path.replace('\\', "/");
    if normalized_path.is_empty()
        || normalized_path.starts_with('/')
        || normalized_path.ends_with('/')
        || !normalized_relative_components_are_safe(&normalized_path)
    {
        return None;
    }

    Some(normalized_path)
}

fn normalize_managed_subfolder(managed_subfolder: &str) -> Option<String> {
    let normalized = managed_subfolder
        .replace('\\', "/")
        .trim_matches('/')
        .to_string();
    if normalized.is_empty() {
        return Some(String::new());
    }
    normalized_relative_components_are_safe(&normalized).then_some(normalized)
}

fn relative_path_is_in_managed_subfolder(path: &str, managed_subfolder: &str) -> bool {
    let Some(normalized_path) = normalize_delete_relative_path(path) else {
        return false;
    };
    let Some(normalized_managed) = normalize_managed_subfolder(managed_subfolder) else {
        return false;
    };

    normalized_managed.is_empty()
        || normalized_path
            .strip_prefix(&format!("{}/", normalized_managed))
            .is_some()
}

fn validate_delete_path_for_managed_zone(
    device_path: &Path,
    managed_path: &Path,
    managed_subfolder: Option<&str>,
    local_path: &str,
    is_mtp: bool,
    owned_manifest_paths: &HashSet<String>,
) -> std::result::Result<(), String> {
    if owned_manifest_paths.contains(&normalized_device_folder(local_path)) {
        validate_owned_manifest_delete_path(device_path, local_path, is_mtp)?;
        return Ok(());
    }

    let Some(managed_subfolder) = managed_subfolder else {
        return Err("Failed to resolve managed subfolder - refusing to delete".to_string());
    };

    if !relative_path_is_in_managed_subfolder(local_path, managed_subfolder) {
        return Err("File is not in managed zone - refusing to delete".to_string());
    }

    if is_mtp {
        return Ok(());
    }

    let file_path = device_path.join(local_path);
    match file_path.canonicalize() {
        Ok(absolute_file_path) => {
            let absolute_managed_path = managed_path
                .canonicalize()
                .map_err(|e| format!("Failed to resolve managed path: {}", e))?;
            if !absolute_file_path.starts_with(&absolute_managed_path) {
                return Err("File is not in managed zone - refusing to delete".to_string());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Failed to resolve file path: {}", e)),
    }

    Ok(())
}

fn validate_owned_manifest_delete_path(
    device_path: &Path,
    local_path: &str,
    is_mtp: bool,
) -> std::result::Result<(), String> {
    validate_device_relative_path(local_path)?;
    if is_mtp {
        return Ok(());
    }

    let file_path = device_path.join(local_path);
    match file_path.canonicalize() {
        Ok(absolute_file_path) => {
            let absolute_device_path = device_path
                .canonicalize()
                .map_err(|e| format!("Failed to resolve device path: {}", e))?;
            if !absolute_file_path.starts_with(&absolute_device_path) {
                return Err("File is not on device - refusing to delete".to_string());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Failed to resolve file path: {}", e)),
    }

    Ok(())
}

/// Validate before creating parents, then inspect immediately before the verified write.
/// Ownership is required for other media; selected music may replace its exact output path.
async fn inspect_sync_destination(
    io: &dyn crate::device_io::DeviceIO,
    device_path: &Path,
    music_folder: Option<&str>,
    media_role: crate::device::MediaRole,
    rel_path: &str,
    is_mtp: bool,
    owned: &HashSet<String>,
) -> Result<bool> {
    validate_device_relative_path(rel_path).map_err(anyhow::Error::msg)?;
    let is_music = media_role == crate::device::MediaRole::Music;
    if is_music {
        let folder = music_folder.context("Cannot resolve configured music folder")?;
        anyhow::ensure!(relative_path_is_in_managed_subfolder(rel_path, folder),
            "Destination is outside configured music folder; file preserved");
        if !is_mtp {
            let root = tokio::fs::canonicalize(device_path).await
                .context("Failed to resolve device root")?;
            let managed = device_path.join(folder);
            // Inspect existing ancestors before ensure_dir can follow a symlink.
            let mut ancestor = device_path.join(rel_path);
            loop {
                match tokio::fs::canonicalize(&ancestor).await {
                    Ok(resolved) => {
                        anyhow::ensure!(resolved.starts_with(&root),
                            "Destination escapes the device; file preserved");
                        if ancestor.starts_with(&managed) {
                            let resolved_music = tokio::fs::canonicalize(&managed).await
                                .context("Failed to resolve configured music folder")?;
                            anyhow::ensure!(resolved.starts_with(&resolved_music),
                                "Destination escapes configured music folder; file preserved");
                        }
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        anyhow::ensure!(ancestor.pop(), "Destination has no accessible parent");
                    }
                    Err(error) => return Err(error).context("Failed to resolve destination path"),
                }
            }
        }
    }
    if let Some((parent, _)) = rel_path.rsplit_once('/') {
        io.ensure_dir(parent).await
            .with_context(|| format!("Failed to create destination parent '{parent}'"))?;
    }
    let exists = io.file_length(rel_path).await
        .with_context(|| format!("Failed to inspect destination '{rel_path}'"))?.is_some();
    let untracked = exists && !owned.contains(&normalized_device_folder(rel_path));
    // A name made for one item can only hold what an interrupted transfer of it left.
    anyhow::ensure!(!untracked || is_music || apple_sync::is_ours(rel_path),
        "Destination exists outside manifest ownership for this media type; file preserved");
    Ok(untracked)
}

fn normalized_device_folder(path: &str) -> String {
    path.replace('\\', "/").trim_matches('/').to_string()
}

fn validate_device_relative_path(path: &str) -> std::result::Result<(), String> {
    let normalized = path.replace('\\', "/");
    if normalized.starts_with('/') || Path::new(&normalized).is_absolute() {
        return Err("Device path must be relative".to_string());
    }
    if normalized.split('/').any(|component| {
        component.is_empty() || component == "." || component == ".." || component.contains(':')
    }) {
        return Err(
            "Device path must not contain empty, current, parent, or drive-prefix components"
                .to_string(),
        );
    }
    Ok(())
}

fn validate_device_relative_folder(path: &str) -> std::result::Result<String, String> {
    let normalized = normalized_device_folder(path);
    if normalized.is_empty() {
        return Ok(normalized);
    }
    validate_device_relative_path(&normalized)?;
    Ok(normalized)
}

pub(crate) fn device_path_in_or_equal(path: &str, folder: &str) -> bool {
    let path = normalized_device_folder(path);
    let folder = normalized_device_folder(folder);
    if folder.is_empty() {
        return true;
    }
    path == folder || path.starts_with(&format!("{folder}/"))
}

fn prefixed_device_path(folder: &str, filename: &str) -> String {
    let folder = normalized_device_folder(folder);
    let filename = filename.replace('\\', "/").trim_matches('/').to_string();
    if folder.is_empty() {
        filename
    } else {
        format!("{folder}/{filename}")
    }
}

fn relative_device_path_from_folder(from_folder: &str, target_path: &str) -> String {
    let normalized_from = normalized_device_folder(from_folder);
    let normalized_target = normalized_device_folder(target_path);
    let from_parts: Vec<&str> = normalized_from
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let target_parts: Vec<&str> = normalized_target
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let mut common = 0;
    while common < from_parts.len()
        && common < target_parts.len()
        && from_parts[common] == target_parts[common]
    {
        common += 1;
    }

    let mut rel_parts: Vec<String> = Vec::new();
    rel_parts.extend((common..from_parts.len()).map(|_| "..".to_string()));
    rel_parts.extend(
        target_parts[common..]
            .iter()
            .map(|part| (*part).to_string()),
    );
    if rel_parts.is_empty() {
        ".".to_string()
    } else {
        rel_parts.join("/")
    }
}

fn playlist_manifest_rel_path(filename: &str, playlist_subfolder: &str) -> String {
    let normalized_filename = filename.replace('\\', "/").trim_matches('/').to_string();
    if normalized_filename.contains('/') {
        normalized_filename
    } else {
        prefixed_device_path(playlist_subfolder, &normalized_filename)
    }
}

fn planned_playlist_filenames(playlist_items: &[PlaylistSyncItem]) -> HashMap<&str, String> {
    let mut used_filenames: HashSet<String> = HashSet::new();
    let mut filenames = HashMap::new();

    for playlist in playlist_items {
        let sanitized_name = sanitize_path_component(&playlist.name);
        let base_name = if sanitized_name.is_empty() {
            playlist.jellyfin_id[..playlist.jellyfin_id.len().min(32)].to_string()
        } else {
            sanitized_name
        };
        let candidate = truncate_filename(&base_name, "m3u", 255);
        let filename = if used_filenames.contains(&candidate) {
            let id_tag = &playlist.jellyfin_id[..8.min(playlist.jellyfin_id.len())];
            let tagged = format!("{} ({})", base_name, id_tag);
            truncate_filename(&tagged, "m3u", 255)
        } else {
            candidate
        };
        used_filenames.insert(filename.clone());
        filenames.insert(playlist.jellyfin_id.as_str(), filename);
    }

    filenames
}

pub fn destructive_cleanup_count(delta: &SyncDelta, manifest: &DeviceManifest) -> usize {
    let playlist_subfolder = manifest
        .resolved_playlist_path()
        .map(normalized_device_folder)
        .or_else(|| {
            manifest
                .managed_paths
                .first()
                .map(|path| normalized_device_folder(path))
        })
        .unwrap_or_default();
    let planned_filenames = planned_playlist_filenames(&delta.playlists);
    let active_ids: HashSet<&str> = delta
        .playlists
        .iter()
        .map(|playlist| playlist.jellyfin_id.as_str())
        .collect();
    let mut playlist_cleanup_paths = HashSet::new();

    let on_ipod = manifest.mode == crate::device::DeviceMode::Apple;
    for entry in &manifest.playlists {
        // In the database of the iPod there is no file to replace.
        if on_ipod && active_ids.contains(entry.jellyfin_id.as_str())
            && apple_sync::recorded_playlist(&entry.filename).is_some() { continue; }
        let old_path = playlist_manifest_rel_path(&entry.filename, &playlist_subfolder);
        if !active_ids.contains(entry.jellyfin_id.as_str()) {
            playlist_cleanup_paths.insert(old_path);
            continue;
        }
        if let Some(planned_filename) = planned_filenames.get(entry.jellyfin_id.as_str()) {
            let new_path = prefixed_device_path(&playlist_subfolder, planned_filename);
            if old_path != new_path {
                playlist_cleanup_paths.insert(old_path);
            }
        }
    }

    // Readd pairs (same jellyfin_id in both adds and deletes) are file replacements, not removals.
    let readd_ids: HashSet<&str> = delta.adds.iter().map(|a| a.jellyfin_id.as_str()).collect();
    let net_deletes = delta
        .deletes
        .iter()
        .filter(|d| !readd_ids.contains(d.jellyfin_id.as_str()))
        .count();
    net_deletes + playlist_cleanup_paths.len()
}

pub struct ProviderSyncSource {    pub local_encoding_servers: HashSet<String>,
    pub provider: Arc<dyn MediaProvider>,
    pub transcoding_profile: Option<serde_json::Value>,
    pub providers_by_server: std::collections::HashMap<String, Arc<dyn MediaProvider>>,
}

/// Captured once at admission; subsequent UI selection cannot redirect any part
/// of an operation to another device.
#[derive(Clone)]
pub struct SyncTarget {
    pub path: std::path::PathBuf,
    pub manifest: crate::device::DeviceManifest,
    pub io: Arc<dyn crate::device_io::DeviceIO>,
    pub observation: u64,
}

impl
    From<(
        std::path::PathBuf,
        crate::device::DeviceManifest,
        Arc<dyn crate::device_io::DeviceIO>,
        u64,
    )> for SyncTarget
{
    fn from(
        (path, manifest, io, observation): (
            std::path::PathBuf,
            crate::device::DeviceManifest,
            Arc<dyn crate::device_io::DeviceIO>,
            u64,
        ),
    ) -> Self {
        Self {
            path,
            manifest,
            io,
            observation,
        }
    }
}

#[derive(Default)]
struct StagingBudget {
    used: u64,
    complete_bytes: u64,
    partial_files: usize,
    growth_waiters: usize,
    oversized_active: bool,
}

struct StagedByteLimiter {
    max: u64,
    budget: Mutex<StagingBudget>,
    notify: Notify,
}

impl StagedByteLimiter {
    fn new(max: u64) -> Self {
        Self {
            max,
            budget: Mutex::new(StagingBudget::default()),
            notify: Notify::new(),
        }
    }

    fn used(&self) -> u64 {
        self.budget.lock().unwrap_or_else(|p| p.into_inner()).used
    }

    async fn acquire(
        self: &Arc<Self>,
        bytes: u64,
        operation_manager: &SyncOperationManager,
        operation_id: &str,
    ) -> Result<(StagedBytePermit, Duration)> {
        anyhow::ensure!(
            bytes <= self.max,
            "File too large to reserve for staging ({} bytes > {} byte queue limit)",
            bytes,
            self.max
        );
        self.acquire_reservation(bytes, false, operation_manager, operation_id).await
    }

    async fn acquire_oversized(
        self: &Arc<Self>,
        bytes: u64,
        temp_dir: std::path::PathBuf,
        operation_manager: &SyncOperationManager,
        operation_id: &str,
    ) -> Result<(StagedBytePermit, Duration)> {
        anyhow::ensure!(
            bytes <= crate::sync_performance::MAX_STAGING_BYTES,
            "Audiobook needs {bytes} bytes of temporary space, exceeding the {} byte staging limit",
            crate::sync_performance::MAX_STAGING_BYTES,
        );
        let (permit, waited) = self
            .acquire_reservation(bytes, true, operation_manager, operation_id)
            .await?;
        let free = tokio::task::spawn_blocking(move || crate::device::get_storage_info_free_bytes(&temp_dir))
            .await?
            .context("Cannot check free space for audiobook staging")?;
        anyhow::ensure!(
            bytes <= free,
            "Audiobook needs {bytes} bytes of temporary space, but only {free} bytes are available on this computer"
        );
        Ok((permit, waited))
    }

    async fn acquire_reservation(
        self: &Arc<Self>,
        bytes: u64,
        oversized: bool,
        operation_manager: &SyncOperationManager,
        operation_id: &str,
    ) -> Result<(StagedBytePermit, Duration)> {
        let started = std::time::Instant::now();
        loop {
            if operation_manager.is_cancelled(operation_id).await {
                anyhow::bail!("Cancelled while waiting for staging byte capacity");
            }
            let notified = self.notify.notified();
            {
                let mut budget = self.budget.lock().unwrap_or_else(|p| p.into_inner());
                let available = if oversized {
                    budget.used == 0 && budget.partial_files == 0
                } else {
                    bytes <= self.max.saturating_sub(budget.used)
                };
                if !budget.oversized_active && available {
                    budget.used += bytes;
                    budget.partial_files += 1;
                    budget.oversized_active = oversized;
                    return Ok((
                        StagedBytePermit {
                            limiter: Arc::clone(self),
                            bytes,
                            limit: if oversized { bytes } else { self.max },
                            oversized,
                            complete: false,
                            output_headroom: 0,
                        },
                        started.elapsed(),
                    ));
                }
            }
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    }
}

// A dropped/cancelled growth future must stop counting as a blocked producer.
struct StagingGrowthWaiter<'a> {
    limiter: &'a StagedByteLimiter,
    registered: bool,
}

impl Drop for StagingGrowthWaiter<'_> {
    fn drop(&mut self) {
        if self.registered {
            self.limiter
                .budget
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .growth_waiters -= 1;
            self.limiter.notify.notify_waiters();
        }
    }
}

struct StagedBytePermit {
    limiter: Arc<StagedByteLimiter>,
    bytes: u64,
    limit: u64,
    oversized: bool,
    complete: bool,
    output_headroom: u64,
}

impl StagedBytePermit {
    async fn reserve_to(
        &mut self,
        bytes: u64,
        operation_manager: &SyncOperationManager,
        operation_id: &str,
    ) -> Result<Duration> {
        self.reserve_total(
            bytes.saturating_add(self.output_headroom),
            operation_manager,
            operation_id,
        )
        .await
    }

    async fn reserve_total(
        &mut self,
        total: u64,
        operation_manager: &SyncOperationManager,
        operation_id: &str,
    ) -> Result<Duration> {
        let bytes = total.saturating_sub(self.bytes);
        const CAPACITY_ERROR: &str = "Staging byte capacity exhausted by an underestimated or unknown file size; increase sync_performance.staging_max_mib or reduce staging_max_tracks";
        anyhow::ensure!(
            bytes <= self.limit.saturating_sub(self.bytes),
            CAPACITY_ERROR
        );
        let started = std::time::Instant::now();
        let mut waiter = StagingGrowthWaiter {
            limiter: &self.limiter,
            registered: false,
        };
        loop {
            if operation_manager.is_cancelled(operation_id).await {
                anyhow::bail!("Cancelled while growing staging reservation");
            }
            let notified = self.limiter.notify.notified();
            {
                let mut budget = self
                    .limiter
                    .budget
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if bytes <= self.limit.saturating_sub(budget.used) {
                    budget.used += bytes;
                    self.bytes += bytes;
                    return Ok(started.elapsed());
                }
                if !waiter.registered {
                    budget.growth_waiters += 1;
                    waiter.registered = true;
                }
                // Ready/writing files can release bytes; active partial producers can
                // still finish. Only fail when every partial producer is blocked and
                // no complete file can release capacity, preventing a circular wait.
                if budget.complete_bytes == 0 && budget.growth_waiters == budget.partial_files {
                    anyhow::bail!(CAPACITY_ERROR);
                }
            }
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    }

    fn shrink_to(&mut self, bytes: u64) {
        if bytes < self.bytes {
            let mut budget = self
                .limiter
                .budget
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            budget.used -= self.bytes - bytes;
            if self.complete {
                budget.complete_bytes -= self.bytes - bytes;
            }
            self.bytes = bytes;
            drop(budget);
            self.limiter.notify.notify_waiters();
        }
    }

    fn mark_complete(&mut self) {
        if !self.complete {
            let mut budget = self
                .limiter
                .budget
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            budget.partial_files -= 1;
            budget.complete_bytes += self.bytes;
            self.complete = true;
            drop(budget);
            self.limiter.notify.notify_waiters();
        }
    }
}

async fn apply_staged_book_tags(
    path: &Path,
    size: u64,
    media: Option<&crate::providers::SyncMediaRepresentation>,
    permit: &mut StagedBytePermit,
    operations: &SyncOperationManager,
    operation_id: &str,
) -> Result<u64> {
    let Some((media, tags)) = media.and_then(|m| m.book_tags.as_ref().map(|tags| (m, tags))) else {
        return Ok(size);
    };
    let reservation = crate::sync_tags::rewrite_reservation(size, &media.container)?;
    // The replacement copy is gone before encoding starts. Its workspace and
    // the encoder's reserved output can use the same bytes.
    permit
        .reserve_total(reservation, operations, operation_id)
        .await?;
    let path = path.to_path_buf();
    let container = media.container.clone();
    let tags = tags.clone();
    let cancel = operations
        .cancel_tokens
        .read()
        .await
        .get(operation_id)
        .cloned()
        .context("Missing sync cancellation token")?;
    // Never abandon the blocking worker: its staging file and byte permit must
    // remain alive until its cooperative cancellation has stopped all writes.
    let tagged_size = tokio::task::spawn_blocking(move || {
        crate::sync_tags::apply_cancellable(&path, &container, &tags, &cancel)
    })
    .await
    .context("Audiobook tag worker failed")??;
    permit.reserve_to(tagged_size, operations, operation_id).await?;
    Ok(tagged_size)
}

impl Drop for StagedBytePermit {
    fn drop(&mut self) {
        let mut budget = self
            .limiter
            .budget
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        budget.used -= self.bytes;
        if self.oversized {
            budget.oversized_active = false;
        }
        if self.complete {
            budget.complete_bytes -= self.bytes;
        } else {
            budget.partial_files -= 1;
        }
        drop(budget);
        self.limiter.notify.notify_waiters();
    }
}

type MusicIdentity = (Option<String>, String);

/// One allocation authority for all providers, including response-only formats.
/// Assignments live in the existing manifest local_path; no hash is persisted separately.
#[derive(Default)]
struct MusicDestinations {
    owners: HashMap<String, MusicIdentity>,
    assignments: HashMap<MusicIdentity, String>,
}

impl MusicDestinations {
    fn key(path: &str) -> String {
        normalized_device_folder(path).to_lowercase()
    }

    fn reserve(&mut self, owner: MusicIdentity, path: String) {
        let key = Self::key(&path);
        if self.owners.get(&key).is_none_or(|existing| existing == &owner) {
            self.owners.insert(key, owner.clone());
            self.assignments.insert(owner, path);
        }
    }

    fn allocate(&mut self, owner: MusicIdentity, original_name: &str, mut candidate: PathConstructionResult,
        root: &Path, device: &Path) -> Result<PathConstructionResult> {
        let extension = candidate.path.extension().and_then(|ext| ext.to_str())
            .and_then(clean_audio_extension).context("Music output has no validated extension")?;
        let assigned = self.assignments.get(&owner).map(|path| (owner.clone(), path.clone()))
            .or_else(|| {
                // The existing source-admission guard permits a unique legacy
                // unknown owner to gain provenance for the same provider item ID.
                if owner.0.is_none() { return None; }
                let legacy = (None, owner.1.clone());
                self.assignments.get(&legacy).map(|path| (legacy, path.clone()))
            });
        if let Some((previous_owner, assigned)) = assigned {
            let path = device.join(&assigned);
            if validate_device_relative_path(&assigned).is_ok()
                && path.starts_with(root)
                && apple_sync::is_ours(&assigned) == apple_sync::is_ours(&candidate.path.strip_prefix(device).unwrap_or(root).to_string_lossy())
                && path.extension().and_then(|ext| ext.to_str()).and_then(clean_audio_extension).as_deref() == Some(extension.as_str()) {
                self.owners.insert(Self::key(&assigned), owner.clone());
                self.assignments.remove(&previous_owner);
                self.assignments.insert(owner, assigned);
                candidate.path = path;
                return Ok(candidate);
            }
        }
        let base = candidate.path.file_stem().and_then(|name| name.to_str())
            .context("Invalid music filename")?.to_string();
        let parent = candidate.path.parent().context("Music filename has no parent")?.to_path_buf();
        let identity = serde_json::to_vec(&owner)?;
        let hash = blake3::hash(&identity).to_hex().to_string();
        for attempt in 0..1024 {
            if attempt > 0 {
                let suffix = if attempt <= 15 {
                    format!(" [{}]", &hash[..(8 + (attempt - 1) * 4).min(64)])
                } else {
                    // Even a full hash or a naturally hash-looking title may be occupied.
                    let extra = blake3::hash(&serde_json::to_vec(&(&owner, attempt))?).to_hex().to_string();
                    format!(" [{}]", &extra[..16])
                };
                let parent_len = parent.to_string_lossy().chars().count();
                let max_len = MAX_PATH_COMPONENT_LEN.min(WINDOWS_MAX_PATH.saturating_sub(parent_len + 1));
                let reserved = suffix.chars().count() + extension.chars().count() + 1;
                anyhow::ensure!(max_len > reserved, "Cannot allocate a bounded collision filename");
                let truncated: String = base.chars().take(max_len - reserved).collect();
                if truncated != base { candidate.original_name = Some(original_name.to_string()); }
                candidate.path = parent.join(format!("{truncated}{suffix}.{extension}"));
            }
            let relative = candidate.path.strip_prefix(device).context("Music output escapes device")?
                .to_string_lossy().replace('\\', "/");
            let key = Self::key(&relative);
            if self.owners.get(&key).is_none_or(|existing| existing == &owner) {
                self.owners.insert(key, owner.clone());
                self.assignments.insert(owner, relative);
                return Ok(candidate);
            }
        }
        anyhow::bail!("Cannot allocate a unique music destination")
    }
}

async fn write_staged_audio(
    device_io: &dyn crate::device_io::DeviceIO,
    path: &str,
    staged: &Path,
    buffer: usize,
) -> Result<()> {
    match device_io.write_with_verify_from_path_with_buffer(path, staged, buffer).await {
        Ok(()) => Ok(()),
        Err(error) => {
            crate::daemon_log!("[Sync] Retrying device write for '{}': {}", path, error);
            device_io.write_with_verify_from_path_with_buffer(path, staged, buffer).await
        }
    }
}

fn validate_book_member(primary: &str, member: &str, device: &Path, is_mtp: bool) -> Result<()> {
    anyhow::ensure!(Path::new(primary).parent() == Path::new(member).parent(),
        "Chapter path leaves its book folder");
    validate_owned_manifest_delete_path(device, member, is_mtp).map_err(anyhow::Error::msg)
}

/// Remove directories left empty by a sync. When music uses the entire device,
/// only folders that held music from the manifest are touched: the user's own
/// empty folders elsewhere on the device are not ours to delete.
async fn cleanup_empty_music_dirs(
    device_io: &dyn crate::device_io::DeviceIO,
    before: &DeviceManifest,
) -> Result<()> {
    // An iPod keeps its own folders, even empty ones. What another mode left behind is still to go.
    let folder = before.managed_paths.first().map(|path| normalized_device_folder(path)).unwrap_or_default();
    let of_ipod = |path: &str| path.split('/').next().is_some_and(|top| top.eq_ignore_ascii_case("iPod_Control"));
    if of_ipod(&folder) {
        return Ok(());
    }
    if !folder.is_empty() {
        return device_io.cleanup_empty_subdirs(&folder).await;
    }
    let top_level = |path: &str| {
        let path = normalized_device_folder(path);
        path.split_once('/').map(|(top, _)| top.to_string())
    };
    let configured: HashSet<String> = before.media_paths().into_iter().chain(before.resolved_playlist_path())
        .map(normalized_device_folder)
        .map(|path| path.split('/').next().unwrap_or_default().to_string())
        .collect();
    let folders: std::collections::BTreeSet<String> = before.synced_items.iter()
        .filter(|item| validate_device_relative_path(&item.local_path).is_ok())
        .filter_map(|item| top_level(&item.local_path))
        .filter(|top| !configured.contains(top) && !of_ipod(top))
        .collect();
    for folder in folders {
        device_io.cleanup_empty_subdirs(&folder).await?;
        device_io.remove_empty_dir(&folder).await?;
    }
    Ok(())
}

async fn delete_scheduled_managed_item(
    item: &SyncDeleteItem,
    device_path: &Path,
    managed_path: &Path,
    managed_subfolder: Option<&str>,
    is_mtp: bool,
    owned_manifest_paths: &HashSet<String>,
    device_io: &Arc<dyn crate::device_io::DeviceIO>,
    checkpoint: &crate::device::SyncManifestSession,
    operation_manager: &Arc<SyncOperationManager>,
    operation_id: &str,
    chapters: Option<&Vec<crate::device::ChapterMember>>,
    retained_music: &HashMap<String, String>,
) -> Option<SyncFileError> {
    let error = |message| SyncFileError {
        jellyfin_id: item.jellyfin_id.clone(),
        filename: item.name.clone(),
        error_message: message,
    };
    if let Err(message) = validate_delete_path_for_managed_zone(
        device_path,
        managed_path,
        managed_subfolder,
        &item.local_path,
        is_mtp,
        owned_manifest_paths,
    ) {
        return Some(error(message));
    }
    let retained_owner = retained_music.get(&normalized_device_folder(&item.local_path));
    if retained_owner.is_none() {
        let paths = chapters.into_iter().flatten().map(|member| member.path.as_str())
            .chain(chapters.is_none().then_some(item.local_path.as_str()));
        for path in paths {
            if chapters.is_some() && let Err(e) = validate_book_member(&item.local_path, path, device_path, is_mtp) {
                return Some(error(e.to_string()));
            }
            if let Err(e) = device_io.delete_file(path).await && !is_missing_delete_error(&e) {
                return Some(error(format!("Failed to delete file: {e}")));
            }
        }
    }
    operation_manager
        .modify_operation(operation_id, |operation| {
            operation.files_completed += 1;
        })
        .await;
    if let Err(e) = checkpoint
        .stage(1, |m| {
            if retained_owner.is_none() {
                let exports = &mut m.audiobook_exports;
                audiobook::clear_pending_chapter(exports, &item.local_path);
                if let Some(chapters) = exports.parts.remove(&item.local_path) {
                    for chapter in chapters {
                        audiobook::clear_pending_chapter(exports, &chapter.path);
                    }
                }
            }
            m.synced_items.retain(|i| i.jellyfin_id != item.jellyfin_id
                || retained_owner.is_some_and(|owner| owner == &i.jellyfin_id));
        })
        .await
    {
        operation_manager
            .modify_operation(operation_id, |operation| {
                operation.files_completed = operation.files_completed.saturating_sub(1);
            })
            .await;
        let _ = operation_manager.request_cancel(operation_id).await;
        return Some(error(format!("Per-delete manifest write failed: {e}")));
    }
    None
}

fn plan_read_error(error:anyhow::Error) -> SyncFileError {
    SyncFileError {jellyfin_id:String::new(),filename:"sync-plan".into(),error_message:error.to_string()}
}

struct StagedTrack {
    add_item: SyncAddItem,
    staged_path: std::path::PathBuf,
    chapters: Vec<crate::transcoding::local::EncodedChapter>,
    rel_path: String,
    staged_size: u64,
    staging_timing: TransferTiming,
    original_name: Option<String>,
    add_index: usize,
    _count_permit: OwnedSemaphorePermit,
    _byte_permit: StagedBytePermit,
}

enum EncodingOutcome {
    Complete,
    Warnings(Vec<String>),
    Error(SyncFileError),
}

async fn encode_and_enqueue(
    mut track: StagedTrack,
    profile: TranscodeProfile,
    split_chapters: bool,
    max_output: u64,
    session: Arc<crate::transcoding::local::Session>,
    tx: mpsc::Sender<StagedTrack>,
    manager: Arc<SyncOperationManager>,
    operation: String,
    covers: Option<(Arc<covers::Covers>, Arc<dyn MediaProvider>)>,
) -> EncodingOutcome {
    let mut found_warnings = Vec::new();
    let original = track.staged_path.clone();
    let output = original.with_extension("encoded");
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let max_cover = covers.as_ref().map(|(covers, _)| covers.max());
    let started = std::time::Instant::now();
    let result: Result<crate::transcoding::local::RecoveryReport> = async {
        let permit = tokio::select! {
            permit = session.acquire(&cancelled) => permit?,
            _ = wait_for_operation_cancellation(&manager, &operation) => anyhow::bail!("Local encoding cancelled before admission"),
        };
        let wait = started.elapsed();
        let input = original.clone(); let destination = output.clone(); let cancel = Arc::clone(&cancelled);
        let mut worker = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            crate::transcoding::local::encode_part(&input, &destination, &profile, &cancel, max_output, split_chapters, max_cover)
        });
        // Never delete a worker's files or release its reservation before joining it.
        let report = tokio::select! {
            result = &mut worker => result??,
            _ = wait_for_operation_cancellation(&manager, &operation) => {
                cancelled.store(true, Ordering::Relaxed);
                let _ = worker.await;
                anyhow::bail!("Local encoding cancelled");
            }
        };
        let mut size = report.output_bytes;
        tokio::fs::remove_file(&original).await.context("Cannot release downloaded original")?;
        track.staged_path = output.clone(); track.staged_size = size;
        track.chapters = report.chapters;
        track._byte_permit.output_headroom = 0;
        track._byte_permit.shrink_to(size);
        if let Some((covers, provider)) = &covers {
            if report.cover_problems > 0 {
                covers::log(&track.add_item, "a picture could not be reduced, or was left out because it is too large");
            }
            let warnings = covers.finish_converted(&mut track, provider.as_ref(), &manager, &operation).await;
            found_warnings.extend(warnings);
            size = track.staged_size;
        }
        track._byte_permit.mark_complete();
        let seconds = planned_duration_seconds(&track.add_item);
        crate::daemon_log!("[Sync] Local encoding '{}' wait_ms={:.1} encoding_ms={:.1} audio_seconds={} audio_seconds_per_second={:.2} output_bytes={}",
            track.add_item.name, wait.as_secs_f64()*1000.0, (started.elapsed()-wait).as_secs_f64()*1000.0,
            seconds, seconds as f64 / (started.elapsed()-wait).as_secs_f64().max(0.001), size);
        Ok(report.recovery)
    }.await;
    let recovery = match result {
        Ok(recovery) => recovery,
        Err(error) => {
            let _ = tokio::fs::remove_file(&original).await;
            let _ = tokio::fs::remove_file(&output).await;
            if manager.is_cancelled(&operation).await {
                return EncodingOutcome::Complete;
            }
            let auto = track.add_item.is_auto_fill;
            if auto {
                mark_operation_item_handled(&manager, &operation, track.add_item.size_bytes).await;
            } else {
                let _ = manager.request_cancel(&operation).await;
            }
            let error = SyncFileError {
                jellyfin_id: track.add_item.jellyfin_id.clone(),
                filename: track.add_item.name.clone(),
                error_message: format!(
                    "Local encoding failed for '{}' ({}): {error:#}",
                    track.add_item.name, track.add_item.jellyfin_id
                ),
            };
            return if auto {
                EncodingOutcome::Warnings(vec![error.error_message])
            } else {
                EncodingOutcome::Error(error)
            };
        }
    };
    let slot = tokio::select! {
        slot = tx.reserve() => slot.ok(),
        _ = wait_for_operation_cancellation(&manager, &operation) => None,
    };
    if let Some(slot) = slot {
        found_warnings.extend((recovery.invalid_events > 0).then(|| {
            crate::daemon_log!("[Sync] Local encoding recovery '{}' ({}): events={} rejected_bytes={} first_position={}",
                track.add_item.name, track.add_item.jellyfin_id, recovery.invalid_events,
                recovery.rejected_bytes, recovery.first_position.unwrap_or(-1));
            format!("'{}': local encoding recovered from {} damaged audio section(s). Audible defects may remain.",
                track.add_item.name, recovery.invalid_events)
        }));
        slot.send(track);
    } else {
        let _ = tokio::fs::remove_file(&output).await;
    }
    if !found_warnings.is_empty() {
        return EncodingOutcome::Warnings(found_warnings);
    }
    EncodingOutcome::Complete
}

impl StagedTrack {
    fn details(&self) -> (&SyncAddItem, &String, usize) {
        (&self.add_item, &self.rel_path, self.add_index)
    }

    async fn discard(&self) {
        let _ = tokio::fs::remove_file(&self.staged_path).await;
    }
}

struct SyncWarningJournal {
    state: Mutex<WarningJournalState>,
    count: AtomicUsize,
}

#[derive(Default)]
struct WarningJournalState {
    path: Option<tempfile::TempPath>,
    writer: Option<std::fs::File>,
    closed: bool,
}

impl SyncWarningJournal {
    fn record(&self, warning:&str) -> Result<()> {
        use std::io::Write;
        let mut state = self.state.lock().unwrap_or_else(|e|e.into_inner());
        if state.closed {anyhow::bail!("Sync warning journal is already finalized");}
        if state.writer.is_none() {
            let (file,path)=tempfile::Builder::new().prefix("hifimule-sync-warnings-").tempfile()?.into_parts();
            state.path=Some(path);
            state.writer=Some(file);
        }
        let file=state.writer.as_mut().expect("warning append handle is initialized");
        writeln!(file,"{}",serde_json::to_string(warning)?)?;
        file.flush()?;
        self.count.fetch_add(1,Ordering::Release);
        Ok(())
    }

    fn close_writer(&self) -> Result<()> {
        use std::io::Write;
        let mut state=self.state.lock().unwrap_or_else(|e|e.into_inner());
        state.closed=true;
        if let Some(mut writer)=state.writer.take() {writer.flush()?;}
        Ok(())
    }
}

struct WarningWriterGuard(Arc<SyncWarningJournal>);
impl Drop for WarningWriterGuard {fn drop(&mut self) {let _=self.0.close_writer();}}

/// Polling keeps a bounded sample; paged warning details retain all evidence.
struct SyncWarnings { items:Vec<String>, omitted:usize, journal:Arc<SyncWarningJournal>, failure:Option<String> }
impl SyncWarnings {
    fn new(journal:Arc<SyncWarningJournal>) -> Self {Self {items:Vec::new(),omitted:0,journal,failure:None}}
    fn push(&mut self, warning:String) {
        crate::daemon_log!("{warning}");
        if let Err(error) = self.journal.record(&warning) { self.failure = Some(format!("Failed to record sync warning evidence: {error}")); }
        if self.items.len() < 100 { self.items.push(warning); } else { self.omitted += 1; }
    }
    fn finish(mut self) -> Vec<String> {
        if self.omitted > 0 { self.items.push(format!("{} additional sync warnings available through sync_get_warning_details",self.omitted)); }
        self.items
    }
    fn checked_finish(mut self) -> Result<Vec<String>> {
        if let Some(error)=self.failure.take() {anyhow::bail!(error);}
        Ok(self.finish())
    }
}

struct ProviderProducerOutcome {
    errors: Vec<SyncFileError>,
    warnings: Vec<String>,
    staging_dir: Option<tempfile::TempDir>,
    blocked: Duration,
    server_id: Option<String>,
    staging: TransferTotals,
}

#[cfg(test)]
pub async fn execute_provider_sync(
    delta: &SyncDelta,
    target: &SyncTarget,
    source: ProviderSyncSource,
    operation_manager: Arc<SyncOperationManager>,
    operation_id: String,
    device_manager: Arc<crate::device::DeviceManager>,
) -> Result<(Vec<crate::device::SyncedItem>, Vec<SyncFileError>)> {
    execute_provider_sync_with_protection(delta, target, source, operation_manager, operation_id, device_manager, None).await
}

#[cfg(test)]
pub(crate) async fn execute_provider_sync_with_protection(
    delta: &SyncDelta,
    target: &SyncTarget,
    source: ProviderSyncSource,
    operation_manager: Arc<SyncOperationManager>,
    operation_id: String,
    device_manager: Arc<crate::device::DeviceManager>,
    protection_observer: Option<protection::Observer>,
) -> Result<(Vec<crate::device::SyncedItem>, Vec<SyncFileError>)> {
    let plan = crate::sync_plan::SyncPlan::from_delta(delta.clone(), &target.manifest)?;
    // These gated fixtures require overlapping downloads and encodes even on
    // single-CPU hosts. Config-policy tests use the production executor directly.
    let settings = crate::sync_performance::SyncPerformance {
        staging_max_tracks: 8,
        local_encoding_workers: 2,
        ..crate::api::CredentialManager::sync_performance()
    };
    let (_, errors) = execute_plan_sync_with_settings(&plan, target, source, operation_manager, operation_id, Arc::clone(&device_manager), protection_observer, settings).await?;
    let ids: HashSet<&str> = delta.adds.iter().map(|a|a.jellyfin_id.as_str()).chain(delta.id_changes.iter().map(|a|a.new_jellyfin_id.as_str())).collect();
    let items = device_manager.get_manifest_for_device(&target.manifest.device_id).await.unwrap().synced_items.into_iter().filter(|i|ids.contains(i.jellyfin_id.as_str())).collect();
    Ok((items, errors))
}

pub(crate) async fn execute_plan_sync_with_protection(
    delta: &crate::sync_plan::SyncPlan,
    target: &SyncTarget,
    source: impl Into<Option<ProviderSyncSource>>,
    operation_manager: Arc<SyncOperationManager>,
    operation_id: String,
    device_manager: Arc<crate::device::DeviceManager>,
    protection_observer: Option<protection::Observer>,
) -> Result<(usize, Vec<SyncFileError>)> {
    delta.validate()?;
    let settings = crate::api::CredentialManager::sync_performance();
    execute_plan_sync_with_settings(
        delta,
        target,
        source,
        operation_manager,
        operation_id,
        device_manager,
        protection_observer,
        settings,
    )
    .await
}

pub(crate) async fn execute_plan_sync_with_settings(
    delta: &crate::sync_plan::SyncPlan,
    target: &SyncTarget,
    source: impl Into<Option<ProviderSyncSource>>,
    operation_manager: Arc<SyncOperationManager>,
    operation_id: String,
    device_manager: Arc<crate::device::DeviceManager>,
    protection_observer: Option<protection::Observer>,
    settings: crate::sync_performance::SyncPerformance,
) -> Result<(usize, Vec<SyncFileError>)> {

    let configured_settings = settings;
    let settings = settings.with_resolved_parallelism();
    let mut lifecycle = crate::sync_logging::Step::current("transfer_and_metadata");
    let manager_for_log = Arc::clone(&operation_manager);
    let operation_for_log = operation_id.clone();
    let result = async {
    crate::daemon_log!(
        "[Sync] Performance copy_buffer_kib={} staging_max_tracks={} staging_max_mib={} local_encoding_workers={} checkpoint_track_updates={} checkpoint_interval_seconds={} configured_staging_max_tracks={} configured_local_encoding_workers={}",
        settings.copy_buffer_bytes / 1024,
        settings.staging_max_tracks,
        settings.staging_max_bytes / (1024 * 1024),
        settings.local_encoding_workers,
        settings.checkpoint_track_updates,
        settings.checkpoint_interval.as_secs(),
        configured_settings.staging_max_tracks,
        configured_settings.local_encoding_workers
    );
    let checkpoint = crate::device::SyncManifestSession::for_target(
        Arc::clone(&device_manager),
        target,
        Some((Arc::clone(&operation_manager), operation_id.clone())),
        settings,
    )
    .await?;
    let mut result = execute_plan_sync_buffered(
        delta,
        target,
        source,
        Arc::clone(&operation_manager),
        operation_id.clone(),
        device_manager,
        protection_observer,
        &checkpoint,
        settings,
    )
    .await;
    let outcome = if result.is_err() || result.as_ref().is_ok_and(|(_, errors)| !errors.is_empty())
    {
        "error"
    } else if operation_manager.is_cancelled(&operation_id).await {
        "cancel"
    } else {
        "completion"
    };
    if let Err(error) = checkpoint.finish(outcome).await {
        let _ = operation_manager.request_cancel(&operation_id).await;
        match &mut result {
            Ok((_, errors)) => errors.push(SyncFileError {
                jellyfin_id: String::new(),
                filename: "manifest-checkpoint".into(),
                error_message: error.to_string(),
            }),
            Err(original) => {
                *original = anyhow::anyhow!("{original}; checkpoint finalization failed: {error}")
            }
        }
    }
    result
    }.await;
    let failures = result.as_ref().map(|(_, errors)| errors.len()).unwrap_or(1);
    lifecycle.finish(crate::sync_logging::outcome(failures > 0, manager_for_log.is_cancelled(&operation_for_log).await), failures);
    result

}

async fn execute_plan_sync_buffered(
    delta: &crate::sync_plan::SyncPlan,
    target: &SyncTarget,
    source: impl Into<Option<ProviderSyncSource>>,
    operation_manager: Arc<SyncOperationManager>,
    operation_id: String,
    device_manager: Arc<crate::device::DeviceManager>,
    protection_observer: Option<protection::Observer>,
    checkpoint: &crate::device::SyncManifestSession,
    settings: crate::sync_performance::SyncPerformance,
) -> Result<(usize, Vec<SyncFileError>)> {

    let mut setup_log = crate::sync_logging::Phases::default();
    let mut transfer_log = crate::sync_logging::Phases::default();
    let mut deletion_log = crate::sync_logging::Phases::default();
    let manager_for_log = Arc::clone(&operation_manager);
    let operation_for_log = operation_id.clone();
    let result = async {
    setup_log.next("transfer_setup");
    delta.validate()?;
    let device_path = target.path.as_path();
    let device_io = Arc::clone(&target.io);
    let (local_encoding_servers, provider, transcoding_profile, providers_by_server) = source.into()
        .map(|source| (source.local_encoding_servers, Some(source.provider), source.transcoding_profile, source.providers_by_server))
        .unwrap_or_default();
    anyhow::ensure!(provider.is_some() || delta.adds.is_empty(), "A provider is required for audio transfers");
    let mut synced_count = 0;
    let mut errors = Vec::new();
    let warning_journal = operation_manager.warning_journal(&operation_id)?;
    let _warning_writer=WarningWriterGuard(Arc::clone(&warning_journal));
    let mut sync_warnings = Vec::new();

    let mut rockbox = if target.manifest.rockbox.active() {
        let before=device_manager.get_manifest_for_device(&target.manifest.device_id).await.context("Rockbox device disconnected")?;
        let root=target.path.clone();
        Some(tokio::task::spawn_blocking(move||crate::rockbox::Session::open(&root,before)).await??)
    } else {None};
    let before = device_manager.get_manifest_for_device(&target.manifest.device_id).await;
    let before = before.filter(|before| apple_sync::is_needed(&target.path, before));
    let on_ipod = target.manifest.mode == crate::device::DeviceMode::Apple;
    let mut ipod = match before {
        Some(before) => {
            let root = target.path.clone();
            match tokio::task::spawn_blocking(move || apple_sync::Session::open(&root, &before)).await? {
                Ok(session) => Some(session),
                Err(error) if on_ipod => return Err(error),
                // Another mode works without it. Its entries for removed files then stay.
                Err(error) => { sync_warnings.push(format!("[iPod] {error:#}")); None }
            }
        }
        _ => None,
    };
    let ipod_folders = ipod.as_ref().filter(|_| on_ipod).map(|session| session.folders);
    let ipod_reserve = ipod.as_ref().map_or(0, |session| session.reserved_bytes + apple_sync::entries_space(delta.adds.len()));
    if target.manifest.rockbox.import_ratings && let Some(session)=&rockbox {
        sync_warnings.extend(session.import_ratings(device_manager.database(),&providers_by_server,&operation_manager,&operation_id).await?);
    }


    crate::daemon_log!(
        "[Sync] execute_provider_sync preparing: adds={} deletes={} id_changes={} playlists={}",
        delta.adds.len(),
        delta.deletes.len(),
        delta.id_changes.len(),
        delta.playlists.len()
    );
    let total_job_bytes = delta.total_bytes;
    if let Some(mut operation) = operation_manager.get_operation(&operation_id).await {
        operation.total_bytes = total_job_bytes;
        operation_manager
            .update_operation(&operation_id, operation)
            .await;
    }

    let completed_bytes_arc = Arc::new(std::sync::atomic::AtomicU64::new(0));

    let manifest_snapshot = Some(Arc::new(target.manifest.clone()));
    let operation_device_id = target.manifest.device_id.clone();
    let mut owned_manifest_paths = HashSet::new();
    let mut audiobook_destinations = HashMap::new();
    let mut split_parts = HashMap::new();
    let mut split_primary_by_id = HashMap::new();

    let managed_path = device_path.join(target.manifest.music_folder());
    let is_mtp = device_path.to_string_lossy().starts_with("mtp://");
    let managed_subfolder_for_delete: Option<String> =
        managed_path.strip_prefix(device_path).ok().map(|p| {
            p.to_string_lossy()
                .replace('\\', "/")
                .trim_end_matches('/')
                .to_string()
        });

    let device_preferred_audio_container = device_io.preferred_audio_container();
    let preferred_audio_container = if transcoding_profile.is_some() {
        None
    } else {
        device_preferred_audio_container
    };
    let compatibility =
        audio_compatibility_profile(transcoding_profile.as_ref(), preferred_audio_container);
    let local_participates = delta.provider_groups()?.iter().any(|(id,_,_)| local_encoding_servers.contains(id.as_deref().unwrap_or("")));
    if local_participates && let Some(profile) = transcoding_profile.as_ref() { crate::transcoding::local::validate_constraints(profile)?; }
    let mut adds_audiobooks = false;
    for item in delta.adds.iter()? {
        let item = item?;
        adds_audiobooks |= item.media_role == crate::device::MediaRole::Audiobook;
        // Spoken-word catalog rows lack verified format evidence. The producer
        // validates conversion after resolving the original representation.
        if item.media_role != crate::device::MediaRole::Music { continue; }
        if !local_encoding_servers.contains(item.server_id.as_deref().unwrap_or("")) { continue; }
        let format = provider_audio_format(item.provider_suffix.as_deref(), item.provider_content_type.as_deref());
        if compatibility.is_constrained() && !direct_for_bitrate(&compatibility, &format, item.original_bitrate, item.max_bitrate_override_kbps, item.source_audio) {
            validate_local_conversion(&compatibility, transcoding_profile.as_ref(), item.source_audio, item.max_bitrate_override_kbps)?;
        }
    }
    let encoding_session = if local_participates || transcoding_profile.is_some() {
        Some(crate::transcoding::local::Session::new(settings.local_encoding_workers))
    } else {
        None
    };
    let readd_ids: HashSet<String> = delta.adds.iter()?.map(|item|item.map(|item|item.jellyfin_id)).collect::<Result<_>>()?;
    let force_id_changes: HashMap<String, String> = delta.id_changes.iter()?.filter_map(|item| match item {
        Ok(item) if readd_ids.contains(&item.new_jellyfin_id) => Some(Ok((item.new_jellyfin_id,item.old_jellyfin_id))),
        Ok(_) => None, Err(error) => Some(Err(error)),
    }).collect::<Result<_>>()?;
    let replaced_ids: HashSet<String> = readd_ids.iter().cloned().chain(force_id_changes.values().cloned()).collect();
    // Reserve all manifest ownership before any additions. Selected residents
    // keep their assignments even during Force, missing-file repair and retries.
    let deleted_ids: HashSet<String> = delta.deletes.iter()?.map(|item| item.map(|i| i.jellyfin_id)).collect::<Result<_>>()?;
    let rekeyed_ids: HashSet<String> = delta.id_changes.iter()?.map(|item| item.map(|i| i.old_jellyfin_id)).collect::<Result<_>>()?;
    let mut retained_music: HashMap<String, String> = HashMap::new();
    let mut music_destinations = MusicDestinations::default();
    for resident in delta.residents.iter()? {
        let resident = resident?;
        owned_manifest_paths.insert(normalized_device_folder(&resident.local_path));
        if adds_audiobooks {
            audiobook_destinations.insert(MusicDestinations::key(&resident.local_path), resident.jellyfin_id.clone());
        }
        for member in &resident.chapters {
            owned_manifest_paths.insert(normalized_device_folder(&member.path));
            audiobook_destinations.insert(MusicDestinations::key(&member.path), resident.jellyfin_id.clone());
            music_destinations.reserve((resident.server_id.clone(), resident.jellyfin_id.clone()), member.path.clone());
        }
        if !resident.chapters.is_empty() {
            split_primary_by_id.insert(resident.jellyfin_id.clone(), resident.local_path.clone());
            split_parts.insert(resident.local_path.clone(), resident.chapters);
        }
        music_destinations.reserve((resident.server_id.clone(), resident.jellyfin_id.clone()), resident.local_path.clone());
        if resident.media_role != crate::device::MediaRole::Music
            || (!readd_ids.contains(&resident.jellyfin_id)
                && (deleted_ids.contains(&resident.jellyfin_id) || rekeyed_ids.contains(&resident.jellyfin_id))) {
            continue;
        }
        retained_music.entry(normalized_device_folder(&resident.local_path)).or_insert(resident.jellyfin_id);
    }
    for change in delta.id_changes.iter()? {
        let change = change?;
        if change.media_role == crate::device::MediaRole::Music {
            // Reconciliation can adopt an untracked file as an ID update. Its
            // selected owner must be reserved before any new audio is allocated.
            music_destinations.reserve((change.source_server_id.clone(), change.new_jellyfin_id.clone()), change.old_local_path.clone());
            retained_music.entry(normalized_device_folder(&change.old_local_path)).or_insert(change.new_jellyfin_id);
        }
    }
    let mut retained_owner_paths: HashMap<String, HashSet<String>> = HashMap::new();
    for (path, owner) in &retained_music {
        retained_owner_paths.entry(owner.clone()).or_default().insert(path.clone());
    }
    // Allocate known formats in identity order, independently of selection order
    // and provider completion. Keep only path candidates, not full plan records.
    let mut candidates = Vec::new();
    for item in delta.adds.iter()? {
        let item = item?;
        if item.media_role != crate::device::MediaRole::Music { continue; }
        let source = provider_audio_format(item.provider_suffix.as_deref(), item.provider_content_type.as_deref());
        let profile = if compatibility.is_constrained()
            && !direct_for_bitrate(&compatibility, &source, item.original_bitrate, item.max_bitrate_override_kbps, item.source_audio) {
            compatibility.transcode_profile.clone().map(|mut profile| {
                profile.max_bitrate_kbps = lower_bitrate_ceiling(profile.max_bitrate_kbps, item.max_bitrate_override_kbps);
                if local_encoding_servers.contains(item.server_id.as_deref().unwrap_or("")) {
                    crate::transcoding::local::normalized_for_source(&profile, item.source_audio)
                } else { profile.normalized_for_source(item.source_audio) }
            })
        } else { None };
        let extension = if local_encoding_servers.contains(item.server_id.as_deref().unwrap_or("")) {
            profile.as_ref().and_then(|profile| crate::transcoding::local::resolve(profile).ok()).map(|target| target.extension.to_string())
                .or_else(|| predictable_music_extension(&compatibility, &source, profile.as_ref()))
        } else { predictable_music_extension(&compatibility, &source, profile.as_ref()) };
        if let Some(extension) = extension {
            let root = target.manifest.media_path(item.media_role).map(|folder| device_path.join(folder))
                .unwrap_or_else(|| managed_path.clone());
            if let Ok(path) = construct_destination(ipod_folders, &root, &item, Some(&extension)) {
                candidates.push(((item.server_id.clone(), item.jellyfin_id.clone()), item.name, root, path));
            }
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    for (identity, name, root, candidate) in candidates {
        // Leave path errors to the normal per-item handling in the producer,
        // including its Auto-Fill warning/continue policy.
        let _ = music_destinations.allocate(identity, &name, candidate, &root, device_path);
    }
    let music_destinations = Arc::new(std::sync::Mutex::new(music_destinations));
    let mut pending_deletes = delta.deletes.iter()?.filter_map(|item|match item {
        Ok(item) if !replaced_ids.contains(&item.jellyfin_id) => Some(Ok(item)),
        Ok(_) => None, Err(error) => Some(Err(error)),
    });
    let covers = match crate::rpc::load_selected_cover_limit(target.manifest.transcoding_profile_id.as_deref()) {
        Ok(limit) => limit.map(|max| Arc::new(covers::Covers::new(max))),
        Err(error) => {
            crate::daemon_log!("[Sync] Covers are left as they are: {error}");
            None
        }
    };
    let byte_limiter = Arc::new(StagedByteLimiter::new(settings.staging_max_bytes));
    let count_limiter = Arc::new(Semaphore::new(settings.staging_max_tracks));
    let (staged_tx, mut staged_rx) = mpsc::channel(settings.staging_max_tracks);
    let reader_started = Arc::new(std::time::Instant::now());
    let reader_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let producer_groups = delta.provider_groups()?;
    let protection_sync_sources = Arc::new(producer_groups.iter().filter_map(|(id,_,_)|id.clone()).collect::<HashSet<_>>());
    let priority_barrier = Arc::new(tokio::sync::Barrier::new(producer_groups.len().max(1)));

    macro_rules! spawn_provider {
        ($server_id:expr, $producer_adds:expr, $producer_provider:expr, $count:expr, $manual:expr) => {{
        let server_id = $server_id;
        let producer_adds = $producer_adds;
        let producer_add_count = $count;
        let first_auto_fill = $manual;
        let producer_provider = $producer_provider;
        let producer_local_encoding = local_encoding_servers.contains(server_id.as_deref().unwrap_or(""));
        let producer_encoding_session = encoding_session.clone();
        let producer_providers_by_server: std::collections::HashMap<
            String,
            Arc<dyn MediaProvider>,
        > = std::collections::HashMap::new();
        let producer_operation_manager = Arc::clone(&operation_manager);
        let producer_operation_id = operation_id.clone();
        let producer_managed_path = managed_path.clone();
        let producer_manifest = manifest_snapshot.clone();
        let producer_device_path = device_path.to_path_buf();
        let producer_compatibility = compatibility.clone();
        let producer_device_profile = transcoding_profile.clone();
        let producer_music_destinations = Arc::clone(&music_destinations);
        let producer_covers = covers.clone();
        let producer_byte_limiter = Arc::clone(&byte_limiter);
        let producer_count_limiter = Arc::clone(&count_limiter);
        let producer_priority_barrier = Arc::clone(&priority_barrier);
        let producer_reader_started = Arc::clone(&reader_started);
        let producer_reader_bytes = Arc::clone(&reader_bytes);
        let producer_protection_observer = protection_observer.clone();
        let producer_protection_sync_sources = Arc::clone(&protection_sync_sources);
        let producer_warning_journal = Arc::clone(&warning_journal);
        let staged_tx = staged_tx.clone();
        tokio::spawn(async move {
        let mut errors = Vec::new();
        let mut warnings = SyncWarnings::new(producer_warning_journal);
        let mut staging_dir: Option<tempfile::TempDir> = None;
        let mut encodings: tokio::task::JoinSet<EncodingOutcome> = tokio::task::JoinSet::new();
        let mut blocked = Duration::ZERO;
        let mut staging = TransferTotals::default();

          let mut priority_barrier_passed = false;
          for (index, add_item) in producer_adds.enumerate() {
            // Completed workers must not accumulate one retained JoinSet entry per
            // track during large syncs. Active workers remain bounded by staging.
            while let Some(result) = encodings.try_join_next() {
                match result {
                    Ok(EncodingOutcome::Warnings(found)) => found.into_iter().for_each(|warning| warnings.push(warning)),
                    Ok(EncodingOutcome::Error(error)) => errors.push(error),
                    Ok(EncodingOutcome::Complete) => {},
                    Err(error) => {
                        errors.push(SyncFileError { jellyfin_id: String::new(), filename: "local-encoding".into(), error_message: error.to_string() });
                        let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
                    }
                }
            }

            if let Some(error) = warnings.failure.take() {
                errors.push(SyncFileError { jellyfin_id:String::new(),filename:"sync-warnings".into(),error_message:error });
                let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
                break;
            }
            let mut add_item = match add_item {
                Ok(item) => item,
                Err(error) => {
                    errors.push(SyncFileError { jellyfin_id:String::new(), filename:"sync-plan".into(), error_message:error.to_string() });
                    let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
                    break;
                }
            };
            if index == first_auto_fill {
                let passed = tokio::select! {
                    _ = producer_priority_barrier.wait() => true,
                    _ = wait_for_operation_cancellation(&producer_operation_manager, &producer_operation_id) => false,
                };
                if !passed {
                    break;
                }
                priority_barrier_passed = true;
            }
            let producer_provider = add_item
                .server_id
                .as_ref()
                .and_then(|server_id| producer_providers_by_server.get(server_id))
                .cloned()
                .unwrap_or_else(|| Arc::clone(&producer_provider));
            if producer_operation_manager
                .is_cancelled(&producer_operation_id)
                .await
            {
                break;
            }
            if !wait_for_protection_admission(
                producer_protection_observer.as_ref(),
                add_item.server_id.as_deref().or(server_id.as_deref()),
                &producer_protection_sync_sources,
                &producer_operation_manager,
                &producer_operation_id,
            ).await {
                break;
            }
            crate::daemon_log!(
                "[Sync] Preparing file {}/{}: '{}' ({}, {} bytes)",
                index + 1,
                producer_add_count,
                add_item.name,
                add_item.jellyfin_id,
                add_item.size_bytes
            );
            let direct_media = if add_item.media_role != crate::device::MediaRole::Music {
                let result = tokio::select! {
                    result = producer_provider.resolve_sync_media(&add_item.jellyfin_id) => result,
                    _ = wait_for_operation_cancellation(&producer_operation_manager, &producer_operation_id) => break,
                };
                match result {
                    Ok(media) => Some(media),
                    Err(error) => {
                        let message = format!("Direct media unavailable: {error}");
                        if add_item.is_auto_fill || producer_encoding_session.is_some() {
                            // When a transcode profile is active the encoding
                            // session exists, so a direct-media probe failure
                            // should only skip this item, not cancel the sync.
                            warnings.push(format!("[Sync] Skipped '{}' ({}): {message}", add_item.name, add_item.jellyfin_id));
                            mark_operation_item_handled(&producer_operation_manager, &producer_operation_id, add_item.size_bytes).await;
                            continue;
                        }
                        errors.push(SyncFileError {
                            jellyfin_id: add_item.jellyfin_id.clone(),
                            filename: add_item.name.clone(),
                            error_message: message,
                        });
                        let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
                        break;
                    }
                }
            } else {
                None
            };
            if let Some(media) = direct_media.as_ref() {
                // Current verified evidence supersedes the prepared plan, including
                // when a formerly known property is now unavailable.
                add_item.source_audio = media.source_audio;
                add_item.original_bitrate = media.source_audio.audio_bitrate_bps;
            }
            let source_format = if let Some(media) = direct_media.as_ref() {
                sync_media_audio_format(media)
            } else {
                provider_audio_format(
                    add_item.provider_suffix.as_deref(),
                    add_item.provider_content_type.as_deref(),
                )
            };
            let source_direct_compatible =
                direct_for_bitrate(&producer_compatibility, &source_format, add_item.original_bitrate, add_item.max_bitrate_override_kbps, add_item.source_audio);
            // For direct-media items (e.g. Audiobookshelf m4b books) the source
            // format may not be playable on the device. When the server is not
            // doing local encoding, fall back to local encoding whenever an
            // encoder session is available instead of skipping the item.
            let direct_media_needs_local = direct_media.is_some() && !source_direct_compatible;
            if direct_media_needs_local && !producer_local_encoding && producer_encoding_session.is_none() {
                warnings.push(format!(
                    "[Sync] Skipped '{}' ({}): direct format is incompatible and no verified file transcode is available",
                    add_item.name, add_item.jellyfin_id
                ));
                mark_operation_item_handled(&producer_operation_manager, &producer_operation_id, add_item.size_bytes).await;
                continue;
            }
            let profile = if direct_media.is_some() && !source_direct_compatible {
                match validate_local_conversion(&producer_compatibility, producer_device_profile.as_ref(), add_item.source_audio, add_item.max_bitrate_override_kbps) {
                    Ok(profile) => Some(profile),
                    Err(error) => {
                        if add_item.is_auto_fill {
                            warnings.push(format!("[Sync] Skipped '{}' ({}): {error}", add_item.name, add_item.jellyfin_id));
                            mark_operation_item_handled(&producer_operation_manager, &producer_operation_id, add_item.size_bytes).await;
                            continue;
                        }
                        errors.push(SyncFileError {
                            jellyfin_id: add_item.jellyfin_id.clone(),
                            filename: add_item.name.clone(),
                            error_message: error.to_string(),
                        });
                        let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
                        break;
                    }
                }
            } else if producer_compatibility.is_constrained() && !source_direct_compatible {
                match producer_compatibility.transcode_profile.clone() {
                    Some(mut profile) => {
                        profile.max_bitrate_kbps = lower_bitrate_ceiling(profile.max_bitrate_kbps, add_item.max_bitrate_override_kbps);
                        Some(if producer_local_encoding {
                            crate::transcoding::local::normalized_for_source(&profile, add_item.source_audio)
                        } else { profile.normalized_for_source(add_item.source_audio) })
                    }
                    None => {
                        warnings.push(format!(
                            "[Sync] Skipped '{}' ({}) because the source format is incompatible and no compatible transcode profile is available",
                            add_item.name, add_item.jellyfin_id
                        ));
                        mark_operation_item_handled(
                            &producer_operation_manager,
                            &producer_operation_id,
                            add_item.size_bytes,
                        )
                        .await;
                        continue;
                    }
                }
            } else {
                None
            };
            let mut local_profile = if producer_local_encoding || direct_media_needs_local {
                profile.clone()
            } else {
                None
            };
            let split_chapters = local_profile.is_some()
                && add_item.media_role == crate::device::MediaRole::Audiobook
                && source_format.extension.as_deref() == Some("m4b");
            let local_target = match local_profile.as_ref().map(crate::transcoding::local::resolve).transpose() {
                Ok(target) => target,
                Err(error) => {
                    errors.push(SyncFileError { jellyfin_id: add_item.jellyfin_id.clone(), filename: add_item.name.clone(), error_message: error.to_string() });
                    let _ = producer_operation_manager.request_cancel(&producer_operation_id).await; break;
                }
            };
            let download_profile = if producer_local_encoding || local_profile.is_some() { None } else { profile.as_ref() };
            let media_root = producer_manifest.as_ref()
                .and_then(|manifest| manifest.media_path(add_item.media_role))
                .map(|folder| producer_device_path.join(folder))
                .unwrap_or_else(|| producer_managed_path.clone());
            crate::daemon_log!(
                "[Sync] Preparing '{}': resolving provider download URL (transcode={}, source_suffix={:?}, source_content_type={:?}, direct_compatible={}, preferred_audio_container={:?}, device_preferred_audio_container={:?})",
                add_item.name,
                profile.is_some(),
                add_item.provider_suffix,
                add_item.provider_content_type,
                source_direct_compatible,
                preferred_audio_container,
                device_preferred_audio_container
            );
            let url_result = tokio::select! {
                result = async {
                    if let Some(media) = direct_media.as_ref() {
                        return Ok(media.request.url.to_string());
                    }
                    match producer_provider.download_url(&add_item.jellyfin_id, download_profile).await {
                        Ok(url) => Ok(url),
                        Err(first_error) => {
                            crate::daemon_log!(
                                "[Sync] Retrying source URL for '{}': {}",
                                add_item.name,
                                first_error
                            );
                            if !wait_for_protection_admission(
                                producer_protection_observer.as_ref(),
                                add_item.server_id.as_deref().or(server_id.as_deref()),
                                &producer_protection_sync_sources,
                                &producer_operation_manager,
                                &producer_operation_id,
                            ).await {
                                return Err(first_error);
                            }
                            producer_provider.download_url(&add_item.jellyfin_id, download_profile).await
                        }
                    }
                } => result,
                _ = wait_for_operation_cancellation(&producer_operation_manager, &producer_operation_id) => break,
            };
            let url = match url_result {
                Ok(url) => url,
                Err(e) => {
                    if download_profile.is_some() {
                        warnings.push(format!(
                            "[Sync] Skipped '{}' ({}) because required transcoding could not be negotiated: {}",
                            add_item.name, add_item.jellyfin_id, e
                        ));
                        mark_operation_item_handled(
                            &producer_operation_manager,
                            &producer_operation_id,
                            add_item.size_bytes,
                        )
                        .await;
                    } else if add_item.is_auto_fill {
                        warnings.push(format!(
                            "[Sync] Auto-Fill source failed for '{}' ({}): {}",
                            add_item.name, add_item.jellyfin_id, e
                        ));
                        mark_operation_item_handled(
                            &producer_operation_manager,
                            &producer_operation_id,
                            add_item.size_bytes,
                        )
                        .await;
                    } else {
                        errors.push(SyncFileError {
                            jellyfin_id: add_item.jellyfin_id.clone(),
                            filename: add_item.name.clone(),
                            error_message: format!("Failed to get stream: {}", e),
                        });
                        let _ = producer_operation_manager
                            .request_cancel(&producer_operation_id)
                            .await;
                        break;
                    }
                    continue;
                }
            };
            let sync_headers = direct_media
                .as_ref()
                .map(|media| media.request.headers.clone())
                .unwrap_or_default();
            crate::daemon_log!("[Sync] Preparing '{}': opening HTTP stream", add_item.name);
            let response_result = tokio::select! {
                result = async {
                    let client = if direct_media.is_some() {
                        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().expect("valid HTTP client")
                    } else {
                        reqwest::Client::new()
                    };
                    match client.get(&url).headers(sync_headers.clone()).send().await {
                        Ok(response) if response.status() == reqwest::StatusCode::UNAUTHORIZED => {
                            if let Some(refresh) = direct_media.as_ref().and_then(|media| media.request.refresh.as_ref()) {
                                if let Some(headers) = refresh().await {
                                    if !wait_for_protection_admission(
                                        producer_protection_observer.as_ref(),
                                        add_item.server_id.as_deref().or(server_id.as_deref()),
                                        &producer_protection_sync_sources,
                                        &producer_operation_manager,
                                        &producer_operation_id,
                                    ).await {
                                        return Ok(response);
                                    }
                                    client.get(&url).headers(headers).send().await
                                } else { Ok(response) }
                            } else { Ok(response) }
                        }
                        Ok(response)
                            if response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS
                                && !response.status().is_server_error() => Ok(response),
                        Ok(response) => {
                            crate::daemon_log!(
                                "[Sync] Retrying HTTP source for '{}' after status {}",
                                add_item.name,
                                response.status()
                            );
                            if !wait_for_protection_admission(
                                producer_protection_observer.as_ref(),
                                add_item.server_id.as_deref().or(server_id.as_deref()),
                                &producer_protection_sync_sources,
                                &producer_operation_manager,
                                &producer_operation_id,
                            ).await {
                                return Ok(response);
                            }
                            client.get(&url).headers(sync_headers.clone()).send().await
                        }
                        Err(first_error) => {
                            crate::daemon_log!("[Sync] Retrying HTTP source for '{}': {}", add_item.name, first_error);
                            if !wait_for_protection_admission(
                                producer_protection_observer.as_ref(),
                                add_item.server_id.as_deref().or(server_id.as_deref()),
                                &producer_protection_sync_sources,
                                &producer_operation_manager,
                                &producer_operation_id,
                            ).await {
                                return Err(first_error);
                            }
                            client.get(&url).headers(sync_headers.clone()).send().await
                        }
                    }
                } => result,
                _ = wait_for_operation_cancellation(&producer_operation_manager, &producer_operation_id) => break,
            };
            let response = match response_result {
                Ok(response) => response,
                Err(e) => {
                    if add_item.is_auto_fill {
                        warnings.push(format!("[Sync] Auto-Fill source failed for '{}': {}", add_item.name, e));
                        mark_operation_item_handled(&producer_operation_manager, &producer_operation_id, add_item.size_bytes).await;
                        continue;
                    }
                    errors.push(SyncFileError {
                        jellyfin_id: add_item.jellyfin_id.clone(),
                        filename: add_item.name.clone(),
                        error_message: format!("Failed to open stream: {}", e),
                    });
                    let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
                    break;
                }
            };
            if !response.status().is_success() {
                if download_profile.is_some() {
                    warnings.push(format!(
                        "[Sync] Skipped '{}' ({}) because required transcoding returned status {}",
                        add_item.name,
                        add_item.jellyfin_id,
                        response.status()
                    ));
                    mark_operation_item_handled(
                        &producer_operation_manager,
                        &producer_operation_id,
                        add_item.size_bytes,
                    )
                    .await;
                } else {
                    let error_message = format!("Stream returned status {}", response.status());
                    if add_item.is_auto_fill {
                        warnings.push(format!("[Sync] Auto-Fill source failed for '{}': {}", add_item.name, error_message));
                        mark_operation_item_handled(&producer_operation_manager, &producer_operation_id, add_item.size_bytes).await;
                    } else {
                        errors.push(SyncFileError {
                            jellyfin_id: add_item.jellyfin_id.clone(),
                            filename: add_item.name.clone(),
                            error_message,
                        });
                        let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
                        break;
                    }
                }
                continue;
            }

            let response_content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok());
            if let Some(media) = direct_media.as_ref()
                && response_content_type != media.request.expected_content_type.as_deref()
            {
                warnings.push(format!(
                    "[Sync] Skipped '{}' ({}): direct response content type changed",
                    add_item.name, add_item.jellyfin_id
                ));
                mark_operation_item_handled(&producer_operation_manager, &producer_operation_id, add_item.size_bytes).await;
                continue;
            }
            let response_format = provider_audio_format(None, response_content_type);
            let extension_override = if let Some(target) = local_target.as_ref() {
                // This response is the original, not the requested output. A
                // definite non-audio response must never enter the decoder.
                if !local_original_content_type_is_allowed(response_content_type) {
                    let error_message = format!(
                        "Original download returned an unrecognized non-audio content type: {}",
                        response_content_type.unwrap_or_default()
                    );
                    if add_item.is_auto_fill {
                        warnings.push(format!(
                            "[Sync] Auto-Fill source failed for '{}' ({}): {}",
                            add_item.name, add_item.jellyfin_id, error_message
                        ));
                        mark_operation_item_handled(
                            &producer_operation_manager,
                            &producer_operation_id,
                            add_item.size_bytes,
                        ).await;
                        continue;
                    }
                    errors.push(SyncFileError {
                        jellyfin_id: add_item.jellyfin_id.clone(),
                        filename: add_item.name.clone(),
                        error_message,
                    });
                    let _ = producer_operation_manager
                        .request_cancel(&producer_operation_id).await;
                    break;
                }
                Some(target.extension.to_string())
            } else if !producer_compatibility.is_constrained() {
                source_format
                    .extension
                    .clone()
                    .or_else(|| response_format.extension.clone())
            } else if profile.is_some() {
                let fallback_profile = profile.as_ref().filter(|_| producer_encoding_session.is_some())
                    .and_then(|p| {
                        crate::transcoding::local::resolve(
                            &crate::transcoding::local::normalized_for_source(p, add_item.source_audio),
                        ).ok()
                    });
                // Navidrome answers a format it does not know with the original, whose type the
                // device may play although the file is over its limits.
                let original_returned = add_item.source_audio.original_size_bytes
                    .is_some_and(|size| size > 0 && response.content_length() == Some(size));
                if !response_format.is_empty()
                    && producer_compatibility.output_is_compatible(&response_format)
                    && !(original_returned && fallback_profile.is_some())
                {
                    response_format.extension.clone().or_else(|| {
                        profile
                            .as_ref()
                            .and_then(|profile| profile.container.as_deref())
                            .and_then(clean_audio_extension)
                    })
                } else {
                    // Server-side transcoding was requested but the provider
                    // returned the original file (or an unrecognised stream)
                    // instead of the requested output format. Fall back to
                    // local encoding when an encoder is available so the track
                    // still reaches the device in the desired format.
                    if let Some(target) = fallback_profile.as_ref() {
                        crate::daemon_log!(
                            "[Sync] Server transcode for '{}' returned unconfirmed/incompatible output; falling back to local encoding",
                            add_item.name
                        );
                        local_profile = profile.clone();
                        Some(target.extension.to_string())
                    } else {
                        let reason = if response_format.is_empty() {
                            format!(
                                "transcoding to {} was requested but the provider output was unconfirmed (server may not support this format; try local encoding)",
                                producer_compatibility.transcode_target_label()
                            )
                        } else {
                            format!(
                                "the provider returned incompatible content type {:?} (server may not support transcoding to {}; try local encoding)",
                                response_content_type.unwrap_or("unknown"),
                                producer_compatibility.transcode_target_label()
                            )
                        };
                        warnings.push(format!(
                            "[Sync] Skipped '{}' ({}) because {}",
                            add_item.name, add_item.jellyfin_id, reason
                        ));
                        mark_operation_item_handled(
                            &producer_operation_manager,
                            &producer_operation_id,
                            add_item.size_bytes,
                        )
                        .await;
                        continue;
                    }
                }
            } else {
                let has_unrecognized_specific_content_type =
                    response_content_type.is_some_and(|content_type| {
                        response_format.is_empty() && !is_generic_binary_content_type(content_type)
                    });
                if (!response_format.is_empty()
                    && !producer_compatibility.output_is_compatible(&response_format))
                    || has_unrecognized_specific_content_type
                {
                    warnings.push(format!(
                        "[Sync] Skipped '{}' ({}) because the provider returned incompatible content type {:?}",
                        add_item.name,
                        add_item.jellyfin_id,
                        response_content_type.unwrap_or("unknown")
                    ));
                    mark_operation_item_handled(
                        &producer_operation_manager,
                        &producer_operation_id,
                        add_item.size_bytes,
                    )
                    .await;
                    continue;
                }
                source_format
                    .extension
                    .clone()
                    .or_else(|| response_format.extension.clone())
            };

            crate::daemon_log!(
                "[Sync] Preparing '{}': constructing target path",
                add_item.name
            );
            let construction = match construct_destination(
                ipod_folders, &media_root, &add_item, extension_override.as_deref(),
            ).and_then(|path| {
                if add_item.media_role == crate::device::MediaRole::Music {
                    producer_music_destinations.lock().unwrap_or_else(|p| p.into_inner())
                        .allocate((add_item.server_id.clone(), add_item.jellyfin_id.clone()), &add_item.name,
                            path, &media_root, &producer_device_path)
                } else { Ok(path) }
            }) {
                Ok(result) => result,
                Err(e) => {
                    let error_message = format!("Failed to construct file path: {}", e);
                    if add_item.is_auto_fill {
                        warnings.push(format!("[Sync] Auto-Fill source failed for '{}': {}", add_item.name, error_message));
                        mark_operation_item_handled(&producer_operation_manager, &producer_operation_id, add_item.size_bytes).await;
                        continue;
                    }
                    errors.push(SyncFileError {
                        jellyfin_id: add_item.jellyfin_id.clone(),
                        filename: add_item.name.clone(),
                        error_message,
                    });
                    let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
                    break;
                }
            };

            let count_started = std::time::Instant::now();
            let count_permit = tokio::select! {
                permit = Arc::clone(&producer_count_limiter).acquire_owned() => permit.ok(),
                _ = wait_for_operation_cancellation(&producer_operation_manager, &producer_operation_id) => None,
            };
            let Some(count_permit) = count_permit else {
                break;
            };
            let count_wait = count_started.elapsed();
            blocked += count_wait;
            if count_wait > Duration::ZERO {
                crate::daemon_log!(
                    "[Sync] Producer count-capacity wait for '{}' blocked_ms={:.2}",
                    add_item.name,
                    count_wait.as_secs_f64() * 1000.0
                );
            }

            let bounded_rate = local_profile.as_ref().and_then(|profile| {
                match (
                    profile.max_sample_rate_hz,
                    add_item.source_audio.sample_rate_hz,
                ) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                }
            });
            let bounded_channels = local_profile.as_ref().and_then(|profile| {
                match (profile.max_channels, add_item.source_audio.channels) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                }
            });
            // Missing source properties are not fabricated device maxima. One
            // unknown lossless file owns the full byte budget until it can drain.
            // It never waits for an output reservation held by another original.
            let exclusive_lossless = local_profile
                .as_ref()
                .is_some_and(TranscodeProfile::is_lossless)
                && (bounded_rate.is_none() || bounded_channels.is_none());
            let mut output_headroom = if exclusive_lossless {
                0
            } else if let Some(profile) = local_profile.as_ref() {
                let duration = planned_duration_seconds(&add_item);
                let payload = if profile.is_lossless() {
                    duration
                        .saturating_mul(u64::from(bounded_rate.expect("bounded lossless rate")))
                        .saturating_mul(u64::from(
                            bounded_channels.expect("bounded lossless channels"),
                        ))
                        .saturating_mul(4)
                } else {
                    duration
                        .saturating_mul(u64::from(profile.max_bitrate_kbps.unwrap_or(320)))
                        .saturating_mul(125)
                };
                // Covers are capped at 16 MiB; Ogg picture comments expand
                // them by 4/3 before tag and muxer overhead.
                payload
                    .saturating_add(payload / 4)
                    .saturating_add(24 * 1024 * 1024)
            } else {
                0
            };
            let tag_container = direct_media.as_ref()
                .filter(|media| media.book_tags.is_some())
                .map(|media| media.container.as_str());
            let known_original_size = response.content_length().or(add_item.source_audio.original_size_bytes);
            let original_reservation = if local_profile.is_some() {
                known_original_size.unwrap_or(0)
            } else if tag_container.is_some() {
                known_original_size.unwrap_or(add_item.size_bytes)
            } else {
                add_item.size_bytes
            };
            let byte_permit_result = async {
                let allow_oversized = split_chapters && known_original_size.is_some();
                let reservation = if exclusive_lossless {
                    settings.staging_max_bytes
                } else {
                    let encode_source = if allow_oversized && tag_container.is_some() {
                        crate::sync_tags::tagged_size_limit(original_reservation)?
                    } else {
                        original_reservation
                    };
                    let encode_peak = encode_source.saturating_add(output_headroom);
                    let tag_peak = known_original_size.zip(tag_container)
                        .map(|(size, container)| crate::sync_tags::rewrite_reservation(size, container))
                        .transpose()?.unwrap_or(0);
                    encode_peak.max(tag_peak)
                };
                if allow_oversized && reservation > settings.staging_max_bytes {
                    crate::daemon_log!("[Sync] Reserving {reservation} bytes of temporary space for a large audiobook");
                    producer_byte_limiter.acquire_oversized(reservation, std::env::temp_dir(),
                        &producer_operation_manager, &producer_operation_id).await
                } else {
                    producer_byte_limiter.acquire(reservation, &producer_operation_manager, &producer_operation_id).await
                }
            }.await;
            let (mut byte_permit, byte_wait) = match byte_permit_result {
                Ok(result) => result,
                Err(e) => {
                    if producer_operation_manager
                        .is_cancelled(&producer_operation_id)
                        .await
                    {
                        break;
                    }
                    errors.push(SyncFileError {
                        jellyfin_id: add_item.jellyfin_id.clone(),
                        filename: add_item.name.clone(),
                        error_message: e.to_string(),
                    });
                    continue;
                }
            };
            byte_permit.output_headroom = output_headroom;
            blocked += byte_wait;
            if byte_wait > Duration::ZERO {
                crate::daemon_log!(
                    "[Sync] Producer byte-capacity wait for '{}' blocked_ms={:.2} staged_bytes={}",
                    add_item.name,
                    byte_wait.as_secs_f64() * 1000.0,
                    producer_byte_limiter.used()
                );
            }

            let total_size = original_reservation;
            let source_file_limit = if split_chapters {
                MAX_FILE_BUFFER_BYTES.max(known_original_size.unwrap_or(0))
            } else {
                MAX_FILE_BUFFER_BYTES
            };
            let progress_callback = Arc::new(|_, _| {}) as ProgressCallback;

            crate::daemon_log!("[Sync] Staging '{}'", add_item.name);
            let t_staging = std::time::Instant::now();
            if staging_dir.is_none() {
                match tempfile::Builder::new()
                    .prefix(&provider_sync_staging_prefix(&producer_operation_id))
                    .tempdir()
                    .context("Failed to create provider sync staging directory")
                {
                    Ok(dir) => {
                        crate::daemon_log!(
                            "[Sync] Provider sync staging directory: {}",
                            dir.path().display()
                        );
                        staging_dir = Some(dir);
                    }
                    Err(e) => {
                        let error_message = e.to_string();
                        if add_item.is_auto_fill {
                            warnings.push(format!("[Sync] Auto-Fill source failed for '{}': {}", add_item.name, error_message));
                            mark_operation_item_handled(&producer_operation_manager, &producer_operation_id, add_item.size_bytes).await;
                            continue;
                        }
                        errors.push(SyncFileError {
                            jellyfin_id: add_item.jellyfin_id.clone(),
                            filename: add_item.name.clone(),
                            error_message,
                        });
                        let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
                        break;
                    }
                }
            }
            let staging_dir_path = staging_dir
                .as_ref()
                .expect("provider sync staging directory should exist")
                .path();
            let staged_path = staging_dir_path.join(format!(
                "{index:06}-{}",
                provider_sync_staging_path_component(&add_item.jellyfin_id)
            ));
            let mut response = response;
            let staged_size_result = loop {
                let result = stream_to_staging_file(
                    response.bytes_stream(),
                    total_size,
                    source_file_limit,
                    Arc::clone(&progress_callback),
                    &staged_path,
                    &producer_operation_manager,
                    &producer_operation_id,
                    &mut byte_permit,
                )
                .await;
                if result.is_ok()
                    || producer_operation_manager
                        .is_cancelled(&producer_operation_id)
                        .await
                {
                    break result;
                }

                let first_error = result.unwrap_err();
                crate::daemon_log!(
                    "[Sync] Retrying staged source for '{}': {}",
                    add_item.name,
                    first_error
                );
                let _ = tokio::fs::remove_file(&staged_path).await;
                let retry_client = if direct_media.is_some() {
                    reqwest::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .build()
                        .expect("valid HTTP client")
                } else {
                    reqwest::Client::new()
                };
                let retry_response = tokio::select! {
                    result = retry_client.get(&url).headers(sync_headers.clone()).send() => result,
                    _ = wait_for_operation_cancellation(&producer_operation_manager, &producer_operation_id) => {
                        break Err(anyhow::anyhow!("Cancelled while retrying staged source"));
                    },
                };
                match retry_response {
                    Ok(retry) if retry.status().is_success() => {
                        if let Some(media) = direct_media.as_ref() {
                            let retry_content_type = retry
                                .headers()
                                .get(reqwest::header::CONTENT_TYPE)
                                .and_then(|value| value.to_str().ok());
                            if retry_content_type != media.request.expected_content_type.as_deref() {
                                break Err(anyhow::anyhow!(
                                    "Direct response content type changed on retry after: {}",
                                    first_error
                                ));
                            }
                        }
                        response = retry;
                        break stream_to_staging_file(
                            response.bytes_stream(),
                            total_size,
                            source_file_limit,
                            progress_callback,
                            &staged_path,
                            &producer_operation_manager,
                            &producer_operation_id,
                            &mut byte_permit,
                        )
                        .await;
                    }
                    Ok(retry) => break Err(anyhow::anyhow!(
                        "Source retry returned status {} after: {}",
                        retry.status(),
                        first_error
                    )),
                    Err(retry_error) => break Err(anyhow::anyhow!(
                        "Source retry failed after {}: {}",
                        first_error,
                        retry_error
                    )),
                }
            };
            let staged_size_result = match staged_size_result {
                Ok(size) => apply_staged_book_tags(
                    &staged_path, size, direct_media.as_ref(), &mut byte_permit,
                    &producer_operation_manager, &producer_operation_id,
                ).await,
                Err(error) => Err(error),
            };
            let mut staged_size = match staged_size_result {
                Ok(staged_size) => staged_size,
                Err(e) => {
                    let _ = tokio::fs::remove_file(&staged_path).await;
                    if producer_operation_manager
                        .is_cancelled(&producer_operation_id)
                        .await
                    {
                        break;
                    }
                    let error_message = format!("Failed to stage stream: {}", e);
                    if add_item.is_auto_fill {
                        warnings.push(format!("[Sync] Auto-Fill source failed for '{}': {}", add_item.name, error_message));
                        mark_operation_item_handled(&producer_operation_manager, &producer_operation_id, add_item.size_bytes).await;
                        continue;
                    }
                    errors.push(SyncFileError {
                        jellyfin_id: add_item.jellyfin_id.clone(),
                        filename: add_item.name.clone(),
                        error_message,
                    });
                    let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
                    break;
                }
            };
            if local_profile.is_none() && let Some(covers) = &producer_covers {
                let file = covers::Staged {
                    path: &staged_path, size: staged_size, total: staged_size,
                    item: &add_item, converted: profile.is_some(),
                };
                let (size, warning) = covers.finish(
                    file, producer_provider.as_ref(), &mut byte_permit,
                    &producer_operation_manager, &producer_operation_id,
                ).await;
                staged_size = size;
                warning.into_iter().for_each(|warning| warnings.push(warning));
            }
            if exclusive_lossless {
                output_headroom = byte_permit.bytes.saturating_sub(staged_size);
            }
            byte_permit.shrink_to(staged_size.saturating_add(output_headroom));
            if local_profile.is_none() { byte_permit.mark_complete(); }
            let staging_elapsed = t_staging.elapsed();
            let staging_timing = transfer_timing(staged_size, staging_elapsed);
            staging.record(staged_size, staging_elapsed);
            let reader_bytes = producer_reader_bytes.fetch_add(
                staged_size,
                std::sync::atomic::Ordering::Relaxed,
            ) + staged_size;
            let average_staging_timing =
                transfer_timing(reader_bytes, producer_reader_started.elapsed());
            producer_operation_manager
                .modify_operation(&producer_operation_id, |operation| {
                    operation.average_reading_speed_mb_s =
                        Some(average_staging_timing.speed_mb_s);
                })
                .await;
            crate::daemon_log!(
                "[Sync] '{}' staged_size={}B staging={:.2}ms({:.1}MB/s)",
                add_item.name,
                staged_size,
                staging_timing.elapsed_ms,
                staging_timing.speed_mb_s
            );
            if producer_operation_manager
                .is_cancelled(&producer_operation_id)
                .await
            {
                let _ = tokio::fs::remove_file(&staged_path).await;
                break;
            }
            let rel_path = construction
                .path
                .strip_prefix(&producer_device_path)
                .unwrap_or(&construction.path)
                .to_string_lossy()
                .replace('\\', "/");

            let staged_track = StagedTrack {
                add_item,
                staged_path,
                chapters: Vec::new(),
                rel_path,
                staged_size,
                staging_timing,
                original_name: construction.original_name,
                add_index: index,
                _count_permit: count_permit,
                _byte_permit: byte_permit,
            };
            if let Some(profile) = local_profile {
                let tx = staged_tx.clone();
                let manager = Arc::clone(&producer_operation_manager);
                let operation = producer_operation_id.clone();
                let covers = producer_covers.clone().map(|covers| (covers, Arc::clone(&producer_provider)));
                let session = Arc::clone(producer_encoding_session.as_ref().expect("encoding session exists whenever a transcode profile is active"));
                encodings.spawn(async move {
                    encode_and_enqueue(staged_track, profile, split_chapters, output_headroom, session, tx, manager, operation, covers).await
                });
                continue;
            }
            let mut staged = staged_track;
            let send_started = std::time::Instant::now();
            loop {
                if producer_operation_manager
                    .is_cancelled(&producer_operation_id)
                    .await
                {
                    staged.discard().await;
                    break;
                }
                match staged_tx.try_send(staged) {
                    Ok(()) => {
                        let send_wait = send_started.elapsed();
                        blocked += send_wait;
                        crate::daemon_log!(
                            "[Sync] Provider queue enqueue index={} blocked_ms={:.2} queue_depth={} staged_bytes={}",
                            index,
                            send_wait.as_secs_f64() * 1000.0,
                            settings.staging_max_tracks.saturating_sub(staged_tx.capacity()),
                            producer_byte_limiter.used()
                        );
                        break;
                    }
                    Err(mpsc::error::TrySendError::Full(returned)) => {
                        staged = returned;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(mpsc::error::TrySendError::Closed(returned)) => {
                        returned.discard().await;
                        let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
                        break;
                    }
                }
            }
        }

        while let Some(result) = encodings.join_next().await {
            match result {
                Ok(EncodingOutcome::Warnings(found)) => found.into_iter().for_each(|warning| warnings.push(warning)),
                Ok(EncodingOutcome::Error(error)) => errors.push(error),
                Ok(EncodingOutcome::Complete) => {},
                Err(error) => { errors.push(SyncFileError { jellyfin_id:String::new(), filename:"local-encoding".into(), error_message:error.to_string() }); let _ = producer_operation_manager.request_cancel(&producer_operation_id).await; }
            }
        }
        if !priority_barrier_passed {
            tokio::select! {
                _ = producer_priority_barrier.wait() => {},
                _ = wait_for_operation_cancellation(&producer_operation_manager, &producer_operation_id) => {},
            }
        }

        if let Some(error) = warnings.failure.take() {
            errors.push(SyncFileError {jellyfin_id:String::new(),filename:"sync-warnings".into(),error_message:error});
            let _ = producer_operation_manager.request_cancel(&producer_operation_id).await;
        }
        ProviderProducerOutcome {
            errors,
            warnings: warnings.finish(),
            staging_dir,
            blocked,
            server_id,
            staging,
        }
        })
    }};
    }

    // Open every fallible plan cursor before beginning device work or spawning a producer.
    let producer_groups = producer_groups.into_iter().map(|(server_id, count, manual)| {
        let adds = delta.adds.cursor(Some(server_id.clone()), true)?;
        Ok((server_id, count, manual, adds))
    }).collect::<Result<Vec<_>>>()?;
    if let Err(e) = device_io.begin_sync_job().await {
        errors.push(SyncFileError {
            jellyfin_id: String::new(),
            filename: String::new(),
            error_message: format!("Failed to begin device sync job: {}", e),
        });
    }
    if errors.is_empty()
        && let Some(snapshot) = device_manager.get_manifest_for_device(&operation_device_id).await
        && let Err(error) = audiobook::recover_chapter_writes(&snapshot, device_io.as_ref(), device_path, is_mtp, checkpoint).await
    {
        errors.push(SyncFileError { jellyfin_id: String::new(), filename: "audiobook chapters".into(), error_message: format!("{error:#}") });
        let _ = operation_manager.request_cancel(&operation_id).await;
    }
    setup_log.finish(crate::sync_logging::outcome(!errors.is_empty(), operation_manager.is_cancelled(&operation_id).await), delta.adds.len());
    transfer_log.next("transfer");
    deletion_log.next("managed_deletions");
    let mut deletion_errors = 0;
    let mut producers = Vec::new();
    for (server_id, count, manual, adds) in producer_groups {
        let group_provider = server_id
            .as_ref()
            .and_then(|id| providers_by_server.get(id))
            .cloned()
            .or_else(|| provider.clone()).expect("audio transfers have a provider");
        producers.push(spawn_provider!(server_id, adds, group_provider, count, manual));
    }
    drop(staged_tx);

    let mut writer_idle = Duration::ZERO;
    let mut writer_timing = TransferTotals::default();
    let mut writer_failed = false;
    let mut selected_destinations: HashMap<String, (String, crate::device::MediaRole)> = HashMap::new();
    let mut artwork_manifest = target.manifest.clone();
    artwork_manifest.synced_items.retain(|item| {
        !deleted_ids.contains(&item.jellyfin_id)
            && !replaced_ids.contains(&item.jellyfin_id)
            && !rekeyed_ids.contains(&item.jellyfin_id)
    });
    let (mut folder_artwork, artwork_warnings) = artwork::Incremental::new(
        artwork_manifest, &device_io, &operation_manager, &operation_id, checkpoint,
    ).await;
    for warning in artwork_warnings {
        crate::daemon_log!("{}", warning);
        let _ = warning_journal.record(&warning);
        sync_warnings.push(warning);
    }
    loop {
        let wait_started = std::time::Instant::now();
        let next = tokio::select! {
            next = staged_rx.recv() => next,
            _ = wait_for_operation_cancellation(&operation_manager, &operation_id) => None,
        };
        let waited = wait_started.elapsed();
        writer_idle += waited;
        if let Some(prepared) = next.as_ref() {
            crate::daemon_log!(
                "[Sync] Provider queue dequeue index={} writer_idle_ms={:.2} queue_depth={} staged_bytes={}",
                prepared.details().2,
                waited.as_secs_f64() * 1000.0,
                staged_rx.len(),
                byte_limiter.used()
            );
        }
        let Some(mut prepared) = next else { break; };
        if writer_failed || operation_manager.is_cancelled(&operation_id).await {
            prepared.discard().await;
            continue;
        }
        let largest_file = prepared.chapters.iter().map(|chapter| chapter.size).max().unwrap_or(prepared.staged_size);
        if largest_file > MAX_FILE_BUFFER_BYTES {
            let staged = &prepared;
            errors.push(SyncFileError {
                jellyfin_id: staged.add_item.jellyfin_id.clone(), filename: staged.add_item.name.clone(),
                error_message: format!("Staged file too large ({largest_file} bytes > {MAX_FILE_BUFFER_BYTES} byte limit)"),
            });
            let _ = operation_manager.request_cancel(&operation_id).await;
            prepared.discard().await;
            writer_failed = true;
            continue;
        }
        let replacement_id = force_id_changes.get(&prepared.add_item.jellyfin_id).unwrap_or(&prepared.add_item.jellyfin_id).clone();
        let old_split_primary = split_primary_by_id.get(&replacement_id);
        let members = if prepared.chapters.is_empty() {
            Vec::new()
        } else {
            match audiobook::chapter_destinations(&prepared, device_path, device_io.as_ref(), &audiobook_destinations, &replacement_id).await {
                Ok(members) => {
                    prepared.rel_path.clone_from(&members[0].path);
                    members
                }
                Err(error) => {
                    errors.push(SyncFileError { jellyfin_id: prepared.add_item.jellyfin_id.clone(), filename: prepared.rel_path.clone(), error_message: format!("{error:#}") });
                    let _ = operation_manager.request_cancel(&operation_id).await;
                    prepared.discard().await;
                    writer_failed = true;
                    continue;
                }
            }
        };
        let (add_item, rel_path, _) = prepared.details();
        let destination_key = normalized_device_folder(rel_path);
        match inspect_sync_destination(
            device_io.as_ref(),
            device_path,
            target.manifest.media_path(crate::device::MediaRole::Music),
            add_item.media_role,
            rel_path,
            is_mtp,
            &owned_manifest_paths,
        ).await {
            Ok(true) => crate::daemon_log!(
                "[Sync] Replacing untracked music destination '{}'", rel_path
            ),
            Ok(false) => {},
            Err(error) => {
                errors.push(SyncFileError {
                    jellyfin_id: add_item.jellyfin_id.clone(),
                    filename: rel_path.clone(),
                    error_message: format!("{error:#}"),
                });
                let _ = operation_manager.request_cancel(&operation_id).await;
                prepared.discard().await;
                writer_failed = true;
                continue;
            }
        }
        if let Some((first_id, first_role)) = selected_destinations.get(&destination_key)
            && (first_id != &add_item.jellyfin_id || *first_role != add_item.media_role) {
            errors.push(SyncFileError {
                jellyfin_id: add_item.jellyfin_id.clone(), filename: rel_path.clone(),
                error_message: format!("Selected tracks '{}' and '{}' resolve to the same destination; earlier output preserved",
                    first_id, add_item.jellyfin_id),
            });
            let _ = operation_manager.request_cancel(&operation_id).await;
            prepared.discard().await;
            writer_failed = true;
            continue;
        }
        let staged = prepared;
        let local_tags = if (target.manifest.rockbox.enabled || ipod.is_some()) && members.is_empty() {
            let probe_started = std::time::Instant::now();
            let path = staged.staged_path.clone();
            let progress = Arc::new(crate::device_music_scan::Progress::default());
            let worker_progress = Arc::clone(&progress);
            let mut worker = tokio::task::spawn_blocking(move ||
                crate::device_music_scan::probe_path(&path, &worker_progress));
            let result = tokio::select! {
                result = &mut worker => result,
                _ = wait_for_operation_cancellation(&operation_manager, &operation_id) => {
                    progress.cancelled.store(true, Ordering::Relaxed);
                    worker.await
                }
            };
            crate::daemon_log!("[Rockbox] phase=local_probe elapsed_ms={} success={}", probe_started.elapsed().as_millis(), matches!(&result, Ok(Ok(_))));
            match result {
                Ok(Ok(tags)) => Some(tags),
                _ => None, // Existing device fallback retains the per-track warning policy.
            }
        } else { None };
        if operation_manager.is_cancelled(&operation_id).await {
            staged.discard().await;
            writer_failed = true;
            continue;
        }
        mark_operation_preparing_file(&operation_manager, &operation_id,
            &staged.add_item.name, staged.add_item.size_bytes).await;
        let t_write = std::time::Instant::now();
        // Recheck destination safety after staging and immediately before the atomic write.
        if let Ok(free)=device_io.free_space().await {
            if staged.staged_size.saturating_add(ipod_reserve)>free {
                errors.push(SyncFileError {jellyfin_id:staged.add_item.jellyfin_id.clone(),filename:staged.rel_path.clone(),error_message:"Insufficient device space for the actual output file".into()});
                let _=operation_manager.request_cancel(&operation_id).await;
                let _=tokio::fs::remove_file(&staged.staged_path).await;
                writer_failed=true;continue;
            }
        }
        crate::daemon_log!("[Sync] Writing '{}'", staged.add_item.name);
        let write_result = async {
            if members.is_empty() {
                if staged.add_item.media_role == crate::device::MediaRole::Audiobook {
                    anyhow::ensure!(audiobook_destinations.get(&MusicDestinations::key(&staged.rel_path))
                        .is_none_or(|owner| owner == &staged.add_item.jellyfin_id || owner == &replacement_id),
                        "Destination is owned by another track; file preserved");
                }
                if old_split_primary.is_some() {
                    audiobook::remember_chapter_writes(&staged, &members, checkpoint).await?;
                }
                write_staged_audio(device_io.as_ref(), &staged.rel_path, &staged.staged_path, settings.copy_buffer_bytes).await?;
                if old_split_primary.is_some() {
                    anyhow::ensure!(device_io.file_length(&staged.rel_path).await? == Some(staged.staged_size),
                        "Replacement for chapter group is missing or incomplete after transfer");
                }
            } else {
                audiobook::remember_chapter_writes(&staged, &members, checkpoint).await?;
                for (chapter, member) in staged.chapters.iter().zip(&members) {
                    anyhow::ensure!(!operation_manager.is_cancelled(&operation_id).await, "Chapter transfer cancelled");
                    validate_owned_manifest_delete_path(device_path, &member.path, is_mtp).map_err(anyhow::Error::msg)?;
                    inspect_sync_destination(device_io.as_ref(), device_path,
                        target.manifest.media_path(crate::device::MediaRole::Music),
                        staged.add_item.media_role, &member.path, is_mtp, &owned_manifest_paths).await?;
                    write_staged_audio(device_io.as_ref(), &member.path, &chapter.path, settings.copy_buffer_bytes).await?;
                    anyhow::ensure!(device_io.file_length(&member.path).await? == Some(member.size_bytes),
                        "Chapter '{}' is missing or incomplete after transfer", member.path);
                }
            }
            Ok::<(), anyhow::Error>(())
        }.await;
        match write_result {
            Ok(_) => {
                if members.is_empty() && !device_io.write_verifies_internally()
                    && !device_file_exists(device_io.as_ref(), &staged.rel_path).await
                {
                    errors.push(SyncFileError {
                        jellyfin_id: staged.add_item.jellyfin_id.clone(),
                        filename: staged.add_item.name.clone(),
                        error_message:
                            "File reported as written but not found on device after transfer"
                                .to_string(),
                    });
                    let _ = tokio::fs::remove_file(&staged.staged_path).await;
                    continue;
                }
                let write_elapsed = t_write.elapsed();
                let write_timing = transfer_timing(staged.staged_size, write_elapsed);
                writer_timing.record(staged.staged_size, write_elapsed);
                let average_write_timing = writer_timing.timing();
                let staged_cleanup = if members.is_empty() {
                    match tokio::fs::remove_file(&staged.staged_path).await {
                        Ok(()) => "ok".to_string(),
                        Err(e) => format!("error: {e}"),
                    }
                } else {
                    "deferred".to_string()
                };
                crate::daemon_log!(
                    "[Sync] '{}' staged_size={}B staging={:.2}ms({:.1}MB/s) write={:.2}ms({:.1}MB/s) staged_cleanup={} queue_depth={} staged_bytes={}",
                    staged.add_item.name,
                    staged.staged_size,
                    staged.staging_timing.elapsed_ms,
                    staged.staging_timing.speed_mb_s,
                    write_timing.elapsed_ms,
                    write_timing.speed_mb_s,
                    staged_cleanup,
                    staged_rx.len(),
                    byte_limiter.used()
                );
                let synced_at = now_iso8601();
                let synced_item = crate::device::SyncedItem {
                    media_role: staged.add_item.media_role,
                    jellyfin_id: staged.add_item.jellyfin_id.clone(),
                    name: staged.add_item.name.clone(),
                    album: staged.add_item.album.clone(),
                    artist: staged.add_item.artist.clone(),
                    local_path: staged.rel_path.clone(),
                    size_bytes: staged.staged_size,
                    is_auto_fill: staged.add_item.is_auto_fill,
                    synced_at,
                    original_name: staged.original_name.clone(),
                    etag: staged.add_item.etag.clone(),
                    provider_album_id: staged.add_item.provider_album_id.clone(),
                    provider_content_type: staged.add_item.provider_content_type.clone(),
                    provider_suffix: staged.add_item.provider_suffix.clone(),
                    original_bitrate: staged.add_item.original_bitrate,
                    original_container: staged.add_item.provider_suffix.clone(),
                    track_number: staged.add_item.track_number,
                    server_id: staged.add_item.server_id.clone(),
                };
                let replacement_id = force_id_changes.get(&staged.add_item.jellyfin_id).unwrap_or(&staged.add_item.jellyfin_id);
                let replacement_delete: Option<SyncDeleteItem> = match delta.get("delete", replacement_id) {
                    Ok(item) => item,
                    Err(error) => {
                        errors.push(plan_read_error(error));
                        let _ = operation_manager.request_cancel(&operation_id).await;
                        writer_failed = true;
                        continue;
                    }
                };
                let mut replacement_cleanup_failed = false;
                let replacement_deletes_file = replacement_delete.as_ref()
                    .is_some_and(|item| item.local_path != staged.rel_path);
                if old_split_primary.is_none() && let Some(delete_item) =
                    replacement_delete.as_ref()
                    && retained_music.get(&normalized_device_folder(&delete_item.local_path))
                        .is_none_or(|owner| owner == &staged.add_item.jellyfin_id)
                    && let Some(error) = cleanup_replaced_file_after_write(
                        delete_item,
                        &staged.rel_path,
                        device_path,
                        &managed_path,
                        managed_subfolder_for_delete.as_deref(),
                        is_mtp,
                        &owned_manifest_paths,
                        &device_io,
                        &operation_manager,
                        &operation_id,
                    )
                    .await
                {
                    replacement_cleanup_failed = true;
                    deletion_errors += 1;
                    errors.push(error);
                }
                if let Some(primary) = old_split_primary {
                    let cleanup = async {
                        for member in &split_parts[primary] {
                            if member.path == staged.rel_path || members.iter().any(|new| new.path == member.path) {
                                continue;
                            }
                            validate_book_member(primary, &member.path, device_path, is_mtp)?;
                            if let Err(error) = device_io.delete_file(&member.path).await
                                && !is_missing_delete_error(&error)
                            {
                                return Err(error);
                            }
                        }
                        Ok::<(), anyhow::Error>(())
                    }.await;
                    if let Err(error) = cleanup {
                        errors.push(SyncFileError {
                            jellyfin_id: staged.add_item.jellyfin_id.clone(),
                            filename: staged.rel_path.clone(),
                            error_message: format!("Failed to remove replaced chapter: {error:#}"),
                        });
                        let _ = operation_manager.request_cancel(&operation_id).await;
                        writer_failed = true;
                        continue;
                    }
                    if replacement_delete.is_some() {
                        operation_manager.modify_operation(&operation_id, |operation| operation.files_completed += 1).await;
                    }
                }
                if replacement_cleanup_failed && !members.is_empty() {
                    let _ = operation_manager.request_cancel(&operation_id).await;
                    writer_failed = true;
                    continue;
                }
                let id_to_replace = staged.add_item.jellyfin_id.clone();
                if let Err(e) = checkpoint
                    .stage(1, |m| {
                        m.synced_items.retain(|item| {
                            item.jellyfin_id != id_to_replace
                                && force_id_changes
                                    .get(id_to_replace.as_str())
                                    .is_none_or(|old| {
                                        replacement_cleanup_failed || item.jellyfin_id != *old
                                    })
                        });
                        let exports = &mut m.audiobook_exports;
                        audiobook::clear_pending_chapter(exports, &staged.rel_path);
                        if let Some(delete) = &replacement_delete
                            && !replacement_cleanup_failed
                        {
                            audiobook::clear_pending_chapter(exports, &delete.local_path);
                        }
                        if let Some(primary) = old_split_primary
                            && let Some(old_members) = exports.parts.remove(primary)
                        {
                            for member in old_members {
                                audiobook::clear_pending_chapter(exports, &member.path);
                            }
                        }
                        if !members.is_empty() {
                            for member in &members {
                                audiobook::clear_pending_chapter(exports, &member.path);
                            }
                            m.audiobook_exports.parts.insert(staged.rel_path.clone(), members.clone());
                        }
                        m.synced_items.push(synced_item.clone());
                    })
                    .await
                {
                    errors.push(SyncFileError {
                        jellyfin_id: staged.add_item.jellyfin_id.clone(),
                        filename: staged.add_item.name.clone(),
                        error_message: format!("Per-file manifest write failed: {e}"),
                    });
                    let _ = operation_manager.request_cancel(&operation_id).await;
                    writer_failed = true;
                } else {
                    if let (Some(tags), Some(session)) = (&local_tags, ipod.as_mut()) {
                        session.remember(&staged.rel_path, tags.clone());
                    }
                    if let (Some(tags), Some(session)) = (local_tags, rockbox.as_mut()) {
                        if let Ok(Some(path)) = device_io.metadata_path(&staged.rel_path).await {
                            if let Ok(metadata) = std::fs::metadata(path) {
                                let _ = session.accept_transferred_metadata(staged.rel_path.clone(),
                                    synced_item.server_id.clone(), synced_item.jellyfin_id.clone(), metadata, tags);
                            }
                        }
                    }
                    let warnings = folder_artwork.touch(
                        &synced_item, staged.add_item.artwork.clone(), &device_io, provider.as_ref().expect("audio transfer has a provider"),
                        &providers_by_server, &operation_manager, &operation_id, checkpoint,
                    ).await;
                    for warning in warnings {
                        crate::daemon_log!("{}", warning);
                        let _ = warning_journal.record(&warning);
                        sync_warnings.push(warning);
                    }
                    completed_bytes_arc.fetch_add(
                        staged.add_item.size_bytes,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    let cumulative = completed_bytes_arc.load(std::sync::atomic::Ordering::Relaxed);
                    operation_manager
                        .modify_operation(&operation_id, |operation| {
                            operation.files_completed += 1;
                            operation.bytes_transferred = cumulative;
                            operation.average_writing_speed_mb_s =
                                Some(average_write_timing.speed_mb_s);
                        })
                        .await;
                    for member in &members {
                        owned_manifest_paths.insert(normalized_device_folder(&member.path));
                        audiobook_destinations.insert(MusicDestinations::key(&member.path), staged.add_item.jellyfin_id.clone());
                    }
                    if adds_audiobooks {
                        audiobook_destinations.insert(MusicDestinations::key(&staged.rel_path), staged.add_item.jellyfin_id.clone());
                    }
                    selected_destinations.insert(destination_key.clone(), (staged.add_item.jellyfin_id.clone(), staged.add_item.media_role));
                    if staged.add_item.media_role == crate::device::MediaRole::Music {
                        if let Some(paths) = retained_owner_paths.remove(&staged.add_item.jellyfin_id) {
                            for path in paths {
                                if retained_music.get(&path) == Some(&staged.add_item.jellyfin_id) { retained_music.remove(&path); }
                            }
                        }
                        retained_owner_paths.entry(staged.add_item.jellyfin_id.clone()).or_default().insert(destination_key.clone());
                        retained_music.insert(destination_key.clone(), staged.add_item.jellyfin_id.clone());
                    }
                    synced_count += 1;
                    if !replacement_deletes_file && !replacement_cleanup_failed && !operation_manager.is_cancelled(&operation_id).await {
                        if let Some(delete_item) = pending_deletes.next() {
                            match delete_item {
                                Ok(delete_item) => {
                                    if let Some(error) = delete_scheduled_managed_item(
                                        &delete_item,
                                        device_path,
                                        &managed_path,
                                        managed_subfolder_for_delete.as_deref(),
                                        is_mtp,
                                        &owned_manifest_paths,
                                        &device_io,
                                        checkpoint,
                                        &operation_manager,
                                        &operation_id,
                                        split_parts.get(&delete_item.local_path),
                                        &retained_music,
                                    )
                                    .await
                                    {
                                        deletion_errors += 1;
                                        errors.push(error);
                                    }
                                }
                                Err(error) => {
                                    errors.push(plan_read_error(error));
                                    let _ = operation_manager.request_cancel(&operation_id).await;
                                    writer_failed = true;
                                },
                            }
                        }
                    }
                }
            }
            Err(e) => {
                errors.push(SyncFileError {
                    jellyfin_id: staged.add_item.jellyfin_id.clone(),
                    filename: staged.add_item.name.clone(),
                    error_message: format!("Failed to write file: {}", e),
                });
                let _ = operation_manager.request_cancel(&operation_id).await;
                let _ = tokio::fs::remove_file(&staged.staged_path).await;
                writer_failed = true;
            }
        }
    }

    let mut producer_blocked = Duration::ZERO;
    let mut staging_dirs = Vec::new();
    let mut source_timings = Vec::new();
    for producer in producers {
        let producer_outcome = match producer.await {
            Ok(outcome) => outcome,
            Err(error) => {
                errors.push(SyncFileError {
                    jellyfin_id: String::new(),
                    filename: "provider-producer".into(),
                    error_message: format!("Provider sync producer task failed: {error}"),
                });
                let _ = operation_manager.request_cancel(&operation_id).await;
                continue;
            }
        };
        errors.extend(producer_outcome.errors);
        sync_warnings.extend(producer_outcome.warnings);
        producer_blocked += producer_outcome.blocked;
        source_timings.push((
            provider_source_label(producer_outcome.server_id),
            producer_outcome.staging.timing(),
        ));
        if let Some(staging_dir) = producer_outcome.staging_dir {
            staging_dirs.push(staging_dir);
        }
    }
    source_timings.sort_by(|left, right| left.0.cmp(&right.0));
    for (server, timing) in source_timings {
        crate::daemon_log!(
            "[Sync] Provider source summary server={} staging={:.2}ms({:.1}MB/s)",
            server,
            timing.elapsed_ms,
            timing.speed_mb_s
        );
    }
    let writer_timing = writer_timing.timing();
    crate::daemon_log!(
        "[Sync] Provider writer summary write={:.2}ms({:.1}MB/s)",
        writer_timing.elapsed_ms,
        writer_timing.speed_mb_s
    );
    crate::daemon_log!(
        "[Sync] Provider pipeline summary writer_idle_ms={:.2} producer_blocked_ms={:.2} queue_depth={} staged_bytes={}",
        writer_idle.as_secs_f64() * 1000.0,
        producer_blocked.as_secs_f64() * 1000.0,
        staged_rx.len(),
        byte_limiter.used()
    );
    for staging_dir in staging_dirs {
        let staging_path = staging_dir.path().to_path_buf();
        let staging_cleanup = match staging_dir.close() {
            Ok(()) => "ok".to_string(),
            Err(e) => format!("error: {e}"),
        };
        crate::daemon_log!(
            "[Sync] Provider sync staging cleanup path={} result={}",
            staging_path.display(),
            staging_cleanup
        );
    }
    if producer_blocked.is_zero() && delta.adds.is_empty() {
        crate::daemon_log!(
            "[Sync] Provider sync staging cleanup path=<not-created> result=skipped"
        );
    }

    transfer_log.finish(crate::sync_logging::outcome(!errors.is_empty(), operation_manager.is_cancelled(&operation_id).await), synced_count);
    crate::daemon_log!(
        "[Sync] Post-transfer metadata begin deletes={} id_changes={}",
        delta.deletes.len(),
        delta.id_changes.len()
    );
    for delete_item in pending_deletes {
        let delete_item = match delete_item {
            Ok(item) => item,
            Err(error) => { errors.push(plan_read_error(error)); let _ = operation_manager.request_cancel(&operation_id).await; break; }
        };
        if operation_manager.is_cancelled(&operation_id).await {
            break;
        }
        if let Some(error) = delete_scheduled_managed_item(
            &delete_item,
            device_path,
            &managed_path,
            managed_subfolder_for_delete.as_deref(),
            is_mtp,
            &owned_manifest_paths,
            &device_io,
            checkpoint,
            &operation_manager,
            &operation_id,
            split_parts.get(&delete_item.local_path),
            &retained_music,
        )
        .await
        {
            deletion_errors += 1;
            errors.push(error);
        }
    }

    deletion_log.finish(crate::sync_logging::outcome(deletion_errors > 0, operation_manager.is_cancelled(&operation_id).await), delta.deletes.len());
    crate::daemon_log!(
        "[Sync] Post-transfer ID updates begin count={}",
        delta.id_changes.len()
    );
    let mut identity_log = crate::sync_logging::Step::current("identity_updates");
    let identity_errors_before = errors.len();
    let id_changes = match delta.id_changes.iter() {
        Ok(cursor) => Some(cursor),
        Err(error) => {errors.push(plan_read_error(error)); let _ = operation_manager.request_cancel(&operation_id).await; None},
    };
    for id_change in id_changes.into_iter().flatten() {
        let id_change = match id_change {
            Ok(item) => item,
            Err(error) => {errors.push(plan_read_error(error)); let _ = operation_manager.request_cancel(&operation_id).await; break},
        };
        if force_id_changes.contains_key(id_change.new_jellyfin_id.as_str()) {
            continue;
        }
        if operation_manager.is_cancelled(&operation_id).await {
            break;
        }
        if id_change.reason_code.as_deref()==Some("device-file-reused") {
            match device_io.file_length(&id_change.old_local_path).await {
                Ok(Some(size)) if size==id_change.size_bytes => {},
                _ => { errors.push(SyncFileError {jellyfin_id:id_change.new_jellyfin_id.clone(),filename:id_change.old_local_path.clone(),error_message:"Existing device file changed after preparation; prepare sync again".into()});continue; }
            }
        }
        let old_resident = match delta.get::<crate::sync_plan::ResidentIdentity>("resident", &id_change.old_jellyfin_id) {
            Ok(item) => item,
            Err(error) => {errors.push(plan_read_error(error)); let _ = operation_manager.request_cancel(&operation_id).await; break},
        };
        if let Some(old) = &old_resident
            && !old.chapters.is_empty()
        {
            let verification = async {
                for member in &old.chapters {
                    validate_book_member(&old.local_path, &member.path, device_path, is_mtp)?;
                    anyhow::ensure!(device_io.file_length(&member.path).await? == Some(member.size_bytes),
                        "Existing chapter changed after preparation; prepare sync again");
                }
                Ok::<(), anyhow::Error>(())
            }.await;
            if let Err(error) = verification {
                errors.push(SyncFileError { jellyfin_id: id_change.new_jellyfin_id.clone(), filename: old.local_path.clone(), error_message: format!("{error:#}") });
                continue;
            }
        }
        let synced_at = now_iso8601();
        let synced_item = crate::device::SyncedItem {
            media_role: id_change.media_role,
            is_auto_fill: id_change.is_auto_fill.unwrap_or_else(|| old_resident.as_ref().is_some_and(|item| item.is_auto_fill)),
            jellyfin_id: id_change.new_jellyfin_id.clone(),
            name: id_change.name.clone(),
            album: id_change.album.clone(),
            artist: id_change.artist.clone(),
            local_path: id_change.old_local_path.clone(),
            size_bytes: id_change.size_bytes,
            synced_at,
            original_name: id_change.original_name.clone(),
            etag: id_change.etag.clone(),
            provider_album_id: id_change.provider_album_id.clone(),
            provider_content_type: id_change.provider_content_type.clone(),
            provider_suffix: id_change.provider_suffix.clone(),
            original_bitrate: None,
            original_container: None,
            track_number: None,
            server_id: id_change.source_server_id.clone(),
        };
        let id_to_remove = id_change.old_jellyfin_id.clone();
        if let Err(e) = checkpoint
            .stage(1, |m| {
                let mut synced_item = synced_item;
                if synced_item.media_role == crate::device::MediaRole::Audiobook {
                    synced_item.track_number = m.synced_items.iter()
                        .find(|item| item.jellyfin_id == id_to_remove)
                        .and_then(|item| item.track_number);
                }
                m.synced_items.retain(|i| i.jellyfin_id != id_to_remove);
                m.synced_items.push(synced_item);
            })
            .await
        {
            errors.push(SyncFileError {
                jellyfin_id: id_change.new_jellyfin_id.clone(),
                filename: id_change.name.clone(),
                error_message: format!("Per-ID-change manifest write failed: {e}"),
            });
            let _ = operation_manager.request_cancel(&operation_id).await;
        } else { synced_count += 1; }
    }

    crate::daemon_log!(
        "[Sync] Post-transfer ID updates end count={}",
        delta.id_changes.len()
    );
    identity_log.finish(crate::sync_logging::outcome(errors.len() > identity_errors_before, operation_manager.is_cancelled(&operation_id).await), delta.id_changes.len());
    let mut provenance_log = crate::sync_logging::Step::current("provenance_updates");
    let provenance_errors_before = errors.len();
    let provenance = if delta.provenance.len() == 0 {
        delta.provenance.iter().map(|cursor| (cursor, None))
    } else {
        match checkpoint.provenance_index().await {
            Ok(index) => delta.provenance.iter().map(|cursor| (cursor, Some(index))),
            Err(error) => Err(error),
        }
    };
    if !operation_manager.is_cancelled(&operation_id).await {
        match provenance {
            Ok((cursor, index)) => {
                for entry in cursor {
                    let (id, origin) = match entry {
                        Ok(origin) => origin,
                        Err(error) => {
                            errors.push(plan_read_error(error));
                            let _ = operation_manager.request_cancel(&operation_id).await;
                            break;
                        }
                    };
                    if operation_manager.is_cancelled(&operation_id).await {
                        break;
                    }
                    let Some(index) = &index else {
                        continue;
                    };
                    for position in index.positions(&id) {
                        if let Err(error) = checkpoint.stage_provenance(position, &id, origin).await
                        {
                            errors.push(SyncFileError {
                                jellyfin_id: String::new(),
                                filename: "manifest".into(),
                                error_message: format!("Provenance checkpoint failed: {error}"),
                            });
                            let _ = operation_manager.request_cancel(&operation_id).await;
                            break;
                        }
                    }
                    if operation_manager.is_cancelled(&operation_id).await {
                        break;
                    }
                }
            }
            Err(error) => {
                errors.push(plan_read_error(error));
                let _ = operation_manager.request_cancel(&operation_id).await;
            }
        }
    }

    provenance_log.finish(crate::sync_logging::outcome(errors.len() > provenance_errors_before, operation_manager.is_cancelled(&operation_id).await), delta.provenance.len());
    if !operation_manager.is_cancelled(&operation_id).await
        && let Some(mut snapshot) = device_manager.get_manifest_for_device(&operation_device_id).await
        && !snapshot.folder_artwork_records.is_empty()
    {
        let warnings = artwork::cleanup(&mut snapshot, &device_io, &operation_manager, &operation_id, checkpoint).await;
        for warning in warnings {
            crate::daemon_log!("{}", warning);
            let _ = warning_journal.record(&warning);
            sync_warnings.push(warning);
        }
    }
    crate::daemon_log!("[Sync] Post-transfer directory cleanup begin");
    let mut cleanup_log = crate::sync_logging::Step::current("directory_cleanup");
    if operation_manager.is_cancelled(&operation_id).await {
        cleanup_log.finish("cancelled", 0);
    } else {
        match cleanup_empty_music_dirs(device_io.as_ref(), &target.manifest).await {
            Ok(()) => cleanup_log.finish("success", 0),
            Err(e) => {
                cleanup_log.finish("failed", 0);
                eprintln!("[Sync] Warning: directory cleanup failed: {}", e);
            }
        }
    }
    crate::daemon_log!("[Sync] Post-transfer directory cleanup end");

    let mut playlists_log = crate::sync_logging::Step::current("playlists");
    let playlist_errors_before = errors.len();
    crate::daemon_log!(
        "[Sync] Post-transfer playlists begin count={}",
        delta.playlists.len()
    );
    if !on_ipod && !operation_manager.is_cancelled(&operation_id).await
        && let Some(mut manifest_snapshot) = device_manager
            .get_manifest_for_device(&operation_device_id)
            .await
    {
        if audiobook::needs_metadata_sync(&manifest_snapshot)
            && let Err(error) = audiobook::reconcile_playlists(&manifest_snapshot, device_io.as_ref(), device_path,
                is_mtp, &operation_manager, &operation_id, checkpoint).await
        {
            errors.push(SyncFileError {
                jellyfin_id: String::new(),
                filename: "book playlists".into(),
                error_message: format!("Book playlist reconciliation failed: {error:#}"),
            });
        }
        if (!delta.playlists.is_empty() || !manifest_snapshot.playlists.is_empty())
            && !operation_manager.is_cancelled(&operation_id).await
        {
            let paths: HashMap<String,String> = std::mem::take(&mut manifest_snapshot.synced_items).into_iter().map(|item|(item.jellyfin_id,item.local_path)).collect();
            // Those of an iPod are in its database and not in files. They stay known until they are gone from there.
            let (listed, files) = std::mem::take(&mut manifest_snapshot.playlists).into_iter()
                .partition(|playlist| apple_sync::recorded_playlist(&playlist.filename).is_some());
            manifest_snapshot.playlists = files;
            let warnings = match generate_plan_m3u_files(delta, device_path, &managed_path, &paths, &mut manifest_snapshot, Arc::clone(&device_io), Arc::clone(&warning_journal)).await {
                Ok(warnings) => warnings,
                Err(error) => {
                    errors.push(SyncFileError { jellyfin_id:String::new(), filename:"sync-plan-playlists".into(), error_message:error.to_string() });
                    let _ = operation_manager.request_cancel(&operation_id).await;
                    Vec::new()
                }
            };
            for warning in &warnings {
                eprintln!("{}", warning);
            }
            let mut updated_playlists: Vec<_> = listed;
            updated_playlists.extend(manifest_snapshot.playlists);
            if let Err(e) = checkpoint
                .stage(0, |m| {
                    m.playlists = updated_playlists;
                })
                .await
            {
                errors.push(SyncFileError {
                    jellyfin_id: String::new(),
                    filename: "playlists".into(),
                    error_message: format!("Failed to persist manifest after M3U update: {e}"),
                });
                let _ = operation_manager.request_cancel(&operation_id).await;
            }
        }
    }

    playlists_log.finish(crate::sync_logging::outcome(errors.len() > playlist_errors_before, operation_manager.is_cancelled(&operation_id).await), delta.playlists.len());
    let mut cleanup_log = crate::sync_logging::Step::current("device_finalization");
    let cleanup_errors_before = errors.len();
    crate::daemon_log!("[Sync] Post-transfer playlists end");
    crate::daemon_log!("[Sync] Post-transfer metadata end");
    let mut device_warnings = sync_warnings;
    for warning in device_io.take_warnings().await {
        if let Err(error) = warning_journal.record(&warning) {
            errors.push(SyncFileError {jellyfin_id:String::new(),filename:"sync-warnings".into(),error_message:error.to_string()});
            let _ = operation_manager.request_cancel(&operation_id).await;
        }
        device_warnings.push(warning);
    }
    if errors.is_empty() && !operation_manager.is_cancelled(&operation_id).await && target.manifest.rockbox.active() && let Some(session)=&mut rockbox {
        let result = async {
            let connected=device_manager.get_sync_target_for_device(&target.manifest.device_id).await.context("Rockbox device disconnected")?;
            anyhow::ensure!(connected.0==target.path && connected.3==target.observation && Arc::ptr_eq(&connected.2,&target.io),"Rockbox device connection changed");
            let mut warn = |warning: String| {
                warning_journal.record(&warning)?;
                crate::daemon_log!("{}", warning);
                if device_warnings.len() < 101 { device_warnings.push(warning); }
                Ok(())
            };
            let prepared = if connected.1.rockbox.enabled {
                Some(session.prepare_update(&connected.1, device_io.as_ref(), &operation_manager, &operation_id, &mut warn).await?)
            } else { None };
            let prepared = session.prepare_rating_backfills(prepared, &connected.1, device_manager.database(), &providers_by_server, &operation_manager, &operation_id, &mut warn).await?;
            if let Some(prepared) = prepared {
                publish_rockbox_update(prepared, target, &device_manager, &operation_manager, &operation_id).await?;
                session.confirm_rating_backfills(device_manager.database())?;
            }
            Ok::<_,anyhow::Error>(())
        }.await;
        if let Err(error)=result {
            errors.push(SyncFileError{jellyfin_id:String::new(),filename:"rockbox-database".into(),error_message:format!("{error:#}")});
        }
    }
    if let Some(session) = ipod {
        let finish = ipod::Finish { plan: delta, target, devices: &device_manager,
            operations: &operation_manager, operation: &operation_id, checkpoint,
            provider: provider.as_ref(), providers: &providers_by_server };
        match finish.run(session).await {
            Ok(warnings) => for warning in warnings {
                crate::daemon_log!("{}", warning);
                if let Err(error) = warning_journal.record(&warning) {
                    errors.push(SyncFileError { jellyfin_id: String::new(), filename: "sync-warnings".into(), error_message: error.to_string() });
                }
                device_warnings.push(warning);
            },
            Err(error) => errors.push(SyncFileError { jellyfin_id: String::new(), filename: "iTunesDB".into(), error_message: format!("{error:#}") }),
        }
    }
    if device_warnings.len() > 100 {
        device_warnings.truncate(100);
        device_warnings.push(format!("Complete warning details ({} entries) available through sync_get_warning_details",warning_journal.count.load(Ordering::Acquire)));
    }
    if let Err(e) = device_io.end_sync_job().await {
        errors.push(SyncFileError {
            jellyfin_id: String::new(),
            filename: "device-cleanup".into(),
            error_message: format!("Failed to end device sync job cleanly: {e}"),
        });
    }
    if let Err(error)=warning_journal.close_writer() {
        errors.push(SyncFileError {jellyfin_id:String::new(),filename:"sync-warnings".into(),error_message:error.to_string()});
        let _=operation_manager.request_cancel(&operation_id).await;
    }
    if !device_warnings.is_empty()
        && let Some(mut operation) = operation_manager.get_operation(&operation_id).await
    {
        operation.warnings.append(&mut device_warnings);
        operation_manager
            .update_operation(&operation_id, operation)
            .await;
    }

    cleanup_log.finish(crate::sync_logging::outcome(errors.len() > cleanup_errors_before, operation_manager.is_cancelled(&operation_id).await), 0);
    Ok((synced_count, errors))
    }.await;
    let failures = result.as_ref().map(|(_, errors)| errors.len()).unwrap_or(1);
    let outcome = crate::sync_logging::outcome(failures > 0, manager_for_log.is_cancelled(&operation_for_log).await);
    setup_log.finish(outcome, 0);
    transfer_log.finish(outcome, 0);
    deletion_log.finish(outcome, 0);
    result

}

async fn publish_rockbox_update(
    prepared: crate::rockbox::PreparedUpdate,
    target: &SyncTarget,
    devices: &crate::device::DeviceManager,
    operations: &SyncOperationManager,
    operation: &str,
) -> Result<()> {
    let connected = devices.get_sync_target_for_device(&target.manifest.device_id).await.context("Rockbox device disconnected before publication")?;
    anyhow::ensure!(connected.0 == target.path && connected.3 == target.observation && Arc::ptr_eq(&connected.2, &target.io), "Rockbox device connection changed before publication");
    anyhow::ensure!(!operations.is_cancelled(operation).await, "Rockbox publication cancelled");
    prepared.publish().await
}

async fn wait_for_protection_admission(
    observer: Option<&protection::Observer>,
    producer_server_id: Option<&str>,
    sync_server_ids: &std::collections::HashSet<String>,
    operation_manager: &SyncOperationManager,
    operation_id: &str,
) -> bool {
    let decision = protection_decision(observer, producer_server_id, sync_server_ids);
    if decision.delay_ms == 0 {
        return true;
    }
    crate::daemon_log!(
        "[Sync] Playback protection v{}: reason={} evidence={} delay_ms={} server={}",
        protection::POLICY_VERSION,
        decision.reason.code(),
        observer
            .and_then(protection::Observer::snapshot)
            .map_or("noActivePlayback", |snapshot| snapshot
                .evidence_reason
                .code()),
        decision.delay_ms,
        producer_server_id.unwrap_or("unattributed")
    );
    let completed = tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(decision.delay_ms)) => true,
        _ = wait_for_operation_cancellation(operation_manager, operation_id) => false,
    };
    if completed {
        let post_delay = protection_decision(observer, producer_server_id, sync_server_ids);
        crate::daemon_log!(
            "[Sync] Playback protection v{} post-delay recheck: reason={} next_delay_ms={} server={}",
            protection::POLICY_VERSION,
            post_delay.reason.code(),
            post_delay.delay_ms,
            producer_server_id.unwrap_or("unattributed")
        );
    }
    completed
}

fn protection_decision(
    observer: Option<&protection::Observer>,
    producer_server_id: Option<&str>,
    sync_server_ids: &std::collections::HashSet<String>,
) -> protection::Decision {
    let mut snapshot = observer.and_then(protection::Observer::snapshot);
    if let Some(snapshot) = snapshot.as_mut()
        && snapshot
            .server_id
            .as_ref()
            .is_some_and(|source| !sync_server_ids.contains(source))
        && matches!(
            snapshot.evidence_reason,
            protection::EvidenceReason::CompressedDepletion
                | protection::EvidenceReason::PcmDepletion
                | protection::EvidenceReason::BufferDepletion
        )
    {
        snapshot.server_id = None;
    }
    protection::decide(
        snapshot.as_ref(),
        producer_server_id,
        crate::playback::adaptation::monotonic_ms(),
    )
}

fn provider_sync_staging_prefix(operation_id: &str) -> String {
    format!(
        "hifimule-provider-sync-{}-",
        provider_sync_staging_path_component(operation_id)
    )
}

fn provider_sync_staging_path_component(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.chars().count() <= MAX_PROVIDER_STAGING_COMPONENT_CHARS {
        return sanitized;
    }

    let hash = blake3::hash(value.as_bytes()).to_hex().to_string();
    let keep = MAX_PROVIDER_STAGING_COMPONENT_CHARS - 17;
    let prefix: String = sanitized.chars().take(keep).collect();
    format!("{prefix}-{}", &hash[..16])
}

async fn stream_to_staging_file<S>(
    mut stream: S,
    total_size: u64,
    file_limit: u64,
    on_progress: ProgressCallback,
    path: &Path,
    operation_manager: &SyncOperationManager,
    operation_id: &str,
    byte_permit: &mut StagedBytePermit,
) -> Result<u64>
where
    S: futures::Stream<Item = std::result::Result<bytes::Bytes, reqwest::Error>> + Unpin,
{
    if total_size > file_limit {
        return Err(anyhow::anyhow!(
            "File too large to stage ({} bytes > {} byte limit)",
            total_size,
            file_limit
        ));
    }
    let mut file = tokio::fs::File::create(path)
        .await
        .with_context(|| format!("Failed to create staging file {}", path.display()))?;
    let mut bytes_written = 0u64;
    while let Some(chunk_result) = tokio::select! {
        chunk = stream.next() => chunk,
        _ = wait_for_operation_cancellation(operation_manager, operation_id) => {
            return Err(anyhow::anyhow!("Cancelled while staging stream"));
        }
    } {
        let chunk = chunk_result.context("Failed to read chunk from stream")?;
        let chunk_len = chunk.len() as u64;
        if bytes_written.saturating_add(chunk_len) > file_limit {
            return Err(anyhow::anyhow!(
                "File stream exceeded {} byte staging limit",
                file_limit
            ));
        }
        byte_permit
            .reserve_to(
                bytes_written.saturating_add(chunk_len),
                operation_manager,
                operation_id,
            )
            .await?;
        file.write_all(&chunk)
            .await
            .with_context(|| format!("Failed to write staging file {}", path.display()))?;
        bytes_written += chunk_len;
        on_progress(bytes_written, total_size);
    }
    file.flush()
        .await
        .with_context(|| format!("Failed to flush staging file {}", path.display()))?;
    Ok(bytes_written)
}

/// Extracts the filename stem from a relative path for use as an EXTINF display label.
///
/// Example: `"Music/Artist/Album/01 - Track Name.flac"` → `"01 - Track Name"`
fn extract_display_name(rel_path: &str) -> &str {
    let path = std::path::Path::new(rel_path);
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path)
}

async fn device_file_exists(device_io: &dyn crate::device_io::DeviceIO, rel_path: &str) -> bool {
    device_io.file_exists(rel_path).await
}

/// Promotes "unchanged" manifest items that are missing on the device into `delta.adds`.
///
/// Called after `calculate_delta` so the UI preview correctly reflects files that were
/// manually deleted from the device. Does NOT run during auto-sync (UI-preview concern only).
pub async fn augment_delta_with_existence_check(
    delta: &mut SyncDelta,
    desired_items: &[DesiredItem],
    manifest: &crate::device::DeviceManifest,
    device_io: &dyn crate::device_io::DeviceIO,
) -> anyhow::Result<()> {


    let mut lifecycle = crate::sync_logging::Step::current("existence_check");
    let result = async {
    let already_in_delta: HashSet<String> = delta
        .adds
        .iter()
        .map(|a| a.jellyfin_id.clone())
        .chain(delta.deletes.iter().map(|d| d.jellyfin_id.clone()))
        .chain(delta.id_changes.iter().map(|c| c.new_jellyfin_id.clone()))
        .collect();

    let desired_by_id: std::collections::HashMap<&str, &DesiredItem> = desired_items
        .iter()
        .map(|d| (d.jellyfin_id.as_str(), d))
        .collect();

    let mut to_add: Vec<SyncAddItem> = Vec::new();
    for item in &manifest.synced_items {
        if already_in_delta.contains(&item.jellyfin_id) {
            continue;
        }
        let Some(desired) = desired_by_id.get(item.jellyfin_id.as_str()).copied() else {
            continue;
        };
        if !audiobook::resident_exists(manifest, &item.local_path, device_io).await? {
            to_add.push(annotate_add(add_from_desired(desired), "device-file-missing"));
        }
    }
    let recovered = to_add.len();
    for change in &delta.id_changes {
        if delta.adds.iter().any(|add| add.jellyfin_id == change.new_jellyfin_id) { continue; }
        if !audiobook::resident_exists(manifest, &change.old_local_path, device_io).await?
            && let Some(desired) = desired_by_id.get(change.new_jellyfin_id.as_str()) {
            // Keep old/new linkage so replacement cleanup stays safe, just as
            // Force Sync does for an ID reassignment with a new audio output.
            to_add.push(annotate_add(add_from_desired(desired), "device-file-missing"));
        }
    }
    delta.adds.extend(to_add);
    delta.unchanged = delta.unchanged.saturating_sub(recovered);
    Ok(())
    }.await;
    lifecycle.finish(if result.is_err() { "failed" } else { "success" }, 0);

    result

}

/// Generates, regenerates, or cleans up .m3u files for playlists in the sync basket.
///
/// Called once per sync run, after all file transfers complete.
/// Uses Write-Temp-Rename (atomic write) for all .m3u writes.
///
/// `device_path` is the device root (local_path in SyncedItem is relative to this).
/// `managed_path` is the music folder (e.g. `device_path/Music`).
/// Playlist files are written to manifest.playlist_path, falling back to managed_path.
async fn generate_plan_m3u_files(
    plan: &crate::sync_plan::SyncPlan,
    device_path: &Path,
    managed_path: &Path,
    paths: &HashMap<String,String>,
    manifest: &mut DeviceManifest,
    device_io: Arc<dyn crate::device_io::DeviceIO>,
    journal: Arc<SyncWarningJournal>,
) -> Result<Vec<String>> {
    use std::io::Write;
    let managed_subfolder = managed_path.strip_prefix(device_path).map(|p|p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    let raw = manifest.resolved_playlist_path().map(normalized_device_folder).unwrap_or_else(||normalized_device_folder(&managed_subfolder));
    let mut warnings = SyncWarnings::new(journal);
    let playlist_subfolder = match validate_device_relative_folder(&raw) {
        Ok(path) => path,
        Err(error) => { warnings.push(format!("[M3U] Invalid playlist folder: {error}")); return warnings.checked_finish(); },
    };
    if let Err(error) = device_io.ensure_dir(&playlist_subfolder).await { warnings.push(format!("[M3U] Failed to create playlist folder {playlist_subfolder}: {error}")); return warnings.checked_finish(); }
    let active_ids: HashSet<String> = plan.playlists.iter()?.map(|p|p.map(|p|p.jellyfin_id)).collect::<Result<_>>()?;
    let to_remove: Vec<_> = manifest.playlists.iter().filter(|p|!active_ids.contains(&p.jellyfin_id)).cloned().collect();
    for entry in to_remove {
        let rel = playlist_manifest_rel_path(&entry.filename,&playlist_subfolder);
        match device_io.delete_file(&rel).await {
            Ok(()) => {},
            Err(error) if is_missing_delete_error(&error) => {},
            Err(error) => { warnings.push(format!("[M3U] Failed to delete {rel}: {error}")); continue; },
        }
        manifest.playlists.retain(|p|p.jellyfin_id != entry.jellyfin_id);
    }
    let mut filenames = HashSet::new();
    for (ordinal,playlist) in plan.playlists.iter()?.enumerate() {
        let playlist = playlist?;
        let name = sanitize_path_component(&playlist.name);
        let base = if name.is_empty() { playlist.jellyfin_id[..playlist.jellyfin_id.len().min(32)].to_string() } else {name};
        let candidate = truncate_filename(&base,"m3u",255);
        let filename = if filenames.contains(&candidate) {
            let tag = &playlist.jellyfin_id[..8.min(playlist.jellyfin_id.len())];
            let value = truncate_filename(&format!("{base} ({tag})"),"m3u",255);
            warnings.push(format!("[M3U] Filename collision for '{}', using '{}'",playlist.name,value));
            value
        } else { candidate };
        filenames.insert(filename.clone());
        let mut track_ids = Vec::new();
        for track in plan.playlist_tracks(ordinal)? {
            let track = track?;
            let Some(_path) = paths.get(&track.jellyfin_id) else {
                let warning = format!("[M3U] Track {} not in manifest — omitted from {}",track.jellyfin_id,filename);
                warnings.push(warning);
                continue;
            };
            track_ids.push(track.jellyfin_id);
        }
        if track_ids.is_empty() { warnings.push(format!("[M3U] No tracks resolved for playlist {} — skipping write",playlist.name)); continue; }
        let rel = prefixed_device_path(&playlist_subfolder,&filename);
        let previous = manifest.playlists.iter().find(|p|p.jellyfin_id == playlist.jellyfin_id);
        let old_filename = previous.map(|p|p.filename.clone());
        let needs_write = previous.is_none_or(|p|manifest.needs_transcoding_profile_rewrite() || playlist_manifest_rel_path(&p.filename,&playlist_subfolder) != rel || p.track_ids != track_ids);
        if !needs_write && device_file_exists(device_io.as_ref(),&rel).await {continue;}
        let staged = tempfile::Builder::new().prefix("hifimule-playlist-").tempfile()?;
        let mut writer = std::io::BufWriter::new(staged.as_file());
        writeln!(writer,"#EXTM3U")?;
        // The first bounded pass records warnings and compact identity evidence. Render
        // only changed/missing playlists in a second pass, without duplicating warnings.
        for track in plan.playlist_tracks(ordinal)? {
            let track=track?;
            let Some(path)=paths.get(&track.jellyfin_id) else {continue;};
            let label = match track.artist { Some(artist) => format!("{} - {}",artist,extract_display_name(path)), None => extract_display_name(path).to_string() };
            writeln!(writer,"#EXTINF:{},{}",track.run_time_seconds,label)?;
            writeln!(writer,"{}",relative_device_path_from_folder(&playlist_subfolder,path))?;
        }
        writer.flush()?;
        drop(writer);
        match device_io.write_with_verify_from_path(&rel,staged.path()).await {
            Ok(_) => {
                if let Some(old) = old_filename.filter(|old|*old != filename) {
                    let old_rel = playlist_manifest_rel_path(&old,&playlist_subfolder);
                    if old_rel != rel && let Err(error) = device_io.delete_file(&old_rel).await && !is_missing_delete_error(&error) { warnings.push(format!("[M3U] Failed to delete old file {old_rel}: {error}")); }
                }
                manifest.playlists.retain(|p|p.jellyfin_id != playlist.jellyfin_id);
                manifest.playlists.push(crate::device::PlaylistManifestEntry { jellyfin_id:playlist.jellyfin_id, filename, track_count:track_ids.len() as u32,track_ids,last_modified:now_iso8601() });
            },
            Err(error) => warnings.push(format!("[M3U] Failed to write {filename}: {error}")),
        }
    }
    warnings.checked_finish()
}

#[cfg(test)]
async fn generate_m3u_files(
    playlist_items: &[PlaylistSyncItem],
    device_path: &Path,
    managed_path: &Path,
    all_synced_items: &[crate::device::SyncedItem],
    manifest: &mut crate::device::DeviceManifest,
    device_io: Arc<dyn crate::device_io::DeviceIO>,
) -> Vec<String> {
    let mut delta = calculate_delta(&[], &DeviceManifest::default());
    delta.playlists = playlist_items.to_vec();
    let plan = crate::sync_plan::SyncPlan::from_delta(delta, manifest).unwrap();
    let paths = all_synced_items.iter().map(|item| (item.jellyfin_id.clone(), item.local_path.clone())).collect();
    let journal = SyncOperationManager::new().warning_journal("playlist-test").unwrap();
    generate_plan_m3u_files(&plan, device_path, managed_path, &paths, manifest, device_io, journal).await.unwrap()
}

/// Calculates the delta between desired items (from basket) and the current manifest.
///
/// Performs server ID change detection: if an item in adds matches a delete by
/// (name, album, artist) metadata, it's treated as an ID reassignment rather than
/// a separate add+delete.
pub fn calculate_delta(desired_items: &[DesiredItem], manifest: &DeviceManifest) -> SyncDelta {

    let mut lifecycle = crate::sync_logging::Step::current("delta_calculation");
    let result = (|| {
    let profile_dirty = manifest.needs_transcoding_profile_rewrite();
    // Pre-index desired items for O(1) lookup — avoids O(N×M) scans in both passes below.
    let desired_by_id: std::collections::HashMap<&str, &DesiredItem> = desired_items
        .iter()
        .map(|d| (d.jellyfin_id.as_str(), d))
        .collect();
    let current_ids: HashSet<&str> = manifest
        .synced_items
        .iter()
        .filter(|i| {
            let desired = desired_by_id.get(i.jellyfin_id.as_str()).copied();
            if desired.is_some_and(|item| item.media_role != i.media_role) {
                return false;
            }
            let outside_music_folder =
                !manifest.is_in_place(&i.local_path, i.media_role);
            if outside_music_folder {
                return false;
            }
            if profile_dirty && desired.is_some() {
                return false;
            }
            // Quality-upgrade check: re-sync when server reports higher bitrate than recorded,
            // or when the manifest entry has no bitrate recorded (old manifest, populate on next sync).
            if let Some(desired) = desired
                && bitrate_stale_reason(desired.original_bitrate, i.original_bitrate).is_some()
            {
                return false;
            }
            true
        })
        .map(|i| i.jellyfin_id.as_str())
        .collect();

    let desired_ids: HashSet<&str> = desired_items
        .iter()
        .map(|i| i.jellyfin_id.as_str())
        .collect();

    // Initial adds: desired items not in current manifest
    let adds: Vec<SyncAddItem> = desired_items
        .iter()
        .filter(|i| !current_ids.contains(i.jellyfin_id.as_str()))
        .map(|i| {
            let reason_code = manifest
                .synced_items
                .iter()
                .find(|item| item.jellyfin_id == i.jellyfin_id)
                .and_then(|item| {
                    if profile_dirty {
                        return Some("transcoding-profile-change");
                    }
                    if item.media_role != i.media_role {
                        return Some("media-role-change");
                    }
                    if !manifest.is_in_place(&item.local_path, i.media_role) {
                        return Some("music-folder-change");
                    }
                    bitrate_stale_reason(i.original_bitrate, item.original_bitrate)
                })
                .unwrap_or("new-selection");
            annotate_add(
                SyncAddItem { artwork: i.artwork.clone(),source_audio: i.source_audio, disc_number: i.disc_number,
                    album_artist: i.album_artist.clone(),
                    duration_seconds: i.duration_seconds,
                    media_role: i.media_role,
                    jellyfin_id: i.jellyfin_id.clone(),
                    name: i.name.clone(),
                    album: i.album.clone(),
                    artist: i.artist.clone(),
                    size_bytes: i.size_bytes,
                    etag: i.etag.clone(),
                    provider_album_id: i.provider_album_id.clone(),
                    provider_content_type: i.provider_content_type.clone(),
                    provider_suffix: i.provider_suffix.clone(),
                    original_bitrate: i.original_bitrate,
                    track_number: i.track_number,
                    reason_code: None,
                    reason: None,
                    server_id: i.server_id.clone(),
                    // Story 13.1: tier is patched onto delta.adds post-calculation (patch_delta_tiers)
                    // from the auto-fill results, since DesiredItem does not carry it.
                    tier: None,
                    is_auto_fill: false,
                    // Story 13.5 #20: patched post-calculation (patch_delta_bitrate_overrides) from the
                    // auto-fill results, since DesiredItem does not carry it.
                    max_bitrate_override_kbps: None,
                },
                reason_code,
            )
        })
        .collect();

    // Initial deletes: manifest items not in desired set
    // AND build the metadata map in the same pass
    let mut deletes: Vec<SyncDeleteItem> = Vec::new();
    let mut delete_by_metadata: HashMap<(String, Option<String>, Option<String>), Vec<usize>> =
        HashMap::new();
    let mut relocation_delete_indices: HashSet<usize> = HashSet::new();
    let synced_by_id: HashMap<&str, &SyncedItem> = manifest
        .synced_items
        .iter()
        .map(|i| (i.jellyfin_id.as_str(), i))
        .collect();
    // Index original_name by jellyfin_id for ID-change preservation (AC #4 requirement)
    let original_name_by_id: HashMap<&str, Option<&str>> = manifest
        .synced_items
        .iter()
        .map(|i| (i.jellyfin_id.as_str(), i.original_name.as_deref()))
        .collect();

    for item in &manifest.synced_items {
        let stale_for_profile = profile_dirty && desired_ids.contains(item.jellyfin_id.as_str());
        let stale_for_relocation =
            !manifest.is_in_place(&item.local_path, item.media_role);
        let stale_for_role = desired_by_id
            .get(item.jellyfin_id.as_str())
            .is_some_and(|desired| desired.media_role != item.media_role);
        let stale_for_quality = desired_by_id
            .get(item.jellyfin_id.as_str())
            .copied()
            .and_then(|desired| {
                bitrate_stale_reason(desired.original_bitrate, item.original_bitrate)
            })
            .is_some();
        let reason_code = if stale_for_profile {
            "transcoding-profile-change"
        } else if stale_for_role {
            "media-role-change"
        } else if stale_for_relocation {
            "music-folder-change"
        } else {
            desired_by_id
                .get(item.jellyfin_id.as_str())
                .copied()
                .and_then(|desired| {
                    bitrate_stale_reason(desired.original_bitrate, item.original_bitrate)
                })
                .unwrap_or("removed-selection")
        };
        if stale_for_profile
            || stale_for_relocation
            || stale_for_quality
            || stale_for_role
            || !desired_ids.contains(item.jellyfin_id.as_str())
        {
            let idx = deletes.len();
            deletes.push(annotate_delete(
                SyncDeleteItem {
                    jellyfin_id: item.jellyfin_id.clone(),
                    local_path: item.local_path.clone(),
                    name: item.name.clone(),
                    reason_code: None,
                    reason: None,
                },
                reason_code,
            ));
            if stale_for_relocation {
                relocation_delete_indices.insert(idx);
            }

            let key = (
                item.name.to_lowercase(),
                item.album.as_ref().map(|a| a.to_lowercase()),
                item.artist.as_ref().map(|a| a.to_lowercase()),
            );
            delete_by_metadata.entry(key).or_default().push(idx);
        }
    }

    // Find adds that match a delete by metadata (ID change detection)
    let mut matched_add_indices: HashSet<usize> = HashSet::new();
    let mut matched_delete_indices: HashSet<usize> = HashSet::new();
    let mut id_changes: Vec<SyncIdChangeItem> = Vec::new();

    for (add_idx, add) in adds.iter().enumerate() {
        let key = (
            add.name.to_lowercase(),
            add.album.as_ref().map(|a| a.to_lowercase()),
            add.artist.as_ref().map(|a| a.to_lowercase()),
        );

        if !profile_dirty && let Some(del_indices) = delete_by_metadata.get(&key) {
            // Find the first unmatched delete for this metadata
            if let Some(&del_idx) = del_indices.iter().find(|&&idx| {
                if matched_delete_indices.contains(&idx) || relocation_delete_indices.contains(&idx)
                {
                    return false;
                }
                let del = &deletes[idx];
                synced_by_id
                    .get(del.jellyfin_id.as_str())
                    .map(|old| id_change_candidate_matches(add, old))
                    .unwrap_or(true)
            }) {
                matched_add_indices.insert(add_idx);
                matched_delete_indices.insert(del_idx);

                let del = &deletes[del_idx];
                if del.jellyfin_id == add.jellyfin_id {
                    matched_add_indices.remove(&add_idx);
                    matched_delete_indices.remove(&del_idx);
                    continue;
                }
                // Preserve original_name from the old manifest entry (AC #4: must not lose mapping)
                let preserved_original_name = original_name_by_id
                    .get(del.jellyfin_id.as_str())
                    .and_then(|&v| v)
                    .map(|s| s.to_string());
                id_changes.push(annotate_id_change(
                    SyncIdChangeItem {
                        is_auto_fill: None,
                        media_role: add.media_role,
                        old_jellyfin_id: del.jellyfin_id.clone(),
                        new_jellyfin_id: add.jellyfin_id.clone(),
                        old_local_path: del.local_path.clone(),
                        name: add.name.clone(),
                        album: add.album.clone(),
                        artist: add.artist.clone(),
                        size_bytes: synced_by_id
                            .get(del.jellyfin_id.as_str())
                            .map(|item| item.size_bytes)
                            .unwrap_or(add.size_bytes),
                        etag: add.etag.clone(),
                        provider_album_id: add.provider_album_id.clone(),
                        provider_content_type: add.provider_content_type.clone(),
                        provider_suffix: add.provider_suffix.clone(),
                        original_name: preserved_original_name,
                        reason_code: None,
                        reason: None,
                        source_server_id: add.server_id.clone(),
                    },
                    "server-id-change",
                ));
            }
        }
    }

    let unchanged: usize = desired_items
        .iter()
        .filter(|i| current_ids.contains(i.jellyfin_id.as_str()))
        .count();

    // Remove matched pairs — these are ID reassignments, not real adds/deletes
    let deletes: Vec<SyncDeleteItem> = deletes
        .into_iter()
        .enumerate()
        .filter(|(idx, _)| !matched_delete_indices.contains(idx))
        .map(|(_, d)| d)
        .collect();

    let adds: Vec<SyncAddItem> = adds
        .into_iter()
        .enumerate()
        .filter(|(idx, _)| !matched_add_indices.contains(idx))
        .map(|(_, a)| a)
        .collect();

    SyncDelta {
        provenance_updates: std::collections::HashMap::new(),
        blocked: vec![],
        adds,
        deletes,
        id_changes,
        unchanged,
        playlists: vec![],
        pity_fired_servers: vec![],
    }
    })();
    lifecycle.finish("success", result.adds.len() + result.deletes.len() + result.id_changes.len());
    result

}

#[cfg(test)]
pub(crate) mod tests {
    #[tokio::test]
    async fn album_artist_groups_provider_music_and_survives_plan_serialization() {
        use crate::providers::{CredentialKind, MediaProvider, ProviderCredentials};
        let mut server = mockito::Server::new_async().await;
        let response = serde_json::json!({"subsonic-response":{
            "status":"ok", "version":"1.16.1", "openSubsonic":true,
            "album":{"id":"album", "name":"Album", "song":[
                {"id":"solo", "title":"Solo", "album":"Album", "artist":"Main", "displayAlbumArtist":"Main", "discNumber":1,"track":1},
                {"id":"guest", "title":"Duet", "album":"Album", "artist":"Main feat. Guest", "albumArtists":[{"id":"main", "name":"Main"}], "discNumber":2,"track":1}
            ]}
        }});
        let mock = server
            .mock("GET", "/rest/getAlbum.view")
            .match_query(mockito::Matcher::UrlEncoded("id".into(), "album".into()))
            .with_body(response.to_string())
            .expect(1)
            .create_async()
            .await;
        let provider = crate::providers::subsonic::SubsonicProvider::from_stored_config(
            ProviderCredentials {
                server_url: server.url(),
                credential: CredentialKind::Password {
                    username: "user".into(),
                    password: "password".into(),
                },
            },
            true,
            None,
        )
        .unwrap();
        let navidrome = provider.get_album("album").await.unwrap().tracks;
        let jellyfin = [
            ("solo", "Solo", "Main"),
            ("guest", "Duet", "Main feat. Guest"),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (id, title, performer))| {
            crate::providers::jellyfin::song_from_item(
                serde_json::from_value(serde_json::json!({
                    "Id":id, "Name":title, "Type":"Audio", "Album":"Album",
                    "AlbumArtist":"Main", "Artists":[performer],
                    "ParentIndexNumber":index + 1,"IndexNumber":1
                }))
                .unwrap(),
            )
        })
        .collect::<Vec<_>>();
        for songs in [jellyfin, navidrome] {
            let desired = songs
                .iter()
                .map(crate::rpc::provider_song_to_desired_item)
                .collect::<Vec<_>>();
            let input = crate::auto_fill::pipeline::PipelineInput::default().with_pool(
                crate::auto_fill::pipeline::SourceKind::Library,
                None,
                songs
                    .into_iter()
                    .map(|mut song| {
                        song.size_bytes = Some(1000);
                        crate::auto_fill::pipeline::Candidate::new(song)
                    })
                    .collect(),
            );
            let pipeline = crate::auto_fill::pipeline::AutoFillPipeline {
                sources: vec![crate::auto_fill::pipeline::SourceEntry::new(
                    crate::auto_fill::pipeline::SourceKind::Library,
                )],
                ..Default::default()
            };
            let automatic = crate::auto_fill::pipeline::run_pipeline(&input, &pipeline)
                .into_iter()
                .map(|fill| {
                    crate::rpc::auto_fill_to_desired_item(
                        fill,
                        None,
                        crate::device::MediaRole::Music,
                        None,
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(automatic.len(), 2);
            for selection in [&desired, &automatic] {
                let adds = calculate_delta(selection, &empty_manifest()).adds;
                assert_eq!(adds.len(), 2);
                for add in adds {
                    assert_eq!(add.disc_number, Some(if add.jellyfin_id == "solo" { 1 } else { 2 }));
                    let expected = if add.jellyfin_id == "solo" { "1-01 Solo.mp3" } else { "2-01 Duet.mp3" };
                    assert_eq!(construct_desired_file_path(Path::new("Music"), &add, None).unwrap().path.file_name().unwrap(), expected);
                    assert_eq!(
                        construct_desired_file_path(Path::new("Music"), &add, None)
                            .unwrap()
                            .path
                            .parent(),
                        Some(Path::new("Music/Main/Album"))
                    );
                }
            }
            assert_eq!(desired[1].artist.as_deref(), Some("Main feat. Guest"));
            let delta = calculate_delta(&desired, &empty_manifest());
            assert_eq!(delta.adds.len(), 2);
            let saved = serde_json::to_value(&delta).unwrap();
            let restored: SyncDelta = serde_json::from_value(saved).unwrap();
            for item in &restored.adds {
                assert_eq!(item.album_artist.as_deref(), Some("Main"));
                assert_eq!(item.disc_number, Some(if item.jellyfin_id == "solo" { 1 } else { 2 }));
                let path = construct_desired_file_path(Path::new("Music"), item, None)
                    .unwrap()
                    .path;
                assert_eq!(path.parent(), Some(Path::new("Music/Main/Album")));
            }
            assert_eq!(restored.adds[1].artist.as_deref(), Some("Main feat. Guest"));
            let mut legacy = serde_json::to_value(&restored.adds[1]).unwrap();
            legacy.as_object_mut().unwrap().remove("albumArtist");
            let legacy: SyncAddItem = serde_json::from_value(legacy).unwrap();
            assert_eq!(legacy.album_artist, None);
            assert_eq!(
                construct_desired_file_path(Path::new("Music"), &legacy, None)
                    .unwrap()
                    .path
                    .parent(),
                Some(Path::new("Music/Main feat. Guest/Album"))
            );
        }
        mock.assert_async().await;
    }

    #[test]
    fn album_artist_paths_handle_compilations_blanks_sanitization_and_media_roles() {
        let mut item = make_test_item(
            "Track",
            Some("Performer"),
            Some("Album"),
            Some(1),
            Some("flac"),
        );
        for (album_artist, expected) in [
            (Some("Various Artists"), "Various Artists"),
            (Some("Main/Artist"), "Main_Artist"),
            (Some(" "), "Performer"),
            (None, "Performer"),
        ] {
            item.album_artist = album_artist.map(str::to_owned);
            assert_eq!(
                construct_desired_file_path(Path::new("Music"), &item, None)
                    .unwrap()
                    .path,
                Path::new("Music")
                    .join(expected)
                    .join("Album/1-01 Track.flac")
            );
        }
        item.album_artist = Some("Main".into());
        item.media_role = crate::device::MediaRole::Audiobook;
        assert_eq!(
            construct_desired_file_path(Path::new("Books"), &item, None)
                .unwrap()
                .path,
            Path::new("Books/Performer/Album/01 - Track.flac")
        );
        item.media_role = crate::device::MediaRole::Podcast;
        assert_eq!(
            construct_desired_file_path(Path::new("Podcasts"), &item, None)
                .unwrap()
                .path,
            Path::new("Podcasts/Album/00000001 - Track.flac")
        );
        item.media_role = crate::device::MediaRole::Music;
        item.album_artist = Some(" ".into());
        item.artist = Some(" ".into());
        assert_eq!(
            construct_desired_file_path(Path::new("Music"), &item, None)
                .unwrap()
                .path
                .parent(),
            Some(Path::new("Music/Unknown Artist/Album"))
        );
    }

    #[test]
    fn new_album_artist_keeps_existing_performer_directory() {
        let mut desired = make_desired("guest", "Duet", Some("Album"), Some("Main feat. Guest"));
        desired.album_artist = Some("Main".into());
        let mut manifest = empty_manifest();
        manifest.synced_items = serde_json::from_value(serde_json::json!([{
            "providerItemId":"guest", "name":"Duet", "album":"Album", "artist":"Main feat. Guest",
            "localPath":"Music/Main feat. Guest/Album/00 - Duet.mp3", "sizeBytes":10_000_000,
            "etag":"test-etag", "syncedAt":"before"
        }]))
        .unwrap();
        let delta = calculate_delta(&[desired], &manifest);
        assert_eq!(delta.unchanged, 1);
        assert!(delta.adds.is_empty());
        assert!(delta.deletes.is_empty());
        assert!(delta.id_changes.is_empty());
        assert_eq!(
            manifest.synced_items[0].local_path,
            "Music/Main feat. Guest/Album/00 - Duet.mp3"
        );
    }

    #[tokio::test]
    async fn targeted_admission_never_publishes_without_identity_or_cancellation() {
        let manager = std::sync::Arc::new(super::SyncOperationManager::new());
        let tokens = manager.cancel_tokens.write().await;
        let task = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .create_operation_for_device("atomic-target".into(), 1, "device-a".into())
                    .await
            })
        };
        // Admission holds the operations lock until the cancellation token exists.
        tokio::task::yield_now().await;
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(20),
                manager.get_all_operations()
            )
            .await
            .is_err()
        );
        drop(tokens);
        task.await.unwrap();
        let operation = manager.get_operation("atomic-target").await.unwrap();
        assert_eq!(operation.device_id.as_deref(), Some("device-a"));
        assert!(manager.request_cancel("atomic-target").await);
        assert!(manager.is_cancelled("atomic-target").await);
    }

    pub(super) async fn execute_test_provider_sync(
        delta: &SyncDelta,
        path: &Path,
        source: ProviderSyncSource,
        operations: Arc<SyncOperationManager>,
        operation_id: String,
        devices: Arc<crate::device::DeviceManager>,
        io: Arc<dyn crate::device_io::DeviceIO>,
    ) -> Result<(Vec<crate::device::SyncedItem>, Vec<SyncFileError>)> {
        devices.set_test_sync_io(path, Arc::clone(&io)).await;
        let target = SyncTarget {
            path: path.to_path_buf(),
            manifest: devices.get_current_device().await.unwrap(),
            observation: devices.get_selected_sync_target().await.unwrap().3,
            io,
        };
        execute_provider_sync(delta, &target, source, operations, operation_id, devices).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_test_provider_sync_with_protection(
        delta: &SyncDelta,
        path: &Path,
        source: ProviderSyncSource,
        operations: Arc<SyncOperationManager>,
        operation_id: String,
        devices: Arc<crate::device::DeviceManager>,
        io: Arc<dyn crate::device_io::DeviceIO>,
        observer: protection::Observer,
    ) -> Result<(Vec<crate::device::SyncedItem>, Vec<SyncFileError>)> {
        devices.set_test_sync_io(path, Arc::clone(&io)).await;
        let target = SyncTarget {
            path: path.to_path_buf(),
            manifest: devices.get_current_device().await.unwrap(),
            observation: devices.get_selected_sync_target().await.unwrap().3,
            io,
        };
        execute_provider_sync_with_protection(
            delta,
            &target,
            source,
            operations,
            operation_id,
            devices,
            Some(observer),
        )
        .await
    }

    include!("sync_memory_benchmark.rs");

    #[tokio::test]
    async fn reviewed_playlist_early_warning_cannot_hide_journal_storage_failure() {
        for invalid_folder in [true,false] {
            let dir=tempfile::tempdir().unwrap();
            let mut manifest=empty_manifest();
            if invalid_folder {manifest.playlist_path=Some("../escape".into());} else {std::fs::write(dir.path().join("Music"),b"not a folder").unwrap();}
            let plan=crate::sync_plan::SyncPlan::from_delta(calculate_delta(&[],&Default::default()),&manifest).unwrap();
            let journal=SyncOperationManager::new().warning_journal("storage-failure").unwrap();
            let tempfile=tempfile::NamedTempFile::new().unwrap();
            let (file,path)=tempfile.into_parts();
            drop(file);
            let readonly=std::fs::File::open(&path).unwrap();
            *journal.state.lock().unwrap()=WarningJournalState {writer:Some(readonly),path:Some(path),closed:false};
            let result=generate_plan_m3u_files(&plan,dir.path(),&dir.path().join("Music"),&HashMap::new(),&mut manifest,Arc::new(crate::device_io::MscBackend::new(dir.path().into())),journal).await;
            assert!(result.is_err(),"Warning persistence failed, so finalization must fail too");
        }
    }

    #[test]
    fn reviewed_zero_warning_journal_does_not_create_a_spool_file() {
        let journal=SyncOperationManager::new().warning_journal("no-warning").unwrap();
        assert!(journal.state.lock().unwrap().path.is_none());
    }

    #[tokio::test]
    async fn reviewed_warning_append_handle_closes_at_execution_end_and_shutdown_removes_evidence()
    {
        let dir = tempfile::tempdir().unwrap();
        let (devices, io) = setup_provider_sync_device(dir.path()).await;
        let target = SyncTarget {
            path: dir.path().into(),
            manifest: devices.get_current_device().await.unwrap(),
            observation: devices.get_selected_sync_target().await.unwrap().3,
            io,
        };
        let operations = Arc::new(SyncOperationManager::new());
        let plan = crate::sync_plan::SyncPlan::from_delta(
            calculate_delta(&[], &Default::default()),
            &target.manifest,
        )
        .unwrap();
        execute_plan_sync_with_protection(
            &plan,
            &target,
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider("http://127.0.0.1:9".into()),
                transcoding_profile: None,
                providers_by_server: HashMap::new(),
            },
            operations.clone(),
            "empty".into(),
            devices,
            None,
        )
        .await
        .unwrap();
        {
            let journal=operations.warning_journal("empty").unwrap();
            let state=journal.state.lock().unwrap();
            assert!(state.closed);
            assert!(state.writer.is_none());
            assert!(state.path.is_none());
        }
        assert_eq!(operations.warning_details("empty",0).unwrap(),(Vec::<String>::new(),0));
        let journal=operations.warning_journal("evidence").unwrap();
        journal.record("Complete warning").unwrap();
        journal.close_writer().unwrap();
        let path=journal.state.lock().unwrap().path.as_ref().unwrap().to_path_buf();
        drop(journal);
        assert!(path.exists());
        operations.commit_shutdown().await;
        assert!(!path.exists());
    }

    #[test]
    fn long_sync_warning_evidence_is_paged_while_polling_sample_stays_bounded() {
        let manager = SyncOperationManager::new();
        let journal = manager.warning_journal("warning-fixture").unwrap();
        let mut warnings = SyncWarnings::new(Arc::clone(&journal));
        for index in 0..1100 { warnings.push(format!("Warning {index}")); }
        let path = journal.state.lock().unwrap().path.as_ref().unwrap().to_path_buf();
        journal.close_writer().unwrap();
        assert!(journal.state.lock().unwrap().writer.is_none());
        let sample = warnings.finish();
        assert_eq!(sample.len(),101);
        assert_eq!(sample[0],"Warning 0");
        assert!(sample[100].contains("1000 additional"));
        let (first,total) = manager.warning_details("warning-fixture",0).unwrap();
        assert_eq!(total,1100);
        assert_eq!(first.len(),500);
        assert_eq!(first[499],"Warning 499");
        let (last,total) = manager.warning_details("warning-fixture",1000).unwrap();
        assert_eq!(total,1100);
        assert_eq!(last.len(),100);
        assert_eq!(last[99],"Warning 1099");
        drop(journal);
        drop(manager);
        assert!(!path.exists());
    }

    use super::*;
    use crate::device::{DeviceManifest, SyncedItem};

    fn empty_manifest() -> DeviceManifest {
        DeviceManifest {
            device_id: "test-device".to_string(),
            name: Some("Test".to_string()),
            icon: None,
            version: "1.0".to_string(),
            managed_paths: vec!["Music".to_string()],
            synced_items: vec![],
            dirty: false,
            pending_item_ids: vec![],
            basket_items: vec![],
            rockbox: Default::default(),
            folder_artwork: Default::default(),
            folder_artwork_max_size: None,
            folder_artwork_records: Default::default(),
            audiobook_exports: Default::default(),
            reconcile_before_sync: false,
            auto_sync_on_connect: false,
            auto_fill: crate::device::AutoFillConfig::default(),
            transcoding_profile_id: None,
            playlists: vec![],
            storage_id: None,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn rockbox_metadata_only_sync_creates_selected_format_from_compact_plan() {
        for (enabled,format,magic) in [(false,"4.0",0x54434810i32),(true,"4.0",0x54434810),(true,"3.15",0x5443480f)] {
            let root=tempfile::tempdir().unwrap();std::fs::create_dir(root.path().join(".rockbox")).unwrap();
            let mut manifest=empty_manifest();manifest.rockbox.enabled=enabled;manifest.rockbox.format=format.into();
            let db=Arc::new(crate::db::Database::memory().unwrap());let devices=Arc::new(crate::device::DeviceManager::new(db));
            let io:Arc<dyn crate::device_io::DeviceIO>=Arc::new(crate::device_io::MscBackend::new(root.path().to_path_buf()));
            devices.handle_device_detected(root.path().to_path_buf(),manifest.clone(),io.clone()).await.unwrap();
            let mut target:SyncTarget=devices.get_sync_target_for_device(&manifest.device_id).await.unwrap().into();
            let delta=calculate_delta(&[],&manifest);let plan=crate::sync_plan::SyncPlan::from_delta(delta,&manifest).unwrap();crate::sync_plan::compact_target(&mut target);
            let (_,errors)=execute_plan_sync_with_settings(&plan,&target,ProviderSyncSource{local_encoding_servers:HashSet::new(),provider:subsonic_provider("http://127.0.0.1:9".into()),transcoding_profile:None,providers_by_server:HashMap::new()},Arc::new(SyncOperationManager::new()),"rbdb-empty".into(),devices,None,crate::sync_performance::SyncPerformance::default()).await.unwrap();
            assert!(errors.is_empty(),"{errors:?}");let path=root.path().join(".rockbox/database_idx.tcd");assert_eq!(path.exists(),enabled);
            if enabled {let data=std::fs::read(path).unwrap();assert_eq!(data.len(),24);assert_eq!(i32::from_le_bytes(data[..4].try_into().unwrap()),magic);}
        }
    }

    #[tokio::test]
    async fn rockbox_unreadable_track_warnings_are_paged_and_polling_stays_bounded() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".rockbox")).unwrap();
        std::fs::create_dir(root.path().join("Music")).unwrap();
        let mut manifest = empty_manifest();
        manifest.rockbox.enabled = true;
        for i in 0..102 {
            let mut item = make_synced_item(&format!("bad-{i}"), &format!("Bad {i}"), None, None);
            item.local_path = format!("Music/bad-{i}.mp3");
            item.size_bytes = 9;
            std::fs::write(root.path().join(&item.local_path), b"not audio").unwrap();
            manifest.synced_items.push(item);
        }
        let devices = Arc::new(crate::device::DeviceManager::new(Arc::new(crate::db::Database::memory().unwrap())));
        let io: Arc<dyn crate::device_io::DeviceIO> = Arc::new(crate::device_io::MscBackend::new(root.path().to_path_buf()));
        devices.handle_device_detected(root.path().to_path_buf(), manifest.clone(), io).await.unwrap();
        let mut target: SyncTarget = devices.get_sync_target_for_device(&manifest.device_id).await.unwrap().into();
        let mut delta = calculate_delta(&[], &Default::default());
        delta.unchanged = manifest.synced_items.len();
        let plan = crate::sync_plan::SyncPlan::from_delta(delta, &manifest).unwrap();
        crate::sync_plan::compact_target(&mut target);
        let operations = Arc::new(SyncOperationManager::new());
        operations.create_operation("rbdb-warnings".into(), 0).await;
        let (_, errors) = execute_plan_sync_with_settings(&plan, &target, ProviderSyncSource {
            local_encoding_servers: HashSet::new(), provider: subsonic_provider("http://127.0.0.1:9".into()),
            transcoding_profile: None, providers_by_server: HashMap::new(),
        }, operations.clone(), "rbdb-warnings".into(), devices, None, crate::sync_performance::SyncPerformance::default()).await.unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        let (warnings, count) = operations.warning_details("rbdb-warnings", 0).unwrap();
        assert_eq!(count, 102);
        assert_eq!(warnings.len(), 102);
        assert!(warnings[0].contains("Music/bad-0.mp3"));
        assert!(warnings[101].contains("Music/bad-101.mp3"));
        let operation = operations.get_operation("rbdb-warnings").await.unwrap();
        assert_eq!(operation.warnings.len(), 101);
        assert!(operation.warnings[100].contains("102 entries"));
        assert_eq!(std::fs::metadata(root.path().join(".rockbox/database_idx.tcd")).unwrap().len(), 24);
        assert_eq!(std::fs::read(root.path().join("Music/bad-101.mp3")).unwrap(), b"not audio");
    }

    #[tokio::test]
    async fn rockbox_publication_rechecks_connection_after_preparation() {
        for change in ["io", "reconnect", "cancel"] {
            let root = tempfile::tempdir().unwrap();
            std::fs::create_dir(root.path().join(".rockbox")).unwrap();
            let mut manifest = empty_manifest(); manifest.rockbox.enabled = true;
            let devices = crate::device::DeviceManager::new(Arc::new(crate::db::Database::memory().unwrap()));
            let io: Arc<dyn crate::device_io::DeviceIO> = Arc::new(crate::device_io::MscBackend::new(root.path().to_path_buf()));
            devices.handle_device_detected(root.path().to_path_buf(), manifest.clone(), io.clone()).await.unwrap();
            let target: SyncTarget = devices.get_sync_target_for_device(&manifest.device_id).await.unwrap().into();
            let operations = SyncOperationManager::new(); operations.create_operation("rbdb-guard".into(), 0).await;
            let mut session = crate::rockbox::Session::open(root.path(), manifest.clone()).unwrap();
            let prepared = session.prepare_update(&manifest, io.as_ref(), &operations, "rbdb-guard", &mut |_| Ok(())).await.unwrap();
            match change {
                "io" => devices.set_test_sync_io(root.path(), Arc::new(crate::device_io::MscBackend::new(root.path().to_path_buf()))).await,
                "reconnect" => { devices.handle_device_removed(&root.path().to_path_buf()).await; devices.handle_device_detected(root.path().to_path_buf(), manifest, io).await.unwrap(); },
                _ => { operations.request_cancel("rbdb-guard").await; },
            }
            assert!(publish_rockbox_update(prepared, &target, &devices, &operations, "rbdb-guard").await.is_err(), "{change}");
            assert!(!root.path().join(".rockbox/database_idx.tcd").exists(), "{change}");
        }
    }

    #[test]
    fn transfer_timing_keeps_sub_millisecond_speed() {
        let timing = transfer_timing(1_000_000, std::time::Duration::from_micros(500));

        assert_eq!(timing.elapsed_ms, 0.5);
        assert_eq!(timing.speed_mb_s, 2000.0);
    }

    #[test]
    fn transfer_timing_handles_zero_duration() {
        let timing = transfer_timing(1_000_000, std::time::Duration::ZERO);

        assert_eq!(timing.elapsed_ms, 0.0);
        assert_eq!(timing.speed_mb_s, 0.0);
    }

    #[test]
    fn transfer_timing_provider_stage_totals_are_weighted_zero_safe_and_separate() {
        let mut alpha = TransferTotals::default();
        alpha.record(1_000_000, Duration::from_secs(1));
        alpha.record(9_000_000, Duration::from_secs(3));
        let mut beta = TransferTotals::default();
        beta.record(1_000_000, Duration::from_secs(2));

        let mut sources = vec![
            (
                provider_source_label(Some("beta".to_string())),
                beta.timing(),
            ),
            (
                provider_source_label(None),
                TransferTotals::default().timing(),
            ),
            (
                provider_source_label(Some("alpha".to_string())),
                alpha.timing(),
            ),
        ];
        sources.sort_by(|left, right| left.0.cmp(&right.0));

        assert_eq!(sources[0].0, "<default>");
        assert_eq!(sources[0].1.elapsed_ms, 0.0);
        assert_eq!(sources[0].1.speed_mb_s, 0.0);
        assert_eq!(sources[1].0, "alpha");
        assert_eq!(sources[1].1.speed_mb_s, 2.5);
        assert_eq!(sources[2].0, "beta");
        assert_eq!(sources[2].1.speed_mb_s, 0.5);
    }

    #[tokio::test]
    async fn oversized_audiobook_staging_waits_for_an_empty_queue_and_releases_on_error() {
        let operations = SyncOperationManager::new();
        operations.create_operation("large-book".into(), 1).await;
        let temp_dir = tempfile::tempdir().unwrap();
        let limiter = Arc::new(StagedByteLimiter::new(12));
        let (mut normal, _) = limiter.acquire(6, &operations, "large-book").await.unwrap();
        normal.mark_complete();
        let path = temp_dir.path().to_path_buf();
        let large = limiter.acquire_oversized(24, path.clone(), &operations, "large-book");
        tokio::pin!(large);
        assert!(futures::poll!(&mut large).is_pending());
        drop(normal);
        let (mut oversized, _) = large.await.unwrap();
        oversized.shrink_to(6);
        assert!(futures::poll!(Box::pin(limiter.acquire(0, &operations, "large-book"))).is_pending());
        oversized.reserve_total(24, &operations, "large-book").await.unwrap();
        assert!(oversized.reserve_total(25, &operations, "large-book").await.is_err());
        drop(oversized);
        assert_eq!(limiter.used(), 0);

        let error = limiter.acquire_oversized(24, path.join("missing"), &operations, "large-book")
            .await.err().expect("the staging volume must be checked");
        assert!(error.to_string().contains("Cannot check free space"));
        let (normal, _) = limiter.acquire(12, &operations, "large-book").await.unwrap();
        assert_eq!(limiter.used(), 12);
        drop(normal);
        assert_eq!(limiter.used(), 0);
    }

    #[tokio::test]
    async fn collective_unknown_staging_sizes_fail_promptly_and_release_capacity() {
        let manager = SyncOperationManager::new();
        manager.create_operation("capacity".into(), 3).await;
        let limiter = Arc::new(StagedByteLimiter::new(12));
        let (mut first, _) = limiter.acquire(0, &manager, "capacity").await.unwrap();
        let (mut second, _) = limiter.acquire(2, &manager, "capacity").await.unwrap();
        first.reserve_to(6, &manager, "capacity").await.unwrap();
        second.reserve_to(6, &manager, "capacity").await.unwrap();
        let error = tokio::time::timeout(
            Duration::from_secs(1),
            first.reserve_to(13, &manager, "capacity"),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(error.to_string().contains("staging_max_mib"));
        assert_eq!(limiter.used(), 12);
        drop(first);
        second.reserve_to(12, &manager, "capacity").await.unwrap();
        drop(second);
        assert_eq!(limiter.used(), 0);
        let (held, _) = limiter.acquire(12, &manager, "capacity").await.unwrap();
        assert!(manager.request_cancel("capacity").await);
        assert!(
            tokio::time::timeout(
                Duration::from_secs(1),
                limiter.acquire(1, &manager, "capacity")
            )
            .await
            .unwrap()
            .is_err()
        );
        drop(held);
        assert_eq!(limiter.used(), 0);
    }

    #[tokio::test]
    async fn staging_growth_waits_for_blocked_writer_capacity_and_can_cancel() {
        let operations = Arc::new(SyncOperationManager::new());
        operations
            .create_operation("writer-capacity".into(), 2)
            .await;
        let limiter = Arc::new(StagedByteLimiter::new(12));
        for cancel in [false, true] {
            let (mut writing, _) = limiter
                .acquire(6, &operations, "writer-capacity")
                .await
                .unwrap();
            writing.mark_complete();
            let (mut partial, _) = limiter
                .acquire(6, &operations, "writer-capacity")
                .await
                .unwrap();
            let task_operations = Arc::clone(&operations);
            let grow = tokio::spawn(async move {
                let result = partial
                    .reserve_to(7, &task_operations, "writer-capacity")
                    .await;
                (result, partial)
            });
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(
                !grow.is_finished(),
                "growth must wait for the complete writer file, not fail"
            );
            if cancel {
                assert!(operations.request_cancel("writer-capacity").await);
            } else {
                drop(writing);
                let (result, partial) = tokio::time::timeout(Duration::from_secs(1), grow)
                    .await
                    .unwrap()
                    .unwrap();
                result.unwrap();
                assert_eq!(limiter.used(), 7);
                drop(partial);
                assert_eq!(limiter.used(), 0);
                continue;
            }
            let (result, partial) = tokio::time::timeout(Duration::from_secs(1), grow)
                .await
                .unwrap()
                .unwrap();
            assert!(result.unwrap_err().to_string().contains("Cancelled"));
            drop(partial);
            drop(writing);
            assert_eq!(limiter.used(), 0);
        }
    }

    #[tokio::test]
    async fn concurrent_underestimated_producers_do_not_deadlock() {
        let operations = Arc::new(SyncOperationManager::new());
        operations
            .create_operation("concurrent-capacity".into(), 4)
            .await;
        let limiter = Arc::new(StagedByteLimiter::new(12));
        let barrier = Arc::new(tokio::sync::Barrier::new(4));
        let mut producers = Vec::new();
        for estimate in [0, 1, 0, 2] {
            let operations = Arc::clone(&operations);
            let limiter = Arc::clone(&limiter);
            let barrier = Arc::clone(&barrier);
            producers.push(tokio::spawn(async move {
                let (mut permit, _) = limiter
                    .acquire(estimate, &operations, "concurrent-capacity")
                    .await
                    .unwrap();
                permit
                    .reserve_to(3, &operations, "concurrent-capacity")
                    .await
                    .unwrap();
                barrier.wait().await;
                // All four partial files hold the complete budget at this point.
                permit
                    .reserve_to(4, &operations, "concurrent-capacity")
                    .await
                    .is_err()
            }));
        }
        let failures = tokio::time::timeout(Duration::from_secs(1), async {
            let mut failures = 0;
            for producer in producers {
                failures += usize::from(producer.await.unwrap());
            }
            failures
        })
        .await
        .unwrap();
        assert!(failures >= 1);
        assert_eq!(limiter.used(), 0);
    }

    #[tokio::test]
    async fn staged_byte_permit_expands_to_actual_staged_size() {
        let limiter = Arc::new(StagedByteLimiter::new(4));
        let operation_manager = SyncOperationManager::new();
        operation_manager
            .create_operation("byte-permit".to_string(), 1)
            .await;

        let (mut permit, _) = limiter
            .acquire(1, &operation_manager, "byte-permit")
            .await
            .unwrap();
        permit
            .reserve_to(4, &operation_manager, "byte-permit")
            .await
            .unwrap();

        assert_eq!(limiter.used(), 4);
    }

    fn make_synced_item(
        id: &str,
        name: &str,
        album: Option<&str>,
        artist: Option<&str>,
    ) -> SyncedItem {
        SyncedItem {
            is_auto_fill: false,
            media_role: crate::device::MediaRole::Music,
            jellyfin_id: id.to_string(),
            name: name.to_string(),
            album: album.map(|s| s.to_string()),
            artist: artist.map(|s| s.to_string()),
            local_path: format!("Music/{}/{}.flac", artist.unwrap_or("Unknown"), name),
            size_bytes: 10_000_000,
            synced_at: "2026-02-15T10:00:00Z".to_string(),
            original_name: None,
            etag: Some("test-etag".to_string()),
            provider_album_id: None,
            provider_content_type: None,
            provider_suffix: None,
            original_bitrate: None,
            original_container: None,
            track_number: None,
            server_id: None,
        }
    }

    #[test]
    fn synced_origin_survives_manifest_roundtrip_and_legacy_defaults_to_selected() {
        let legacy = serde_json::to_value(make_synced_item("one", "One", None, None)).unwrap();
        let mut autofill = legacy.clone();
        autofill["isAutoFill"] = serde_json::json!(true);
        let decoded: SyncedItem = serde_json::from_value(autofill).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap()["isAutoFill"], true);
        let decoded: SyncedItem = serde_json::from_value(legacy).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap()["isAutoFill"], false);
    }

    #[tokio::test]
    async fn retained_origin_updates_are_read_only_until_execution_and_preserve_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        manager
            .update_manifest(|m| {
                m.synced_items = vec![
                    make_synced_item("one", "One", None, None),
                    make_synced_item("other", "Other", None, None),
                ];
            })
            .await
            .unwrap();
        let manifest = manager.get_current_device().await.unwrap();
        let desired = vec![make_desired("one", "One", None, None)];
        let mut encoded = serde_json::to_value(calculate_delta(&desired, &manifest)).unwrap();
        encoded["provenanceUpdates"] = serde_json::json!({"one": true});
        encoded["deletes"] = serde_json::json!([]);
        let delta: SyncDelta = serde_json::from_value(encoded).unwrap();
        assert_eq!(
            manager.get_current_device().await.unwrap().synced_items,
            manifest.synced_items
        );
        let (_, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider("http://localhost".into()),
                transcoding_profile: None,
                providers_by_server: std::collections::HashMap::new(),
            },
            Arc::new(SyncOperationManager::new()),
            "origin-metadata".into(),
            manager.clone(),
            device_io,
        )
        .await
        .unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        let updated = manager.get_current_device().await.unwrap();
        let one = serde_json::to_value(&updated.synced_items[0]).unwrap();
        assert_eq!(one["isAutoFill"], true);
        assert_eq!(updated.synced_items[0].size_bytes, 10_000_000);
        assert_eq!(updated.synced_items[1], manifest.synced_items[1]);
    }

    #[test]
    fn id_change_preserves_written_size_instead_of_source_estimate() {
        let mut manifest = empty_manifest();
        let mut old = make_synced_item("old", "One", None, None);
        old.size_bytes = 123;
        manifest.synced_items.push(old);
        manifest.audiobook_path = Some("Music".into());
        manifest.synced_items[0].media_role = crate::device::MediaRole::Audiobook;
        let mut desired = make_desired("new", "One", None, None);
        desired.media_role = crate::device::MediaRole::Audiobook;
        let delta = calculate_delta(&[desired], &manifest);
        assert_eq!(delta.id_changes.len(), 1);
        assert_eq!(delta.id_changes[0].size_bytes, 123);
    }

    #[test]
    fn resolved_provenance_handles_retained_transitions_adds_and_id_changes() {
        let mut manifest = empty_manifest();
        let manual = make_synced_item("manual", "Manual", None, None);
        let mut autofill = make_synced_item("fill", "Fill", None, None);
        autofill.is_auto_fill = true;
        let mut old_id = make_synced_item("old", "Reidentified", None, None);
        old_id.is_auto_fill = true;
        manifest.synced_items = vec![manual, autofill, old_id];
        let mut desired = vec![
            make_desired("manual", "Manual", None, None),
            make_desired("fill", "Fill", None, None),
            make_desired("new", "Reidentified", None, None),
            make_desired("new-fill", "New Fill", None, None),
        ];
        manifest.audiobook_path = Some("Music".into());
        manifest.synced_items[2].media_role = crate::device::MediaRole::Audiobook;
        desired[2].media_role = crate::device::MediaRole::Audiobook;
        let mut delta = calculate_delta(&desired, &manifest);
        classify_provenance(
            &mut delta,
            &desired,
            &manifest,
            &HashSet::from(["manual".into(), "new-fill".into()]),
        );
        assert_eq!(delta.provenance_updates.get("manual"), Some(&true));
        assert_eq!(delta.provenance_updates.get("fill"), Some(&false));
        assert_eq!(delta.id_changes[0].is_auto_fill, Some(false));
        assert!(delta.adds[0].is_auto_fill);
        assert_eq!(
            manifest.synced_items[0].is_auto_fill, false,
            "planning must be read-only"
        );
        assert_eq!(manifest.synced_byte_totals(), (10_000_000, 20_000_000));
    }

    #[derive(Debug, Default)]
    struct MissingDeleteDeviceIo {
        manifest_bytes: std::sync::Mutex<Vec<u8>>,
    }

    #[async_trait::async_trait]
    impl crate::device_io::DeviceIO for MissingDeleteDeviceIo {
        async fn read_file(&self, path: &str) -> anyhow::Result<Vec<u8>> {
            if path == ".hifimule.json.zst" {
                return Ok(self.manifest_bytes.lock().unwrap().clone());
            }
            Ok(Vec::new())
        }

        async fn write_file(&self, path: &str, data: &[u8]) -> anyhow::Result<()> {
            if path == ".hifimule.json.zst" {
                *self.manifest_bytes.lock().unwrap() = data.to_vec();
            }
            Ok(())
        }

        async fn write_with_verify(&self, path: &str, data: &[u8]) -> anyhow::Result<()> {
            self.write_file(path, data).await
        }

        async fn delete_file(&self, _path: &str) -> anyhow::Result<()> {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing").into())
        }

        async fn list_files(
            &self,
            _path: &str,
        ) -> anyhow::Result<Vec<crate::device_io::FileEntry>> {
            Ok(Vec::new())
        }

        async fn free_space(&self) -> anyhow::Result<u64> {
            Ok(1_000_000_000)
        }

        async fn ensure_dir(&self, _path: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn cleanup_empty_subdirs(&self, _path: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn test_execute_provider_sync_removes_manifest_entry_when_managed_file_missing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        tokio::fs::create_dir_all(root.join("Music/Artist"))
            .await
            .unwrap();

        let mut manifest = empty_manifest();
        manifest.synced_items = vec![make_synced_item(
            "stale-id",
            "Missing Track",
            Some("Album"),
            Some("Artist"),
        )];
        crate::device::write_manifest(
            Arc::new(crate::device_io::MscBackend::new(root.clone())),
            &manifest,
        )
        .await
        .unwrap();

        let db = Arc::new(crate::db::Database::memory().unwrap());
        let manager = Arc::new(crate::device::DeviceManager::new(db));
        let device_io: Arc<dyn crate::device_io::DeviceIO> =
            Arc::new(crate::device_io::MscBackend::new(root.clone()));
        manager
            .handle_device_detected(root.clone(), manifest, Arc::clone(&device_io))
            .await
            .unwrap();

        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![],
            deletes: vec![SyncDeleteItem {
                jellyfin_id: "stale-id".to_string(),
                local_path: "Music/Artist/Missing Track.flac".to_string(),
                name: "Missing Track".to_string(),
                reason_code: Some("removed-selection".to_string()),
                reason: Some("removed from sync selection".to_string()),
            }],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let (_synced, errors) = execute_test_provider_sync(
            &delta,
            &root,
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider("http://localhost".to_string()),
                transcoding_profile: None,
                providers_by_server: std::collections::HashMap::new(),
            },
            Arc::new(SyncOperationManager::new()),
            "op-missing-delete".to_string(),
            Arc::clone(&manager),
            device_io,
        )
        .await
        .unwrap();

        assert!(errors.is_empty(), "missing managed file is already gone");
        let updated = manager.get_current_device().await.unwrap();
        assert!(
            updated.synced_items.is_empty(),
            "stale manifest entry must be removed after idempotent cleanup"
        );

        let manifest_json = crate::device::manifest_codec::read_manifest_json(root.join(".hifimule.json.zst"))
            .await
            .unwrap();
        let persisted: crate::device::DeviceManifest =
            serde_json::from_str(&manifest_json).unwrap();
        assert!(
            persisted.synced_items.is_empty(),
            "manifest cleanup must be persisted"
        );
    }

    #[tokio::test]
    async fn test_execute_provider_sync_counts_already_absent_delete_as_completed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();

        let mut manifest = empty_manifest();
        manifest.synced_items = vec![make_synced_item(
            "stale-id",
            "Missing Track",
            Some("Album"),
            Some("Artist"),
        )];
        crate::device::write_manifest(
            Arc::new(crate::device_io::MscBackend::new(root.clone())),
            &manifest,
        )
        .await
        .unwrap();

        let db = Arc::new(crate::db::Database::memory().unwrap());
        let manager = Arc::new(crate::device::DeviceManager::new(db));
        let manifest_io: Arc<dyn crate::device_io::DeviceIO> =
            Arc::new(crate::device_io::MscBackend::new(root.clone()));
        manager
            .handle_device_detected(root.clone(), manifest, Arc::clone(&manifest_io))
            .await
            .unwrap();

        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![],
            deletes: vec![SyncDeleteItem {
                jellyfin_id: "stale-id".to_string(),
                local_path: "Music/Artist/Missing Track.flac".to_string(),
                name: "Missing Track".to_string(),
                reason_code: Some("removed-selection".to_string()),
                reason: Some("removed from sync selection".to_string()),
            }],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };
        let operation_manager = Arc::new(SyncOperationManager::new());
        let operation_id = "op-missing-delete-progress".to_string();
        operation_manager
            .create_operation(operation_id.clone(), 1)
            .await;

        let (_synced, errors) = execute_test_provider_sync(
            &delta,
            &root,
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider("http://localhost".to_string()),
                transcoding_profile: None,
                providers_by_server: std::collections::HashMap::new(),
            },
            Arc::clone(&operation_manager),
            operation_id.clone(),
            Arc::clone(&manager),
            Arc::new(MissingDeleteDeviceIo::default()),
        )
        .await
        .unwrap();

        assert!(errors.is_empty());
        let operation = operation_manager
            .get_operation(&operation_id)
            .await
            .unwrap();
        assert_eq!(operation.files_completed, 1);
    }

    #[test]
    fn test_delete_validation_rejects_unmanaged_relative_path() {
        assert!(relative_path_is_in_managed_subfolder(
            "Music/Artist/Track.flac",
            "Music"
        ));
        assert!(!relative_path_is_in_managed_subfolder(
            "Podcasts/Track.flac",
            "Music"
        ));
        assert!(!relative_path_is_in_managed_subfolder(
            "Music/../Podcasts/Track.flac",
            "Music"
        ));
        assert!(!relative_path_is_in_managed_subfolder(
            "Music\\..\\Podcasts\\Track.flac",
            "Music"
        ));
        assert!(!relative_path_is_in_managed_subfolder(
            "\\Music\\Artist\\Track.flac",
            "Music"
        ));
        assert!(!relative_path_is_in_managed_subfolder("Music", "Music"));
        assert!(!relative_path_is_in_managed_subfolder("", ""));
        assert!(relative_path_is_in_managed_subfolder("Track.flac", ""));
        assert!(!relative_path_is_in_managed_subfolder(
            "Music2/Track.flac",
            "Music"
        ));
        assert!(!relative_path_is_in_managed_subfolder(
            "Music../Track.flac",
            "Music"
        ));
    }

    #[test]
    fn test_missing_delete_error_classification_is_narrow() {
        let io_missing: anyhow::Error =
            std::io::Error::new(std::io::ErrorKind::NotFound, "missing").into();
        assert!(is_missing_delete_error(&io_missing));
        assert!(is_missing_delete_error(&anyhow::anyhow!(
            "Le fichier specifie est introuvable. (os error 2)"
        )));
        assert!(is_missing_delete_error(&anyhow::anyhow!(
            "libmtp: path component 'missing.mp3' not found"
        )));
        assert!(is_missing_delete_error(&anyhow::anyhow!(
            "MTP path component not found: missing.mp3"
        )));
        assert!(!is_missing_delete_error(&anyhow::anyhow!(
            "MTP device 1:2 not found"
        )));
        assert!(!is_missing_delete_error(&anyhow::anyhow!(
            "WPD: device 'Phone' not found in Shell namespace under This PC"
        )));
        assert!(!is_missing_delete_error(&anyhow::anyhow!(
            "file not found on device after transfer"
        )));
    }

    #[test]
    fn test_msc_delete_validation_allows_missing_managed_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let managed_path = root.join("Music");

        assert!(
            validate_delete_path_for_managed_zone(
                &root,
                &managed_path,
                Some("Music"),
                "Music/Artist/Missing Track.flac",
                false,
                &HashSet::new(),
            )
            .is_ok()
        );
    }

    #[test]
    fn test_msc_delete_validation_allows_manifest_owned_relocation_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let managed_path = root.join("Audio");
        let mut owned_paths = HashSet::new();
        owned_paths.insert("Music/Artist/Old.flac".to_string());

        assert!(
            validate_delete_path_for_managed_zone(
                &root,
                &managed_path,
                Some("Audio"),
                "Music/Artist/Old.flac",
                false,
                &owned_paths,
            )
            .is_ok()
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_msc_delete_validation_rejects_symlink_escape() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let managed_path = root.join("Music");
        std::fs::create_dir_all(&managed_path).unwrap();
        std::fs::write(outside.path().join("Track.flac"), b"outside").unwrap();
        std::os::unix::fs::symlink(outside.path(), managed_path.join("link")).unwrap();

        let err = validate_delete_path_for_managed_zone(
            &root,
            &managed_path,
            Some("Music"),
            "Music/link/Track.flac",
            false,
            &HashSet::new(),
        )
        .unwrap_err();

        assert_eq!(err, "File is not in managed zone - refusing to delete");
    }

    fn make_test_item(
        name: &str,
        artist: Option<&str>,
        album: Option<&str>,
        track_number: Option<u32>,
        suffix: Option<&str>,
    ) -> SyncAddItem {
        let mut item = add_from_desired(&make_desired("test-id", name, album, artist));
        item.track_number = track_number;
        item.provider_suffix = suffix.map(str::to_string);
        item
    }

    fn make_desired(
        id: &str,
        name: &str,
        album: Option<&str>,
        artist: Option<&str>,
    ) -> DesiredItem {
        DesiredItem { artwork: None,source_audio: Default::default(), disc_number: None,
            album_artist: None,
            duration_seconds: 0,
            media_role: crate::device::MediaRole::Music,
            jellyfin_id: id.to_string(),
            name: name.to_string(),
            album: album.map(|s| s.to_string()),
            artist: artist.map(|s| s.to_string()),
            size_bytes: 10_000_000,
            etag: Some("test-etag".to_string()),
            provider_album_id: None,
            provider_content_type: None,
            provider_suffix: None,
            original_bitrate: None,
            track_number: None,
            server_id: None,
        }
    }

    // AC27: calculate_delta carries each desired item's server_id onto its add, so
    // execute can route the download to the correct provider.
    #[test]
    fn test_calculate_delta_propagates_server_id() {
        let mut a = make_desired("track-a", "A", Some("Alb"), Some("Art"));
        a.server_id = Some("server-jelly".to_string());
        let mut b = make_desired("track-b", "B", Some("Alb"), Some("Art"));
        b.server_id = Some("server-navi".to_string());

        let manifest = DeviceManifest {
            device_id: "dev".to_string(),
            name: None,
            icon: None,
            version: "1.0".to_string(),
            managed_paths: vec!["Music".to_string()],
            synced_items: vec![],
            ..Default::default()
        };
        let delta = calculate_delta(&[a, b], &manifest);
        assert_eq!(delta.adds.len(), 2);
        let by_id: std::collections::HashMap<_, _> = delta
            .adds
            .iter()
            .map(|add| (add.jellyfin_id.as_str(), add.server_id.as_deref()))
            .collect();
        assert_eq!(by_id["track-a"], Some("server-jelly"));
        assert_eq!(by_id["track-b"], Some("server-navi"));
    }

    #[test]
    fn audiobook_role_survives_delta_planning() {
        let mut book_part = make_desired("part-1", "Part 1", Some("Book"), Some("Author"));
        book_part.media_role = crate::device::MediaRole::Audiobook;
        let delta = calculate_delta(
            &[book_part],
            &DeviceManifest {
                managed_paths: vec!["Music".into()],
                ..DeviceManifest::default()
            },
        );
        assert_eq!(
            delta.adds[0].media_role,
            crate::device::MediaRole::Audiobook
        );
    }

    #[test]
    fn media_folder_change_only_relocates_its_role() {
        let mut manifest = DeviceManifest {
            managed_paths: vec!["Music".into()],
            audiobook_path: Some("Books".into()),
            podcast_path: Some("Podcasts".into()),
            ..DeviceManifest::default()
        };
        let mut book = make_desired("book-part", "Part", Some("Book"), Some("Author"));
        book.media_role = crate::device::MediaRole::Audiobook;
        let music = make_desired("song", "Song", Some("Album"), Some("Artist"));
        let mut old_book = make_synced_item("book-part", "Part", Some("Book"), Some("Author"));
        old_book.media_role = crate::device::MediaRole::Audiobook;
        old_book.local_path = "Books/Author/Book/Part.mp3".into();
        let old_music = make_synced_item("song", "Song", Some("Album"), Some("Artist"));
        manifest.synced_items = vec![old_book, old_music];
        manifest.audiobook_path = Some("NewBooks".into());
        let delta = calculate_delta(&[book, music], &manifest);
        assert_eq!(
            delta
                .adds
                .iter()
                .map(|item| item.jellyfin_id.as_str())
                .collect::<Vec<_>>(),
            vec!["book-part"]
        );
        assert_eq!(
            delta
                .deletes
                .iter()
                .map(|item| item.jellyfin_id.as_str())
                .collect::<Vec<_>>(),
            vec!["book-part"]
        );
    }

    #[tokio::test]
    async fn sync_tags_and_artwork_pipeline_uses_current_metadata_and_final_bytes_and_rejects_bad_audio() {
        use crate::providers::ProviderLibraryRole;
        use id3::TagLike;
        let mut server = mockito::Server::new_async().await;
        let login = server
            .mock("POST", "/login")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"user":{"accessToken":"fixture-token"}}"#)
            .create_async()
            .await;
        let _libraries = server
            .mock("GET", "/api/libraries")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"libraries":[{"id":"l","name":"Books","mediaType":"book"}]}"#)
            .create_async()
            .await;
        let provider = Arc::new(
            crate::providers::audiobookshelf::AudiobookshelfProvider::from_stored_config(
                &server.url(),
                "fixture",
                "fixture",
                "l",
                ProviderLibraryRole::Audiobook,
            )
            .await
            .unwrap(),
        );
        let source_audio = include_bytes!("../tests/fixtures/audiobookshelf/tags/untagged.mp3");
        let dir = tempfile::tempdir().unwrap();
        let (devices, io) = setup_provider_sync_device(dir.path()).await;
        devices.update_manifest(|manifest| {
            manifest.folder_artwork.enabled = true;
            for folder in ["Music/Artist", "Music/Artist/Album"] {
                manifest.folder_artwork_records.insert(folder.into(), crate::device::FolderArtworkRecord {
                    source: Some(crate::device::FolderArtworkSource {
                        server_id: None, entity_id: "book".into(), artist: folder == "Music/Artist",
                        cover_id: Some("abs-cover-6c.69.6d".into()),
                    }), ..Default::default()
                });
            }
        }).await.unwrap();
        let mut image = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(20, 10).write_to(&mut image, image::ImageFormat::Jpeg).unwrap();
        let cover = server.mock("GET", "/api/items/i/cover")
            .match_query("format=jpeg&width=512")
            .match_header("authorization", "Bearer fixture-token")
            .with_status(200).with_body(image.into_inner()).expect(2).create_async().await;
        let id = "abs-track-6c.69.6d.66"; // l / i / m / f
        let mut last_path = None;
        // Explicitly re-adding the same managed part is the existing force-sync
        // replacement path. The source bytes remain unchanged between runs.
        for (round, title) in [
            "First correction",
            "Second correction",
            "Broken audio",
            "Autofill bad audio",
        ]
        .iter()
        .enumerate()
        {
            let detail = server.mock("GET", "/api/items/i").with_status(200)
                .with_header("content-type", "application/json")
                .with_body(serde_json::json!({"id":"i", "libraryId":"l", "mediaType":"book", "media": {
                    "id":"m", "metadata":{"title":title,"authors":[{"name":"Correct author"}],"publishedYear":"2024"},
                    "audioFiles":[{"ino":"f", "index":1,"duration":0.5}]
                }}).to_string()).expect(2).create_async().await;
            let play = server.mock("POST", "/api/items/i/play").with_status(200)
                .with_header("content-type", "application/json")
                .with_body(r#"{"id":"session","serverVersion":"2.37.1","libraryId":"l","libraryItemId":"i","mediaType":"book","playMethod":0,"audioTracks":[{"ino":"f","contentUrl":"/api/items/i/file/f","mimeType":"audio/mpeg","codec":"mp3"}]}"#)
                .create_async().await;
            let probe = server
                .mock("GET", "/api/items/i/file/f")
                .match_header("range", "bytes=0-0")
                .with_status(206)
                .with_header("content-type", "audio/mpeg")
                .with_header("accept-ranges", "bytes")
                .with_header(
                    "content-range",
                    &format!("bytes 0-0/{}", source_audio.len()),
                )
                .with_body(vec![source_audio[0]])
                .expect(1)
                .create_async()
                .await;
            let download = server
                .mock("GET", "/api/items/i/file/f")
                .match_header("range", mockito::Matcher::Missing)
                .with_status(200)
                .with_header("content-type", "audio/mpeg")
                .with_body(if round >= 2 {
                    b"broken source audio".to_vec()
                } else {
                    source_audio.to_vec()
                })
                .expect(1)
                .create_async()
                .await;
            let close = server
                .mock("POST", "/api/session/session/close")
                .with_status(200)
                .create_async()
                .await;
            let progress = server
                .mock(
                    "PATCH",
                    mockito::Matcher::Regex("/api/me/progress/.*".into()),
                )
                .expect(0)
                .create_async()
                .await;
            let mut add =
                add_item_with_provider_format(id, "mp3", "audio/mpeg", source_audio.len() as u64);
            add.media_role = crate::device::MediaRole::Audiobook;
            add.is_auto_fill = round == 3;
            let delta = SyncDelta {
                adds: vec![add],
                provenance_updates: Default::default(),
                blocked: vec![],
                deletes: vec![],
                id_changes: vec![],
                unchanged: 0,
                playlists: vec![],
                pity_fired_servers: vec![],
            };
            let operations = Arc::new(SyncOperationManager::new());
            let operation = format!("tag-pipeline-{round}");
            operations.create_operation(operation.clone(), 1).await;
            let (synced, errors) = execute_test_provider_sync(
                &delta,
                dir.path(),
                ProviderSyncSource {
            local_encoding_servers: HashSet::new(),                    provider: provider.clone(),
                    transcoding_profile: None,
                    providers_by_server: Default::default(),
                },
                operations,
                operation,
                devices.clone(),
                io.clone(),
            )
            .await
            .unwrap();
            if round < 2 {
                assert!(errors.is_empty(), "{errors:?}");
                assert_eq!(synced.len(), 1);
                for folder in ["Music/Artist", "Music/Artist/Album"] {
                    assert!(dir.path().join(folder).join("folder.jpg").exists());
                }
                let path = dir.path().join(&synced[0].local_path);
                let tags = id3::Tag::read_from_path(&path).unwrap();
                assert_eq!(tags.album(), Some(*title));
                assert_eq!(tags.artist(), Some("Correct author"));
                assert_eq!(tags.track(), Some(1));
                assert_eq!(tags.total_tracks(), Some(1));
                assert_eq!(
                    synced[0].size_bytes,
                    std::fs::metadata(&path).unwrap().len()
                );
                assert!(synced[0].size_bytes > source_audio.len() as u64);
                last_path = Some(path);
            } else {
                // The result includes previously committed items, never a new
                // manifest entry for this failed replacement.
                assert_eq!(synced.len(), 1);
                assert_eq!(errors.len(), if round == 2 { 1 } else { 0 });
                assert_eq!(
                    synced[0].size_bytes,
                    std::fs::metadata(last_path.as_ref().unwrap())
                        .unwrap()
                        .len()
                );
                let path = last_path.as_ref().unwrap();
                assert_eq!(
                    id3::Tag::read_from_path(path).unwrap().album(),
                    Some("Second correction")
                );
            }
            detail.assert_async().await;
            probe.assert_async().await;
            download.assert_async().await;
            progress.assert_async().await;
            // Drop mocks only once cleanup has had a chance to complete.
            for _ in 0..50 {
                if close.matched_async().await {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            drop((detail, play, probe, download, close, progress));
        }
        login.assert_async().await;
        cover.assert_async().await;
    }

    #[tokio::test]
    async fn sync_tags_reservation_cancellation_and_growth_release_capacity() {
        let operations = SyncOperationManager::new();
        operations.create_operation("tags".into(), 1).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stage");
        let audio = include_bytes!("../tests/fixtures/audiobookshelf/tags/untagged.mp3");
        std::fs::write(&path, audio).unwrap();
        let size = audio.len() as u64;
        let reservation = crate::sync_tags::rewrite_reservation(size, "mp3").unwrap();
        let media = crate::providers::SyncMediaRepresentation {
                    source_audio: Default::default(),
            codec: "mp3".into(),
            container: "mp3".into(),
            request: crate::providers::PlaybackRequest {
                url: "http://unused".parse().unwrap(),
                headers: Default::default(),
                range_supported: false,
                cleanup: None,
                refresh: None,
                expected_content_type: None,
            },
            book_tags: Some(crate::providers::SyncBookTags {
                album: Some("New".into()),
                authors: None,
                title: None,
                track: 1,
                total: 1,
                year: None,
            }),
        };
        let limiter = Arc::new(StagedByteLimiter::new(reservation));
        let (mut permit, _) = limiter.acquire(size, &operations, "tags").await.unwrap();
        let final_size =
            apply_staged_book_tags(&path, size, Some(&media), &mut permit, &operations, "tags")
                .await
                .unwrap();
        assert_eq!(limiter.used(), reservation);
        permit.shrink_to(final_size);
        permit.mark_complete();
        assert_eq!(limiter.used(), std::fs::metadata(&path).unwrap().len());
        drop(permit);
        assert_eq!(limiter.used(), 0);
        // The configured budget has room for either phase. Charging both at
        // once would reject the tag rewrite before encoding even starts.
        let output_headroom = 24 * 1024 * 1024;
        let tag_peak = crate::sync_tags::rewrite_reservation(final_size, "mp3").unwrap();
        let conversion_budget = Arc::new(StagedByteLimiter::new(tag_peak));
        let (mut permit, _) = conversion_budget
            .acquire(final_size + output_headroom, &operations, "tags")
            .await
            .unwrap();
        permit.output_headroom = output_headroom;
        let final_size =
            apply_staged_book_tags(&path, final_size, Some(&media), &mut permit, &operations, "tags")
                .await
                .unwrap();
        assert_eq!(conversion_budget.used(), tag_peak);
        permit.shrink_to(final_size + output_headroom);
        assert_eq!(conversion_budget.used(), final_size + output_headroom);
        drop(permit);
        assert_eq!(conversion_budget.used(), 0);
        let before = std::fs::read(&path).unwrap();
        let small = Arc::new(StagedByteLimiter::new(final_size));
        let (mut permit, _) = small
            .acquire(final_size, &operations, "tags")
            .await
            .unwrap();
        assert!(
            apply_staged_book_tags(
                &path,
                final_size,
                Some(&media),
                &mut permit,
                &operations,
                "tags"
            )
            .await
            .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        drop(permit);
        assert_eq!(small.used(), 0);
        let (mut permit, _) = limiter
            .acquire(final_size, &operations, "tags")
            .await
            .unwrap();
        operations.request_cancel("tags").await;
        assert!(
            apply_staged_book_tags(
                &path,
                final_size,
                Some(&media),
                &mut permit,
                &operations,
                "tags"
            )
            .await
            .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        drop(permit);
        assert_eq!(limiter.used(), 0);
    }

    #[tokio::test]
    async fn sync_tags_concurrent_growth_and_cancellation_release_all_reservations() {
        let audio = include_bytes!("../tests/fixtures/audiobookshelf/tags/untagged.mp3");
        let size = audio.len() as u64;
        let reservation = crate::sync_tags::rewrite_reservation(size, "mp3").unwrap();
        // Three downloads fit, but only one native rewrite workspace fits.
        let limiter = Arc::new(StagedByteLimiter::new(reservation + size * 3));
        let operations = Arc::new(SyncOperationManager::new());
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let root = tempfile::tempdir().unwrap();
        let mut workers = Vec::new();
        for index in 0..3 {
            let operation = format!("concurrent-tags-{index}");
            operations.create_operation(operation.clone(), 1).await;
            let path = root.path().join(index.to_string());
            std::fs::write(&path, audio).unwrap();
            let (mut permit, _) = limiter
                .acquire(size, &operations, &operation)
                .await
                .unwrap();
            let operations = operations.clone();
            let barrier = barrier.clone();
            workers.push(tokio::spawn(async move {
                barrier.wait().await;
                if index == 2 {
                    operations.request_cancel(&operation).await;
                }
                let media = crate::providers::SyncMediaRepresentation {
                    source_audio: Default::default(),
                    codec: "mp3".into(),
                    container: "mp3".into(),
                    request: crate::providers::PlaybackRequest {
                        url: "http://unused".parse().unwrap(),
                        headers: Default::default(),
                        range_supported: false,
                        cleanup: None,
                        refresh: None,
                        expected_content_type: None,
                    },
                    book_tags: Some(crate::providers::SyncBookTags {
                        album: Some("Concurrent book".into()),
                        authors: None,
                        title: None,
                        track: 1,
                        total: 1,
                        year: None,
                    }),
                };
                let result = apply_staged_book_tags(
                    &path,
                    size,
                    Some(&media),
                    &mut permit,
                    &operations,
                    &operation,
                )
                .await;
                if index == 2 {
                    assert!(result.is_err());
                    assert_eq!(std::fs::read(&path).unwrap(), audio);
                } else {
                    let final_size = result.unwrap();
                    permit.shrink_to(final_size);
                    permit.mark_complete();
                    assert_eq!(final_size, std::fs::metadata(&path).unwrap().len());
                    tokio::task::yield_now().await;
                }
                drop(permit);
            }));
        }
        tokio::time::timeout(
            Duration::from_secs(5),
            futures::future::try_join_all(workers),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(limiter.used(), 0);
    }

    #[test]
    fn m4b_requires_explicit_extension_and_verified_codec_even_with_mp4_mime() {
        let mut source = provider_audio_format(Some("m4b"), Some("audio/mp4"));
        add_audio_codec_keys(&mut source.codecs, "aac");
        let aac = audio_requirement(Some("m4a"), Some("aac")).unwrap();
        let m4b = audio_requirement(Some("m4b"), Some("aac")).unwrap();
        let codec_only = audio_requirement(None, Some("aac")).unwrap();
        assert!(!aac.matches(&source), "MP4 MIME must not bypass the M4B capability");
        assert!(!codec_only.matches(&source), "M4B requires an explicit container");
        assert!(m4b.matches(&source));
        source.codecs = ["alac".into()].into_iter().collect();
        assert!(!m4b.matches(&source));
        source.codecs.clear();
        let mixed = audio_requirement(Some("m4a,m4b"), Some("aac")).unwrap();
        assert!(!mixed.matches(&source), "M4B extension/MIME cannot prove AAC");
        let ordinary = provider_audio_format(Some("m4a"), Some("audio/mp4"));
        assert!(aac.matches(&ordinary), "retain existing ambiguous M4A behavior");
    }

    #[test]
    fn m4b_direct_copy_retains_custom_audio_limits_without_format_lists() {
        let mut media = crate::providers::SyncMediaRepresentation {
            source_audio: crate::domain::models::SourceAudioProperties {
                channels: Some(6), ..Default::default()
            },
            codec: "aac".into(), container: "m4b".into(), book_tags: None,
            request: crate::providers::PlaybackRequest {
                url: reqwest::Url::parse("https://example.invalid/media").unwrap(),
                headers: Default::default(), range_supported: true, cleanup: None, refresh: None,
                expected_content_type: Some("audio/mp4".into()),
            },
        };
        let profile = serde_json::json!({"MaxAudioChannels": 2});
        assert!(!sync_direct_media_compatible(Some(&profile), None, &media, None));
        media.source_audio.channels = Some(2);
        assert!(sync_direct_media_compatible(Some(&profile), None, &media, None));
        media.source_audio.channels = Some(6);
        assert!(sync_direct_media_compatible(None, None, &media, None),
            "Download Original remains unconstrained");
    }

    #[test]
    fn m4b_scanned_conversion_only_profile_keeps_encoder_ceiling() {
        let mut profile = serde_json::json!({
            "MaxStreamingBitrate": 320000,
            "MusicStreamingTranscodingBitrate": 96000,
            "DirectPlayProfiles": [],
            "TranscodingProfiles": [{"Type": "Audio", "Container": "mp3", "AudioCodec": "mp3"}]
        });
        for (bitrate, allowed) in [(96000, true), (100800, true), (100801, false), (128000, false), (320000, false)] {
            assert_eq!(scanned_audio_compatible(Some(&profile), None, "mp3", "mp3", Some(bitrate)), allowed,
                "conversion-only output at {bitrate} bps");
        }
        profile["DirectPlayProfiles"] = serde_json::json!([
            {"Type": "Audio", "Container": "mp3", "AudioCodec": "mp3"}
        ]);
        assert!(scanned_audio_compatible(Some(&profile), None, "mp3", "mp3", Some(320000)),
            "an explicitly direct-compatible source may use the higher direct ceiling");
    }

    #[test]
    fn m4b_shipped_presets_keep_direct_and_conversion_bitrate_policies_separate() {
        let presets: serde_json::Value = serde_json::from_slice(include_bytes!("../assets/device-profiles.json")).unwrap();
        let profiles = presets["profiles"].as_array().unwrap();
        let mut media = crate::providers::SyncMediaRepresentation {
            source_audio: crate::domain::models::SourceAudioProperties {
                audio_bitrate_bps: Some(128000), channels: Some(2), sample_rate_hz: Some(48000), ..Default::default()
            },
            codec: "aac".into(), container: "m4b".into(), book_tags: None,
            request: crate::providers::PlaybackRequest {
                url: reqwest::Url::parse("https://example.invalid/media").unwrap(),
                headers: Default::default(), range_supported: true, cleanup: None, refresh: None,
                expected_content_type: Some("audio/mp4".into()),
            },
        };
        for (id, allowed) in [
            ("modern-dap-lossless-m4b", true), ("rockbox-audiobooks-m4b", true),
            ("audiobooks-m4b-mp3", true), ("pocketbook-audiobooks", true),
            ("android-voice-audiobooks", true), ("garmin-music", true), ("apple-ipod", true),
            ("apple-ipod-aac-128", true), ("apple-ipod-lossless", true),
            ("modern-dap-lossless", false), ("sony-walkman-aac-flac", false),
            ("rockbox-mp3-320", false), ("rockbox-mp3-192", false),
            ("generic-mp3-player", false), ("car-usb-mp3", false), ("spoken-word-mp3-96", false),
        ] {
            let entry = profiles.iter().find(|p| p["id"] == id).unwrap_or_else(|| panic!("missing profile {id}"));
            let profile = &entry["deviceProfile"];
            assert_eq!(sync_direct_media_compatible(Some(profile), None, &media, None), allowed, "{id}");
            assert_eq!(scanned_audio_compatible_with_properties(Some(profile), None, "m4b", "aac", Some(128000), media.source_audio), allowed, "scan {id}");
            if ["rockbox-audiobooks-m4b", "audiobooks-m4b-mp3", "pocketbook-audiobooks", "android-voice-audiobooks"].contains(&id) {
                assert_eq!(target_bitrate_kbps(profile), Some(96));
                assert_eq!(entry["defaultMusicFolder"], "Audiobooks");
                assert_eq!(entry["defaultPlaylistFolder"], "Playlists");
                assert!(!sync_direct_media_compatible(Some(profile), None, &media, Some(96)));
                media.source_audio.audio_bitrate_bps = Some(320000);
                assert!(sync_direct_media_compatible(Some(profile), None, &media, None));
                media.source_audio.audio_bitrate_bps = Some(320001);
                assert!(!sync_direct_media_compatible(Some(profile), None, &media, None));
                assert!(!sync_direct_media_compatible(Some(profile), None, &media, Some(512)), "override cannot raise the device ceiling");
                media.source_audio.audio_bitrate_bps = Some(128000);
                media.source_audio.channels = Some(6);
                assert!(!sync_direct_media_compatible(Some(profile), None, &media, None));
                media.source_audio.channels = Some(2);
                media.source_audio.sample_rate_hz = Some(48001);
                assert!(!sync_direct_media_compatible(Some(profile), None, &media, None));
                media.source_audio.sample_rate_hz = Some(48000);
            }
        }
        for (id, codec, container, allowed) in [
            ("pocketbook-audiobooks", "vorbis", "ogg", true),
            ("pocketbook-audiobooks", "opus", "opus", false),
            ("android-voice-audiobooks", "opus", "opus", true),
            ("android-voice-audiobooks", "vorbis", "ogg", true),
            ("audiobooks-m4b-mp3", "alac", "m4b", false),
        ] {
            media.codec = codec.into(); media.container = container.into();
            let profile = &profiles.iter().find(|p| p["id"] == id).unwrap()["deviceProfile"];
            assert_eq!(sync_direct_media_compatible(Some(profile), None, &media, None), allowed, "{id}/{codec}");
        }
    }

    fn shipped_preset(id: &str) -> serde_json::Value {
        let presets: serde_json::Value =
            serde_json::from_slice(include_bytes!("../assets/device-profiles.json")).unwrap();
        let profiles = presets["profiles"].as_array().unwrap();
        let preset = profiles.iter().find(|preset| preset["id"] == id);
        preset.unwrap_or_else(|| panic!("missing profile {id}"))["deviceProfile"].clone()
    }

    #[test]
    fn apple_presets_copy_what_fits_and_convert_the_rest() {
        use crate::domain::models::SourceAudioProperties;
        let compact = shipped_preset("apple-ipod-aac-128");
        let lossless = shipped_preset("apple-ipod-lossless");
        // Container, codec, kbps, Hz, bits, and whether each of the two copies it.
        for (container, codec, kbps, rate, bits, in_compact, in_lossless) in [
            ("mp3", "mp3", 128, 44100, None, true, true),
            ("mp3", "mp3", 320, 44100, None, false, true),
            ("m4a", "aac", 128, 44100, None, true, true),
            ("m4a", "aac", 256, 44100, None, false, true),
            ("m4b", "aac", 64, 22050, None, true, true),
            ("m4a", "alac", 900, 44100, Some(16), false, true),
            ("m4a", "alac", 2500, 96000, Some(24), false, false),
            ("flac", "flac", 900, 44100, Some(16), false, false),
            ("wav", "pcm_s16le", 1411, 44100, Some(16), false, false),
            ("opus", "opus", 96, 48000, None, false, false),
            ("ogg", "vorbis", 96, 44100, None, false, false),
        ] {
            let media = crate::providers::SyncMediaRepresentation {
                source_audio: SourceAudioProperties {
                    audio_bitrate_bps: Some(kbps * 1000), channels: Some(2),
                    sample_rate_hz: Some(rate), bit_depth: bits, ..Default::default()
                },
                codec: codec.into(), container: container.into(), book_tags: None,
                request: crate::providers::PlaybackRequest {
                    url: reqwest::Url::parse("https://example.invalid/media").unwrap(),
                    headers: Default::default(), range_supported: true, cleanup: None,
                    refresh: None, expected_content_type: None,
                },
            };
            for (preset, copies) in [(&compact, in_compact), (&lossless, in_lossless)] {
                assert_eq!(sync_direct_media_compatible(Some(preset), None, &media, None), copies,
                    "{} {container}/{codec} {kbps}", preset["Name"]);
            }
        }
        let target = transcode_profile_from_device_profile(&compact).unwrap();
        assert_eq!((target.audio_codec.as_deref(), target.max_bitrate_kbps), (Some("aac"), Some(128)));
        let target = transcode_profile_from_device_profile(&lossless).unwrap();
        assert_eq!(target.audio_codec.as_deref(), Some("alac"));
        assert!(target.is_lossless());
        for preset in [compact, lossless] {
            crate::transcoding::local::validate_profile(&preset).unwrap();
        }
    }

    #[test]
    fn sync_direct_media_compatibility_uses_verified_codec() {
        let mut media = crate::providers::SyncMediaRepresentation {
            source_audio: Default::default(),
            book_tags: None,
            codec: "mp3".into(),
            container: "mp3".into(),
            request: crate::providers::PlaybackRequest {
                url: reqwest::Url::parse("https://example.invalid/media").unwrap(),
                headers: reqwest::header::HeaderMap::new(),
                range_supported: true,
                cleanup: None,
                refresh: None,
                expected_content_type: Some("audio/mpeg".into()),
            },
        };
        let mp3 = serde_json::json!({"DirectPlayProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}]});
        let flac = serde_json::json!({"DirectPlayProfiles":[{"Type":"Audio","Container":"flac","AudioCodec":"flac"}]});
        assert!(sync_direct_media_compatible(Some(&mp3), None, &media, None));
        assert!(!sync_direct_media_compatible(Some(&flac), None, &media, None));
        let presets: serde_json::Value = serde_json::from_slice(include_bytes!("../assets/device-profiles.json")).unwrap();
        let mut profile = presets["profiles"].as_array().unwrap().iter().find(|p|p["id"]=="rockbox-mp3-192").unwrap()["deviceProfile"].clone();
        profile["MaxAudioChannels"] = serde_json::json!(2);
        profile["MaxAudioSampleRate"] = serde_json::json!(48000);
        for (channels, rate, depth, allowed) in [(2,48000,16,true), (6,48000,16,false), (2,96000,16,false), (2,48000,24,false)] {
            media.source_audio = crate::domain::models::SourceAudioProperties { channels:Some(channels), sample_rate_hz:Some(rate), bit_depth:Some(depth), audio_bitrate_bps:Some(128000), ..Default::default() };
            assert_eq!(sync_direct_media_compatible(Some(&profile), None, &media, None), allowed);
        }
        media.source_audio = Default::default();
        media.codec = "aac".into();
        media.container = "m4a".into();
        assert!(!sync_direct_media_compatible(Some(&profile), None, &media, None));
    }

    #[test]
    fn blocked_media_preview_defaults_for_legacy_delta() {
        let delta = calculate_delta(&[], &DeviceManifest::default());
        let mut encoded = serde_json::to_value(&delta).unwrap();
        assert_eq!(encoded["blocked"], serde_json::json!([]));
        encoded.as_object_mut().unwrap().remove("blocked");
        let decoded: SyncDelta = serde_json::from_value(encoded).unwrap();
        assert!(decoded.blocked.is_empty());
    }

    fn generic_mp3_profile() -> serde_json::Value {
        serde_json::json!({
            "Name": "Test Generic MP3",
            "MaxStreamingBitrate": 320000,
            "MusicStreamingTranscodingBitrate": 320000,
            "DirectPlayProfiles": [
                { "Container": "mp3", "Type": "Audio", "AudioCodec": "mp3" }
            ],
            "TranscodingProfiles": [
                {
                    "Container": "mp3",
                    "Type": "Audio",
                    "AudioCodec": "mp3",
                    "Protocol": "http",
                    "EstimateContentLength": true,
                    "EnableMpegtsM2TsMode": false
                }
            ],
            "CodecProfiles": []
        })
    }

    fn rockbox_direct_profile() -> serde_json::Value {
        serde_json::json!({
            "Name": "Test Rockbox",
            "MaxStreamingBitrate": 320000,
            "MusicStreamingTranscodingBitrate": 320000,
            "DirectPlayProfiles": [
                { "Container": "mp3", "Type": "Audio", "AudioCodec": "mp3" },
                { "Container": "flac", "Type": "Audio", "AudioCodec": "flac" }
            ],
            "TranscodingProfiles": [
                {
                    "Container": "mp3",
                    "Type": "Audio",
                    "AudioCodec": "mp3",
                    "Protocol": "http",
                    "EstimateContentLength": true,
                    "EnableMpegtsM2TsMode": false
                }
            ],
            "CodecProfiles": []
        })
    }

    fn m4a_aac_direct_profile() -> serde_json::Value {
        serde_json::json!({
            "Name": "Test M4A AAC",
            "MaxStreamingBitrate": 256000,
            "MusicStreamingTranscodingBitrate": 256000,
            "DirectPlayProfiles": [
                { "Container": "m4a", "Type": "Audio", "AudioCodec": "aac" }
            ],
            "TranscodingProfiles": [
                {
                    "Container": "mp3",
                    "Type": "Audio",
                    "AudioCodec": "mp3",
                    "Protocol": "http",
                    "EstimateContentLength": true,
                    "EnableMpegtsM2TsMode": false
                }
            ],
            "CodecProfiles": []
        })
    }

    fn modern_dap_lossless_profile() -> serde_json::Value {
        serde_json::json!({
            "Name": "Test Modern DAP Lossless",
            "MaxStreamingBitrate": 9216000,
            "MusicStreamingTranscodingBitrate": 9216000,
            "DirectPlayProfiles": [
                { "Container": "mp3", "Type": "Audio", "AudioCodec": "mp3" },
                { "Container": "mp4", "Type": "Audio", "AudioCodec": "aac" },
                { "Container": "m4a", "Type": "Audio", "AudioCodec": "aac" },
                { "Container": "m4a", "Type": "Audio", "AudioCodec": "alac" },
                { "Container": "flac", "Type": "Audio", "AudioCodec": "flac" },
                { "Container": "ogg", "Type": "Audio", "AudioCodec": "vorbis" },
                { "Container": "opus", "Type": "Audio", "AudioCodec": "opus" },
                { "Container": "wav", "Type": "Audio", "AudioCodec": "pcm_s16le" }
            ],
            "TranscodingProfiles": [
                {
                    "Container": "flac",
                    "Type": "Audio",
                    "AudioCodec": "flac",
                    "Protocol": "http",
                    "EstimateContentLength": true,
                    "EnableMpegtsM2TsMode": false
                }
            ],
            "CodecProfiles": []
        })
    }

    fn provider_credentials(server_url: String) -> crate::providers::ProviderCredentials {
        crate::providers::ProviderCredentials {
            server_url,
            credential: crate::providers::CredentialKind::Password {
                username: "tester".to_string(),
                password: "secret".to_string(),
            },
        }
    }

    pub(super) fn subsonic_provider(server_url: String) -> Arc<dyn crate::providers::MediaProvider> {
        Arc::new(
            crate::providers::subsonic::SubsonicProvider::from_stored_config(
                provider_credentials(server_url),
                true,
                Some("1.16.1".to_string()),
            )
            .expect("subsonic provider"),
        )
    }

    #[test]
    fn test_audio_compatibility_accepts_mp4_container_when_profile_supports_common_mp4_audio() {
        let compatibility = audio_compatibility_profile(Some(&m4a_aac_direct_profile()), None);
        let m4a_container_only = provider_audio_format(Some("m4a"), Some("audio/mp4"));
        let confirmed_aac = provider_audio_format(Some("m4a"), Some("audio/aac"));

        assert!(
            compatibility.source_is_direct_compatible(&m4a_container_only),
            "m4a/mp4 container metadata should direct-download when the profile supports AAC/M4A"
        );
        assert!(
            compatibility.source_is_direct_compatible(&confirmed_aac),
            "explicit AAC metadata with an M4A suffix should satisfy the profile"
        );
    }

    #[test]
    fn test_modern_dap_direct_formats_are_detected_from_expanded_metadata() {
        let compatibility = audio_compatibility_profile(Some(&modern_dap_lossless_profile()), None);

        assert!(
            compatibility.source_is_direct_compatible(&provider_audio_format(
                Some("flac"),
                Some("audio/flac")
            )),
            "FLAC metadata should direct-download for Modern DAP"
        );
        assert!(
            compatibility.source_is_direct_compatible(&provider_audio_format(
                Some("mp3"),
                Some("audio/mpeg")
            )),
            "MP3 metadata should direct-download for Modern DAP"
        );
        assert!(
            compatibility.source_is_direct_compatible(&provider_audio_format(
                Some("m4a"),
                Some("audio/mp4")
            )),
            "M4A/MP4 metadata should direct-download for Modern DAP"
        );
        assert!(
            compatibility.source_is_direct_compatible(&provider_audio_format(
                Some("wav"),
                Some("audio/wav")
            )),
            "WAV metadata should direct-download for Modern DAP"
        );
    }

    #[test]
    fn test_explicit_device_profile_takes_precedence_over_mtp_preferred_container() {
        let compatibility =
            audio_compatibility_profile(Some(&modern_dap_lossless_profile()), Some("mp3"));

        assert!(
            compatibility.source_is_direct_compatible(&provider_audio_format(
                Some("flac"),
                Some("audio/flac")
            )),
            "Modern DAP FLAC direct-play support should not be overridden by an MTP mp3 preference"
        );
        assert_eq!(compatibility.transcode_target_label(), "flac");
    }

    #[test]
    fn test_mtp_preferred_container_still_applies_without_device_profile() {
        let compatibility = audio_compatibility_profile(None, Some("mp3"));

        assert!(
            compatibility.source_is_direct_compatible(&provider_audio_format(
                Some("mp3"),
                Some("audio/mpeg")
            )),
            "MP3 should remain direct-compatible for the MTP fallback"
        );
        assert!(
            !compatibility.source_is_direct_compatible(&provider_audio_format(
                Some("flac"),
                Some("audio/flac")
            )),
            "The MTP fallback should still force non-MP3 sources to transcode when no profile is selected"
        );
    }

    pub(super) fn add_item_with_provider_format(
        id: &str,
        suffix: &str,
        content_type: &str,
        size_bytes: u64,
    ) -> SyncAddItem {
        SyncAddItem { artwork: None,source_audio: Default::default(), disc_number: None,
            album_artist: None,
            duration_seconds: 0,
            media_role: crate::device::MediaRole::Music,
            jellyfin_id: id.to_string(),
            name: format!("Track {id}"),
            album: Some("Album".to_string()),
            artist: Some("Artist".to_string()),
            size_bytes,
            etag: None,
            provider_album_id: Some("album1".to_string()),
            provider_content_type: Some(content_type.to_string()),
            provider_suffix: Some(suffix.to_string()),
            original_bitrate: None,
            track_number: None,
            reason_code: Some("new-selection".to_string()),
            reason: Some("new selection".to_string()),
            server_id: None,
            tier: None,
            is_auto_fill: false,
            max_bitrate_override_kbps: None,
        }
    }

    pub(super) async fn setup_provider_sync_device(
        root: &Path,
    ) -> (
        Arc<crate::device::DeviceManager>,
        Arc<dyn crate::device_io::DeviceIO>,
    ) {
        let manifest = empty_manifest();
        crate::device::write_manifest(
            Arc::new(crate::device_io::MscBackend::new(root.to_path_buf())),
            &manifest,
        )
        .await
        .unwrap();
        let manager = Arc::new(crate::device::DeviceManager::new(Arc::new(
            crate::db::Database::memory().unwrap(),
        )));
        let device_io: Arc<dyn crate::device_io::DeviceIO> =
            Arc::new(crate::device_io::MscBackend::new(root.to_path_buf()));
        manager
            .handle_device_detected(root.to_path_buf(), manifest, Arc::clone(&device_io))
            .await
            .unwrap();
        (manager, device_io)
    }

    pub(super) fn unique_operation_id(prefix: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        // Two tests can begin in the same microsecond, in this process or another.
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}-{nanos}-{}-{count}", std::process::id())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn local_encoding_pipeline_overlaps_download_workers_and_writer() {
        local_encoding_pipeline_scenario(false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn local_encoding_pipeline_cancels_active_workers_without_committing() {
        local_encoding_pipeline_scenario(true).await;
    }

    async fn local_encoding_pipeline_scenario(cancel: bool) {
        let _serial_gate = crate::transcoding::local::test_support::lock_pool().await;
        let mut server = mockito::Server::new_async().await;
        let fixture = tempfile::tempdir().unwrap();
        let wav = fixture.path().join("source.wav");
        crate::transcoding::local::tests::wav(&wav, 3);
        let audio = std::fs::read(wav).unwrap();
        let download = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "audio/wav")
            .with_body(audio.clone())
            .expect(4)
            .create_async()
            .await;
        let remote_encode = server
            .mock("GET", "/rest/stream.view")
            .match_query(mockito::Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let (devices, io) = setup_provider_sync_device(dir.path()).await;
        let trace = BlockingFirstWriteDeviceIo::new(io);
        let operations = Arc::new(SyncOperationManager::new());
        let operation = unique_operation_id("local-pipeline");
        operations.create_operation(operation.clone(), 4).await;
        let gate = crate::transcoding::local::test_support::install(provider_sync_staging_prefix(
            &operation,
        ));
        let test_session = crate::transcoding::local::Session::new(2);
        struct Cleanup {
            gate: Arc<crate::transcoding::local::test_support::Gate>,
            trace: Arc<BlockingFirstWriteDeviceIo>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.gate.release();
                self.trace.release_first_write();
            }
        }
        let _cleanup = Cleanup {
            gate: gate.clone(),
            trace: trace.clone(),
        };

        let mut adds: Vec<_> = (0..4)
            .map(|i| {
                let mut item = add_item_with_provider_format(
                    &format!("local-{i}"),
                    "wav",
                    "audio/wav",
                    audio.len() as u64,
                );
                item.duration_seconds = 3;
                item
            })
            .collect();
        adds[3].is_auto_fill = true;
        let delta = SyncDelta {
            provenance_updates: HashMap::new(),
            blocked: vec![],
            adds,
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };
        let profile = serde_json::json!({"MaxAudioChannels":1,"MaxAudioSampleRate":44100,"MaxAudioBitDepth":16,
            "MaxStreamingBitrate":192000,"DirectPlayProfiles":[],"TranscodingProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}]});
        let worker_devices = devices.clone();
        let worker_trace = trace.clone();
        let root = dir.path().to_path_buf();
        let op = operation.clone();
        let worker_operations = operations.clone();
        let provider = subsonic_provider(server.url());
        let job = tokio::spawn(async move {
            execute_test_provider_sync(
                &delta,
                &root,
                ProviderSyncSource {
                    local_encoding_servers: HashSet::from([String::new()]),
                    provider,
                    transcoding_profile: Some(profile),
                    providers_by_server: HashMap::new(),
                },
                worker_operations,
                op,
                worker_devices,
                worker_trace,
            )
            .await
        });
        let admitted = tokio::time::timeout(Duration::from_secs(10), async {
            while gate.entered.load(Ordering::Acquire) < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        // Release even on assertion failure so blocking native workers never outlive the test.
        if admitted.is_err() {
            gate.release();
            trace.release_first_write();
            let result = job.await;
            panic!("Two local workers were not admitted: {result:?}");
        }
        // Every original can download while the first two encoder workers wait.
        tokio::time::timeout(Duration::from_secs(10), async {
            while !download.matched_async().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            gate.entered.load(Ordering::Acquire),
            2,
            "global worker limit must cap native jobs"
        );
        if cancel {
            assert!(operations.request_cancel(&operation).await);
            let (written, errors) = tokio::time::timeout(Duration::from_secs(10), job)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(written.is_empty(), "{written:?}");
            assert!(errors.is_empty(), "{errors:?}");
            assert_eq!(trace.writes.load(Ordering::Acquire), 0);
            assert!(
                devices
                    .get_current_device()
                    .await
                    .unwrap()
                    .synced_items
                    .is_empty()
            );
            assert!(provider_staging_dirs_for_operation(&operation).is_empty());
            return;
        }
        gate.allow(2);
        if !trace.wait_for_first_write().await {
            trace.release_first_write();
            let result = job.await;
            panic!("Writer never started after local encoding: {result:?}");
        }
        tokio::time::timeout(Duration::from_secs(10), async {
            while gate.entered.load(Ordering::Acquire) < 4 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            trace.writes.load(Ordering::Acquire),
            1,
            "writer must begin while later workers remain active"
        );
        trace.release_first_write();
        gate.release();
        let (written, errors) = tokio::time::timeout(Duration::from_secs(20), job)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(written.len(), 4);
        for item in written {
            assert!(item.local_path.ends_with(".mp3"));
            assert!(dir.path().join(item.local_path).exists());
        }
        download.assert_async().await;
        remote_encode.assert_async().await;
        drop(test_session);
        assert!(provider_staging_dirs_for_operation(&operation).is_empty());
    }

    #[tokio::test]
    async fn local_encoding_automatic_sync_uses_original_download_and_commits_verified_mp3() {
        let mut server = mockito::Server::new_async().await;
        let fixture = tempfile::tempdir().unwrap();
        let wav = fixture.path().join("original.wav");
        crate::transcoding::local::tests::wav(&wav, 2);
        let audio = std::fs::read(wav).unwrap();
        let album=server.mock("GET","/rest/getAlbum.view").match_query(mockito::Matcher::Any).with_status(200)
            .with_header("content-type","application/json").with_body(serde_json::json!({"subsonic-response":{"status":"ok","version":"1.16.1","album":{"id":"album","name":"Album","song":[{"id":"auto-local","title":"Auto native","albumId":"album","suffix":"wav","contentType":"audio/wav","duration":2,"size":audio.len(),"bitRate":1536}]}}}).to_string()).expect(2).create_async().await; // for the plan, then for its cover
        let download = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "audio/wav")
            .with_body(audio)
            .expect(1)
            .create_async()
            .await;
        let remote = server
            .mock("GET", "/rest/stream.view")
            .match_query(mockito::Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let profile = fixture.path().join("profiles.json");
        std::fs::write(&profile,serde_json::json!({"profiles":[{"id":"local-test","name":"Local","description":"fixture","deviceProfile":{"MaxStreamingBitrate":192000,"MaxAudioChannels":2,"MaxAudioSampleRate":44100,"TranscodingProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}],"DirectPlayProfiles":[]}}]}).to_string()).unwrap();
        let root = tempfile::tempdir().unwrap();
        let (devices, _) = setup_provider_sync_device(root.path()).await;
        devices
            .update_manifest(|m| {
                m.transcoding_profile_id = Some("local-test".into());
                m.basket_items = vec![crate::device::BasketItem {
                    id: "album".into(),
                    name: "Album".into(),
                    item_type: "Album".into(),
                    server_id: Some("portable-local".into()),
                    artist: None,
                    child_count: 1,
                    size_ticks: 0,
                    size_bytes: 0,
                }];
            })
            .await
            .unwrap();
        let operations = Arc::new(SyncOperationManager::new());
        let (tx, _rx) = std::sync::mpsc::channel();
        let protection = protection::Publisher::default();
        crate::paths::TEST_DEVICE_PROFILES_PATH
            .scope(
                profile,
                crate::run_auto_sync_via_provider(
                    subsonic_provider(server.url()),
                    Some("portable-local".into()),
                    HashSet::from(["portable-local".into()]),
                    devices.clone(),
                    operations.clone(),
                    tx,
                    "test-device".into(),
                    protection.observer(),
                ),
            )
            .await
            .unwrap();
        let manifest = devices.get_current_device().await.unwrap();
        assert_eq!(manifest.synced_items.len(), 1);
        assert!(manifest.synced_items[0].local_path.ends_with(".mp3"));
        assert!(!manifest.dirty);
        assert!(
            operations
                .get_all_operations()
                .await
                .iter()
                .all(|o| o.status == SyncStatus::Complete)
        );
        album.assert_async().await;
        download.assert_async().await;
        remote.assert_async().await;
    }

    #[test]
    fn local_encoding_mime_admission_is_independent_of_device_format_mapping() {
        for content_type in [
            None,
            Some("audio/aiff"),
            Some("audio/x-aiff"),
            Some("audio/x-aif"),
            Some(" AuDiO/X-MS-WMA ; codec=wmav2"),
            Some("audio/wma"),
            Some("audio/ac3"),
            Some("audio/x-ac3"),
            Some("audio/x-unknown"),
            Some("application/ogg; codecs=vorbis"),
            Some("APPLICATION/OCTET-STREAM; charset=binary"),
            Some("binary/octet-stream"),
        ] {
            assert!(
                local_original_content_type_is_allowed(content_type),
                "{content_type:?}"
            );
        }
        for content_type in [
            "text/html",
            "application/json",
            "application/xml",
            "text/xml",
            "image/jpeg",
            "video/mp4",
            "audio/",
            "",
        ] {
            assert!(
                !local_original_content_type_is_allowed(Some(content_type)),
                "{content_type}"
            );
        }
        for content_type in [
            "audio/aiff",
            "audio/x-ms-wma",
            "audio/ac3",
            "audio/x-unknown",
        ] {
            assert!(
                provider_audio_format(None, Some(content_type)).is_empty(),
                "shared output mapping must remain strict: {content_type}"
            );
        }
    }

    #[tokio::test]
    async fn local_encoding_original_mime_variants_commit_verified_mp3_in_both_modes() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for (fixture, content_type) in [
            ("generated-ac3-5point1.ac3", Some("audio/ac3")),
            ("generated-ac3-5point1.ac3", Some("AuDiO/X-AC3; codec=ac3")),
            ("generated-ac3-stereo.ac3", Some("application/octet-stream")),
            ("generated-ac3-mono.ac3", None),
            ("generated-pcm16.aif", Some("audio/aiff")),
            ("generated-pcm16.aif", Some("audio/x-aiff")),
            ("generated-pcm16.aif", Some(" AuDiO/X-AIF ; codec=pcm")),
            ("generated-wmav1.wma", Some("audio/wma")),
            ("generated-wmav2.wma", Some("audio/x-ms-wma")),
            ("generated-wmav2.wma", Some("AuDiO/X-MS-WMA; codec=wmav2")),
            (
                "generated-vorbis.ogg",
                Some("application/ogg; codecs=vorbis"),
            ),
            ("generated-pcm16.aif", None),
            ("generated-pcm16.aif", Some("application/octet-stream")),
            (
                "generated-pcm16.aif",
                Some("BINARY/OCTET-STREAM; charset=binary"),
            ),
            ("generated-pcm16.aif", Some("audio/x-unknown")),
        ] {
            let audio = std::fs::read(fixtures.join(fixture)).unwrap();
            for auto in [false, true] {
                let mut server = mockito::Server::new_async().await;
                let mut download = server
                    .mock("GET", "/rest/download.view")
                    .match_query(mockito::Matcher::Any)
                    .with_status(200)
                    .with_body(audio.clone());
                if let Some(content_type) = content_type {
                    download = download.with_header("content-type", content_type);
                }
                let download = download.expect(1).create_async().await;
                let remote = server
                    .mock("GET", "/rest/stream.view")
                    .match_query(mockito::Matcher::Any)
                    .expect(0)
                    .create_async()
                    .await;
                let root = tempfile::tempdir().unwrap();
                let (devices, io) = setup_provider_sync_device(root.path()).await;
                let mut item = add_item_with_provider_format(
                    "mime-original",
                    if fixture.ends_with(".ac3") {
                        "Ac3"
                    } else {
                        "aif"
                    },
                    if fixture.ends_with(".ac3") {
                        "audio/ac3"
                    } else {
                        "audio/aiff"
                    },
                    audio.len() as u64,
                );
                item.duration_seconds = 2;
                item.is_auto_fill = auto;
                let delta = SyncDelta {
                    provenance_updates: HashMap::new(),
                    blocked: vec![],
                    adds: vec![item],
                    deletes: vec![],
                    id_changes: vec![],
                    unchanged: 0,
                    playlists: vec![],
                    pity_fired_servers: vec![],
                };
                let operations = Arc::new(SyncOperationManager::new());
                let operation = unique_operation_id("local-original-mime");
                operations.create_operation(operation.clone(), 1).await;
                let (written, errors) = execute_test_provider_sync(&delta, root.path(), ProviderSyncSource {
                    local_encoding_servers: HashSet::from([String::new()]),
                    provider: subsonic_provider(server.url()), providers_by_server: HashMap::new(),
                    transcoding_profile: Some(serde_json::json!({"MaxStreamingBitrate":192000,
                        "DirectPlayProfiles":[], "TranscodingProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}]})),
                }, operations.clone(), operation.clone(), devices.clone(), io).await.unwrap();
                assert!(
                    errors.is_empty(),
                    "{fixture} {content_type:?} auto={auto}: {errors:?}"
                );
                assert_eq!(written.len(), 1, "{fixture} {content_type:?} auto={auto}");
                let output = root.path().join(&written[0].local_path);
                assert!(
                    output
                        .extension()
                        .is_some_and(|extension| extension == "mp3")
                );
                let verified = ffmpeg_next::format::input(&output).unwrap();
                assert_eq!(verified.format().name(), "mp3");
                assert_eq!(
                    verified
                        .streams()
                        .best(ffmpeg_next::media::Type::Audio)
                        .unwrap()
                        .parameters()
                        .id(),
                    ffmpeg_next::codec::Id::MP3
                );
                assert_eq!(
                    devices
                        .get_current_device()
                        .await
                        .unwrap()
                        .synced_items
                        .len(),
                    1
                );
                assert!(!operations.is_cancelled(&operation).await);
                assert!(provider_staging_dirs_for_operation(&operation).is_empty());
                download.assert_async().await;
                remote.assert_async().await;
            }
        }
    }

    #[tokio::test]
    async fn local_encoding_mime_and_native_failures_preserve_identity_policy_and_cleanup() {
        let audio = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/generated-pcm16.aif"),
        )
        .unwrap();
        for (content_type, body, native_failure) in [
            ("text/html; charset=utf-8", audio.clone(), false),
            ("application/json", audio.clone(), false),
            ("application/xml", audio.clone(), false),
            ("text/xml", audio.clone(), false),
            ("audio/aiff", b"<html>Not audio</html>".to_vec(), true),
            ("audio/x-ms-wma", br#"{"error":"Not audio"}"#.to_vec(), true),
            ("audio/ac3", b"unsupported or invalid audio".to_vec(), true),
            ("application/octet-stream", b"not audio".to_vec(), true),
        ] {
            for auto in [false, true] {
                let mut server = mockito::Server::new_async().await;
                let download = server
                    .mock("GET", "/rest/download.view")
                    .match_query(mockito::Matcher::UrlEncoded(
                        "id".into(),
                        "mime-failure".into(),
                    ))
                    .with_status(200)
                    .with_header("content-type", content_type)
                    .with_body(body.clone())
                    .expect(1)
                    .create_async()
                    .await;
                let following = server
                    .mock("GET", "/rest/download.view")
                    .match_query(mockito::Matcher::UrlEncoded(
                        "id".into(),
                        "following".into(),
                    ))
                    .with_status(200)
                    .with_header("content-type", "audio/aiff")
                    .with_body(audio.clone())
                    .expect(usize::from(auto))
                    .create_async()
                    .await;
                let remote = server
                    .mock("GET", "/rest/stream.view")
                    .match_query(mockito::Matcher::Any)
                    .expect(0)
                    .create_async()
                    .await;
                let root = tempfile::tempdir().unwrap();
                let (devices, io) = setup_provider_sync_device(root.path()).await;
                let mut item = add_item_with_provider_format(
                    "mime-failure",
                    "aif",
                    "audio/aiff",
                    body.len() as u64,
                );
                item.name = "Failed MIME fixture".into();
                item.duration_seconds = 2;
                item.is_auto_fill = auto;
                let mut adds = vec![item];
                if auto {
                    let mut item = add_item_with_provider_format(
                        "following",
                        "aif",
                        "audio/aiff",
                        audio.len() as u64,
                    );
                    item.duration_seconds = 2;
                    item.is_auto_fill = true;
                    adds.push(item);
                }
                let delta = SyncDelta {
                    provenance_updates: HashMap::new(),
                    blocked: vec![],
                    adds,
                    deletes: vec![],
                    id_changes: vec![],
                    unchanged: 0,
                    playlists: vec![],
                    pity_fired_servers: vec![],
                };
                let operations = Arc::new(SyncOperationManager::new());
                let operation = unique_operation_id("local-mime-failure");
                operations
                    .create_operation(operation.clone(), delta.adds.len())
                    .await;
                let (written, errors) = execute_test_provider_sync(&delta, root.path(), ProviderSyncSource {
                    local_encoding_servers: HashSet::from([String::new()]),
                    provider: subsonic_provider(server.url()), providers_by_server: HashMap::new(),
                    transcoding_profile: Some(serde_json::json!({"MaxStreamingBitrate":192000,
                        "DirectPlayProfiles":[], "TranscodingProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}]})),
                }, operations.clone(), operation.clone(), devices.clone(), io).await.unwrap();
                assert_eq!(
                    written.len(),
                    usize::from(auto),
                    "{content_type} auto={auto}: {errors:?}"
                );
                let manifest = devices.get_current_device().await.unwrap();
                assert_eq!(manifest.synced_items.len(), usize::from(auto));
                assert!(
                    manifest
                        .synced_items
                        .iter()
                        .all(|item| item.jellyfin_id != "mime-failure")
                );
                assert_eq!(operations.is_cancelled(&operation).await, !auto);
                let op = operations.get_operation(&operation).await.unwrap();
                let message = if auto {
                    assert!(errors.is_empty());
                    assert_eq!(
                        op.files_completed, 2,
                        "failed Auto-Fill item must not stop the following track"
                    );
                    assert_eq!(op.warnings.len(), 1);
                    &op.warnings[0]
                } else {
                    assert_eq!(errors.len(), 1);
                    assert_eq!(errors[0].filename, "Failed MIME fixture");
                    assert_eq!(errors[0].jellyfin_id, "mime-failure");
                    &errors[0].error_message
                };
                if native_failure {
                    assert!(
                        message.contains(
                            "Local encoding failed for 'Failed MIME fixture' (mime-failure)"
                        ),
                        "{message}"
                    );
                    assert!(message.contains("Cannot open original audio"), "{message}");
                } else {
                    assert!(
                        message.contains("unrecognized non-audio content type"),
                        "{message}"
                    );
                    assert!(message.contains(content_type), "{message}");
                }
                assert!(provider_staging_dirs_for_operation(&operation).is_empty());
                download.assert_async().await;
                following.assert_async().await;
                remote.assert_async().await;
            }
        }
    }

    #[tokio::test]
    async fn local_encoding_mixed_servers_preserves_each_captured_route() {
        let mut local = mockito::Server::new_async().await;
        let mut remote = mockito::Server::new_async().await;
        let fixture = tempfile::tempdir().unwrap();
        let wav = fixture.path().join("source.wav");
        crate::transcoding::local::tests::wav(&wav, 2);
        let audio = std::fs::read(&wav).unwrap();
        let mp3 = fixture.path().join("server.mp3");
        crate::transcoding::local::encode(
            &wav,
            &mp3,
            &TranscodeProfile {
                container: Some("mp3".into()),
                audio_codec: Some("mp3".into()),
                max_bitrate_kbps: Some(192),
                ..Default::default()
            },
            &AtomicBool::new(false),
            4 * 1024 * 1024,
        )
        .unwrap();
        let original = local
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "audio/wav")
            .with_body(audio.clone())
            .expect(1)
            .create_async()
            .await;
        let encoded = remote
            .mock("GET", "/rest/stream.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "audio/mpeg")
            .with_body(std::fs::read(mp3).unwrap())
            .expect(1)
            .create_async()
            .await;
        let mut first =
            add_item_with_provider_format("local-track", "wav", "audio/wav", audio.len() as u64);
        first.duration_seconds = 2;
        first.server_id = Some("local-portable".into());
        let mut second = first.clone();
        second.jellyfin_id = "remote-track".into();
        second.name = "Remote track".into();
        second.server_id = Some("remote-portable".into());
        let delta = SyncDelta {
            provenance_updates: HashMap::new(),
            blocked: vec![],
            adds: vec![first, second],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };
        let root = tempfile::tempdir().unwrap();
        let (devices, io) = setup_provider_sync_device(root.path()).await;
        let operations = Arc::new(SyncOperationManager::new());
        let id = unique_operation_id("mixed-local");
        operations.create_operation(id.clone(), 2).await;
        let local_provider = subsonic_provider(local.url());
        let remote_provider = subsonic_provider(remote.url());
        let(written,errors)=execute_test_provider_sync(&delta,root.path(),ProviderSyncSource{local_encoding_servers:HashSet::from(["local-portable".into()]),provider:remote_provider.clone(),transcoding_profile:Some(serde_json::json!({"MaxStreamingBitrate":192000,"DirectPlayProfiles":[],"TranscodingProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}]})),providers_by_server:HashMap::from([("local-portable".into(),local_provider),("remote-portable".into(),remote_provider)])},operations,id,devices,io).await.unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(written.len(), 2);
        original.assert_async().await;
        encoded.assert_async().await;
    }

    #[tokio::test]
    async fn local_encoding_recovered_tracks_write_once_with_warnings_in_both_modes() {
        let fixture = tempfile::tempdir().unwrap();
        let audio = crate::transcoding::local::tests::damaged_mp3(fixture.path(), &[60]);
        for auto in [false, true] {
            let mut server = mockito::Server::new_async().await;
            let original = server
                .mock("GET", "/rest/download.view")
                .match_query(mockito::Matcher::Any)
                .with_status(200)
                .with_header("content-type", "audio/mpeg")
                .with_body(audio.clone())
                .expect(1)
                .create_async()
                .await;
            let root = tempfile::tempdir().unwrap();
            let (devices, io) = setup_provider_sync_device(root.path()).await;
            let mut item =
                add_item_with_provider_format("recovered", "mp3", "audio/mpeg", audio.len() as u64);
            item.name = "Recovered fixture".into();
            item.duration_seconds = 4;
            item.is_auto_fill = auto;
            let delta = SyncDelta {
                provenance_updates: HashMap::new(),
                blocked: vec![],
                adds: vec![item],
                deletes: vec![],
                id_changes: vec![],
                unchanged: 0,
                playlists: vec![],
                pity_fired_servers: vec![],
            };
            let operations = Arc::new(SyncOperationManager::new());
            let operation = unique_operation_id("local-recovery");
            operations.create_operation(operation.clone(), 1).await;
            let (written, errors) = execute_test_provider_sync(&delta, root.path(), ProviderSyncSource {
                local_encoding_servers: HashSet::from([String::new()]),
                provider: subsonic_provider(server.url()), providers_by_server: HashMap::new(),
                transcoding_profile: Some(serde_json::json!({"MaxStreamingBitrate":192000,
                    "DirectPlayProfiles":[],"TranscodingProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}]})),
            }, operations.clone(), operation.clone(), devices.clone(), io).await.unwrap();
            assert!(errors.is_empty(), "{errors:?}");
            assert_eq!(written.len(), 1);
            assert_eq!(
                devices
                    .get_current_device()
                    .await
                    .unwrap()
                    .synced_items
                    .len(),
                1
            );
            assert!(!operations.is_cancelled(&operation).await);
            let op = operations.get_operation(&operation).await.unwrap();
            assert_eq!(
                op.files_completed, 1,
                "recovery must not count a skipped track"
            );
            assert!(op.errors.is_empty());
            assert_eq!(op.warnings.len(), 1);
            assert!(op.warnings[0].contains("Recovered fixture"));
            assert!(op.warnings[0].contains("damaged audio"));
            assert!(provider_staging_dirs_for_operation(&operation).is_empty());
            original.assert_async().await;
        }
    }

    #[tokio::test]
    async fn local_encoding_original_failures_preserve_manual_and_autofill_policy() {
        for auto in [false, true] {
            for status in [404, 200, 0] {
                let mut server = mockito::Server::new_async().await;
                let original = server
                    .mock("GET", "/rest/download.view")
                    .match_query(mockito::Matcher::Any)
                    .with_status(if status == 0 { 404 } else { status })
                    .with_header("content-type", "text/html")
                    .with_body("<html>Unavailable</html>")
                    .expect(if status == 0 { 0 } else { 1 })
                    .create_async()
                    .await;
                let remote = server
                    .mock("GET", "/rest/stream.view")
                    .match_query(mockito::Matcher::Any)
                    .expect(0)
                    .create_async()
                    .await;
                let root = tempfile::tempdir().unwrap();
                let (devices, io) = setup_provider_sync_device(root.path()).await;
                let mut item = add_item_with_provider_format("missing", "wav", "audio/wav", 100);
                item.duration_seconds = 2;
                item.is_auto_fill = auto;
                let delta = SyncDelta {
                    provenance_updates: HashMap::new(),
                    blocked: vec![],
                    adds: vec![item],
                    deletes: vec![],
                    id_changes: vec![],
                    unchanged: 0,
                    playlists: vec![],
                    pity_fired_servers: vec![],
                };
                let operations = Arc::new(SyncOperationManager::new());
                let operation = unique_operation_id("local-original-failure");
                operations.create_operation(operation.clone(), 1).await;
                let(written,errors)=execute_test_provider_sync(&delta,root.path(),ProviderSyncSource{local_encoding_servers:HashSet::from([String::new()]),provider:if status==0 {Arc::new(crate::providers::jellyfin::JellyfinProvider::new(crate::api::JellyfinClient::new(),"not-a-url","token","user"))} else {subsonic_provider(server.url())},transcoding_profile:Some(serde_json::json!({"MaxStreamingBitrate":192000,"DirectPlayProfiles":[],"TranscodingProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}]})),providers_by_server:HashMap::new()},operations.clone(),operation.clone(),devices.clone(),io).await.unwrap();
                assert!(written.is_empty());
                assert!(
                    devices
                        .get_current_device()
                        .await
                        .unwrap()
                        .synced_items
                        .is_empty()
                );
                assert_eq!(
                    errors.is_empty(),
                    auto,
                    "auto={auto} status={status}: {errors:?}"
                );
                assert_eq!(operations.is_cancelled(&operation).await, !auto);
                if auto {
                    assert_eq!(
                        operations
                            .get_operation(&operation)
                            .await
                            .unwrap()
                            .files_completed,
                        1
                    );
                    assert!(
                        operations
                            .warning_journal(&operation)
                            .unwrap()
                            .count
                            .load(Ordering::Acquire)
                            > 0
                    );
                }
                original.assert_async().await;
                remote.assert_async().await;
            }
        }
    }

    #[tokio::test]
    async fn local_encoding_unknown_lossless_properties_share_budget_without_fabricated_maxima() {
        let mut server = mockito::Server::new_async().await;
        let fixture = tempfile::tempdir().unwrap();
        let wav = fixture.path().join("source.wav");
        crate::transcoding::local::tests::wav(&wav, 2);
        let audio = std::fs::read(wav).unwrap();
        let original = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "audio/wav")
            .with_body(audio)
            .expect(2)
            .create_async()
            .await;
        let mut first = add_item_with_provider_format(
            "unknown-one",
            "wav",
            "audio/wav",
            3 * 1024 * 1024 * 1024,
        );
        first.duration_seconds = 300;
        let mut second = first.clone();
        second.jellyfin_id = "unknown-two".into();
        second.name = "Second unknown".into();
        let delta = SyncDelta {
            provenance_updates: HashMap::new(),
            blocked: vec![],
            adds: vec![first, second],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };
        let root = tempfile::tempdir().unwrap();
        let (devices, io) = setup_provider_sync_device(root.path()).await;
        let operations = Arc::new(SyncOperationManager::new());
        let operation = unique_operation_id("unknown-lossless");
        operations.create_operation(operation.clone(), 2).await;
        let job = execute_test_provider_sync(
            &delta,
            root.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::from([String::new()]),
                provider: subsonic_provider(server.url()),
                transcoding_profile: Some(
                    serde_json::json!({"DirectPlayProfiles":[],"TranscodingProfiles":[{"Type":"Audio","Container":"flac","AudioCodec":"flac"}]}),
                ),
                providers_by_server: HashMap::new(),
            },
            operations,
            operation.clone(),
            devices,
            io,
        );
        let (written, errors) = tokio::time::timeout(Duration::from_secs(20), job)
            .await
            .expect("full-budget original/output reservations must drain")
            .unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(written.len(), 2);
        assert!(written.iter().all(|i| i.local_path.ends_with(".flac")));
        assert!(provider_staging_dirs_for_operation(&operation).is_empty());
        original.assert_async().await;
    }

    /// Controlled loopback + temporary MSC throughput benchmark. It measures the
    /// full download/encode/write pipeline without claiming real-device performance.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "explicit CPU throughput benchmark; run local_encoding_throughput_benchmark -- --ignored --nocapture"]
    async fn local_encoding_throughput_benchmark() {
        let mut server = mockito::Server::new_async().await;
        let fixture = tempfile::tempdir().unwrap();
        let wav = fixture.path().join("benchmark.wav");
        crate::transcoding::local::tests::wav(&wav, 30);
        let audio = std::fs::read(wav).unwrap();
        let download = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "audio/wav")
            .with_body(audio.clone())
            .expect(96)
            .create_async()
            .await;
        for (codec, container) in [("mp3", "mp3"), ("aac", "m4a"), ("flac", "flac")] {
            for workers in [1, 2, 4, 0] {
                let root = tempfile::tempdir().unwrap();
                let (devices, io) = setup_provider_sync_device(root.path()).await;
                let mut adds = Vec::new();
                for index in 0..8 {
                    let mut item = add_item_with_provider_format(
                        &format!("bench-{index}"),
                        "wav",
                        "audio/wav",
                        audio.len() as u64,
                    );
                    item.duration_seconds = 30;
                    adds.push(item);
                }
                let delta = SyncDelta {
                    provenance_updates: HashMap::new(),
                    blocked: vec![],
                    adds,
                    deletes: vec![],
                    id_changes: vec![],
                    unchanged: 0,
                    playlists: vec![],
                    pity_fired_servers: vec![],
                };
                let manifest = devices.get_current_device().await.unwrap();
                let plan = crate::sync_plan::SyncPlan::from_delta(delta, &manifest).unwrap();
                let target = SyncTarget {
                    path: root.path().into(),
                    manifest,
                    observation: devices.get_selected_sync_target().await.unwrap().3,
                    io,
                };
                let operations = Arc::new(SyncOperationManager::new());
                let operation = unique_operation_id("encoding-benchmark");
                operations.create_operation(operation.clone(), 8).await;
                let started = std::time::Instant::now();
                let(written,errors)=execute_plan_sync_with_settings(&plan,&target,ProviderSyncSource{local_encoding_servers:HashSet::from([String::new()]),provider:subsonic_provider(server.url()),transcoding_profile:Some(serde_json::json!({"MaxStreamingBitrate":192000,"MaxAudioChannels":2,"MaxAudioSampleRate":44100,"MaxAudioBitDepth":16,"DirectPlayProfiles":[],"TranscodingProfiles":[{"Type":"Audio","Container":container,"AudioCodec":codec}]})),providers_by_server:HashMap::new()},operations,operation,devices,None,crate::sync_performance::SyncPerformance{local_encoding_workers:workers,..Default::default()}).await.unwrap();
                assert!(errors.is_empty(), "{errors:?}");
                assert_eq!(written, 8);
                println!(
                    "SYNC_ENCODING_BENCH codec={codec} workers={workers} audio_seconds=240 elapsed_seconds={:.3} audio_seconds_per_second={:.1}",
                    started.elapsed().as_secs_f64(),
                    240.0 / started.elapsed().as_secs_f64()
                );
            }
        }
        download.assert_async().await;
    }

    #[test]
    fn provider_sync_staging_path_component_bounds_long_values() {
        let component = provider_sync_staging_path_component(&"x".repeat(512));

        assert_eq!(component.len(), MAX_PROVIDER_STAGING_COMPONENT_CHARS);
        assert!(
            component
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        );
    }

    pub(super) fn provider_staging_dirs_for_operation(operation_id: &str) -> Vec<std::path::PathBuf> {
        let prefix = provider_sync_staging_prefix(operation_id);
        std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&prefix))
            })
            .collect()
    }

    fn provider_staged_files_for_operation(operation_id: &str) -> Vec<std::path::PathBuf> {
        provider_staging_dirs_for_operation(operation_id)
            .into_iter()
            .flat_map(|dir| {
                std::fs::read_dir(dir)
                    .into_iter()
                    .flat_map(|entries| entries.filter_map(|entry| entry.ok().map(|e| e.path())))
            })
            .collect()
    }

    // These tests assert ordering and bounded capacity, not disk/network speed.
    // Leave loaded parallel runners time to reach their explicit progress gates.
    const PIPELINE_TEST_PROGRESS_TIMEOUT: Duration = Duration::from_secs(30);

    async fn wait_for_provider_staged_files(
        operation_id: &str,
        min_count: usize,
    ) -> Vec<std::path::PathBuf> {
        let deadline = std::time::Instant::now() + PIPELINE_TEST_PROGRESS_TIMEOUT;
        loop {
            let files = provider_staged_files_for_operation(operation_id);
            if files.len() >= min_count || std::time::Instant::now() >= deadline {
                return files;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    struct BlockingFirstWriteDeviceIo {
        inner: Arc<dyn crate::device_io::DeviceIO>,
        trace: std::sync::Mutex<Vec<&'static str>>,
        writes: std::sync::atomic::AtomicUsize,
        manifest_writes: std::sync::atomic::AtomicUsize,
        copy_buffer: std::sync::atomic::AtomicUsize,
        block_at_write: std::sync::atomic::AtomicUsize,
        fail_first: AtomicBool,
        fail_all: AtomicBool,
        fail_writes_after: std::sync::atomic::AtomicUsize,
        reports_truncated_audio_success: AtomicBool,
        refused_delete: std::sync::Mutex<Option<String>>,
        first_write_started: Notify,
        release_first_write: Notify,
        block_artwork: AtomicBool,
        fail_after_artwork_publication: AtomicBool,
        artwork_started: Notify,
        release_artwork: Notify,
    }

    pub(crate) fn fail_audio_writes_after(
        inner: Arc<dyn crate::device_io::DeviceIO>,
        completed: usize,
    ) -> Arc<dyn crate::device_io::DeviceIO> {
        let io = BlockingFirstWriteDeviceIo::new(inner);
        io.block_at_write.store(usize::MAX, Ordering::SeqCst);
        io.fail_writes_after.store(completed, Ordering::SeqCst);
        io
    }

    pub(crate) fn report_truncated_audio_write_success(
        inner: Arc<dyn crate::device_io::DeviceIO>,
    ) -> Arc<dyn crate::device_io::DeviceIO> {
        let io = BlockingFirstWriteDeviceIo::new(inner);
        io.reports_truncated_audio_success.store(true, Ordering::SeqCst);
        io
    }

    impl std::fmt::Debug for BlockingFirstWriteDeviceIo {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("BlockingFirstWriteDeviceIo").finish()
        }
    }

    impl BlockingFirstWriteDeviceIo {
        fn new(inner: Arc<dyn crate::device_io::DeviceIO>) -> Arc<Self> {
            Arc::new(Self {
                inner,
                trace: std::sync::Mutex::new(Vec::new()),
                writes: std::sync::atomic::AtomicUsize::new(0),
                manifest_writes: std::sync::atomic::AtomicUsize::new(0),
                copy_buffer: std::sync::atomic::AtomicUsize::new(0),
                block_at_write: std::sync::atomic::AtomicUsize::new(0),
                fail_first: AtomicBool::new(false),
                fail_all: AtomicBool::new(false),
                fail_writes_after: std::sync::atomic::AtomicUsize::new(usize::MAX),
                reports_truncated_audio_success: AtomicBool::new(false),
                refused_delete: std::sync::Mutex::new(None),
                first_write_started: Notify::new(),
                release_first_write: Notify::new(),
                block_artwork: AtomicBool::new(false),
                fail_after_artwork_publication: AtomicBool::new(false),
                artwork_started: Notify::new(),
                release_artwork: Notify::new(),
            })
        }

        async fn wait_for_first_write(&self) -> bool {
            tokio::time::timeout(PIPELINE_TEST_PROGRESS_TIMEOUT, self.first_write_started.notified())
                .await
                .is_ok()
        }

        fn release_first_write(&self) {
            self.release_first_write.notify_one();
        }
    }

    #[tokio::test]
    async fn inline_artwork_excludes_deleted_competing_candidates() {
        let mut server = mockito::Server::new_async().await;
        let download = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "audio/mpeg")
            .with_body(vec![1_u8, 2, 3, 4])
            .expect(1)
            .create_async()
            .await;
        let old = server
            .mock("GET", "/rest/getAlbum.view")
            .match_query(mockito::Matcher::UrlEncoded("id".into(), "a-old".into()))
            .expect(0)
            .create_async()
            .await;
        let current = server.mock("GET", "/rest/getAlbum.view").match_query(mockito::Matcher::UrlEncoded("id".into(), "z-new".into()))
            .with_status(200).with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1","album":{"id":"z-new","name":"One","coverArt":"cover","song":[]}}}"#)
            .expect(1).create_async().await;
        let mut jpeg = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(20, 10)
            .write_to(&mut jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        let cover = server
            .mock("GET", "/rest/getCoverArt.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_body(jpeg.get_ref())
            .expect(1)
            .create_async()
            .await;
        let root = tempfile::tempdir().unwrap();
        let (devices, io) = setup_provider_sync_device(root.path()).await;
        std::fs::create_dir_all(root.path().join("Music/Artist/One")).unwrap();
        let old_path = "Music/Artist/One/old.mp3";
        std::fs::write(root.path().join(old_path), b"old").unwrap();
        std::fs::write(root.path().join("Music/Artist/folder.jpg"), jpeg.get_ref()).unwrap();
        devices
            .update_manifest(|manifest| {
                manifest.folder_artwork.enabled = true;
                manifest.folder_artwork_records.insert(
                    "Music/Artist".into(),
                    crate::device::FolderArtworkRecord {
                        jpeg_hash: Some(blake3::hash(jpeg.get_ref()).to_hex().to_string()),
                        ..Default::default()
                    },
                );
                let mut item = make_synced_item("old-track", "Old", Some("One"), Some("Artist"));
                item.local_path = old_path.into();
                item.provider_album_id = Some("a-old".into());
                manifest.synced_items.push(item);
            })
            .await
            .unwrap();
        let mut add = add_item_with_provider_format("new-track", "mp3", "audio/mpeg", 4);
        add.album = Some("One".into());
        add.provider_album_id = Some("z-new".into());
        let delta = SyncDelta {
            adds: vec![add],
            deletes: vec![SyncDeleteItem {
                jellyfin_id: "old-track".into(),
                local_path: old_path.into(),
                name: "Old".into(),
                reason_code: None,
                reason: None,
            }],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            blocked: vec![],
            provenance_updates: HashMap::new(),
            pity_fired_servers: vec![],
        };
        let operations = Arc::new(SyncOperationManager::new());
        let operation = unique_operation_id("artwork-delete-candidate");
        operations.create_operation(operation.clone(), 2).await;
        let (written, errors) = execute_test_provider_sync(
            &delta,
            root.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider(server.url()),
                transcoding_profile: Some(rockbox_direct_profile()),
                providers_by_server: HashMap::new(),
            },
            operations.clone(),
            operation.clone(),
            devices.clone(),
            io,
        )
        .await
        .unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(written.len(), 1);
        assert!(
            operations
                .get_operation(&operation)
                .await
                .unwrap()
                .warnings
                .is_empty()
        );
        assert_eq!(
            devices
                .get_current_device()
                .await
                .unwrap()
                .folder_artwork_records["Music/Artist/One"]
                .source
                .as_ref()
                .unwrap()
                .entity_id,
            "z-new"
        );
        old.assert_async().await;
        current.assert_async().await;
        download.assert_async().await;
        cover.assert_async().await;
    }

    #[tokio::test]
    async fn artwork_runs_before_next_audio_write_and_final_progress_including_full_sync() {
        let mut server = mockito::Server::new_async().await;
        let download = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "audio/mpeg")
            .with_body(vec![1_u8, 2, 3, 4])
            .expect(4)
            .create_async()
            .await;
        let mut image = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(20, 10)
            .write_to(&mut image, image::ImageFormat::Jpeg)
            .unwrap();
        let cover = server
            .mock("GET", "/rest/getCoverArt.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_body(image.into_inner())
            .expect(6)
            .create_async()
            .await;
        let root = tempfile::tempdir().unwrap();
        let (devices, io) = setup_provider_sync_device(root.path()).await;
        devices
            .update_manifest(|manifest| {
                manifest.folder_artwork.enabled = true;
                for folder in ["Music/Artist", "Music/Artist/One", "Music/Artist/Two"] {
                    manifest.folder_artwork_records.insert(
                        folder.into(),
                        crate::device::FolderArtworkRecord {
                            source: Some(crate::device::FolderArtworkSource {
                                server_id: None,
                                entity_id: folder.into(),
                                artist: folder == "Music/Artist",
                                cover_id: Some("cover".into()),
                            }),
                            ..Default::default()
                        },
                    );
                }
            })
            .await
            .unwrap();
        for round in 0..2 {
            let trace = BlockingFirstWriteDeviceIo::new(io.clone());
            trace.block_artwork.store(true, Ordering::SeqCst);
            trace.release_first_write();
            let operations = Arc::new(SyncOperationManager::new());
            let operation = unique_operation_id("inline-artwork");
            operations.create_operation(operation.clone(), 2).await;
            let adds = ["One", "Two"]
                .into_iter()
                .map(|album| {
                    let mut add = add_item_with_provider_format(album, "mp3", "audio/mpeg", 4);
                    add.album = Some(album.into());
                    add.reason_code = Some(
                        if round == 0 {
                            "new-selection"
                        } else {
                            "force-sync"
                        }
                        .into(),
                    );
                    add
                })
                .collect();
            let delta = SyncDelta {
                adds,
                deletes: vec![],
                id_changes: vec![],
                unchanged: 0,
                playlists: vec![],
                blocked: vec![],
                provenance_updates: HashMap::new(),
                pity_fired_servers: vec![],
            };
            let source = ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider(server.url()),
                transcoding_profile: Some(rockbox_direct_profile()),
                providers_by_server: HashMap::new(),
            };
            let job = {
                let root = root.path().to_owned();
                let operations = operations.clone();
                let operation = operation.clone();
                let devices = devices.clone();
                let trace = trace.clone();
                tokio::spawn(async move {
                    execute_test_provider_sync(
                        &delta, &root, source, operations, operation, devices, trace,
                    )
                    .await
                })
            };
            for (artwork_index, completed) in [0, 0, 1].into_iter().enumerate() {
                tokio::time::timeout(Duration::from_secs(10), trace.artwork_started.notified())
                    .await
                    .unwrap();
                let progress = operations.get_operation(&operation).await.unwrap();
                assert_eq!(
                    progress.files_completed, completed,
                    "round {round}, artwork {artwork_index}"
                );
                assert_eq!(progress.bytes_transferred, completed as u64 * 4);
                assert_eq!(
                    trace.writes.load(Ordering::SeqCst),
                    completed + 1,
                    "artwork must precede the next audio write"
                );
                assert_eq!(
                    devices
                        .get_current_device()
                        .await
                        .unwrap()
                        .synced_items
                        .len(),
                    if round == 0 { completed + 1 } else { 2 },
                    "audio must already be checkpointed"
                );
                trace.release_artwork.notify_one();
            }
            let (written, errors) = tokio::time::timeout(Duration::from_secs(10), job)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(errors.is_empty(), "{errors:?}");
            assert_eq!(written.len(), 2);
            let progress = operations.get_operation(&operation).await.unwrap();
            assert_eq!(progress.files_completed, 2);
            assert_eq!(progress.bytes_transferred, 8);
            assert!(progress.warnings.is_empty(), "{:?}", progress.warnings);
            let manifest = devices.get_current_device().await.unwrap();
            assert_eq!(manifest.folder_artwork_records.len(), 3);
            for folder in manifest.folder_artwork_records.keys() {
                // A full sync re-copies retained tracks and repairs missing owned images.
                std::fs::remove_file(root.path().join(folder).join("folder.jpg")).unwrap();
            }
        }
        download.assert_async().await;
        cover.assert_async().await;
    }

    #[tokio::test(start_paused = true)]
    async fn pipeline_write_gate_tolerates_slow_start_and_early_release() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.flac");
        std::fs::write(&source, b"audio").unwrap();
        std::fs::create_dir(dir.path().join("Music")).unwrap();
        let io = BlockingFirstWriteDeviceIo::new(Arc::new(crate::device_io::MscBackend::new(dir.path().into())));
        // The release can arrive before the writer reaches its gate. Keep it
        // pending instead of requiring the two test tasks to run in lockstep.
        io.release_first_write();
        let writer = Arc::clone(&io);
        let task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            crate::device_io::DeviceIO::write_with_verify_from_path(writer.as_ref(), "Music/Track.flac", &source).await
        });
        assert!(io.wait_for_first_write().await, "slow startup must not be mistaken for a pipeline deadlock");
        // The filesystem uses real blocking workers; restore real time before
        // waiting for its I/O completion rather than auto-advancing past it.
        tokio::time::resume();
        tokio::time::timeout(PIPELINE_TEST_PROGRESS_TIMEOUT, task).await
            .expect("the early release must let the writer finish").unwrap().unwrap();
        assert_eq!(std::fs::read(dir.path().join("Music/Track.flac")).unwrap(), b"audio");
    }

    #[async_trait::async_trait]
    impl crate::device_io::DeviceIO for BlockingFirstWriteDeviceIo {
        async fn folder_identity(&self, path: &str) -> anyhow::Result<Option<String>> {
            self.inner.folder_identity(path).await
        }

        async fn publish_artwork(&self, path: &str, bytes: &[u8]) -> anyhow::Result<()> {
            if self.block_artwork.load(Ordering::SeqCst) {
                self.artwork_started.notify_one();
                self.release_artwork.notified().await;
            }
            self.inner.publish_artwork(path, bytes).await?;
            anyhow::ensure!(
                !self.fail_after_artwork_publication.load(Ordering::SeqCst),
                "injected interruption after sidecar publication"
            );
            Ok(())
        }

        async fn begin_sync_job(&self) -> anyhow::Result<()> {
            self.inner.begin_sync_job().await
        }

        async fn read_file(&self, path: &str) -> anyhow::Result<Vec<u8>> {
            self.inner.read_file(path).await
        }

        async fn write_file(&self, path: &str, data: &[u8]) -> anyhow::Result<()> {
            self.inner.write_file(path, data).await
        }

        async fn write_with_verify(&self, path: &str, data: &[u8]) -> anyhow::Result<()> {
            if path == ".hifimule.json.zst" {
                let result = self.inner.write_with_verify(path, data).await;
                if result.is_ok() {
                    self.manifest_writes.fetch_add(1, Ordering::SeqCst);
                }
                return result;
            }
            if self
                .writes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                == self.block_at_write.load(Ordering::SeqCst)
            {
                self.first_write_started.notify_one();
                self.release_first_write.notified().await;
            }
            self.inner.write_with_verify(path, data).await
        }

        async fn write_with_verify_from_path(
            &self,
            path: &str,
            source: &std::path::Path,
        ) -> anyhow::Result<()> {
            if self.reports_truncated_audio_success.load(Ordering::SeqCst) {
                return self.inner.write_with_verify(path, b"truncated audio").await;
            }
            let index = self.writes.fetch_add(1, Ordering::SeqCst);
            if self.fail_all.load(Ordering::SeqCst) || index >= self.fail_writes_after.load(Ordering::SeqCst) {
                anyhow::bail!("injected persistent path write failure");
            }
            if index == self.block_at_write.load(Ordering::SeqCst)
            {
                if self.fail_first.swap(false, Ordering::SeqCst) {
                    anyhow::bail!("injected path write failure");
                }
                self.first_write_started.notify_one();
                self.release_first_write.notified().await;
            }
            let result = self.inner.write_with_verify_from_path(path, source).await;
            if result.is_ok() {
                self.trace.lock().unwrap().push("write");
            }
            result
        }

        async fn write_with_verify_from_path_with_buffer(
            &self,
            path: &str,
            source: &Path,
            buffer: usize,
        ) -> anyhow::Result<()> {
            self.copy_buffer.store(buffer, Ordering::SeqCst);
            self.write_with_verify_from_path(path, source).await
        }

        async fn delete_file(&self, path: &str) -> anyhow::Result<()> {
            self.trace.lock().unwrap().push("delete");
            if self.refused_delete.lock().unwrap().as_deref() == Some(path) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected delete refusal",
                )
                .into());
            }
            self.inner.delete_file(path).await
        }

        async fn list_files(&self, path: &str) -> anyhow::Result<Vec<crate::device_io::FileEntry>> {
            self.inner.list_files(path).await
        }

        async fn free_space(&self) -> anyhow::Result<u64> {
            self.inner.free_space().await
        }

        async fn ensure_dir(&self, path: &str) -> anyhow::Result<()> {
            self.inner.ensure_dir(path).await
        }

        async fn cleanup_empty_subdirs(&self, path: &str) -> anyhow::Result<()> {
            self.inner.cleanup_empty_subdirs(path).await
        }

        async fn take_warnings(&self) -> Vec<String> {
            self.inner.take_warnings().await
        }

        async fn end_sync_job(&self) -> anyhow::Result<()> {
            self.inner.end_sync_job().await
        }

        fn write_verifies_internally(&self) -> bool {
            self.reports_truncated_audio_success.load(Ordering::SeqCst)
                || self.inner.write_verifies_internally()
        }

        fn preferred_audio_container(&self) -> Option<&'static str> {
            self.inner.preferred_audio_container()
        }
    }

    #[tokio::test]
    async fn sync_checkpoint_large_provenance_flip_preserves_tracks_and_batches_updates() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, io) = setup_provider_sync_device(dir.path()).await;
        let mut items: Vec<_> = (0..1201)
            .rev()
            .map(|i| {
                make_synced_item(
                    &format!("origin-{i}"),
                    &format!("Track {i}"),
                    Some("Album"),
                    Some("Artist"),
                )
            })
            .collect();
        items.push(make_synced_item(
            "origin-0",
            "Imported duplicate",
            None,
            None,
        ));
        for i in 0..999 {
            let mut unchanged =
                make_synced_item(&format!("already-fill-{i}"), "Already fill", None, None);
            unchanged.is_auto_fill = true;
            items.push(unchanged);
        }
        manager
            .update_manifest(|manifest| {
                manifest.synced_items = items.clone();
                manifest.dirty = true;
            })
            .await
            .unwrap();
        let tracing = BlockingFirstWriteDeviceIo::new(io);
        let operations = Arc::new(SyncOperationManager::new());
        let operation_id = unique_operation_id("provenance-flip");
        operations.create_operation(operation_id.clone(), 0).await;
        let delta = SyncDelta {
            provenance_updates: items
                .iter()
                .map(|item| (item.jellyfin_id.clone(), true))
                .collect(),
            blocked: vec![],
            adds: vec![],
            deletes: vec![],
            id_changes: vec![],
            unchanged: items.len(),
            playlists: vec![],
            pity_fired_servers: vec![],
        };
        let (_, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider("http://127.0.0.1:9".into()),
                transcoding_profile: Some(rockbox_direct_profile()),
                providers_by_server: HashMap::new(),
            },
            operations,
            operation_id,
            manager,
            tracing.clone(),
        )
        .await
        .unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        let durable: DeviceManifest =
            crate::device::manifest_codec::decode_test_manifest(&std::fs::read(dir.path().join(".hifimule.json.zst")).unwrap())
                .unwrap();
        assert_eq!(durable.synced_items.len(), items.len());
        for (actual, original) in durable.synced_items.iter().zip(items) {
            assert!(actual.is_auto_fill);
            assert_eq!(actual.jellyfin_id, original.jellyfin_id);
            assert_eq!(actual.local_path, original.local_path);
            assert_eq!(actual.size_bytes, original.size_bytes);
        }
        assert_eq!(
            tracing.manifest_writes.load(Ordering::SeqCst),
            2,
            "1 count checkpoints and one final flush"
        );
    }

    #[tokio::test]
    async fn test_execute_provider_sync_downloads_jellyfin_track() {
        let audio: Vec<u8> = (0..2_500_000).map(|index| (index % 251) as u8).collect();
        let mut server = mockito::Server::new_async().await;
        let _stream = server
            .mock("GET", "/Items/song-jellyfin/Download")
            .match_query(mockito::Matcher::UrlEncoded(
                "ApiKey".into(),
                "token".into(),
            ))
            .with_status(200)
            .with_header("content-type", "audio/flac")
            .with_body(audio.clone())
            .expect(1)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        let operation_manager = Arc::new(SyncOperationManager::new());
        let operation_id = "op-jellyfin-provider".to_string();
        operation_manager
            .create_operation(operation_id.clone(), 1)
            .await;
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![add_item_with_provider_format(
                "song-jellyfin",
                "flac",
                "audio/flac",
                99,
            )],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let (synced, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: Arc::new(crate::providers::jellyfin::JellyfinProvider::new(
                    crate::api::JellyfinClient::new(),
                    server.url(),
                    "token",
                    "user",
                )),
                transcoding_profile: None,
                providers_by_server: std::collections::HashMap::new(),
            },
            operation_manager,
            operation_id,
            Arc::clone(&manager),
            device_io,
        )
        .await
        .unwrap();

        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(synced.len(), 1);
        assert_eq!(synced[0].size_bytes, audio.len() as u64);
        assert_eq!(
            tokio::fs::read(dir.path().join(&synced[0].local_path))
                .await
                .unwrap(),
            audio
        );
    }

    async fn setup_whole_device_sync(
        root: &Path,
        items: Vec<crate::device::SyncedItem>,
    ) -> (Arc<crate::device::DeviceManager>, Arc<dyn crate::device_io::DeviceIO>) {
        let (manager, io) = setup_provider_sync_device(root).await;
        // This is what device setup stores when the music folder is left empty.
        manager.update_manifest(|m| {
            m.managed_paths.clear();
            m.synced_items = items;
        }).await.unwrap();
        (manager, io)
    }

    async fn sync_whole_device(
        root: &Path,
        manager: Arc<crate::device::DeviceManager>,
        io: Arc<dyn crate::device_io::DeviceIO>,
        adds: Vec<SyncAddItem>,
        deletes: Vec<SyncDeleteItem>,
    ) -> (Vec<crate::device::SyncedItem>, Vec<SyncFileError>) {
        let mut server = mockito::Server::new_async().await;
        let _downloads = server.mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::Any).with_status(200)
            .with_header("content-type", "application/octet-stream")
            .with_body(b"new!").create_async().await;
        let delta = SyncDelta {
            provenance_updates: Default::default(), blocked: vec![], adds, deletes,
            id_changes: vec![], unchanged: 0, playlists: vec![], pity_fired_servers: vec![],
        };
        execute_test_provider_sync(&delta, root, ProviderSyncSource {
            local_encoding_servers: HashSet::new(), provider: subsonic_provider(server.url()),
            transcoding_profile: None, providers_by_server: Default::default(),
        }, Arc::new(SyncOperationManager::new()), unique_operation_id("whole-device"), manager, io)
            .await.unwrap()
    }

    #[tokio::test]
    async fn empty_music_folder_syncs_to_device_root() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, io) = setup_whole_device_sync(dir.path(), vec![]).await;
        let (synced, errors) = sync_whole_device(dir.path(), manager, io,
            vec![add_item_with_provider_format("song", "flac", "audio/flac", 4)], vec![]).await;
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(synced[0].local_path, "Artist/Album/1-00 Track song.flac");
        assert_eq!(std::fs::read(dir.path().join(&synced[0].local_path)).unwrap(), b"new!");
    }

    #[tokio::test]
    async fn empty_music_folder_keeps_destination_protection() {
        use crate::device::MediaRole;
        let root = tempfile::tempdir().unwrap();
        let path = "Artist/Album/song.mp3";
        std::fs::create_dir_all(root.path().join("Artist/Album")).unwrap();
        std::fs::write(root.path().join(path), b"mine").unwrap();
        let io = crate::device_io::MscBackend::new(root.path().into());
        let manifest = DeviceManifest::default();
        let folder = manifest.media_path(MediaRole::Music);
        let (unowned, owned) = (HashSet::new(), HashSet::from([path.to_string()]));
        for role in [MediaRole::Podcast, MediaRole::Audiobook] {
            let error = inspect_sync_destination(&io, root.path(), folder, role, path, false, &unowned)
                .await.unwrap_err();
            assert!(error.to_string().contains("manifest ownership"), "{error:#}");
            assert!(!inspect_sync_destination(&io, root.path(), folder, role, path, false, &owned).await.unwrap());
        }
        for escape in ["../song.mp3", "/song.mp3", "Artist/../../song.mp3"] {
            assert!(inspect_sync_destination(&io, root.path(), folder, MediaRole::Music, escape, false, &unowned)
                .await.is_err(), "{escape}");
        }
        assert!(!inspect_sync_destination(&io, root.path(), folder, MediaRole::Music, "Artist/new.mp3", false, &unowned)
            .await.unwrap());
        assert_eq!(std::fs::read(root.path().join(path)).unwrap(), b"mine");
    }

    #[tokio::test]
    async fn empty_music_folder_cleanup_removes_only_folders_it_emptied() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut old = make_synced_item("old", "Old", None, None);
        old.local_path = "Gone/Album/Old.flac".into();
        std::fs::create_dir_all(root.join("Gone/Album")).unwrap();
        std::fs::write(root.join(&old.local_path), b"old").unwrap();
        std::fs::create_dir_all(root.join("DCIM/Camera")).unwrap();
        let delete = SyncDeleteItem {
            jellyfin_id: "old".into(), local_path: old.local_path.clone(), name: "Old".into(),
            reason_code: None, reason: None,
        };
        let (manager, io) = setup_whole_device_sync(root, vec![old]).await;
        let (_, errors) = sync_whole_device(root, manager, io, vec![], vec![delete]).await;
        assert!(errors.is_empty(), "{errors:?}");
        assert!(root.join("DCIM/Camera").is_dir(), "the user's empty folders must survive");
        assert!(!root.join("Gone").exists(), "folders emptied by the sync are removed");
    }

    #[tokio::test]
    async fn scheduled_deletes_follow_each_successful_copy_and_drain_leftovers() {
        assert_scheduled_delete_order(false).await;
    }

    #[tokio::test]
    async fn same_path_replacement_reclaims_obsolete_file_before_next_copy() {
        assert_scheduled_delete_order(true).await;
    }

    async fn assert_scheduled_delete_order(same_path_replacement: bool) {
        let mut server = mockito::Server::new_async().await;
        let _downloads = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/octet-stream")
            .with_body(vec![1_u8, 2, 3, 4])
            .expect(2)
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        let mut old: Vec<_> = ["old-a", "old-b", "old-c"]
            .iter()
            .map(|id| make_synced_item(id, id, None, None))
            .collect();
        if same_path_replacement {
            old[0] = make_synced_item("new-a", "Track new-a", Some("Album"), Some("Artist"));
            old[0].local_path = "Music/Artist/Album/1-00 Track new-a.flac".into();
        }
        for item in &old {
            tokio::fs::create_dir_all(dir.path().join(&item.local_path).parent().unwrap())
                .await
                .unwrap();
            tokio::fs::write(dir.path().join(&item.local_path), [9_u8])
                .await
                .unwrap();
        }
        manager
            .update_manifest(|m| m.synced_items = old.clone())
            .await
            .unwrap();
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![
                add_item_with_provider_format("new-a", "flac", "audio/flac", 4),
                add_item_with_provider_format("new-b", "flac", "audio/flac", 4),
            ],
            deletes: old
                .iter()
                .map(|item| SyncDeleteItem {
                    jellyfin_id: item.jellyfin_id.clone(),
                    local_path: item.local_path.clone(),
                    name: item.name.clone(),
                    reason_code: None,
                    reason: None,
                })
                .collect(),
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };
        let tracing = BlockingFirstWriteDeviceIo::new(device_io);
        tracing.release_first_write.notify_one();
        let (_, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider(server.url()),
                transcoding_profile: None,
                providers_by_server: std::collections::HashMap::new(),
            },
            Arc::new(SyncOperationManager::new()),
            "interleaved-cleanup".into(),
            manager.clone(),
            tracing.clone(),
        )
        .await
        .unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        let expected: &[&str] = if same_path_replacement {
            &["write", "delete", "write", "delete"]
        } else {
            &["write", "delete", "write", "delete", "delete"]
        };
        assert_eq!(tracing.trace.lock().unwrap().as_slice(), expected);
        assert_eq!(
            manager
                .get_current_device()
                .await
                .unwrap()
                .synced_items
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn failed_copy_preserves_all_scheduled_deletions() {
        let mut server = mockito::Server::new_async().await;
        let _downloads = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/octet-stream")
            .with_body(vec![1_u8, 2, 3, 4])
            .expect(1)
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        let old: Vec<_> = ["old-a", "old-b", "old-c"]
            .iter()
            .map(|id| make_synced_item(id, id, None, None))
            .collect();
        for item in &old {
            tokio::fs::create_dir_all(dir.path().join("Music/Unknown"))
                .await
                .unwrap();
            tokio::fs::write(dir.path().join(&item.local_path), [9_u8])
                .await
                .unwrap();
        }
        manager
            .update_manifest(|m| m.synced_items = old.clone())
            .await
            .unwrap();
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![
                add_item_with_provider_format("new-a", "flac", "audio/flac", 4),
                add_item_with_provider_format("new-b", "flac", "audio/flac", 4),
            ],
            deletes: old
                .iter()
                .map(|item| SyncDeleteItem {
                    jellyfin_id: item.jellyfin_id.clone(),
                    local_path: item.local_path.clone(),
                    name: item.name.clone(),
                    reason_code: None,
                    reason: None,
                })
                .collect(),
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };
        let tracing = BlockingFirstWriteDeviceIo::new(device_io);
        tracing.fail_all.store(true, Ordering::SeqCst);
        let operations = Arc::new(SyncOperationManager::new());
        operations
            .create_operation("interleaved-cleanup".into(), 5)
            .await;
        let (_, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider(server.url()),
                transcoding_profile: None,
                providers_by_server: std::collections::HashMap::new(),
            },
            operations,
            "interleaved-cleanup".into(),
            manager.clone(),
            tracing.clone(),
        )
        .await
        .unwrap();
        assert!(!errors.is_empty());
        assert!(tracing.trace.lock().unwrap().is_empty());
        assert_eq!(
            manager.get_current_device().await.unwrap().synced_items,
            old
        );
        for item in &old {
            assert!(dir.path().join(&item.local_path).exists());
        }
    }

    #[tokio::test]
    async fn refused_force_id_cleanup_keeps_both_managed_files_tracked() {
        let mut server = mockito::Server::new_async().await;
        let _download = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/octet-stream")
            .with_body(vec![1_u8, 2, 3, 4])
            .expect(1)
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let (manager, io) = setup_provider_sync_device(dir.path()).await;
        let mut old = make_synced_item("old-id", "Old", None, None);
        old.is_auto_fill = true;
        old.size_bytes = 3;
        tokio::fs::create_dir_all(dir.path().join("Music/Unknown"))
            .await
            .unwrap();
        tokio::fs::write(dir.path().join(&old.local_path), [9_u8; 3])
            .await
            .unwrap();
        manager
            .update_manifest(|m| m.synced_items = vec![old.clone()])
            .await
            .unwrap();
        let add = add_item_with_provider_format("new-id", "flac", "audio/flac", 4);
        let delta = SyncDelta {
            provenance_updates: HashMap::new(), blocked: vec![], adds: vec![add.clone()],
            deletes: vec![SyncDeleteItem {
                jellyfin_id: old.jellyfin_id.clone(), local_path: old.local_path.clone(), name: old.name.clone(),
                reason_code: None, reason: None,
            }], id_changes: vec![serde_json::from_value(serde_json::json!({
                "oldJellyfinId": "old-id", "newJellyfinId": "new-id", "oldLocalPath": old.local_path,
                "name": add.name, "sizeBytes": 3, "isAutoFill": false,
            })).unwrap()], unchanged: 0, playlists: vec![], pity_fired_servers: vec![],
        };
        let tracing = BlockingFirstWriteDeviceIo::new(io);
        *tracing.refused_delete.lock().unwrap() = Some(old.local_path.clone());
        tracing.release_first_write.notify_one();
        let operations = Arc::new(SyncOperationManager::new());
        operations
            .create_operation("refused-force-id-cleanup".into(), 2)
            .await;
        let (_, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider(server.url()),
                transcoding_profile: None,
                providers_by_server: HashMap::new(),
            },
            operations,
            "refused-force-id-cleanup".into(),
            manager.clone(),
            tracing.clone(),
        )
        .await
        .unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(*tracing.trace.lock().unwrap(), ["write", "delete"]);
        let manifest = manager.get_current_device().await.unwrap();
        assert_eq!(
            manifest.synced_items.len(),
            2,
            "failed old-file cleanup must retain its managed ownership"
        );
        assert_eq!(
            manifest
                .synced_items
                .iter()
                .find(|item| item.jellyfin_id == "old-id"),
            Some(&old)
        );
        let new = manifest
            .synced_items
            .iter()
            .find(|item| item.jellyfin_id == "new-id")
            .unwrap();
        assert!(dir.path().join(&old.local_path).exists());
        assert!(dir.path().join(&new.local_path).exists());
        assert_eq!(manifest.synced_byte_totals(), (4, 3));
    }

    #[tokio::test]
    async fn test_execute_provider_sync_retries_staged_path_write() {
        let audio: Vec<u8> = (0..1_500_000).map(|index| (index % 251) as u8).collect();
        let mut server = mockito::Server::new_async().await;
        let _stream = server
            .mock("GET", "/Items/song-retry/Download")
            .match_query(mockito::Matcher::UrlEncoded(
                "ApiKey".into(),
                "token".into(),
            ))
            .with_status(200)
            .with_header("content-type", "audio/flac")
            .with_body(audio.clone())
            .expect(1)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        let retry_io = BlockingFirstWriteDeviceIo::new(device_io);
        retry_io.fail_first.store(true, Ordering::SeqCst);
        let operation_manager = Arc::new(SyncOperationManager::new());
        let operation_id = unique_operation_id("op-staged-retry");
        operation_manager
            .create_operation(operation_id.clone(), 1)
            .await;
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![add_item_with_provider_format(
                "song-retry",
                "flac",
                "audio/flac",
                audio.len() as u64,
            )],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };
        let (synced, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: Arc::new(crate::providers::jellyfin::JellyfinProvider::new(
                    crate::api::JellyfinClient::new(),
                    server.url(),
                    "token",
                    "user",
                )),
                transcoding_profile: None,
                providers_by_server: std::collections::HashMap::new(),
            },
            operation_manager,
            operation_id.clone(),
            Arc::clone(&manager),
            retry_io.clone(),
        )
        .await
        .unwrap();

        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(retry_io.writes.load(Ordering::SeqCst), 2);
        assert_eq!(synced.len(), 1);
        assert_eq!(
            tokio::fs::read(dir.path().join(&synced[0].local_path))
                .await
                .unwrap(),
            audio
        );
        assert!(provider_staging_dirs_for_operation(&operation_id).is_empty());
    }

    #[tokio::test]
    async fn test_execute_provider_sync_rejects_unverified_missing_write() {
        let mut server = mockito::Server::new_async().await;
        let _stream = server
            .mock("GET", "/Items/song-missing/Download")
            .match_query(mockito::Matcher::UrlEncoded(
                "ApiKey".into(),
                "token".into(),
            ))
            .with_status(200)
            .with_header("content-type", "audio/flac")
            .with_body(vec![1_u8, 2, 3, 4])
            .expect(1)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let (manager, _) = setup_provider_sync_device(dir.path()).await;
        let operation_manager = Arc::new(SyncOperationManager::new());
        let operation_id = "op-missing-write".to_string();
        operation_manager
            .create_operation(operation_id.clone(), 1)
            .await;
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![add_item_with_provider_format(
                "song-missing",
                "flac",
                "audio/flac",
                4,
            )],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let (synced, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: Arc::new(crate::providers::jellyfin::JellyfinProvider::new(
                    crate::api::JellyfinClient::new(),
                    server.url(),
                    "token",
                    "user",
                )),
                transcoding_profile: None,
                providers_by_server: std::collections::HashMap::new(),
            },
            operation_manager,
            operation_id,
            Arc::clone(&manager),
            Arc::new(MissingDeleteDeviceIo::default()),
        )
        .await
        .unwrap();

        assert!(synced.is_empty());
        assert_eq!(errors.len(), 1);
        assert!(errors[0].error_message.contains("not found on device"));
        assert!(
            manager
                .get_current_device()
                .await
                .unwrap()
                .synced_items
                .is_empty()
        );
        let persisted: DeviceManifest = crate::device::manifest_codec::decode_test_manifest(
            &tokio::fs::read(dir.path().join(".hifimule.json.zst"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(persisted.synced_items.is_empty());
    }

    #[tokio::test]
    async fn test_execute_provider_sync_transcodes_subsonic_flac_to_mp3_with_kbps() {
        let mut server = mockito::Server::new_async().await;
        let _stream = server
            .mock("GET", "/rest/stream.view")
            .match_query(mockito::Matcher::AllOf(vec![
                mockito::Matcher::UrlEncoded("id".into(), "song-flac".into()),
                mockito::Matcher::UrlEncoded("format".into(), "mp3".into()),
                mockito::Matcher::UrlEncoded("maxBitRate".into(), "320".into()),
            ]))
            .with_status(200)
            .with_header("content-type", "audio/mpeg")
            .with_body(vec![1_u8, 2, 3, 4])
            .expect(1)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        let operation_manager = Arc::new(SyncOperationManager::new());
        let operation_id = "op-transcode-mp3".to_string();
        operation_manager
            .create_operation(operation_id.clone(), 1)
            .await;
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![add_item_with_provider_format(
                "song-flac",
                "flac",
                "audio/flac",
                4,
            )],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let (synced, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider(server.url()),
                transcoding_profile: Some(generic_mp3_profile()),
                providers_by_server: std::collections::HashMap::new(),
            },
            Arc::clone(&operation_manager),
            operation_id.clone(),
            Arc::clone(&manager),
            device_io,
        )
        .await
        .unwrap();

        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(synced.len(), 1);
        assert!(
            synced[0].local_path.ends_with(".mp3"),
            "transcoded output must use confirmed mp3 extension: {}",
            synced[0].local_path
        );
        assert!(
            dir.path().join(&synced[0].local_path).exists(),
            "transcoded file should be written"
        );
        let manifest = manager.get_current_device().await.unwrap();
        assert_eq!(manifest.synced_items.len(), 1);
        let operation = operation_manager
            .get_operation(&operation_id)
            .await
            .unwrap();
        assert!(operation.warnings.is_empty(), "{:?}", operation.warnings);
    }

    #[tokio::test]
    async fn test_execute_provider_sync_cleans_staging_files_after_success() {
        let mut server = mockito::Server::new_async().await;
        let _download = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
                "id".into(),
                "song-flac".into(),
            )]))
            .with_status(200)
            .with_header("content-type", "application/octet-stream")
            .with_body(vec![1_u8, 2, 3, 4])
            .expect(1)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        let operation_manager = Arc::new(SyncOperationManager::new());
        let operation_id = unique_operation_id("op-stage-success");
        operation_manager
            .create_operation(operation_id.clone(), 1)
            .await;
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![add_item_with_provider_format(
                "song-flac",
                "flac",
                "audio/flac",
                4,
            )],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let (synced, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider(server.url()),
                transcoding_profile: Some(rockbox_direct_profile()),
                providers_by_server: std::collections::HashMap::new(),
            },
            Arc::clone(&operation_manager),
            operation_id.clone(),
            Arc::clone(&manager),
            device_io,
        )
        .await
        .unwrap();

        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(synced.len(), 1);
        assert!(
            provider_staging_dirs_for_operation(&operation_id).is_empty(),
            "provider staging directory should be removed after success"
        );
    }

    #[tokio::test]
    async fn test_execute_provider_sync_cleans_staging_directory_after_cancellation() {
        let mut server = mockito::Server::new_async().await;
        let _download = server
            .mock("GET", "/rest/download.view")
            .expect(0)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        let operation_manager = Arc::new(SyncOperationManager::new());
        let operation_id = unique_operation_id("op-stage-cancel");
        operation_manager
            .create_operation(operation_id.clone(), 1)
            .await;
        assert!(operation_manager.request_cancel(&operation_id).await);
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![add_item_with_provider_format(
                "song-flac",
                "flac",
                "audio/flac",
                4,
            )],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let (synced, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider(server.url()),
                transcoding_profile: Some(rockbox_direct_profile()),
                providers_by_server: std::collections::HashMap::new(),
            },
            Arc::clone(&operation_manager),
            operation_id.clone(),
            Arc::clone(&manager),
            device_io,
        )
        .await
        .unwrap();

        assert!(errors.is_empty(), "{errors:?}");
        assert!(synced.is_empty());
        assert!(
            provider_staging_dirs_for_operation(&operation_id).is_empty(),
            "provider staging directory should be removed after cancellation"
        );
        let persisted: DeviceManifest = crate::device::manifest_codec::decode_test_manifest(
            &tokio::fs::read(dir.path().join(".hifimule.json.zst"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(persisted.synced_items.is_empty());
    }

    #[tokio::test]
    async fn test_execute_provider_sync_preserves_compatible_direct_suffix() {
        let mut server = mockito::Server::new_async().await;
        let _download = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
                "id".into(),
                "song-flac".into(),
            )]))
            .with_status(200)
            .with_header("content-type", "application/octet-stream")
            .with_body(vec![1_u8, 2, 3, 4])
            .expect(1)
            .create_async()
            .await;
        let _stream = server
            .mock("GET", "/rest/stream.view")
            .expect(0)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        let operation_manager = Arc::new(SyncOperationManager::new());
        let operation_id = "op-direct-flac".to_string();
        operation_manager
            .create_operation(operation_id.clone(), 1)
            .await;
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![add_item_with_provider_format(
                "song-flac",
                "flac",
                "audio/flac",
                4,
            )],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let (synced, errors) = execute_test_provider_sync(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider(server.url()),
                transcoding_profile: Some(rockbox_direct_profile()),
                providers_by_server: std::collections::HashMap::new(),
            },
            Arc::clone(&operation_manager),
            operation_id.clone(),
            Arc::clone(&manager),
            device_io,
        )
        .await
        .unwrap();

        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(synced.len(), 1);
        assert!(
            synced[0].local_path.ends_with(".flac"),
            "compatible passthrough should keep source suffix: {}",
            synced[0].local_path
        );
    }

    #[tokio::test]
    async fn provider_sync_falls_back_when_server_transcode_output_is_unusable() {
        let audio = include_bytes!("../tests/fixtures/generated-seek-flac.flac");
        for (content_type, format, skip_reason) in [
            (Some("audio/flac"), "mp3", None),
            (None, "mp3", None),
            (Some("audio/flac"), "wma", Some("incompatible")),
            (None, "wma", Some("unconfirmed")),
        ] {
            let mut server = mockito::Server::new_async().await;
            let response = server
                .mock("GET", "/rest/stream.view")
                .match_query(mockito::Matcher::AllOf(vec![
                    mockito::Matcher::UrlEncoded("id".into(), "song-flac".into()),
                    mockito::Matcher::UrlEncoded("format".into(), format.into()),
                ]))
                .with_status(200)
                .with_body(audio)
                .expect(1);
            let stream = match content_type {
                Some(content_type) => response.with_header("content-type", content_type),
                None => response,
            }
            .create_async()
            .await;

            let dir = tempfile::tempdir().unwrap();
            let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
            let operation_manager = Arc::new(SyncOperationManager::new());
            let operation_id = unique_operation_id("op-transcode-fallback");
            operation_manager
                .create_operation(operation_id.clone(), 1)
                .await;
            let delta = SyncDelta {
                provenance_updates: Default::default(),
                blocked: vec![],
                adds: vec![add_item_with_provider_format(
                    "song-flac",
                    "flac",
                    "audio/flac",
                    audio.len() as u64,
                )],
                deletes: vec![],
                id_changes: vec![],
                unchanged: 0,
                playlists: vec![],
                pity_fired_servers: vec![],
            };

            let mut profile = generic_mp3_profile();
            if skip_reason.is_some() {
                // This target can be requested from the server but has no local encoder.
                profile["TranscodingProfiles"][0]["Container"] = format.into();
                profile["TranscodingProfiles"][0]["AudioCodec"] = "wmav2".into();
            }
            let (synced, errors) = execute_test_provider_sync(
                &delta,
                dir.path(),
                ProviderSyncSource {
                    local_encoding_servers: HashSet::new(),
                    provider: subsonic_provider(server.url()),
                    transcoding_profile: Some(profile),
                    providers_by_server: Default::default(),
                },
                Arc::clone(&operation_manager),
                operation_id.clone(),
                Arc::clone(&manager),
                device_io,
            )
            .await
            .unwrap();

            stream.assert_async().await;
            assert!(errors.is_empty(), "{format}/{content_type:?}: {errors:?}");
            assert_eq!(
                manager.get_current_device().await.unwrap().synced_items,
                synced
            );
            let operation = operation_manager.get_operation(&operation_id).await.unwrap();
            assert_eq!(operation.files_completed, 1);
            if let Some(reason) = skip_reason {
                assert!(synced.is_empty());
                assert_eq!(operation.bytes_transferred, 0);
                assert_eq!(operation.total_bytes, 0);
                assert_eq!(operation.warnings.len(), 1);
                assert!(
                    operation.warnings[0].contains(reason),
                    "{:?}",
                    operation.warnings
                );
                assert!(operation.warnings[0].contains("try local encoding"));
                continue;
            }

            assert_eq!(synced.len(), 1, "{content_type:?}");
            assert!(synced[0].local_path.ends_with(".mp3"));
            let path = dir.path().join(&synced[0].local_path);
            let source = hifimule_daemon::source_audio::SourceDecoder::open(&path).unwrap();
            assert_eq!(source.decoder().id(), ffmpeg_next::codec::Id::MP3);
            assert_eq!(synced[0].size_bytes, path.metadata().unwrap().len());
            assert!(operation.warnings.is_empty(), "{:?}", operation.warnings);
        }
    }

    /// Navidrome sends the original when it does not know the format asked for. Its type may be one
    /// the device plays, so that only its size tells.
    #[tokio::test]
    async fn an_original_sent_in_place_of_a_conversion_is_converted_here() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for (fixture, suffix, content_type) in [
            ("generated-seek-mp3.mp3", "mp3", "audio/mpeg"),
            ("generated-seek-aac.m4a", "m4a", "audio/mp4"),
        ] {
            let audio = std::fs::read(fixtures.join(fixture)).unwrap();
            let mut server = mockito::Server::new_async().await;
            let stream = server
                .mock("GET", "/rest/stream.view")
                .match_query(mockito::Matcher::UrlEncoded("maxBitRate".into(), "128".into()))
                .with_header("content-type", content_type)
                .with_body(&audio)
                .expect(1)
                .create_async()
                .await;
            let dir = tempfile::tempdir().unwrap();
            let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
            let operations = Arc::new(SyncOperationManager::new());
            let operation = unique_operation_id("op-original-returned");
            operations.create_operation(operation.clone(), 1).await;
            let mut item = add_item_with_provider_format(
                "song", suffix, content_type, audio.len() as u64);
            item.original_bitrate = Some(320_000);
            item.source_audio.original_size_bytes = Some(audio.len() as u64);
            let delta = SyncDelta {
                provenance_updates: Default::default(),
                blocked: vec![],
                adds: vec![item],
                deletes: vec![],
                id_changes: vec![],
                unchanged: 0,
                playlists: vec![],
                pity_fired_servers: vec![],
            };
            let (synced, errors) = execute_test_provider_sync(
                &delta,
                dir.path(),
                ProviderSyncSource {
                    local_encoding_servers: HashSet::new(),
                    provider: subsonic_provider(server.url()),
                    transcoding_profile: Some(shipped_preset("apple-ipod-aac-128")),
                    providers_by_server: Default::default(),
                },
                Arc::clone(&operations),
                operation.clone(),
                manager,
                device_io,
            )
            .await
            .unwrap();
            stream.assert_async().await;
            assert!(errors.is_empty(), "{fixture}: {errors:?}");
            assert_eq!(synced.len(), 1, "{fixture}");
            let path = dir.path().join(&synced[0].local_path);
            assert!(std::fs::read(&path).unwrap() != audio, "{fixture} was copied as it is");
            let source = hifimule_daemon::source_audio::SourceDecoder::open(&path).unwrap();
            assert_eq!(source.decoder().id(), ffmpeg_next::codec::Id::AAC);
        }
    }

    #[tokio::test]
    async fn configured_pipeline_caps_include_active_writer_and_use_buffer() {
        let _guard = crate::api::credential_test_lock();
        let config_dir = tempfile::tempdir().unwrap();
        let config_path = config_dir.path().join("config.json");
        for configured_cap in [0, 1, 3] {
            let track_cap = crate::sync_performance::resolve_parallelism(configured_cap).min(3);
            std::fs::write(&config_path, serde_json::json!({"sync_performance": {"copy_buffer_kib":64,"staging_max_tracks":configured_cap,"checkpoint_track_updates":5000,"checkpoint_interval_seconds":900}}).to_string()).unwrap();
            let mut server = mockito::Server::new_async().await;
            let _download = server
                .mock("GET", "/rest/download.view")
                .match_query(mockito::Matcher::Any)
                .with_status(200)
                .with_header("content-type", "application/octet-stream")
                .with_body(vec![1u8, 2, 3, 4])
                .expect(3)
                .create_async()
                .await;
            let dir = tempfile::tempdir().unwrap();
            let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
            let blocked = BlockingFirstWriteDeviceIo::new(device_io);
            let io: Arc<dyn crate::device_io::DeviceIO> = blocked.clone();
            manager.set_test_sync_io(dir.path(), Arc::clone(&io)).await;
            let target = SyncTarget {
                path: dir.path().to_path_buf(),
                manifest: manager.get_current_device().await.unwrap(),
                observation: manager.get_selected_sync_target().await.unwrap().3,
                io,
            };
            let delta = SyncDelta {
                adds: ["song-a", "song-b", "song-c"]
                    .iter()
                    .map(|id| add_item_with_provider_format(id, "flac", "audio/flac", 4))
                    .collect(),
                deletes: vec![],
                id_changes: vec![],
                unchanged: 0,
                playlists: vec![],
                provenance_updates: Default::default(),
                blocked: vec![],
                pity_fired_servers: vec![],
            };
            let plan = crate::sync_plan::SyncPlan::from_delta(delta, &target.manifest).unwrap();
            let operations = Arc::new(SyncOperationManager::new());
            let id = unique_operation_id("custom-cap");
            operations.create_operation(id.clone(), 3).await;
            let task_id = id.clone();
            let provider = subsonic_provider(server.url());
            let task_config_path = config_path.clone();
            let task = tokio::spawn(crate::api::TEST_CONFIG_PATH.scope(
                task_config_path,
                async move {
                    execute_plan_sync_with_protection(
                        &plan,
                        &target,
                        ProviderSyncSource {
            local_encoding_servers: HashSet::new(),                            provider,
                            transcoding_profile: Some(rockbox_direct_profile()),
                            providers_by_server: Default::default(),
                        },
                        operations,
                        task_id,
                        manager,
                        None,
                    )
                    .await
                },
            ));
            assert!(blocked.wait_for_first_write().await);
            // Edits during an active sync apply only to the next execution.
            std::fs::write(
                &config_path,
                r#"{"sync_performance":{"copy_buffer_kib":256,"staging_max_tracks":32}}"#,
            )
            .unwrap();
            let staged = wait_for_provider_staged_files(&id, track_cap).await;
            assert_eq!(staged.len(), track_cap);
            // The active writer owns one slot until publication and cleanup.
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(provider_staged_files_for_operation(&id).len(), track_cap);
            assert_eq!(blocked.copy_buffer.load(Ordering::SeqCst), 64 * 1024);
            blocked.release_first_write();
            let (count, errors) = tokio::time::timeout(PIPELINE_TEST_PROGRESS_TIMEOUT, task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(count, 3);
            assert!(errors.is_empty(), "{errors:?}");
            assert_eq!(blocked.copy_buffer.load(Ordering::SeqCst), 64 * 1024);
            assert!(provider_staging_dirs_for_operation(&id).is_empty());
        }
    }

    #[tokio::test]
    async fn test_execute_provider_sync_stages_next_item_while_first_write_blocked() {
        for force in [false, true] {
            let mut server = mockito::Server::new_async().await;
            let _download_a = server
                .mock("GET", "/rest/download.view")
                .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
                    "id".into(),
                    "song-a".into(),
                )]))
                .with_status(200)
                .with_header("content-type", "application/octet-stream")
                .with_body(vec![1_u8, 2, 3, 4])
                .expect(1)
                .create_async()
                .await;
            let _download_b = server
                .mock("GET", "/rest/download.view")
                .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
                    "id".into(),
                    "song-b".into(),
                )]))
                .with_status(200)
                .with_header("content-type", "application/octet-stream")
                .with_body(vec![5_u8, 6, 7, 8])
                .expect(1)
                .create_async()
                .await;

            let dir = tempfile::tempdir().unwrap();
            let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
            let blocking_io = BlockingFirstWriteDeviceIo::new(device_io);
            let sync_io: Arc<dyn crate::device_io::DeviceIO> = blocking_io.clone();
            let operation_manager = Arc::new(SyncOperationManager::new());
            let operation_id = unique_operation_id("op-pipeline-overlap");
            operation_manager
                .create_operation(operation_id.clone(), 2)
                .await;
            let mut delta = SyncDelta {
                provenance_updates: std::collections::HashMap::new(),
                blocked: vec![],
                adds: vec![
                    add_item_with_provider_format("song-a", "flac", "audio/flac", 4),
                    add_item_with_provider_format("song-b", "flac", "audio/flac", 4),
                ],
                deletes: vec![],
                id_changes: vec![],
                unchanged: 0,
                playlists: vec![],
                pity_fired_servers: vec![],
            };

            if force {
                let mut residents = Vec::new();
                for item in &delta.adds {
                    let path = construct_desired_file_path(&dir.path().join("Music"), item, Some("flac")).unwrap().path;
                    let relative = path.strip_prefix(dir.path()).unwrap().to_string_lossy().to_string();
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(&path, b"old bytes").unwrap();
                    residents.push(serde_json::from_value(serde_json::json!({
                        "providerItemId":item.jellyfin_id, "name":item.name, "localPath":relative,
                        "sizeBytes":9, "syncedAt":"before", "providerSuffix":"flac"
                    })).unwrap());
                    delta.deletes.push(serde_json::from_value(serde_json::json!({
                        "jellyfinId":item.jellyfin_id, "name":item.name, "localPath":relative
                    })).unwrap());
                }
                manager.update_manifest(|m| m.synced_items = residents).await.unwrap();
            }

            let dir_path = dir.path().to_path_buf();
            let manager_for_sync = Arc::clone(&manager);
            let operation_manager_for_sync = Arc::clone(&operation_manager);
            let operation_id_for_sync = operation_id.clone();
            let provider = subsonic_provider(server.url());
            let handle = tokio::spawn(async move {
                execute_test_provider_sync(
                    &delta,
                    &dir_path,
                    ProviderSyncSource {
            local_encoding_servers: HashSet::new(),                        provider,
                        transcoding_profile: Some(rockbox_direct_profile()),
                        providers_by_server: std::collections::HashMap::new(),
                    },
                    operation_manager_for_sync,
                    operation_id_for_sync,
                    manager_for_sync,
                    sync_io,
                )
                .await
            });

            assert!(
                blocking_io.wait_for_first_write().await,
                "first device write should start"
            );
            let staged = wait_for_provider_staged_files(&operation_id, 2).await;
            assert!(
                staged.len() >= 2,
                "second item should be staged while first write is blocked: {staged:?}"
            );
            blocking_io.release_first_write();

            let (synced, errors) = tokio::time::timeout(PIPELINE_TEST_PROGRESS_TIMEOUT, handle).await
                .expect("pipeline should finish after releasing its first write").unwrap().unwrap();
            assert!(errors.is_empty(), "{errors:?}");
            assert_eq!(synced.len(), 2);
            assert!(provider_staging_dirs_for_operation(&operation_id).is_empty());
        }
    }

    #[tokio::test]
    async fn test_execute_provider_sync_autofill_backpressure_does_not_deadlock() {
        let mut server = mockito::Server::new_async().await;
        let mut downloads = Vec::new();
        for id in ["song-a", "song-b", "song-c"] {
            downloads.push(
                server
                    .mock("GET", "/rest/download.view")
                    .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
                        "id".into(),
                        id.into(),
                    )]))
                    .with_status(200)
                    .with_header("content-type", "application/octet-stream")
                    .with_body(vec![1_u8, 2, 3, 4])
                    .expect(1)
                    .create_async()
                    .await,
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        let blocking_io = BlockingFirstWriteDeviceIo::new(device_io);
        let sync_io: Arc<dyn crate::device_io::DeviceIO> = blocking_io.clone();
        let operation_manager = Arc::new(SyncOperationManager::new());
        let operation_id = unique_operation_id("op-pipeline-backpressure");
        operation_manager
            .create_operation(operation_id.clone(), 3)
            .await;
        let mut adds = vec![
            add_item_with_provider_format("song-a", "flac", "audio/flac", 4),
            add_item_with_provider_format("song-b", "flac", "audio/flac", 4),
            add_item_with_provider_format("song-c", "flac", "audio/flac", 4),
        ];
        for add in &mut adds {
            add.is_auto_fill = true;
        }
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds,
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let dir_path = dir.path().to_path_buf();
        let manager_for_sync = Arc::clone(&manager);
        let operation_manager_for_sync = Arc::clone(&operation_manager);
        let operation_id_for_sync = operation_id.clone();
        let provider = subsonic_provider(server.url());
        let handle = tokio::spawn(async move {
            execute_test_provider_sync(
                &delta,
                &dir_path,
                ProviderSyncSource {
            local_encoding_servers: HashSet::new(),                    provider,
                    transcoding_profile: Some(rockbox_direct_profile()),
                    providers_by_server: std::collections::HashMap::new(),
                },
                operation_manager_for_sync,
                operation_id_for_sync,
                manager_for_sync,
                sync_io,
            )
            .await
        });

        assert!(
            blocking_io.wait_for_first_write().await,
            "first device write should start"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        let staged = provider_staged_files_for_operation(&operation_id);
        assert!(
            staged.len() <= PROVIDER_READY_QUEUE_MAX_TRACKS,
            "count backpressure should cap staged files: {staged:?}"
        );
        blocking_io.release_first_write();

        let (synced, errors) = tokio::time::timeout(PIPELINE_TEST_PROGRESS_TIMEOUT, handle).await
            .expect("pipeline should drain after releasing backpressure").unwrap().unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(synced.len(), 3);
        assert!(provider_staging_dirs_for_operation(&operation_id).is_empty());
    }

    #[tokio::test]
    async fn test_execute_provider_sync_retries_transient_http_status_once() {
        let mut server = mockito::Server::new_async().await;
        let download = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
                "id".into(),
                "song-retry".into(),
            )]))
            .with_status(500)
            .expect(2)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        let operation_manager = Arc::new(SyncOperationManager::new());
        let operation_id = unique_operation_id("op-source-retry");
        operation_manager
            .create_operation(operation_id.clone(), 1)
            .await;
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![add_item_with_provider_format(
                "song-retry",
                "flac",
                "audio/flac",
                4,
            )],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let protection_publisher = protection::Publisher::default();
        let protection_observer = protection_publisher.observer();
        let now_ms = crate::playback::adaptation::monotonic_ms();
        protection_publisher.publish(Some(protection::Snapshot {
            policy_version: protection::POLICY_VERSION,
            session_id: "retry-session".into(),
            generation_id: "retry-generation".into(),
            preview: false,
            server_id: None,
            representation_id: "retry-representation".into(),
            observed_ms: now_ms,
            expires_ms: now_ms.saturating_add(60_000),
            risk_started_ms: Some(now_ms),
            recovery_started_ms: None,
            eligible_samples: 3,
            health: protection::Health::Risk,
            evidence_reason: protection::EvidenceReason::PcmDepletion,
        }));
        let started = std::time::Instant::now();

        let (synced, errors) = execute_test_provider_sync_with_protection(
            &delta,
            dir.path(),
            ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider(server.url()),
                transcoding_profile: Some(rockbox_direct_profile()),
                providers_by_server: std::collections::HashMap::new(),
            },
            operation_manager,
            operation_id,
            manager,
            device_io,
            protection_observer,
        )
        .await
        .unwrap();

        download.assert_async().await;
        assert!(synced.is_empty());
        assert_eq!(errors.len(), 1);
        assert!(errors[0].error_message.contains("500"));
        assert!(
            started.elapsed() >= Duration::from_millis(190),
            "initial admission and retry must each receive the 100 ms global delay"
        );
    }

    #[tokio::test]
    async fn test_execute_provider_sync_cancellation_preserves_collision_assignments_on_resume() {
        let mut server = mockito::Server::new_async().await;
        let _download_a = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
                "id".into(),
                "song-a".into(),
            )]))
            .with_status(200)
            .with_header("content-type", "application/octet-stream")
            .with_body(vec![1_u8, 2, 3, 4])
            .expect(1)
            .create_async()
            .await;
        let _download_b = server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::AllOf(vec![mockito::Matcher::UrlEncoded(
                "id".into(),
                "song-b".into(),
            )]))
            .with_status(200)
            .with_header("content-type", "application/octet-stream")
            .with_body(vec![5_u8, 6, 7, 8])
            .expect(2)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let (manager, device_io) = setup_provider_sync_device(dir.path()).await;
        let blocking_io = BlockingFirstWriteDeviceIo::new(device_io.clone());
        let sync_io: Arc<dyn crate::device_io::DeviceIO> = blocking_io.clone();
        let operation_manager = Arc::new(SyncOperationManager::new());
        let operation_id = unique_operation_id("op-pipeline-cancel");
        manager
            .update_manifest(|manifest| {
                manifest
                    .synced_items
                    .push(make_synced_item("retained", "Retained", None, None));
                manifest.dirty = true;
                manifest.pending_item_ids = vec!["song-a".into(), "song-b".into()];
            })
            .await
            .unwrap();
        operation_manager
            .create_operation(operation_id.clone(), 2)
            .await;
        let mut first = add_item_with_provider_format("song-a", "flac", "audio/flac", 4);
        first.name = "Concerto".into(); first.track_number = Some(0);
        let mut second = first.clone(); second.jellyfin_id = "song-b".into();
        let resume_item = second.clone();
        let delta = SyncDelta {
            provenance_updates: HashMap::from([("retained".into(), true)]),
            blocked: vec![],
            adds: vec![first, second],
            deletes: vec![SyncDeleteItem {
                jellyfin_id: "retained".into(),
                local_path: "Music/Unknown/Retained.flac".into(),
                name: "Retained".into(),
                reason_code: None,
                reason: None,
            }],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let dir_path = dir.path().to_path_buf();
        let manager_for_sync = Arc::clone(&manager);
        let operation_manager_for_sync = Arc::clone(&operation_manager);
        let operation_id_for_sync = operation_id.clone();
        let provider = subsonic_provider(server.url());
        let handle = tokio::spawn(async move {
            execute_test_provider_sync(
                &delta,
                &dir_path,
                ProviderSyncSource {
            local_encoding_servers: HashSet::new(),                    provider,
                    transcoding_profile: Some(rockbox_direct_profile()),
                    providers_by_server: std::collections::HashMap::new(),
                },
                operation_manager_for_sync,
                operation_id_for_sync,
                manager_for_sync,
                sync_io,
            )
            .await
        });

        assert!(
            blocking_io.wait_for_first_write().await,
            "first device write should start"
        );
        let staged = wait_for_provider_staged_files(&operation_id, 2).await;
        assert_eq!(staged.len(), 2, "expected current plus queued staged files");
        assert!(operation_manager.request_cancel(&operation_id).await);
        blocking_io.release_first_write();

        let (_synced, errors) = tokio::time::timeout(PIPELINE_TEST_PROGRESS_TIMEOUT, handle).await
            .expect("cancelled pipeline should clean up and finish").unwrap().unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert!(provider_staging_dirs_for_operation(&operation_id).is_empty());
        let manifest = manager.get_current_device().await.unwrap();
        let retained = manifest
            .synced_items
            .iter()
            .find(|item| item.jellyfin_id == "retained")
            .unwrap();
        assert!(
            !retained.is_auto_fill,
            "cancelled metadata updates must not persist"
        );
        assert!(!blocking_io.trace.lock().unwrap().contains(&"delete"));
        assert!(
            manifest.dirty,
            "cancelled sync must retain durable dirty evidence"
        );
        assert!(
            manifest
                .synced_items
                .iter()
                .any(|item| item.jellyfin_id == "song-a"),
            "the in-flight verified write should be durably represented"
        );
        assert!(
            manifest
                .synced_items
                .iter()
                .all(|item| item.jellyfin_id != "song-b"),
            "queued unwritten item must stay out of manifest: {:?}",
            manifest.synced_items
        );
        let committed = read_persisted_manifest(dir.path()).synced_items.into_iter()
            .find(|item| item.jellyfin_id == "song-a").unwrap();
        let resume = SyncDelta { adds: vec![resume_item], deletes: vec![], id_changes: vec![], unchanged: 1,
            playlists: vec![], provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![] };
        let operations = Arc::new(SyncOperationManager::new());
        let id = unique_operation_id("collision-resume"); operations.create_operation(id.clone(), 1).await;
        let (_, errors) = execute_test_provider_sync(&resume, dir.path(), ProviderSyncSource {
            local_encoding_servers: HashSet::new(), provider: subsonic_provider(server.url()),
            transcoding_profile: Some(rockbox_direct_profile()), providers_by_server: Default::default(),
        }, operations, id, manager.clone(), device_io).await.unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        let resumed = read_persisted_manifest(dir.path());
        let first = resumed.synced_items.iter().find(|item| item.jellyfin_id == "song-a").unwrap();
        let second = resumed.synced_items.iter().find(|item| item.jellyfin_id == "song-b").unwrap();
        assert_eq!(first.local_path, committed.local_path);
        assert_ne!(first.local_path, second.local_path);
        assert_eq!(std::fs::read(dir.path().join(&first.local_path)).unwrap(), vec![1, 2, 3, 4]);
        assert_eq!(std::fs::read(dir.path().join(&second.local_path)).unwrap(), vec![5, 6, 7, 8]);
        _download_a.assert_async().await;
        _download_b.assert_async().await;
    }

    #[test]
    fn test_delta_empty_manifest() {
        let manifest = empty_manifest();
        let desired = vec![
            make_desired("a", "Track A", Some("Album"), Some("Artist")),
            make_desired("b", "Track B", Some("Album"), Some("Artist")),
        ];

        let delta = calculate_delta(&desired, &manifest);
        assert_eq!(delta.adds.len(), 2);
        assert_eq!(delta.deletes.len(), 0);
        assert_eq!(delta.id_changes.len(), 0);
        assert_eq!(delta.unchanged, 0);
    }

    #[test]
    fn test_delta_full_overlap() {
        let mut manifest = empty_manifest();
        manifest.synced_items = vec![
            make_synced_item("a", "Track A", Some("Album"), Some("Artist")),
            make_synced_item("b", "Track B", Some("Album"), Some("Artist")),
        ];

        let desired = vec![
            make_desired("a", "Track A", Some("Album"), Some("Artist")),
            make_desired("b", "Track B", Some("Album"), Some("Artist")),
        ];

        let delta = calculate_delta(&desired, &manifest);
        assert_eq!(delta.adds.len(), 0);
        assert_eq!(delta.deletes.len(), 0);
        assert_eq!(delta.id_changes.len(), 0);
        assert_eq!(delta.unchanged, 2);
    }

    #[test]
    fn manifest_migration_regression_partial_sync_keeps_profile_replacement() {
        for (dirty, pending) in [(true, false), (false, true), (true, true)] {
            let mut manifest = empty_manifest();
            manifest.last_synced_transcoding_profile_id = Some("passthrough".into());
            manifest.transcoding_profile_dirty = true;
            manifest.dirty = dirty;
            if pending {
                manifest.pending_item_ids = vec!["unfinished".into()];
            }
            manifest.synced_items = vec![make_synced_item("a", "Converted track", None, None)];
            let delta = calculate_delta(
                &[make_desired("a", "Converted track", None, None)],
                &manifest,
            );
            assert_eq!(
                delta.adds.len(),
                1,
                "partial sync dirty={dirty}, pending={pending}"
            );
            assert_eq!(delta.deletes.len(), 1);
        }
    }

    #[test]
    fn manifest_migration_regression_delta_preserves_profile_evidence() {
        for (history, current, rewritten) in [
            (Some("passthrough"), None, true),
            (Some("passthrough"), Some("passthrough"), true),
            (None, None, true),
            (Some("rockbox-mp3-320"), None, true),
            (Some("rockbox-mp3-320"), Some("rockbox-mp3-320"), true),
        ] {
            let mut manifest = empty_manifest();
            manifest.last_synced_transcoding_profile_id = history.map(str::to_string);
            manifest.transcoding_profile_id = current.map(str::to_string);
            manifest.transcoding_profile_dirty = true;
            manifest.synced_items = vec![make_synced_item("a", "Track A", None, None)];
            let desired = vec![make_desired("a", "Track A", None, None)];
            let delta = calculate_delta(&desired, &manifest);
            assert_eq!(
                delta.adds.len(),
                usize::from(rewritten),
                "history={history:?}, current={current:?}"
            );
            assert_eq!(delta.deletes.len(), usize::from(rewritten));
            assert_eq!(delta.unchanged, usize::from(!rewritten));
            assert!(
                manifest.transcoding_profile_dirty,
                "preview must not mutate storage evidence"
            );
        }
    }

    #[test]
    fn test_delta_profile_dirty_rewrites_matching_tracks() {
        let mut manifest = empty_manifest();
        manifest.transcoding_profile_id = Some("rockbox-mp3-320".to_string());
        manifest.last_synced_transcoding_profile_id = Some("passthrough".to_string());
        manifest.transcoding_profile_dirty = true;
        manifest.synced_items = vec![make_synced_item(
            "a",
            "Track A",
            Some("Album"),
            Some("Artist"),
        )];

        let desired = vec![make_desired("a", "Track A", Some("Album"), Some("Artist"))];

        let delta = calculate_delta(&desired, &manifest);
        assert_eq!(delta.adds.len(), 1);
        assert_eq!(delta.adds[0].jellyfin_id, "a");
        assert_eq!(
            delta.adds[0].reason_code.as_deref(),
            Some("transcoding-profile-change")
        );
        assert_eq!(delta.deletes.len(), 1);
        assert_eq!(delta.deletes[0].jellyfin_id, "a");
        assert_eq!(
            delta.deletes[0].reason_code.as_deref(),
            Some("transcoding-profile-change")
        );
        assert_eq!(delta.unchanged, 0);
    }

    #[test]
    fn test_delta_missing_local_bitrate_does_not_force_rewrite() {
        let mut manifest = empty_manifest();
        manifest.synced_items = vec![make_synced_item(
            "a",
            "Track A",
            Some("Album"),
            Some("Artist"),
        )];
        let mut desired = make_desired("a", "Track A", Some("Album"), Some("Artist"));
        desired.original_bitrate = Some(320_000);

        let delta = calculate_delta(&[desired], &manifest);

        assert_eq!(delta.adds.len(), 0);
        assert_eq!(delta.deletes.len(), 0);
        assert_eq!(delta.id_changes.len(), 0);
        assert_eq!(delta.unchanged, 1);
    }

    #[test]
    fn test_delta_partial_overlap() {
        let mut manifest = empty_manifest();
        manifest.synced_items = vec![
            make_synced_item("a", "Track A", Some("Album"), Some("Artist")),
            make_synced_item("b", "Track B", Some("Album"), Some("Artist")),
        ];

        let desired = vec![
            make_desired("a", "Track A", Some("Album"), Some("Artist")),
            make_desired("c", "Track C", Some("Album"), Some("Artist")),
        ];

        let delta = calculate_delta(&desired, &manifest);
        assert_eq!(delta.adds.len(), 1);
        assert_eq!(delta.adds[0].jellyfin_id, "c");
        assert_eq!(delta.deletes.len(), 1);
        assert_eq!(delta.deletes[0].jellyfin_id, "b");
        assert_eq!(delta.id_changes.len(), 0);
        assert_eq!(delta.unchanged, 1);
    }

    #[test]
    fn test_delta_complete_replacement() {
        let mut manifest = empty_manifest();
        manifest.synced_items = vec![
            make_synced_item("a", "Track A", Some("Album"), Some("Artist")),
            make_synced_item("b", "Track B", Some("Album"), Some("Artist")),
        ];

        let desired = vec![
            make_desired("c", "Track C", Some("Album2"), Some("Artist2")),
            make_desired("d", "Track D", Some("Album2"), Some("Artist2")),
        ];

        let delta = calculate_delta(&desired, &manifest);
        assert_eq!(delta.adds.len(), 2);
        assert_eq!(delta.deletes.len(), 2);
        assert_eq!(delta.id_changes.len(), 0);
        assert_eq!(delta.unchanged, 0);
    }

    #[test]
    fn music_metadata_match_requires_new_audio_instead_of_id_reassignment() {
        let mut manifest = empty_manifest();
        manifest.synced_items = vec![make_synced_item(
            "old-id-1",
            "My Song",
            Some("My Album"),
            Some("My Artist"),
        )];

        // Matching tags cannot distinguish a replacement movement from a server rescan.
        let desired = vec![make_desired(
            "new-id-1",
            "My Song",
            Some("My Album"),
            Some("My Artist"),
        )];

        let delta = calculate_delta(&desired, &manifest);
        assert_eq!(delta.deletes.len(), 1);
        assert_eq!(delta.adds.len(), 1);
        assert!(delta.id_changes.is_empty());
        assert_eq!(delta.adds[0].jellyfin_id, "new-id-1");
        assert_eq!(delta.deletes[0].jellyfin_id, "old-id-1");
        assert_eq!(delta.unchanged, 0);
    }

    // ===== Story 4.2 Tests =====

    #[test]
    fn test_construct_desired_file_path_disc_number_matrix() {
        for (disc, track, expected) in [
            (Some(1), Some(1), "1-01 Intro.flac"),
            (Some(2), Some(3), "2-03 Intro.flac"),
            (None, Some(2), "1-02 Intro.flac"),
            (Some(0), Some(2), "1-02 Intro.flac"),
            (Some(2), None, "2-00 Intro.flac"),
            (Some(10), Some(123), "10-123 Intro.flac"),
        ] {
            let mut item = make_test_item("Intro", Some("Artist"), Some("Album"), track, Some("flac"));
            item.disc_number = disc;
            let path = construct_desired_file_path(Path::new("Music"), &item, None).unwrap().path;
            assert_eq!(path.file_name().unwrap(), expected);
        }
    }

    #[test]
    fn test_construct_desired_file_path_basic() {
        let managed = std::path::PathBuf::from("Music");
        let item = make_test_item(
            "Speak to Me",
            Some("Pink Floyd"),
            Some("The Dark Side of the Moon"),
            Some(1),
            Some("flac"),
        );

        let path = construct_desired_file_path(&managed, &item, None).unwrap().path;
        let expected = managed
            .join("Pink Floyd")
            .join("The Dark Side of the Moon")
            .join("1-01 Speak to Me.flac");
        assert_eq!(path, expected);
    }

    #[test]
    fn test_construct_desired_file_path_missing_fields_uses_defaults() {
        let managed = std::path::PathBuf::from("Music");
        let item = make_test_item("Unknown Track", None, None, None, None);

        let path = construct_desired_file_path(&managed, &item, None).unwrap().path;
        let expected = managed
            .join("Unknown Artist")
            .join("Unknown Album")
            .join("1-00 Unknown Track.mp3");
        assert_eq!(path, expected);
    }

    #[test]
    fn test_sanitize_path_component_replaces_invalid_chars() {
        assert_eq!(sanitize_path_component("Hello: World"), "Hello_ World");
        assert_eq!(sanitize_path_component("A<B>C"), "A_B_C");
        assert_eq!(sanitize_path_component("file/name\\test"), "file_name_test");
        assert_eq!(
            sanitize_path_component("pipe|question?star*"),
            "pipe_question_star_"
        );
        assert_eq!(sanitize_path_component("ok chars 123"), "ok chars 123");
    }

    #[test]
    fn test_sanitize_path_component_trims_whitespace() {
        assert_eq!(sanitize_path_component("  trimmed  "), "trimmed");
    }

    #[test]
    fn test_sanitize_path_component_strips_trailing_dots() {
        // FAT32/Windows forbids folder/file names ending with dots
        assert_eq!(sanitize_path_component("Once upon a..."), "Once upon a");
        assert_eq!(sanitize_path_component("Album..."), "Album");
        assert_eq!(sanitize_path_component("no dots"), "no dots");
        assert_eq!(sanitize_path_component("mid.dot.ok"), "mid.dot.ok");
    }

    #[test]
    fn test_truncate_component_strips_trailing_dots_without_truncation() {
        // Short component (no truncation needed) must still have trailing dots stripped
        assert_eq!(truncate_component("Once upon a...", 255), "Once upon a");
        assert_eq!(truncate_component("Album...", 255), "Album");
        assert_eq!(truncate_component("no dots", 255), "no dots");
    }

    #[tokio::test]
    async fn test_sync_operation_manager_lifecycle() {
        let manager = SyncOperationManager::new();

        // Create operation
        let op = manager.create_operation("op-1".to_string(), 10).await;
        assert_eq!(op.status, SyncStatus::Running);
        assert_eq!(op.files_total, 10);
        assert_eq!(op.files_completed, 0);
        assert_eq!(op.bytes_transferred, 0);
        assert_eq!(op.total_bytes, 0);

        // Get operation
        let fetched = manager.get_operation("op-1").await;
        assert!(fetched.is_some());
        assert_eq!(fetched.unwrap().id, "op-1");

        // Update operation
        let mut updated = manager.get_operation("op-1").await.unwrap();
        updated.files_completed = 5;
        updated.status = SyncStatus::Complete;
        manager.update_operation("op-1", updated).await;

        let final_op = manager.get_operation("op-1").await.unwrap();
        assert_eq!(final_op.files_completed, 5);
        assert_eq!(final_op.status, SyncStatus::Complete);

        // Non-existent operation
        assert!(manager.get_operation("non-existent").await.is_none());
    }

    #[test]
    fn test_pipeline_cancel_resets_for_next_pipeline() {
        let manager = SyncOperationManager::new();

        assert!(!manager.request_pipeline_cancel());
        {
            let _guard = manager.try_start_pipeline().unwrap();
            assert!(manager.request_pipeline_cancel());
            assert!(manager.is_pipeline_cancelled());
        }

        let _guard = manager.try_start_pipeline().unwrap();
        assert!(!manager.is_pipeline_cancelled());
    }

    #[test]
    fn test_delta_id_change_case_insensitive() {
        let mut manifest = empty_manifest();
        manifest.synced_items = vec![make_synced_item(
            "old-id",
            "my song",
            Some("my album"),
            Some("my artist"),
        )];

        let mut desired = vec![make_desired(
            "new-id",
            "My Song",
            Some("My Album"),
            Some("My Artist"),
        )];

        manifest.audiobook_path = Some("Music".into());
        manifest.synced_items[0].media_role = crate::device::MediaRole::Audiobook;
        desired[0].media_role = crate::device::MediaRole::Audiobook;
        let delta = calculate_delta(&desired, &manifest);
        assert_eq!(delta.deletes.len(), 0);
        assert_eq!(delta.adds.len(), 0);
        assert_eq!(delta.id_changes.len(), 1);
    }

    // ===== Story 4.3 Tests =====

    #[test]
    fn test_truncate_component_short_name_unchanged() {
        let name = "A".repeat(255);
        let result = truncate_component(&name, 255);
        assert_eq!(result.chars().count(), 255);
        assert_eq!(result, name);
    }

    #[test]
    fn test_truncate_component_300_char_name() {
        let name = "A".repeat(300);
        let result = truncate_component(&name, 255);
        assert_eq!(result.chars().count(), 255);
    }

    #[test]
    fn test_truncate_component_trailing_dots_stripped() {
        // Build a string that is exactly 255 chars with trailing dots
        let base = "A".repeat(250);
        let name = format!("{}.....X", base); // 257 chars; after take(255): 250 A's + 5 dots
        let result = truncate_component(&name, 255);
        assert!(!result.ends_with('.'), "Trailing dots must be stripped");
        assert!(result.chars().count() <= 255);
    }

    #[test]
    fn test_truncate_component_trailing_spaces_stripped() {
        // Build a string that truncates to trailing spaces
        let base = "A".repeat(250);
        let name = format!("{}     X", base); // 257 chars; after take(255): 250 A's + 5 spaces
        let result = truncate_component(&name, 255);
        assert!(!result.ends_with(' '), "Trailing spaces must be stripped");
        assert!(result.chars().count() <= 255);
    }

    #[test]
    fn test_construct_desired_file_path_short_name_no_original_name() {
        let managed = std::path::PathBuf::from("Music");
        let item = make_test_item(
            "Short Track",
            Some("Artist"),
            Some("Album"),
            Some(1),
            Some("flac"),
        );
        let result = construct_desired_file_path(&managed, &item, None).unwrap();
        assert!(
            result.original_name.is_none(),
            "original_name must be None for short names"
        );
    }

    #[test]
    fn test_construct_desired_file_path_long_filename_extension_preserved() {
        let long_track_name: String = "A".repeat(300);
        let managed = std::path::PathBuf::from("Music");
        let item = make_test_item(
            &long_track_name,
            Some("Artist"),
            Some("Album"),
            Some(1),
            Some("flac"),
        );
        let result = construct_desired_file_path(&managed, &item, None).unwrap();

        let filename = result.path.file_name().unwrap().to_string_lossy();
        assert!(filename.starts_with("1-01 "));
        assert!(
            filename.ends_with(".flac"),
            "Extension must be .flac, got: {}",
            filename
        );
        assert!(
            filename.chars().count() <= 255,
            "Filename too long: {} chars",
            filename.chars().count()
        );
        assert!(
            result.original_name.is_some(),
            "original_name must be set when truncated"
        );
        assert_eq!(result.original_name.unwrap(), long_track_name);
    }

    #[test]
    fn test_construct_desired_file_path_extension_override() {
        let managed = std::path::PathBuf::from("Music");
        let item = make_test_item(
            "K.",
            Some("Cigarettes After Sex"),
            Some("Cigarettes After Sex"),
            Some(1),
            Some("flac"),
        );

        let result = construct_desired_file_path(&managed, &item, Some("mp3")).unwrap();
        let filename = result.path.file_name().unwrap().to_string_lossy();

        assert_eq!(filename, "1-01 K.mp3");
    }

    #[test]
    fn test_construct_desired_file_path_long_album_artist_truncated() {
        let long_artist: String = "B".repeat(300);
        let long_album: String = "C".repeat(300);
        let managed = std::path::PathBuf::from("Music");
        let mut item = make_test_item(
            "Track",
            Some("Performer"),
            Some(&long_album),
            Some(1),
            Some("mp3"),
        );
        item.album_artist = Some(long_artist);
        let result = construct_desired_file_path(&managed, &item, None).unwrap();

        let components: Vec<_> = result.path.components().collect();
        // path = Music / artist / album / filename
        // components[1] = artist, components[2] = album
        let artist_comp = components[1].as_os_str().to_string_lossy();
        let album_comp = components[2].as_os_str().to_string_lossy();
        assert!(
            artist_comp.chars().count() <= 255,
            "Artist component too long: {} chars",
            artist_comp.chars().count()
        );
        assert!(
            album_comp.chars().count() <= 255,
            "Album component too long: {} chars",
            album_comp.chars().count()
        );
    }

    // ===== Code Review Fix Tests =====

    #[test]
    fn test_truncate_component_all_dots_returns_fallback() {
        // All-dots string truncates and strips to empty → fallback "_"
        let dots = ".".repeat(300);
        let result = truncate_component(&dots, 255);
        assert_eq!(result, "_", "All-dots component must fall back to '_'");
    }

    #[test]
    fn test_truncate_component_all_spaces_returns_fallback() {
        // All-spaces string truncates and strips to empty → fallback "_"
        let spaces = " ".repeat(300);
        let result = truncate_component(&spaces, 255);
        assert_eq!(result, "_", "All-spaces component must fall back to '_'");
    }

    #[test]
    fn test_truncate_filename_pathological_extension_preserves_dot() {
        // Extension longer than max_len — must still return something with a dot
        let long_ext = "x".repeat(300);
        let result = truncate_filename("base", &long_ext, 255);
        assert!(
            result.starts_with('.'),
            "Result must start with '.' to preserve extension: {}",
            result
        );
        assert!(
            result.chars().count() <= 256,
            "Result should be close to limit: {} chars",
            result.chars().count()
        );
    }

    #[test]
    fn test_truncate_filename_pathological_does_not_drop_extension_entirely() {
        // Verify old bug is fixed: no extensionless filename returned
        let long_ext = "flac".repeat(70); // ~280 chars
        let result = truncate_filename("01 - Track", &long_ext, 255);
        assert!(
            result.contains('.'),
            "Extension dot must be present: {}",
            result
        );
    }

    #[test]
    fn test_calculate_delta_id_change_preserves_original_name() {
        let mut manifest = empty_manifest();
        manifest.synced_items = vec![{
            let mut item =
                make_synced_item("old-id", "My Song", Some("My Album"), Some("My Artist"));
            item.original_name = Some("My Very Long Song Name That Was Truncated".to_string());
            item
        }];

        let mut desired = vec![make_desired(
            "new-id",
            "My Song",
            Some("My Album"),
            Some("My Artist"),
        )];
        manifest.audiobook_path = Some("Music".into());
        manifest.synced_items[0].media_role = crate::device::MediaRole::Audiobook;
        desired[0].media_role = crate::device::MediaRole::Audiobook;
        let delta = calculate_delta(&desired, &manifest);

        assert_eq!(delta.id_changes.len(), 1);
        assert_eq!(
            delta.id_changes[0].original_name,
            Some("My Very Long Song Name That Was Truncated".to_string()),
            "original_name must be preserved through ID changes"
        );
    }

    #[test]
    fn test_calculate_delta_id_change_no_original_name_stays_none() {
        let mut manifest = empty_manifest();
        manifest.synced_items = vec![make_synced_item(
            "old-id",
            "Short Song",
            Some("Album"),
            Some("Artist"),
        )];

        let mut desired = vec![make_desired(
            "new-id",
            "Short Song",
            Some("Album"),
            Some("Artist"),
        )];
        manifest.audiobook_path = Some("Music".into());
        manifest.synced_items[0].media_role = crate::device::MediaRole::Audiobook;
        desired[0].media_role = crate::device::MediaRole::Audiobook;
        let delta = calculate_delta(&desired, &manifest);

        assert_eq!(delta.id_changes.len(), 1);
        assert!(
            delta.id_changes[0].original_name.is_none(),
            "original_name must stay None when no truncation occurred"
        );
    }

    #[test]
    fn test_calculate_delta_does_not_infer_id_change_when_provider_album_differs() {
        let mut synced = make_synced_item("old-id", "Same Song", Some("Album"), Some("Artist"));
        synced.provider_album_id = Some("album-old".to_string());

        let mut desired = make_desired("new-id", "Same Song", Some("Album"), Some("Artist"));
        desired.provider_album_id = Some("album-new".to_string());

        let mut manifest = empty_manifest();
        manifest.synced_items = vec![synced];

        let delta = calculate_delta(&[desired], &manifest);

        assert_eq!(delta.id_changes.len(), 0);
        assert_eq!(delta.adds.len(), 1);
        assert_eq!(delta.deletes.len(), 1);
    }

    #[test]
    fn test_calculate_delta_does_not_infer_id_change_when_track_number_differs() {
        let mut synced = make_synced_item("old-id", "Same Song", Some("Album"), Some("Artist"));
        synced.track_number = Some(1);

        let mut desired = make_desired("new-id", "Same Song", Some("Album"), Some("Artist"));
        desired.track_number = Some(2);

        let mut manifest = empty_manifest();
        manifest.synced_items = vec![synced];

        let delta = calculate_delta(&[desired], &manifest);

        assert_eq!(delta.id_changes.len(), 0);
        assert_eq!(delta.adds.len(), 1);
        assert_eq!(delta.deletes.len(), 1);
    }

    #[test]
    fn podcast_path_uses_show_and_publication_date() {
        let mut desired = make_desired("episode", "News", Some("Talks"), None);
        desired.media_role = crate::device::MediaRole::Podcast;
        desired.track_number = Some(20260924);
        let mut manifest = empty_manifest();
        manifest.podcast_path = Some("Podcasts".into());
        let delta = calculate_delta(&[desired], &manifest);
        let path = construct_desired_file_path(Path::new("Podcasts"), &delta.adds[0], Some("mp3"))
            .unwrap()
            .path;
        assert_eq!(
            path,
            Path::new("Podcasts")
                .join("Talks")
                .join("20260924 - News.mp3")
        );
    }

    #[test]
    fn podcast_path_without_date_is_deterministic() {
        let mut desired = make_desired("episode", "News", Some("Talks"), None);
        desired.media_role = crate::device::MediaRole::Podcast;
        let delta = calculate_delta(&[desired], &empty_manifest());
        let path = construct_desired_file_path(Path::new("Podcasts"), &delta.adds[0], Some("mp3"))
            .unwrap()
            .path;
        assert_eq!(
            path,
            Path::new("Podcasts")
                .join("Talks")
                .join("Undated - News.mp3")
        );
    }

    #[test]
    fn music_path_keeps_artist_album_and_track_number() {
        let mut desired = make_desired("song", "News", Some("Album"), Some("Artist"));
        desired.track_number = Some(3);
        let delta = calculate_delta(&[desired], &empty_manifest());
        let path = construct_desired_file_path(Path::new("Music"), &delta.adds[0], Some("mp3"))
            .unwrap()
            .path;
        assert_eq!(
            path,
            Path::new("Music")
                .join("Artist")
                .join("Album")
                .join("1-03 News.mp3")
        );
    }

    #[test]
    fn test_format_id_change_diagnostics_includes_sample_and_omitted_count() {
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![],
            deletes: vec![],
            id_changes: vec![
                annotate_id_change(
                    SyncIdChangeItem {
                        is_auto_fill: None,
                        media_role: crate::device::MediaRole::Music,
                        old_jellyfin_id: "old-1".to_string(),
                        new_jellyfin_id: "new-1".to_string(),
                        old_local_path: "Music/A/Track.flac".to_string(),
                        name: "Track".to_string(),
                        album: Some("Album".to_string()),
                        artist: Some("Artist".to_string()),
                        size_bytes: 123,
                        etag: None,
                        provider_album_id: Some("album-1".to_string()),
                        provider_content_type: Some("audio/flac".to_string()),
                        provider_suffix: Some("flac".to_string()),
                        original_name: None,
                        reason_code: None,
                        reason: None,
                        source_server_id: None,
                    },
                    "server-id-change",
                ),
                annotate_id_change(
                    SyncIdChangeItem {
                        is_auto_fill: None,
                        media_role: crate::device::MediaRole::Music,
                        old_jellyfin_id: "old-2".to_string(),
                        new_jellyfin_id: "new-2".to_string(),
                        old_local_path: "Music/A/Other.flac".to_string(),
                        name: "Other".to_string(),
                        album: None,
                        artist: None,
                        size_bytes: 456,
                        etag: None,
                        provider_album_id: None,
                        provider_content_type: None,
                        provider_suffix: None,
                        original_name: None,
                        reason_code: None,
                        reason: None,
                        source_server_id: None,
                    },
                    "server-id-change",
                ),
            ],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let diagnostics = format_id_change_diagnostics(&delta, 1);

        assert!(diagnostics.contains("old-1 -> new-1"));
        assert!(diagnostics.contains("provider_album_id=Some(\"album-1\")"));
        assert!(diagnostics.contains("... 1 more"));
        assert!(!diagnostics.contains("old-2 -> new-2"));
    }

    #[test]
    fn test_synced_item_original_name_serializes_as_camel_case() {
        let item = crate::device::SyncedItem {
            is_auto_fill: false,
            media_role: crate::device::MediaRole::Music,
            jellyfin_id: "id1".to_string(),
            name: "Truncated Track".to_string(),
            album: None,
            artist: None,
            local_path: "Music/Track.flac".to_string(),
            size_bytes: 1000,
            synced_at: "2026-01-01".to_string(),
            original_name: Some("Very Long Original Track Name".to_string()),
            etag: None,
            provider_album_id: None,
            provider_content_type: None,
            provider_suffix: None,
            original_bitrate: None,
            original_container: None,
            track_number: None,
            server_id: None,
        };

        let value = serde_json::to_value(&item).unwrap();
        assert!(
            value.get("originalName").is_some(),
            "Field must serialize as 'originalName' (camelCase)"
        );
        assert_eq!(
            value["originalName"].as_str().unwrap(),
            "Very Long Original Track Name"
        );
        assert!(
            value.get("original_name").is_none(),
            "snake_case key must not appear"
        );
    }

    // ===== Story 4.7 Tests =====

    fn make_playlist_synced_item(id: &str, local_path: &str) -> crate::device::SyncedItem {
        crate::device::SyncedItem {
            is_auto_fill: false,
            media_role: crate::device::MediaRole::Music,
            jellyfin_id: id.to_string(),
            name: local_path.to_string(),
            album: None,
            artist: None,
            local_path: local_path.to_string(),
            size_bytes: 1_000_000,
            synced_at: "2026-04-01T00:00:00Z".to_string(),
            original_name: None,
            etag: None,
            provider_album_id: None,
            provider_content_type: None,
            provider_suffix: None,
            original_bitrate: None,
            original_container: None,
            track_number: None,
            server_id: None,
        }
    }

    #[tokio::test]
    async fn audiobook_playlists_order_mixed_parts_and_repair_without_audio() {
        use crate::device::{ChapterMember, MediaRole};
        let root = tempfile::tempdir().unwrap();
        let folder = "Books/Author/Book";
        let path = |name: &str| format!("{folder}/{name}");
        let playlist = path("Book.m3u");
        let first = path("02 - 01 - Opening.flac");
        let second = path("02 - 02 - Ending.flac");
        let last = path("10 - Final.m4b");
        std::fs::create_dir_all(root.path().join(folder)).unwrap();
        for file in [&first, &second, &last] {
            std::fs::write(root.path().join(file), b"audio").unwrap();
        }
        let mut manifest = empty_manifest();
        manifest.audiobook_path = Some("Books".into());
        manifest.playlist_path = Some("Playlists".into());
        manifest.synced_items = [(10, &last), (2, &first)].into_iter().map(|(number, file)| {
            let mut item = make_playlist_synced_item(&number.to_string(), file);
            item.media_role = MediaRole::Audiobook;
            item.album = Some("Book".into());
            item.track_number = Some(number);
            item.size_bytes = if number == 2 { 10 } else { 5 };
            item
        }).collect();
        manifest.audiobook_exports.parts.insert(first.clone(), vec![
            ChapterMember { path: first.clone(), size_bytes: 5 },
            ChapterMember { path: second.clone(), size_bytes: 5 },
        ]);
        let devices = Arc::new(crate::device::DeviceManager::new(Arc::new(crate::db::Database::memory().unwrap())));
        let io: Arc<dyn crate::device_io::DeviceIO> = Arc::new(crate::device_io::MscBackend::new(root.path().into()));
        crate::device::write_manifest(io.clone(), &manifest).await.unwrap();
        devices.handle_device_detected(root.path().into(), manifest, io.clone()).await.unwrap();
        devices.set_test_sync_io(root.path(), io.clone()).await;
        let run = |deletes| {
            let devices = devices.clone();
            async move {
                let target: SyncTarget = devices.get_selected_sync_target().await.unwrap().into();
                let plan = crate::sync_plan::SyncPlan::from_delta(SyncDelta { deletes,
                    adds: vec![], id_changes: vec![], unchanged: 2, playlists: vec![],
                    provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![],
                }, &target.manifest).unwrap();
                assert!(plan.adds.is_empty());
                let operations = Arc::new(SyncOperationManager::new());
                operations.create_operation("book-playlist".into(), plan.deletes.len()).await;
                let (_, errors) = execute_plan_sync_with_protection(&plan, &target, None,
                    operations, "book-playlist".into(), devices, None).await.unwrap();
                assert!(errors.is_empty(), "{errors:?}");
            }
        };

        // Recreate it while all audio is unchanged, including on the second run.
        let expected = "#EXTM3U
02 - 01 - Opening.flac
02 - 02 - Ending.flac
10 - Final.m4b
";
        for _ in 0..2 {
            run(vec![]).await;
            assert_eq!(std::fs::read_to_string(root.path().join(&playlist)).unwrap(), expected);
            std::fs::remove_file(root.path().join(&playlist)).unwrap();
        }
        let mut current = devices.get_current_device().await.unwrap();
        current.transcoding_profile_dirty = false;
        std::fs::remove_file(root.path().join(&second)).unwrap();
        assert!(!audiobook::resident_exists(&current, &first, io.as_ref()).await.unwrap());
        assert_eq!(capacity_manifest_with_existing_files(&current, io.as_ref()).await.unwrap().synced_items.len(), 1);
        let mut desired = make_desired("2", "Part two", Some("Book"), Some("Author"));
        desired.media_role = MediaRole::Audiobook;
        desired.track_number = Some(2);
        let desired = [desired];
        let mut repair = calculate_delta(&desired, &current);
        augment_delta_with_existence_check(&mut repair, &desired, &current, io.as_ref()).await.unwrap();
        assert_eq!(repair.adds.len(), 1);
        assert_eq!(repair.adds[0].reason_code.as_deref(), Some("device-file-missing"));
        std::fs::write(root.path().join(&second), b"audio").unwrap();

        // A user edit ends playlist ownership. Removing the split part retires all
        // of its members and keeps both the user's playlist and direct copy.
        run(vec![]).await;
        std::fs::write(root.path().join(&playlist), "# user playlist
").unwrap();
        devices.update_manifest(|manifest| {
            // A matching size cannot prove that a failed replacement was published.
            manifest.audiobook_exports.pending.insert(second.clone(), crate::device::PendingChapter {
                size_bytes: 5, hash: blake3::hash(b"audio").to_hex().to_string(),
            });
        }).await.unwrap();
        for _ in 0..2 {
            // A second interruption occurs before any replacement reaches the writer.
            run(vec![]).await;
            let durable = read_persisted_manifest(root.path());
            assert!(durable.audiobook_exports.pending.contains_key(&second));
            assert!(!audiobook::resident_exists(&durable, &first, io.as_ref()).await.unwrap());
        }
        run(vec![SyncDeleteItem { jellyfin_id: "2".into(), local_path: first.clone(), name: "Part two".into(),
            reason_code: None, reason: None }]).await;
        assert_eq!(std::fs::read_to_string(root.path().join(playlist)).unwrap(), "# user playlist
");
        assert!(!root.path().join(first).exists());
        assert!(!root.path().join(second).exists());
        assert!(root.path().join(last).exists());
        assert!(devices.get_current_device().await.unwrap().audiobook_exports.is_empty());
    }

    #[tokio::test]
    async fn audiobook_playlist_for_legacy_direct_copies_is_retired_when_one_remains() {
        use crate::device::MediaRole;
        let root = tempfile::tempdir().unwrap();
        let folder = "Books/Author/Book";
        let early = format!("{folder}/2 - Early.m4b");
        let late = format!("{folder}/10 - Late.m4b");
        let playlist = root.path().join(folder).join("Book.m3u");
        let io: Arc<dyn crate::device_io::DeviceIO> = Arc::new(crate::device_io::MscBackend::new(root.path().into()));
        io.ensure_dir(folder).await.unwrap();
        let fixture = include_bytes!("../tests/fixtures/audiobookshelf/tags/chapters-faststart.m4a");
        for path in [&early, &late] {
            io.write_with_verify(path, fixture).await.unwrap();
        }
        let mut manifest = empty_manifest();
        manifest.audiobook_path = Some("Books".into());
        manifest.synced_items = [("late", &late), ("early", &early)].into_iter().map(|(id, path)| {
            let mut row = make_playlist_synced_item(id, path);
            row.album = Some("Book".into());
            row.media_role = MediaRole::Audiobook;
            row.size_bytes = fixture.len() as u64;
            row
        }).collect();
        let devices = Arc::new(crate::device::DeviceManager::new(Arc::new(crate::db::Database::memory().unwrap())));
        crate::device::write_manifest(io.clone(), &manifest).await.unwrap();
        devices.handle_device_detected(root.path().into(), manifest, io.clone()).await.unwrap();
        let temp_sibling = playlist.with_extension("m3u.tmp");
        for phase in 0..4 {
            let connection: Arc<dyn crate::device_io::DeviceIO> = if phase == 0 {
                let fault = BlockingFirstWriteDeviceIo::new(io.clone());
                fault.fail_after_artwork_publication.store(true, Ordering::SeqCst);
                fault
            } else {
                io.clone()
            };
            devices.set_test_sync_io(root.path(), connection).await;
            if phase == 2 {
                std::fs::write(&temp_sibling, b"user file").unwrap();
                devices.update_manifest(|manifest| {
                    manifest.synced_items.iter_mut().find(|item| item.jellyfin_id == "early").unwrap().track_number = Some(11);
                }).await.unwrap();
            }
            let remove = phase == 3;
            let target: SyncTarget = devices.get_selected_sync_target().await.unwrap().into();
            let deletes = remove.then(|| SyncDeleteItem {
                jellyfin_id: "early".into(), local_path: early.clone(), name: "Early".into(),
                reason_code: None, reason: None,
            }).into_iter().collect();
            let plan = crate::sync_plan::SyncPlan::from_delta(SyncDelta {
                deletes, adds: vec![], id_changes: vec![], unchanged: 2, playlists: vec![],
                provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![],
            }, &target.manifest).unwrap();
            let operations = Arc::new(SyncOperationManager::new());
            operations.create_operation("direct-book-playlist".into(), plan.deletes.len()).await;
            let (_, errors) = execute_plan_sync_with_protection(&plan, &target, None,
                operations, "direct-book-playlist".into(), devices.clone(), None).await.unwrap();
            let durable = read_persisted_manifest(root.path());
            let path = format!("{folder}/Book.m3u");
            if phase == 0 {
                assert_eq!(errors.len(), 1, "{errors:?}");
                assert!(errors[0].error_message.contains("injected interruption"));
                assert!(durable.audiobook_exports.pending_playlists.contains_key(&path));
                assert!(!durable.audiobook_exports.playlists.contains_key(&path));
                assert!(playlist.exists());
                continue;
            }
            assert!(errors.is_empty(), "{errors:?}");
            assert!(durable.audiobook_exports.pending_playlists.is_empty());
            if phase == 1 {
                assert_eq!(std::fs::read_to_string(&playlist).unwrap(), "#EXTM3U\n2 - Early.m4b\n10 - Late.m4b\n");
                assert!(durable.audiobook_exports.playlists.contains_key(&path));
            }
            if phase == 2 {
                assert_eq!(std::fs::read_to_string(&playlist).unwrap(), "#EXTM3U\n10 - Late.m4b\n2 - Early.m4b\n");
                assert_eq!(std::fs::read(&temp_sibling).unwrap(), b"user file");
            }
        }
        assert!(!playlist.exists());
        assert_eq!(std::fs::read(root.path().join(late)).unwrap(), fixture);
        assert!(devices.get_current_device().await.unwrap().audiobook_exports.is_empty());
    }

    #[tokio::test]
    async fn audiobook_playlist_collisions_keep_provider_books_separate() {
        use crate::device::MediaRole;
        let root = tempfile::tempdir().unwrap();
        let folder = "Books/Author/Shared title";
        let io: Arc<dyn crate::device_io::DeviceIO> = Arc::new(crate::device_io::MscBackend::new(root.path().into()));
        io.ensure_dir(folder).await.unwrap();
        let mut manifest = empty_manifest();
        manifest.audiobook_path = Some("Books".into());
        for server in ["first", "second"] {
            for number in [2, 10] {
                let name = format!("{number:02} - {server}.m4b");
                let path = format!("{folder}/{name}");
                io.write_with_verify(&path, b"audio").await.unwrap();
                let mut row = make_playlist_synced_item(&name, &path);
                row.media_role = MediaRole::Audiobook;
                row.album = Some("Shared title".into());
                row.provider_album_id = Some("same-source-id".into());
                row.server_id = Some(server.into());
                row.track_number = Some(number);
                manifest.synced_items.push(row);
            }
        }
        let devices = Arc::new(crate::device::DeviceManager::new(Arc::new(crate::db::Database::memory().unwrap())));
        crate::device::write_manifest(io.clone(), &manifest).await.unwrap();
        devices.handle_device_detected(root.path().into(), manifest, io.clone()).await.unwrap();
        devices.set_test_sync_io(root.path(), io.clone()).await;
        let mut last_paths = Vec::new();
        for _ in 0..2 {
            let target: SyncTarget = devices.get_selected_sync_target().await.unwrap().into();
            let plan = crate::sync_plan::SyncPlan::from_delta(SyncDelta {
                deletes: vec![], adds: vec![], id_changes: vec![], unchanged: 4, playlists: vec![],
                provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![],
            }, &target.manifest).unwrap();
            let operations = Arc::new(SyncOperationManager::new());
            operations.create_operation("colliding-book-playlists".into(), 0).await;
            let (_, errors) = execute_plan_sync_with_protection(&plan, &target, None,
                operations, "colliding-book-playlists".into(), devices.clone(), None).await.unwrap();
            assert!(errors.is_empty(), "{errors:?}");
            let current = devices.get_current_device().await.unwrap();
            let paths: Vec<_> = current.audiobook_exports.playlists.keys().cloned().collect();
            assert_eq!(paths.len(), 2);
            assert!(paths.iter().all(|path| path.contains("/Shared title [")));
            let bodies: HashSet<_> = paths.iter().map(|path| std::fs::read_to_string(root.path().join(path)).unwrap()).collect();
            for server in ["first", "second"] {
                assert!(bodies.contains(&format!("#EXTM3U\n02 - {server}.m4b\n10 - {server}.m4b\n")));
            }
            if !last_paths.is_empty() { assert_eq!(paths, last_paths); }
            last_paths = paths;
        }
    }

    #[test]
    fn test_calculate_delta_cleans_up_tracks_outside_current_music_folder() {
        let desired = vec![DesiredItem { artwork: None,source_audio: Default::default(), disc_number: None,
            album_artist: None,
            duration_seconds: 0,
            media_role: crate::device::MediaRole::Music,
            jellyfin_id: "t1".to_string(),
            name: "Song".to_string(),
            album: Some("Album".to_string()),
            artist: Some("Artist".to_string()),
            size_bytes: 10,
            etag: None,
            provider_album_id: None,
            provider_content_type: None,
            provider_suffix: Some("flac".to_string()),
            original_bitrate: None,
            track_number: None,
            server_id: None,
        }];
        let mut manifest = empty_manifest();
        manifest.managed_paths = vec!["Audio".to_string()];
        manifest.synced_items = vec![make_playlist_synced_item(
            "t1",
            "Music/Artist/Album/01 - Song.flac",
        )];

        let delta = calculate_delta(&desired, &manifest);

        assert_eq!(
            delta.adds.len(),
            1,
            "track should be rewritten under Audio/"
        );
        assert_eq!(
            delta.deletes.len(),
            1,
            "old Music/ file should be cleaned up"
        );
        assert_eq!(
            delta.deletes[0].local_path,
            "Music/Artist/Album/01 - Song.flac"
        );
        assert_eq!(delta.unchanged, 0);
    }

    #[test]
    fn test_relative_device_path_from_sibling_playlist_folder() {
        assert_eq!(
            relative_device_path_from_folder("Playlists", "Music/A/B/01 - Song.flac"),
            "../Music/A/B/01 - Song.flac"
        );
        assert_eq!(
            relative_device_path_from_folder("Music", "Music/A/B/01 - Song.flac"),
            "A/B/01 - Song.flac"
        );
    }

    #[test]
    fn test_relative_device_path_preserves_case_distinct_folders() {
        assert_eq!(
            relative_device_path_from_folder("music", "Music/A/B/01 - Song.flac"),
            "../Music/A/B/01 - Song.flac"
        );
    }

    #[test]
    fn test_calculate_delta_does_not_convert_relocation_to_id_change() {
        let desired = vec![DesiredItem { artwork: None,source_audio: Default::default(), disc_number: None,
            album_artist: None,
            duration_seconds: 0,
            media_role: crate::device::MediaRole::Music,
            jellyfin_id: "new-id".to_string(),
            name: "Song".to_string(),
            album: Some("Album".to_string()),
            artist: Some("Artist".to_string()),
            size_bytes: 10,
            etag: None,
            provider_album_id: None,
            provider_content_type: None,
            provider_suffix: Some("flac".to_string()),
            original_bitrate: None,
            track_number: None,
            server_id: None,
        }];
        let mut manifest = empty_manifest();
        manifest.managed_paths = vec!["Audio".to_string()];
        manifest.synced_items = vec![crate::device::SyncedItem {
            is_auto_fill: false,
            media_role: crate::device::MediaRole::Music,
            jellyfin_id: "old-id".to_string(),
            name: "Song".to_string(),
            album: Some("Album".to_string()),
            artist: Some("Artist".to_string()),
            local_path: "Music/Artist/Album/01 - Song.flac".to_string(),
            size_bytes: 10,
            synced_at: "2026-01-01T00:00:00Z".to_string(),
            original_name: None,
            etag: None,
            provider_album_id: None,
            provider_content_type: None,
            provider_suffix: Some("flac".to_string()),
            original_bitrate: None,
            original_container: None,
            track_number: None,
            server_id: None,
        }];

        let delta = calculate_delta(&desired, &manifest);

        assert_eq!(delta.adds.len(), 1);
        assert_eq!(delta.deletes.len(), 1);
        assert_eq!(delta.id_changes.len(), 0);
    }

    #[tokio::test]
    async fn test_generate_m3u_basic() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let device_path = tmp_dir.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();

        let playlist_items = vec![
            PlaylistSyncItem {
                jellyfin_id: "pl1".to_string(),
                name: "My Playlist".to_string(),
                tracks: vec![
                    PlaylistTrackInfo {
                        jellyfin_id: "t1".to_string(),
                        artist: Some("Pink Floyd".to_string()),
                        run_time_seconds: 210,
                    },
                    PlaylistTrackInfo {
                        jellyfin_id: "t2".to_string(),
                        artist: Some("Pink Floyd".to_string()),
                        run_time_seconds: 180,
                    },
                    PlaylistTrackInfo {
                        jellyfin_id: "t3".to_string(),
                        artist: None,
                        run_time_seconds: -1,
                    },
                ],
            },
            PlaylistSyncItem {
                jellyfin_id: "pl2".to_string(),
                name: "Second Playlist".to_string(),
                tracks: vec![PlaylistTrackInfo {
                    jellyfin_id: "t4".to_string(),
                    artist: Some("Artist".to_string()),
                    run_time_seconds: 300,
                }],
            },
        ];

        let all_synced = vec![
            make_playlist_synced_item("t1", "Music/Pink Floyd/The Wall/01 - In the Flesh.flac"),
            make_playlist_synced_item("t2", "Music/Pink Floyd/The Wall/02 - The Thin Ice.flac"),
            make_playlist_synced_item("t3", "Music/Various/Album/03 - Unknown.mp3"),
            make_playlist_synced_item("t4", "Music/Artist/Album/01 - Track.flac"),
        ];

        let mut manifest = empty_manifest();
        let device_io =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));
        let warnings = generate_m3u_files(
            &playlist_items,
            device_path,
            &managed_path,
            &all_synced,
            &mut manifest,
            device_io,
        )
        .await;

        // No warnings expected (all tracks resolved)
        assert!(
            warnings.is_empty(),
            "Expected no warnings, got: {:?}",
            warnings
        );

        // .m3u files should be in the Music folder, not the device root
        let m3u1 = managed_path.join("My Playlist.m3u");
        let m3u2 = managed_path.join("Second Playlist.m3u");
        assert!(m3u1.exists(), "My Playlist.m3u should exist in Music/");
        assert!(m3u2.exists(), "Second Playlist.m3u should exist in Music/");
        assert!(
            !device_path.join("My Playlist.m3u").exists(),
            ".m3u must NOT be at device root"
        );

        // Check content — paths are relative to Music/, so no "Music/" prefix
        let content1 = tokio::fs::read_to_string(&m3u1).await.unwrap();
        assert!(content1.starts_with("#EXTM3U\n"), "Must start with #EXTM3U");
        assert!(content1.contains("#EXTINF:210,Pink Floyd - 01 - In the Flesh"));
        assert!(content1.contains("Pink Floyd/The Wall/01 - In the Flesh.flac"));
        assert!(
            !content1.contains("Music/Pink Floyd"),
            "Path must NOT include Music/ prefix"
        );
        assert!(
            content1.contains("#EXTINF:-1,03 - Unknown"),
            "No-artist track uses filename only"
        );

        // manifest.playlists should have two entries
        assert_eq!(manifest.playlists.len(), 2);
        let entry1 = manifest
            .playlists
            .iter()
            .find(|e| e.jellyfin_id == "pl1")
            .unwrap();
        assert_eq!(entry1.track_count, 3);
        assert_eq!(entry1.track_ids, vec!["t1", "t2", "t3"]);
    }

    #[tokio::test]
    async fn test_generate_m3u_uses_custom_playlist_folder_and_relative_track_paths() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let device_path = tmp_dir.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();

        let playlist_items = vec![PlaylistSyncItem {
            jellyfin_id: "pl1".to_string(),
            name: "Road".to_string(),
            tracks: vec![PlaylistTrackInfo {
                jellyfin_id: "t1".to_string(),
                artist: Some("Artist".to_string()),
                run_time_seconds: 120,
            }],
        }];
        let all_synced = vec![make_playlist_synced_item(
            "t1",
            "Music/Artist/Album/01 - Song.flac",
        )];
        let mut manifest = empty_manifest();
        manifest.playlist_path = Some("Playlists".to_string());
        let device_io =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));

        let warnings = generate_m3u_files(
            &playlist_items,
            device_path,
            &managed_path,
            &all_synced,
            &mut manifest,
            device_io,
        )
        .await;

        assert!(warnings.is_empty(), "No warnings expected: {:?}", warnings);
        let m3u_path = device_path.join("Playlists").join("Road.m3u");
        assert!(
            m3u_path.exists(),
            "playlist should be written to Playlists/"
        );
        assert!(
            !managed_path.join("Road.m3u").exists(),
            "playlist should not be written to Music/"
        );
        let content = tokio::fs::read_to_string(&m3u_path).await.unwrap();
        assert!(
            content.contains("../Music/Artist/Album/01 - Song.flac"),
            "track path should be relative from playlist folder: {content}"
        );
    }

    #[tokio::test]
    async fn test_generate_m3u_removes_manifest_owned_legacy_playlist_from_music_folder() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let device_path = tmp_dir.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();
        tokio::fs::write(managed_path.join("Road.m3u"), b"#EXTM3U\n")
            .await
            .unwrap();

        let playlist_items = vec![PlaylistSyncItem {
            jellyfin_id: "pl1".to_string(),
            name: "Road".to_string(),
            tracks: vec![PlaylistTrackInfo {
                jellyfin_id: "t1".to_string(),
                artist: None,
                run_time_seconds: 120,
            }],
        }];
        let all_synced = vec![make_playlist_synced_item(
            "t1",
            "Music/Artist/Album/01 - Song.flac",
        )];
        let mut manifest = empty_manifest();
        manifest.playlist_path = Some("Playlists".to_string());
        manifest
            .playlists
            .push(crate::device::PlaylistManifestEntry {
                jellyfin_id: "pl1".to_string(),
                filename: "Music/Road.m3u".to_string(),
                track_count: 1,
                track_ids: vec!["t1".to_string()],
                last_modified: "2026-01-01T00:00:00Z".to_string(),
            });
        let device_io =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));

        let warnings = generate_m3u_files(
            &playlist_items,
            device_path,
            &managed_path,
            &all_synced,
            &mut manifest,
            device_io,
        )
        .await;

        assert!(warnings.is_empty(), "No warnings expected: {:?}", warnings);
        assert!(
            !managed_path.join("Road.m3u").exists(),
            "old Music/ playlist should be removed"
        );
        assert!(device_path.join("Playlists").join("Road.m3u").exists());
    }

    #[tokio::test]
    async fn test_generate_m3u_does_not_delete_unowned_same_name_legacy_playlist() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let device_path = tmp_dir.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();
        tokio::fs::write(managed_path.join("Road.m3u"), b"#EXTM3U\n")
            .await
            .unwrap();

        let playlist_items = vec![PlaylistSyncItem {
            jellyfin_id: "pl1".to_string(),
            name: "Road".to_string(),
            tracks: vec![PlaylistTrackInfo {
                jellyfin_id: "t1".to_string(),
                artist: None,
                run_time_seconds: 120,
            }],
        }];
        let all_synced = vec![make_playlist_synced_item(
            "t1",
            "Music/Artist/Album/01 - Song.flac",
        )];
        let mut manifest = empty_manifest();
        manifest.playlist_path = Some("Playlists".to_string());
        manifest
            .playlists
            .push(crate::device::PlaylistManifestEntry {
                jellyfin_id: "pl1".to_string(),
                filename: "Road.m3u".to_string(),
                track_count: 1,
                track_ids: vec!["t1".to_string()],
                last_modified: "2026-01-01T00:00:00Z".to_string(),
            });
        let device_io =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));

        let warnings = generate_m3u_files(
            &playlist_items,
            device_path,
            &managed_path,
            &all_synced,
            &mut manifest,
            device_io,
        )
        .await;

        assert!(warnings.is_empty(), "No warnings expected: {:?}", warnings);
        assert!(
            managed_path.join("Road.m3u").exists(),
            "unowned Music/ playlist should be left alone"
        );
        assert!(device_path.join("Playlists").join("Road.m3u").exists());
    }

    #[tokio::test]
    async fn test_generate_m3u_rejects_invalid_stored_playlist_path_before_creating_dirs() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let device_path = tmp_dir.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();
        let playlist_items = vec![PlaylistSyncItem {
            jellyfin_id: "pl1".to_string(),
            name: "Road".to_string(),
            tracks: vec![PlaylistTrackInfo {
                jellyfin_id: "t1".to_string(),
                artist: None,
                run_time_seconds: 120,
            }],
        }];
        let all_synced = vec![make_playlist_synced_item(
            "t1",
            "Music/Artist/Album/01 - Song.flac",
        )];
        let mut manifest = empty_manifest();
        manifest.playlist_path = Some("../Outside".to_string());
        let device_io =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));

        let warnings = generate_m3u_files(
            &playlist_items,
            device_path,
            &managed_path,
            &all_synced,
            &mut manifest,
            device_io,
        )
        .await;

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("Invalid playlist folder"));
        assert!(!device_path.join("Outside").exists());
    }

    #[test]
    fn test_destructive_cleanup_count_includes_playlist_relocation() {
        let mut manifest = empty_manifest();
        manifest.playlist_path = Some("Playlists".to_string());
        manifest
            .playlists
            .push(crate::device::PlaylistManifestEntry {
                jellyfin_id: "pl1".to_string(),
                filename: "Music/Road.m3u".to_string(),
                track_count: 1,
                track_ids: vec!["t1".to_string()],
                last_modified: "2026-01-01T00:00:00Z".to_string(),
            });
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![PlaylistSyncItem {
                jellyfin_id: "pl1".to_string(),
                name: "Road".to_string(),
                tracks: vec![],
            }],
            pity_fired_servers: vec![],
        };

        assert_eq!(destructive_cleanup_count(&delta, &manifest), 1);
    }

    #[test]
    fn test_change_reason_summary_counts_replacement_pair_once() {
        let delta = SyncDelta {
            provenance_updates: std::collections::HashMap::new(),
            blocked: vec![],
            adds: vec![annotate_add(
                SyncAddItem { artwork: None,source_audio: Default::default(), disc_number: None,
                    album_artist: None,
                    duration_seconds: 0,
                    media_role: crate::device::MediaRole::Music,
                    jellyfin_id: "track-1".to_string(),
                    name: "Track".to_string(),
                    album: None,
                    artist: None,
                    size_bytes: 1,
                    etag: None,
                    provider_album_id: None,
                    provider_content_type: None,
                    provider_suffix: None,
                    original_bitrate: None,
                    track_number: None,
                    reason_code: None,
                    reason: None,
                    server_id: None,
                    tier: None,
                    is_auto_fill: false,
                    max_bitrate_override_kbps: None,
                },
                "bitrate-increase",
            )],
            deletes: vec![annotate_delete(
                SyncDeleteItem {
                    jellyfin_id: "track-1".to_string(),
                    local_path: "Music/Track.flac".to_string(),
                    name: "Track".to_string(),
                    reason_code: None,
                    reason: None,
                },
                "bitrate-increase",
            )],
            id_changes: vec![annotate_id_change(
                SyncIdChangeItem {
                    is_auto_fill: None,
                    media_role: crate::device::MediaRole::Music,
                    old_jellyfin_id: "old".to_string(),
                    new_jellyfin_id: "new".to_string(),
                    old_local_path: "Music/Other.flac".to_string(),
                    name: "Other".to_string(),
                    album: None,
                    artist: None,
                    size_bytes: 1,
                    etag: None,
                    provider_album_id: None,
                    provider_content_type: None,
                    provider_suffix: None,
                    original_name: None,
                    reason_code: None,
                    reason: None,
                    source_server_id: None,
                },
                "server-id-change",
            )],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };

        let summary = change_reason_summary(&delta);

        assert_eq!(
            summary
                .iter()
                .find(|entry| entry.reason_code == "bitrate-increase")
                .map(|entry| entry.count),
            Some(1)
        );
        assert_eq!(
            summary
                .iter()
                .find(|entry| entry.reason_code == "server-id-change")
                .map(|entry| entry.count),
            Some(1)
        );
    }

    #[tokio::test]
    async fn test_generate_m3u_preserves_duplicates_and_rewrites_order_only_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let device_path = tmp.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();
        let synced = vec![
            make_playlist_synced_item("t1", "Music/01 - First.flac"),
            make_playlist_synced_item("t3", "Music/03 - Third.flac"),
        ];
        for item in &synced {
            tokio::fs::write(device_path.join(&item.local_path), b"existing audio")
                .await
                .unwrap();
        }
        let mut manifest = empty_manifest();
        manifest.synced_items = synced.clone();
        let mut playlist = PlaylistSyncItem {
            jellyfin_id: "pl1".into(),
            name: "Ordered Playlist".into(),
            tracks: ["t3", "t1", "t3"]
                .into_iter()
                .map(|id| PlaylistTrackInfo {
                    jellyfin_id: id.into(),
                    artist: None,
                    run_time_seconds: 120,
                })
                .collect(),
        };
        let device_io: std::sync::Arc<dyn crate::device_io::DeviceIO> =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));
        let path = managed_path.join("Ordered Playlist.m3u");
        for expected in [vec!["t3", "t1", "t3"], vec!["t1", "t3", "t3"]] {
            let desired = expected
                .iter()
                .map(|id| {
                    let item = synced.iter().find(|item| item.jellyfin_id == *id).unwrap();
                    make_desired(id, &item.name, None, None)
                })
                .collect::<Vec<_>>();
            let delta = calculate_delta(&desired, &manifest);
            assert!(delta.adds.is_empty(), "Order-only changes must reuse audio");
            assert!(delta.deletes.is_empty());
            let warnings = generate_m3u_files(
                &[playlist.clone()],
                device_path,
                &managed_path,
                &synced,
                &mut manifest,
                std::sync::Arc::clone(&device_io),
            )
            .await;
            assert!(warnings.is_empty(), "{warnings:?}");
            let content = tokio::fs::read_to_string(&path).await.unwrap();
            let paths = content
                .lines()
                .filter(|line| !line.starts_with('#'))
                .collect::<Vec<_>>();
            let expected_paths = expected
                .iter()
                .map(|id| {
                    if *id == "t1" {
                        "01 - First.flac"
                    } else {
                        "03 - Third.flac"
                    }
                })
                .collect::<Vec<_>>();
            assert_eq!(paths, expected_paths);
            assert_eq!(manifest.playlists[0].track_ids, expected);
            assert_eq!(manifest.playlists[0].track_count, 3);
            playlist.tracks.swap(0, 1);
        }
        for item in &synced {
            assert_eq!(
                tokio::fs::read(device_path.join(&item.local_path))
                    .await
                    .unwrap(),
                b"existing audio"
            );
        }
    }

    #[tokio::test]
    async fn test_generate_m3u_no_rewrite_if_unchanged() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let device_path = tmp_dir.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();

        let playlist_items = vec![PlaylistSyncItem {
            jellyfin_id: "pl1".to_string(),
            name: "Stable Playlist".to_string(),
            tracks: vec![PlaylistTrackInfo {
                jellyfin_id: "t1".to_string(),
                artist: None,
                run_time_seconds: 120,
            }],
        }];
        let all_synced = vec![make_playlist_synced_item("t1", "Music/A/B/01 - Song.flac")];

        let mut manifest = empty_manifest();
        let device_io: std::sync::Arc<dyn crate::device_io::DeviceIO> =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));

        // First call — writes file
        generate_m3u_files(
            &playlist_items,
            device_path,
            &managed_path,
            &all_synced,
            &mut manifest,
            std::sync::Arc::clone(&device_io),
        )
        .await;
        let m3u_path = managed_path.join("Stable Playlist.m3u");
        assert!(m3u_path.exists());

        let mtime1 = tokio::fs::metadata(&m3u_path)
            .await
            .unwrap()
            .modified()
            .unwrap();

        // Wait a moment to ensure mtime would differ if rewritten
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        // Second call with same track_ids — should NOT rewrite
        generate_m3u_files(
            &playlist_items,
            device_path,
            &managed_path,
            &all_synced,
            &mut manifest,
            std::sync::Arc::clone(&device_io),
        )
        .await;

        let mtime2 = tokio::fs::metadata(&m3u_path)
            .await
            .unwrap()
            .modified()
            .unwrap();

        assert_eq!(
            mtime1, mtime2,
            "File must not be rewritten if track list unchanged"
        );
    }

    #[tokio::test]
    async fn manifest_migration_regression_playlist_preserves_equivalent_passthrough() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let device_path = tmp_dir.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();

        let playlist_items = vec![PlaylistSyncItem {
            jellyfin_id: "pl1".to_string(),
            name: "Stable Playlist".to_string(),
            tracks: vec![PlaylistTrackInfo {
                jellyfin_id: "t1".to_string(),
                artist: None,
                run_time_seconds: 120,
            }],
        }];

        let mut manifest = empty_manifest();
        manifest.transcoding_profile_dirty = false;
        manifest.last_synced_transcoding_profile_id = Some("passthrough".into());
        manifest
            .playlists
            .push(crate::device::PlaylistManifestEntry {
                jellyfin_id: "pl1".to_string(),
                filename: "Stable Playlist.m3u".to_string(),
                track_count: 1,
                track_ids: vec!["t1".to_string()],
                last_modified: "2026-01-01T00:00:00Z".to_string(),
            });
        let m3u_path = managed_path.join("Stable Playlist.m3u");
        tokio::fs::write(
            &m3u_path,
            "#EXTM3U\n# Preserved custom formatting\nA/B/01 - Song.mp3\n",
        )
        .await
        .unwrap();

        let all_synced = vec![make_playlist_synced_item("t1", "Music/A/B/01 - Song.mp3")];
        let device_io =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));

        let warnings = generate_m3u_files(
            &playlist_items,
            device_path,
            &managed_path,
            &all_synced,
            &mut manifest,
            device_io,
        )
        .await;

        assert!(warnings.is_empty(), "No warnings expected: {:?}", warnings);
        let content = tokio::fs::read_to_string(&m3u_path).await.unwrap();
        assert_eq!(
            content,
            "#EXTM3U\n# Preserved custom formatting\nA/B/01 - Song.mp3\n"
        );
    }

    #[tokio::test]
    async fn test_generate_m3u_rewrites_when_profile_dirty_changes_extension() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let device_path = tmp_dir.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();

        let playlist_items = vec![PlaylistSyncItem {
            jellyfin_id: "pl1".to_string(),
            name: "Stable Playlist".to_string(),
            tracks: vec![PlaylistTrackInfo {
                jellyfin_id: "t1".to_string(),
                artist: None,
                run_time_seconds: 120,
            }],
        }];

        let mut manifest = empty_manifest();
        manifest.transcoding_profile_dirty = true;
        manifest
            .playlists
            .push(crate::device::PlaylistManifestEntry {
                jellyfin_id: "pl1".to_string(),
                filename: "Stable Playlist.m3u".to_string(),
                track_count: 1,
                track_ids: vec!["t1".to_string()],
                last_modified: "2026-01-01T00:00:00Z".to_string(),
            });
        let m3u_path = managed_path.join("Stable Playlist.m3u");
        tokio::fs::write(&m3u_path, "#EXTM3U\nA/B/01 - Song.flac\n")
            .await
            .unwrap();

        let all_synced = vec![make_playlist_synced_item("t1", "Music/A/B/01 - Song.mp3")];
        let device_io =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));

        let warnings = generate_m3u_files(
            &playlist_items,
            device_path,
            &managed_path,
            &all_synced,
            &mut manifest,
            device_io,
        )
        .await;

        assert!(warnings.is_empty(), "No warnings expected: {:?}", warnings);
        let content = tokio::fs::read_to_string(&m3u_path).await.unwrap();
        assert!(content.contains("A/B/01 - Song.mp3"));
        assert!(!content.contains("A/B/01 - Song.flac"));
    }

    #[tokio::test]
    async fn test_generate_m3u_rewrites_when_manifest_unchanged_but_file_missing() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let device_path = tmp_dir.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();

        let playlist_items = vec![PlaylistSyncItem {
            jellyfin_id: "pl1".to_string(),
            name: "Stable Playlist".to_string(),
            tracks: vec![PlaylistTrackInfo {
                jellyfin_id: "t1".to_string(),
                artist: Some("Artist".to_string()),
                run_time_seconds: 120,
            }],
        }];
        let all_synced = vec![make_playlist_synced_item("t1", "Music/A/B/01 - Song.flac")];

        let mut manifest = empty_manifest();
        manifest
            .playlists
            .push(crate::device::PlaylistManifestEntry {
                jellyfin_id: "pl1".to_string(),
                filename: "Stable Playlist.m3u".to_string(),
                track_count: 1,
                track_ids: vec!["t1".to_string()],
                last_modified: "2026-01-01T00:00:00Z".to_string(),
            });
        let device_io: std::sync::Arc<dyn crate::device_io::DeviceIO> =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));

        let m3u_path = managed_path.join("Stable Playlist.m3u");
        assert!(
            !m3u_path.exists(),
            "test setup should start with a missing M3U file"
        );

        let warnings = generate_m3u_files(
            &playlist_items,
            device_path,
            &managed_path,
            &all_synced,
            &mut manifest,
            device_io,
        )
        .await;

        assert!(warnings.is_empty(), "No warnings expected: {:?}", warnings);
        assert!(m3u_path.exists(), "Missing M3U file should be rewritten");
        let content = tokio::fs::read_to_string(&m3u_path).await.unwrap();
        assert!(content.contains("#EXTINF:120,Artist - 01 - Song"));
        assert!(content.contains("A/B/01 - Song.flac"));
        assert_eq!(manifest.playlists.len(), 1);
        assert_eq!(manifest.playlists[0].track_ids, vec!["t1"]);
    }

    #[tokio::test]
    async fn test_generate_m3u_cleanup() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let device_path = tmp_dir.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();

        // Pre-populate manifest with an entry and a corresponding .m3u file in Music/
        let m3u_path = managed_path.join("Old Playlist.m3u");
        tokio::fs::write(&m3u_path, b"#EXTM3U\n").await.unwrap();

        let mut manifest = empty_manifest();
        manifest
            .playlists
            .push(crate::device::PlaylistManifestEntry {
                jellyfin_id: "old-pl".to_string(),
                filename: "Old Playlist.m3u".to_string(),
                track_count: 1,
                track_ids: vec!["t1".to_string()],
                last_modified: "2026-01-01T00:00:00Z".to_string(),
            });

        // Call with empty playlist_items (playlist removed from basket)
        let device_io =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));
        let warnings = generate_m3u_files(
            &[],
            device_path,
            &managed_path,
            &[],
            &mut manifest,
            device_io,
        )
        .await;

        assert!(warnings.is_empty(), "No warnings expected: {:?}", warnings);
        assert!(
            !m3u_path.exists(),
            "Old .m3u file should have been deleted from Music/"
        );
        assert!(
            manifest.playlists.is_empty(),
            "Manifest playlists entry should have been removed"
        );
    }

    #[tokio::test]
    async fn test_generate_m3u_missing_track_omitted() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let device_path = tmp_dir.path();
        let managed_path = device_path.join("Music");
        tokio::fs::create_dir_all(&managed_path).await.unwrap();

        let playlist_items = vec![PlaylistSyncItem {
            jellyfin_id: "pl1".to_string(),
            name: "Partial Playlist".to_string(),
            tracks: vec![
                PlaylistTrackInfo {
                    jellyfin_id: "t1".to_string(),
                    artist: Some("Artist A".to_string()),
                    run_time_seconds: 200,
                },
                PlaylistTrackInfo {
                    jellyfin_id: "t2-missing".to_string(), // not in synced items
                    artist: Some("Artist B".to_string()),
                    run_time_seconds: 150,
                },
                PlaylistTrackInfo {
                    jellyfin_id: "t3".to_string(),
                    artist: None,
                    run_time_seconds: 90,
                },
            ],
        }];

        // Only t1 and t3 are in synced items — t2 is missing
        let all_synced = vec![
            make_playlist_synced_item("t1", "Music/A/01 - Track1.flac"),
            make_playlist_synced_item("t3", "Music/C/03 - Track3.flac"),
        ];

        let mut manifest = empty_manifest();
        let device_io =
            std::sync::Arc::new(crate::device_io::MscBackend::new(device_path.to_path_buf()));
        let warnings = generate_m3u_files(
            &playlist_items,
            device_path,
            &managed_path,
            &all_synced,
            &mut manifest,
            device_io,
        )
        .await;

        // One warning for the missing track
        assert_eq!(warnings.len(), 1, "Expected 1 warning for missing track");
        assert!(
            warnings[0].contains("t2-missing"),
            "Warning should name the missing track"
        );

        // .m3u should exist in Music/ with 2 tracks (t1 and t3)
        let m3u_path = managed_path.join("Partial Playlist.m3u");
        assert!(m3u_path.exists());

        let content = tokio::fs::read_to_string(&m3u_path).await.unwrap();
        let extinf_count = content.lines().filter(|l| l.starts_with("#EXTINF")).count();
        assert_eq!(extinf_count, 2, "M3U should contain exactly 2 tracks");

        let manifest_entry = manifest
            .playlists
            .iter()
            .find(|e| e.jellyfin_id == "pl1")
            .unwrap();
        assert_eq!(
            manifest_entry.track_count, 2,
            "track_count should be 2 (only resolved tracks)"
        );
    }

    #[tokio::test]
    async fn shutdown_fence_closes_pipeline_admission_and_is_idempotent() {
        let manager = SyncOperationManager::new();
        let first = manager.begin_shutdown_fence();
        let second = manager.begin_shutdown_fence();
        assert_eq!(first.shutdown_id, second.shutdown_id);
        assert_eq!(first.phase, ShutdownPhase::Fencing);
        assert!(manager.try_start_pipeline().is_none());
    }

    #[tokio::test]
    async fn committed_shutdown_cancels_active_and_late_operations() {
        let manager = SyncOperationManager::new();
        let active = manager.try_start_pipeline().unwrap();
        manager.begin_shutdown_fence();
        manager.commit_shutdown().await;
        assert!(manager.is_pipeline_cancelled());

        let operation = manager.create_operation("late".into(), 1).await;
        assert_eq!(operation.status, SyncStatus::Running);
        assert!(manager.is_cancelled("late").await);
        drop(active);
    }

    #[tokio::test]
    async fn committed_shutdown_drains_mutation_and_pipeline_workers() {
        let manager = std::sync::Arc::new(SyncOperationManager::new());
        let mutation = manager.try_admit_mutation().unwrap();
        let pipeline = manager.try_start_pipeline().unwrap();
        manager.begin_shutdown_fence();
        let shutdown_manager = std::sync::Arc::clone(&manager);
        let shutdown = tokio::spawn(async move {
            shutdown_manager.commit_shutdown().await;
            shutdown_manager.wait_for_shutdown_drain().await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!shutdown.is_finished());
        drop(mutation);
        drop(pipeline);
        shutdown.await.unwrap();
        assert!(manager.try_admit_mutation().is_none());
    }

    #[tokio::test]
    async fn reopening_after_failed_fence_restores_admission() {
        let manager = SyncOperationManager::new();
        manager.begin_shutdown_fence();
        manager.fail_shutdown_fence();
        assert!(manager.try_start_pipeline().is_some());
        let snapshot = manager.shutdown_snapshot().await.unwrap();
        assert_eq!(snapshot.phase, ShutdownPhase::FenceFailed);
        assert_eq!(
            snapshot.error_code.as_deref(),
            Some("QUIT_PERSISTENCE_FAILED")
        );
    }

    #[tokio::test]
    async fn shutdown_cancellation_is_serialized_with_final_commit_boundary() {
        let manager = Arc::new(SyncOperationManager::new());
        manager.create_operation("commit-race".into(), 1).await;
        manager.begin_shutdown_fence();
        let finalization = manager.finalization_guard().await;
        let committing = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.commit_shutdown().await })
        };
        tokio::task::yield_now().await;
        assert!(!manager.is_cancelled("commit-race").await);
        drop(finalization);
        committing.await.unwrap();
        assert!(manager.is_cancelled("commit-race").await);
    }

    #[tokio::test]
    async fn shutdown_deadline_publishes_waiting_without_abandoning_work() {
        let manager = Arc::new(SyncOperationManager::new());
        let pipeline = manager.try_start_pipeline().unwrap();
        manager.begin_shutdown_fence();
        manager.commit_shutdown().await;
        manager
            .shutdown
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_mut()
            .unwrap()
            .committed_at = Some(std::time::Instant::now() - Duration::from_secs(6));
        let waiting = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.wait_for_shutdown_drain().await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        let snapshot = manager.shutdown_snapshot().await.unwrap();
        assert_eq!(snapshot.phase, ShutdownPhase::Waiting);
        assert_eq!(snapshot.error_code.as_deref(), Some("SHUTDOWN_TIMEOUT"));
        assert!(
            !waiting.is_finished(),
            "deadline must not abandon active work"
        );
        drop(pipeline);
        waiting.await.unwrap();
    }

    #[tokio::test]
    async fn music_destination_policy_preserves_other_media_and_inspection_errors() {
        use crate::device::MediaRole;
        let root = tempfile::tempdir().unwrap();
        let io = crate::device_io::MscBackend::new(root.path().into());
        std::fs::create_dir_all(root.path().join("Custom/Library")).unwrap();
        std::fs::write(root.path().join("Custom/Library/song.mp3"), b"old").unwrap();
        let empty = HashSet::new();
        assert!(inspect_sync_destination(&io, root.path(), Some(""), MediaRole::Music,
            "Custom/Library/song.mp3", false, &empty).await.unwrap());
        assert!(inspect_sync_destination(&io, root.path(), Some("Custom/Library"), MediaRole::Music,
            "Custom/Library/song.mp3", false, &empty).await.unwrap());
        for role in [MediaRole::Podcast, MediaRole::Audiobook] {
            let error = inspect_sync_destination(&io, root.path(), Some("Custom/Library"), role,
                "Custom/Library/song.mp3", false, &empty).await.unwrap_err();
            assert!(error.to_string().contains("manifest ownership"));
        }
        for path in ["Other/song.mp3", "Custom/Library/../song.mp3", "/Custom/Library/song.mp3"] {
            assert!(inspect_sync_destination(&io, root.path(), Some("Custom/Library"), MediaRole::Music,
                path, false, &empty).await.is_err());
        }
        // Directory collision is an inspection failure, not an ownership claim.
        let error = inspect_sync_destination(&io, root.path(), Some("Custom"), MediaRole::Music,
            "Custom/Library", false, &empty).await.unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("Failed to inspect destination") && message.contains("Expected device file"), "{message}");
        let error = inspect_sync_destination(&io, root.path(), Some("Custom/Library"), MediaRole::Music,
            "Custom/Library/song.mp3/child.mp3", false, &empty).await.unwrap_err();
        // Unix rejects this during canonicalization; Windows can reach parent creation.
        assert!(error.chain().any(|cause| cause.is::<std::io::Error>()), "{error:#}");
        // Exercise backend parent creation failure independently of MSC canonical checks.
        let error = inspect_sync_destination(&io, root.path(), Some("Custom/Library"), MediaRole::Music,
            "Custom/Library/song.mp3/child.mp3", true, &empty).await.unwrap_err();
        assert!(format!("{error:#}").contains("Failed to create destination parent"));
        assert_eq!(std::fs::read(root.path().join("Custom/Library/song.mp3")).unwrap(), b"old");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn music_destination_policy_rejects_symlink_escape_before_parent_creation() {
        use crate::device::MediaRole;
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("Music")).unwrap();
        std::fs::create_dir_all(root.path().join("Other")).unwrap();
        std::fs::write(root.path().join("Other/song.mp3"), b"unrelated").unwrap();
        symlink(root.path().join("Other"), root.path().join("Music/link")).unwrap();
        symlink(outside.path(), root.path().join("Music/external")).unwrap();
        let io = crate::device_io::MscBackend::new(root.path().into());
        for path in ["Music/link/song.mp3", "Music/link/new/song.mp3", "Music/external/new/song.mp3"] {
            let error = inspect_sync_destination(&io, root.path(), Some("Music"), MediaRole::Music,
                path, false, &HashSet::new()).await.unwrap_err();
            assert!(error.to_string().contains("escapes"), "{error:#}");
        }
        assert!(!outside.path().join("new").exists());
        assert!(!root.path().join("Other/new").exists());
        assert_eq!(std::fs::read(root.path().join("Other/song.mp3")).unwrap(), b"unrelated");
    }

    #[test]
    fn legacy_music_assignment_survives_adding_server_provenance() {
        let device = Path::new("C:/Device");
        let root = device.join("Music");
        let mut destinations = MusicDestinations::default();
        let assigned = "Music/Artist/Album/1-00 Concerto [legacy].flac";
        destinations.reserve((None, "track".into()), assigned.into());
        let mut item = add_item_with_provider_format("track", "flac", "audio/flac", 4);
        item.server_id = Some("known-server".into());
        item.name = "Concerto".into(); item.track_number = Some(0);
        let result = destinations.allocate((item.server_id.clone(), item.jellyfin_id.clone()), &item.name,
            construct_desired_file_path(&root, &item, Some("flac")).unwrap(), &root, device).unwrap();
        assert_eq!(result.path, device.join(assigned));
    }

    #[test]
    fn music_collision_allocation_handles_case_truncation_hash_conflicts_and_server_identity() {
        let device = Path::new("C:/Device");
        let root = device.join("Music");
        let mut destinations = MusicDestinations::default();
        let mut first = add_item_with_provider_format("same-id", "flac", "audio/flac", 4);
        first.server_id = Some("first-server".into());
        let mut second = first.clone(); second.server_id = Some("second-server".into());
        let allocate = |registry: &mut MusicDestinations, item: &SyncAddItem, root: &Path, ext| {
            registry.allocate((item.server_id.clone(), item.jellyfin_id.clone()), &item.name,
                construct_desired_file_path(root, item, Some(ext)).unwrap(), root, device).unwrap().path
        };
        let first_path = allocate(&mut destinations, &first, &root, "flac");
        let second_path = allocate(&mut destinations, &second, &root, "flac");
        assert_ne!(MusicDestinations::key(&first_path.to_string_lossy()), MusicDestinations::key(&second_path.to_string_lossy()));
        assert!(second_path.to_string_lossy().contains('['));
        // A retained assignment survives a metadata rename and a removed neighbour.
        let mut renamed = second.clone(); renamed.name = "Changed tags".into();
        assert_eq!(allocate(&mut destinations, &renamed, &root, "flac"), second_path);
        assert_ne!(allocate(&mut destinations, &renamed, &root, "mp3"), second_path);
        assert!(allocate(&mut destinations, &renamed, &device.join("New Music"), "mp3").starts_with(device.join("New Music")));

        for name in ["a".repeat(300), "B".repeat(300), "Case".into(), "case".into(), "a:b".into(), "a?b".into()] {
            for index in 0..2 {
                let mut item = first.clone(); item.jellyfin_id = format!("{name}-{index}"); item.name = name.clone();
                let path = allocate(&mut destinations, &item, &root, "flac");
                assert!(path.file_name().unwrap().to_string_lossy().chars().count() <= MAX_PATH_COMPONENT_LEN);
                assert!(path.to_string_lossy().chars().count() <= WINDOWS_MAX_PATH);
            }
        }
        // A natural filename can occupy the short hash suffix. Expand it deterministically.
        let mut item = first.clone(); item.jellyfin_id = "hash-conflict".into();
        let identity = (item.server_id.clone(), item.jellyfin_id.clone());
        let hash = blake3::hash(&serde_json::to_vec(&identity).unwrap()).to_hex().to_string();
        let natural = first_path.with_file_name(format!("{} [{}].flac", first_path.file_stem().unwrap().to_string_lossy(), &hash[..8]));
        destinations.reserve((None, "natural-title".into()), natural.strip_prefix(device).unwrap().to_string_lossy().replace('\\', "/"));
        let expanded = allocate(&mut destinations, &item, &root, "flac");
        assert!(expanded.to_string_lossy().contains(&hash[..12]));
        assert_ne!(expanded, natural);
        // Length-delimited serialization keeps server/item tuple boundaries distinct.
        assert_ne!(blake3::hash(&serde_json::to_vec(&(Some("ab"), "c")).unwrap()),
            blake3::hash(&serde_json::to_vec(&(Some("a"), "bc")).unwrap()));
    }

    #[tokio::test]
    async fn encoded_music_collisions_transfer_each_identity_and_repeat_without_requests() {
        let mut server = mockito::Server::new_async().await;
        let negotiation = server.mock("POST", "/Items/first/PlaybackInfo")
            .match_query(mockito::Matcher::Any).with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"MediaSources":[{"SupportsDirectPlay":false,"TranscodingUrl":"/encoded"}]}"#)
            .expect(1).create_async().await;
        let alias_negotiation = server.mock("POST", "/Items/alias/PlaybackInfo")
            .match_query(mockito::Matcher::Any).with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"MediaSources":[{"SupportsDirectPlay":false,"TranscodingUrl":"/alias-encoded"}]}"#)
            .expect(1).create_async().await;
        let alias_audio = server.mock("GET", "/alias-encoded").match_query(mockito::Matcher::Any)
            .with_status(200).with_header("content-type", "audio/mpeg")
            .with_body(vec![5_u8, 6, 7, 8]).expect(1).create_async().await;
        let audio = server.mock("GET", "/encoded").match_query(mockito::Matcher::Any)
            .with_status(200).with_header("content-type", "audio/mpeg")
            .with_body(vec![1_u8, 2, 3, 4]).expect(1).create_async().await;
        let root = tempfile::tempdir().unwrap();
        let (manager, io) = setup_provider_sync_device(root.path()).await;
        manager.update_manifest(|m| m.playlist_path = Some("Playlists".into())).await.unwrap();
        let provider: Arc<dyn MediaProvider> = Arc::new(crate::providers::jellyfin::JellyfinProvider::new(
            crate::api::JellyfinClient::new(), server.url(), "fixture-token-0123456789abcdef0123456789", "user"));
        let first = add_item_with_provider_format("first", "flac", "audio/flac", 4);
        let mut alias = first.clone();
        alias.jellyfin_id = "alias".into();
        alias.is_auto_fill = true;
        for repeat in [false, true] {
            let delta = SyncDelta {
                adds: if repeat { vec![] } else { vec![first.clone(), alias.clone()] },
                deletes: vec![], id_changes: vec![], unchanged: usize::from(repeat),
                playlists: vec![PlaylistSyncItem { jellyfin_id: "p".into(), name: "Duplicates".into(),
                    tracks: ["first", "alias", "alias"].into_iter().map(|id| PlaylistTrackInfo {
                        jellyfin_id: id.into(), artist: None, run_time_seconds: 200,
                    }).collect() }],
                provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![],
            };
            let operations = Arc::new(SyncOperationManager::new());
            let operation = unique_operation_id("encoded-repeat");
            operations.create_operation(operation.clone(), delta.adds.len()).await;
            let (synced, errors) = execute_test_provider_sync(&delta, root.path(), ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: provider.clone(), transcoding_profile: Some(generic_mp3_profile()),
                providers_by_server: Default::default(),
            }, operations.clone(), operation.clone(), manager.clone(), io.clone()).await.unwrap();
            assert!(errors.is_empty(), "{errors:?}");
            let durable = read_persisted_manifest(root.path());
            assert_eq!(durable.synced_items.len(), 2);
            for (id, bytes) in [("first", vec![1, 2, 3, 4]), ("alias", vec![5, 6, 7, 8])] {
                let entry = durable.synced_items.iter().find(|item| item.jellyfin_id == id).unwrap();
                assert!(entry.local_path.ends_with(".mp3"));
                assert_eq!(std::fs::read(root.path().join(&entry.local_path)).unwrap(), bytes);
            }
            let playlist = std::fs::read_to_string(root.path().join("Playlists/Duplicates.m3u")).unwrap();
            assert_eq!(playlist.lines().filter(|line| !line.starts_with('#') && !line.is_empty()).count(), 3);
            if repeat {
                assert!(synced.is_empty());
                let progress = operations.get_operation(&operation).await.unwrap();
                assert_eq!(progress.bytes_transferred, 0);
                assert_eq!(progress.average_reading_speed_mb_s, None);
            }
        }
        negotiation.assert_async().await;
        alias_negotiation.assert_async().await;
        alias_audio.assert_async().await;
        audio.assert_async().await;
    }

    #[tokio::test]
    async fn ambiguous_transcode_allocates_using_validated_extension_without_reusing_another_identity() {
        let mut server = mockito::Server::new_async().await;
        let audio = server.mock("GET", "/rest/stream.view").match_query(mockito::Matcher::Any)
            .with_status(200).with_header("content-type", "audio/flac")
            .with_body(vec![1_u8, 2, 3, 4]).expect(1).create_async().await;
        let root = tempfile::tempdir().unwrap();
        let (manager, io) = setup_provider_sync_device(root.path()).await;
        let first = add_item_with_provider_format("first", "wav", "audio/wav", 4);
        let mut alias = first.clone(); alias.jellyfin_id = "alias".into();
        let path = construct_desired_file_path(&root.path().join("Music"), &first, Some("flac")).unwrap().path;
        let relative = path.strip_prefix(root.path()).unwrap().to_string_lossy().to_string();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"retained").unwrap();
        manager.update_manifest(|m| m.synced_items.push(serde_json::from_value(serde_json::json!({
            "providerItemId":"first", "name":first.name, "localPath":relative,
            "sizeBytes":8, "syncedAt":"before", "providerSuffix":"wav"
        })).unwrap())).await.unwrap();
        // A requested-format output also exists. Reusing it before confirming
        // the provider's different compatible output would pick the wrong owner.
        let requested_path = construct_desired_file_path(&root.path().join("Music"), &first, Some("mp3")).unwrap().path;
        let requested_relative = requested_path.strip_prefix(root.path()).unwrap().to_string_lossy().to_string();
        std::fs::write(&requested_path, b"other output").unwrap();
        manager.update_manifest(|m| {
            let mut other = m.synced_items[0].clone();
            other.jellyfin_id = "other-owner".into();
            other.local_path = requested_relative;
            other.size_bytes = 12;
            m.synced_items.push(other);
        }).await.unwrap();
        let mut profile = generic_mp3_profile();
        profile["DirectPlayProfiles"].as_array_mut().unwrap().push(serde_json::json!({
            "Container":"flac", "AudioCodec":"flac", "Type":"Audio"
        }));
        let compatibility = audio_compatibility_profile(Some(&profile), None);
        assert_eq!(predictable_music_extension(&compatibility,
            &provider_audio_format(Some("wav"), None), compatibility.transcode_profile.as_ref()), None);
        let delta = SyncDelta { adds: vec![alias], deletes: vec![], id_changes: vec![], unchanged: 1,
            playlists: vec![], provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![] };
        let operations = Arc::new(SyncOperationManager::new());
        let operation = unique_operation_id("ambiguous-reuse");
        operations.create_operation(operation.clone(), 1).await;
        let (synced, errors) = execute_test_provider_sync(&delta, root.path(), ProviderSyncSource {
            local_encoding_servers: HashSet::new(),            provider: subsonic_provider(server.url()), transcoding_profile: Some(profile), providers_by_server: Default::default(),
        }, operations.clone(), operation.clone(), manager, io).await.unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(synced.len(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), b"retained");
        let durable = read_persisted_manifest(root.path());
        let added = durable.synced_items.iter().find(|item| item.jellyfin_id == "alias").unwrap();
        assert!(added.local_path.ends_with(".flac"));
        assert_ne!(root.path().join(&added.local_path), path);
        assert_eq!(std::fs::read(root.path().join(&added.local_path)).unwrap(), vec![1, 2, 3, 4]);
        assert_eq!(std::fs::read(&requested_path).unwrap(), b"other output");
        assert_eq!(read_persisted_manifest(root.path()).synced_items.len(), 3);
        audio.assert_async().await;
    }

    #[tokio::test]
    async fn distinct_music_collision_preserves_every_identity_and_repeated_playlist_entry() {
        let mut server = mockito::Server::new_async().await;
        let mut downloads = Vec::new();
        let mut adds = Vec::new();
        for (id, bytes) in [("third", vec![9, 10]), ("second", vec![5, 6]), ("first", vec![1, 2])] {
            downloads.push(server.mock("GET", "/rest/download.view")
                .match_query(mockito::Matcher::UrlEncoded("id".into(), id.into()))
                .with_status(200).with_header("content-type", "audio/flac")
                .with_body(bytes).expect(1).create_async().await);
            let mut item = add_item_with_provider_format(id, "flac", "audio/flac", 2);
            item.name = "Concerto".into(); item.track_number = Some(0);
            adds.push(item);
        }
        let root = tempfile::tempdir().unwrap();
        let (manager, io) = setup_provider_sync_device(root.path()).await;
        manager.update_manifest(|m| m.playlist_path = Some("Playlists".into())).await.unwrap();
        let delta = SyncDelta { adds, deletes: vec![], id_changes: vec![], unchanged: 0,
            playlists: vec![PlaylistSyncItem { jellyfin_id: "playlist".into(), name: "Movements".into(),
                tracks: ["third", "first", "second", "first"].into_iter().map(|id| PlaylistTrackInfo {
                    jellyfin_id: id.into(), artist: None, run_time_seconds: 200,
                }).collect() }], provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![] };
        let operations = Arc::new(SyncOperationManager::new());
        let operation = unique_operation_id("distinct-collision");
        operations.create_operation(operation.clone(), 3).await;
        let (_, errors) = execute_test_provider_sync(&delta, root.path(), ProviderSyncSource {
            local_encoding_servers: HashSet::new(), provider: subsonic_provider(server.url()),
            transcoding_profile: None, providers_by_server: Default::default(),
        }, operations, operation, manager, io).await.unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        let manifest = read_persisted_manifest(root.path());
        assert_eq!(manifest.synced_items.len(), 3, "each distinct identity owns its audio");
        for (id, bytes) in [("first", vec![1, 2]), ("second", vec![5, 6]), ("third", vec![9, 10])] {
            let entry = manifest.synced_items.iter().find(|item| item.jellyfin_id == id).unwrap();
            assert_eq!(std::fs::read(root.path().join(&entry.local_path)).unwrap(), bytes);
            if id == "first" { assert!(entry.local_path.ends_with("1-00 Concerto.flac"), "stable identity ordering"); }
        }
        let playlist = std::fs::read_to_string(root.path().join("Playlists/Movements.m3u")).unwrap();
        let paths: Vec<_> = playlist.lines().filter(|line| !line.starts_with('#') && !line.is_empty()).collect();
        assert_eq!(paths.len(), 4);
        for (path, id) in paths.iter().zip(["third", "first", "second", "first"]) {
            assert_eq!(*path, format!("../{}", manifest.synced_items.iter().find(|item| item.jellyfin_id == id).unwrap().local_path));
        }
        for download in downloads { download.assert_async().await; }
    }

    #[tokio::test]
    async fn reconciled_music_reserves_its_adopted_path_before_collision_downloads() {
        let mut server = mockito::Server::new_async().await;
        let download = server.mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::UrlEncoded("id".into(), "second".into()))
            .with_status(200).with_header("content-type", "audio/flac")
            .with_body(vec![5, 6]).expect(1).create_async().await;
        let root = tempfile::tempdir().unwrap();
        let (manager, io) = setup_provider_sync_device(root.path()).await;
        let mut item = add_item_with_provider_format("second", "flac", "audio/flac", 2);
        item.name = "Concerto".into(); item.track_number = Some(0);
        let path = construct_desired_file_path(&root.path().join("Music"), &item, Some("flac")).unwrap().path;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, [1, 2]).unwrap();
        let relative = path.strip_prefix(root.path()).unwrap().to_string_lossy().replace('\\', "/");
        let adopted: SyncIdChangeItem = serde_json::from_value(serde_json::json!({
            "oldJellyfinId":"local-file", "newJellyfinId":"first", "oldLocalPath":relative,
            "name":"Concerto", "album":"Album", "artist":"Artist", "sizeBytes":2,
            "reasonCode":"device-file-reused", "providerSuffix":"flac"
        })).unwrap();
        let delta = SyncDelta { adds: vec![item], deletes: vec![], id_changes: vec![adopted], unchanged: 0,
            playlists: vec![], provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![] };
        let operations = Arc::new(SyncOperationManager::new());
        let id = unique_operation_id("reconciled-collision"); operations.create_operation(id.clone(), 2).await;
        let (_, errors) = execute_test_provider_sync(&delta, root.path(), ProviderSyncSource {
            local_encoding_servers: HashSet::new(), provider: subsonic_provider(server.url()),
            transcoding_profile: None, providers_by_server: Default::default(),
        }, operations, id, manager, io).await.unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        let manifest = read_persisted_manifest(root.path());
        assert_eq!(manifest.synced_items.len(), 2);
        let first = manifest.synced_items.iter().find(|item| item.jellyfin_id == "first").unwrap();
        let second = manifest.synced_items.iter().find(|item| item.jellyfin_id == "second").unwrap();
        assert_eq!(first.local_path, relative);
        assert_ne!(first.local_path, second.local_path);
        assert_eq!(std::fs::read(&path).unwrap(), vec![1, 2]);
        assert_eq!(std::fs::read(root.path().join(&second.local_path)).unwrap(), vec![5, 6]);
        download.assert_async().await;
    }

    #[tokio::test]
    async fn music_collision_checkpoint_failure_preserves_committed_owner_on_retry() {
        let mut server = mockito::Server::new_async().await;
        let download = server.mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::UrlEncoded("id".into(), "second".into()))
            .with_status(200).with_header("content-type", "audio/flac")
            .with_body(vec![5, 6]).expect(2).create_async().await;
        let root = tempfile::tempdir().unwrap();
        let (manager, _) = setup_provider_sync_device(root.path()).await;
        let io = boundary_io(root.path(), false);
        let mut item = add_item_with_provider_format("second", "flac", "audio/flac", 2);
        item.name = "Concerto".into(); item.track_number = Some(0);
        let path = construct_desired_file_path(&root.path().join("Music"), &item, Some("flac")).unwrap().path;
        let relative = path.strip_prefix(root.path()).unwrap().to_string_lossy().replace('\\', "/");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap(); std::fs::write(&path, [1, 2]).unwrap();
        let mut resident = make_synced_item("first", "Concerto", Some("Album"), Some("Artist"));
        resident.local_path = relative.clone(); resident.size_bytes = 2;
        manager.update_manifest(|m| m.synced_items.push(resident)).await.unwrap();
        let delta = SyncDelta { adds: vec![item], deletes: vec![], id_changes: vec![], unchanged: 1,
            playlists: vec![], provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![] };
        for failing in [true, false] {
            io.reject_manifest.store(failing, Ordering::Release);
            let operations = Arc::new(SyncOperationManager::new());
            let id = unique_operation_id("collision-checkpoint"); operations.create_operation(id.clone(), 1).await;
            let (_, errors) = execute_test_provider_sync(&delta, root.path(), ProviderSyncSource {
                local_encoding_servers: HashSet::new(), provider: subsonic_provider(server.url()),
                transcoding_profile: None, providers_by_server: Default::default(),
            }, operations, id, manager.clone(), io.clone()).await.unwrap();
            assert_eq!(!errors.is_empty(), failing, "{errors:?}");
            let manifest = read_persisted_manifest(root.path());
            assert_eq!(manifest.synced_items.len(), if failing { 1 } else { 2 });
            assert_eq!(manifest.synced_items.iter().find(|item| item.jellyfin_id == "first").unwrap().local_path, relative);
            assert_eq!(std::fs::read(&path).unwrap(), vec![1, 2]);
            if !failing {
                let second = manifest.synced_items.iter().find(|item| item.jellyfin_id == "second").unwrap();
                assert_ne!(second.local_path, relative);
                assert_eq!(std::fs::read(root.path().join(&second.local_path)).unwrap(), vec![5, 6]);
            }
        }
        download.assert_async().await;
    }

    #[tokio::test]
    async fn multi_disc_same_title_writes_distinct_files_and_playlist_paths() {
        let mut server = mockito::Server::new_async().await;
        let first_download = server.mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::UrlEncoded("id".into(), "first".into()))
            .with_status(200).with_header("content-type", "audio/flac")
            .with_body(vec![1_u8, 2, 3, 4]).expect(1).create_async().await;
        let second_download = server.mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::UrlEncoded("id".into(), "second".into()))
            .with_status(200).with_header("content-type", "audio/flac")
            .with_body(vec![5_u8, 6, 7, 8]).expect(1).create_async().await;
        let root = tempfile::tempdir().unwrap();
        let (manager, io) = setup_provider_sync_device(root.path()).await;
        manager.update_manifest(|m| m.playlist_path = Some("Playlists".into())).await.unwrap();
        let mut first = add_item_with_provider_format("first", "flac", "audio/flac", 4);
        first.name = "Intro".into();
        first.track_number = Some(1);
        first.disc_number = Some(1);
        let mut second = first.clone();
        second.jellyfin_id = "second".into();
        second.disc_number = Some(2);
        let delta = SyncDelta {
            adds: vec![first, second], deletes: vec![], id_changes: vec![], unchanged: 0,
            playlists: vec![PlaylistSyncItem { jellyfin_id: "playlist".into(), name: "Multi Disc".into(),
                tracks: ["first", "second"].iter().map(|id| PlaylistTrackInfo {
                    jellyfin_id: (*id).into(), artist: None, run_time_seconds: 200,
                }).collect() }],
            provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![],
        };
        let operations = Arc::new(SyncOperationManager::new());
        let id = unique_operation_id("multi-disc");
        operations.create_operation(id.clone(), 2).await;
        let (_, errors) = execute_test_provider_sync(&delta, root.path(), ProviderSyncSource {
            local_encoding_servers: HashSet::new(), provider: subsonic_provider(server.url()),
            transcoding_profile: None, providers_by_server: Default::default(),
        }, operations, id, manager, io).await.unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        first_download.assert_async().await;
        second_download.assert_async().await;
        let manifest = read_persisted_manifest(root.path());
        assert_eq!(manifest.synced_items.len(), 2);
        let playlist = std::fs::read_to_string(root.path().join("Playlists/Multi Disc.m3u")).unwrap();
        let references: Vec<_> = playlist.lines().filter(|line| !line.starts_with('#') && !line.is_empty()).collect();
        assert_eq!(references, vec![
            "../Music/Artist/Album/1-01 Intro.flac",
            "../Music/Artist/Album/2-01 Intro.flac",
        ]);
        for (id, relative, bytes) in [
            ("first", "Music/Artist/Album/1-01 Intro.flac", vec![1_u8, 2, 3, 4]),
            ("second", "Music/Artist/Album/2-01 Intro.flac", vec![5_u8, 6, 7, 8]),
        ] {
            assert_eq!(std::fs::read(root.path().join(relative)).unwrap(), bytes);
            assert_eq!(manifest.synced_items.iter().find(|item| item.jellyfin_id == id).unwrap().local_path, relative);
        }
    }

    #[tokio::test]
    async fn music_collision_assignments_survive_repeat_membership_force_and_repair() {
        let mut server = mockito::Server::new_async().await;
        let mut downloads = Vec::new();
        for (id, bytes, count) in [("first", vec![1, 2], 1), ("second", vec![5, 6], 4), ("third", vec![9, 10], 2)] {
            downloads.push(server.mock("GET", "/rest/download.view")
                .match_query(mockito::Matcher::UrlEncoded("id".into(), id.into()))
                .with_status(200).with_header("content-type", "audio/flac").with_body(bytes)
                .expect(count).create_async().await);
        }
        let root = tempfile::tempdir().unwrap();
        let (manager, io) = setup_provider_sync_device(root.path()).await;
        let mut items = Vec::new();
        for id in ["first", "second", "third"] {
            let mut item = add_item_with_provider_format(id, "flac", "audio/flac", 2);
            item.name = "Concerto".into(); item.track_number = Some(0); items.push(item);
        }
        let mut assignments = HashMap::new();
        for phase in 0..7 {
            let before = read_persisted_manifest(root.path());
            let mut deletes = Vec::new();
            if phase == 3 || phase == 4 {
                for item in &before.synced_items {
                    if phase == 4 || item.jellyfin_id == "first" {
                        deletes.push(SyncDeleteItem { jellyfin_id: item.jellyfin_id.clone(), local_path: item.local_path.clone(),
                            name: item.name.clone(), reason_code: None, reason: None });
                    }
                }
            }
            if phase == 5 { std::fs::remove_file(root.path().join(&assignments["second"])).unwrap(); }
            if phase == 6 { std::fs::write(root.path().join(&assignments["second"]), []).unwrap(); }
            if phase == 4 { for item in &mut items { item.server_id = Some("known-server".into()); } }
            let adds = match phase { 0 => vec![items[1].clone(), items[0].clone()], 2 => vec![items[2].clone()],
                4 => vec![items[2].clone(), items[1].clone()], 5 | 6 => vec![items[1].clone()], _ => vec![] };
            let delta = SyncDelta { adds, deletes, id_changes: vec![], unchanged: 0, playlists: vec![],
                provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![] };
            let operations = Arc::new(SyncOperationManager::new());
            let id = unique_operation_id("collision-lifecycle");
            operations.create_operation(id.clone(), delta.adds.len() + delta.deletes.len()).await;
            let (_, errors) = execute_test_provider_sync(&delta, root.path(), ProviderSyncSource {
                local_encoding_servers: HashSet::new(), provider: subsonic_provider(server.url()),
                transcoding_profile: None, providers_by_server: Default::default(),
            }, operations.clone(), id.clone(), manager.clone(), io.clone()).await.unwrap();
            assert!(errors.is_empty(), "phase {phase}: {errors:?}");
            let manifest = read_persisted_manifest(root.path());
            assert_eq!(manifest.synced_items.len(), if phase == 2 { 3 } else { 2 });
            for entry in &manifest.synced_items {
                if let Some(previous) = assignments.get(&entry.jellyfin_id) { assert_eq!(&entry.local_path, previous, "phase {phase}"); }
                assignments.insert(entry.jellyfin_id.clone(), entry.local_path.clone());
                let expected = match entry.jellyfin_id.as_str() { "first" => vec![1, 2], "second" => vec![5, 6], _ => vec![9, 10] };
                assert_eq!(std::fs::read(root.path().join(&entry.local_path)).unwrap(), expected, "phase {phase}");
            }
            if phase == 1 || phase == 3 { assert_eq!(operations.get_operation(&id).await.unwrap().bytes_transferred, 0); }
            if phase >= 3 { assert!(!root.path().join(&assignments["first"]).exists()); }
        }
        for download in downloads { download.assert_async().await; }
    }

    #[tokio::test]
    async fn failed_untracked_replacement_preserves_old_file_and_manifest() {
        for fail_write in [false, true] {
            let mut server = mockito::Server::new_async().await;
            let _download = server.mock("GET", "/rest/download.view")
                .match_query(mockito::Matcher::Any)
                .with_status(if fail_write { 200 } else { 404 })
                .with_header("content-type", "audio/flac").with_body(vec![1, 2, 3, 4])
                .create_async().await;
            let root = tempfile::tempdir().unwrap();
            let (manager, _) = setup_provider_sync_device(root.path()).await;
            let io = boundary_io(root.path(), false);
            io.reject_audio.store(fail_write, Ordering::Release);
            manager.set_test_sync_io(root.path(), io.clone()).await;
            let item = add_item_with_provider_format("collision", "flac", "audio/flac", 4);
            let path = construct_desired_file_path(&root.path().join("Music"), &item, None).unwrap().path;
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"previous bytes").unwrap();
            let delta = SyncDelta { adds: vec![item], deletes: vec![], id_changes: vec![], unchanged: 0,
                playlists: vec![], provenance_updates: Default::default(), blocked: vec![], pity_fired_servers: vec![] };
            let operations = Arc::new(SyncOperationManager::new());
            let id = unique_operation_id("failed-replacement");
            operations.create_operation(id.clone(), 1).await;
            let (synced, errors) = execute_test_provider_sync(&delta, root.path(), ProviderSyncSource {
                local_encoding_servers: HashSet::new(),
                provider: subsonic_provider(server.url()), transcoding_profile: None, providers_by_server: Default::default(),
            }, operations, id, manager.clone(), io).await.unwrap();
            assert!(synced.is_empty());
            assert!(!errors.is_empty());
            if fail_write { assert!(errors.iter().any(|e| e.error_message.contains("injected audio write failure"))); }
            assert_eq!(std::fs::read(&path).unwrap(), b"previous bytes");
            assert!(manager.get_current_device().await.unwrap().synced_items.is_empty());
            assert!(read_persisted_manifest(root.path()).synced_items.is_empty());
        }
    }

    #[derive(Debug)]
    struct BoundaryDeviceIo {
        inner: Arc<dyn crate::device_io::DeviceIO>,
        begin_started: Notify,
        begin_release: Notify,
        block_begin: bool,
        reject_manifest: AtomicBool,
        reject_audio: AtomicBool,
    }

    #[async_trait::async_trait]
    impl crate::device_io::DeviceIO for BoundaryDeviceIo {
        async fn begin_sync_job(&self) -> anyhow::Result<()> {
            if self.block_begin {
                self.begin_started.notify_one();
                self.begin_release.notified().await;
            }
            self.inner.begin_sync_job().await
        }
        async fn read_file(&self, path: &str) -> anyhow::Result<Vec<u8>> {
            self.inner.read_file(path).await
        }
        async fn write_file(&self, path: &str, data: &[u8]) -> anyhow::Result<()> {
            self.inner.write_file(path, data).await
        }
        async fn write_with_verify(&self, path: &str, data: &[u8]) -> anyhow::Result<()> {
            if path == ".hifimule.json.zst" && self.reject_manifest.load(Ordering::Acquire) {
                anyhow::bail!("injected manifest persistence failure");
            }
            self.inner.write_with_verify(path, data).await
        }
        async fn write_with_verify_from_path(
            &self,
            path: &str,
            source: &std::path::Path,
        ) -> anyhow::Result<()> {
            if self.reject_audio.load(Ordering::Acquire) {
                anyhow::bail!("injected audio write failure");
            }
            self.inner.write_with_verify_from_path(path, source).await
        }
        async fn delete_file(&self, path: &str) -> anyhow::Result<()> {
            self.inner.delete_file(path).await
        }
        async fn list_files(&self, path: &str) -> anyhow::Result<Vec<crate::device_io::FileEntry>> {
            self.inner.list_files(path).await
        }
        async fn free_space(&self) -> anyhow::Result<u64> {
            self.inner.free_space().await
        }
        async fn ensure_dir(&self, path: &str) -> anyhow::Result<()> {
            self.inner.ensure_dir(path).await
        }
        async fn cleanup_empty_subdirs(&self, path: &str) -> anyhow::Result<()> {
            self.inner.cleanup_empty_subdirs(path).await
        }
        async fn end_sync_job(&self) -> anyhow::Result<()> {
            self.inner.end_sync_job().await
        }
    }

    fn boundary_io(root: &Path, block_begin: bool) -> Arc<BoundaryDeviceIo> {
        Arc::new(BoundaryDeviceIo {
            inner: Arc::new(crate::device_io::MscBackend::new(root.to_path_buf())),
            begin_started: Notify::new(),
            begin_release: Notify::new(),
            block_begin,
            reject_manifest: AtomicBool::new(false),
            reject_audio: AtomicBool::new(false),
        })
    }

    fn read_persisted_manifest(root: &Path) -> DeviceManifest {
        crate::device::manifest_codec::decode_test_manifest(&std::fs::read(root.join(".hifimule.json.zst")).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn regression_sync_target_survives_selection_change_during_begin_job() {
        let mut server = mockito::Server::new_async().await;
        let stream = server
            .mock("GET", "/Items/fixed-target/Download")
            .match_query(mockito::Matcher::UrlEncoded(
                "ApiKey".into(),
                "token".into(),
            ))
            .with_status(200)
            .with_header("content-type", "audio/flac")
            .with_body(vec![1_u8, 2, 3, 4])
            .expect(1)
            .create_async()
            .await;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let (manager, _) = setup_provider_sync_device(a.path()).await;
        manager
            .update_manifest(|m| {
                m.dirty = true;
                m.pending_item_ids = vec!["fixed-target".into()];
                m.managed_paths = vec!["OriginalMusic".into()];
            })
            .await
            .unwrap();
        let a_manifest = manager.get_current_device().await.unwrap();
        let io = boundary_io(a.path(), true);
        manager.set_test_sync_io(a.path(), io.clone()).await;
        let target = SyncTarget {
            path: a.path().into(),
            manifest: a_manifest.clone(),
            observation: manager.get_selected_sync_target().await.unwrap().3,
            io: io.clone(),
        };
        let mut b_manifest = empty_manifest();
        b_manifest.device_id = "other-device".into();
        b_manifest.managed_paths = vec!["OtherMusic".into()];
        let b_io: Arc<dyn crate::device_io::DeviceIO> =
            Arc::new(crate::device_io::MscBackend::new(b.path().into()));
        crate::device::write_manifest(b_io.clone(), &b_manifest)
            .await
            .unwrap();
        manager
            .handle_device_detected(b.path().into(), b_manifest, b_io)
            .await
            .unwrap();
        assert!(manager.select_device(a.path().into()).await);
        let b_before = std::fs::read(b.path().join(".hifimule.json.zst")).unwrap();
        let operations = Arc::new(SyncOperationManager::new());
        let id = unique_operation_id("fixed-target");
        operations.create_operation(id.clone(), 1).await;
        let task = {
            let manager = manager.clone();
            let url = server.url();
            tokio::spawn(async move {
                let delta = SyncDelta {
                    provenance_updates: std::collections::HashMap::new(),
                    blocked: vec![],
                    adds: vec![add_item_with_provider_format(
                        "fixed-target",
                        "flac",
                        "audio/flac",
                        4,
                    )],
                    deletes: vec![],
                    id_changes: vec![],
                    unchanged: 0,
                    playlists: vec![],
                    pity_fired_servers: vec![],
                };
                execute_provider_sync(
                    &delta,
                    &target,
                    ProviderSyncSource {
            local_encoding_servers: HashSet::new(),                        provider: Arc::new(crate::providers::jellyfin::JellyfinProvider::new(
                            crate::api::JellyfinClient::new(),
                            url,
                            "token",
                            "user",
                        )),
                        transcoding_profile: None,
                        providers_by_server: Default::default(),
                    },
                    operations,
                    id,
                    manager,
                )
                .await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), io.begin_started.notified())
            .await
            .unwrap();
        assert!(manager.select_device(b.path().into()).await);
        io.begin_release.notify_one();
        let (synced, errors) = tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(synced.len(), 1);
        let persisted = read_persisted_manifest(a.path());
        assert_eq!(persisted.device_id, a_manifest.device_id);
        assert!(persisted.dirty);
        assert_eq!(persisted.synced_items.len(), 1);
        let item = &persisted.synced_items[0];
        assert!(
            item.local_path.starts_with("OriginalMusic/"),
            "{}",
            item.local_path
        );
        assert_eq!(
            std::fs::read(a.path().join(&item.local_path)).unwrap(),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            std::fs::read(b.path().join(".hifimule.json.zst")).unwrap(),
            b_before
        );
        assert!(!b.path().join("OtherMusic").exists());
        assert!(!b.path().join("OriginalMusic").exists());
        stream.assert_async().await;
    }

    #[tokio::test]
    async fn regression_finalization_preserves_dirty_evidence_and_terminal_outcomes() {
        for scenario in [
            "prior-failed",
            "cancelled-errors",
            "cancelled",
            "commit-failed",
            "complete",
        ] {
            let root = tempfile::tempdir().unwrap();
            let (devices, _) = setup_provider_sync_device(root.path()).await;
            let io = boundary_io(root.path(), false);
            let manifest = devices.get_current_device().await.unwrap();
            devices
                .handle_device_removed(&root.path().to_path_buf())
                .await;
            devices
                .handle_device_detected(root.path().into(), manifest, io.clone())
                .await
                .unwrap();
            devices
                .update_manifest(|m| {
                    m.dirty = true;
                    m.pending_item_ids = vec!["unfinished".into()];
                })
                .await
                .unwrap();
            let operations = SyncOperationManager::new();
            let id = scenario.to_string();
            let stale = operations.create_operation(id.clone(), 1).await;
            let error = || SyncFileError {
                jellyfin_id: "unfinished".into(),
                filename: "unfinished.flac".into(),
                error_message: "transfer failed".into(),
            };
            let mut final_errors = vec![];
            if scenario == "prior-failed" {
                let mut failed = stale.clone();
                failed.status = SyncStatus::Failed;
                failed.errors.push(error());
                operations.update_operation(&id, failed).await;
                final_errors.push(SyncFileError {
                    error_message: "cleanup failed".into(),
                    ..error()
                });
            } else if scenario == "cancelled-errors" {
                operations.request_cancel(&id).await;
                final_errors.push(error());
            } else if scenario == "cancelled" {
                operations.request_cancel(&id).await;
            } else if scenario == "commit-failed" {
                io.reject_manifest.store(true, Ordering::Release);
            }
            let log_run = crate::sync_logging::Run::new();
            let (status, errors) = log_run.scope(operations
                .finalize_operation(&id, final_errors, || async {
                    devices
                        .update_manifest(|m| {
                            m.dirty = false;
                            m.pending_item_ids.clear();
                        })
                        .await
                }))
                .await;
            let expected = if scenario == "complete" {
                SyncStatus::Complete
            } else if scenario == "cancelled" {
                SyncStatus::Cancelled
            } else {
                SyncStatus::Failed
            };
            assert_eq!(status, expected, "{scenario}");
            let events = log_run.events();
            assert_eq!(events.len(), 2);
            assert!(events[1].contains(&format!("outcome={}", crate::sync_logging::status(&expected))));
            let persisted = read_persisted_manifest(root.path());
            assert_eq!(persisted.dirty, scenario != "complete", "{scenario}");
            assert_eq!(
                persisted.pending_item_ids.is_empty(),
                scenario == "complete",
                "{scenario}"
            );
            assert_eq!(
                devices.get_current_device().await.unwrap().dirty,
                persisted.dirty
            );
            assert_eq!(errors.is_empty(), scenario == "complete" || scenario == "cancelled");
            operations.update_operation(&id, stale.clone()).await;
            let mut stale_complete = stale;
            stale_complete.status = SyncStatus::Complete;
            operations.update_operation(&id, stale_complete).await;
            let current = operations.get_operation(&id).await.unwrap();
            assert_eq!(current.status, expected, "{scenario}");
            assert_eq!(current.errors.len(), errors.len(), "{scenario}");
            if scenario == "prior-failed" {
                assert_eq!(current.errors.len(), 2);
            }
        }
    }

    #[tokio::test]
    async fn regression_pending_fence_stays_non_cancelling_and_retry_is_consumed_once() {
        let manager = SyncOperationManager::new();
        let _pipeline = manager.try_start_pipeline().unwrap();
        manager.create_operation("fence-worker".into(), 1).await;
        let first = manager.begin_shutdown_fence();
        manager
            .shutdown
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .requested_at = std::time::Instant::now() - Duration::from_secs(6);
        let snapshot = manager.shutdown_tray_snapshot().unwrap();
        assert_eq!(
            crate::shutdown_tray_message(&snapshot),
            "lifecycle.fencing_delayed"
        );
        assert_eq!(snapshot.shutdown_id, first.shutdown_id);
        assert!(!manager.is_pipeline_cancelled());
        assert!(!manager.is_cancelled("fence-worker").await);
        assert!(!manager.request_quit_retry());
        assert!(!manager.take_quit_retry());
        assert_eq!(
            manager.begin_shutdown_fence().shutdown_id,
            first.shutdown_id
        );
        manager.fail_shutdown_fence();
        assert!(manager.request_quit_retry());
        assert!(manager.request_quit_retry());
        assert!(manager.take_quit_retry());
        assert!(!manager.take_quit_retry());
        let second = manager.begin_shutdown_fence();
        assert_ne!(second.shutdown_id, first.shutdown_id);
        assert!(manager.try_admit_mutation().is_none());
        assert!(!manager.request_quit_retry());
    }
}

#[cfg(test)]
mod source_audio_planning_tests {
    use super::*;
    use crate::domain::models::SourceAudioProperties;

    fn item(suffix: &str, duration: u32, size: u64) -> SyncAddItem {
        serde_json::from_value(serde_json::json!({"jellyfinId":"track", "name":"Track", "sizeBytes":size,
            "durationSeconds":duration,"providerSuffix":suffix,"originalBitrate":1_600_000})).unwrap()
    }
    fn mp3() -> serde_json::Value {
        serde_json::json!({"DirectPlayProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}],
            "TranscodingProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}]})
    }
    fn source(rate: u32, depth: u32) -> SourceAudioProperties {
        SourceAudioProperties { sample_rate_hz: Some(rate), bit_depth: Some(depth), channels: Some(2), ..Default::default() }
    }

    #[test]
    fn converted_breakdown_keeps_payload_separate_from_one_percent_and_fixed_reserve() {
        let track = item("flac", 240, 50_000_000);
        let size = planned_audio_size(&track, Some(&mp3()), None);
        assert_eq!(size.expected_bytes, 9_600_000);
        assert_eq!(size.reserve_bytes(), 96_000 + 65_536);
        assert_eq!(size.reserved_bytes, planned_audio_bytes(&track, Some(&mp3()), None));
        let tiny = OutputSizeEstimate::converted(99);
        assert_eq!(tiny.reserve_bytes(), 65_536, "percentage rounds down per converted track");
        let mut direct = item("mp3", 240, 123);
        direct.original_bitrate = Some(128_000);
        assert_eq!(planned_audio_size(&direct, Some(&mp3()), None), OutputSizeEstimate::exact(123));
        direct.media_role = crate::device::MediaRole::Podcast;
        direct.provider_suffix = Some("flac".into());
        assert_eq!(planned_audio_size(&direct, Some(&mp3()), None), OutputSizeEstimate::exact(123));
    }

    #[test]
    fn breakdown_saturates_payload_and_reservation_without_inventing_extra_bytes() {
        let mut track = item("aiff", 0, 1);
        track.source_audio = SourceAudioProperties { original_size_bytes: Some(u64::MAX), average_bitrate_bps: Some(1), ..source(192_000, 24) };
        let profile = serde_json::json!({"TranscodingProfiles":[{"Type":"Audio","Container":"flac","AudioCodec":"flac"}]});
        let size = planned_audio_size(&track, Some(&profile), None);
        assert_eq!(size, OutputSizeEstimate::exact(u64::MAX));
        assert_eq!(size.reserve_bytes(), 0);
        let near_max = OutputSizeEstimate::converted(u64::MAX - 10);
        assert_eq!(near_max.reserve_bytes(), 10);
        let total = near_max.saturating_add(OutputSizeEstimate::exact(7));
        assert_eq!(total.expected_bytes, u64::MAX - 3);
        assert_eq!(total.reserve_bytes(), 3);
        assert_eq!(total.expected_bytes + total.reserve_bytes(), total.reserved_bytes);
        assert_eq!(total.saturating_add(OutputSizeEstimate::exact(3)), OutputSizeEstimate::exact(u64::MAX));
    }

    #[test]
    fn mp3_defaults_and_low_rate_normalization_match_the_requested_plan() {
        let mut track = item("flac", 240, 50_000_000);
        track.source_audio = source(192_000, 24);
        assert_eq!(planned_audio_bytes(&track, Some(&mp3()), None), 9_761_536);
        track.source_audio = source(44_100, 16);
        assert_eq!(planned_audio_bytes(&track, Some(&mp3()), None), 9_761_536);
        track.source_audio = source(22_050, 16);
        let target = transcode_profile_from_device_profile(&mp3()).unwrap().normalized_for_source(track.source_audio);
        assert_eq!(target.max_bitrate_kbps, Some(160));
        assert_eq!(target.max_sample_rate_hz, Some(22_050));
        assert_eq!(planned_audio_bytes(&track, Some(&mp3()), None), 4_913_536);
    }

    #[test]
    fn lossless_uses_known_pcm_resolution_and_direct_copies_keep_original_bytes() {
        let mut track = item("aiff", 240, 50_000_000);
        track.source_audio = source(44_100, 16);
        let profile = serde_json::json!({"MusicStreamingTranscodingBitrate":9_216_000,
            "MaxAudioSampleRate":192_000,"MaxAudioBitDepth":24,"MaxAudioChannels":2,
            "TranscodingProfiles":[{"Type":"Audio","Container":"flac","AudioCodec":"flac"}]});
        assert_eq!(planned_audio_bytes(&track, Some(&profile), None), 42_824_896);
        let mut direct = profile.clone();
        direct["DirectPlayProfiles"] = serde_json::json!([{"Type":"Audio","Container":"flac","AudioCodec":"flac"}]);
        track.provider_suffix = Some("flac".into());
        track.source_audio.original_size_bytes = Some(23_000_000);
        assert_eq!(planned_audio_bytes(&track, Some(&direct), None), 23_000_000);
    }

    #[test]
    fn lossless_does_not_assume_legacy_server_enforces_resolution_limits() {
        let mut track = item("aiff", 60, 50_000_000);
        track.source_audio = SourceAudioProperties { sample_rate_hz: Some(96_000), bit_depth: Some(24), channels: Some(6), ..Default::default() };
        let profile = serde_json::json!({"MaxAudioSampleRate":48_000,"MaxAudioBitDepth":16,"MaxAudioChannels":2,
            "TranscodingProfiles":[{"Type":"Audio","Container":"flac","AudioCodec":"flac"}]});
        assert_eq!(planned_audio_bytes(&track, Some(&profile), None), 60 * 96_000 * 24 * 6 / 8 * 101 / 100 + 65_536);
        track.source_audio.transcode_limits_supported = true;
        assert_eq!(planned_audio_bytes(&track, Some(&profile), None), 60 * 48_000 * 16 * 2 / 8 * 101 / 100 + 65_536);
        let float_pcm = serde_json::json!({"TranscodingProfiles":[{"Type":"Audio","Container":"wav","AudioCodec":"pcm_f32le"}]});
        track.source_audio = source(44_100, 16);
        assert_eq!(planned_audio_bytes(&track, Some(&float_pcm), None), 60 * 44_100 * 32 * 2 / 8 * 101 / 100 + 65_536);
    }

    #[test]
    fn unknown_duration_uses_original_evidence_and_is_idempotent_after_publication() {
        let mut track = item("flac", 0, 12_000_000);
        track.source_audio.original_size_bytes = Some(12_000_000);
        track.source_audio.average_bitrate_bps = Some(1_600_000);
        let expected = 60 * 320 * 125 * 101 / 100 + 65_536;
        assert_eq!(planned_audio_bytes(&track, Some(&mp3()), None), expected);
        for _ in 0..3 {
            track.size_bytes = planned_audio_bytes(&track, Some(&mp3()), None);
            assert_eq!(track.size_bytes, expected);
        }
        let round_trip: SyncAddItem = serde_json::from_value(serde_json::to_value(&track).unwrap()).unwrap();
        assert_eq!(round_trip.source_audio, track.source_audio);
        assert_eq!(planned_audio_bytes(&round_trip, Some(&mp3()), None), expected);
        let mut legacy = item("flac", 0, 12_000_000);
        let conservative = planned_audio_bytes(&legacy, Some(&mp3()), None);
        legacy.size_bytes = conservative;
        assert_eq!(planned_audio_bytes(&legacy, Some(&mp3()), None), conservative);
        assert_eq!(legacy.source_audio, SourceAudioProperties::default());
    }

    #[test]
    fn one_bit_source_precision_is_not_a_pcm_output_depth() {
        let profile = serde_json::json!({"MaxAudioSampleRate":192_000,"MaxAudioBitDepth":24,
            "TranscodingProfiles":[{"Type":"Audio","Container":"flac","AudioCodec":"flac"}]});
        let mut track = item("dsf", 60, 50_000_000);
        for supported in [false, true] {
            track.source_audio = source(2_822_400, 24);
            track.source_audio.transcode_limits_supported = supported;
            let pcm_reservation = planned_audio_bytes(&track, Some(&profile), None);
            track.source_audio.bit_depth = Some(1);
            assert_eq!(planned_audio_bytes(&track, Some(&profile), None), pcm_reservation);
        }
    }

    #[test]
    fn resident_measurements_are_used_only_when_delta_keeps_the_file() {
        let desired = DesiredItem { artwork: None,
            album_artist: None,
            source_audio: source(44_100, 16), disc_number: None, duration_seconds: 240,
            media_role: crate::device::MediaRole::Music, jellyfin_id: "track".into(), name: "Track".into(),
            album: None, artist: None, size_bytes: 50_000_000, etag: None, provider_album_id: None,
            provider_content_type: None, provider_suffix: Some("flac".into()),
            original_bitrate: Some(1_600_000), track_number: None, server_id: Some("source".into()),
        };
        let mut manifest = DeviceManifest::default();
        manifest.managed_paths = vec!["Music".into()];
        manifest.synced_items = serde_json::from_value(serde_json::json!([{
            "providerItemId":"track","name":"Track","sizeBytes":5_000_000,
            "localPath":"Music/Track.mp3","syncedAt":"before","originalBitrate":1_600_000,
            "serverId":"source"
        }])).unwrap();
        let kept = calculate_delta(&[desired.clone()], &manifest);
        assert_eq!(kept.unchanged, 1);
        assert_eq!(planned_selection_bytes(&[desired.clone()], &manifest, Some(&mp3()), None), 5_000_000);
        for upgrade in [false, true] {
            manifest.synced_items[0].local_path = if upgrade { "Music/Track.mp3" } else { "Old/Track.mp3" }.into();
            manifest.synced_items[0].original_bitrate = Some(if upgrade { 128_000 } else { 1_600_000 });
            let mut delta = calculate_delta(&[desired.clone()], &manifest);
            assert_eq!(delta.adds.len(), 1);
            estimate_delta_outputs(&mut delta, Some(&mp3()), None);
            assert_eq!(planned_selection_bytes(&[desired.clone()], &manifest, Some(&mp3()), None), delta.adds[0].size_bytes);
        }
        manifest.synced_items[0].original_bitrate = desired.original_bitrate;
        manifest.synced_items[0].server_id = None;
        assert_eq!(planned_selection_bytes(&[desired], &manifest, Some(&mp3()), None), 5_000_000,
            "a unique untagged legacy entry is retained by delta calculation");
    }

    #[test]
    fn known_resolution_bounds_prevent_direct_copy_and_scanned_reuse() {
        let mut profile = mp3();
        profile["MaxAudioSampleRate"] = serde_json::json!(48_000);
        profile["MaxAudioChannels"] = serde_json::json!(2);
        let mut track = item("mp3", 240, 100_000_000);
        track.original_bitrate = Some(320_000);
        track.source_audio = source(96_000, 16);
        assert_eq!(planned_audio_bytes(&track, Some(&profile), None), 9_761_536);
        assert!(!scanned_audio_compatible_with_properties(Some(&profile), None, "mp3", "mp3", Some(320_000), track.source_audio));
        track.source_audio = source(44_100, 16);
        assert_eq!(planned_audio_bytes(&track, Some(&profile), None), 100_000_000);
        assert!(scanned_audio_compatible_with_properties(Some(&profile), None, "mp3", "mp3", Some(320_000), track.source_audio));
    }

    #[test]
    fn selection_identity_includes_server_and_deduplicates_only_same_owner() {
        let make = |server: &str, size| DesiredItem { artwork: None, source_audio: Default::default(), disc_number: None,
            album_artist: None,
            duration_seconds: 240, media_role: crate::device::MediaRole::Music, jellyfin_id:"same".into(), name:"Track".into(),
            album:None, artist:None, size_bytes:size, etag:None, provider_album_id:None, provider_content_type:None,
            provider_suffix:Some("mp3".into()), original_bitrate:Some(128_000), track_number:None, server_id:Some(server.into()) };
        let items = vec![make("a", 100), make("b", 200), make("a", 100)];
        assert_eq!(planned_selection_bytes(&items, &DeviceManifest::default(), None, None), 300);
    }
    fn review_desired(id: &str) -> DesiredItem {
        DesiredItem { artwork: None, source_audio: source(44_100, 16), disc_number: None, duration_seconds: 240,
            album_artist: None,
            media_role: crate::device::MediaRole::Music, jellyfin_id: id.into(), name: "Track".into(),
            album: None, artist: None, size_bytes: 50_000_000, etag: None, provider_album_id: None,
            provider_content_type: None, provider_suffix: Some("flac".into()), original_bitrate: Some(1_600_000),
            track_number: None, server_id: Some("source".into()) }
    }
    fn review_manifest() -> DeviceManifest {
        let mut manifest = DeviceManifest::default();
        manifest.managed_paths = vec!["Music".into()];
        manifest.synced_items = serde_json::from_value(serde_json::json!([{
            "providerItemId":"old","name":"Track","sizeBytes":5_000_000,"localPath":"Music/Track.mp3",
            "syncedAt":"before","originalBitrate":1_600_000,"serverId":"source","providerSuffix":"flac"
        }])).unwrap();
        manifest
    }
    #[test]
    fn distinct_music_metadata_matches_reserve_each_new_output() {
        let desired = vec![review_desired("new"), review_desired("other")];
        let manifest = review_manifest();
        let mut delta = calculate_delta(&desired, &manifest);
        assert!(delta.id_changes.is_empty());
        assert_eq!(delta.adds.len(), 2);
        estimate_delta_outputs(&mut delta, Some(&mp3()), None);
        assert_eq!(planned_selection_bytes(&desired, &manifest, Some(&mp3()), None),
            delta.adds.iter().map(|item| item.size_bytes).sum::<u64>());
        let size = planned_selection_size(&[desired.clone(), vec![desired[0].clone()]].concat(), &manifest, Some(&mp3()), None);
        assert_eq!(size.expected_bytes, 2 * 9_600_000);
        assert_eq!(size.reserve_bytes(), 2 * (96_000 + 65_536));
        assert_eq!(size.reserved_bytes, delta.adds.iter().map(|item| item.size_bytes).sum::<u64>());
    }
    #[test]
    fn metadata_rekeys_respect_server_quality_and_profile_rewrites() {
        for incompatible in ["owner", "quality", "profile"] {
            let mut desired = review_desired("new");
            let mut manifest = review_manifest();
            match incompatible {
                "owner" => desired.server_id = Some("other-source".into()),
                "quality" => manifest.synced_items[0].original_bitrate = Some(128_000),
                _ => manifest.transcoding_profile_dirty = true,
            }
            let mut delta = calculate_delta(&[desired.clone()], &manifest);
            assert_eq!(delta.id_changes.len(), 0, "{incompatible}");
            assert_eq!(delta.adds.len(), 1);
            estimate_delta_outputs(&mut delta, Some(&mp3()), None);
            assert_eq!(planned_selection_bytes(&[desired], &manifest, Some(&mp3()), None), delta.adds[0].size_bytes);
        }
        let mut legacy = review_manifest();
        legacy.synced_items[0].server_id = None;
        assert!(calculate_delta(&[review_desired("new")], &legacy).id_changes.is_empty());
    }
    #[test]
    fn smaller_goal_reservations_replace_oversized_retained_outputs() {
        for rekey in [false, true] {
            let mut manifest = review_manifest();
            manifest.synced_items[0].local_path = "Music/Imported/Track.flac".into();
            let mut desired = review_desired(if rekey { "new" } else { "old" });
            desired.size_bytes = 2_004_736; // 240 seconds at 64 kbps with allowances.
            let overrides = HashMap::from([((desired.jellyfin_id.clone(), desired.server_id.clone()), 64)]);
            let mut delta = calculate_delta(&[desired.clone()], &manifest);
            // Newly distinct music IDs are ordinary additions; the caller applies
            // their resolved Auto-Fill override before checking retained outputs.
            for add in &mut delta.adds {
                add.is_auto_fill = true;
                add.max_bitrate_override_kbps = Some(64);
            }
            replace_oversized_goal_residents(&mut delta, &[desired.clone()], &manifest, &overrides);
            replace_oversized_goal_residents(&mut delta, &[desired], &manifest, &overrides);
            assert_eq!(delta.adds.len(), 1);
            assert_eq!(delta.unchanged, 0);
            assert_eq!(delta.deletes.len(), 1, "reclaim the old file after the replacement is safely written");
            assert_eq!(delta.deletes[0].local_path, "Music/Imported/Track.flac");
            assert_eq!(delta.adds[0].max_bitrate_override_kbps, Some(64));
            estimate_delta_outputs(&mut delta, Some(&mp3()), None);
            let plan = crate::sync_plan::SyncPlan::from_delta(delta, &manifest).unwrap();
            assert_eq!(plan.total_bytes, 2_004_736);
        }
        let mut manifest = review_manifest();
        manifest.synced_items[0].size_bytes = 1_000_000;
        let mut desired = review_desired("old");
        desired.size_bytes = 2_004_736;
        let mut delta = calculate_delta(&[desired.clone()], &manifest);
        replace_oversized_goal_residents(&mut delta, &[desired.clone()], &manifest,
            &HashMap::from([((desired.jellyfin_id, desired.server_id), 64)]));
        assert!(delta.adds.is_empty(), "a smaller retained output already fits the ceiling");
    }

    #[tokio::test]
    async fn new_music_ids_remain_audio_additions_when_matching_old_files_are_missing() {
        let root = tempfile::tempdir().unwrap();
        let io = crate::device_io::MscBackend::new(root.path().to_path_buf());
        let manifest = review_manifest();
        let desired = review_desired("new");
        let mut delta = calculate_delta(&[desired.clone()], &manifest);
        assert!(delta.id_changes.is_empty());
        augment_delta_with_existence_check(&mut delta, &[desired], &manifest, &io).await.unwrap();
        assert_eq!(delta.adds.len(), 1);
        assert_eq!(delta.deletes.len(), 1, "remove the old identity independently");
        assert_eq!(delta.adds[0].reason_code.as_deref(), Some("new-selection"));
        estimate_delta_outputs(&mut delta, Some(&mp3()), None);
        let plan = crate::sync_plan::SyncPlan::from_delta(delta, &manifest).unwrap();
        assert_eq!(plan.total_bytes, 9_761_536, "a new identity always reserves its own output");
    }

}
