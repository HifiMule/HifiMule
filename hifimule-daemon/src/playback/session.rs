use super::model::*;
use super::reporting::{HeardEvidence, LiveReportRow, LiveStatusSample, TerminalReason};
mod album_admission;
pub(crate) use album_admission::{AlbumAdmission, AlbumReservation};
mod export;
mod feedback;
mod output_selection;
mod retry;
use crate::db::Database;
use output_selection::*;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct PlaybackError {
    pub code: &'static str,
    pub message: &'static str,
    pub conflict: bool,
    pub authoritative: Option<Box<SessionMetadata>>,
}
impl PlaybackError {
    fn invalid(code: &'static str, msg: &'static str) -> Self {
        Self {
            code,
            message: msg,
            conflict: false,
            authoritative: None,
        }
    }
    fn conflict(code: &'static str, msg: &'static str) -> Self {
        Self {
            code,
            message: msg,
            conflict: true,
            authoritative: None,
        }
    }
}
type PResult<T> = std::result::Result<T, PlaybackError>;

type PendingEvents = Arc<Mutex<VecDeque<(u64, u64, String, PlaybackEvent)>>>;

/// A selection request must still be current when the owner applies Play.
/// The gate makes cancellation and the owner commit one ordered operation.
#[derive(Clone)]
pub(crate) struct ApplyFence {
    pub order: Arc<crate::rpc::playback_selection::SelectionOrder>,
    pub expected: u64,
}

// Call only while this session's selection gate is held. Successful owner
// commands, rather than queued requests, supersede a pending Radio selection.
fn supersede_selection_after_commit<T>(
    order: &crate::rpc::playback_selection::SelectionOrder,
    result: &PResult<T>,
) {
    if result.is_ok() {
        order.epoch.fetch_add(1, Ordering::AcqRel);
    }
}

// A one-shot test handshake after Apply is dequeued, before locking session state.
#[cfg(test)]
type ApplyGate = Arc<Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>>;

#[derive(Clone)]
pub struct PlaybackSession {
    selection_order: Arc<crate::rpc::playback_selection::SelectionOrder>,
    snapshot_save_gate: Arc<AtomicBool>,
    feedback_verification: Arc<Mutex<Option<feedback::Verification>>>,
    instance_id: String,
    inner: Arc<Mutex<Inner>>,
    generation_serial: Arc<AtomicU64>,
    output_gate: Arc<AtomicBool>,
    control_epoch: Arc<AtomicU64>,
    events: PendingEvents,
    command_tx: mpsc::SyncSender<OwnerCommand>,
    control_tx: mpsc::Sender<OwnerControl>,
    #[allow(dead_code)]
    executing: Arc<AtomicBool>,
    #[cfg(test)]
    before_apply: ApplyGate,
    fenced: Arc<AtomicBool>,
    ingress: Arc<Mutex<ProgressIngress>>,
    health: Arc<Mutex<PlaybackHealth>>,
    sync_protection: crate::sync::protection::Publisher,
    worker: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
}

/// A transport intent from an operating-system control or daemon-owned menu.
/// It deliberately carries no session snapshot: the owner resolves the current
/// occurrence and Toggle action when this command reaches serialized execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeControlIntent {
    Previous,
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    SeekRelative(i64),
    SeekAbsolute(u64),
}

enum OwnerCommand {
    SaveSnapshot(
        super::export::SaveSnapshotParams,
        Option<crate::sync::MutationGuard>,
        export::SavePermit,
        mpsc::Sender<PResult<super::export::SaveSnapshotResult>>,
    ),
    FeedbackTarget(
        super::feedback::FeedbackQuery,
        mpsc::Sender<PResult<super::feedback::FeedbackTarget>>,
    ),
    AcceptFeedback(
        super::feedback::FeedbackTarget,
        crate::providers::feedback::ProviderFeedback,
        super::feedback::FeedbackWrite,
        Option<crate::sync::MutationGuard>,
        mpsc::Sender<PResult<super::feedback::FeedbackOperation>>,
    ),
    ReserveAlbum(
        PlayAlbumParams,
        Option<crate::sync::MutationGuard>,
        mpsc::Sender<PResult<AlbumAdmission>>,
    ),
    CommitAlbum(
        AlbumReservation,
        Vec<TrackSource>,
        super::loudness::AlbumLoudnessPolicy,
        Vec<String>,
        mpsc::Sender<PResult<SessionSnapshot>>,
    ),
    ListOutputs(ListOutputsParams, mpsc::Sender<PResult<OutputList>>),
    SelectOutput(
        SelectOutputParams,
        Option<crate::sync::MutationGuard>,
        mpsc::Sender<PResult<SessionSnapshot>>,
    ),
    Snapshot(mpsc::Sender<PResult<SessionSnapshot>>),
    List(ListOccurrencesParams, mpsc::Sender<PResult<OccurrencePage>>),
    Apply(
        ApplySessionParams,
        Option<crate::sync::MutationGuard>,
        Option<ApplyFence>,
        mpsc::Sender<PResult<ApplyResult>>,
    ),
    Preview(
        PreviewTrackParams,
        Option<crate::sync::MutationGuard>,
        mpsc::Sender<PResult<SessionSnapshot>>,
    ),
    RetryRestore(
        Option<crate::sync::MutationGuard>,
        mpsc::Sender<PResult<SessionSnapshot>>,
    ),
    Control(
        ControlParams,
        Option<crate::sync::MutationGuard>,
        mpsc::Sender<PResult<SessionSnapshot>>,
    ),
    Seek(
        SeekParams,
        Option<crate::sync::MutationGuard>,
        mpsc::Sender<PResult<SessionSnapshot>>,
    ),
    NativeControl(
        NativeControlIntent,
        Option<crate::sync::MutationGuard>,
        mpsc::Sender<PResult<SessionSnapshot>>,
    ),
    ReserveRadio(mpsc::Sender<PResult<Option<super::radio::RefillLease>>>),
    AdmitRadio(
        super::radio::RefillLease,
        Vec<super::selection::SelectionCandidate>,
        Option<String>,
        bool,
        Option<super::radio::RadioTransition>,
        mpsc::Sender<PResult<bool>>,
    ),
}

enum OwnerControl {
    #[allow(dead_code)]
    Checkpoint(mpsc::Sender<PResult<()>>),
    ShutdownCheckpoint(mpsc::Sender<PResult<()>>),
    Stop,
}

struct Inner {
    album: album_admission::AlbumAdmissionState,
    retry: Option<retry::Recovery>,
    pending_terminal: Option<PendingTerminal>,
    output: OutputState,
    outputs: Option<OutputRuntime>,
    output_dedup: HashMap<String, (SelectOutputParams, PResult<SessionSnapshot>)>,
    output_dedup_order: VecDeque<String>,
    output_gate: Arc<AtomicBool>,
    control_epoch: Arc<AtomicU64>,
    db: Arc<Database>,
    instance_id: String,
    session: PersistedSession,
    preview: Option<ActivePreview>,
    reporting_main: Option<HeardEvidence>,
    reporting_preview: Option<HeardEvidence>,
    reporting_failures: Vec<LiveReportRow>,
    reporting_status_tx: Option<tokio::sync::mpsc::Sender<Option<LiveStatusSample>>>,
    preview_return_pending: bool,
    generation_id: String,
    state_sequence: u64,
    restoration: Status,
    persistence: Status,
    dedup: HashMap<String, DedupEntry>,
    dedup_order: VecDeque<String>,
    control_dedup: HashMap<String, (ControlParams, PResult<SessionSnapshot>)>,
    control_dedup_order: VecDeque<String>,
    seek_dedup: HashMap<String, (SeekParams, PResult<SessionSnapshot>)>,
    seek_dedup_order: VecDeque<String>,
    preview_dedup: HashMap<String, PreviewDedupEntry>,
    preview_dedup_order: VecDeque<String>,
    seek_resume_after_commit: bool,
    dirty: bool,
    checkpointed_position_ms: u64,
    playback: PlaybackState,
    sync_protection: crate::sync::protection::Publisher,
    radio_inflight: Option<String>,
    radio_wake: Option<tokio::sync::mpsc::Sender<()>>,
    radio_resume_after_refill: bool,
    radio_wait_for_transition: bool,
}

#[derive(Debug, Clone)]
struct ActivePreview {
    occurrence: Occurrence,
    position_ms: u64,
    state: TransportState,
    saved_main_occurrence_id: Option<String>,
    saved_main_position_ms: u64,
    saved_main_intent: TransportState,
    resume_inhibited: bool,
    contiguous_heard_ms: u64,
    coverage_unknown: bool,
    seek_discontinuous: bool,
}

impl ActivePreview {
    fn persisted(&self, session_id: &str) -> PersistedAudition {
        PersistedAudition {
            audition_id: self.occurrence.occurrence_id.clone(),
            parent_session_id: session_id.to_owned(),
            source: self.occurrence.source.clone(),
            position_ms: self.position_ms,
            state: self.state,
            saved_main_occurrence_id: self.saved_main_occurrence_id.clone(),
            saved_main_position_ms: self.saved_main_position_ms,
            saved_main_intent: self.saved_main_intent,
            resume_inhibited: self.resume_inhibited,
            contiguous_heard_ms: self.contiguous_heard_ms,
            coverage_unknown: self.coverage_unknown,
            seek_discontinuous: self.seek_discontinuous,
        }
    }
}
#[derive(Clone)]
struct PendingTerminal {
    instance_id: String,
    generation_id: String,
    occurrence_id: String,
    departed_position_ms: u64,
    session: PersistedSession,
    outcome: &'static str,
    status: PlaybackStatus,
    failure: Option<PlaybackFailure>,
    resolve_successor: bool,
    preserve_existing_outcome: bool,
}

#[derive(Clone)]
struct DedupEntry {
    at: Instant,
    payload: ApplySessionParams,
    result: PResult<ApplyResult>,
}

#[derive(Clone)]
struct PreviewDedupEntry {
    at: Instant,
    payload: PreviewTrackParams,
    result: PResult<SessionSnapshot>,
}
// This lock is never held during database work. Producers only try_lock it.
struct ProgressIngress {
    generation_id: String,
    occurrence_id: Option<String>,
    sequence: Option<u64>,
    position_ms: u64,
    pending: Option<(u64, u64)>,
}

struct OwnerResources {
    selection_order: Arc<crate::rpc::playback_selection::SelectionOrder>,
    events: PendingEvents,
    inner: Arc<Mutex<Inner>>,
    executing: Arc<AtomicBool>,
    #[cfg(test)]
    before_apply: ApplyGate,
    ingress: Arc<Mutex<ProgressIngress>>,
    fenced: Arc<AtomicBool>,
    health: Arc<Mutex<PlaybackHealth>>,
    generation_serial: Arc<AtomicU64>,
}

impl PlaybackSession {
    pub fn register_live_status_sender(
        &self,
        sender: tokio::sync::mpsc::Sender<Option<LiveStatusSample>>,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.reporting_status_tx = Some(sender);
    }

    /// Snapshot of the frozen source currently associated with audible output.
    /// This is consumed by the reporting worker, never by the audio callback.
    pub fn live_status_sample(&self) -> Option<LiveStatusSample> {
        let i = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        live_status_sample_inner(&i)
    }

    pub fn live_report_failures(&self, session_id: &str) -> Vec<LiveReportRow> {
        let i = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        i.reporting_failures
            .iter()
            .rev()
            .filter(|row| row.session_id == session_id)
            .cloned()
            .collect()
    }
}

fn live_status_sample_inner(i: &Inner) -> Option<LiveStatusSample> {
    let evidence = if i.preview.is_some() {
        i.reporting_preview.as_ref()
    } else {
        i.reporting_main.as_ref()
    }?;
    if evidence.session_id != i.session.session_id
        || evidence.generation_id() != i.generation_id
        || evidence.terminal().is_some()
        || active_occurrence_id(&i).as_deref() != Some(evidence.occurrence_id.as_str())
    {
        return None;
    }
    let state = match active_state(&i) {
        TransportState::Playing if i.playback.status == PlaybackStatus::Active => {
            crate::providers::LivePlaybackState::Playing
        }
        TransportState::Paused | TransportState::Buffering => {
            crate::providers::LivePlaybackState::Paused
        }
        _ => return None,
    };
    Some(LiveStatusSample {
        session_id: evidence.session_id.clone(),
        occurrence_id: evidence.occurrence_id.clone(),
        server_id: evidence.server_id.clone(),
        track_id: evidence.track_id.clone(),
        generation_id: i.generation_id.clone(),
        position_ms: if let Some(preview) = i.preview.as_ref() {
            preview.position_ms
        } else {
            i.session.position_ms
        },
        state,
    })
}

impl PlaybackSession {
    pub fn register_radio_wake(&self, sender: tokio::sync::mpsc::Sender<()>) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.radio_wake = Some(sender);
        wake_radio(&inner);
    }

    pub fn reserve_radio_refill(&self) -> PResult<Option<super::radio::RefillLease>> {
        if self.fenced.load(Ordering::Acquire) {
            return Err(owner_stopped());
        }
        let (reply, receiver) = mpsc::channel();
        self.command_tx
            .try_send(OwnerCommand::ReserveRadio(reply))
            .map_err(admission_error)?;
        receiver.recv().unwrap_or_else(|_| Err(owner_stopped()))
    }

    pub fn radio_lease_current(&self, lease: &super::radio::RefillLease) -> bool {
        if self.fenced.load(Ordering::Acquire) {
            return false;
        }
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.radio_inflight.as_deref() == Some(lease.refill_id.as_str())
            && inner.session.session_id == lease.session_id
            && inner.generation_id == lease.generation_id
            && inner.session.queue_revision == lease.queue_revision
            && inner.preview.is_none()
            && inner
                .session
                .radio
                .as_ref()
                .and_then(|radio| radio.center.as_ref())
                == lease.center.as_ref()
            && inner
                .session
                .radio
                .as_ref()
                .is_some_and(|radio| radio.cycle == lease.cycle)
    }

    #[cfg(test)]
    pub fn admit_radio_refill(
        &self,
        lease: super::radio::RefillLease,
        candidates: Vec<super::selection::SelectionCandidate>,
        failure: Option<String>,
    ) -> PResult<bool> {
        self.admit_radio_refill_with_more(lease, candidates, failure, false)
    }

    #[cfg(test)]
    pub fn admit_radio_refill_with_more(
        &self,
        lease: super::radio::RefillLease,
        candidates: Vec<super::selection::SelectionCandidate>,
        failure: Option<String>,
        more_windows: bool,
    ) -> PResult<bool> {
        self.admit_radio_refill_plan(lease, candidates, failure, more_windows, None)
    }

    pub fn admit_radio_refill_plan(
        &self,
        lease: super::radio::RefillLease,
        candidates: Vec<super::selection::SelectionCandidate>,
        failure: Option<String>,
        more_windows: bool,
        transition: Option<super::radio::RadioTransition>,
    ) -> PResult<bool> {
        if self.fenced.load(Ordering::Acquire) {
            return Err(owner_stopped());
        }
        let (reply, receiver) = mpsc::channel();
        self.command_tx
            .try_send(OwnerCommand::AdmitRadio(
                lease,
                candidates,
                failure,
                more_windows,
                transition,
                reply,
            ))
            .map_err(admission_error)?;
        receiver.recv().unwrap_or_else(|_| Err(owner_stopped()))
    }

    pub(crate) fn successor_candidate(
        &self,
        generation_id: &str,
        control_epoch: u64,
    ) -> Option<super::continuity::SuccessorCandidate> {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.generation_id != generation_id
            || inner.control_epoch.load(Ordering::Acquire) != control_epoch
            || inner.session.state == TransportState::Idle
            || inner.preview.is_some()
        {
            return None;
        }
        let predecessor_id = inner.session.current_occurrence_id.as_ref()?;
        let predecessor = inner
            .db
            .playback_occurrence(&inner.session.session_id, predecessor_id)
            .ok()??;
        let successor = inner
            .db
            .playback_successor(&inner.session.session_id, predecessor.ordinal)
            .ok()??;
        let radio_policy = if inner.session.queue_kind == QueueKind::Radio {
            inner
                .db
                .radio_track_policy(&inner.session.session_id, &successor)
                .ok()?
        } else {
            None
        };
        let gain_bits = if inner.session.queue_kind == QueueKind::Album {
            inner
                .session
                .album_context
                .as_ref()
                .map_or(1.0f32.to_bits(), |context| {
                    context.scalar_for(&successor).to_bits()
                })
        } else if let Some(policy) = radio_policy.as_ref() {
            policy.policy.scalar_bits
        } else {
            1.0f32.to_bits()
        };
        Some(super::continuity::SuccessorCandidate {
            instance_id: inner.instance_id.clone(),
            session_id: inner.session.session_id.clone(),
            predecessor_occurrence_id: predecessor_id.clone(),
            successor: successor.clone(),
            queue_revision: inner.session.queue_revision,
            control_epoch,
            preparation_generation: self.generation_serial.load(Ordering::Acquire),
            qualified_suffix: (inner.session.queue_kind == QueueKind::Album)
                .then(|| {
                    inner
                        .session
                        .album_context
                        .as_ref()
                        .and_then(|context| context.suffix_for(&successor))
                })
                .flatten()
                .or_else(|| radio_policy.and_then(|policy| policy.qualified_suffix)),
            gain_bits,
        })
    }

    pub(crate) fn queue_kind(&self) -> QueueKind {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.session.queue_kind
    }

    /// Freeze one Radio source decision only while its generation, queue and
    /// control epoch still own the current or immediate successor occurrence.
    /// An existing decision wins over all later provider metadata.
    pub(crate) fn freeze_radio_policy(
        &self,
        generation_id: &str,
        control_epoch: u64,
        queue_revision: u64,
        occurrence: &Occurrence,
        song: &crate::domain::models::Song,
    ) -> PResult<Option<(f32, Option<String>)>> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.generation_id != generation_id
            || inner.control_epoch.load(Ordering::Acquire) != control_epoch
            || inner.session.queue_revision != queue_revision
            || inner.session.queue_kind != QueueKind::Radio
            || inner.preview.is_some()
            || song.id != occurrence.source.track_id
        {
            return Ok(None);
        }
        let is_current = inner.session.current_occurrence_id.as_deref()
            == Some(occurrence.occurrence_id.as_str());
        if !is_current {
            let current_id = inner
                .session
                .current_occurrence_id
                .as_deref()
                .ok_or_else(|| {
                    PlaybackError::conflict(
                        "GENERATION_CONFLICT",
                        "Radio current occurrence changed",
                    )
                })?;
            let current = inner
                .db
                .playback_occurrence(&inner.session.session_id, current_id)
                .map_err(storage)?
                .ok_or_else(|| {
                    PlaybackError::conflict(
                        "GENERATION_CONFLICT",
                        "Radio current occurrence changed",
                    )
                })?;
            let successor = inner
                .db
                .playback_successor(&inner.session.session_id, current.ordinal)
                .map_err(storage)?;
            if successor.as_ref() != Some(occurrence) {
                return Ok(None);
            }
        }
        let candidate = super::loudness::FrozenTrackPolicy::from_song(song);
        let frozen = inner
            .db
            .freeze_radio_track_policy(
                &inner.session.session_id,
                occurrence,
                &candidate,
                is_current,
            )
            .map_err(storage)?;
        if is_current {
            inner.session.current_gain_bits = frozen.policy.scalar_bits;
            inner.session.current_qualified_suffix = frozen.qualified_suffix.clone();
        }
        Ok(Some((frozen.policy.scalar(), frozen.qualified_suffix)))
    }

    pub fn restore(db: Arc<Database>, instance_id: String) -> Self {
        let owner_id = instance_id.clone();
        let loaded = db.load_playback_session();
        let (session, restoration) = match loaded {
            Ok(Some(mut s)) => {
                let valid =
                    Uuid::parse_str(&s.session_id).is_ok() && validate_stored(&db, &s).is_ok();
                if valid {
                    let dismissal = db.dismiss_interrupted_audition(&mut s);
                    if s.state != TransportState::Idle {
                        s.state = TransportState::Paused;
                    }
                    if dismissal.is_ok() {
                        (
                            s,
                            Status {
                                status: "ok".into(),
                                code: None,
                            },
                        )
                    } else {
                        (
                            s,
                            Status {
                                status: "error".into(),
                                code: Some("RESTORE_FAILED".into()),
                            },
                        )
                    }
                } else {
                    (
                        fresh_session(),
                        Status {
                            status: "error".into(),
                            code: Some("INVALID_SESSION".into()),
                        },
                    )
                }
            }
            Ok(None) => {
                let s = fresh_session();
                let status = match db.persist_playback_structure(&s, &[]) {
                    Ok(()) => Status {
                        status: "ok".into(),
                        code: None,
                    },
                    Err(_) => Status {
                        status: "error".into(),
                        code: Some("PERSISTENCE_FAILED".into()),
                    },
                };
                (s, status)
            }
            Err(e) => {
                let code = if e.to_string().contains("UNSUPPORTED_PLAYBACK_VERSION") {
                    "UNSUPPORTED_PLAYBACK_VERSION"
                } else {
                    "RESTORE_FAILED"
                };
                (
                    fresh_session(),
                    Status {
                        status: "error".into(),
                        code: Some(code.into()),
                    },
                )
            }
        };
        let checkpointed_position_ms = session.position_ms;
        let restored_playback_status = if session.current_occurrence_id.is_some() {
            PlaybackStatus::Paused
        } else {
            PlaybackStatus::Idle
        };
        let output_gate = Arc::new(AtomicBool::new(false));
        let control_epoch = Arc::new(AtomicU64::new(0));
        let sync_protection = crate::sync::protection::Publisher::default();
        let inner = Arc::new(Mutex::new(Inner {
            album: Default::default(),
            retry: None,
            pending_terminal: None,
            output: OutputState::default(),
            outputs: None,
            output_dedup: HashMap::new(),
            output_dedup_order: VecDeque::new(),
            output_gate: output_gate.clone(),
            control_epoch: control_epoch.clone(),
            db,
            instance_id,
            session,
            preview: None,
            reporting_main: None,
            reporting_preview: None,
            reporting_failures: Vec::new(),
            reporting_status_tx: None,
            preview_return_pending: false,
            generation_id: Uuid::new_v4().to_string(),
            state_sequence: 0,
            persistence: Status {
                status: "ok".into(),
                code: None,
            },
            restoration,
            dedup: HashMap::new(),
            dedup_order: VecDeque::new(),
            control_dedup: HashMap::new(),
            control_dedup_order: VecDeque::new(),
            seek_dedup: HashMap::new(),
            seek_dedup_order: VecDeque::new(),
            preview_dedup: HashMap::new(),
            preview_dedup_order: VecDeque::new(),
            seek_resume_after_commit: false,
            dirty: false,
            checkpointed_position_ms,
            playback: PlaybackState {
                status: restored_playback_status,
                ..Default::default()
            },
            sync_protection: sync_protection.clone(),
            radio_inflight: None,
            radio_wake: None,
            radio_resume_after_refill: false,
            radio_wait_for_transition: false,
        }));
        let (ingress, health) = {
            let i = inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                Arc::new(Mutex::new(ProgressIngress {
                    generation_id: i.generation_id.clone(),
                    occurrence_id: i.session.current_occurrence_id.clone(),
                    sequence: None,
                    position_ms: i.session.position_ms,
                    pending: None,
                })),
                Arc::new(Mutex::new(PlaybackHealth {
                    restoration: i.restoration.clone(),
                    persistence: i.persistence.clone(),
                })),
            )
        };
        let fenced = Arc::new(AtomicBool::new(false));
        let generation_serial = Arc::new(AtomicU64::new(0));
        let (command_tx, command_rx) = mpsc::sync_channel(64);
        let events = Arc::new(Mutex::new(VecDeque::with_capacity(3)));
        let (control_tx, control_rx) = mpsc::channel();
        let worker_inner = Arc::clone(&inner);
        let executing = Arc::new(AtomicBool::new(false));
        let worker_executing = Arc::clone(&executing);
        let worker_ingress = ingress.clone();
        let worker_fenced = fenced.clone();
        let worker_health = health.clone();
        #[cfg(test)]
        let before_apply: ApplyGate = Arc::new(Mutex::new(None));
        let selection_order = Arc::new(crate::rpc::playback_selection::SelectionOrder::default());
        let resources = OwnerResources {
            selection_order: selection_order.clone(),
            events: events.clone(),
            inner: worker_inner,
            executing: worker_executing,
            #[cfg(test)]
            before_apply: before_apply.clone(),
            ingress: worker_ingress,
            fenced: worker_fenced,
            health: worker_health,
            generation_serial: generation_serial.clone(),
        };
        let worker = std::thread::Builder::new()
            .name("hifimule-playback-owner".into())
            .spawn(move || owner_loop(resources, command_rx, control_rx))
            .expect("playback owner thread must start");
        Self {
            selection_order,
            instance_id: owner_id,
            snapshot_save_gate: Arc::new(AtomicBool::new(false)),
            feedback_verification: Arc::new(Mutex::new(None)),
            output_gate,
            control_epoch,
            events,
            inner,
            generation_serial,
            command_tx,
            control_tx,
            executing,
            #[cfg(test)]
            before_apply,
            fenced,
            ingress,
            health,
            sync_protection,
            worker: Arc::new(Mutex::new(Some(worker))),
        }
    }

    pub(crate) fn selection_order(&self) -> &Arc<crate::rpc::playback_selection::SelectionOrder> {
        &self.selection_order
    }

    pub fn snapshot(&self) -> PResult<SessionSnapshot> {
        let (tx, rx) = mpsc::channel();
        self.command_tx
            .try_send(OwnerCommand::Snapshot(tx))
            .map_err(admission_error)?;
        rx.recv().unwrap_or_else(|_| Err(owner_stopped()))
    }

    pub fn list(&self, p: ListOccurrencesParams) -> PResult<OccurrencePage> {
        let (tx, rx) = mpsc::channel();
        self.command_tx
            .try_send(OwnerCommand::List(p, tx))
            .map_err(admission_error)?;
        rx.recv().unwrap_or_else(|_| Err(owner_stopped()))
    }

    pub fn health(&self) -> PlaybackHealth {
        self.health
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn sync_protection_observer(&self) -> crate::sync::protection::Observer {
        self.sync_protection.observer()
    }

    pub fn instance_id(&self) -> String {
        self.instance_id.clone()
    }

    #[allow(dead_code)]
    pub fn apply(&self, p: ApplySessionParams) -> PResult<ApplyResult> {
        self.apply_with_guard(p, None)
    }

    pub fn apply_with_guard(
        &self,
        p: ApplySessionParams,
        guard: Option<crate::sync::MutationGuard>,
    ) -> PResult<ApplyResult> {
        self.admit_apply(p, guard)?
            .recv()
            .unwrap_or_else(|_| Err(owner_stopped()))
    }

    pub(crate) fn apply_with_guard_fenced(
        &self,
        p: ApplySessionParams,
        guard: Option<crate::sync::MutationGuard>,
        fence: ApplyFence,
    ) -> PResult<ApplyResult> {
        self.admit_apply_fenced(p, guard, Some(fence))?
            .recv()
            .unwrap_or_else(|_| Err(owner_stopped()))
    }

    pub fn control_with_guard(
        &self,
        p: ControlParams,
        guard: Option<crate::sync::MutationGuard>,
    ) -> PResult<SessionSnapshot> {
        if self.fenced.load(Ordering::Acquire) {
            return Err(owner_stopped());
        }
        let (tx, rx) = mpsc::channel();
        self.command_tx
            .try_send(OwnerCommand::Control(p, guard, tx))
            .map_err(admission_error)?;
        rx.recv().unwrap_or_else(|_| Err(owner_stopped()))
    }

    pub fn preview_with_guard(
        &self,
        p: PreviewTrackParams,
        guard: Option<crate::sync::MutationGuard>,
    ) -> PResult<SessionSnapshot> {
        if self.fenced.load(Ordering::Acquire) {
            return Err(owner_stopped());
        }
        let (tx, rx) = mpsc::channel();
        self.command_tx
            .try_send(OwnerCommand::Preview(p, guard, tx))
            .map_err(admission_error)?;
        rx.recv().unwrap_or_else(|_| Err(owner_stopped()))
    }

    pub fn native_control(
        &self,
        intent: NativeControlIntent,
        guard: Option<crate::sync::MutationGuard>,
    ) -> PResult<SessionSnapshot> {
        if self.fenced.load(Ordering::Acquire) {
            return Err(owner_stopped());
        }
        let (tx, rx) = mpsc::channel();
        self.command_tx
            .try_send(OwnerCommand::NativeControl(intent, guard, tx))
            .map_err(admission_error)?;
        rx.recv().unwrap_or_else(|_| Err(owner_stopped()))
    }

    pub fn seek_with_guard(
        &self,
        p: SeekParams,
        guard: Option<crate::sync::MutationGuard>,
    ) -> PResult<SessionSnapshot> {
        if self.fenced.load(Ordering::Acquire) {
            return Err(owner_stopped());
        }
        let (tx, rx) = mpsc::channel();
        self.command_tx
            .try_send(OwnerCommand::Seek(p, guard, tx))
            .map_err(admission_error)?;
        rx.recv().unwrap_or_else(|_| Err(owner_stopped()))
    }

    pub fn publish_event(&self, generation_id: String, event: PlaybackEvent) {
        self.publish_event_at_epoch(generation_id, event, self.control_epoch());
    }

    pub(crate) fn publish_event_at_epoch(
        &self,
        generation_id: String,
        event: PlaybackEvent,
        epoch: u64,
    ) {
        let Some((_, serial)) = self.generation_guard(&generation_id) else {
            return;
        };
        let mut events = self
            .events
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        enqueue_event(&mut events, serial, epoch, generation_id, event);
    }

    /// Installed output workers already own a serial-fenced generation. Avoid
    /// taking the owner lock while it waits for a native pause acknowledgment.
    #[cfg(target_os = "linux")]
    pub(crate) fn publish_pipeline_event(
        &self,
        serial: u64,
        generation_id: String,
        event: PlaybackEvent,
        epoch: u64,
    ) {
        if self.fenced.load(Ordering::Acquire)
            || self.generation_serial.load(Ordering::Acquire) != serial
        {
            return;
        }
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        if self.generation_serial.load(Ordering::Acquire) != serial {
            return;
        }
        enqueue_event(&mut events, serial, epoch, generation_id, event);
    }

    pub(crate) fn output_gate(&self) -> Arc<AtomicBool> {
        self.output_gate.clone()
    }
    pub(crate) fn control_epoch(&self) -> u64 {
        self.control_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn is_fenced(&self) -> bool {
        self.fenced.load(Ordering::Acquire)
    }

    pub(crate) fn generation_guard(&self, generation_id: &str) -> Option<(Arc<AtomicU64>, u64)> {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.generation_id != generation_id || self.fenced.load(Ordering::Acquire) {
            return None;
        }
        let serial = self.generation_serial.load(Ordering::Acquire);
        Some((self.generation_serial.clone(), serial))
    }

    pub(crate) fn with_current_generation<R>(
        &self,
        generation_id: &str,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.generation_id != generation_id || self.fenced.load(Ordering::Acquire) {
            return None;
        }
        Some(action())
    }

    #[allow(dead_code)]
    pub fn retry_restore(&self) -> PResult<SessionSnapshot> {
        self.retry_restore_with_guard(None)
    }

    pub fn retry_restore_with_guard(
        &self,
        guard: Option<crate::sync::MutationGuard>,
    ) -> PResult<SessionSnapshot> {
        if self.fenced.load(Ordering::Acquire) {
            return Err(owner_stopped());
        }
        let (tx, rx) = mpsc::channel();
        self.command_tx
            .try_send(OwnerCommand::RetryRestore(guard, tx))
            .map_err(admission_error)?;
        rx.recv().unwrap_or_else(|_| Err(owner_stopped()))
    }

    #[allow(dead_code)]
    pub fn report_progress(
        &self,
        generation_id: &str,
        occurrence_id: &str,
        sequence: u64,
        position_ms: u64,
    ) -> PResult<()> {
        if position_ms > 9_007_199_254_740_991 {
            return Err(PlaybackError::invalid(
                "STALE_PROGRESS",
                "position is out of range",
            ));
        }
        let mut p = self
            .ingress
            .try_lock()
            .map_err(|_| PlaybackError::conflict("PLAYBACK_BUSY", "progress slot is busy"))?;
        if self.fenced.load(Ordering::Acquire) {
            return Err(owner_stopped());
        }
        if p.generation_id != generation_id
            || p.occurrence_id.as_deref() != Some(occurrence_id)
            || p.sequence.is_some_and(|last| sequence <= last)
            || position_ms < p.position_ms
        {
            return Err(PlaybackError::conflict(
                "STALE_PROGRESS",
                "progress sample is stale",
            ));
        }
        p.sequence = Some(sequence);
        p.position_ms = position_ms;
        p.pending = Some((sequence, position_ms));
        Ok(())
    }

    #[allow(dead_code)]
    pub fn final_checkpoint(&self) -> PResult<()> {
        let (tx, rx) = mpsc::channel();
        self.control_tx
            .send(OwnerControl::Checkpoint(tx))
            .map_err(|_| owner_stopped())?;
        rx.recv().unwrap_or_else(|_| Err(owner_stopped()))
    }

    /// Fence ingress immediately; the reply establishes completion of the frozen write.
    pub fn begin_shutdown_checkpoint(&self) -> PResult<mpsc::Receiver<PResult<()>>> {
        self.output_gate.store(false, Ordering::Release);
        self.generation_serial.fetch_add(1, Ordering::AcqRel);
        {
            let _ingress = self.ingress.lock().unwrap_or_else(|e| e.into_inner());
            self.fenced.store(true, Ordering::Release);
        }
        let (tx, rx) = mpsc::channel();
        self.control_tx
            .send(OwnerControl::ShutdownCheckpoint(tx))
            .map_err(|_| owner_stopped())?;
        Ok(rx)
    }

    #[allow(dead_code)]
    pub fn shutdown_checkpoint(&self) -> PResult<()> {
        self.begin_shutdown_checkpoint()?
            .recv()
            .unwrap_or_else(|_| Err(owner_stopped()))
    }

    pub fn stop_and_join(&self) -> PResult<()> {
        self.fenced.store(true, Ordering::Release);
        self.output_gate.store(false, Ordering::Release);
        self.stop_output_workers();
        self.output_gate.store(false, Ordering::Release);
        self.generation_serial.fetch_add(1, Ordering::AcqRel);
        let mut worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(thread) = worker.take() {
            self.fenced.store(true, Ordering::Release);
            let _ = self.control_tx.send(OwnerControl::Stop);
            thread.join().map_err(|_| owner_stopped())?;
        }
        Ok(())
    }

    fn admit_apply(
        &self,
        params: ApplySessionParams,
        guard: Option<crate::sync::MutationGuard>,
    ) -> PResult<mpsc::Receiver<PResult<ApplyResult>>> {
        self.admit_apply_fenced(params, guard, None)
    }

    fn admit_apply_fenced(
        &self,
        params: ApplySessionParams,
        guard: Option<crate::sync::MutationGuard>,
        fence: Option<ApplyFence>,
    ) -> PResult<mpsc::Receiver<PResult<ApplyResult>>> {
        if self.fenced.load(Ordering::Acquire) {
            return Err(owner_stopped());
        }
        let (tx, rx) = mpsc::channel();
        self.command_tx
            .try_send(OwnerCommand::Apply(params, guard, fence, tx))
            .map_err(admission_error)?;
        Ok(rx)
    }
}

fn owner_stopped() -> PlaybackError {
    PlaybackError::conflict("DAEMON_STOPPED", "daemon shutdown rejected playback work")
}

fn list_inner(inner: &Inner, p: ListOccurrencesParams) -> PResult<OccurrencePage> {
    require_schema(p.schema_version)?;
    if p.session_id != inner.session.session_id {
        return Err(PlaybackError::conflict(
            "SESSION_MISMATCH",
            "session identity is stale",
        ));
    }
    if parse_revision(&p.expected_queue_revision)? != inner.session.queue_revision {
        return Err(PlaybackError::conflict(
            "QUEUE_REVISION_CONFLICT",
            "queue revision is stale",
        ));
    }
    let limit = p.limit.unwrap_or(DEFAULT_PAGE_SIZE);
    if !(1..=MAX_PAGE_SIZE).contains(&limit) {
        return Err(PlaybackError::invalid(
            "INVALID_CURSOR",
            "limit must be between 1 and 200",
        ));
    }
    if p.cursor.is_some() && p.around_occurrence_id.is_some() {
        return Err(PlaybackError::invalid(
            "INVALID_CURSOR",
            "cursor and aroundOccurrenceId are mutually exclusive",
        ));
    }
    let main_current = inner
        .session
        .current_occurrence_id
        .as_deref()
        .map(|id| inner.db.playback_occurrence(&inner.session.session_id, id))
        .transpose()
        .map_err(storage)?
        .flatten();
    let main_id = main_current.as_ref().map(|row| row.occurrence_id.clone());
    if p.section != OccurrenceSection::All && p.expected_main_occurrence_id != main_id {
        return Err(PlaybackError::conflict(
            "QUEUE_CONFLICT",
            "main occurrence changed",
        ));
    }
    let (lower, upper) = match p.section {
        OccurrenceSection::All => (None, None),
        OccurrenceSection::Upcoming => (main_current.as_ref().map(|row| row.ordinal), None),
        OccurrenceSection::History => (None, main_current.as_ref().map(|row| row.ordinal)),
    };
    let after = if let Some(cursor) = p.cursor.as_deref() {
        Some(decode_section_cursor(
            cursor,
            &inner.session,
            p.section,
            main_id.as_deref(),
        )?)
    } else if let Some(around) = p.around_occurrence_id.as_deref() {
        let target = inner
            .db
            .playback_occurrence(&inner.session.session_id, around)
            .map_err(storage)?
            .ok_or_else(|| PlaybackError::conflict("INVALID_CURSOR", "locator is absent"))?;
        if lower.is_some_and(|value| target.ordinal <= value)
            || upper.is_some_and(|value| target.ordinal >= value)
        {
            return Err(PlaybackError::conflict(
                "INVALID_CURSOR",
                "locator is outside the requested section",
            ));
        }
        let desired_start = target.ordinal.saturating_sub((limit / 2) as u64);
        match lower {
            Some(exclusive_floor) => Some(desired_start.saturating_sub(1).max(exclusive_floor)),
            None => desired_start.checked_sub(1),
        }
    } else {
        None
    };
    let mut rows = inner
        .db
        .playback_range_page(&inner.session.session_id, lower, upper, after, limit + 1)
        .map_err(storage)?;
    let next = if rows.len() > limit {
        rows.truncate(limit);
        rows.last().map(|o| {
            encode_section_cursor(&inner.session, p.section, main_id.as_deref(), o.ordinal)
        })
    } else {
        None
    };
    let preceding = if p.section == OccurrenceSection::Upcoming {
        rows.first()
            .map(|row| {
                inner.db.playback_predecessor_in_range(
                    &inner.session.session_id,
                    row.ordinal,
                    lower,
                )
            })
            .transpose()
            .map_err(storage)?
            .flatten()
            .map(|row| row.occurrence_id)
    } else {
        None
    };
    let following = if p.section == OccurrenceSection::Upcoming {
        rows.last()
            .map(|row| {
                inner.db.playback_range_page(
                    &inner.session.session_id,
                    lower,
                    upper,
                    Some(row.ordinal),
                    2,
                )
            })
            .transpose()
            .map_err(storage)?
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.occurrence_id)
            .collect()
    } else {
        Vec::new()
    };
    decorate_availability(&inner.db, &mut rows)?;
    let total_occurrence_count = inner
        .db
        .playback_count(&inner.session.session_id)
        .map_err(storage)?;
    let section_count = if p.section == OccurrenceSection::All {
        total_occurrence_count
    } else {
        inner
            .db
            .playback_range_count(&inner.session.session_id, lower, upper)
            .map_err(storage)?
    };
    Ok(OccurrencePage {
        occurrences: rows,
        next_cursor: next.clone(),
        total_occurrence_count,
        section: p.section,
        section_count,
        main_current_occurrence_id: main_id,
        preceding_occurrence_id: preceding,
        end_of_section: following.is_empty() && next.is_none(),
        following_occurrence_ids: following,
    })
}

fn admission_error<T>(error: mpsc::TrySendError<T>) -> PlaybackError {
    match error {
        mpsc::TrySendError::Full(_) => {
            PlaybackError::conflict("PLAYBACK_BUSY", "playback command mailbox is full")
        }
        mpsc::TrySendError::Disconnected(_) => {
            PlaybackError::conflict("PLAYBACK_BUSY", "playback owner is unavailable")
        }
    }
}

fn owner_loop(
    resources: OwnerResources,
    command_rx: mpsc::Receiver<OwnerCommand>,
    control_rx: mpsc::Receiver<OwnerControl>,
) {
    let OwnerResources {
        selection_order,
        events,
        inner,
        executing,
        #[cfg(test)]
        before_apply,
        ingress,
        fenced,
        health,
        generation_serial,
    } = resources;
    let mut last_periodic_checkpoint = Instant::now();
    let mut last_sample = Instant::now();
    loop {
        while let Ok(control) = control_rx.try_recv() {
            match control {
                OwnerControl::Stop => {
                    let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                    freeze_live_shutdown(&mut i);
                    publish_health(&i, &health);
                    album_admission::cancel_pending(&mut i);
                    drop(i);
                    while let Ok(command) = command_rx.try_recv() {
                        reject_unstarted(command);
                    }
                    return;
                }
                OwnerControl::Checkpoint(reply) | OwnerControl::ShutdownCheckpoint(reply) => {
                    // The atomic fence also covers callers admitted before shutdown but
                    // still waiting for a blocking-pool thread to enqueue their command.
                    if fenced.load(Ordering::Acquire) {
                        while let Ok(command) = command_rx.try_recv() {
                            reject_unstarted(command);
                        }
                    }
                    let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                    if fenced.load(Ordering::Acquire) {
                        album_admission::cancel_pending(&mut i);
                    }
                    let result =
                        sample_progress(&mut i, &ingress).and_then(|()| checkpoint_inner(&mut i));
                    if fenced.load(Ordering::Acquire) && result.is_ok() {
                        freeze_live_shutdown(&mut i);
                    }
                    publish_health(&i, &health);
                    let _ = reply.send(result);
                }
            }
        }
        {
            let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
            album_admission::prune(&mut i, fenced.load(Ordering::Acquire));
            retry::dispatch_due(&mut i, Instant::now(), fenced.load(Ordering::Acquire));
            reconcile_outputs(
                &mut i,
                &ingress,
                &generation_serial,
                fenced.load(Ordering::Acquire),
            );
            let previous = i.session.current_occurrence_id.clone();
            let _ = reconcile_presented_handoff(&mut i, &generation_serial);
            if previous != i.session.current_occurrence_id {
                reset_ingress(&i, &ingress);
            }
            if i.pending_terminal
                .as_ref()
                .is_some_and(|pending| pending.generation_id != i.generation_id)
            {
                i.pending_terminal = None;
            }
        }
        let command = command_rx.recv_timeout(Duration::from_millis(25));
        let pending: Vec<_> = events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .drain(..)
            .collect();
        if !pending.is_empty() {
            let mut i = inner.lock().unwrap_or_else(|error| error.into_inner());
            for (_, epoch, generation_id, event) in pending {
                if (matches!(event_kind(&event), 1 | 3 | 4 | 5 | 7)
                    || matches!(&event, PlaybackEvent::Failed { .. }))
                    && epoch != i.control_epoch.load(Ordering::Acquire)
                {
                    continue;
                }
                if !fenced.load(Ordering::Acquire) && i.generation_id == generation_id {
                    let event = match event {
                        PlaybackEvent::BackFailed {
                            operation_id,
                            code,
                            retryable,
                        } => {
                            if !i
                                .playback
                                .pending_back
                                .as_ref()
                                .is_some_and(|pending| pending.operation_id == operation_id)
                            {
                                continue;
                            }
                            i.playback.pending_back = None;
                            i.playback.back_outcome = Some(BackOutcome {
                                operation_id,
                                status: "failed".into(),
                                error: Some(PlaybackFailure {
                                    code: code.clone(),
                                    retryable,
                                }),
                            });
                            // Back opened a new listening attempt before preparation.
                            // Reuse the ordinary durable failure path (including
                            // Preview and storage recovery) before publishing it.
                            PlaybackEvent::Failed { code, retryable }
                        }
                        PlaybackEvent::SeekPipelineFailed {
                            operation_id,
                            code,
                            retryable,
                        } => {
                            if i.playback
                                .pending_seek
                                .as_ref()
                                .is_some_and(|p| p.operation_id == operation_id)
                            {
                                PlaybackEvent::SeekFailed {
                                    operation_id,
                                    code: "SEEK_FAILED".into(),
                                    retryable: true,
                                }
                            } else if i.playback.seek_outcome.as_ref().is_some_and(|s| {
                                s.operation_id == operation_id && s.status == "succeeded"
                            }) {
                                PlaybackEvent::Failed { code, retryable }
                            } else {
                                continue;
                            }
                        }
                        event => event,
                    };
                    let checkpoint_seek = matches!(&event, PlaybackEvent::SeekCommitted { operation_id, .. }
                        if i.playback.pending_seek.as_ref().is_some_and(|p| &p.operation_id == operation_id));
                    let output_lost = matches!(&event, PlaybackEvent::Failed { code, .. } if code == "OUTPUT_LOST");
                    if i.pending_terminal.is_some() {
                        continue;
                    }
                    if let PlaybackEvent::Failed { code, retryable } = &event
                        && *retryable
                        && epoch == i.control_epoch.load(Ordering::Acquire)
                        && retry::schedule(
                            &mut i,
                            &ingress,
                            &generation_serial,
                            code,
                            Instant::now(),
                        )
                    {
                        reset_ingress(&i, &ingress);
                        publish_health(&i, &health);
                        continue;
                    }
                    if let PlaybackEvent::HandoffPresented {
                        token,
                        metadata,
                        duration_ms,
                        representation,
                        selected_quality,
                        predecessor_position_ms,
                        successor_offset_frames,
                        sample_rate,
                        seek,
                    } = &event
                    {
                        let _ = adopt_presented_handoff(
                            &mut i,
                            token.clone(),
                            metadata.clone(),
                            *duration_ms,
                            representation.clone(),
                            selected_quality.clone(),
                            *predecessor_position_ms,
                            *successor_offset_frames,
                            *sample_rate,
                            seek.clone(),
                            &generation_serial,
                        );
                        reset_ingress(&i, &ingress);
                        publish_health(&i, &health);
                        continue;
                    }
                    if i.preview.is_some()
                        && let PlaybackEvent::Failed { code, retryable } = &event
                        && code != "OUTPUT_RETIREMENT_PENDING"
                    {
                        if i.playback.status == PlaybackStatus::Error {
                            continue;
                        }
                        let _ = sample_progress(&mut i, &ingress);
                        if let Some(mut evidence) = i.reporting_preview.take() {
                            evidence.freeze(
                                i.playback.duration_ms,
                                if code == "OUTPUT_LOST" {
                                    TerminalReason::OutputLoss
                                } else {
                                    TerminalReason::TechnicalFailure
                                },
                            );
                            record_or_note_live_report(&mut i, &evidence);
                        }
                        if code == "OUTPUT_LOST"
                            && let Some(preview) = i.preview.as_mut()
                        {
                            preview.resume_inhibited = true;
                        }
                        i.output_gate.store(false, Ordering::Release);
                        if let Some(preview) = i.preview.as_mut() {
                            preview.state = TransportState::Paused;
                        }
                        i.playback.status = PlaybackStatus::Error;
                        i.playback.error = Some(PlaybackFailure {
                            code: if code == "OUTPUT_LOST" {
                                code.clone()
                            } else {
                                "PREVIEW_FAILED".into()
                            },
                            retryable: *retryable,
                        });
                        i.state_sequence = i.state_sequence.saturating_add(1);
                        i.dirty = true;
                        let persisted = i
                            .preview
                            .as_ref()
                            .map(|preview| preview.persisted(&i.session.session_id));
                        let duration_ms = i.playback.duration_ms;
                        if let Some(persisted) = persisted {
                            match i.db.record_audition_failure(
                                &i.session,
                                &persisted,
                                code,
                                duration_ms,
                            ) {
                                Ok(()) => {
                                    i.dirty = false;
                                    i.persistence = Status {
                                        status: "ok".into(),
                                        code: None,
                                    };
                                }
                                Err(_) => mark_persistence_failed(&mut i),
                            }
                        }
                        reset_ingress(&i, &ingress);
                        publish_health(&i, &health);
                        continue;
                    }
                    if i.preview_return_pending {
                        if matches!(&event, PlaybackEvent::Active) {
                            i.preview_return_pending = false;
                        } else if let PlaybackEvent::Failed { code, .. } = &event
                            && code != "OUTPUT_RETIREMENT_PENDING"
                        {
                            i.output_gate.store(false, Ordering::Release);
                            i.session.state = TransportState::Paused;
                            i.playback.status = PlaybackStatus::Error;
                            i.playback.error = Some(PlaybackFailure {
                                code: "PREVIEW_RETURN_FAILED".into(),
                                retryable: true,
                            });
                            i.state_sequence = i.state_sequence.saturating_add(1);
                            i.dirty = true;
                            match i.db.persist_playback_state(&i.session) {
                                Ok(()) => {
                                    i.dirty = false;
                                    i.checkpointed_position_ms = i.session.position_ms;
                                    i.persistence = Status {
                                        status: "ok".into(),
                                        code: None,
                                    };
                                }
                                Err(_) => mark_persistence_failed(&mut i),
                            }
                            reset_ingress(&i, &ingress);
                            publish_health(&i, &health);
                            continue;
                        }
                    }
                    if let PlaybackEvent::Failed { code, retryable } = &event
                        && code != "OUTPUT_LOST"
                        && code != "OUTPUT_RETIREMENT_PENDING"
                        && i.session.current_occurrence_id.is_some()
                    {
                        if i.playback.status == PlaybackStatus::Error {
                            continue;
                        }
                        let _ = sample_progress(&mut i, &ingress);
                        let mut terminal =
                            terminal_plan(&i, "technicalFailure", PlaybackStatus::Error);
                        terminal.session.state = TransportState::Paused;
                        terminal.failure = Some(PlaybackFailure {
                            code: code.clone(),
                            retryable: *retryable,
                        });
                        if commit_terminal(&mut i, terminal, &generation_serial, false).is_err() {
                            reset_ingress(&i, &ingress);
                            publish_health(&i, &health);
                            continue;
                        }
                    }
                    if let PlaybackEvent::Completed { position_ms } = event {
                        if matches!(
                            i.playback.status,
                            PlaybackStatus::Completed | PlaybackStatus::Error
                        ) {
                            continue;
                        }
                        if let Some(evidence) = if i.preview.is_some() {
                            i.reporting_preview.as_mut()
                        } else {
                            i.reporting_main.as_mut()
                        } {
                            evidence.sample(&generation_id, position_ms, true);
                        }
                        if i.preview.is_some() {
                            if let Some(preview) = i.preview.as_mut() {
                                preview.position_ms = position_ms;
                            }
                            match finish_preview(
                                &mut i,
                                true,
                                "naturalCompletion",
                                &generation_serial,
                            ) {
                                Ok(returned) if returned.resume_audio => {
                                    let generation = i.generation_id.clone();
                                    if let Some(outputs) = i.outputs.as_mut() {
                                        outputs.effect = Some(generation);
                                    }
                                }
                                Ok(_) => {}
                                Err(_) => {}
                            }
                            reset_ingress(&i, &ingress);
                            publish_health(&i, &health);
                            continue;
                        }
                        match complete_occurrence(&mut i, position_ms, &generation_serial) {
                            Ok(true) => {
                                reset_ingress(&i, &ingress);
                                publish_health(&i, &health);
                                continue;
                            }
                            Ok(false) => {
                                reset_ingress(&i, &ingress);
                                publish_health(&i, &health);
                                continue;
                            }
                            Err(_) => {
                                if i.pending_terminal.is_none() {
                                    let mut terminal = terminal_plan(
                                        &i,
                                        "naturalCompletion",
                                        PlaybackStatus::Completed,
                                    );
                                    terminal.session.position_ms = position_ms;
                                    terminal.departed_position_ms = position_ms;
                                    terminal.resolve_successor = true;
                                    freeze_terminal(&mut i, terminal);
                                }
                                reset_ingress(&i, &ingress);
                                publish_health(&i, &health);
                                continue;
                            }
                        }
                    }
                    if output_lost {
                        i.output_gate.store(false, Ordering::Release);
                        let _ = sample_progress(&mut i, &ingress);
                        // A lost output closes this audible segment. A later
                        // explicit resume starts fresh evidence at its cursor.
                        if let Some(mut evidence) = i.reporting_main.take() {
                            evidence.freeze(i.playback.duration_ms, TerminalReason::OutputLoss);
                            record_or_note_live_report(&mut i, &evidence);
                        }
                        if let Some(mut evidence) = i.reporting_preview.take() {
                            evidence.freeze(i.playback.duration_ms, TerminalReason::OutputLoss);
                            record_or_note_live_report(&mut i, &evidence);
                        }
                        if let Some(position) =
                            super::audio::global().captured_position(&generation_id)
                        {
                            i.session.position_ms = i.session.position_ms.max(position);
                        }
                        supersede_pending_seek(&mut i);
                        generation_serial.fetch_add(1, Ordering::AcqRel);
                        super::audio::global().control(ControlAction::Stop);
                        i.generation_id = Uuid::new_v4().to_string();
                        i.dirty = true;
                    }
                    let previous_position = i.session.position_ms;
                    apply_playback_event(&mut i, event);
                    if checkpoint_seek || i.session.position_ms < previous_position {
                        reset_ingress(&i, &ingress);
                    } else {
                        refresh_ingress(&i, &ingress);
                    }
                    if output_lost || checkpoint_seek {
                        let _ = checkpoint_inner(&mut i);
                    }
                    publish_health(&i, &health);
                }
            }
        }
        match command {
            Ok(OwnerCommand::SaveSnapshot(params, _guard, _permit, reply)) => {
                let i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else {
                    export::capture(&i, &params)
                };
                // Commit/rollback is complete before acknowledging: a caller
                // may immediately admit its next explicit save after the reply.
                drop(_permit);
                let _ = reply.send(with_metadata(result, &i));
            }
            Ok(OwnerCommand::ReserveAlbum(params, guard, reply)) => {
                let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else {
                    album_admission::reserve(&mut i, params, guard)
                };
                let _ = reply.send(with_metadata(result, &i));
            }
            Ok(OwnerCommand::CommitAlbum(reservation, sources, policy, representations, reply)) => {
                let _selection_guard = selection_order
                    .gate
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else {
                    album_admission::commit(
                        &mut i,
                        reservation,
                        sources,
                        policy,
                        representations,
                        &generation_serial,
                    )
                };
                if result.is_ok() {
                    reset_ingress(&i, &ingress);
                }
                supersede_selection_after_commit(&selection_order, &result);
                publish_health(&i, &health);
                let _ = reply.send(with_metadata(result, &i));
            }
            Ok(OwnerCommand::ListOutputs(params, reply)) => {
                let i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let result = list_outputs(&i, params);
                let _ = reply.send(with_metadata(result, &i));
            }
            Ok(OwnerCommand::SelectOutput(params, _guard, reply)) => {
                let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else {
                    select_output(&mut i, params, &ingress, &generation_serial)
                };
                refresh_ingress(&i, &ingress);
                let _ = reply.send(with_metadata(result, &i));
            }
            Ok(OwnerCommand::Snapshot(reply)) => {
                let i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let _ = reply.send(with_metadata(snapshot(&i), &i));
            }
            Ok(OwnerCommand::FeedbackTarget(query, reply)) => {
                let i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else {
                    feedback::target(&i, &query)
                };
                let _ = reply.send(with_metadata(result, &i));
            }
            Ok(OwnerCommand::AcceptFeedback(target, verified, write, _guard, reply)) => {
                let i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else {
                    feedback::accept(&i, target, verified, write)
                };
                let _ = reply.send(with_metadata(result, &i));
            }
            Ok(OwnerCommand::ReserveRadio(reply)) => {
                let mut i = inner.lock().unwrap_or_else(|error| error.into_inner());
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else {
                    reserve_radio_inner(&mut i)
                };
                let _ = reply.send(with_metadata(result, &i));
            }
            Ok(OwnerCommand::AdmitRadio(
                lease,
                candidates,
                failure,
                more_windows,
                transition,
                reply,
            )) => {
                let mut i = inner.lock().unwrap_or_else(|error| error.into_inner());
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else {
                    admit_radio_inner(
                        &mut i,
                        &lease,
                        &candidates,
                        failure,
                        more_windows,
                        transition,
                        &generation_serial,
                    )
                };
                if result.is_err() && i.session.queue_kind == QueueKind::Radio {
                    i.radio_inflight = None;
                    if let Some(radio) = i.session.radio.as_mut() {
                        radio.status = super::radio::RadioStatus::Waiting;
                        radio.reason = Some("radio.persistenceFailure".into());
                    }
                    mark_persistence_failed(&mut i);
                }
                publish_health(&i, &health);
                let _ = reply.send(with_metadata(result, &i));
            }
            Ok(OwnerCommand::List(params, reply)) => {
                let i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let _ = reply.send(with_metadata(list_inner(&i, params), &i));
            }
            Ok(OwnerCommand::Apply(params, _mutation_guard, selection_fence, reply)) => {
                executing.store(true, Ordering::Release);
                #[cfg(test)]
                {
                    let gate = before_apply.lock().unwrap().take();
                    if let Some((started, resume)) = gate {
                        let _ = started.send(());
                        // Disconnect also releases the owner if the test unwinds.
                        let _ = resume.recv();
                    }
                }
                let _selection_guard = if let Some(fence) = selection_fence.as_ref() {
                    fence.order.gate.lock().unwrap_or_else(|error| error.into_inner())
                } else {
                    selection_order
                        .gate
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                };
                let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let result = if selection_fence
                    .as_ref()
                    .is_some_and(|fence| fence.order.epoch.load(Ordering::Acquire) != fence.expected)
                {
                    Err(PlaybackError::conflict(
                        "PLAYBACK_SELECTION_CANCELLED",
                        "Playback selection start was superseded",
                    ))
                } else if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else {
                    prune_dedup(&mut i);
                    if album_admission::contains_command(&i, &params.command_id)
                        || i.control_dedup.contains_key(&params.command_id)
                        || i.output_dedup.contains_key(&params.command_id)
                        || i.seek_dedup.contains_key(&params.command_id)
                        || i.preview_dedup.contains_key(&params.command_id)
                    {
                        Err(PlaybackError::conflict(
                            "COMMAND_ID_REUSED",
                            "command identity was reused with another payload",
                        ))
                    } else if let Some(old) = i.dedup.get(&params.command_id) {
                        if old.payload == params {
                            old.result.clone().map(|mut result| {
                                result.start_audio = false;
                                result
                            })
                        } else {
                            Err(PlaybackError::conflict(
                                "COMMAND_ID_REUSED",
                                "command identity was reused with another payload",
                            ))
                        }
                    } else {
                        let result = sample_progress_if_due(
                            &mut i,
                            &ingress,
                            &mut last_sample,
                            Instant::now(),
                        )
                        .and_then(|()| apply_inner(&mut i, &params, &generation_serial));
                        if result.is_ok() {
                            refresh_ingress(&i, &ingress);
                        }
                        retain_dedup(&mut i, params, result.clone());
                        result
                    }
                };
                if selection_fence.is_none() {
                    supersede_selection_after_commit(&selection_order, &result);
                }
                let result = with_metadata(result, &i).map(|mut result| {
                    result.current_metadata = metadata(&i);
                    result
                });
                publish_health(&i, &health);
                let _ = reply.send(result);
                executing.store(false, Ordering::Release);
            }
            Ok(OwnerCommand::Preview(params, _mutation_guard, reply)) => {
                executing.store(true, Ordering::Release);
                let _selection_guard = selection_order
                    .gate
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                prune_dedup(&mut i);
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else if album_admission::contains_command(&i, &params.command_id)
                    || i.dedup.contains_key(&params.command_id)
                    || i.output_dedup.contains_key(&params.command_id)
                    || i.control_dedup.contains_key(&params.command_id)
                    || i.seek_dedup.contains_key(&params.command_id)
                {
                    Err(PlaybackError::conflict(
                        "COMMAND_ID_REUSED",
                        "command identity was reused with another payload",
                    ))
                } else if let Some(entry) = i.preview_dedup.get(&params.command_id) {
                    if entry.payload == params {
                        entry.result.clone().map(|mut snapshot| {
                            snapshot.resume_audio = false;
                            snapshot
                        })
                    } else {
                        Err(PlaybackError::conflict(
                            "COMMAND_ID_REUSED",
                            "command identity was reused with another payload",
                        ))
                    }
                } else {
                    let result = sample_progress(&mut i, &ingress)
                        .and_then(|()| preview_inner(&mut i, &params, &generation_serial));
                    i.preview_dedup.insert(
                        params.command_id.clone(),
                        PreviewDedupEntry {
                            at: Instant::now(),
                            payload: params.clone(),
                            result: result.clone(),
                        },
                    );
                    i.preview_dedup_order.push_back(params.command_id.clone());
                    while i.preview_dedup_order.len() > 1024 {
                        if let Some(id) = i.preview_dedup_order.pop_front() {
                            i.preview_dedup.remove(&id);
                        }
                    }
                    result
                };
                if result.is_ok() {
                    refresh_ingress(&i, &ingress);
                }
                supersede_selection_after_commit(&selection_order, &result);
                publish_health(&i, &health);
                let _ = reply.send(with_metadata(result, &i));
                executing.store(false, Ordering::Release);
            }
            Ok(OwnerCommand::Control(params, _mutation_guard, reply)) => {
                executing.store(true, Ordering::Release);
                let _selection_guard = selection_order
                    .gate
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                prune_dedup(&mut i);
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else if album_admission::contains_command(&i, &params.command_id)
                    || i.dedup.contains_key(&params.command_id)
                    || i.output_dedup.contains_key(&params.command_id)
                    || i.seek_dedup.contains_key(&params.command_id)
                    || i.preview_dedup.contains_key(&params.command_id)
                {
                    Err(PlaybackError::conflict(
                        "COMMAND_ID_REUSED",
                        "command identity was reused with another payload",
                    ))
                } else if let Some((old, result)) = i.control_dedup.get(&params.command_id) {
                    if old == &params {
                        result.clone().map(|mut snapshot| {
                            snapshot.resume_audio = false;
                            snapshot.seek_audio = false;
                            snapshot.back_audio = false;
                            snapshot
                        })
                    } else {
                        Err(PlaybackError::conflict(
                            "COMMAND_ID_REUSED",
                            "command identity was reused with another payload",
                        ))
                    }
                } else {
                    let result = sample_progress(&mut i, &ingress)
                        .and_then(|()| control_inner(&mut i, &params, &generation_serial));
                    i.control_dedup
                        .insert(params.command_id.clone(), (params.clone(), result.clone()));
                    i.control_dedup_order.push_back(params.command_id.clone());
                    while i.control_dedup_order.len() > 1024 {
                        if let Some(id) = i.control_dedup_order.pop_front() {
                            i.control_dedup.remove(&id);
                        }
                    }
                    result
                };
                if result.is_ok() {
                    refresh_ingress(&i, &ingress);
                }
                supersede_selection_after_commit(&selection_order, &result);
                publish_health(&i, &health);
                let _ = reply.send(with_metadata(result, &i));
                executing.store(false, Ordering::Release);
            }
            Ok(OwnerCommand::Seek(params, _mutation_guard, reply)) => {
                executing.store(true, Ordering::Release);
                let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                prune_dedup(&mut i);
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else if album_admission::contains_command(&i, &params.command_id)
                    || i.dedup.contains_key(&params.command_id)
                    || i.output_dedup.contains_key(&params.command_id)
                    || i.control_dedup.contains_key(&params.command_id)
                    || i.preview_dedup.contains_key(&params.command_id)
                {
                    Err(PlaybackError::conflict(
                        "COMMAND_ID_REUSED",
                        "command identity was reused with another payload",
                    ))
                } else if let Some((old, result)) = i.seek_dedup.get(&params.command_id) {
                    if old == &params {
                        result.clone().map(|mut snapshot| {
                            snapshot.seek_audio = false;
                            snapshot
                        })
                    } else {
                        Err(PlaybackError::conflict(
                            "COMMAND_ID_REUSED",
                            "command identity was reused with another payload",
                        ))
                    }
                } else {
                    let result = sample_progress(&mut i, &ingress)
                        .and_then(|()| seek_inner(&mut i, &params, &generation_serial));
                    i.seek_dedup
                        .insert(params.command_id.clone(), (params.clone(), result.clone()));
                    i.seek_dedup_order.push_back(params.command_id.clone());
                    while i.seek_dedup_order.len() > 1024 {
                        if let Some(id) = i.seek_dedup_order.pop_front() {
                            i.seek_dedup.remove(&id);
                        }
                    }
                    result
                };
                if result.is_ok() {
                    refresh_ingress(&i, &ingress);
                }
                publish_health(&i, &health);
                let _ = reply.send(with_metadata(result, &i));
                executing.store(false, Ordering::Release);
            }
            Ok(OwnerCommand::NativeControl(intent, _mutation_guard, reply)) => {
                executing.store(true, Ordering::Release);
                let _selection_guard = selection_order
                    .gate
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else {
                    sample_progress(&mut i, &ingress)
                        .and_then(|()| native_control_inner(&mut i, intent, &generation_serial))
                };
                if result.is_ok() {
                    refresh_ingress(&i, &ingress);
                }
                supersede_selection_after_commit(&selection_order, &result);
                publish_health(&i, &health);
                let _ = reply.send(with_metadata(result, &i));
                executing.store(false, Ordering::Release);
            }
            Ok(OwnerCommand::RetryRestore(_mutation_guard, reply)) => {
                executing.store(true, Ordering::Release);
                let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
                let result = if fenced.load(Ordering::Acquire) {
                    Err(owner_stopped())
                } else {
                    retry_restore_inner(&mut i, &generation_serial)
                };
                if result.is_ok() {
                    refresh_ingress(&i, &ingress);
                }
                publish_health(&i, &health);
                let _ = reply.send(with_metadata(result, &i));
                executing.store(false, Ordering::Release);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        if !fenced.load(Ordering::Acquire)
            && (last_sample.elapsed() >= Duration::from_millis(250)
                || last_periodic_checkpoint.elapsed() >= Duration::from_secs(5))
        {
            let mut i = inner.lock().unwrap_or_else(|e| e.into_inner());
            if last_sample.elapsed() >= Duration::from_millis(250) {
                let _ = sample_progress_if_due(&mut i, &ingress, &mut last_sample, Instant::now());
            }
            if last_periodic_checkpoint.elapsed() >= Duration::from_secs(5) {
                let _ = checkpoint_inner(&mut i);
                last_periodic_checkpoint = Instant::now();
            }
            publish_health(&i, &health);
        }
    }
}

fn sample_progress_if_due(
    i: &mut Inner,
    ingress: &Mutex<ProgressIngress>,
    last: &mut Instant,
    now: Instant,
) -> PResult<()> {
    if now.saturating_duration_since(*last) >= Duration::from_millis(250) {
        sample_progress(i, ingress)?;
        *last = now;
    }
    Ok(())
}

fn sample_progress(i: &mut Inner, ingress: &Mutex<ProgressIngress>) -> PResult<()> {
    let mut p = ingress.lock().unwrap_or_else(|e| e.into_inner());
    if i.pending_terminal.is_some()
        || matches!(
            i.playback.status,
            PlaybackStatus::Completed | PlaybackStatus::Error
        )
    {
        p.pending = None;
        return Ok(());
    }
    if let Some((_, position)) = p.pending {
        let next = i
            .state_sequence
            .checked_add(1)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or_else(|| PlaybackError::invalid("INVALID_SESSION", "state sequence overflow"))?;
        p.pending = None;
        if p.generation_id == i.generation_id && p.occurrence_id == active_occurrence_id(i) {
            let audible = active_state(i) == TransportState::Playing
                && i.playback.status == PlaybackStatus::Active;
            if let Some(evidence) = if i.preview.is_some() {
                i.reporting_preview.as_mut()
            } else {
                i.reporting_main.as_mut()
            } {
                evidence.sample(&p.generation_id, position, audible);
            }
            if let Some(preview) = i.preview.as_mut() {
                if !preview.seek_discontinuous && position >= preview.position_ms {
                    preview.contiguous_heard_ms = preview.contiguous_heard_ms.max(position);
                }
                preview.position_ms = position;
            } else {
                i.session.position_ms = position;
            }
            i.state_sequence = next;
            i.dirty = true;
        }
    }
    Ok(())
}

fn ensure_reporting_evidence(i: &mut Inner) {
    if let Some(preview) = i.preview.as_ref() {
        let id = &preview.occurrence.occurrence_id;
        if i.reporting_preview
            .as_ref()
            .is_none_or(|e| e.occurrence_id != *id)
        {
            i.reporting_preview = Some(HeardEvidence::new(
                &i.session.session_id,
                id,
                id,
                &preview.occurrence.source.server_id,
                &preview.occurrence.source.track_id,
                &i.generation_id,
                preview.position_ms,
            ));
        } else if let Some(evidence) = i.reporting_preview.as_mut() {
            evidence.discontinuity(&i.generation_id, preview.position_ms);
        }
        return;
    }
    let Some(id) = i.session.current_occurrence_id.as_deref() else {
        return;
    };
    let (Ok(Some(attempt_id)), Ok(Some(occurrence))) = (
        i.db.active_playback_attempt(),
        i.db.playback_occurrence(&i.session.session_id, id),
    ) else {
        return;
    };
    if i.reporting_main.as_ref().is_none_or(|e| {
        e.session_id != i.session.session_id || e.occurrence_id != id || e.attempt_id != attempt_id
    }) {
        i.reporting_main = Some(HeardEvidence::new(
            &i.session.session_id,
            id,
            &attempt_id,
            &occurrence.source.server_id,
            &occurrence.source.track_id,
            &i.generation_id,
            i.session.position_ms,
        ));
    } else if let Some(evidence) = i.reporting_main.as_mut() {
        evidence.discontinuity(&i.generation_id, i.session.position_ms);
    }
}

fn freeze_live_shutdown(i: &mut Inner) {
    if let Some(mut evidence) = i.reporting_main.take() {
        evidence.freeze(i.playback.duration_ms, TerminalReason::Shutdown);
        record_or_note_live_report(i, &evidence);
    }
    if let Some(mut evidence) = i.reporting_preview.take() {
        evidence.freeze(i.playback.duration_ms, TerminalReason::Shutdown);
        record_or_note_live_report(i, &evidence);
    }
}

fn record_or_note_live_report(i: &mut Inner, evidence: &HeardEvidence) {
    if i.db.record_live_report(evidence).is_err() {
        // Keep a bounded, source-scoped failure visible while this daemon runs.
        // The operation was never committed and must not be sent or retried.
        eprintln!("[LiveReport] journal unavailable; completion was not submitted");
        if i.reporting_failures.len() == 32 {
            i.reporting_failures.remove(0);
        }
        i.reporting_failures
            .push(LiveReportRow::journal_failure(evidence));
    }
}

fn refresh_ingress(i: &Inner, ingress: &Mutex<ProgressIngress>) {
    let mut p = ingress.lock().unwrap_or_else(|e| e.into_inner());
    if p.generation_id != i.generation_id
        || p.occurrence_id != active_occurrence_id(i)
        || (active_state(i) == TransportState::Paused && p.position_ms > active_position(i))
    {
        reset_progress(i, &mut p);
    }
}
fn reset_ingress(i: &Inner, ingress: &Mutex<ProgressIngress>) {
    reset_progress(i, &mut ingress.lock().unwrap_or_else(|e| e.into_inner()));
}
fn reset_progress(i: &Inner, p: &mut ProgressIngress) {
    p.generation_id = i.generation_id.clone();
    p.occurrence_id = active_occurrence_id(i);
    p.sequence = None;
    p.position_ms = active_position(i);
    p.pending = None;
}

fn active_occurrence_id(i: &Inner) -> Option<String> {
    i.preview
        .as_ref()
        .map(|preview| preview.occurrence.occurrence_id.clone())
        .or_else(|| i.session.current_occurrence_id.clone())
}

fn active_position(i: &Inner) -> u64 {
    i.preview
        .as_ref()
        .map_or(i.session.position_ms, |preview| preview.position_ms)
}

fn active_state(i: &Inner) -> TransportState {
    i.preview
        .as_ref()
        .map_or(i.session.state, |preview| preview.state)
}

// Output transitions abandon preparation without carrying its intent into a new generation.
fn supersede_pending_seek(i: &mut Inner) {
    if let Some(pending) = i.playback.pending_seek.take() {
        i.playback.seek_outcome = Some(SeekOutcome {
            operation_id: pending.operation_id,
            requested_position_ms: pending.requested_position_ms,
            actual_position_ms: None,
            status: "superseded".into(),
            error: None,
        });
    }
    i.seek_resume_after_commit = false;
}
fn supersede_pending_back(i: &mut Inner) {
    i.playback.pending_back = None;
}
fn publish_health(i: &Inner, health: &Mutex<PlaybackHealth>) {
    *health.lock().unwrap_or_else(|e| e.into_inner()) = PlaybackHealth {
        restoration: i.restoration.clone(),
        persistence: i.persistence.clone(),
    };
    publish_sync_protection(i);
    wake_radio(i);
    if let Some(sender) = i.reporting_status_tx.as_ref() {
        let _ = sender.try_send(live_status_sample_inner(i));
    }
}

fn publish_sync_protection(i: &Inner) {
    use crate::sync::protection::{EvidenceReason, Health, POLICY_VERSION, Snapshot};
    let now_ms = super::adaptation::monotonic_ms();
    let active = matches!(
        active_state(i),
        TransportState::Playing | TransportState::Buffering
    );
    let paused = active_state(i) == TransportState::Paused;
    if !active && !paused {
        i.sync_protection.publish(None);
        return;
    }
    if paused {
        let retained = i
            .sync_protection
            .snapshot()
            .filter(|snapshot| {
                snapshot.session_id == i.session.session_id
                    && snapshot.generation_id == i.generation_id
                    && now_ms <= snapshot.observed_ms.saturating_add(5_000)
            })
            .map(|mut snapshot| {
                snapshot.expires_ms = snapshot.observed_ms.saturating_add(5_000);
                snapshot
            });
        i.sync_protection.publish(retained);
        return;
    }
    let (Some(metadata), Some(quality)) = (&i.playback.metadata, &i.playback.selected_quality)
    else {
        i.sync_protection.publish(None);
        return;
    };
    let scope = super::adaptation::ObservationScope {
        server_id: metadata.source.server_id.clone(),
        representation_id: quality.representation_id.clone(),
    };
    let required = quality
        .bitrate_kbps
        .map(|kbps| u64::from(kbps).saturating_mul(1_000) / 8);
    let evidence = super::adaptation::sync_evidence(&scope, required, now_ms);
    let previous = i.sync_protection.snapshot();
    let previous_current = previous.as_ref().filter(|snapshot| {
        snapshot.session_id == i.session.session_id
            && snapshot.generation_id == i.generation_id
            && now_ms <= snapshot.expires_ms
    });
    let previous_protected = previous_current
        .filter(|snapshot| matches!(snapshot.health, Health::Risk | Health::Recovering));
    let (health, observed_ms, expires_ms, recovery_started_ms) = match evidence.class {
        super::adaptation::SyncEvidenceClass::Risk => (
            Health::Risk,
            evidence.newest_ms,
            evidence
                .newest_ms
                .saturating_add(super::adaptation::OBSERVATION_WINDOW_MS),
            None,
        ),
        super::adaptation::SyncEvidenceClass::Recovering
            if previous_protected.is_some() && evidence.recovery_qualified =>
        {
            let recovery_started = previous_protected
                .and_then(|snapshot| snapshot.recovery_started_ms)
                .unwrap_or_else(|| {
                    evidence.oldest_ms.max(
                        previous_protected
                            .and_then(|snapshot| snapshot.risk_started_ms)
                            .unwrap_or(evidence.oldest_ms),
                    )
                });
            let recovered = evidence.newest_ms.saturating_sub(recovery_started)
                >= super::adaptation::RECOVERY_WINDOW_MS;
            (
                if recovered {
                    Health::Healthy
                } else {
                    Health::Recovering
                },
                evidence.newest_ms,
                evidence
                    .newest_ms
                    .saturating_add(super::adaptation::OBSERVATION_WINDOW_MS),
                (!recovered).then_some(recovery_started),
            )
        }
        super::adaptation::SyncEvidenceClass::Unknown if previous_protected.is_some() => {
            let previous = previous_protected.expect("checked above");
            (
                Health::Recovering,
                previous.observed_ms,
                previous.expires_ms,
                None,
            )
        }
        super::adaptation::SyncEvidenceClass::Unknown => (
            Health::Unknown,
            evidence.newest_ms,
            evidence
                .newest_ms
                .saturating_add(super::adaptation::OBSERVATION_WINDOW_MS),
            None,
        ),
        super::adaptation::SyncEvidenceClass::Recovering => (
            Health::Healthy,
            evidence.newest_ms,
            evidence
                .newest_ms
                .saturating_add(super::adaptation::OBSERVATION_WINDOW_MS),
            None,
        ),
    };
    let risk_started_ms = if matches!(health, Health::Risk | Health::Recovering) {
        previous_protected
            .and_then(|snapshot| snapshot.risk_started_ms)
            .or(Some(now_ms))
    } else {
        None
    };
    i.sync_protection.publish(Some(Snapshot {
        policy_version: POLICY_VERSION,
        session_id: i.session.session_id.clone(),
        generation_id: i.generation_id.clone(),
        preview: i.preview.is_some(),
        server_id: Some(metadata.source.server_id.clone()),
        representation_id: quality.representation_id.clone(),
        observed_ms,
        expires_ms,
        risk_started_ms,
        recovery_started_ms,
        eligible_samples: evidence.eligible_samples,
        health,
        evidence_reason: match evidence.reason {
            super::adaptation::SyncEvidenceReason::InsufficientEvidence => {
                EvidenceReason::InsufficientEvidence
            }
            super::adaptation::SyncEvidenceReason::CompressedDepletion => {
                EvidenceReason::CompressedDepletion
            }
            super::adaptation::SyncEvidenceReason::PcmDepletion => EvidenceReason::PcmDepletion,
            super::adaptation::SyncEvidenceReason::BufferDepletion => {
                EvidenceReason::BufferDepletion
            }
            super::adaptation::SyncEvidenceReason::UnsustainableDelivery => {
                EvidenceReason::UnsustainableDelivery
            }
            super::adaptation::SyncEvidenceReason::RecoveryPending => {
                EvidenceReason::RecoveryPending
            }
        },
    }));
}

fn wake_radio(i: &Inner) {
    if i.session.queue_kind == QueueKind::Radio
        && i.preview.is_none()
        && i.radio_inflight.is_none()
        && !i.radio_wait_for_transition
        && i.playback.status != PlaybackStatus::Stopped
        && i.session.radio.as_ref().is_some_and(|radio| {
            matches!(
                radio.status,
                super::radio::RadioStatus::Ready | super::radio::RadioStatus::Filling
            )
        })
    {
        if let Some(sender) = &i.radio_wake {
            let _ = sender.try_send(());
        }
    }
}

fn reserve_radio_inner(i: &mut Inner) -> PResult<Option<super::radio::RefillLease>> {
    if i.preview.is_some()
        || i.radio_inflight.is_some()
        || i.restoration.status == "error"
        || i.pending_terminal.is_some()
        || i.playback.status == PlaybackStatus::Stopped
    {
        return Ok(None);
    }
    let Some(radio) = i.session.radio.as_ref() else {
        return Ok(None);
    };
    if i.session.queue_kind != QueueKind::Radio
        || matches!(
            radio.status,
            super::radio::RadioStatus::Waiting | super::radio::RadioStatus::Stopped
        )
    {
        return Ok(None);
    }
    let Some(original_settings) = radio.original_settings.clone() else {
        return Ok(None);
    };
    let center = radio.center.clone();
    let cycle = radio.cycle;
    let Some(current_id) = i.session.current_occurrence_id.as_ref() else {
        return Ok(None);
    };
    let current =
        i.db.playback_occurrence(&i.session.session_id, current_id)
            .map_err(storage)?
            .ok_or_else(|| {
                PlaybackError::invalid("INVALID_SESSION", "Radio current occurrence is absent")
            })?;
    let count =
        i.db.radio_auto_upcoming_count(&i.session.session_id, current.ordinal)
            .map_err(storage)?;
    let Some(capacity) = super::radio::refill_capacity(count as usize) else {
        return Ok(None);
    };
    let refill_id = Uuid::new_v4().to_string();
    let mut next = i.session.clone();
    if let Some(radio) = next.radio.as_mut() {
        radio.status = super::radio::RadioStatus::Filling;
        if !matches!(
            radio.reason.as_deref(),
            Some(
                "radio.sharedTrackCredit"
                    | "radio.similarArtist"
                    | "radio.newStartingPoint"
                    | "radio.newCycle"
            )
        ) {
            radio.reason = None;
        }
    }
    i.db.checkpoint_radio_state(&next).map_err(storage)?;
    i.session = next;
    i.radio_inflight = Some(refill_id.clone());
    i.state_sequence = i.state_sequence.saturating_add(1);
    Ok(Some(super::radio::RefillLease {
        session_id: i.session.session_id.clone(),
        generation_id: i.generation_id.clone(),
        queue_revision: i.session.queue_revision,
        refill_id,
        center,
        cycle,
        original_settings,
        capacity,
    }))
}

fn admit_radio_inner(
    i: &mut Inner,
    lease: &super::radio::RefillLease,
    candidates: &[super::selection::SelectionCandidate],
    failure: Option<String>,
    more_windows: bool,
    transition: Option<super::radio::RadioTransition>,
    generation_serial: &AtomicU64,
) -> PResult<bool> {
    if i.radio_inflight.as_deref() != Some(lease.refill_id.as_str()) {
        crate::daemon_log!(
            "[Radio] refill_discarded refill={} reason=superseded",
            lease.refill_id
        );
        return Ok(false);
    }
    i.radio_inflight = None;
    if i.preview.is_some()
        || i.session.queue_kind != QueueKind::Radio
        || i.session.session_id != lease.session_id
        || i.generation_id != lease.generation_id
        || i.session.queue_revision != lease.queue_revision
        || i.session
            .radio
            .as_ref()
            .and_then(|radio| radio.center.as_ref())
            != lease.center.as_ref()
        || i.session
            .radio
            .as_ref()
            .is_none_or(|radio| radio.cycle != lease.cycle)
    {
        crate::daemon_log!(
            "[Radio] refill_discarded refill={} reason=session_or_queue_changed",
            lease.refill_id
        );
        wake_radio(i);
        return Ok(false);
    }
    let current_id = i.session.current_occurrence_id.as_ref().ok_or_else(|| {
        PlaybackError::invalid("INVALID_SESSION", "Radio current occurrence is absent")
    })?;
    let current =
        i.db.playback_occurrence(&i.session.session_id, current_id)
            .map_err(storage)?
            .ok_or_else(|| {
                PlaybackError::invalid("INVALID_SESSION", "Radio current occurrence is absent")
            })?;
    let count =
        i.db.radio_auto_upcoming_count(&i.session.session_id, current.ordinal)
            .map_err(storage)?;
    let Some(capacity) = super::radio::refill_capacity(count as usize) else {
        return Ok(false);
    };
    if candidates.is_empty()
        && failure.as_deref() == Some("radio.exhausted")
        && !more_windows
        && i.db
            .radio_fresh_scan_saw_heard(&i.session.session_id)
            .map_err(storage)?
    {
        let outcome = i.db.playback_outcome(current_id).map_err(storage)?;
        let all_handled = count == 0
            && matches!(
                outcome.as_deref(),
                Some("naturalCompletion" | "explicitSkip")
            );
        let mut next = i.session.clone();
        if let Some(radio) = next.radio.as_mut() {
            if all_handled {
                radio.cycle = radio.cycle.checked_add(1).ok_or_else(|| {
                    PlaybackError::invalid("INVALID_RADIO_STATE", "Radio cycle overflow")
                })?;
                radio.status = super::radio::RadioStatus::Ready;
                radio.reason = Some("radio.newCycle".into());
            } else {
                radio.status = super::radio::RadioStatus::Waiting;
                radio.reason = Some("radio.cyclePending".into());
            }
        }
        if all_handled {
            i.db.renew_radio_cycle(&next, lease.cycle)
                .map_err(storage)?;
        } else {
            i.db.checkpoint_radio_state(&next).map_err(storage)?;
        }
        crate::daemon_log!(
            "[Radio] cycle_result refill={} cycle={:?} status={:?} reason={:?}",
            lease.refill_id,
            next.radio.as_ref().map(|radio| radio.cycle),
            next.radio.as_ref().map(|radio| radio.status),
            next.radio
                .as_ref()
                .and_then(|radio| radio.reason.as_deref())
        );
        i.session = next;
        i.state_sequence = i.state_sequence.saturating_add(1);
        return Ok(false);
    }
    let mut accepted = Vec::new();
    let mut sources = Vec::new();
    let mut recording_keys = std::collections::HashSet::new();
    let target_center = transition
        .as_ref()
        .map(|item| &item.center)
        .or(lease.center.as_ref());
    for candidate in candidates {
        if sources.len() >= capacity.min(lease.capacity) {
            break;
        }
        if !target_center.is_some_and(|center| {
            center.matches(
                &candidate.source.server_id,
                candidate.song.artist_id.as_deref(),
            ) || (candidate.center_origin.as_ref() == Some(center)
                && candidate
                    .song
                    .provider_metadata
                    .recording
                    .as_ref()
                    .and_then(|e| e.key())
                    .is_some())
        }) {
            crate::daemon_log!(
                "[Radio] admission_skipped refill={} server={:?} track={:?} reason=artist_mismatch",
                lease.refill_id,
                candidate.source.server_id,
                candidate.source.track_id
            );
            continue;
        }
        if i.db
            .radio_has_membership(&i.session.session_id, &candidate.source)
            .map_err(storage)?
            || i.db
                .radio_has_occurrence(&i.session.session_id, &candidate.source)
                .map_err(storage)?
            || sources.contains(&candidate.source)
        {
            crate::daemon_log!(
                "[Radio] admission_skipped refill={} server={:?} track={:?} reason=track_already_used",
                lease.refill_id,
                candidate.source.server_id,
                candidate.source.track_id
            );
            continue;
        }
        if let Some(key) = candidate
            .song
            .provider_metadata
            .recording
            .as_ref()
            .and_then(|e| e.key())
        {
            if i.db
                .radio_recording_used(&i.session.session_id, key.as_str())
                .map_err(storage)?
                || !recording_keys.insert(key.as_str().to_owned())
            {
                crate::daemon_log!(
                    "[Radio] admission_skipped refill={} server={:?} track={:?} reason=recording_already_used",
                    lease.refill_id,
                    candidate.source.server_id,
                    candidate.source.track_id
                );
                continue;
            }
        }
        sources.push(candidate.source.clone());
        accepted.push(candidate.clone());
    }
    let mut next = i.session.clone();
    if let Some(radio) = next.radio.as_mut() {
        if !sources.is_empty()
            && let Some(transition) = transition
        {
            radio.center = Some(transition.center.clone());
            radio.reason = Some(transition.reason.clone());
            radio.transition = Some(transition);
        }
        let short_pass = sources.len() < capacity;
        radio.status = if short_pass && !more_windows {
            super::radio::RadioStatus::Waiting
        } else {
            super::radio::RadioStatus::Ready
        };
        if short_pass && !more_windows {
            radio.reason = Some(failure.unwrap_or_else(|| "radio.exhausted".into()));
        } else if sources.is_empty() {
            radio.reason = None;
        }
    }
    if sources.is_empty() {
        i.db.checkpoint_radio_state(&next).map_err(storage)?;
        crate::daemon_log!(
            "[Radio] refill_empty refill={} status={:?} reason={:?} more_windows={}",
            lease.refill_id,
            next.radio.as_ref().map(|radio| radio.status),
            next.radio
                .as_ref()
                .and_then(|radio| radio.reason.as_deref()),
            more_windows
        );
        i.session = next;
        i.state_sequence = i.state_sequence.saturating_add(1);
        return Ok(false);
    }
    if fence_successor_for_edit(i).is_err() {
        crate::daemon_log!(
            "[Radio] refill_discarded refill={} reason=successor_transition_in_progress",
            lease.refill_id
        );
        i.radio_wait_for_transition = true;
        return Ok(false);
    }
    let ordinal =
        i.db.playback_next_ordinal(&i.session.session_id)
            .map_err(storage)?;
    let mut assigned = make_occurrences(&sources, ordinal);
    decorate_availability(&i.db, &mut assigned)?;
    let resume = i.radio_resume_after_refill && i.playback.status == PlaybackStatus::Completed;
    if resume {
        next.current_occurrence_id = assigned.first().map(|item| item.occurrence_id.clone());
        next.position_ms = 0;
        next.state = TransportState::Buffering;
    }
    next.queue_revision = checked_next_revision(next.queue_revision)?;
    i.db.append_radio_occurrences(&next, current_id, &assigned, &accepted)
        .map_err(storage)?;
    for (occurrence, candidate) in assigned.iter().zip(&accepted) {
        crate::daemon_log!(
            "[Radio] track_chosen refill={} session={} cycle={} ordinal={} server={:?} track={:?} title={:?} artist={:?} center={:?} reason={:?}",
            lease.refill_id,
            next.session_id,
            lease.cycle,
            occurrence.ordinal,
            candidate.source.server_id,
            candidate.source.track_id,
            candidate.song.title,
            candidate.song.artist_name,
            next.radio.as_ref().and_then(|radio| radio.center.as_ref()),
            next.radio
                .as_ref()
                .and_then(|radio| radio.reason.as_deref())
        );
    }
    crate::daemon_log!(
        "[Radio] refill_committed refill={} admitted={} queue_revision={} status={:?} reason={:?}",
        lease.refill_id,
        assigned.len(),
        next.queue_revision,
        next.radio.as_ref().map(|radio| radio.status),
        next.radio
            .as_ref()
            .and_then(|radio| radio.reason.as_deref())
    );
    i.session = next;
    i.state_sequence = i.state_sequence.saturating_add(1);
    if resume {
        i.radio_resume_after_refill = false;
        i.control_epoch.fetch_add(1, Ordering::AcqRel);
        generation_serial.fetch_add(1, Ordering::AcqRel);
        i.generation_id = Uuid::new_v4().to_string();
        i.output_gate.store(true, Ordering::Release);
        i.playback = PlaybackState {
            status: PlaybackStatus::Loading,
            ..Default::default()
        };
    } else {
        i.playback.can_go_next = true;
    }
    if i.output_gate.load(Ordering::Acquire) {
        if let Some(outputs) = i.outputs.as_mut() {
            outputs.effect = Some(i.generation_id.clone());
        }
    }
    Ok(true)
}
fn metadata(i: &Inner) -> SessionMetadata {
    SessionMetadata {
        instance_id: i.instance_id.clone(),
        session_id: i.session.session_id.clone(),
        queue_revision: i.session.queue_revision.to_string(),
        state_sequence: i.state_sequence.to_string(),
        generation_id: i.generation_id.clone(),
    }
}
fn noop_apply_result(i: &Inner) -> ApplyResult {
    ApplyResult {
        start_audio: false,
        session_id: i.session.session_id.clone(),
        queue_revision: i.session.queue_revision.to_string(),
        state_sequence: i.state_sequence.to_string(),
        generation_id: i.generation_id.clone(),
        assigned_occurrences: Vec::new(),
        current_metadata: metadata(i),
    }
}
fn with_metadata<T>(result: PResult<T>, i: &Inner) -> PResult<T> {
    result.map_err(|mut error| {
        error.authoritative = Some(Box::new(metadata(i)));
        error
    })
}
fn reject_unstarted(command: OwnerCommand) {
    match command {
        OwnerCommand::SaveSnapshot(_, _guard, _permit, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::ReserveAlbum(_, _, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::CommitAlbum(_, _, _, _, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::ListOutputs(_, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::SelectOutput(_, _guard, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::Apply(_, _guard, _fence, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::Preview(_, _guard, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::RetryRestore(_guard, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::Snapshot(reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::FeedbackTarget(_, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::AcceptFeedback(_, _, _, _guard, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::List(_, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::Control(_, _guard, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::Seek(_, _guard, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::NativeControl(_, _guard, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::ReserveRadio(reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
        OwnerCommand::AdmitRadio(_, _, _, _, _, reply) => {
            let _ = reply.send(Err(owner_stopped()));
        }
    }
}

fn retry_restore_inner(
    inner: &mut Inner,
    generation_serial: &AtomicU64,
) -> PResult<SessionSnapshot> {
    if inner.restoration.status != "error" || inner.dirty {
        return Err(PlaybackError::conflict(
            "PLAYBACK_BUSY",
            "restore retry is unavailable",
        ));
    }
    let next_sequence = inner
        .state_sequence
        .checked_add(1)
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or_else(|| PlaybackError::invalid("INVALID_SESSION", "state sequence overflow"))?;
    let mut loaded = match inner.db.load_playback_session().map_err(storage)? {
        Some(loaded) => loaded,
        None => {
            // load_playback_session rejects orphaned rows; only a fresh empty
            // schema may reach this branch after a transient initialization failure.
            let fresh = fresh_session();
            inner
                .db
                .persist_playback_structure(&fresh, &[])
                .map_err(storage)?;
            fresh
        }
    };
    validate_stored(&inner.db, &loaded)?;
    inner
        .db
        .dismiss_interrupted_audition(&mut loaded)
        .map_err(storage)?;
    if loaded.state != TransportState::Idle {
        loaded.state = TransportState::Paused;
    }
    // Build all fallible response data before accepting the recovered live state.
    let restored_playback_status = if loaded.current_occurrence_id.is_some() {
        PlaybackStatus::Paused
    } else {
        PlaybackStatus::Idle
    };
    let candidate = Inner {
        album: Default::default(),
        retry: None,
        pending_terminal: None,
        output: inner.output.clone(),
        outputs: None,
        output_dedup: HashMap::new(),
        output_dedup_order: VecDeque::new(),
        output_gate: inner.output_gate.clone(),
        control_epoch: inner.control_epoch.clone(),
        db: inner.db.clone(),
        instance_id: inner.instance_id.clone(),
        checkpointed_position_ms: loaded.position_ms,
        playback: PlaybackState {
            status: restored_playback_status,
            ..Default::default()
        },
        sync_protection: inner.sync_protection.clone(),
        session: loaded,
        preview: None,
        reporting_main: None,
        reporting_preview: None,
        reporting_failures: inner.reporting_failures.clone(),
        reporting_status_tx: inner.reporting_status_tx.clone(),
        preview_return_pending: false,
        generation_id: Uuid::new_v4().to_string(),
        state_sequence: next_sequence,
        restoration: Status {
            status: "ok".into(),
            code: None,
        },
        persistence: Status {
            status: "ok".into(),
            code: None,
        },
        dedup: HashMap::new(),
        dedup_order: VecDeque::new(),
        control_dedup: HashMap::new(),
        control_dedup_order: VecDeque::new(),
        seek_dedup: HashMap::new(),
        seek_dedup_order: VecDeque::new(),
        preview_dedup: HashMap::new(),
        preview_dedup_order: VecDeque::new(),
        seek_resume_after_commit: false,
        dirty: false,
        radio_inflight: None,
        radio_wake: inner.radio_wake.clone(),
        radio_resume_after_refill: false,
        radio_wait_for_transition: false,
    };
    let response = snapshot(&candidate)?;
    inner.session = candidate.session;
    inner.checkpointed_position_ms = candidate.checkpointed_position_ms;
    inner.generation_id = candidate.generation_id;
    generation_serial.fetch_add(1, Ordering::AcqRel);
    inner.state_sequence = candidate.state_sequence;
    inner.restoration = candidate.restoration;
    inner.persistence = candidate.persistence;
    Ok(response)
}

fn checkpoint_inner(i: &mut Inner) -> PResult<()> {
    if i.restoration.status == "error" || i.pending_terminal.is_some() || !i.dirty {
        return Ok(());
    }
    if let Some(preview) = i.preview.as_ref() {
        return match i
            .db
            .checkpoint_audition(&preview.persisted(&i.session.session_id))
        {
            Ok(()) => {
                i.dirty = false;
                i.persistence = Status {
                    status: "ok".into(),
                    code: None,
                };
                Ok(())
            }
            Err(_) => {
                mark_persistence_failed(i);
                Err(storage(anyhow::anyhow!("preview checkpoint failed")))
            }
        };
    }
    let seq = i
        .session
        .checkpoint_sequence
        .checked_add(1)
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or_else(|| {
            PlaybackError::invalid("PERSISTENCE_FAILED", "checkpoint sequence overflow")
        })?;
    match i
        .db
        .checkpoint_playback_position(&i.session.session_id, seq, i.session.position_ms)
    {
        Ok(()) => {
            i.session.checkpoint_sequence = seq;
            i.checkpointed_position_ms = i.session.position_ms;
            i.dirty = false;
            i.persistence = Status {
                status: "ok".into(),
                code: None,
            };
            Ok(())
        }
        Err(_) => {
            i.persistence = Status {
                status: "error".into(),
                code: Some("PERSISTENCE_FAILED".into()),
            };
            Err(storage(anyhow::anyhow!("checkpoint failed")))
        }
    }
}

fn mark_persistence_failed(i: &mut Inner) {
    i.persistence = Status {
        status: "error".into(),
        code: Some("PERSISTENCE_FAILED".into()),
    };
}

fn mark_preview_terminal_persistence_failed(i: &mut Inner) {
    i.output_gate.store(false, Ordering::Release);
    if let Some(preview) = i.preview.as_mut() {
        preview.state = TransportState::Paused;
    }
    i.playback.status = PlaybackStatus::Error;
    i.playback.error = Some(PlaybackFailure {
        code: "PERSISTENCE_FAILED".into(),
        retryable: true,
    });
    i.dirty = true;
    i.state_sequence = i.state_sequence.saturating_add(1);
    mark_persistence_failed(i);
}

fn fresh_session() -> PersistedSession {
    PersistedSession {
        session_id: Uuid::new_v4().to_string(),
        queue_revision: 0,
        checkpoint_sequence: 0,
        state: TransportState::Idle,
        current_occurrence_id: None,
        position_ms: 0,
        queue_kind: QueueKind::Manual,
        radio: None,
        current_gain_bits: 1.0f32.to_bits(),
        current_qualified_suffix: None,
        album_context: None,
    }
}
fn require_schema(v: u32) -> PResult<()> {
    if v == SCHEMA_VERSION {
        Ok(())
    } else {
        Err(PlaybackError::invalid(
            "UNSUPPORTED_PLAYBACK_VERSION",
            "unsupported playback schema version",
        ))
    }
}
fn parse_revision(v: &str) -> PResult<u64> {
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) || (v.len() > 1 && v.starts_with('0'))
    {
        return Err(PlaybackError::invalid(
            "INVALID_SESSION",
            "revision is not canonical",
        ));
    }
    v.parse::<u64>()
        .ok()
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or_else(|| PlaybackError::invalid("INVALID_SESSION", "revision is invalid"))
}
fn storage(_: anyhow::Error) -> PlaybackError {
    PlaybackError::invalid("PERSISTENCE_FAILED", "playback storage operation failed")
}
fn validate_stored(db: &Database, s: &PersistedSession) -> PResult<()> {
    db.validate_playback_session(s)
        .map_err(|_| PlaybackError::invalid("INVALID_SESSION", "stored session invariants failed"))
}
fn apply_inner(
    i: &mut Inner,
    p: &ApplySessionParams,
    generation_serial: &AtomicU64,
) -> PResult<ApplyResult> {
    apply_inner_with_album_context(i, p, generation_serial, None, None)
}

fn apply_inner_with_album_context(
    i: &mut Inner,
    p: &ApplySessionParams,
    generation_serial: &AtomicU64,
    album_context: Option<super::model::FrozenAlbumContext>,
    album_start: Option<(usize, u64)>,
) -> PResult<ApplyResult> {
    require_schema(p.schema_version)?;
    if Uuid::parse_str(&p.command_id).is_err() {
        return Err(PlaybackError::invalid(
            "INVALID_SESSION",
            "commandId must be a UUID",
        ));
    }
    if p.instance_id != i.instance_id {
        return Err(PlaybackError::conflict(
            "INSTANCE_MISMATCH",
            "daemon instance changed",
        ));
    }
    if p.session_id != i.session.session_id {
        return Err(PlaybackError::conflict(
            "SESSION_MISMATCH",
            "session identity is stale",
        ));
    }
    if parse_revision(&p.expected_queue_revision)? != i.session.queue_revision {
        return Err(PlaybackError::conflict(
            "QUEUE_REVISION_CONFLICT",
            "queue revision is stale",
        ));
    }
    if let SessionOperation::PlayPlaylist {
        expected_generation_id,
        ..
    } = &p.operation
    {
        if expected_generation_id != &i.generation_id {
            return Err(PlaybackError::conflict(
                "GENERATION_CONFLICT",
                "playlist admission is stale",
            ));
        }
    }
    if i.restoration.status == "error" {
        return Err(PlaybackError::conflict(
            "RESTORE_FAILED",
            "stored playback state must be recovered first",
        ));
    }
    if i.preview.is_some() && matches!(p.operation, SessionOperation::SelectCurrent { .. }) {
        return Err(PlaybackError::conflict(
            "PREVIEW_ACTIVE",
            "the main current cannot be replaced while preview is active",
        ));
    }
    if i.pending_terminal.is_some()
        && matches!(
            p.operation,
            SessionOperation::AppendQueue { .. }
                | SessionOperation::RemoveUpcoming { .. }
                | SessionOperation::MoveUpcoming { .. }
        )
    {
        return Err(PlaybackError::conflict(
            "PERSISTENCE_FAILED",
            "retry or replace the pending storage transition before appending",
        ));
    }
    let is_queue_edit = matches!(
        p.operation,
        SessionOperation::AppendQueue { .. }
            | SessionOperation::RemoveUpcoming { .. }
            | SessionOperation::MoveUpcoming { .. }
    );
    if is_queue_edit && i.preview.is_none() {
        reconcile_presented_handoff(i, generation_serial)?;
    }
    let mut next_session = i.session.clone();
    if is_queue_edit {
        if let Some(radio) = next_session
            .radio
            .as_mut()
            .filter(|radio| radio.status == super::radio::RadioStatus::Waiting)
        {
            radio.status = super::radio::RadioStatus::Ready;
            radio.reason = None;
        }
    }
    let superseded_audition = i
        .preview
        .as_ref()
        .map(|preview| preview.persisted(&i.session.session_id));
    let mut assigned = Vec::new();
    let next_sequence = i
        .state_sequence
        .checked_add(1)
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or_else(|| PlaybackError::invalid("INVALID_SESSION", "state sequence overflow"))?;
    match &p.operation {
        SessionOperation::ReplaceQueue { sources }
        | SessionOperation::PlayAlbum { sources }
        | SessionOperation::PlayPlaylist { sources, .. } => {
            if matches!(p.operation, SessionOperation::PlayAlbum { .. }) {
                validate_album_sources(sources)?;
            } else if matches!(p.operation, SessionOperation::PlayPlaylist { .. }) {
                validate_ordered_sources(sources, "PLAYLIST_INVALID")?;
            } else {
                validate_sources(sources)?;
            }
            assigned = make_occurrences(sources, 0);
            next_session.album_context =
                if matches!(p.operation, SessionOperation::PlayAlbum { .. }) {
                    album_context
                } else {
                    None
                };
            next_session.queue_kind = if matches!(p.operation, SessionOperation::PlayAlbum { .. }) {
                QueueKind::Album
            } else {
                QueueKind::Manual
            };
            next_session.radio = None;
            decorate_availability(&i.db, &mut assigned)?;
            let (start_index, start_position_ms) =
                if matches!(p.operation, SessionOperation::PlayAlbum { .. }) {
                    album_start.unwrap_or((0, 0))
                } else {
                    (0, 0)
                };
            if start_index >= assigned.len() && !assigned.is_empty() {
                return Err(PlaybackError::invalid(
                    "ALBUM_INVALID",
                    "album start is invalid",
                ));
            }
            let start = assigned.get(start_index);
            next_session.current_occurrence_id = start.map(|o| o.occurrence_id.clone());
            set_current_policy(&i.db, &mut next_session, start);
            next_session.position_ms = start_position_ms;
            next_session.queue_revision = next_session
                .queue_revision
                .checked_add(1)
                .filter(|n| *n <= i64::MAX as u64)
                .ok_or_else(|| {
                    PlaybackError::invalid("INVALID_SESSION", "queue revision overflow")
                })?;
            next_session.state = if assigned.is_empty() {
                TransportState::Idle
            } else if matches!(
                p.operation,
                SessionOperation::PlayAlbum { .. } | SessionOperation::PlayPlaylist { .. }
            ) {
                TransportState::Buffering
            } else {
                TransportState::Paused
            };
            if let Some(audition) = superseded_audition.as_ref() {
                i.db.persist_playback_structure_superseding_audition(
                    &next_session,
                    &assigned,
                    audition,
                    None,
                )
                .map_err(storage)?;
            } else {
                i.db.persist_playback_structure(&next_session, &assigned)
                    .map_err(storage)?;
            }
        }
        SessionOperation::AppendQueue { sources } => {
            validate_sources(sources)?;
            if sources.is_empty() {
                return Ok(noop_apply_result(i));
            }
            if next_session.queue_kind != QueueKind::Radio {
                next_session.queue_kind = QueueKind::Manual;
            }
            if let Some(current_id) = next_session.current_occurrence_id.as_deref() {
                let current = i
                    .db
                    .playback_occurrence(&i.session.session_id, current_id)
                    .map_err(storage)?
                    .ok_or_else(|| {
                        PlaybackError::conflict("QUEUE_CONFLICT", "current occurrence is absent")
                    })?;
                let lower = current.ordinal.checked_sub(1);
                let active =
                    i.db.playback_range_count(&i.session.session_id, lower, None)
                        .map_err(storage)?;
                if active.saturating_add(sources.len() as u64)
                    > MAX_MANUAL_ACTIVE_OCCURRENCES as u64
                {
                    return Err(PlaybackError::invalid(
                        "QUEUE_LIMIT_EXCEEDED",
                        "manual queue capacity would be exceeded",
                    ));
                }
            } else if sources.len() > MAX_MANUAL_ACTIVE_OCCURRENCES {
                return Err(PlaybackError::invalid(
                    "QUEUE_LIMIT_EXCEEDED",
                    "manual queue capacity would be exceeded",
                ));
            }
            let next_ordinal =
                i.db.playback_next_ordinal(&i.session.session_id)
                    .map_err(storage)?;
            if next_ordinal
                .checked_add(sources.len() as u64)
                .is_none_or(|n| n > i64::MAX as u64)
            {
                return Err(PlaybackError::invalid(
                    "INVALID_SESSION",
                    "ordinal overflow",
                ));
            }
            assigned = make_occurrences(sources, next_ordinal);
            decorate_availability(&i.db, &mut assigned)?;
            let was_empty = next_session.current_occurrence_id.is_none();
            if was_empty {
                next_session.current_occurrence_id =
                    assigned.first().map(|o| o.occurrence_id.clone());
                next_session.position_ms = 0;
                set_current_policy(&i.db, &mut next_session, assigned.first());
            }
            next_session.queue_revision = next_session
                .queue_revision
                .checked_add(1)
                .filter(|n| *n <= i64::MAX as u64)
                .ok_or_else(|| {
                    PlaybackError::invalid("INVALID_SESSION", "queue revision overflow")
                })?;
            if was_empty {
                next_session.state = if next_session.current_occurrence_id.is_none() {
                    TransportState::Idle
                } else {
                    TransportState::Paused
                };
            }
            let preview_needs_baseline = i
                .preview
                .as_ref()
                .is_some_and(|preview| preview.saved_main_occurrence_id.is_none());
            if preview_needs_baseline {
                fence_successor_for_edit(i)?;
                i.db.append_playback_occurrences_with_audition_baseline(&next_session, &assigned)
                    .map_err(storage)?;
                if let Some(preview) = i.preview.as_mut() {
                    preview.saved_main_occurrence_id = next_session.current_occurrence_id.clone();
                    preview.saved_main_position_ms = 0;
                    preview.saved_main_intent = TransportState::Paused;
                }
            } else {
                fence_successor_for_edit(i)?;
                i.db.append_playback_occurrences(&next_session, &assigned)
                    .map_err(storage)?;
            }
        }
        SessionOperation::RemoveUpcoming { occurrence_ids } => {
            if occurrence_ids.is_empty() || occurrence_ids.len() > MAX_REMOVE_BATCH {
                return Err(PlaybackError::invalid(
                    "INVALID_SESSION",
                    "remove requires between 1 and 200 occurrence IDs",
                ));
            }
            let unique: std::collections::HashSet<_> = occurrence_ids.iter().collect();
            if unique.len() != occurrence_ids.len()
                || occurrence_ids.iter().any(|id| Uuid::parse_str(id).is_err())
            {
                return Err(PlaybackError::invalid(
                    "INVALID_SESSION",
                    "remove occurrence IDs must be distinct UUIDs",
                ));
            }
            let current = canonical_main_current(i)?;
            if next_session.queue_kind != QueueKind::Radio {
                next_session.queue_kind = QueueKind::Manual;
            }
            next_session.queue_revision = checked_next_revision(next_session.queue_revision)?;
            fence_successor_for_edit(i)?;
            i.db.remove_playback_upcoming(&next_session, current.ordinal, occurrence_ids)
                .map_err(|error| {
                    if error.to_string().contains("no longer upcoming") {
                        PlaybackError::conflict(
                            "OCCURRENCE_NOT_UPCOMING",
                            "an occurrence is no longer upcoming",
                        )
                    } else {
                        storage(error)
                    }
                })?;
        }
        SessionOperation::MoveUpcoming {
            occurrence_id,
            before_occurrence_id,
        } => {
            if Uuid::parse_str(occurrence_id).is_err()
                || before_occurrence_id
                    .as_ref()
                    .is_some_and(|id| Uuid::parse_str(id).is_err())
            {
                return Err(PlaybackError::invalid(
                    "INVALID_SESSION",
                    "move occurrence IDs must be UUIDs",
                ));
            }
            let current = canonical_main_current(i)?;
            let moved =
                i.db.playback_occurrence(&i.session.session_id, occurrence_id)
                    .map_err(storage)?;
            let Some(moved) = moved.filter(|row| row.ordinal > current.ordinal) else {
                return Err(PlaybackError::conflict(
                    "OCCURRENCE_NOT_UPCOMING",
                    "the moved occurrence is no longer upcoming",
                ));
            };
            if before_occurrence_id.as_deref() == Some(occurrence_id.as_str()) {
                return Ok(noop_apply_result(i));
            }
            let successor =
                i.db.playback_successor(&i.session.session_id, moved.ordinal)
                    .map_err(storage)?;
            let already_noop =
                before_occurrence_id
                    .as_deref()
                    .map_or(successor.is_none(), |anchor| {
                        successor
                            .as_ref()
                            .is_some_and(|row| row.occurrence_id == anchor)
                    });
            if already_noop {
                return Ok(noop_apply_result(i));
            }
            if next_session.queue_kind != QueueKind::Radio {
                next_session.queue_kind = QueueKind::Manual;
            }
            next_session.queue_revision = checked_next_revision(next_session.queue_revision)?;
            fence_successor_for_edit(i)?;
            i.db.move_playback_upcoming(
                &next_session,
                current.ordinal,
                occurrence_id,
                before_occurrence_id.as_deref(),
            )
            .map_err(|error| {
                if matches!(
                    error.to_string().as_str(),
                    "moved occurrence is no longer upcoming" | "Query returned no rows"
                ) {
                    PlaybackError::conflict(
                        "OCCURRENCE_NOT_UPCOMING",
                        "the moved occurrence or anchor is no longer upcoming",
                    )
                } else {
                    storage(error)
                }
            })?;
        }
        SessionOperation::SelectCurrent { occurrence_id } => {
            next_session.current_occurrence_id = Some(occurrence_id.clone());
            let selected =
                i.db.playback_occurrence(&i.session.session_id, occurrence_id)
                    .map_err(storage)?
                    .ok_or_else(|| {
                        PlaybackError::invalid("INVALID_SESSION", "selected occurrence is absent")
                    })?;
            set_current_policy(&i.db, &mut next_session, Some(&selected));
            next_session.position_ms = 0;
            next_session.state = TransportState::Paused;
            i.db.select_playback_current(&next_session).map_err(|_| {
                PlaybackError::invalid("INVALID_SESSION", "selected occurrence is absent")
            })?;
        }
        SessionOperation::Clear => {
            next_session.album_context = None;
            next_session.queue_kind = QueueKind::Manual;
            next_session.radio = None;
            next_session.current_occurrence_id = None;
            next_session.position_ms = 0;
            next_session.current_gain_bits = 1.0f32.to_bits();
            next_session.current_qualified_suffix = None;
            next_session.queue_revision = next_session
                .queue_revision
                .checked_add(1)
                .filter(|n| *n <= i64::MAX as u64)
                .ok_or_else(|| {
                    PlaybackError::invalid("INVALID_SESSION", "queue revision overflow")
                })?;
            next_session.state = TransportState::Idle;
            if let Some(audition) = superseded_audition.as_ref() {
                i.db.persist_playback_structure_superseding_audition(
                    &next_session,
                    &[],
                    audition,
                    None,
                )
                .map_err(storage)?;
            } else {
                i.db.clear_playback_session(&next_session)
                    .map_err(storage)?;
            }
        }
        SessionOperation::PlayTrack { source } | SessionOperation::StartRadio { source, .. } => {
            if let SessionOperation::StartRadio {
                center: Some(center),
                ..
            } = &p.operation
            {
                if center.server_id != source.server_id
                    || center.artist_id.is_empty()
                    || center.artist_id.len() > MAX_ID_BYTES
                {
                    return Err(PlaybackError::invalid(
                        "INVALID_RADIO_ARTIST",
                        "Radio requires a stable source-qualified artist",
                    ));
                }
            }
            next_session.album_context = None;
            next_session.queue_kind = if matches!(p.operation, SessionOperation::StartRadio { .. })
            {
                QueueKind::Radio
            } else {
                QueueKind::Manual
            };
            next_session.radio = match &p.operation {
                SessionOperation::StartRadio {
                    center, settings, ..
                } => Some(super::radio::RadioState {
                    logical_id: Uuid::new_v4().to_string(),
                    center: center.clone(),
                    status: if settings.is_some() {
                        super::radio::RadioStatus::Filling
                    } else {
                        super::radio::RadioStatus::Waiting
                    },
                    reason: settings
                        .is_none()
                        .then(|| "radio.snapshotUnavailable".into()),
                    original_settings: settings.clone(),
                    cycle: 1,
                    transition: None,
                }),
                _ => None,
            };
            source
                .validate()
                .map_err(|m| PlaybackError::invalid("INVALID_SESSION", m))?;
            assigned = make_occurrences(std::slice::from_ref(source), 0);
            decorate_availability(&i.db, &mut assigned)?;
            next_session.current_occurrence_id = Some(assigned[0].occurrence_id.clone());
            next_session.position_ms = 0;
            next_session.current_gain_bits = 1.0f32.to_bits();
            next_session.current_qualified_suffix = None;
            next_session.queue_revision = next_session
                .queue_revision
                .checked_add(1)
                .filter(|n| *n <= i64::MAX as u64)
                .ok_or_else(|| {
                    PlaybackError::invalid("INVALID_SESSION", "queue revision overflow")
                })?;
            next_session.state = TransportState::Buffering;
            let recording = match &p.operation {
                SessionOperation::StartRadio { recording, .. } => recording.as_ref(),
                _ => None,
            };
            if let Some(audition) = superseded_audition.as_ref() {
                i.db.persist_playback_structure_superseding_audition(
                    &next_session,
                    &assigned,
                    audition,
                    recording,
                )
                .map_err(storage)?;
            } else if let Some(evidence) = recording {
                i.db.persist_radio_start_structure(&next_session, &assigned, evidence)
                    .map_err(storage)?;
            } else {
                i.db.persist_playback_structure(&next_session, &assigned)
                    .map_err(storage)?;
            }
        }
    }
    let preserve_generation = matches!(
        p.operation,
        SessionOperation::AppendQueue { .. }
            | SessionOperation::RemoveUpcoming { .. }
            | SessionOperation::MoveUpcoming { .. }
    ) && (i.preview.is_some()
        || i.session.current_occurrence_id == next_session.current_occurrence_id);
    if !preserve_generation {
        i.radio_inflight = None;
        i.radio_resume_after_refill = false;
        i.radio_wait_for_transition = false;
        i.preview = None;
        i.preview_return_pending = false;
        i.pending_terminal = None;
        i.control_epoch.fetch_add(1, Ordering::AcqRel);
        generation_serial.fetch_add(1, Ordering::AcqRel);
        super::audio::global().control(ControlAction::Stop);
        i.generation_id = Uuid::new_v4().to_string();
    }
    i.session = next_session;
    if i.preview.is_none() {
        i.output_gate.store(
            matches!(
                i.session.state,
                TransportState::Playing | TransportState::Buffering
            ),
            Ordering::Release,
        );
    }
    i.state_sequence = next_sequence;
    i.dirty = false;
    i.checkpointed_position_ms = i.session.position_ms;
    i.persistence = Status {
        status: "ok".into(),
        code: None,
    };
    i.playback = match &p.operation {
        SessionOperation::PlayTrack { .. }
        | SessionOperation::StartRadio { .. }
        | SessionOperation::PlayAlbum { .. }
        | SessionOperation::PlayPlaylist { .. } => PlaybackState {
            status: PlaybackStatus::Loading,
            ..Default::default()
        },
        SessionOperation::Clear => PlaybackState::default(),
        SessionOperation::AppendQueue { .. }
        | SessionOperation::RemoveUpcoming { .. }
        | SessionOperation::MoveUpcoming { .. } => {
            let mut playback = i.playback.clone();
            if i.preview.is_none() {
                playback.can_go_next = i
                    .session
                    .current_occurrence_id
                    .as_deref()
                    .and_then(|id| {
                        i.db.playback_occurrence(&i.session.session_id, id)
                            .ok()
                            .flatten()
                    })
                    .and_then(|current| {
                        i.db.playback_successor(&i.session.session_id, current.ordinal)
                            .ok()
                            .flatten()
                    })
                    .is_some();
            }
            playback
        }
        _ => PlaybackState {
            status: PlaybackStatus::Paused,
            ..Default::default()
        },
    };
    if matches!(
        p.operation,
        SessionOperation::PlayTrack { .. }
            | SessionOperation::StartRadio { .. }
            | SessionOperation::PlayAlbum { .. }
            | SessionOperation::PlayPlaylist { .. }
    ) && i.outputs.is_some()
        && let Err(code) = output_policy(i)
    {
        i.output_gate.store(false, Ordering::Release);
        i.session.state = TransportState::Paused;
        i.playback.status = PlaybackStatus::Paused;
        i.output.error = Some(PlaybackFailure {
            code: code.into(),
            retryable: true,
        });
    }
    if let SessionOperation::StartRadio { source, .. } = &p.operation {
        crate::daemon_log!(
            "[Radio] start_committed session={} server={:?} track={:?} center={:?} queue_revision={}",
            i.session.session_id,
            source.server_id,
            source.track_id,
            i.session
                .radio
                .as_ref()
                .and_then(|radio| radio.center.as_ref()),
            i.session.queue_revision
        );
    }
    Ok(ApplyResult {
        start_audio: matches!(
            p.operation,
            SessionOperation::PlayTrack { .. }
                | SessionOperation::StartRadio { .. }
                | SessionOperation::PlayAlbum { .. }
                | SessionOperation::PlayPlaylist { .. }
        ) && (i.outputs.is_none() || output_policy(i).is_ok()),
        current_metadata: metadata(i),
        session_id: i.session.session_id.clone(),
        queue_revision: i.session.queue_revision.to_string(),
        state_sequence: i.state_sequence.to_string(),
        generation_id: i.generation_id.clone(),
        assigned_occurrences: assigned,
    })
}

fn preview_inner(
    i: &mut Inner,
    p: &PreviewTrackParams,
    generation_serial: &AtomicU64,
) -> PResult<SessionSnapshot> {
    require_schema(p.schema_version)?;
    if Uuid::parse_str(&p.command_id).is_err() {
        return Err(PlaybackError::invalid(
            "INVALID_SESSION",
            "commandId must be a UUID",
        ));
    }
    p.source
        .validate()
        .map_err(|message| PlaybackError::invalid("INVALID_SESSION", message))?;
    if p.instance_id != i.instance_id || p.session_id != i.session.session_id {
        return Err(PlaybackError::conflict(
            "SESSION_MISMATCH",
            "session identity is stale",
        ));
    }
    if parse_revision(&p.expected_queue_revision)? != i.session.queue_revision {
        return Err(PlaybackError::conflict(
            "QUEUE_REVISION_CONFLICT",
            "queue revision is stale",
        ));
    }
    if p.expected_generation_id != i.generation_id {
        return Err(PlaybackError::conflict(
            "GENERATION_CONFLICT",
            "playback generation is stale",
        ));
    }
    if i.restoration.status == "error" {
        return Err(PlaybackError::conflict(
            "RESTORE_FAILED",
            "stored playback state must be recovered first",
        ));
    }

    let source_availability = availability(&i.db, &p.source.server_id)?;
    let inherited_main = i.preview.as_ref().map(|active| {
        (
            active.saved_main_occurrence_id.clone(),
            active.saved_main_position_ms,
            active.saved_main_intent,
            active.resume_inhibited,
        )
    });
    let main_intent_before_preview = i.session.state;

    // Establish an exact, paused cancellation boundary before touching durable
    // audition state. A failed admission remains coherently paused and retryable.
    super::audio::global().control(ControlAction::Pause);
    if i.preview.is_none() {
        reconcile_presented_handoff(i, generation_serial)?;
        if let Some(position) = super::audio::global().captured_position(&i.generation_id) {
            i.session.position_ms = position;
        }
        i.session.state = if i.session.current_occurrence_id.is_some() {
            TransportState::Paused
        } else {
            TransportState::Idle
        };
    } else if let Some(position) = super::audio::global().captured_position(&i.generation_id)
        && let Some(active) = i.preview.as_mut()
    {
        active.position_ms = position;
        active.state = TransportState::Paused;
    } else if let Some(active) = i.preview.as_mut() {
        active.state = TransportState::Paused;
    }
    i.output_gate.store(false, Ordering::Release);
    i.playback.status = PlaybackStatus::Paused;
    i.dirty = true;

    let (saved_main_occurrence_id, saved_main_position_ms, saved_main_intent, resume_inhibited) =
        inherited_main.unwrap_or_else(|| {
            (
                i.session.current_occurrence_id.clone(),
                i.session.position_ms,
                main_intent_before_preview,
                false,
            )
        });

    let next_preview = ActivePreview {
        occurrence: Occurrence {
            occurrence_id: Uuid::new_v4().to_string(),
            ordinal: 0,
            source: p.source.clone(),
            availability: source_availability,
        },
        position_ms: 0,
        state: TransportState::Buffering,
        saved_main_occurrence_id,
        saved_main_position_ms,
        saved_main_intent,
        resume_inhibited,
        contiguous_heard_ms: 0,
        coverage_unknown: false,
        seek_discontinuous: false,
    };
    let persisted = next_preview.persisted(&i.session.session_id);
    let persisted_result = if let Some(previous) = i.preview.as_ref() {
        i.db.replace_audition(
            &i.session,
            &previous.persisted(&i.session.session_id),
            &persisted,
        )
        .map_err(storage)
    } else {
        i.db.persist_audition_admission(&i.session, &persisted)
            .map_err(storage)
    };
    if let Err(error) = persisted_result {
        i.playback.status = PlaybackStatus::Error;
        i.playback.error = Some(PlaybackFailure {
            code: "PERSISTENCE_FAILED".into(),
            retryable: true,
        });
        mark_persistence_failed(i);
        return Err(error);
    }

    i.pending_terminal = None;
    album_admission::cancel_pending(i);
    i.radio_inflight = None;
    i.radio_resume_after_refill = false;
    i.radio_wait_for_transition = false;
    i.control_epoch.fetch_add(1, Ordering::AcqRel);
    generation_serial.fetch_add(1, Ordering::AcqRel);
    super::audio::global().control(ControlAction::Stop);
    i.generation_id = Uuid::new_v4().to_string();
    i.preview_return_pending = false;
    i.preview = Some(next_preview);
    i.dirty = false;
    i.persistence = Status {
        status: "ok".into(),
        code: None,
    };
    i.output_gate.store(true, Ordering::Release);
    i.playback = PlaybackState {
        status: PlaybackStatus::Loading,
        ..Default::default()
    };
    i.state_sequence = i.state_sequence.saturating_add(1);
    let mut response = snapshot(i)?;
    response.resume_audio = true;
    response.resume_epoch = i.control_epoch.load(Ordering::Acquire);
    Ok(response)
}

fn finish_preview(
    i: &mut Inner,
    resume_saved_intent: bool,
    disposition: &str,
    generation_serial: &AtomicU64,
) -> PResult<SessionSnapshot> {
    if i.preview.is_none() {
        return Err(PlaybackError::invalid(
            "RETURN_UNAVAILABLE",
            "there is no active preview",
        ));
    }
    let was_audible = i
        .preview
        .as_ref()
        .is_some_and(|preview| preview.state == TransportState::Playing);
    super::audio::global().control(ControlAction::Pause);
    if disposition != "naturalCompletion"
        && let Some(position) = super::audio::global().captured_position(&i.generation_id)
        && let Some(active) = i.preview.as_mut()
    {
        active.position_ms = position;
    }
    if let Some(active) = i.preview.as_mut() {
        active.state = TransportState::Paused;
    }
    i.output_gate.store(false, Ordering::Release);
    let preview = i.preview.clone().ok_or_else(|| {
        PlaybackError::invalid("RETURN_UNAVAILABLE", "there is no active preview")
    })?;
    let mut next_session = i.session.clone();
    next_session.current_occurrence_id = preview.saved_main_occurrence_id.clone();
    next_session.position_ms = preview.saved_main_position_ms;
    let should_resume = resume_saved_intent
        && !preview.resume_inhibited
        && matches!(
            preview.saved_main_intent,
            TransportState::Playing | TransportState::Buffering
        )
        && next_session.current_occurrence_id.is_some();
    next_session.state = if should_resume {
        TransportState::Buffering
    } else if next_session.current_occurrence_id.is_some() {
        TransportState::Paused
    } else {
        TransportState::Idle
    };
    let recorded_failure = (i.playback.status == PlaybackStatus::Error)
        .then(|| {
            i.playback
                .error
                .as_ref()
                .map(|failure| failure.code.as_str())
        })
        .flatten();
    let terminal_disposition = if recorded_failure.is_some() {
        "technicalFailure"
    } else {
        disposition
    };
    if i.db
        .finish_audition(
            &next_session,
            &preview.persisted(&i.session.session_id),
            terminal_disposition,
            recorded_failure,
            i.playback.duration_ms,
        )
        .is_err()
    {
        mark_preview_terminal_persistence_failed(i);
        return Err(storage(anyhow::anyhow!(
            "preview terminal persistence failed"
        )));
    }
    if let Some(mut evidence) = i.reporting_preview.take() {
        evidence.sample(&i.generation_id, preview.position_ms, was_audible);
        evidence.freeze(
            i.playback.duration_ms,
            live_terminal_reason(terminal_disposition),
        );
        // Reporting storage failure cannot interrupt the audio return path.
        record_or_note_live_report(i, &evidence);
    }
    i.preview = None;
    i.preview_return_pending = should_resume;
    i.session = next_session;
    i.control_epoch.fetch_add(1, Ordering::AcqRel);
    generation_serial.fetch_add(1, Ordering::AcqRel);
    super::audio::global().control(ControlAction::Stop);
    i.generation_id = Uuid::new_v4().to_string();
    i.output_gate.store(should_resume, Ordering::Release);
    i.playback = if should_resume {
        PlaybackState {
            status: PlaybackStatus::Loading,
            ..Default::default()
        }
    } else if i.session.current_occurrence_id.is_some() {
        PlaybackState {
            status: PlaybackStatus::Paused,
            ..Default::default()
        }
    } else {
        PlaybackState::default()
    };
    i.state_sequence = i.state_sequence.saturating_add(1);
    i.dirty = false;
    i.checkpointed_position_ms = i.session.position_ms;
    let mut response = snapshot(i)?;
    response.resume_audio = should_resume;
    response.resume_epoch = i.control_epoch.load(Ordering::Acquire);
    Ok(response)
}
fn validate_sources(s: &[TrackSource]) -> PResult<()> {
    if s.len() > MAX_INSERT_BATCH {
        return Err(PlaybackError::invalid(
            "INVALID_SESSION",
            "insert batch exceeds 200 sources",
        ));
    }
    for v in s {
        v.validate()
            .map_err(|m| PlaybackError::invalid("INVALID_SESSION", m))?;
    }
    Ok(())
}
fn validate_album_sources(s: &[TrackSource]) -> PResult<()> {
    validate_ordered_sources(s, "ALBUM_INVALID")
}
fn validate_ordered_sources(s: &[TrackSource], code: &'static str) -> PResult<()> {
    if s.is_empty() || s.len() > super::album::MAX_ALBUM_OCCURRENCES {
        return Err(PlaybackError::invalid(
            code,
            "ordered source count is invalid",
        ));
    }
    for source in s {
        source
            .validate()
            .map_err(|message| PlaybackError::invalid(code, message))?;
    }
    Ok(())
}
fn make_occurrences(s: &[TrackSource], start: u64) -> Vec<Occurrence> {
    s.iter()
        .enumerate()
        .map(|(n, source)| Occurrence {
            occurrence_id: Uuid::new_v4().to_string(),
            ordinal: start + n as u64,
            source: source.clone(),
            availability: SourceAvailability::Unknown,
        })
        .collect()
}
fn canonical_main_current(i: &Inner) -> PResult<Occurrence> {
    let occurrence_id =
        i.session.current_occurrence_id.as_deref().ok_or_else(|| {
            PlaybackError::conflict("OCCURRENCE_NOT_UPCOMING", "main queue is empty")
        })?;
    i.db.playback_occurrence(&i.session.session_id, occurrence_id)
        .map_err(storage)?
        .ok_or_else(|| PlaybackError::conflict("QUEUE_CONFLICT", "main current is absent"))
}
fn checked_next_revision(revision: u64) -> PResult<u64> {
    revision
        .checked_add(1)
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or_else(|| PlaybackError::invalid("INVALID_SESSION", "queue revision overflow"))
}
fn fence_successor_for_edit(i: &Inner) -> PResult<()> {
    if i.preview.is_none() && super::audio::global().revoke_successor(&i.generation_id) {
        return Err(PlaybackError::conflict(
            "PLAYBACK_BUSY",
            "the prepared boundary is already submitted; retry after playback advances",
        ));
    }
    Ok(())
}
fn set_current_policy(db: &Database, session: &mut PersistedSession, current: Option<&Occurrence>) {
    let policy = if session.queue_kind == QueueKind::Album {
        current.and_then(|occurrence| {
            session.album_context.as_ref().map(|context| {
                (
                    context.scalar_for(occurrence).to_bits(),
                    context.suffix_for(occurrence),
                )
            })
        })
    } else if session.queue_kind == QueueKind::Radio {
        current.and_then(|occurrence| {
            db.radio_track_policy(&session.session_id, occurrence)
                .ok()
                .flatten()
                .map(|frozen| (frozen.policy.scalar_bits, frozen.qualified_suffix))
        })
    } else {
        None
    };
    let (gain_bits, suffix) = policy.unwrap_or((1.0f32.to_bits(), None));
    session.current_gain_bits = gain_bits;
    session.current_qualified_suffix = suffix;
}
fn snapshot(i: &Inner) -> PResult<SessionSnapshot> {
    let failed = i.restoration.status == "error";
    let mut rows = if failed {
        Vec::new()
    } else {
        i.db.playback_page(&i.session.session_id, None, DEFAULT_PAGE_SIZE + 1)
            .map_err(storage)?
    };
    let next = if rows.len() > DEFAULT_PAGE_SIZE {
        rows.truncate(DEFAULT_PAGE_SIZE);
        rows.last().map(|o| encode_cursor(&i.session, o.ordinal))
    } else {
        None
    };
    decorate_availability(&i.db, &mut rows)?;
    let mut main_current = if let Some(id) = &i.session.current_occurrence_id {
        i.db.playback_occurrence(&i.session.session_id, id)
            .map_err(storage)?
    } else {
        None
    };
    if let Some(current) = main_current.as_mut() {
        current.availability = availability(&i.db, &current.source.server_id)?;
    }
    let current = i
        .preview
        .as_ref()
        .map(|preview| preview.occurrence.clone())
        .or_else(|| main_current.clone());
    let continuity_status = main_current.as_ref().and_then(|occurrence| {
        if !occurrence.source.track_id.starts_with("abs-track-") {
            return None;
        }
        match i
            .db
            .load_book_continuity(&i.session.session_id, &occurrence.occurrence_id)
        {
            Ok(Some(record)) if record.mapping_valid => {
                i.db.book_report_state(&record)
                    .ok()
                    .and_then(|(_, failed)| failed.then(|| "refresh".into()))
            }
            Ok(Some(_)) => Some("relink".into()),
            _ => Some("refresh".into()),
        }
    });
    Ok(SessionSnapshot {
        resume_audio: false,
        resume_epoch: i.control_epoch.load(Ordering::Acquire),
        seek_audio: false,
        seek_epoch: i.control_epoch.load(Ordering::Acquire),
        back_audio: false,
        back_epoch: i.control_epoch.load(Ordering::Acquire),
        back_audible: false,
        qualified_suffix: i
            .preview
            .is_none()
            .then(|| i.session.current_qualified_suffix.clone())
            .flatten(),
        gain_bits: i
            .preview
            .as_ref()
            .map_or(i.session.current_gain_bits, |_| 1.0f32.to_bits()),
        schema_version: SCHEMA_VERSION,
        instance_id: i.instance_id.clone(),
        session_id: i.session.session_id.clone(),
        queue_revision: i.session.queue_revision.to_string(),
        state_sequence: i.state_sequence.to_string(),
        generation_id: i.generation_id.clone(),
        mode: if i.preview.is_some() {
            PlaybackMode::Preview
        } else {
            PlaybackMode::Main
        },
        queue_kind: i.session.queue_kind,
        radio: i.session.radio.clone(),
        preview: i.preview.as_ref().map(|preview| PreviewSummary {
            audition_id: preview.occurrence.occurrence_id.clone(),
            has_main_session: preview.saved_main_occurrence_id.is_some(),
            saved_main_occurrence_id: preview.saved_main_occurrence_id.clone(),
            saved_main_position_ms: preview.saved_main_position_ms,
            saved_main_intent: preview.saved_main_intent,
            resume_inhibited: preview.resume_inhibited,
        }),
        state: active_state(i),
        current: current.clone(),
        main_current,
        continuity_status,
        position_ms: active_position(i),
        checkpointed_position_ms: if i.preview.is_some() {
            active_position(i)
        } else {
            i.checkpointed_position_ms
        },
        persistence: i.persistence.clone(),
        restoration: i.restoration.clone(),
        total_occurrence_count: if failed {
            0
        } else {
            i.db.playback_count(&i.session.session_id)
                .map_err(storage)?
        },
        occurrences: rows,
        next_cursor: next,
        playback: {
            let mut playback = i.playback.clone();
            playback.can_go_next = i.preview.is_none()
                && current
                    .as_ref()
                    .and_then(|occurrence| {
                        i.db.playback_successor(&i.session.session_id, occurrence.ordinal)
                            .ok()
                            .flatten()
                    })
                    .is_some()
                && i.restoration.status != "error"
                && i.pending_terminal.is_none();
            playback.can_go_back = current.is_some()
                && i.restoration.status != "error"
                && i.pending_terminal.is_none();
            playback.back_unavailable_reason = (!playback.can_go_back).then(|| {
                if current.is_none() {
                    "back.empty".into()
                } else if i.pending_terminal.is_some() {
                    "back.persistence_pending".into()
                } else {
                    "back.unavailable".into()
                }
            });
            playback
        },
        output: i.output.clone(),
    })
}

fn control_inner(
    i: &mut Inner,
    p: &ControlParams,
    generation_serial: &AtomicU64,
) -> PResult<SessionSnapshot> {
    require_schema(p.schema_version)?;
    if Uuid::parse_str(&p.command_id).is_err() {
        return Err(PlaybackError::invalid(
            "INVALID_SESSION",
            "commandId must be a UUID",
        ));
    }
    if p.instance_id != i.instance_id || p.session_id != i.session.session_id {
        return Err(PlaybackError::conflict(
            "SESSION_MISMATCH",
            "session identity is stale",
        ));
    }
    if i.preview.is_some() {
        return preview_control_inner(i, p, generation_serial);
    }
    let before = i.session.current_occurrence_id.clone();
    reconcile_presented_handoff(i, generation_serial)?;
    let mut reconciled = p.clone();
    if matches!(p.action, ControlAction::Pause | ControlAction::Stop)
        && before.as_deref() == Some(p.occurrence_id.as_str())
        && before != i.session.current_occurrence_id
    {
        reconciled.occurrence_id = i.session.current_occurrence_id.clone().unwrap_or_default();
    }
    let p = &reconciled;
    if p.expected_generation_id != i.generation_id
        || active_occurrence_id(i).as_deref() != Some(&p.occurrence_id)
    {
        return Err(PlaybackError::conflict(
            "GENERATION_CONFLICT",
            "playback generation is stale",
        ));
    }
    if i.pending_terminal
        .as_ref()
        .is_some_and(|pending| pending.generation_id != i.generation_id)
    {
        i.pending_terminal = None;
    }
    if let Some(pending) = i.pending_terminal.clone() {
        match p.action {
            ControlAction::Retry => {
                return commit_terminal(i, pending, generation_serial, true);
            }
            ControlAction::Stop => {
                i.pending_terminal = None;
            }
            _ => {
                return Err(PlaybackError::conflict(
                    "PERSISTENCE_FAILED",
                    "retry or stop the pending storage transition first",
                ));
            }
        }
    }
    if p.action == ControlAction::Back {
        return back_control_inner(i, p, generation_serial);
    }
    if matches!(p.action, ControlAction::Resume | ControlAction::Retry) && i.outputs.is_some() {
        output_policy(i).map_err(|code| {
            PlaybackError::invalid(code, "choose an available output before resuming")
        })?;
    }
    if p.action == ControlAction::Resume && i.output_gate.load(Ordering::Acquire) {
        return snapshot(i);
    }
    if i.playback.pending_seek.is_some()
        && matches!(p.action, ControlAction::Pause | ControlAction::Resume)
    {
        supersede_pending_back(i);
        album_admission::cancel_pending(i);
        i.state_sequence = i
            .state_sequence
            .checked_add(1)
            .ok_or_else(|| PlaybackError::invalid("INVALID_SESSION", "state sequence overflow"))?;
        i.seek_resume_after_commit = p.action == ControlAction::Resume;
        i.output_gate.store(false, Ordering::Release);
        i.session.state = if p.action == ControlAction::Resume {
            TransportState::Buffering
        } else {
            TransportState::Paused
        };
        i.playback.status = if p.action == ControlAction::Resume {
            PlaybackStatus::Loading
        } else {
            PlaybackStatus::Paused
        };
        return snapshot(i);
    }
    if p.action == ControlAction::Next {
        let current =
            i.db.playback_occurrence(&i.session.session_id, &p.occurrence_id)
                .map_err(storage)?
                .ok_or_else(|| {
                    PlaybackError::invalid("INVALID_SESSION", "current occurrence is absent")
                })?;
        if i.db
            .playback_successor(&i.session.session_id, current.ordinal)
            .map_err(storage)?
            .is_none()
        {
            return Err(PlaybackError::invalid(
                "NEXT_UNAVAILABLE",
                "the current occurrence has no successor",
            ));
        }
    }
    let radio_retry = p.action == ControlAction::Retry
        && i.session.queue_kind == QueueKind::Radio
        && i.playback.status != PlaybackStatus::Error
        && i.session
            .radio
            .as_ref()
            .is_some_and(|radio| radio.status == super::radio::RadioStatus::Waiting);
    if p.action == ControlAction::Retry
        && i.playback.status != PlaybackStatus::Error
        && !radio_retry
    {
        return Err(PlaybackError::invalid(
            "RETRY_UNAVAILABLE",
            "the current occurrence has no retryable failure",
        ));
    }
    if !radio_retry
        && matches!(p.action, ControlAction::Resume | ControlAction::Retry)
        && (p.action == ControlAction::Retry
            || matches!(
                i.playback.status,
                PlaybackStatus::Completed | PlaybackStatus::Error
            )
            || i.db
                .playback_outcome(&p.occurrence_id)
                .map_err(storage)?
                .is_some())
        && i.db.active_playback_attempt().map_err(storage)?.is_none()
    {
        let mut attempt = i.session.clone();
        if p.action == ControlAction::Resume && i.playback.status == PlaybackStatus::Completed {
            attempt.position_ms = 0;
        }
        attempt.checkpoint_sequence = attempt
            .checkpoint_sequence
            .checked_add(1)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or_else(|| storage(anyhow::anyhow!("checkpoint sequence overflow")))?;
        i.db.reset_playback_attempt(&attempt).map_err(storage)?;
        i.session = attempt;
        i.checkpointed_position_ms = i.session.position_ms;
        i.dirty = false;
    }
    // Only an admitted command may supersede an in-flight Back. Rejected
    // commands leave its epoch and completion ownership intact.
    supersede_pending_back(i);
    let mut committed_snapshot = None;
    if p.action == ControlAction::Pause {
        // Native stop/cork establishes the cancellation point before the owner
        // changes its epoch. A matching presented receipt wins this race.
        let before = i.session.current_occurrence_id.clone();
        super::audio::global().control(ControlAction::Pause);
        reconcile_presented_handoff(i, generation_serial)?;
        if before == i.session.current_occurrence_id
            && let Some(position) = super::audio::global().captured_position(&i.generation_id)
        {
            i.session.position_ms = position;
        }
        i.preview_return_pending = false;
    }
    i.control_epoch.fetch_add(1, Ordering::AcqRel);
    if matches!(p.action, ControlAction::Pause | ControlAction::Resume) {
        super::audio::global()
            .retain_control_epoch(&i.generation_id, i.control_epoch.load(Ordering::Acquire));
    }
    i.state_sequence = i
        .state_sequence
        .checked_add(1)
        .ok_or_else(|| PlaybackError::invalid("INVALID_SESSION", "state sequence overflow"))?;
    match p.action {
        ControlAction::Back => unreachable!("Back is handled before ordinary transport"),
        ControlAction::Pause => {
            i.radio_resume_after_refill = false;
            i.output_gate.store(false, Ordering::Release);
            i.session.state = TransportState::Paused;
            i.playback.status = PlaybackStatus::Paused;
        }
        ControlAction::Resume => {
            let _ =
                i.db.clear_book_stop_flush(&i.session.session_id, &p.occurrence_id);
            if matches!(
                i.playback.status,
                PlaybackStatus::Completed | PlaybackStatus::Error
            ) || i.playback.error.is_some()
            {
                generation_serial.fetch_add(1, Ordering::AcqRel);
                super::audio::global().control(ControlAction::Stop);
                if i.playback.status == PlaybackStatus::Completed {
                    i.session.position_ms = 0;
                }
                i.generation_id = Uuid::new_v4().to_string();
            }
            i.session.state = TransportState::Buffering;
            i.output_gate.store(true, Ordering::Release);
            i.playback.status = PlaybackStatus::Loading;
            i.playback.error = None;
        }
        ControlAction::Retry => {
            if i.session.queue_kind == QueueKind::Radio
                && i.session
                    .radio
                    .as_ref()
                    .is_some_and(|radio| radio.status == super::radio::RadioStatus::Waiting)
            {
                let mut next = i.session.clone();
                if let Some(radio) = next.radio.as_mut() {
                    radio.status = super::radio::RadioStatus::Ready;
                    radio.reason = None;
                }
                i.db.checkpoint_radio_state(&next).map_err(storage)?;
                i.session = next;
                i.state_sequence = i.state_sequence.saturating_add(1);
                return snapshot(i);
            }
            if i.playback.status != PlaybackStatus::Error {
                return Err(PlaybackError::invalid(
                    "RETRY_UNAVAILABLE",
                    "the current occurrence has no retryable failure",
                ));
            }
            generation_serial.fetch_add(1, Ordering::AcqRel);
            super::audio::global().control(ControlAction::Stop);
            i.generation_id = Uuid::new_v4().to_string();
            i.session.state = TransportState::Buffering;
            i.output_gate.store(true, Ordering::Release);
            i.playback.status = PlaybackStatus::Loading;
            i.playback.error = None;
        }
        ControlAction::Next => {
            let current =
                i.db.playback_occurrence(&i.session.session_id, &p.occurrence_id)
                    .map_err(storage)?
                    .ok_or_else(|| {
                        PlaybackError::invalid("INVALID_SESSION", "current occurrence is absent")
                    })?;
            let successor =
                i.db.playback_successor(&i.session.session_id, current.ordinal)
                    .map_err(storage)?
                    .ok_or_else(|| {
                        PlaybackError::invalid(
                            "NEXT_UNAVAILABLE",
                            "the current occurrence has no successor",
                        )
                    })?;
            let resume = matches!(
                i.session.state,
                TransportState::Playing | TransportState::Buffering
            ) || matches!(
                i.playback.status,
                PlaybackStatus::Active | PlaybackStatus::Loading
            );
            let stopped = matches!(
                i.playback.status,
                PlaybackStatus::Stopped | PlaybackStatus::Completed
            );
            let mut next_session = i.session.clone();
            if let Some(radio) = next_session
                .radio
                .as_mut()
                .filter(|radio| radio.status == super::radio::RadioStatus::Waiting)
            {
                radio.status = super::radio::RadioStatus::Ready;
                radio.reason = None;
            }
            next_session.current_occurrence_id = Some(successor.occurrence_id);
            next_session.position_ms = 0;
            next_session.state = if resume {
                TransportState::Buffering
            } else {
                TransportState::Paused
            };
            let mut terminal = terminal_plan(
                i,
                "explicitSkip",
                if resume {
                    PlaybackStatus::Loading
                } else if stopped {
                    PlaybackStatus::Stopped
                } else {
                    PlaybackStatus::Paused
                },
            );
            terminal.session = next_session;
            terminal.preserve_existing_outcome =
                i.db.playback_outcome(&p.occurrence_id)
                    .map_err(storage)?
                    .is_some()
                    && i.db.active_playback_attempt().map_err(storage)?.is_none();
            committed_snapshot = Some(commit_terminal(i, terminal, generation_serial, false)?);
        }
        ControlAction::Stop => {
            i.radio_inflight = None;
            i.radio_resume_after_refill = false;
            i.radio_wait_for_transition = false;
            if i.preview.is_none() && i.session.queue_kind == QueueKind::Radio {
                if let Some(radio) = i.session.radio.as_mut() {
                    radio.status = super::radio::RadioStatus::Stopped;
                    radio.reason = None;
                }
            }
            let qualified_active = i.session.state == TransportState::Playing
                && i.playback.status == PlaybackStatus::Active;
            let completed_naturally = i.playback.status == PlaybackStatus::Completed
                && i.session
                    .current_occurrence_id
                    .as_deref()
                    .is_some_and(|current_id| {
                        i.db.book_attempt_outcome(&i.session.session_id, current_id)
                            .ok()
                            .flatten()
                            .is_some_and(|(outcome, _)| outcome == "naturalCompletion")
                    });
            if i.preview.is_none()
                && (qualified_active || completed_naturally)
                && i.playback.pending_seek.is_none()
                && let Some(current_id) = i.session.current_occurrence_id.as_deref()
                && let Ok(Some(current)) =
                    i.db.playback_occurrence(&i.session.session_id, current_id)
                && i.playback
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata.source == current.source)
            {
                let position = super::audio::global()
                    .captured_position(&i.generation_id)
                    .unwrap_or(i.session.position_ms);
                let _ =
                    i.db.mark_book_stop_flush(&i.session.session_id, current_id, position);
            }
            let preserve_return_position = i.preview_return_pending;
            i.preview_return_pending = false;
            i.pending_terminal = None;
            if let Some(pending) = i.playback.pending_seek.take() {
                i.playback.seek_outcome = Some(SeekOutcome {
                    operation_id: pending.operation_id,
                    requested_position_ms: pending.requested_position_ms,
                    actual_position_ms: None,
                    status: "superseded".into(),
                    error: None,
                });
            }
            i.output_gate.store(false, Ordering::Release);
            generation_serial.fetch_add(1, Ordering::AcqRel);
            super::audio::global().control(ControlAction::Stop);
            i.session.state = if i.session.current_occurrence_id.is_some() {
                TransportState::Paused
            } else {
                TransportState::Idle
            };
            if !preserve_return_position {
                i.session.position_ms = 0;
            }
            i.generation_id = Uuid::new_v4().to_string();
            i.playback.status = if preserve_return_position {
                PlaybackStatus::Paused
            } else if i.session.current_occurrence_id.is_some() {
                PlaybackStatus::Stopped
            } else {
                PlaybackStatus::Idle
            };
            if i.preview.is_none() && i.session.queue_kind == QueueKind::Radio {
                i.db.checkpoint_radio_state(&i.session).map_err(storage)?;
            }
            i.dirty = true;
            checkpoint_inner(i)?;
        }
        ControlAction::ReturnToSession => {
            return Err(PlaybackError::invalid(
                "RETURN_UNAVAILABLE",
                "there is no active preview with a preserved main session",
            ));
        }
    }
    committed_snapshot
        .map(Ok)
        .unwrap_or_else(|| snapshot(i))
        .map(|mut snapshot| {
            snapshot.resume_audio = matches!(
                p.action,
                ControlAction::Resume | ControlAction::Retry | ControlAction::Next
            ) && snapshot.state == TransportState::Buffering;
            snapshot.resume_epoch = i.control_epoch.load(Ordering::Acquire);
            snapshot
        })
}

fn preview_control_inner(
    i: &mut Inner,
    p: &ControlParams,
    generation_serial: &AtomicU64,
) -> PResult<SessionSnapshot> {
    let active_id = i
        .preview
        .as_ref()
        .map(|preview| preview.occurrence.occurrence_id.as_str());
    if p.expected_generation_id != i.generation_id || active_id != Some(p.occurrence_id.as_str()) {
        return Err(PlaybackError::conflict(
            "GENERATION_CONFLICT",
            "playback generation is stale",
        ));
    }
    match p.action {
        ControlAction::Back => preview_back_inner(i, p, generation_serial),
        ControlAction::Next => Err(PlaybackError::conflict(
            "PREVIEW_ACTIVE",
            "Next is unavailable while preview is active",
        )),
        ControlAction::Stop => finish_preview(i, false, "stopped", generation_serial),
        ControlAction::ReturnToSession => {
            if i.preview
                .as_ref()
                .and_then(|preview| preview.saved_main_occurrence_id.as_ref())
                .is_none()
            {
                return Err(PlaybackError::invalid(
                    "RETURN_UNAVAILABLE",
                    "the preview has no preserved main session",
                ));
            }
            finish_preview(i, true, "returned", generation_serial)
        }
        ControlAction::Pause => {
            supersede_pending_back(i);
            super::audio::global().control(ControlAction::Pause);
            if let Some(position) = super::audio::global().captured_position(&i.generation_id)
                && let Some(preview) = i.preview.as_mut()
            {
                preview.position_ms = position;
            }
            i.control_epoch.fetch_add(1, Ordering::AcqRel);
            super::audio::global()
                .retain_control_epoch(&i.generation_id, i.control_epoch.load(Ordering::Acquire));
            i.output_gate.store(false, Ordering::Release);
            if let Some(preview) = i.preview.as_mut() {
                preview.state = TransportState::Paused;
            }
            i.playback.status = PlaybackStatus::Paused;
            i.state_sequence = i.state_sequence.saturating_add(1);
            i.dirty = true;
            checkpoint_inner(i)?;
            snapshot(i)
        }
        ControlAction::Resume | ControlAction::Retry => {
            if p.action == ControlAction::Retry && i.playback.status != PlaybackStatus::Error {
                return Err(PlaybackError::invalid(
                    "RETRY_UNAVAILABLE",
                    "the active preview has no retryable failure",
                ));
            }
            if i.playback.status == PlaybackStatus::Error
                && i.playback
                    .error
                    .as_ref()
                    .is_some_and(|failure| !failure.retryable)
            {
                return Err(PlaybackError::invalid(
                    "RETRY_UNAVAILABLE",
                    "the active preview failure is not retryable",
                ));
            }
            if i.outputs.is_some() {
                output_policy(i).map_err(|code| {
                    PlaybackError::invalid(code, "choose an available output before resuming")
                })?;
            }
            if i.playback.status == PlaybackStatus::Error {
                let previous = i.preview.clone().ok_or_else(|| {
                    PlaybackError::invalid("RETRY_UNAVAILABLE", "the failed preview is absent")
                })?;
                let failure_code = i
                    .playback
                    .error
                    .as_ref()
                    .map(|failure| failure.code.as_str())
                    .unwrap_or("PREVIEW_FAILED");
                let mut retry = previous.clone();
                retry.occurrence.occurrence_id = Uuid::new_v4().to_string();
                retry.state = TransportState::Buffering;
                retry.contiguous_heard_ms = 0;
                retry.coverage_unknown = retry.position_ms > 0;
                retry.seek_discontinuous = false;
                i.db.retry_audition(
                    &i.session,
                    &previous.persisted(&i.session.session_id),
                    &retry.persisted(&i.session.session_id),
                    failure_code,
                )
                .map_err(storage)?;
                i.preview = Some(retry);
            }
            supersede_pending_back(i);
            i.control_epoch.fetch_add(1, Ordering::AcqRel);
            if i.playback.status == PlaybackStatus::Error {
                generation_serial.fetch_add(1, Ordering::AcqRel);
                super::audio::global().control(ControlAction::Stop);
                i.generation_id = Uuid::new_v4().to_string();
            }
            i.output_gate.store(true, Ordering::Release);
            if let Some(preview) = i.preview.as_mut() {
                preview.state = TransportState::Buffering;
            }
            i.playback.status = PlaybackStatus::Loading;
            i.playback.error = None;
            i.state_sequence = i.state_sequence.saturating_add(1);
            let mut response = snapshot(i)?;
            response.resume_audio = true;
            response.resume_epoch = i.control_epoch.load(Ordering::Acquire);
            Ok(response)
        }
    }
}

fn back_control_inner(
    i: &mut Inner,
    p: &ControlParams,
    generation_serial: &AtomicU64,
) -> PResult<SessionSnapshot> {
    let mut prior_session = i.session.clone();
    prior_session.position_ms = i.checkpointed_position_ms;
    let current = i
        .db
        .playback_occurrence(&i.session.session_id, &p.occurrence_id)
        .map_err(storage)?
        .ok_or_else(|| PlaybackError::invalid("BACK_UNAVAILABLE", "there is no current track"))?;
    if let Some(position) = super::audio::global().captured_position(&i.generation_id) {
        i.session.position_ms = position;
    }
    let target = if i.session.position_ms <= 3_000 {
        i.db.playback_predecessor_in_range(&i.session.session_id, current.ordinal, None)
            .map_err(storage)?
            .unwrap_or_else(|| current.clone())
    } else {
        current.clone()
    };
    let changed = target.occurrence_id != current.occurrence_id;
    let intended_playing = matches!(
        i.session.state,
        TransportState::Playing | TransportState::Buffering
    );
    let may_resume = intended_playing
        && i.output.error.is_none()
        && i.outputs.as_ref().is_none_or(|_| output_policy(i).is_ok());
    let mut next = i.session.clone();
    next.current_occurrence_id = Some(target.occurrence_id.clone());
    next.position_ms = 0;
    next.state = if may_resume {
        TransportState::Buffering
    } else {
        TransportState::Paused
    };
    next.checkpoint_sequence = next
        .checkpoint_sequence
        .checked_add(1)
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or_else(|| storage(anyhow::anyhow!("checkpoint sequence overflow")))?;
    if changed {
        set_current_policy(&i.db, &mut next, Some(&target));
    }
    let close = i.db.active_playback_attempt().map_err(storage)?.map(|_| {
        if changed {
            "backNavigation"
        } else {
            "restarted"
        }
    });
    if let Err(error) =
        i.db.start_playback_attempt(&next, &target, close, Some(i.session.position_ms))
    {
        // This failure transitions the owner into an inhibited error state.
        // Fence any earlier Back worker before it can reopen the shared gate.
        supersede_pending_back(i);
        i.control_epoch.fetch_add(1, Ordering::AcqRel);
        i.session = prior_session;
        i.output_gate.store(false, Ordering::Release);
        super::audio::global().control(ControlAction::Stop);
        i.session.state = TransportState::Paused;
        i.playback.status = PlaybackStatus::Error;
        i.playback.error = Some(PlaybackFailure {
            code: "PERSISTENCE_FAILED".into(),
            retryable: true,
        });
        i.persistence = Status {
            status: "error".into(),
            code: Some("PERSISTENCE_FAILED".into()),
        };
        i.state_sequence = i.state_sequence.saturating_add(1);
        return Err(storage(error));
    }

    supersede_pending_back(i);
    i.control_epoch.fetch_add(1, Ordering::AcqRel);
    generation_serial.fetch_add(1, Ordering::AcqRel);
    super::audio::global().control(ControlAction::Stop);
    i.generation_id = Uuid::new_v4().to_string();
    i.session = next;
    i.checkpointed_position_ms = 0;
    i.dirty = false;
    i.output_gate.store(may_resume, Ordering::Release);
    i.playback = if changed {
        PlaybackState::default()
    } else {
        let mut playback = i.playback.clone();
        playback.error = None;
        playback.pending_seek = None;
        playback.seek_outcome = None;
        playback
    };
    i.playback.status = PlaybackStatus::Loading;
    i.playback.pending_back = Some(PendingBack {
        operation_id: p.command_id.clone(),
    });
    i.playback.back_outcome = None;
    i.state_sequence = i.state_sequence.saturating_add(1);
    let mut response = snapshot(i)?;
    response.back_audio = true;
    response.back_epoch = i.control_epoch.load(Ordering::Acquire);
    response.back_audible = may_resume;
    Ok(response)
}

fn preview_back_inner(
    i: &mut Inner,
    p: &ControlParams,
    generation_serial: &AtomicU64,
) -> PResult<SessionSnapshot> {
    let previous = i
        .preview
        .clone()
        .ok_or_else(|| PlaybackError::invalid("BACK_UNAVAILABLE", "there is no active preview"))?;
    let intended_playing = matches!(
        previous.state,
        TransportState::Playing | TransportState::Buffering
    );
    let may_resume = intended_playing && i.output.error.is_none() && !previous.resume_inhibited;
    let mut replacement = previous.clone();
    replacement.position_ms = 0;
    replacement.state = if may_resume {
        TransportState::Buffering
    } else {
        TransportState::Paused
    };
    replacement.contiguous_heard_ms = 0;
    replacement.coverage_unknown = true;
    replacement.seek_discontinuous = true;
    if i.playback.status == PlaybackStatus::Error {
        let failure_code = i
            .playback
            .error
            .as_ref()
            .map(|failure| failure.code.as_str())
            .unwrap_or("PREVIEW_FAILED");
        replacement.occurrence.occurrence_id = Uuid::new_v4().to_string();
        i.db.retry_audition(
            &i.session,
            &previous.persisted(&i.session.session_id),
            &replacement.persisted(&i.session.session_id),
            failure_code,
        )
        .map_err(storage)?;
    } else {
        i.db.checkpoint_audition(&replacement.persisted(&i.session.session_id))
            .map_err(storage)?;
    }
    supersede_pending_back(i);
    i.preview = Some(replacement);
    i.control_epoch.fetch_add(1, Ordering::AcqRel);
    generation_serial.fetch_add(1, Ordering::AcqRel);
    super::audio::global().control(ControlAction::Stop);
    i.generation_id = Uuid::new_v4().to_string();
    i.output_gate.store(may_resume, Ordering::Release);
    i.playback.status = PlaybackStatus::Loading;
    i.playback.error = None;
    i.playback.pending_seek = None;
    i.playback.pending_back = Some(PendingBack {
        operation_id: p.command_id.clone(),
    });
    i.playback.back_outcome = None;
    i.state_sequence = i.state_sequence.saturating_add(1);
    let mut response = snapshot(i)?;
    response.back_audio = true;
    response.back_epoch = i.control_epoch.load(Ordering::Acquire);
    response.back_audible = may_resume;
    Ok(response)
}

fn seek_inner(
    i: &mut Inner,
    p: &SeekParams,
    generation_serial: &AtomicU64,
) -> PResult<SessionSnapshot> {
    reconcile_presented_handoff(i, generation_serial)?;
    if i.pending_terminal.is_some() {
        return Err(PlaybackError::conflict(
            "PERSISTENCE_FAILED",
            "retry or stop the pending storage transition first",
        ));
    }
    require_schema(p.schema_version)?;
    if Uuid::parse_str(&p.command_id).is_err() {
        return Err(PlaybackError::invalid(
            "INVALID_SEEK",
            "commandId must be a UUID",
        ));
    }
    if p.position_ms > 9_007_199_254_740_991 {
        return Err(PlaybackError::invalid(
            "INVALID_SEEK",
            "positionMs exceeds the safe integer limit",
        ));
    }
    if p.instance_id != i.instance_id || p.session_id != i.session.session_id {
        return Err(PlaybackError::conflict(
            "SESSION_MISMATCH",
            "session identity is stale",
        ));
    }
    if p.expected_generation_id != i.generation_id
        || active_occurrence_id(i).as_deref() != Some(&p.occurrence_id)
    {
        return Err(PlaybackError::conflict(
            "GENERATION_CONFLICT",
            "playback generation is stale",
        ));
    }
    if !i.playback.seek.available {
        return Err(PlaybackError::invalid(
            "SEEK_UNAVAILABLE",
            "the current representation has no qualified media-time seek",
        ));
    }
    let duration_ms = i
        .playback
        .duration_ms
        .filter(|duration| *duration > 0)
        .ok_or_else(|| {
            PlaybackError::invalid("SEEK_UNAVAILABLE", "the current duration is unavailable")
        })?;
    if p.position_ms > duration_ms {
        return Err(PlaybackError::invalid(
            "INVALID_SEEK",
            "positionMs exceeds the current duration",
        ));
    }
    // Validation must not detach a still-authoritative Back worker. Once this
    // seek is admitted, its epoch change safely fences that worker.
    supersede_pending_back(i);
    i.playback.back_outcome = None;
    let prior = active_position(i);
    let resume = matches!(
        active_state(i),
        TransportState::Playing | TransportState::Buffering
    ) || matches!(
        i.playback.status,
        PlaybackStatus::Active | PlaybackStatus::Loading
    );
    i.control_epoch.fetch_add(1, Ordering::AcqRel);
    generation_serial.fetch_add(1, Ordering::AcqRel);
    i.output_gate.store(false, Ordering::Release);
    super::audio::global().control(ControlAction::Stop);
    i.generation_id = Uuid::new_v4().to_string();
    i.state_sequence = i
        .state_sequence
        .checked_add(1)
        .ok_or_else(|| PlaybackError::invalid("INVALID_SESSION", "state sequence overflow"))?;
    i.seek_resume_after_commit = resume;
    i.playback.pending_seek = Some(PendingSeek {
        operation_id: p.command_id.clone(),
        requested_position_ms: p.position_ms,
        prior_committed_position_ms: prior,
    });
    i.playback.seek_outcome = Some(SeekOutcome {
        operation_id: p.command_id.clone(),
        requested_position_ms: p.position_ms,
        actual_position_ms: None,
        status: "pending".into(),
        error: None,
    });
    i.playback.error = None;
    if let Some(preview) = i.preview.as_mut()
        && p.position_ms != prior
    {
        preview.seek_discontinuous = true;
    }
    if p.position_ms == duration_ms {
        if let Some(preview) = i.preview.as_mut() {
            preview.position_ms = duration_ms;
            preview.state = TransportState::Paused;
        } else {
            i.session.position_ms = duration_ms;
            i.session.state = TransportState::Paused;
        }
        i.playback.status = PlaybackStatus::Completed;
        i.playback.pending_seek = None;
        i.playback.seek_outcome = Some(SeekOutcome {
            operation_id: p.command_id.clone(),
            requested_position_ms: p.position_ms,
            actual_position_ms: Some(duration_ms),
            status: "succeeded".into(),
            error: None,
        });
        i.dirty = true;
        checkpoint_inner(i)?;
    } else {
        let state = if resume {
            TransportState::Buffering
        } else {
            TransportState::Paused
        };
        if let Some(preview) = i.preview.as_mut() {
            preview.state = state;
        } else {
            i.session.state = state;
        }
        i.playback.status = if resume {
            PlaybackStatus::Loading
        } else {
            PlaybackStatus::Paused
        };
    }
    snapshot(i).map(|mut snapshot| {
        snapshot.seek_audio = p.position_ms < duration_ms;
        snapshot.seek_epoch = i.control_epoch.load(Ordering::Acquire);
        snapshot
    })
}

fn native_control_inner(
    i: &mut Inner,
    intent: NativeControlIntent,
    generation_serial: &AtomicU64,
) -> PResult<SessionSnapshot> {
    let Some(occurrence_id) = active_occurrence_id(i) else {
        return Err(PlaybackError::invalid(
            "RESUME_UNAVAILABLE",
            "there is no current track to control",
        ));
    };
    if let NativeControlIntent::SeekAbsolute(position_ms) = intent {
        let params = SeekParams {
            schema_version: 1,
            instance_id: i.instance_id.clone(),
            session_id: i.session.session_id.clone(),
            command_id: Uuid::new_v4().to_string(),
            expected_generation_id: i.generation_id.clone(),
            occurrence_id,
            position_ms,
        };
        return seek_inner(i, &params, generation_serial);
    }
    if let NativeControlIntent::SeekRelative(offset_ms) = intent {
        let duration = i
            .playback
            .duration_ms
            .filter(|value| *value > 0)
            .ok_or_else(|| {
                PlaybackError::invalid("SEEK_UNAVAILABLE", "the current duration is unavailable")
            })?;
        let target = i128::from(active_position(i)) + i128::from(offset_ms);
        if target > i128::from(duration) {
            if !i.playback.seek.available {
                return Err(PlaybackError::invalid(
                    "SEEK_UNAVAILABLE",
                    "the current representation has no qualified media-time seek",
                ));
            }
            if i.preview.is_none()
                && let Some(current) =
                    i.db.playback_occurrence(&i.session.session_id, &occurrence_id)
                        .map_err(storage)?
                && i.db
                    .playback_successor(&i.session.session_id, current.ordinal)
                    .map_err(storage)?
                    .is_some()
            {
                let params = ControlParams {
                    schema_version: 1,
                    instance_id: i.instance_id.clone(),
                    session_id: i.session.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: i.generation_id.clone(),
                    occurrence_id,
                    action: ControlAction::Next,
                };
                return control_inner(i, &params, generation_serial);
            }
        }
        let target = target.clamp(0, i128::from(duration)) as u64;
        let params = SeekParams {
            schema_version: 1,
            instance_id: i.instance_id.clone(),
            session_id: i.session.session_id.clone(),
            command_id: Uuid::new_v4().to_string(),
            expected_generation_id: i.generation_id.clone(),
            occurrence_id,
            position_ms: target,
        };
        return seek_inner(i, &params, generation_serial);
    }
    let action = match intent {
        NativeControlIntent::Previous => ControlAction::Back,
        NativeControlIntent::Play => ControlAction::Resume,
        NativeControlIntent::Pause => ControlAction::Pause,
        NativeControlIntent::Stop => ControlAction::Stop,
        NativeControlIntent::Next => ControlAction::Next,
        NativeControlIntent::Toggle => {
            if matches!(
                active_state(i),
                TransportState::Playing | TransportState::Buffering
            ) || matches!(
                i.playback.status,
                PlaybackStatus::Active | PlaybackStatus::Loading
            ) {
                ControlAction::Pause
            } else {
                ControlAction::Resume
            }
        }
        NativeControlIntent::SeekRelative(_) | NativeControlIntent::SeekAbsolute(_) => {
            unreachable!()
        }
    };
    let params = ControlParams {
        schema_version: 1,
        instance_id: i.instance_id.clone(),
        session_id: i.session.session_id.clone(),
        command_id: Uuid::new_v4().to_string(),
        expected_generation_id: i.generation_id.clone(),
        occurrence_id,
        action,
    };
    control_inner(i, &params, generation_serial)
}
fn availability(db: &Database, server_id: &str) -> PResult<SourceAvailability> {
    db.has_portable_server(server_id)
        .map(|configured| {
            if configured {
                SourceAvailability::Unknown
            } else {
                SourceAvailability::NotConfigured
            }
        })
        .map_err(storage)
}
fn decorate_availability(db: &Database, rows: &mut [Occurrence]) -> PResult<()> {
    for occurrence in rows {
        occurrence.availability = availability(db, &occurrence.source.server_id)?;
    }
    Ok(())
}
fn encode_cursor(s: &PersistedSession, ordinal: u64) -> String {
    format!("{}:{}:{}", s.session_id, s.queue_revision, ordinal)
}
fn encode_section_cursor(
    s: &PersistedSession,
    section: OccurrenceSection,
    main_id: Option<&str>,
    ordinal: u64,
) -> String {
    if section == OccurrenceSection::All {
        return encode_cursor(s, ordinal);
    }
    let section = match section {
        OccurrenceSection::Upcoming => "upcoming",
        OccurrenceSection::History => "history",
        OccurrenceSection::All => unreachable!(),
    };
    format!(
        "{}:{}:{}:{}:{}",
        s.session_id,
        s.queue_revision,
        section,
        main_id.unwrap_or("-"),
        ordinal
    )
}
fn decode_section_cursor(
    value: &str,
    session: &PersistedSession,
    section: OccurrenceSection,
    main_id: Option<&str>,
) -> PResult<u64> {
    if section == OccurrenceSection::All {
        return decode_cursor(value, session);
    }
    let expected_section = match section {
        OccurrenceSection::Upcoming => "upcoming",
        OccurrenceSection::History => "history",
        OccurrenceSection::All => unreachable!(),
    };
    let mut parts = value.rsplitn(5, ':');
    let ordinal = parts.next().and_then(|part| parse_revision(part).ok());
    let anchor = parts.next();
    let actual_section = parts.next();
    let revision = parts.next().and_then(|part| parse_revision(part).ok());
    let session_id = parts.next();
    if session_id != Some(session.session_id.as_str())
        || revision != Some(session.queue_revision)
        || actual_section != Some(expected_section)
        || anchor != Some(main_id.unwrap_or("-"))
        || ordinal.is_none()
    {
        return Err(PlaybackError::conflict(
            "INVALID_CURSOR",
            "cursor does not belong to this queue section",
        ));
    }
    Ok(ordinal.unwrap())
}
fn decode_cursor(v: &str, s: &PersistedSession) -> PResult<u64> {
    let mut x = v.rsplitn(3, ':');
    let ord = x.next().and_then(|v| parse_revision(v).ok());
    let rev = x.next().and_then(|v| parse_revision(v).ok());
    let sid = x.next();
    if sid != Some(s.session_id.as_str()) || rev != Some(s.queue_revision) || ord.is_none() {
        return Err(PlaybackError::conflict(
            "INVALID_CURSOR",
            "cursor does not belong to this snapshot",
        ));
    }
    Ok(ord.unwrap())
}
fn prune_dedup(i: &mut Inner) {
    while let Some(k) = i.dedup_order.front() {
        if i.dedup
            .get(k)
            .is_some_and(|v| v.at.elapsed() > Duration::from_secs(600))
        {
            let k = i.dedup_order.pop_front().unwrap();
            i.dedup.remove(&k);
        } else {
            break;
        }
    }
    while let Some(k) = i.preview_dedup_order.front() {
        if i.preview_dedup
            .get(k)
            .is_some_and(|entry| entry.at.elapsed() > Duration::from_secs(600))
        {
            let k = i.preview_dedup_order.pop_front().unwrap();
            i.preview_dedup.remove(&k);
        } else {
            break;
        }
    }
}
fn retain_dedup(i: &mut Inner, p: ApplySessionParams, r: PResult<ApplyResult>) {
    let k = p.command_id.clone();
    i.dedup.insert(
        k.clone(),
        DedupEntry {
            at: Instant::now(),
            payload: p,
            result: r,
        },
    );
    i.dedup_order.push_back(k);
    while i.dedup_order.len() > 1024 {
        if let Some(k) = i.dedup_order.pop_front() {
            i.dedup.remove(&k);
        }
    }
}

fn enqueue_event(
    events: &mut VecDeque<(u64, u64, String, PlaybackEvent)>,
    serial: u64,
    epoch: u64,
    generation: String,
    event: PlaybackEvent,
) {
    if events.iter().any(|(old, _, _, _)| *old > serial) {
        return;
    }
    let kind = event_kind(&event);
    if kind == 2
        && matches!(event, PlaybackEvent::Completed { .. })
        && events.iter().any(|(old, _, old_generation, prior)| {
            *old == serial
                && old_generation == &generation
                && matches!(prior, PlaybackEvent::Failed { .. })
        })
    {
        return;
    }
    events.retain(|(old, _, _, prior)| *old == serial && event_kind(prior) != kind);
    // Bounded independent slots prevent metadata and successful commits being evicted.
    events.push_back((serial, epoch, generation, event));
}

fn event_kind(event: &PlaybackEvent) -> u8 {
    match event {
        PlaybackEvent::Resolved { .. } => 0,
        PlaybackEvent::SeekQualified { .. } => 4,
        PlaybackEvent::SeekPipelineFailed { .. } => 5,
        PlaybackEvent::Active | PlaybackEvent::Buffering => 1,
        PlaybackEvent::Completed { .. } | PlaybackEvent::Failed { .. } => 2,
        PlaybackEvent::SeekCommitted { .. } | PlaybackEvent::SeekFailed { .. } => 3,
        PlaybackEvent::HandoffPresented { .. } => 6,
        PlaybackEvent::BackCommitted { .. } | PlaybackEvent::BackFailed { .. } => 7,
    }
}

fn apply_playback_event(i: &mut Inner, event: PlaybackEvent) {
    match event {
        PlaybackEvent::Resolved {
            metadata,
            duration_ms,
            representation,
            selected_quality,
            seek,
        } => {
            super::adaptation::commit_selection(
                &metadata.source.server_id,
                &selected_quality.representation_id,
                if selected_quality.reduced {
                    super::adaptation::AdaptationReason::ReducedBufferPressure
                } else {
                    super::adaptation::AdaptationReason::Startup
                },
            );
            i.playback.metadata = Some(metadata);
            i.playback.duration_ms = duration_ms;
            i.playback.representation = Some(representation.clone());
            i.playback.selected_quality = Some(selected_quality);
            if seek.reason.as_deref() != Some("seek.validating")
                && i.playback.pending_seek.is_none()
                && i.playback.status == PlaybackStatus::Loading
                && duration_ms
                    .is_some_and(|duration| duration > 0 && active_position(i) == duration)
            {
                if let Some(preview) = i.preview.as_mut() {
                    preview.position_ms = 0;
                } else {
                    i.session.position_ms = 0;
                }
                i.dirty = true;
            }
            i.playback.seek = if duration_ms.is_some_and(|duration| duration > 0) {
                seek
            } else {
                SeekCapability::unavailable("seek.duration_unavailable")
            };
        }
        PlaybackEvent::SeekQualified {
            capability,
            duration_ms,
        } => {
            if let Some(duration) = duration_ms.filter(|duration| *duration > 0) {
                i.playback.duration_ms = Some(duration);
            }
            if i.playback.pending_seek.is_none()
                && i.playback.status == PlaybackStatus::Loading
                && i.playback
                    .duration_ms
                    .is_some_and(|duration| duration > 0 && active_position(i) == duration)
            {
                if let Some(preview) = i.preview.as_mut() {
                    preview.position_ms = 0;
                } else {
                    i.session.position_ms = 0;
                }
                i.dirty = true;
            }
            i.playback.seek =
                if capability.available && !duration_ms.is_some_and(|duration| duration > 0) {
                    SeekCapability::unavailable("seek.duration_unavailable")
                } else {
                    capability
                };
        }
        PlaybackEvent::Active if i.output_gate.load(Ordering::Acquire) => {
            if i.preview.is_none()
                && let Some(occurrence_id) = i.session.current_occurrence_id.as_deref()
                && i.db
                    .clear_playback_failure(&i.session.session_id, occurrence_id)
                    .is_err()
            {
                i.persistence = Status {
                    status: "error".into(),
                    code: Some("PERSISTENCE_FAILED".into()),
                };
            }
            if let Some(preview) = i.preview.as_mut() {
                preview.state = TransportState::Playing;
            } else {
                i.session.state = TransportState::Playing;
            }
            i.playback.status = PlaybackStatus::Active;
            ensure_reporting_evidence(i);
        }
        PlaybackEvent::Buffering if i.output_gate.load(Ordering::Acquire) => {
            if let Some(preview) = i.preview.as_mut() {
                preview.state = TransportState::Buffering;
            } else {
                i.session.state = TransportState::Buffering;
            }
            i.playback.status = PlaybackStatus::Loading;
        }
        PlaybackEvent::Completed { position_ms } => {
            i.output_gate.store(false, Ordering::Release);
            i.session.position_ms = position_ms;
            i.session.state = TransportState::Paused;
            i.playback.status = PlaybackStatus::Completed;
            i.dirty = true;
        }
        PlaybackEvent::SeekCommitted {
            operation_id,
            requested_position_ms,
            actual_position_ms,
        } if i
            .playback
            .pending_seek
            .as_ref()
            .is_some_and(|pending| pending.operation_id == operation_id) =>
        {
            if let Some(evidence) = if i.preview.is_some() {
                i.reporting_preview.as_mut()
            } else {
                i.reporting_main.as_mut()
            } {
                evidence.discontinuity(&i.generation_id, actual_position_ms);
            }
            if let Some(preview) = i.preview.as_mut() {
                preview.position_ms = actual_position_ms;
            } else {
                i.session.position_ms = actual_position_ms;
            }
            i.playback.pending_seek = None;
            i.playback.seek_outcome = Some(SeekOutcome {
                operation_id,
                requested_position_ms,
                actual_position_ms: Some(actual_position_ms),
                status: "succeeded".into(),
                error: None,
            });
            if i.seek_resume_after_commit {
                i.output_gate.store(true, Ordering::Release);
                if let Some(preview) = i.preview.as_mut() {
                    preview.state = TransportState::Playing;
                } else {
                    i.session.state = TransportState::Playing;
                }
                i.playback.status = PlaybackStatus::Active;
            } else {
                i.output_gate.store(false, Ordering::Release);
                if let Some(preview) = i.preview.as_mut() {
                    preview.state = TransportState::Paused;
                } else {
                    i.session.state = TransportState::Paused;
                }
                i.playback.status = PlaybackStatus::Paused;
            }
            i.dirty = true;
        }
        PlaybackEvent::SeekCommitted { .. } => {}
        PlaybackEvent::SeekFailed {
            operation_id,
            code,
            retryable,
        } if i
            .playback
            .pending_seek
            .as_ref()
            .is_some_and(|pending| pending.operation_id == operation_id) =>
        {
            let requested_position_ms = i
                .playback
                .pending_seek
                .as_ref()
                .map(|pending| pending.requested_position_ms)
                .unwrap_or_else(|| active_position(i));
            i.playback.pending_seek = None;
            i.output_gate.store(false, Ordering::Release);
            if let Some(preview) = i.preview.as_mut() {
                preview.state = TransportState::Paused;
            } else {
                i.session.state = TransportState::Paused;
            }
            i.playback.status = PlaybackStatus::Error;
            let error = PlaybackFailure { code, retryable };
            i.playback.error = Some(error.clone());
            i.playback.seek_outcome = Some(SeekOutcome {
                operation_id,
                requested_position_ms,
                actual_position_ms: None,
                status: "failed".into(),
                error: Some(error),
            });
        }
        PlaybackEvent::SeekFailed { .. } => {}
        PlaybackEvent::SeekPipelineFailed { .. } => unreachable!("normalized by owner"),
        PlaybackEvent::BackCommitted { operation_id }
            if i.playback
                .pending_back
                .as_ref()
                .is_some_and(|pending| pending.operation_id == operation_id) =>
        {
            i.playback.pending_back = None;
            i.playback.back_outcome = Some(BackOutcome {
                operation_id,
                status: "committed".into(),
                error: None,
            });
            if i.output_gate.load(Ordering::Acquire) {
                if let Some(preview) = i.preview.as_mut() {
                    preview.state = TransportState::Playing;
                } else {
                    i.session.state = TransportState::Playing;
                }
                i.playback.status = PlaybackStatus::Active;
            } else {
                if let Some(preview) = i.preview.as_mut() {
                    preview.state = TransportState::Paused;
                } else {
                    i.session.state = TransportState::Paused;
                }
                i.playback.status = PlaybackStatus::Paused;
            }
            i.dirty = true;
        }
        PlaybackEvent::BackCommitted { .. } => {}
        PlaybackEvent::BackFailed { .. } => unreachable!("normalized by owner"),
        PlaybackEvent::Failed { code, retryable } => {
            // This event has already passed the owner's generation fence. A
            // retirement warning is not terminal: the worker is still owned.
            if code != "OUTPUT_RETIREMENT_PENDING" {
                output_selection::finish_output_preparation(i);
            }
            if code.starts_with("OUTPUT_") {
                // A warning or failed replacement does not prove the old
                // native handle retired. Only its close acknowledgement clears active.
                i.output.status = "error".into();
                i.output.error = Some(PlaybackFailure {
                    code: code.clone(),
                    retryable,
                });
            }
            i.output_gate.store(false, Ordering::Release);
            if let Some(preview) = i.preview.as_mut() {
                preview.state = TransportState::Paused;
            } else {
                i.session.state = TransportState::Paused;
            }
            i.playback.status = PlaybackStatus::Error;
            i.playback.error = Some(PlaybackFailure { code, retryable });
        }
        PlaybackEvent::Active
        | PlaybackEvent::Buffering
        | PlaybackEvent::HandoffPresented { .. } => {}
    }
    i.state_sequence = i.state_sequence.saturating_add(1);
}

#[allow(clippy::too_many_arguments)]
fn reconcile_presented_handoff(i: &mut Inner, generation_serial: &AtomicU64) -> PResult<()> {
    if i.pending_terminal.is_some() {
        return Ok(());
    }
    if let Some(PlaybackEvent::HandoffPresented {
        token,
        metadata,
        duration_ms,
        representation,
        selected_quality,
        predecessor_position_ms,
        successor_offset_frames,
        sample_rate,
        seek,
    }) = super::audio::global().presented_handoff(&i.generation_id)
        && i.session.current_occurrence_id.as_deref()
            == Some(token.predecessor_occurrence_id.as_str())
    {
        adopt_presented_handoff(
            i,
            token,
            metadata,
            duration_ms,
            representation,
            selected_quality,
            predecessor_position_ms,
            successor_offset_frames,
            sample_rate,
            seek,
            generation_serial,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn adopt_presented_handoff(
    i: &mut Inner,
    token: super::continuity::HandoffToken,
    metadata: PlaybackTrackMetadata,
    duration_ms: u64,
    representation: String,
    selected_quality: super::model::SelectedPlaybackQuality,
    predecessor_position_ms: u64,
    successor_offset_frames: u64,
    sample_rate: u32,
    seek: SeekCapability,
    generation_serial: &AtomicU64,
) -> PResult<()> {
    if token.instance_id != i.instance_id
        || token.session_id != i.session.session_id
        || token.queue_revision != i.session.queue_revision
        || token.control_epoch != i.control_epoch.load(Ordering::Acquire)
        || token.preparation_generation != generation_serial.load(Ordering::Acquire)
        || i.session.current_occurrence_id.as_deref()
            != Some(token.predecessor_occurrence_id.as_str())
        || metadata.source
            != i.db
                .playback_occurrence(&i.session.session_id, &token.successor_occurrence_id)
                .map_err(storage)?
                .ok_or_else(|| PlaybackError::invalid("INVALID_SESSION", "successor absent"))?
                .source
    {
        return Err(PlaybackError::conflict(
            "GENERATION_CONFLICT",
            "presented handoff was superseded",
        ));
    }
    let mut next = i.session.clone();
    next.current_occurrence_id = Some(token.successor_occurrence_id.clone());
    let successor =
        i.db.playback_occurrence(&i.session.session_id, &token.successor_occurrence_id)
            .map_err(storage)?
            .ok_or_else(|| PlaybackError::invalid("INVALID_SESSION", "successor absent"))?;
    set_current_policy(&i.db, &mut next, Some(&successor));
    next.position_ms = successor_offset_frames.saturating_mul(1000) / u64::from(sample_rate);
    next.state = if i.output_gate.load(Ordering::Acquire) {
        TransportState::Playing
    } else {
        TransportState::Paused
    };
    next.checkpoint_sequence = next
        .checkpoint_sequence
        .checked_add(1)
        .ok_or_else(|| storage(anyhow::anyhow!("checkpoint sequence overflow")))?;
    if let Err(error) = i.db.persist_playback_terminal(
        &next,
        &token.predecessor_occurrence_id,
        "naturalCompletion",
        None,
        predecessor_position_ms,
    ) {
        let mut terminal = terminal_plan(i, "naturalCompletion", PlaybackStatus::Paused);
        terminal.session = next;
        terminal.departed_position_ms = predecessor_position_ms;
        freeze_terminal(i, terminal);
        return Err(storage(error));
    }
    i.session = next;
    i.checkpointed_position_ms = i.session.position_ms;
    i.radio_wait_for_transition = false;
    let committed_reason =
        super::adaptation::AdaptationReason::from_wire_code(selected_quality.reason.as_deref());
    super::adaptation::commit_selection(
        &metadata.source.server_id,
        &selected_quality.representation_id,
        committed_reason,
    );
    i.playback = PlaybackState {
        status: if i.output_gate.load(Ordering::Acquire) {
            PlaybackStatus::Active
        } else {
            PlaybackStatus::Paused
        },
        can_go_next: i
            .db
            .playback_occurrence(&i.session.session_id, &token.successor_occurrence_id)
            .map_err(storage)?
            .and_then(|current| {
                i.db.playback_successor(&i.session.session_id, current.ordinal)
                    .ok()
                    .flatten()
            })
            .is_some(),
        can_go_back: true,
        back_unavailable_reason: None,
        metadata: Some(metadata),
        duration_ms: Some(duration_ms),
        representation: Some(representation.clone()),
        selected_quality: Some(selected_quality),
        seek,
        pending_seek: None,
        seek_outcome: None,
        pending_back: None,
        back_outcome: None,
        error: None,
    };
    if i.playback.can_go_next
        && i.output_gate.load(Ordering::Acquire)
        && let Some(outputs) = i.outputs.as_mut()
    {
        outputs.effect = Some(i.generation_id.clone());
    }
    i.state_sequence = i.state_sequence.saturating_add(1);
    i.dirty = false;
    super::audio::global().acknowledge_handoff(&i.generation_id);
    Ok(())
}

fn complete_occurrence(
    i: &mut Inner,
    position_ms: u64,
    generation_serial: &AtomicU64,
) -> PResult<bool> {
    let occurrence_id = i.session.current_occurrence_id.clone().ok_or_else(|| {
        PlaybackError::invalid("INVALID_SESSION", "completed occurrence is absent")
    })?;
    let current =
        i.db.playback_occurrence(&i.session.session_id, &occurrence_id)
            .map_err(storage)?
            .ok_or_else(|| {
                PlaybackError::invalid("INVALID_SESSION", "completed occurrence is absent")
            })?;
    let successor =
        i.db.playback_successor(&i.session.session_id, current.ordinal)
            .map_err(storage)?;
    let mut terminal = terminal_plan(i, "naturalCompletion", PlaybackStatus::Completed);
    terminal.departed_position_ms = position_ms;
    terminal.session.position_ms = position_ms;
    terminal.session.state = TransportState::Paused;
    let advances = successor.is_some();
    let was_audible = matches!(
        i.session.state,
        TransportState::Playing | TransportState::Buffering
    ) || matches!(
        i.playback.status,
        PlaybackStatus::Active | PlaybackStatus::Loading
    );
    if let Some(successor) = successor {
        let resume = matches!(
            i.session.state,
            TransportState::Playing | TransportState::Buffering
        ) || matches!(
            i.playback.status,
            PlaybackStatus::Active | PlaybackStatus::Loading
        );
        terminal.session.current_occurrence_id = Some(successor.occurrence_id);
        terminal.session.position_ms = 0;
        terminal.session.state = if resume {
            TransportState::Buffering
        } else {
            TransportState::Paused
        };
        terminal.status = if resume {
            PlaybackStatus::Loading
        } else {
            PlaybackStatus::Paused
        };
    }
    if let Some(radio) = terminal.session.radio.as_mut()
        && matches!(
            radio.reason.as_deref(),
            Some("radio.cyclePending" | "radio.exhausted")
        )
    {
        radio.status = super::radio::RadioStatus::Ready;
        radio.reason = None;
    }
    commit_terminal(i, terminal, generation_serial, false)?;
    i.radio_wait_for_transition = false;
    if !advances && i.session.queue_kind == QueueKind::Radio {
        i.radio_resume_after_refill = was_audible;
    }
    if advances
        && i.output_gate.load(Ordering::Acquire)
        && let Some(outputs) = i.outputs.as_mut()
    {
        outputs.effect = Some(i.generation_id.clone());
    }
    Ok(advances)
}

fn terminal_plan(i: &Inner, outcome: &'static str, status: PlaybackStatus) -> PendingTerminal {
    PendingTerminal {
        instance_id: i.instance_id.clone(),
        generation_id: i.generation_id.clone(),
        occurrence_id: i
            .session
            .current_occurrence_id
            .clone()
            .expect("terminal current occurrence"),
        departed_position_ms: i.session.position_ms,
        session: i.session.clone(),
        outcome,
        status,
        failure: None,
        resolve_successor: false,
        preserve_existing_outcome: false,
    }
}

/// Persist all parts of a terminal transition before publishing or starting its
/// successor. A failed write retains exactly one immutable, identity-fenced plan.
fn commit_terminal(
    i: &mut Inner,
    mut terminal: PendingTerminal,
    generation_serial: &AtomicU64,
    recovery: bool,
) -> PResult<SessionSnapshot> {
    if terminal.instance_id != i.instance_id
        || terminal.session.session_id != i.session.session_id
        || terminal.session.queue_revision != i.session.queue_revision
        || terminal.generation_id != i.generation_id
        || i.session.current_occurrence_id.as_deref() != Some(&terminal.occurrence_id)
    {
        i.pending_terminal = None;
        return Err(PlaybackError::conflict(
            "GENERATION_CONFLICT",
            "terminal recovery was superseded",
        ));
    }
    if terminal.resolve_successor {
        let successor = i
            .db
            .playback_occurrence(&i.session.session_id, &terminal.occurrence_id)
            .and_then(|current| current.ok_or_else(|| anyhow::anyhow!("current occurrence absent")))
            .and_then(|current| {
                i.db.playback_successor(&i.session.session_id, current.ordinal)
            });
        match successor {
            Ok(Some(next)) => {
                terminal.session.current_occurrence_id = Some(next.occurrence_id);
                terminal.session.position_ms = 0;
                terminal.status = PlaybackStatus::Paused;
            }
            Ok(None) => {}
            Err(error) => {
                freeze_terminal(i, terminal);
                return Err(storage(error));
            }
        }
        terminal.resolve_successor = false;
    }
    let sequence = i
        .state_sequence
        .checked_add(1)
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or_else(|| storage(anyhow::anyhow!("state sequence overflow")))?;
    terminal.session.checkpoint_sequence = i
        .session
        .checkpoint_sequence
        .checked_add(1)
        .filter(|n| *n <= i64::MAX as u64)
        .ok_or_else(|| storage(anyhow::anyhow!("checkpoint sequence overflow")))?;
    if recovery {
        terminal.session.state = TransportState::Paused;
        if terminal.status == PlaybackStatus::Loading {
            terminal.status = PlaybackStatus::Paused;
        }
    }
    // Resolve response data before committing: a later projection failure must
    // never turn a durable transition into an apparent rejected command.
    let projection = (|| -> PResult<SessionSnapshot> {
        let mut response = snapshot(i)?;
        response.current = terminal
            .session
            .current_occurrence_id
            .as_deref()
            .map(|id| {
                i.db.playback_occurrence(&i.session.session_id, id)
                    .map_err(storage)
            })
            .transpose()?
            .flatten();
        if let Some(current) = response.current.as_mut() {
            current.availability = availability(&i.db, &current.source.server_id)?;
        }
        response.main_current = response.current.clone();
        if terminal.session.current_occurrence_id != i.session.current_occurrence_id {
            set_current_policy(&i.db, &mut terminal.session, response.current.as_ref());
        }
        // The projection began with the predecessor snapshot. Transport effects
        // must use the destination occurrence's frozen policy after the commit.
        response.gain_bits = terminal.session.current_gain_bits;
        response.qualified_suffix = terminal.session.current_qualified_suffix.clone();
        response.playback.can_go_next = if let Some(current) = response.current.as_ref() {
            i.db.playback_successor(&i.session.session_id, current.ordinal)
                .map_err(storage)?
                .is_some()
        } else {
            false
        };
        Ok(response)
    })();
    let mut response = match projection {
        Ok(response) => response,
        Err(error) => {
            freeze_terminal(i, terminal);
            return Err(error);
        }
    };
    let persisted = if terminal.preserve_existing_outcome {
        i.db.persist_playback_departure(&terminal.session, &terminal.occurrence_id)
    } else {
        i.db.persist_playback_terminal(
            &terminal.session,
            &terminal.occurrence_id,
            terminal.outcome,
            terminal.failure.as_ref().map(|f| f.code.as_str()),
            terminal.departed_position_ms,
        )
    };
    if let Err(error) = persisted {
        freeze_terminal(i, terminal);
        return Err(storage(error));
    }
    if !terminal.preserve_existing_outcome
        && let Some(mut evidence) = i.reporting_main.take()
    {
        if evidence.session_id == i.session.session_id
            && evidence.occurrence_id == terminal.occurrence_id
        {
            evidence.freeze(
                i.playback.duration_ms,
                live_terminal_reason(terminal.outcome),
            );
            // The intent is committed before any worker can send it. A journal
            // failure is reported separately and never reverses audio state.
            record_or_note_live_report(i, &evidence);
        } else {
            i.reporting_main = Some(evidence);
        }
    }
    let changed = terminal.session.current_occurrence_id != i.session.current_occurrence_id;
    if changed || recovery {
        i.control_epoch.fetch_add(1, Ordering::AcqRel);
        generation_serial.fetch_add(1, Ordering::AcqRel);
        super::audio::global().control(ControlAction::Stop);
        i.generation_id = Uuid::new_v4().to_string();
    }
    if changed {
        i.playback = PlaybackState::default();
    }
    i.session = terminal.session;
    i.radio_wait_for_transition = false;
    i.playback.status = terminal.status;
    i.playback.error = terminal.failure;
    i.output_gate.store(
        i.session.state == TransportState::Buffering,
        Ordering::Release,
    );
    i.pending_terminal = None;
    i.state_sequence = sequence;
    i.dirty = false;
    i.checkpointed_position_ms = i.session.position_ms;
    i.persistence = Status {
        status: "ok".into(),
        code: None,
    };
    response.generation_id = i.generation_id.clone();
    response.state_sequence = i.state_sequence.to_string();
    response.state = i.session.state;
    response.position_ms = i.session.position_ms;
    response.checkpointed_position_ms = i.checkpointed_position_ms;
    response.persistence = i.persistence.clone();
    let can_go_next = response.playback.can_go_next;
    response.playback = i.playback.clone();
    response.playback.can_go_next = can_go_next;
    response.output = i.output.clone();
    response.resume_epoch = i.control_epoch.load(Ordering::Acquire);
    response.seek_epoch = response.resume_epoch;
    Ok(response)
}

fn live_terminal_reason(outcome: &str) -> TerminalReason {
    match outcome {
        "naturalCompletion" => TerminalReason::NaturalEnd,
        "explicitSkip" | "restarted" | "backNavigation" => TerminalReason::Skip,
        "stopped" => TerminalReason::Stop,
        "returned" => TerminalReason::Return,
        "replaced" | "superseded" => TerminalReason::Replacement,
        "technicalFailure" => TerminalReason::TechnicalFailure,
        "outputLoss" => TerminalReason::OutputLoss,
        _ => TerminalReason::Shutdown,
    }
}

fn freeze_terminal(i: &mut Inner, terminal: PendingTerminal) {
    i.pending_terminal = Some(terminal);
    i.control_epoch.fetch_add(1, Ordering::AcqRel);
    i.output_gate.store(false, Ordering::Release);
    super::audio::global().control(ControlAction::Stop);
    output_selection::finish_output_preparation(i);
    i.session.state = TransportState::Paused;
    i.playback.status = PlaybackStatus::Error;
    i.playback.error = Some(PlaybackFailure {
        code: "PERSISTENCE_FAILED".into(),
        retryable: true,
    });
    i.persistence = Status {
        status: "error".into(),
        code: Some("PERSISTENCE_FAILED".into()),
    };
    i.state_sequence = i.state_sequence.saturating_add(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct OwnerThreadCleanup(PlaybackSession);

    impl Drop for OwnerThreadCleanup {
        fn drop(&mut self) {
            if let Err(error) = self.0.stop_and_join() {
                if !std::thread::panicking() {
                    panic!("test playback owner did not stop: {error:?}");
                }
            }
        }
    }

    fn params(s: &SessionSnapshot, op: SessionOperation) -> ApplySessionParams {
        ApplySessionParams {
            schema_version: 1,
            instance_id: s.instance_id.clone(),
            session_id: s.session_id.clone(),
            command_id: Uuid::new_v4().to_string(),
            expected_queue_revision: s.queue_revision.clone(),
            operation: op,
        }
    }
    fn queued() -> (Arc<Database>, PlaybackSession, SessionSnapshot) {
        let db = Arc::new(Database::memory().unwrap());
        let p = PlaybackSession::restore(db.clone(), "owner".into());
        let s = p.snapshot().unwrap();
        p.apply(params(
            &s,
            SessionOperation::ReplaceQueue {
                sources: vec![TrackSource {
                    server_id: "offline".into(),
                    track_id: "track".into(),
                }],
            },
        ))
        .unwrap();
        let s = p.snapshot().unwrap();
        (db, p, s)
    }

    fn enable_retry_output(p: &PlaybackSession, dir: &std::path::Path) {
        let preference = super::super::config::OutputPreference {
            backend: "coreaudio".into(),
            stable_id: "retry-test".into(),
            display_name: "Retry output".into(),
            identity_properties: Default::default(),
        };
        let endpoint = super::super::devices::OutputDescriptor {
            output_id: super::super::devices::output_id(&preference),
            display_name: preference.display_name.clone(),
            detail: String::new(),
            backend: preference.backend.clone(),
            available: true,
            is_default: false,
            identity_confidence: "verified".into(),
            is_virtual: false,
            preference: Some(preference),
        };
        let discovered = endpoint.clone();
        p.enable_outputs_with(dir.join("playback.json"), move || {
            super::super::devices::Discovery {
                outputs: vec![discovered.clone()],
                error: None,
            }
        });
        let mut i = p.inner.lock().unwrap();
        i.output.selected = Some(endpoint);
        i.session.state = TransportState::Playing;
        i.playback.status = PlaybackStatus::Active;
        i.output_gate.store(true, Ordering::Release);
    }

    #[test]
    fn playback_decode_failure_emits_fresh_source_effect_at_latest_position() {
        let (_, p, original) = queued();
        let _cleanup = OwnerThreadCleanup(p.clone());
        let dir = tempfile::tempdir().unwrap();
        enable_retry_output(&p, dir.path());
        let occurrence = original.current.as_ref().unwrap().occurrence_id.clone();
        p.report_progress(&original.generation_id, &occurrence, 1, 23_456)
            .unwrap();
        p.publish_event(
            original.generation_id.clone(),
            PlaybackEvent::Failed {
                code: "DECODE_FAILED".into(),
                retryable: true,
            },
        );
        let recovering = p.snapshot().unwrap();
        assert_eq!(recovering.playback.status, PlaybackStatus::Loading);
        assert_eq!(recovering.position_ms, 23_456);
        assert_ne!(recovering.generation_id, original.generation_id);
        let effect = p
            .take_output_effect()
            .expect("retry must reopen the source");
        assert_eq!(effect.position_ms, 23_456);
        assert_eq!(effect.current, original.current);
        assert_eq!(effect.generation_id, recovering.generation_id);
        // A late event from the retired decoder cannot interrupt recovery.
        p.publish_event(
            original.generation_id,
            PlaybackEvent::Failed {
                code: "DECODE_FAILED".into(),
                retryable: true,
            },
        );
        p.publish_event(recovering.generation_id, PlaybackEvent::Active);
        assert_eq!(
            p.snapshot().unwrap().playback.status,
            PlaybackStatus::Active
        );
    }

    #[test]
    fn playback_retry_delays_preserve_position_and_exhaust_budget() {
        let (_db, p, original) = queued();
        let _cleanup = OwnerThreadCleanup(p.clone());
        let dir = tempfile::tempdir().unwrap();
        enable_retry_output(&p, dir.path());
        let mut now = Instant::now();
        let generation;
        {
            let mut i = p.inner.lock().unwrap();
            // Progress has arrived since the owner's last periodic sample.
            p.ingress.lock().unwrap().pending = Some((1, 12_345));
            for delay in [0, 100, 200, 500, 1_000, 2_000, 4_000] {
                let old_generation = i.generation_id.clone();
                assert!(retry::schedule(
                    &mut i,
                    &p.ingress,
                    &p.generation_serial,
                    "DECODE_FAILED",
                    now
                ));
                assert_ne!(i.generation_id, old_generation);
                assert_eq!(i.session.position_ms, 12_345);
                assert_eq!(
                    i.session.current_occurrence_id.as_deref(),
                    Some(original.current.as_ref().unwrap().occurrence_id.as_str())
                );
                assert_eq!(i.playback.status, PlaybackStatus::Loading);
                assert!(i.playback.error.is_none());
                if delay > 0 {
                    retry::dispatch_due(&mut i, now + Duration::from_millis(delay - 1), false);
                    assert!(i.outputs.as_ref().unwrap().effect.is_none());
                    assert!(!i.output_gate.load(Ordering::Acquire));
                }
                now += Duration::from_millis(delay);
                retry::dispatch_due(&mut i, now, false);
                assert_eq!(
                    i.outputs.as_mut().unwrap().effect.take(),
                    Some(i.generation_id.clone())
                );
                assert!(i.output_gate.load(Ordering::Acquire));
                reset_ingress(&i, &p.ingress);
                // Briefly becoming active must not replenish the retry budget.
                apply_playback_event(&mut i, PlaybackEvent::Active);
            }
            assert!(!retry::schedule(
                &mut i,
                &p.ingress,
                &p.generation_serial,
                "DECODE_FAILED",
                now
            ));
            generation = i.generation_id.clone();
        }
        p.publish_event(
            generation,
            PlaybackEvent::Failed {
                code: "DECODE_FAILED".into(),
                retryable: true,
            },
        );
        let failed = p.snapshot().unwrap();
        assert_eq!(failed.playback.status, PlaybackStatus::Error);
        assert_eq!(failed.playback.error.unwrap().code, "DECODE_FAILED");
        assert_eq!(failed.position_ms, 12_345);
    }

    #[test]
    fn playback_retry_is_cancelled_by_pause_stop_replacement_and_shutdown() {
        for delayed in [false, true] {
            for action in ["pause", "stop", "replace", "shutdown"] {
                let (_, p, _) = queued();
                let _cleanup = OwnerThreadCleanup(p.clone());
                let dir = tempfile::tempdir().unwrap();
                enable_retry_output(&p, dir.path());
                {
                    let mut i = p.inner.lock().unwrap();
                    // Cover both queued immediate effects and pending backoff timers.
                    assert!(retry::schedule(
                        &mut i,
                        &p.ingress,
                        &p.generation_serial,
                        "DECODE_FAILED",
                        Instant::now()
                    ));
                    if delayed {
                        assert!(retry::schedule(
                            &mut i,
                            &p.ingress,
                            &p.generation_serial,
                            "DECODE_FAILED",
                            Instant::now()
                        ));
                    }
                }
                let before = p.snapshot().unwrap();
                match action {
                    "pause" | "stop" => {
                        p.control_with_guard(
                            transport(
                                &before,
                                if action == "pause" {
                                    ControlAction::Pause
                                } else {
                                    ControlAction::Stop
                                },
                            ),
                            None,
                        )
                        .unwrap();
                    }
                    "replace" => {
                        p.apply(params(
                            &before,
                            SessionOperation::ReplaceQueue {
                                sources: vec![TrackSource {
                                    server_id: "offline".into(),
                                    track_id: "other".into(),
                                }],
                            },
                        ))
                        .unwrap();
                    }
                    _ => {
                        p.shutdown_checkpoint().unwrap();
                    }
                }
                assert!(
                    p.take_output_effect().is_none(),
                    "{action} left a retry effect"
                );
                let mut i = p.inner.lock().unwrap();
                retry::dispatch_due(
                    &mut i,
                    Instant::now() + Duration::from_secs(10),
                    p.is_fenced(),
                );
                assert!(i.retry.is_none(), "{action} left a retry timer");
            }
        }
    }

    #[test]
    fn playback_retry_budget_recovers_only_after_forward_progress() {
        let (_, p, _) = queued();
        let _cleanup = OwnerThreadCleanup(p.clone());
        let dir = tempfile::tempdir().unwrap();
        enable_retry_output(&p, dir.path());
        let mut i = p.inner.lock().unwrap();
        let now = Instant::now();
        for _ in 0..7 {
            assert!(retry::schedule(
                &mut i,
                &p.ingress,
                &p.generation_serial,
                "SOURCE_UNAVAILABLE",
                now
            ));
        }
        assert!(!retry::schedule(
            &mut i,
            &p.ingress,
            &p.generation_serial,
            "SOURCE_UNAVAILABLE",
            now
        ));
        i.session.position_ms += 10_000;
        assert!(retry::schedule(
            &mut i,
            &p.ingress,
            &p.generation_serial,
            "DECODE_FAILED",
            now
        ));
        // A replenished budget starts with an immediate retry.
        assert!(i.outputs.as_ref().unwrap().effect.is_some());
        assert!(!retry::schedule(
            &mut i,
            &p.ingress,
            &p.generation_serial,
            "OUTPUT_LOST",
            now
        ));
        assert!(!retry::schedule(
            &mut i,
            &p.ingress,
            &p.generation_serial,
            "PLAYBACK_UNSUPPORTED",
            now
        ));
    }

    #[test]
    fn feedback_owner_freezes_source_and_rejects_stale_occurrence_without_transport_effects() {
        use super::super::feedback::*;
        use crate::providers::feedback::*;
        let (db, p, s) = queued();
        let _cleanup = OwnerThreadCleanup(p.clone());
        let query = FeedbackQuery {
            schema_version: 1,
            expected_session_id: s.session_id.clone(),
            occurrence_id: s.current.as_ref().unwrap().occurrence_id.clone(),
        };
        let frozen = p.feedback_target(query.clone()).unwrap();
        let make_write = || FeedbackWrite {
            schema_version: 1,
            expected_session_id: query.expected_session_id.clone(),
            occurrence_id: query.occurrence_id.clone(),
            operation_id: Uuid::new_v4().to_string(),
            value: Preference::Like,
        };
        let verified = ProviderFeedback {
            capabilities: FeedbackCapabilities::ratings(),
            value: Preference::Neutral,
            account_scope: "account".into(),
        };
        let row = p
            .accept_feedback(frozen.clone(), verified.clone(), make_write(), None)
            .unwrap();
        assert_eq!(row.target.source, s.current.as_ref().unwrap().source);
        let after = p.snapshot().unwrap();
        assert_eq!(after.queue_revision, s.queue_revision);
        assert_eq!(after.generation_id, s.generation_id);
        assert_eq!(after.state, s.state);
        assert!(db.list_live_reports(&s.session_id, 50).unwrap().is_empty());
        p.apply(params(
            &s,
            SessionOperation::PlayTrack {
                source: TrackSource {
                    server_id: "other-server".into(),
                    track_id: "track".into(),
                },
            },
        ))
        .unwrap();
        assert_eq!(
            p.accept_feedback(frozen, verified, make_write(), None)
                .unwrap_err()
                .code,
            "STALE_FEEDBACK_OCCURRENCE"
        );
        assert!(
            db.latest_feedback(
                &TrackSource {
                    server_id: "other-server".into(),
                    track_id: "track".into()
                },
                "account"
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn feedback_rejection_survives_journal_failure_and_like_reverses_only_the_same_occurrence() {
        use super::super::feedback::*;
        use crate::providers::feedback::*;
        let (db, p, s) = queued();
        let _cleanup = OwnerThreadCleanup(p.clone());
        let current = s.current.as_ref().unwrap().occurrence_id.clone();
        let submit = |value| {
            let query = FeedbackQuery {
                schema_version: 1,
                expected_session_id: s.session_id.clone(),
                occurrence_id: current.clone(),
            };
            let frozen = p.feedback_target(query).unwrap();
            p.accept_feedback(
                frozen,
                ProviderFeedback {
                    capabilities: FeedbackCapabilities::ratings(),
                    value: Preference::Neutral,
                    account_scope: "account".into(),
                },
                FeedbackWrite {
                    schema_version: 1,
                    expected_session_id: s.session_id.clone(),
                    occurrence_id: current.clone(),
                    operation_id: Uuid::new_v4().to_string(),
                    value,
                },
                None,
            )
            .unwrap()
        };
        db.conn.lock().unwrap().execute_batch("CREATE TRIGGER reject_feedback_journal BEFORE INSERT ON playback_feedback BEGIN SELECT RAISE(ABORT,'test'); END").unwrap();
        assert_eq!(
            submit(Preference::Dislike).status,
            FeedbackOperationStatus::Failed
        );
        assert_eq!(
            db.rejected_playback_occurrences(&s.session_id).unwrap(),
            vec![current.clone()]
        );
        assert_eq!(p.snapshot().unwrap().queue_revision, s.queue_revision);
        assert!(db.list_live_reports(&s.session_id, 50).unwrap().is_empty());
        assert_eq!(
            submit(Preference::Like).status,
            FeedbackOperationStatus::Failed
        );
        assert!(
            db.rejected_playback_occurrences(&s.session_id)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn feedback_preview_rejection_is_separate_from_main_and_survives_paused_restore() {
        use super::super::feedback::*;
        use crate::providers::feedback::*;
        let (db, p, main) = queued();
        let preview = p
            .preview_with_guard(preview_params(&main, "track"), None)
            .unwrap();
        let id = preview.current.as_ref().unwrap().occurrence_id.clone();
        let query = FeedbackQuery {
            schema_version: 1,
            expected_session_id: preview.session_id.clone(),
            occurrence_id: id.clone(),
        };
        let frozen = p.feedback_target(query).unwrap();
        p.accept_feedback(
            frozen,
            ProviderFeedback {
                capabilities: FeedbackCapabilities::ratings(),
                value: Preference::Neutral,
                account_scope: "account".into(),
            },
            FeedbackWrite {
                schema_version: 1,
                expected_session_id: preview.session_id.clone(),
                occurrence_id: id.clone(),
                operation_id: Uuid::new_v4().to_string(),
                value: Preference::Dislike,
            },
            None,
        )
        .unwrap();
        assert_eq!(
            db.rejected_playback_occurrences(&main.session_id).unwrap(),
            vec![id.clone()]
        );
        assert_ne!(id, main.current.as_ref().unwrap().occurrence_id);
        assert_eq!(p.snapshot().unwrap().main_current, preview.main_current);
        p.shutdown_checkpoint().unwrap();
        p.stop_and_join().unwrap();
        let restored = PlaybackSession::restore(db.clone(), "restored".into());
        let state = restored.snapshot().unwrap();
        assert_eq!(state.session_id, main.session_id);
        assert_eq!(state.state, TransportState::Paused);
        assert_eq!(
            db.rejected_playback_occurrences(&main.session_id).unwrap(),
            vec![id.clone()]
        );
        restored
            .apply(params(
                &state,
                SessionOperation::ReplaceQueue {
                    sources: vec![TrackSource {
                        server_id: "offline".into(),
                        track_id: "track".into(),
                    }],
                },
            ))
            .unwrap();
        assert_eq!(
            db.rejected_playback_occurrences(&main.session_id).unwrap(),
            vec![id]
        );
        restored.stop_and_join().unwrap();
        // Queue replacement retains the logical session. Actual session replacement expires its dispositions.
        db.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE playback_sessions SET session_id=?1",
                [Uuid::new_v4().to_string()],
            )
            .unwrap();
        assert!(
            db.rejected_playback_occurrences(&main.session_id)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn feedback_duplicate_occurrence_and_replayed_operation_cannot_reverse_a_later_choice() {
        use super::super::feedback::*;
        use crate::providers::feedback::*;
        let (db, p, main) = queued();
        let _cleanup = OwnerThreadCleanup(p.clone());
        let submit = |state: &SessionSnapshot, value, id: String| {
            let query = FeedbackQuery {
                schema_version: 1,
                expected_session_id: state.session_id.clone(),
                occurrence_id: state.current.as_ref().unwrap().occurrence_id.clone(),
            };
            let target = p.feedback_target(query.clone()).unwrap();
            p.accept_feedback(
                target,
                ProviderFeedback {
                    capabilities: FeedbackCapabilities::ratings(),
                    value: Preference::Neutral,
                    account_scope: "account".into(),
                },
                FeedbackWrite {
                    schema_version: 1,
                    expected_session_id: query.expected_session_id,
                    occurrence_id: query.occurrence_id,
                    operation_id: id,
                    value,
                },
                None,
            )
            .unwrap()
        };
        let first_id = Uuid::new_v4().to_string();
        submit(&main, Preference::Dislike, first_id.clone());
        submit(&main, Preference::Like, Uuid::new_v4().to_string());
        submit(&main, Preference::Dislike, first_id);
        assert!(
            db.rejected_playback_occurrences(&main.session_id)
                .unwrap()
                .is_empty()
        );
        submit(&main, Preference::Dislike, Uuid::new_v4().to_string());
        submit(&main, Preference::Neutral, Uuid::new_v4().to_string());
        let preview = p
            .preview_with_guard(preview_params(&main, "track"), None)
            .unwrap();
        assert_eq!(
            preview.current.as_ref().unwrap().source.track_id,
            main.current.as_ref().unwrap().source.track_id
        );
        submit(&preview, Preference::Like, Uuid::new_v4().to_string());
        assert_eq!(
            db.rejected_playback_occurrences(&main.session_id).unwrap(),
            vec![main.current.as_ref().unwrap().occurrence_id.clone()]
        );
        assert_eq!(p.snapshot().unwrap().generation_id, preview.generation_id);
        assert_eq!(p.snapshot().unwrap().queue_revision, preview.queue_revision);
        assert!(
            db.list_live_reports(&main.session_id, 50)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn feedback_rejection_is_bound_to_the_radio_logical_session() {
        use super::super::feedback::*;
        use crate::providers::feedback::*;
        let (db, p, main) = queued();
        let _cleanup = OwnerThreadCleanup(p.clone());
        let radio_op = || SessionOperation::StartRadio {
            source: TrackSource {
                server_id: "offline".into(),
                track_id: "track".into(),
            },
            center: None,
            settings: None,
            recording: None,
        };
        p.apply(params(&main, radio_op())).unwrap();
        let state = p.snapshot().unwrap();
        let query = FeedbackQuery {
            schema_version: 1,
            expected_session_id: state.session_id.clone(),
            occurrence_id: state.current.as_ref().unwrap().occurrence_id.clone(),
        };
        let frozen = p.feedback_target(query.clone()).unwrap();
        assert_eq!(
            frozen.logical_session_id,
            state.radio.as_ref().unwrap().logical_id
        );
        p.accept_feedback(
            frozen,
            ProviderFeedback {
                capabilities: FeedbackCapabilities::ratings(),
                value: Preference::Neutral,
                account_scope: "account".into(),
            },
            FeedbackWrite {
                schema_version: 1,
                expected_session_id: state.session_id.clone(),
                occurrence_id: query.occurrence_id,
                operation_id: Uuid::new_v4().to_string(),
                value: Preference::Dislike,
            },
            None,
        )
        .unwrap();
        assert_eq!(
            db.rejected_playback_occurrences(&state.session_id)
                .unwrap()
                .len(),
            1
        );
        p.apply(params(&state, radio_op())).unwrap();
        assert!(
            db.rejected_playback_occurrences(&state.session_id)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn progress_is_nonblocking_coalesced_monotonic_and_ordered() {
        let (db, p, s) = queued();
        let id = &s.current.as_ref().unwrap().occurrence_id;
        let mut i = p.inner.lock().unwrap();
        let connection = db.conn.lock().unwrap();
        // Holding both owner/storage locks must not block the producer.
        p.report_progress(&s.generation_id, id, 1, 1000).unwrap();
        p.report_progress(&s.generation_id, id, 2, 2000).unwrap();
        assert!(p.report_progress(&s.generation_id, id, 3, 1500).is_err());
        assert!(p.report_progress(&s.generation_id, id, 2, 3000).is_err());
        let start = Instant::now();
        let mut last = start;
        sample_progress_if_due(
            &mut i,
            &p.ingress,
            &mut last,
            start + Duration::from_millis(249),
        )
        .unwrap();
        assert_eq!(i.session.position_ms, 0);
        sample_progress_if_due(
            &mut i,
            &p.ingress,
            &mut last,
            start + Duration::from_millis(250),
        )
        .unwrap();
        assert_eq!(i.session.position_ms, 2000);
        assert_eq!(
            i.state_sequence.to_string(),
            (s.state_sequence.parse::<u64>().unwrap() + 1).to_string()
        );
        assert_eq!(i.session.queue_revision.to_string(), s.queue_revision);
        p.report_progress(&s.generation_id, id, 3, 3000).unwrap();
        sample_progress_if_due(
            &mut i,
            &p.ingress,
            &mut last,
            start + Duration::from_millis(499),
        )
        .unwrap();
        assert_eq!(i.session.position_ms, 2000);
        drop(connection);
        drop(i);
        p.shutdown_checkpoint().unwrap();
        assert_eq!(p.snapshot().unwrap().position_ms, 3000);
        assert!(p.report_progress(&s.generation_id, id, 4, 4000).is_err());
        assert!(p.apply(params(&s, SessionOperation::Clear)).is_err());
        p.stop_and_join().unwrap();
        assert_eq!(
            db.load_playback_session().unwrap().unwrap().position_ms,
            3000
        );
    }

    #[test]
    fn delayed_admitted_command_cannot_commit_after_shutdown_snapshot() {
        let (db, p, s) = queued();
        let operations = crate::sync::SyncOperationManager::new();
        let guard = operations.try_admit_mutation().unwrap();
        let command = params(&s, SessionOperation::Clear);
        p.shutdown_checkpoint().unwrap();
        // Simulates spawn_blocking starting after the shutdown mailbox drain.
        assert_eq!(
            p.apply_with_guard(command, Some(guard)).unwrap_err().code,
            "DAEMON_STOPPED"
        );
        assert_eq!(
            db.load_playback_session()
                .unwrap()
                .unwrap()
                .queue_revision
                .to_string(),
            s.queue_revision
        );
        p.stop_and_join().unwrap();
    }

    #[test]
    fn invalid_stored_state_is_rejected_on_startup_and_retry_without_writes() {
        for sql in [
            "UPDATE playback_sessions SET transport_state='idle'",
            "UPDATE playback_sessions SET position_ms=9007199254740992",
            "PRAGMA ignore_check_constraints=ON; UPDATE playback_sessions SET queue_revision=-1",
            "PRAGMA ignore_check_constraints=ON; UPDATE playback_sessions SET checkpoint_sequence=-1",
            "UPDATE playback_sessions SET session_id='bad'; UPDATE playback_occurrences SET session_id='bad'",
            "DELETE FROM playback_occurrences; UPDATE playback_sessions SET current_occurrence_id=NULL,position_ms=0,transport_state='playing'",
        ] {
            let (db, p, _) = queued();
            p.stop_and_join().unwrap();
            db.conn.lock().unwrap().execute_batch(sql).unwrap();
            let before = db.conn.lock().unwrap().total_changes();
            let restored = PlaybackSession::restore(db.clone(), "new-owner".into());
            assert_eq!(
                restored.snapshot().unwrap().restoration.status,
                "error",
                "{sql}"
            );
            assert!(restored.retry_restore().is_err(), "{sql}");
            restored.final_checkpoint().unwrap();
            assert_eq!(
                db.conn.lock().unwrap().total_changes(),
                before,
                "invalid evidence changed: {sql}"
            );
            restored.stop_and_join().unwrap();
        }
    }

    #[test]
    fn unsupported_schema_without_occurrence_table_has_readable_diagnostics() {
        let db = Arc::new(Database::memory().unwrap());
        db.init_playback().unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute_batch("UPDATE playback_schema SET version=99; DROP TABLE playback_occurrences")
            .unwrap();
        let p = PlaybackSession::restore(db.clone(), "owner".into());
        let s = p.snapshot().unwrap();
        assert_eq!(
            s.restoration.code.as_deref(),
            Some("UNSUPPORTED_PLAYBACK_VERSION")
        );
        assert!(s.occurrences.is_empty());
        assert_eq!(p.health().restoration.status, "error");
        p.shutdown_checkpoint().unwrap();
        assert_eq!(
            db.conn
                .lock()
                .unwrap()
                .query_row("SELECT version FROM playback_schema", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            99
        );
        p.stop_and_join().unwrap();
    }

    #[test]
    fn transient_initial_insert_failure_can_be_retried_but_orphans_are_preserved() {
        let db = Arc::new(Database::memory().unwrap());
        db.init_playback().unwrap();
        db.conn.lock().unwrap().execute_batch("CREATE TRIGGER fail_initial BEFORE INSERT ON playback_sessions BEGIN SELECT RAISE(ABORT,'test'); END").unwrap();
        let p = PlaybackSession::restore(db.clone(), "owner".into());
        assert_eq!(p.snapshot().unwrap().restoration.status, "error");
        db.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_initial")
            .unwrap();
        assert_eq!(p.retry_restore().unwrap().restoration.status, "ok");
        p.stop_and_join().unwrap();
        let (db, p, _) = queued();
        p.stop_and_join().unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute_batch("DELETE FROM playback_sessions")
            .unwrap();
        let restored = PlaybackSession::restore(db.clone(), "new-owner".into());
        assert_eq!(restored.snapshot().unwrap().restoration.status, "error");
        assert!(restored.retry_restore().is_err());
        assert_eq!(
            db.conn
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM playback_occurrences", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        restored.stop_and_join().unwrap();
    }

    #[test]
    fn failed_restore_response_does_not_publish_partial_live_state() {
        let (db, p, _) = queued();
        p.stop_and_join().unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute_batch("UPDATE playback_schema SET version=99")
            .unwrap();
        let restored = PlaybackSession::restore(db.clone(), "new-owner".into());
        assert_eq!(restored.health().restoration.status, "error");
        db.conn.lock().unwrap().execute_batch("UPDATE playback_schema SET version=1; ALTER TABLE server_config RENAME TO unavailable_servers").unwrap();
        assert!(restored.retry_restore().is_err());
        assert_eq!(restored.health().restoration.status, "error");
        db.conn
            .lock()
            .unwrap()
            .execute_batch("ALTER TABLE unavailable_servers RENAME TO server_config")
            .unwrap();
        let s = restored.retry_restore().unwrap();
        restored
            .report_progress(&s.generation_id, &s.current.unwrap().occurrence_id, 1, 1000)
            .unwrap();
        restored.shutdown_checkpoint().unwrap();
        restored.stop_and_join().unwrap();
        assert_eq!(
            db.load_playback_session().unwrap().unwrap().position_ms,
            1000
        );
    }

    #[test]
    fn failed_availability_lookup_never_reports_failure_after_committing_an_append() {
        let (db, p, s) = queued();
        db.conn
            .lock()
            .unwrap()
            .execute_batch("ALTER TABLE server_config RENAME TO unavailable_servers")
            .unwrap();
        let operation = SessionOperation::AppendQueue {
            sources: vec![TrackSource {
                server_id: "s".into(),
                track_id: "t".into(),
            }],
        };
        assert_eq!(
            p.apply(params(&s, operation.clone())).unwrap_err().code,
            "PERSISTENCE_FAILED"
        );
        assert_eq!(db.playback_count(&s.session_id).unwrap(), 1);
        assert_eq!(
            db.load_playback_session()
                .unwrap()
                .unwrap()
                .queue_revision
                .to_string(),
            s.queue_revision
        );
        db.conn
            .lock()
            .unwrap()
            .execute_batch("ALTER TABLE unavailable_servers RENAME TO server_config")
            .unwrap();
        p.apply(params(&s, operation)).unwrap();
        assert_eq!(db.playback_count(&s.session_id).unwrap(), 2);
        p.stop_and_join().unwrap();
    }

    #[test]
    fn structural_success_clears_checkpoint_failure_and_replay_returns_current_metadata() {
        let (db, p, s) = queued();
        p.report_progress(
            &s.generation_id,
            &s.current.as_ref().unwrap().occurrence_id,
            1,
            1000,
        )
        .unwrap();
        db.conn.lock().unwrap().execute_batch("CREATE TRIGGER fail_position BEFORE UPDATE OF position_ms ON playback_sessions BEGIN SELECT RAISE(ABORT,'test'); END").unwrap();
        assert!(p.final_checkpoint().is_err());
        assert!(p.retry_restore().is_err());
        db.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_position")
            .unwrap();
        let command = params(
            &s,
            SessionOperation::AppendQueue {
                sources: vec![TrackSource {
                    server_id: "s".into(),
                    track_id: "structural-recovery".into(),
                }],
            },
        );
        let first = p.apply(command.clone()).unwrap();
        let s = p.snapshot().unwrap();
        assert_eq!(s.persistence.status, "ok");
        assert_eq!(s.position_ms, 1000);
        assert_eq!(s.checkpointed_position_ms, 1000);
        assert_eq!(s.generation_id, first.generation_id);
        p.apply(params(&s, SessionOperation::Clear)).unwrap();
        let current = p.snapshot().unwrap();
        let replay = p.apply(command).unwrap();
        assert_eq!(replay.queue_revision, first.queue_revision);
        assert_eq!(
            replay.current_metadata.queue_revision,
            current.queue_revision
        );
        let conflict = p.apply(params(&s, SessionOperation::Clear)).unwrap_err();
        assert_eq!(
            conflict.authoritative.unwrap().queue_revision,
            current.queue_revision
        );
        p.stop_and_join().unwrap();
    }

    #[test]
    fn cursor_and_revision_reject_noncanonical_or_out_of_range_values() {
        let (_, p, s) = queued();
        for number in [
            "+1",
            "01",
            "18446744073709551615",
            "9223372036854775808",
            "-1",
        ] {
            assert!(parse_revision(number).is_err());
            let result = p.list(ListOccurrencesParams {
                schema_version: 1,
                session_id: s.session_id.clone(),
                expected_queue_revision: s.queue_revision.clone(),
                section: OccurrenceSection::All,
                cursor: Some(format!("{}:{}:{number}", s.session_id, s.queue_revision)),
                around_occurrence_id: None,
                expected_main_occurrence_id: None,
                limit: Some(1),
            });
            assert_eq!(result.unwrap_err().code, "INVALID_CURSOR");
        }
        p.stop_and_join().unwrap();
    }

    #[test]
    fn paused_round_trip_preserves_repeats_and_identity() {
        let db = Arc::new(Database::memory().unwrap());
        let p = PlaybackSession::restore(db.clone(), "owner-a".into());
        let s = p.snapshot().unwrap();
        let source = TrackSource {
            server_id: "portable".into(),
            track_id: "track".into(),
        };
        let r = p
            .apply(params(
                &s,
                SessionOperation::ReplaceQueue {
                    sources: vec![source.clone(), source],
                },
            ))
            .unwrap();
        assert_ne!(
            r.assigned_occurrences[0].occurrence_id,
            r.assigned_occurrences[1].occurrence_id
        );
        let restored = PlaybackSession::restore(db, "owner-b".into())
            .snapshot()
            .unwrap();
        assert_eq!(restored.state, TransportState::Paused);
        assert_eq!(restored.occurrences, r.assigned_occurrences);
    }
    #[test]
    fn stale_revision_and_command_reuse_are_rejected() {
        let db = Arc::new(Database::memory().unwrap());
        let p = PlaybackSession::restore(db, "owner".into());
        let s = p.snapshot().unwrap();
        let mut cmd = params(&s, SessionOperation::Clear);
        p.apply(cmd.clone()).unwrap();
        assert_eq!(p.apply(cmd.clone()).unwrap().queue_revision, "1");
        cmd.operation = SessionOperation::AppendQueue { sources: vec![] };
        assert_eq!(p.apply(cmd).unwrap_err().code, "COMMAND_ID_REUSED");
        let stale = params(&s, SessionOperation::Clear);
        assert_eq!(p.apply(stale).unwrap_err().code, "QUEUE_REVISION_CONFLICT");
    }
    #[test]
    fn explicit_clear_is_durable_idle() {
        let db = Arc::new(Database::memory().unwrap());
        let p = PlaybackSession::restore(db.clone(), "a".into());
        let s = p.snapshot().unwrap();
        let source = TrackSource {
            server_id: "s".into(),
            track_id: "t".into(),
        };
        p.apply(params(
            &s,
            SessionOperation::ReplaceQueue {
                sources: vec![source],
            },
        ))
        .unwrap();
        let s = p.snapshot().unwrap();
        p.apply(params(&s, SessionOperation::Clear)).unwrap();
        let s = PlaybackSession::restore(db, "b".into()).snapshot().unwrap();
        assert_eq!(s.state, TransportState::Idle);
        assert!(s.current.is_none());
        assert!(s.occurrences.is_empty());
        assert_eq!(s.position_ms, 0);
    }
    #[test]
    fn progress_checkpoint_restores_paused_position() {
        let db = Arc::new(Database::memory().unwrap());
        let p = PlaybackSession::restore(db.clone(), "a".into());
        let s = p.snapshot().unwrap();
        let source = TrackSource {
            server_id: "offline-server".into(),
            track_id: "opaque".into(),
        };
        p.apply(params(
            &s,
            SessionOperation::ReplaceQueue {
                sources: vec![source],
            },
        ))
        .unwrap();
        let s = p.snapshot().unwrap();
        let id = s.current.as_ref().unwrap().occurrence_id.clone();
        p.report_progress(&s.generation_id, &id, 1, 4242).unwrap();
        assert_eq!(p.snapshot().unwrap().checkpointed_position_ms, 0);
        p.final_checkpoint().unwrap();
        let restored = PlaybackSession::restore(db, "b".into()).snapshot().unwrap();
        assert_eq!(restored.position_ms, 4242);
        assert_eq!(restored.state, TransportState::Paused);
    }
    #[test]
    fn pages_are_revision_bound_and_bounded() {
        let db = Arc::new(Database::memory().unwrap());
        let p = PlaybackSession::restore(db, "owner".into());
        let s = p.snapshot().unwrap();
        let sources = (0..200)
            .map(|n| TrackSource {
                server_id: "s".into(),
                track_id: n.to_string(),
            })
            .collect();
        p.apply(params(&s, SessionOperation::ReplaceQueue { sources }))
            .unwrap();
        let s = p.snapshot().unwrap();
        assert_eq!(s.occurrences.len(), 100);
        let page = p
            .list(ListOccurrencesParams {
                schema_version: 1,
                session_id: s.session_id.clone(),
                expected_queue_revision: s.queue_revision.clone(),
                section: OccurrenceSection::All,
                cursor: s.next_cursor.clone(),
                around_occurrence_id: None,
                expected_main_occurrence_id: None,
                limit: Some(200),
            })
            .unwrap();
        assert_eq!(page.occurrences.len(), 100);
        assert!(page.next_cursor.is_none());
        let bad = p
            .list(ListOccurrencesParams {
                schema_version: 1,
                session_id: s.session_id,
                expected_queue_revision: s.queue_revision,
                section: OccurrenceSection::All,
                cursor: Some("foreign:0:0".into()),
                around_occurrence_id: None,
                expected_main_occurrence_id: None,
                limit: None,
            })
            .unwrap_err();
        assert_eq!(bad.code, "INVALID_CURSOR");
    }
    #[test]
    fn contract_json_is_exact_camel_case() {
        let value = serde_json::to_value(TrackSource {
            server_id: "s".into(),
            track_id: "t".into(),
        })
        .unwrap();
        assert_eq!(value, serde_json::json!({"serverId":"s","trackId":"t"}));
        assert!(
            serde_json::from_value::<TrackSource>(
                serde_json::json!({"serverId":"s","trackId":"t","url":"secret"})
            )
            .is_err()
        );
    }

    #[test]
    fn real_file_restart_and_ten_thousand_occurrence_paging() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("playback.db");
        let db = Arc::new(Database::new(path.clone()).unwrap());
        db.init_playback().unwrap();
        let session = PersistedSession {
            session_id: Uuid::new_v4().to_string(),
            queue_revision: 7,
            checkpoint_sequence: 3,
            state: TransportState::Playing,
            current_occurrence_id: None,
            position_ms: 0,
            queue_kind: QueueKind::Manual,
            radio: None,
            current_gain_bits: 1.0f32.to_bits(),
            current_qualified_suffix: None,
            album_context: None,
        };
        let mut occurrences: Vec<_> = (0..10_000)
            .map(|ordinal| Occurrence {
                occurrence_id: Uuid::new_v4().to_string(),
                ordinal,
                source: TrackSource {
                    server_id: "offline".into(),
                    track_id: (ordinal % 17).to_string(),
                },
                availability: SourceAvailability::NotConfigured,
            })
            .collect();
        let mut session = session;
        session.current_occurrence_id = Some(occurrences[4321].occurrence_id.clone());
        session.position_ms = 9876;
        db.persist_playback_structure(&session, &occurrences)
            .unwrap();
        drop(db);

        let reopened = Arc::new(Database::new(path).unwrap());
        let restored = PlaybackSession::restore(reopened.clone(), "new-instance".into());
        let mut snapshot = restored.snapshot().unwrap();
        assert_eq!(snapshot.state, TransportState::Paused);
        assert_eq!(snapshot.position_ms, 9876);
        assert_eq!(snapshot.total_occurrence_count, 10_000);
        assert!(
            snapshot.playback.can_go_next,
            "successor lookup must not depend on the first paged snapshot"
        );
        let mut seen = snapshot.occurrences.len();
        while let Some(cursor) = snapshot.next_cursor.take() {
            let page = restored
                .list(ListOccurrencesParams {
                    schema_version: 1,
                    session_id: snapshot.session_id.clone(),
                    expected_queue_revision: snapshot.queue_revision.clone(),
                    section: OccurrenceSection::All,
                    cursor: Some(cursor),
                    around_occurrence_id: None,
                    expected_main_occurrence_id: None,
                    limit: Some(200),
                })
                .unwrap();
            seen += page.occurrences.len();
            snapshot.next_cursor = page.next_cursor;
        }
        assert_eq!(seen, 10_000);

        let before_append = reopened.conn.lock().unwrap().total_changes();
        let append_sources = (0..200)
            .map(|ordinal| TrackSource {
                server_id: "offline".into(),
                track_id: format!("appended-{ordinal}"),
            })
            .collect();
        restored
            .apply(params(
                &snapshot,
                SessionOperation::AppendQueue {
                    sources: append_sources,
                },
            ))
            .unwrap();
        let after_append = reopened.conn.lock().unwrap().total_changes();
        assert_eq!(
            after_append - before_append,
            201,
            "append must update one session row and insert only its bounded batch"
        );

        let snapshot_after_append = restored.snapshot().unwrap();
        assert_eq!(snapshot_after_append.total_occurrence_count, 10_200);
        let last_original_id = occurrences[9999].occurrence_id.clone();
        let before_select = reopened.conn.lock().unwrap().total_changes();
        restored
            .apply(params(
                &snapshot_after_append,
                SessionOperation::SelectCurrent {
                    occurrence_id: last_original_id.clone(),
                },
            ))
            .unwrap();
        let after_select = reopened.conn.lock().unwrap().total_changes();
        assert_eq!(after_select - before_select, 5);
        let selected = restored.snapshot().unwrap();
        assert_eq!(selected.current.unwrap().occurrence_id, last_original_id);
        assert_eq!(
            selected.queue_revision, snapshot_after_append.queue_revision,
            "current selection must not revise the queue"
        );
        occurrences.clear();
    }

    #[test]
    fn unsupported_version_preserves_evidence_and_blocks_mutation() {
        let db = Arc::new(Database::memory().unwrap());
        db.init_playback().unwrap();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute("UPDATE playback_schema SET version=99", [])
                .unwrap();
        }
        let playback = PlaybackSession::restore(db.clone(), "owner".into());
        let snapshot = playback.snapshot().unwrap();
        assert_eq!(snapshot.restoration.status, "error");
        assert_eq!(
            snapshot.restoration.code.as_deref(),
            Some("UNSUPPORTED_PLAYBACK_VERSION")
        );
        assert_eq!(
            db.conn
                .lock()
                .unwrap()
                .query_row("SELECT version FROM playback_schema", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            99
        );
        assert_eq!(
            playback
                .apply(params(&snapshot, SessionOperation::Clear))
                .unwrap_err()
                .code,
            "RESTORE_FAILED"
        );
        playback.final_checkpoint().unwrap();
        assert_eq!(
            db.conn
                .lock()
                .unwrap()
                .query_row("SELECT version FROM playback_schema", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            99
        );
    }

    #[test]
    fn mailbox_admits_64_pending_commands_and_rejects_the_next() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db.clone(), "owner".into());
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let snapshot = playback.snapshot().unwrap();
        // Block Clear's database write, not the owner's pre-command maintenance.
        // Holding inner here can prevent the owner from reaching command receive,
        // so executing would never become true even though the command is queued.
        let guard = db.conn.lock().unwrap();

        let first = playback
            .admit_apply(params(&snapshot, SessionOperation::Clear), None)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while !playback.executing.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "owner did not begin the command");
            std::thread::yield_now();
        }

        let mut pending = Vec::new();
        for _ in 0..64 {
            pending.push(
                playback
                    .admit_apply(params(&snapshot, SessionOperation::Clear), None)
                    .unwrap(),
            );
        }
        let overflow = playback
            .admit_apply(params(&snapshot, SessionOperation::Clear), None)
            .unwrap_err();
        assert_eq!(overflow.code, "PLAYBACK_BUSY");

        let checkpoint_session = playback.clone();
        let checkpoint = std::thread::spawn(move || checkpoint_session.final_checkpoint());
        drop(guard);
        assert!(first.recv().unwrap().is_ok());
        for reply in pending {
            let _ = reply.recv().unwrap();
        }
        checkpoint.join().unwrap().unwrap();
    }

    #[test]
    fn superseded_selection_is_rejected_at_owner_commit() {
        let order = Arc::new(crate::rpc::playback_selection::SelectionOrder::default());
        let expected = order.begin_start();
        let fence_order = order.clone();
        let playback =
            PlaybackSession::restore(Arc::new(Database::memory().unwrap()), "owner".into());
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let before = playback.snapshot().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        *playback.before_apply.lock().unwrap() = Some((started_tx, resume_rx));
        let worker = playback.clone();
        let command = params(&before, SessionOperation::Clear);
        let handle = std::thread::spawn(move || {
            worker.apply_with_guard_fenced(
                command,
                None,
                ApplyFence {
                    order: fence_order,
                    expected,
                },
            )
        });
        started_rx.recv().unwrap();
        order.supersede();
        resume_tx.send(()).unwrap();
        assert_eq!(
            handle.join().unwrap().unwrap_err().code,
            "PLAYBACK_SELECTION_CANCELLED"
        );
        let after = playback.snapshot().unwrap();
        assert_eq!(after.session_id, before.session_id);
        assert_eq!(after.queue_revision, before.queue_revision);
        assert_eq!(after.generation_id, before.generation_id);
    }

    #[tokio::test]
    async fn dropped_caller_keeps_mutation_admitted_until_owner_finishes() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db.clone(), "owner".into());
        // Declare cleanup before locks so their guards drop before joining the owner.
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let initial = playback.snapshot().unwrap();
        playback
            .apply(params(
                &initial,
                SessionOperation::ReplaceQueue {
                    sources: vec![TrackSource {
                        server_id: "offline".into(),
                        track_id: "track".into(),
                    }],
                },
            ))
            .unwrap();
        let snapshot = playback.snapshot().unwrap();
        let operations = Arc::new(crate::sync::SyncOperationManager::new());
        let mutation_guard = operations.try_admit_mutation().unwrap();
        // Block Clear's database write only after the owner has dequeued it.
        // Locking inner would also block the owner's pre-command maintenance.
        let db_guard = db.conn.lock().unwrap();
        let reply = playback
            .admit_apply(
                params(&snapshot, SessionOperation::Clear),
                Some(mutation_guard),
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while !playback.executing.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "owner did not begin the command");
            std::thread::yield_now();
        }
        drop(reply);
        let fencing = operations.begin_shutdown_fence();
        assert_eq!(fencing.pending_mutation_count, 1);
        drop(db_guard);

        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let snapshot = operations.shutdown_snapshot().await.unwrap();
            if snapshot.pending_mutation_count == 0 {
                break;
            }
            assert!(Instant::now() < deadline, "mutation guard was not released");
            tokio::task::yield_now().await;
        }

        let completed = playback.snapshot().unwrap();
        assert_eq!(completed.queue_revision, "2");
        assert_eq!(completed.state, TransportState::Idle);
        assert!(completed.current.is_none());
        assert!(completed.occurrences.is_empty());
    }

    #[test]
    fn saturated_mailbox_cannot_block_shutdown_or_commit_queued_work_after_snapshot() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db, "owner".into());
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let snapshot = playback.snapshot().unwrap();
        // Pause only after a successful dequeue. Holding inner or events can
        // instead block an idle owner's maintenance before it receives anything.
        let (started_tx, started_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        *playback.before_apply.lock().unwrap() = Some((started_tx, resume_rx));
        let dequeued = playback
            .admit_apply(params(&snapshot, SessionOperation::Clear), None)
            .unwrap();
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("owner did not dequeue the command");
        let queued: Vec<_> = (0..64)
            .map(|_| {
                playback
                    .admit_apply(params(&snapshot, SessionOperation::Clear), None)
                    .unwrap()
            })
            .collect();
        assert_eq!(
            playback
                .admit_apply(params(&snapshot, SessionOperation::Clear), None)
                .unwrap_err()
                .code,
            "PLAYBACK_BUSY"
        );
        let shutdown_session = playback.clone();
        let shutdown = std::thread::spawn(move || shutdown_session.shutdown_checkpoint());
        let deadline = Instant::now() + Duration::from_secs(1);
        while !playback.fenced.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "shutdown did not fence playback ingress"
            );
            std::thread::yield_now();
        }
        drop(resume_tx);
        assert_eq!(dequeued.recv().unwrap().unwrap_err().code, "DAEMON_STOPPED");
        shutdown.join().unwrap().unwrap();
        for reply in queued {
            assert_eq!(reply.recv().unwrap().unwrap_err().code, "DAEMON_STOPPED");
        }
        assert_eq!(playback.snapshot().unwrap().queue_revision, "0");
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn play_track_is_atomic_and_controls_are_generation_fenced() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db, "owner".into());
        let initial = playback.snapshot().unwrap();
        playback
            .apply(params(
                &initial,
                SessionOperation::PlayTrack {
                    source: TrackSource {
                        server_id: "portable-a".into(),
                        track_id: "same-id".into(),
                    },
                },
            ))
            .unwrap();
        let loading = playback.snapshot().unwrap();
        assert_eq!(loading.total_occurrence_count, 1);
        assert_eq!(loading.state, TransportState::Buffering);
        assert_eq!(loading.playback.status, PlaybackStatus::Loading);
        let occurrence_id = loading.current.as_ref().unwrap().occurrence_id.clone();
        let control = |snapshot: &SessionSnapshot, action| ControlParams {
            schema_version: 1,
            instance_id: snapshot.instance_id.clone(),
            session_id: snapshot.session_id.clone(),
            command_id: Uuid::new_v4().to_string(),
            expected_generation_id: snapshot.generation_id.clone(),
            occurrence_id: occurrence_id.clone(),
            action,
        };
        let paused = playback
            .control_with_guard(control(&loading, ControlAction::Pause), None)
            .unwrap();
        assert_eq!(paused.playback.status, PlaybackStatus::Paused);
        let stopped = playback
            .control_with_guard(control(&paused, ControlAction::Stop), None)
            .unwrap();
        assert_eq!(stopped.position_ms, 0);
        assert_eq!(stopped.playback.status, PlaybackStatus::Stopped);
        assert_eq!(
            playback
                .control_with_guard(control(&paused, ControlAction::Resume), None)
                .unwrap_err()
                .code,
            "GENERATION_CONFLICT"
        );
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn album_completion_advances_once_and_final_completion_is_consumed() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db.clone(), "owner".into());
        let initial = playback.snapshot().unwrap();
        let applied = playback
            .apply(params(
                &initial,
                SessionOperation::PlayAlbum {
                    sources: vec![
                        TrackSource {
                            server_id: "server".into(),
                            track_id: "one".into(),
                        },
                        TrackSource {
                            server_id: "server".into(),
                            track_id: "two".into(),
                        },
                    ],
                },
            ))
            .unwrap();
        let first = applied.assigned_occurrences[0].clone();
        let second = applied.assigned_occurrences[1].clone();
        playback.publish_event(applied.generation_id.clone(), PlaybackEvent::Active);
        playback.publish_event(
            applied.generation_id.clone(),
            PlaybackEvent::Completed { position_ms: 123 },
        );
        std::thread::sleep(Duration::from_millis(50));
        let advanced = playback.snapshot().unwrap();
        assert_eq!(
            advanced.current.as_ref().unwrap().occurrence_id,
            second.occurrence_id
        );
        assert_eq!(advanced.position_ms, 0);
        assert_eq!(
            db.playback_outcome(&first.occurrence_id)
                .unwrap()
                .as_deref(),
            Some("naturalCompletion")
        );
        playback.publish_event(
            applied.generation_id,
            PlaybackEvent::Completed { position_ms: 999 },
        );
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(
            playback.snapshot().unwrap().current.unwrap().occurrence_id,
            second.occurrence_id
        );
        playback.publish_event(
            advanced.generation_id,
            PlaybackEvent::Completed { position_ms: 456 },
        );
        std::thread::sleep(Duration::from_millis(50));
        let completed = playback.snapshot().unwrap();
        assert_eq!(completed.playback.status, PlaybackStatus::Completed);
        assert_eq!(
            completed.current.unwrap().occurrence_id,
            second.occurrence_id
        );
        assert_eq!(completed.position_ms, 456);
        assert!(!completed.playback.can_go_next);
        assert_eq!(
            db.playback_outcome(&second.occurrence_id)
                .unwrap()
                .as_deref(),
            Some("naturalCompletion")
        );
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn audible_completion_journals_frozen_source_once() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db.clone(), "owner".into());
        let (status_tx, mut status_rx) = tokio::sync::mpsc::channel(64);
        playback.register_live_status_sender(status_tx);
        let initial = playback.snapshot().unwrap();
        let source = TrackSource {
            server_id: "portable-source".into(),
            track_id: "shared-track-id".into(),
        };
        let applied = playback
            .apply(params(
                &initial,
                SessionOperation::PlayTrack {
                    source: source.clone(),
                },
            ))
            .unwrap();
        playback.publish_event(
            applied.generation_id.clone(),
            PlaybackEvent::Resolved {
                metadata: PlaybackTrackMetadata {
                    source: source.clone(),
                    title: "Test".into(),
                    artist: None,
                    album: None,
                },
                duration_ms: Some(40_000),
                representation: "flac".into(),
                selected_quality: crate::playback::model::SelectedPlaybackQuality::fixture("flac"),
                seek: SeekCapability::unavailable("test"),
            },
        );
        playback.publish_event(applied.generation_id.clone(), PlaybackEvent::Active);
        playback.publish_event(
            applied.generation_id.clone(),
            PlaybackEvent::Completed {
                position_ms: 40_000,
            },
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let reports = db.list_live_reports(&applied.session_id, 10).unwrap();
            if reports.len() == 1 {
                assert_eq!(reports[0].server_id, source.server_id);
                assert_eq!(reports[0].track_id, source.track_id);
                assert_eq!(
                    reports[0].status,
                    super::super::reporting::LiveReportStatus::Pending
                );
                assert_eq!(reports[0].heard_ms, 40_000);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "owner did not journal completion"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut saw_playing = false;
        let mut saw_stopped = false;
        while let Ok(event) = status_rx.try_recv() {
            match event {
                Some(sample) if sample.state == crate::providers::LivePlaybackState::Playing => {
                    assert_eq!(sample.server_id, source.server_id);
                    saw_playing = true;
                }
                None if saw_playing => saw_stopped = true,
                _ => {}
            }
        }
        assert!(
            saw_playing && saw_stopped,
            "owner status transitions: playing={saw_playing}, stopped={saw_stopped}"
        );
        playback.publish_event(
            applied.generation_id,
            PlaybackEvent::Completed {
                position_ms: 40_000,
            },
        );
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(
            db.list_live_reports(&applied.session_id, 10).unwrap().len(),
            1
        );
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn journal_failure_is_inspectable_without_sending() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db.clone(), "owner".into());
        db.conn
            .lock()
            .unwrap()
            .execute("DROP TABLE playback_live_reports", [])
            .unwrap();
        let mut evidence = HeardEvidence::new(
            "session",
            "occurrence",
            "attempt",
            "source",
            "track",
            "g1",
            0,
        );
        evidence.sample("g1", 30_000, true);
        evidence.freeze(Some(40_000), TerminalReason::NaturalEnd);
        {
            let mut inner = playback.inner.lock().unwrap();
            record_or_note_live_report(&mut inner, &evidence);
        }
        let failures = playback.live_report_failures("session");
        assert_eq!(failures.len(), 1);
        assert_eq!(
            failures[0].status,
            super::super::reporting::LiveReportStatus::Failed
        );
        assert_eq!(
            failures[0].diagnostic.as_deref(),
            Some("journalUnavailable")
        );
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn presented_handoff_adopts_successor_without_rotating_generation_or_start_effect() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db.clone(), "owner".into());
        let initial = playback.snapshot().unwrap();
        let applied = playback
            .apply(params(
                &initial,
                SessionOperation::PlayAlbum {
                    sources: vec![
                        TrackSource {
                            server_id: "server".into(),
                            track_id: "same".into(),
                        },
                        TrackSource {
                            server_id: "server".into(),
                            track_id: "same".into(),
                        },
                    ],
                },
            ))
            .unwrap();
        let first = applied.assigned_occurrences[0].clone();
        let second = applied.assigned_occurrences[1].clone();
        let candidate = playback
            .successor_candidate(&applied.generation_id, playback.control_epoch())
            .unwrap();
        assert_eq!(candidate.predecessor_occurrence_id, first.occurrence_id);
        assert_eq!(candidate.successor.occurrence_id, second.occurrence_id);
        let token = super::super::continuity::HandoffToken {
            instance_id: candidate.instance_id,
            session_id: candidate.session_id,
            predecessor_occurrence_id: candidate.predecessor_occurrence_id,
            successor_occurrence_id: candidate.successor.occurrence_id,
            queue_revision: candidate.queue_revision,
            control_epoch: candidate.control_epoch,
            preparation_generation: candidate.preparation_generation,
            output_epoch: 9,
        };
        let event = PlaybackEvent::HandoffPresented {
            token: token.clone(),
            metadata: PlaybackTrackMetadata {
                source: second.source.clone(),
                title: "Second".into(),
                artist: None,
                album: None,
            },
            duration_ms: 1_000,
            representation: "flac".into(),
            selected_quality: crate::playback::model::SelectedPlaybackQuality::fixture("flac"),
            predecessor_position_ms: 900,
            successor_offset_frames: 12_000,
            sample_rate: 48_000,
            seek: SeekCapability::jellyfin_pcm_wav(),
        };
        playback.publish_event(applied.generation_id.clone(), event.clone());
        playback.publish_event(applied.generation_id.clone(), event);
        std::thread::sleep(Duration::from_millis(50));
        let adopted = playback.snapshot().unwrap();
        assert_eq!(adopted.generation_id, applied.generation_id);
        assert_eq!(adopted.current.unwrap().occurrence_id, second.occurrence_id);
        assert_eq!(adopted.position_ms, 250);
        assert!(adopted.playback.seek.available);
        let stored = db.load_playback_session().unwrap().unwrap();
        assert_eq!(
            stored.current_occurrence_id.as_deref(),
            Some(second.occurrence_id.as_str())
        );
        assert_eq!(stored.position_ms, 250);
        assert_eq!(
            db.playback_outcome(&first.occurrence_id)
                .unwrap()
                .as_deref(),
            Some("naturalCompletion")
        );
        let attempts = db.playback_attempts(&applied.session_id, None, 10).unwrap();
        assert_eq!(attempts[0].terminal_position_ms, Some(900));
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn retried_failure_and_completed_replay_each_finish_as_a_new_attempt() {
        let (db, playback, _) = queued();
        let cleanup = OwnerThreadCleanup(playback.clone());
        {
            let mut i = playback.inner.lock().unwrap();
            i.session.position_ms = 321;
            let mut terminal = terminal_plan(&i, "technicalFailure", PlaybackStatus::Error);
            terminal.session.state = TransportState::Paused;
            terminal.failure = Some(PlaybackFailure {
                code: "DECODE_FAILED".into(),
                retryable: true,
            });
            commit_terminal(&mut i, terminal, &playback.generation_serial, false).unwrap();
            let retry = transport(&snapshot(&i).unwrap(), ControlAction::Retry);
            let resumed = control_inner(&mut i, &retry, &playback.generation_serial).unwrap();
            assert!(resumed.resume_audio);
            assert_eq!(resumed.position_ms, 321);
            let occurrence = resumed.current.unwrap().occurrence_id;
            assert_eq!(
                db.playback_outcome(&occurrence).unwrap().as_deref(),
                Some("technicalFailure")
            );
            apply_playback_event(&mut i, PlaybackEvent::Active);
            let cleared_reason: Option<String> = db
                .conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT failure_code FROM playback_occurrences WHERE occurrence_id=?1",
                    [&occurrence],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(cleared_reason.as_deref(), Some("DECODE_FAILED"));
            let mut failed_again = terminal_plan(&i, "technicalFailure", PlaybackStatus::Error);
            failed_again.session.position_ms = 400;
            failed_again.session.state = TransportState::Paused;
            failed_again.failure = Some(PlaybackFailure {
                code: "SOURCE_UNAVAILABLE".into(),
                retryable: true,
            });
            commit_terminal(&mut i, failed_again, &playback.generation_serial, false).unwrap();
            let second_retry = transport(&snapshot(&i).unwrap(), ControlAction::Retry);
            let second_attempt =
                control_inner(&mut i, &second_retry, &playback.generation_serial).unwrap();
            assert_eq!(second_attempt.position_ms, 400);
            assert_eq!(second_attempt.current.unwrap().occurrence_id, occurrence);
            complete_occurrence(&mut i, 999, &playback.generation_serial).unwrap();
            assert_eq!(i.playback.status, PlaybackStatus::Completed);
            let resume = transport(&snapshot(&i).unwrap(), ControlAction::Resume);
            let replayed = control_inner(&mut i, &resume, &playback.generation_serial).unwrap();
            assert_eq!(replayed.position_ms, 0);
            assert_eq!(
                db.playback_outcome(&occurrence).unwrap().as_deref(),
                Some("technicalFailure")
            );
            complete_occurrence(&mut i, 999, &playback.generation_serial).unwrap();
            assert_eq!(i.playback.status, PlaybackStatus::Completed);
        }
        drop(cleanup);
        let restarted = PlaybackSession::restore(db.clone(), "restart".into());
        let restored = restarted.snapshot().unwrap();
        assert_eq!(restored.state, TransportState::Paused);
        assert_eq!(restored.position_ms, 999);
        let occurrence_id = restored.current.unwrap().occurrence_id;
        assert_eq!(
            db.playback_outcome(&occurrence_id).unwrap().as_deref(),
            Some("technicalFailure")
        );
        let attempts = db
            .playback_attempts(&restored.session_id, None, 20)
            .unwrap();
        assert_eq!(attempts.len(), 4);
        assert_eq!(
            attempts.last().unwrap().disposition.as_deref(),
            Some("naturalCompletion")
        );
        assert_eq!(attempts.last().unwrap().terminal_position_ms, Some(999));
        restarted.stop_and_join().unwrap();
    }

    #[test]
    fn next_closes_a_replay_attempt_when_the_occurrence_has_legacy_outcome() {
        let (db, playback, initial, rows) = repeated_back_fixture();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let replay_start = playback
            .apply(params(
                &initial,
                SessionOperation::SelectCurrent {
                    occurrence_id: rows[1].occurrence_id.clone(),
                },
            ))
            .unwrap();
        {
            let mut i = playback.inner.lock().unwrap();
            let mut terminal = terminal_plan(&i, "technicalFailure", PlaybackStatus::Error);
            terminal.session.state = TransportState::Paused;
            terminal.failure = Some(PlaybackFailure {
                code: "DECODE_FAILED".into(),
                retryable: true,
            });
            commit_terminal(&mut i, terminal, &playback.generation_serial, false).unwrap();
            let failed = snapshot(&i).unwrap();
            control_inner(
                &mut i,
                &transport(&failed, ControlAction::Retry),
                &playback.generation_serial,
            )
            .unwrap();
            i.session.position_ms = 777;
            let replay = snapshot(&i).unwrap();
            control_inner(
                &mut i,
                &transport(&replay, ControlAction::Next),
                &playback.generation_serial,
            )
            .unwrap();
        }

        let attempts = db
            .playback_attempts(&replay_start.session_id, None, 20)
            .unwrap();
        let departed: Vec<_> = attempts
            .iter()
            .filter(|attempt| attempt.occurrence_id == rows[1].occurrence_id)
            .collect();
        assert_eq!(departed.len(), 2);
        assert_eq!(departed[0].disposition.as_deref(), Some("technicalFailure"));
        assert_eq!(departed[1].disposition.as_deref(), Some("explicitSkip"));
        assert_eq!(departed[1].terminal_position_ms, Some(777));
        let active_id = db.active_playback_attempt().unwrap().unwrap();
        let active = attempts
            .iter()
            .find(|attempt| attempt.attempt_id == active_id)
            .unwrap();
        assert_eq!(active.occurrence_id, rows[2].occurrence_id);
        assert_eq!(active.disposition, None);
    }

    #[test]
    fn failed_terminal_write_recovers_exact_cursor_without_audio_and_survives_restart() {
        let (db, playback, before) = queued();
        let cleanup = OwnerThreadCleanup(playback.clone());
        {
            let mut i = playback.inner.lock().unwrap();
            db.conn.lock().unwrap().execute_batch("CREATE TRIGGER terminal_rollback BEFORE UPDATE ON playback_sessions BEGIN SELECT RAISE(ABORT,'injected'); END").unwrap();
            assert!(complete_occurrence(&mut i, 875, &playback.generation_serial).is_err());
            assert_eq!(i.session.position_ms, before.position_ms);
            assert_eq!(i.persistence.code.as_deref(), Some("PERSISTENCE_FAILED"));
            assert_eq!(
                db.playback_outcome(&before.current.as_ref().unwrap().occurrence_id)
                    .unwrap(),
                None
            );
            let failed = snapshot(&i).unwrap();
            assert_eq!(
                apply_inner(
                    &mut i,
                    &params(
                        &failed,
                        SessionOperation::AppendQueue {
                            sources: vec![TrackSource {
                                server_id: "offline".into(),
                                track_id: "later".into()
                            }]
                        }
                    ),
                    &playback.generation_serial
                )
                .unwrap_err()
                .code,
                "PERSISTENCE_FAILED"
            );
            assert_eq!(
                control_inner(
                    &mut i,
                    &transport(&failed, ControlAction::Next),
                    &playback.generation_serial
                )
                .unwrap_err()
                .code,
                "PERSISTENCE_FAILED"
            );
            assert_eq!(
                seek_inner(&mut i, &seek(&failed, 1), &playback.generation_serial)
                    .unwrap_err()
                    .code,
                "PERSISTENCE_FAILED"
            );
            assert!(
                control_inner(
                    &mut i,
                    &transport(&failed, ControlAction::Retry),
                    &playback.generation_serial
                )
                .is_err()
            );
            assert!(i.pending_terminal.is_some());
            db.conn
                .lock()
                .unwrap()
                .execute_batch("DROP TRIGGER terminal_rollback")
                .unwrap();
            let recovered = control_inner(
                &mut i,
                &transport(&failed, ControlAction::Retry),
                &playback.generation_serial,
            )
            .unwrap();
            assert_eq!(recovered.position_ms, 875);
            assert_eq!(recovered.playback.status, PlaybackStatus::Completed);
            assert!(!recovered.resume_audio);
            assert!(!i.output_gate.load(Ordering::Acquire));
            assert!(i.pending_terminal.is_none());
        }
        drop(cleanup);
        let restarted = PlaybackSession::restore(db.clone(), "restart".into());
        assert_eq!(restarted.snapshot().unwrap().position_ms, 875);
        assert_eq!(
            db.playback_outcome(&before.current.unwrap().occurrence_id)
                .unwrap()
                .as_deref(),
            Some("naturalCompletion")
        );
        restarted.stop_and_join().unwrap();
    }

    #[test]
    fn failed_technical_terminal_rolls_back_reason_and_cursor_then_recovers_atomically() {
        let (db, playback, before) = queued();
        let cleanup = OwnerThreadCleanup(playback.clone());
        let mut i = playback.inner.lock().unwrap();
        let mut terminal = terminal_plan(&i, "technicalFailure", PlaybackStatus::Error);
        terminal.session.position_ms = 432;
        terminal.session.state = TransportState::Paused;
        terminal.failure = Some(PlaybackFailure {
            code: "DECODE_FAILED".into(),
            retryable: true,
        });
        db.conn.lock().unwrap().execute_batch("CREATE TRIGGER terminal_rollback BEFORE UPDATE ON playback_sessions BEGIN SELECT RAISE(ABORT,'injected'); END").unwrap();
        assert!(commit_terminal(&mut i, terminal, &playback.generation_serial, false).is_err());
        assert_eq!(db.load_playback_session().unwrap().unwrap().position_ms, 0);
        assert_eq!(
            db.playback_outcome(&before.current.as_ref().unwrap().occurrence_id)
                .unwrap(),
            None
        );
        db.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER terminal_rollback")
            .unwrap();
        let failed = snapshot(&i).unwrap();
        let recovered = control_inner(
            &mut i,
            &transport(&failed, ControlAction::Retry),
            &playback.generation_serial,
        )
        .unwrap();
        assert!(!recovered.resume_audio);
        assert_eq!(recovered.playback.error.unwrap().code, "DECODE_FAILED");
        let persisted = db.load_playback_session().unwrap().unwrap();
        assert_eq!(persisted.position_ms, 432);
        assert_eq!(persisted.checkpoint_sequence, 1);
        let occurrence_id = before.current.unwrap().occurrence_id;
        let reason: String = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT failure_code FROM playback_occurrences WHERE occurrence_id=?1",
                [&occurrence_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(reason, "DECODE_FAILED");
        drop(i);
        drop(cleanup);
        let restarted = PlaybackSession::restore(db.clone(), "restart".into());
        let restored = restarted.snapshot().unwrap();
        assert_eq!(restored.position_ms, 432);
        assert_eq!(restored.state, TransportState::Paused);
        assert_eq!(
            db.playback_outcome(&occurrence_id).unwrap().as_deref(),
            Some("technicalFailure")
        );
        restarted.stop_and_join().unwrap();
    }

    #[test]
    fn stop_or_replacement_discards_failed_terminal_recovery() {
        for replacement in [false, true] {
            let (db, playback, _) = queued();
            let _cleanup = OwnerThreadCleanup(playback.clone());
            let mut i = playback.inner.lock().unwrap();
            db.conn.lock().unwrap().execute_batch("CREATE TRIGGER terminal_rollback BEFORE UPDATE ON playback_sessions BEGIN SELECT RAISE(ABORT,'injected'); END").unwrap();
            assert!(complete_occurrence(&mut i, 875, &playback.generation_serial).is_err());
            let failed = snapshot(&i).unwrap();
            db.conn
                .lock()
                .unwrap()
                .execute_batch("DROP TRIGGER terminal_rollback")
                .unwrap();
            if replacement {
                apply_inner(
                    &mut i,
                    &params(&failed, SessionOperation::Clear),
                    &playback.generation_serial,
                )
                .unwrap();
            } else {
                control_inner(
                    &mut i,
                    &transport(&failed, ControlAction::Stop),
                    &playback.generation_serial,
                )
                .unwrap();
            }
            assert!(i.pending_terminal.is_none());
            assert_eq!(
                control_inner(
                    &mut i,
                    &transport(&failed, ControlAction::Retry),
                    &playback.generation_serial
                )
                .unwrap_err()
                .code,
                "GENERATION_CONFLICT"
            );
            assert_eq!(i.session.position_ms, 0);
        }
    }

    #[test]
    fn stopped_next_preserves_stopped_projection_and_never_dispatches_audio() {
        let (_, playback, before) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let mut i = playback.inner.lock().unwrap();
        apply_inner(
            &mut i,
            &params(
                &before,
                SessionOperation::AppendQueue {
                    sources: vec![TrackSource {
                        server_id: "offline".into(),
                        track_id: "two".into(),
                    }],
                },
            ),
            &playback.generation_serial,
        )
        .unwrap();
        let current = snapshot(&i).unwrap();
        let stopped = control_inner(
            &mut i,
            &transport(&current, ControlAction::Stop),
            &playback.generation_serial,
        )
        .unwrap();
        let next = control_inner(
            &mut i,
            &transport(&stopped, ControlAction::Next),
            &playback.generation_serial,
        )
        .unwrap();
        assert_eq!(next.playback.status, PlaybackStatus::Stopped);
        assert_eq!(next.state, TransportState::Paused);
        assert!(!next.resume_audio);
        assert!(!i.output_gate.load(Ordering::Acquire));
    }

    #[test]
    fn failed_next_and_natural_advance_recover_successor_paused_once() {
        for explicit in [false, true] {
            let (db, playback, before) = queued();
            let _cleanup = OwnerThreadCleanup(playback.clone());
            let mut i = playback.inner.lock().unwrap();
            apply_inner(
                &mut i,
                &params(
                    &before,
                    SessionOperation::AppendQueue {
                        sources: vec![TrackSource {
                            server_id: "offline".into(),
                            track_id: "two".into(),
                        }],
                    },
                ),
                &playback.generation_serial,
            )
            .unwrap();
            i.session.state = TransportState::Playing;
            i.playback.status = PlaybackStatus::Active;
            let current = snapshot(&i).unwrap();
            db.conn.lock().unwrap().execute_batch("CREATE TRIGGER terminal_rollback BEFORE UPDATE ON playback_sessions BEGIN SELECT RAISE(ABORT,'injected'); END").unwrap();
            if explicit {
                assert!(
                    control_inner(
                        &mut i,
                        &transport(&current, ControlAction::Next),
                        &playback.generation_serial
                    )
                    .is_err()
                );
            } else {
                assert!(complete_occurrence(&mut i, 1000, &playback.generation_serial).is_err());
            }
            assert_eq!(
                i.session.current_occurrence_id,
                current.current.as_ref().map(|o| o.occurrence_id.clone())
            );
            assert!(!i.output_gate.load(Ordering::Acquire));
            assert_eq!(i.playback.status, PlaybackStatus::Error);
            db.conn
                .lock()
                .unwrap()
                .execute_batch("DROP TRIGGER terminal_rollback")
                .unwrap();
            let failed = snapshot(&i).unwrap();
            let recovered = control_inner(
                &mut i,
                &transport(&failed, ControlAction::Retry),
                &playback.generation_serial,
            )
            .unwrap();
            assert_eq!(recovered.current.unwrap().source.track_id, "two");
            assert_eq!(recovered.position_ms, 0);
            assert_eq!(recovered.playback.status, PlaybackStatus::Paused);
            assert!(!recovered.resume_audio);
            assert_eq!(recovered.queue_revision, current.queue_revision);
            assert_eq!(
                db.playback_outcome(&current.current.unwrap().occurrence_id)
                    .unwrap()
                    .as_deref(),
                Some(if explicit {
                    "explicitSkip"
                } else {
                    "naturalCompletion"
                })
            );
        }
    }

    #[test]
    fn late_progress_cannot_overwrite_committed_failure_or_final_cursor() {
        for failure in [false, true] {
            let (db, playback, _) = queued();
            let _cleanup = OwnerThreadCleanup(playback.clone());
            let mut i = playback.inner.lock().unwrap();
            if failure {
                let mut terminal = terminal_plan(&i, "technicalFailure", PlaybackStatus::Error);
                terminal.session.state = TransportState::Paused;
                terminal.session.position_ms = 456;
                terminal.failure = Some(PlaybackFailure {
                    code: "DECODE_FAILED".into(),
                    retryable: true,
                });
                commit_terminal(&mut i, terminal, &playback.generation_serial, false).unwrap();
            } else {
                complete_occurrence(&mut i, 456, &playback.generation_serial).unwrap();
            }
            reset_ingress(&i, &playback.ingress);
            playback.ingress.lock().unwrap().pending = Some((99, 900));
            sample_progress(&mut i, &playback.ingress).unwrap();
            checkpoint_inner(&mut i).unwrap();
            assert_eq!(i.session.position_ms, 456);
            assert_eq!(i.checkpointed_position_ms, 456);
            assert_eq!(
                db.load_playback_session().unwrap().unwrap().position_ms,
                456
            );
        }
    }

    #[test]
    fn paused_next_is_silent_and_records_explicit_skip() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db.clone(), "owner".into());
        let initial = playback.snapshot().unwrap();
        let applied = playback
            .apply(params(
                &initial,
                SessionOperation::ReplaceQueue {
                    sources: vec![
                        TrackSource {
                            server_id: "server".into(),
                            track_id: "one".into(),
                        },
                        TrackSource {
                            server_id: "server".into(),
                            track_id: "two".into(),
                        },
                    ],
                },
            ))
            .unwrap();
        let before = playback.snapshot().unwrap();
        assert!(before.playback.can_go_next);
        let next = playback
            .control_with_guard(
                ControlParams {
                    schema_version: 1,
                    instance_id: before.instance_id,
                    session_id: before.session_id,
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: before.generation_id,
                    occurrence_id: before.current.unwrap().occurrence_id,
                    action: ControlAction::Next,
                },
                None,
            )
            .unwrap();
        assert_eq!(next.state, TransportState::Paused);
        assert!(!next.resume_audio);
        assert_eq!(
            next.current.unwrap().occurrence_id,
            applied.assigned_occurrences[1].occurrence_id
        );
        assert_eq!(
            db.playback_outcome(&applied.assigned_occurrences[0].occurrence_id)
                .unwrap()
                .as_deref(),
            Some("explicitSkip")
        );
        playback.stop_and_join().unwrap();
    }

    fn transport(snapshot: &SessionSnapshot, action: ControlAction) -> ControlParams {
        ControlParams {
            schema_version: 1,
            instance_id: snapshot.instance_id.clone(),
            session_id: snapshot.session_id.clone(),
            command_id: Uuid::new_v4().to_string(),
            expected_generation_id: snapshot.generation_id.clone(),
            occurrence_id: snapshot.current.as_ref().unwrap().occurrence_id.clone(),
            action,
        }
    }

    fn repeated_back_fixture() -> (
        Arc<Database>,
        PlaybackSession,
        SessionSnapshot,
        Vec<Occurrence>,
    ) {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db.clone(), "back-owner".into());
        let empty = playback.snapshot().unwrap();
        let applied = playback
            .apply(params(
                &empty,
                SessionOperation::ReplaceQueue {
                    sources: ["A", "B", "A", "C"]
                        .into_iter()
                        .map(|track_id| TrackSource {
                            server_id: "portable".into(),
                            track_id: track_id.into(),
                        })
                        .collect(),
                },
            ))
            .unwrap();
        let current = playback.snapshot().unwrap();
        let selected = playback
            .apply(params(
                &current,
                SessionOperation::SelectCurrent {
                    occurrence_id: applied.assigned_occurrences[3].occurrence_id.clone(),
                },
            ))
            .unwrap();
        let snapshot = playback.snapshot().unwrap();
        assert_eq!(snapshot.generation_id, selected.generation_id);
        (db, playback, snapshot, applied.assigned_occurrences)
    }

    #[test]
    fn review_back_move_preserves_rewound_legacy_outcomes_and_attempts() {
        let (db, playback, mut current, rows) = repeated_back_fixture();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        for (row, outcome, code) in [
            (&rows[1], "naturalCompletion", None),
            (&rows[2], "technicalFailure", Some("DECODE_FAILED")),
        ] {
            db.conn.lock().unwrap().execute(
                "UPDATE playback_occurrences SET outcome=?1,failure_code=?2 WHERE occurrence_id=?3",
                rusqlite::params![outcome, code, row.occurrence_id],
            ).unwrap();
        }
        for _ in 0..3 {
            current = playback
                .control_with_guard(transport(&current, ControlAction::Back), None)
                .unwrap();
        }
        assert_eq!(
            current.current.as_ref().unwrap().occurrence_id,
            rows[0].occurrence_id
        );
        let attempts = db.playback_attempts(&current.session_id, None, 20).unwrap();
        playback
            .apply(params(
                &current,
                SessionOperation::MoveUpcoming {
                    occurrence_id: rows[3].occurrence_id.clone(),
                    before_occurrence_id: Some(rows[1].occurrence_id.clone()),
                },
            ))
            .unwrap();
        let reordered = db.playback_page(&current.session_id, None, 10).unwrap();
        assert_eq!(
            reordered
                .iter()
                .map(|row| &row.occurrence_id)
                .collect::<Vec<_>>(),
            vec![
                &rows[0].occurrence_id,
                &rows[3].occurrence_id,
                &rows[1].occurrence_id,
                &rows[2].occurrence_id
            ]
        );
        for (row, outcome, code) in [
            (&rows[1], "naturalCompletion", None),
            (&rows[2], "technicalFailure", Some("DECODE_FAILED")),
        ] {
            let stored: (Option<String>, Option<String>) = db
                .conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT outcome,failure_code FROM playback_occurrences WHERE occurrence_id=?1",
                    [&row.occurrence_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(stored, (Some(outcome.into()), code.map(str::to_owned)));
        }
        assert_eq!(
            db.playback_attempts(&current.session_id, None, 20).unwrap(),
            attempts
        );
    }

    #[test]
    fn review_back_repeated_pending_commands_preserve_paused_main_and_preview() {
        for preview_mode in [false, true] {
            let (_db, playback, main) = queued();
            let _cleanup = OwnerThreadCleanup(playback.clone());
            let current = if preview_mode {
                playback
                    .preview_with_guard(preview_params(&main, "paused-back"), None)
                    .unwrap()
            } else {
                main
            };
            let mut current = playback
                .control_with_guard(transport(&current, ControlAction::Pause), None)
                .unwrap();
            for _ in 0..3 {
                current = playback
                    .control_with_guard(transport(&current, ControlAction::Back), None)
                    .unwrap();
                assert_eq!(current.playback.status, PlaybackStatus::Loading);
                assert!(current.playback.pending_back.is_some());
                assert!(!current.back_audible, "preview={preview_mode}");
                assert!(!playback.output_gate().load(Ordering::Acquire));
            }
            let operation_id = current.playback.pending_back.unwrap().operation_id;
            playback.publish_event_at_epoch(
                current.generation_id,
                PlaybackEvent::BackCommitted { operation_id },
                current.back_epoch,
            );
            assert_eq!(
                playback.snapshot().unwrap().playback.status,
                PlaybackStatus::Paused
            );
            assert!(!playback.output_gate().load(Ordering::Acquire));
        }
    }

    #[test]
    fn review_back_failure_records_terminal_attempt_before_retry_or_next() {
        for action in [ControlAction::Retry, ControlAction::Next] {
            let (db, playback, initial, _rows) = repeated_back_fixture();
            let _cleanup = OwnerThreadCleanup(playback.clone());
            let admitted = playback
                .control_with_guard(transport(&initial, ControlAction::Back), None)
                .unwrap();
            let attempt_id = db.active_playback_attempt().unwrap().unwrap();
            let operation_id = admitted
                .playback
                .pending_back
                .as_ref()
                .unwrap()
                .operation_id
                .clone();
            for _ in 0..2 {
                playback.publish_event_at_epoch(
                    admitted.generation_id.clone(),
                    PlaybackEvent::BackFailed {
                        operation_id: operation_id.clone(),
                        code: "BACK_SOURCE_UNAVAILABLE".into(),
                        retryable: true,
                    },
                    admitted.back_epoch,
                );
                let failed = playback.snapshot().unwrap();
                assert_eq!(failed.playback.status, PlaybackStatus::Error);
                assert!(failed.playback.pending_back.is_none());
                assert_eq!(
                    failed.playback.back_outcome.unwrap().operation_id,
                    operation_id
                );
                assert!(db.active_playback_attempt().unwrap().is_none());
                assert_eq!(
                    db.load_playback_session().unwrap().unwrap().state,
                    TransportState::Paused
                );
            }
            let failed = playback.snapshot().unwrap();
            playback
                .control_with_guard(transport(&failed, action), None)
                .unwrap();
            assert_ne!(db.active_playback_attempt().unwrap().unwrap(), attempt_id);
            let attempts = db.playback_attempts(&initial.session_id, None, 20).unwrap();
            let failed_attempt = attempts
                .iter()
                .find(|attempt| attempt.attempt_id == attempt_id)
                .unwrap();
            assert_eq!(
                failed_attempt.disposition.as_deref(),
                Some("technicalFailure")
            );
            assert_eq!(
                failed_attempt.failure_code.as_deref(),
                Some("BACK_SOURCE_UNAVAILABLE")
            );
        }
    }

    #[test]
    fn review_back_failure_storage_retry_commits_once_and_stays_paused() {
        let (db, playback, initial) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let admitted = playback
            .control_with_guard(transport(&initial, ControlAction::Back), None)
            .unwrap();
        let attempt_id = db.active_playback_attempt().unwrap().unwrap();
        let operation_id = admitted
            .playback
            .pending_back
            .as_ref()
            .unwrap()
            .operation_id
            .clone();
        db.conn.lock().unwrap().execute_batch(
            "CREATE TEMP TRIGGER fail_back_terminal BEFORE UPDATE ON playback_attempts BEGIN SELECT RAISE(ABORT,'injected terminal failure'); END;",
        ).unwrap();
        playback.publish_event_at_epoch(
            admitted.generation_id,
            PlaybackEvent::BackFailed {
                operation_id: operation_id.clone(),
                code: "BACK_SOURCE_UNAVAILABLE".into(),
                retryable: true,
            },
            admitted.back_epoch,
        );
        let failed = playback.snapshot().unwrap();
        assert_eq!(
            failed.playback.error.as_ref().unwrap().code,
            "PERSISTENCE_FAILED"
        );
        assert_eq!(
            db.active_playback_attempt().unwrap().as_deref(),
            Some(attempt_id.as_str())
        );
        assert!(!playback.output_gate().load(Ordering::Acquire));
        assert_eq!(
            playback
                .control_with_guard(transport(&failed, ControlAction::Back), None)
                .unwrap_err()
                .code,
            "PERSISTENCE_FAILED"
        );
        db.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_back_terminal")
            .unwrap();
        let recovered = playback
            .control_with_guard(transport(&failed, ControlAction::Retry), None)
            .unwrap();
        assert_eq!(
            recovered.playback.error.as_ref().unwrap().code,
            "BACK_SOURCE_UNAVAILABLE"
        );
        assert_eq!(
            recovered
                .playback
                .back_outcome
                .as_ref()
                .unwrap()
                .operation_id,
            operation_id
        );
        assert!(!recovered.resume_audio);
        assert!(!playback.output_gate().load(Ordering::Acquire));
        assert!(db.active_playback_attempt().unwrap().is_none());
        let attempts = db.playback_attempts(&initial.session_id, None, 20).unwrap();
        let failed_attempt = attempts
            .iter()
            .find(|attempt| attempt.attempt_id == attempt_id)
            .unwrap();
        assert_eq!(
            failed_attempt.disposition.as_deref(),
            Some("technicalFailure")
        );
    }

    #[test]
    fn review_back_preview_failure_is_durable_before_retry() {
        let (db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let preview = playback
            .preview_with_guard(preview_params(&main, "failed-back"), None)
            .unwrap();
        let admitted = playback
            .control_with_guard(transport(&preview, ControlAction::Back), None)
            .unwrap();
        let audition_id = admitted.current.as_ref().unwrap().occurrence_id.clone();
        playback.publish_event_at_epoch(
            admitted.generation_id,
            PlaybackEvent::BackFailed {
                operation_id: admitted.playback.pending_back.unwrap().operation_id,
                code: "BACK_SOURCE_UNAVAILABLE".into(),
                retryable: true,
            },
            admitted.back_epoch,
        );
        let failed = playback.snapshot().unwrap();
        let outcomes = db.audition_outcomes(None, 20).unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].audition_id, audition_id);
        assert_eq!(outcomes[0].disposition, "technicalFailure");
        assert_eq!(
            outcomes[0].failure_code.as_deref(),
            Some("BACK_SOURCE_UNAVAILABLE")
        );
        let retried = playback
            .control_with_guard(transport(&failed, ControlAction::Retry), None)
            .unwrap();
        assert_ne!(retried.current.unwrap().occurrence_id, audition_id);
        assert_eq!(db.audition_outcomes(None, 20).unwrap(), outcomes);
    }

    #[test]
    fn back_uses_authoritative_three_second_boundary_and_preserves_repeated_order() {
        let (db, playback, snapshot, rows) = repeated_back_fixture();
        let current_id = snapshot.current.as_ref().unwrap().occurrence_id.clone();
        playback
            .report_progress(&snapshot.generation_id, &current_id, 1, 3_000)
            .unwrap();
        let first_back = playback
            .control_with_guard(transport(&snapshot, ControlAction::Back), None)
            .unwrap();
        assert_eq!(
            first_back.current.as_ref().unwrap().occurrence_id,
            rows[2].occurrence_id
        );
        assert_eq!(first_back.position_ms, 0);
        assert_eq!(first_back.queue_revision, snapshot.queue_revision);
        assert!(first_back.back_audio);

        let second_back = playback
            .control_with_guard(transport(&first_back, ControlAction::Back), None)
            .unwrap();
        assert_eq!(
            second_back.current.as_ref().unwrap().occurrence_id,
            rows[1].occurrence_id
        );
        let third_back = playback
            .control_with_guard(transport(&second_back, ControlAction::Back), None)
            .unwrap();
        assert_eq!(
            third_back.current.as_ref().unwrap().occurrence_id,
            rows[0].occurrence_id
        );
        let first_track_fallback = playback
            .control_with_guard(transport(&third_back, ControlAction::Back), None)
            .unwrap();
        assert_eq!(
            first_track_fallback.current.as_ref().unwrap().occurrence_id,
            rows[0].occurrence_id
        );
        let forward = playback
            .control_with_guard(transport(&first_track_fallback, ControlAction::Next), None)
            .unwrap();
        assert_eq!(
            forward.current.as_ref().unwrap().occurrence_id,
            rows[1].occurrence_id
        );
        let forward = playback
            .control_with_guard(transport(&forward, ControlAction::Next), None)
            .unwrap();
        assert_eq!(
            forward.current.as_ref().unwrap().occurrence_id,
            rows[2].occurrence_id
        );
        let forward = playback
            .control_with_guard(transport(&forward, ControlAction::Next), None)
            .unwrap();
        assert_eq!(
            forward.current.as_ref().unwrap().occurrence_id,
            rows[3].occurrence_id
        );

        let attempts = db
            .playback_attempts(&snapshot.session_id, None, 20)
            .unwrap();
        assert!(
            attempts
                .iter()
                .any(|attempt| attempt.disposition.as_deref() == Some("backNavigation"))
        );
        assert_eq!(db.playback_count(&snapshot.session_id).unwrap(), 4);
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn album_back_preserves_membership_gain_and_forward_order() {
        let (_db, playback, rows) = review_queue_seed(4, 3, true);
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let original = playback.snapshot().unwrap();
        let restarted = playback
            .control_with_guard(transport(&original, ControlAction::Back), None)
            .unwrap();
        assert_eq!(
            restarted.current.as_ref().unwrap().occurrence_id,
            rows[3].occurrence_id
        );
        let previous = playback
            .control_with_guard(transport(&restarted, ControlAction::Back), None)
            .unwrap();
        assert_eq!(
            previous.current.as_ref().unwrap().occurrence_id,
            rows[2].occurrence_id
        );
        assert_eq!(previous.queue_kind, QueueKind::Album);
        assert_eq!(previous.queue_revision, original.queue_revision);
        assert_eq!(previous.gain_bits, 0.75f32.to_bits());
        assert_eq!(previous.qualified_suffix.as_deref(), Some("flac"));
        let forward = playback
            .control_with_guard(transport(&previous, ControlAction::Next), None)
            .unwrap();
        assert_eq!(
            forward.current.as_ref().unwrap().occurrence_id,
            rows[3].occurrence_id
        );
        assert_eq!(forward.queue_kind, QueueKind::Album);
        assert_eq!(forward.gain_bits, 0.75f32.to_bits());
        assert_eq!(forward.qualified_suffix.as_deref(), Some("flac"));
    }

    #[test]
    fn back_restarts_at_3001_and_deduplicates_every_audio_effect() {
        let (_db, playback, snapshot, rows) = repeated_back_fixture();
        let current_id = snapshot.current.as_ref().unwrap().occurrence_id.clone();
        playback
            .report_progress(&snapshot.generation_id, &current_id, 1, 3_001)
            .unwrap();
        let request = transport(&snapshot, ControlAction::Back);
        let restarted = playback.control_with_guard(request.clone(), None).unwrap();
        assert_eq!(
            restarted.current.as_ref().unwrap().occurrence_id,
            rows[3].occurrence_id
        );
        assert_eq!(restarted.position_ms, 0);
        assert!(restarted.back_audio);
        let retry = playback.control_with_guard(request, None).unwrap();
        assert!(!retry.back_audio);
        assert!(!retry.seek_audio);
        assert!(!retry.resume_audio);
        assert_eq!(retry.generation_id, restarted.generation_id);
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn rejected_seek_does_not_orphan_an_admitted_back() {
        let (_db, playback, snapshot, _rows) = repeated_back_fixture();
        let admitted = playback
            .control_with_guard(transport(&snapshot, ControlAction::Back), None)
            .unwrap();
        let pending = admitted.playback.pending_back.as_ref().unwrap().clone();
        let error = playback
            .seek_with_guard(
                SeekParams {
                    schema_version: SCHEMA_VERSION,
                    instance_id: admitted.instance_id.clone(),
                    session_id: admitted.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: admitted.generation_id.clone(),
                    occurrence_id: admitted.current.as_ref().unwrap().occurrence_id.clone(),
                    position_ms: 1_000,
                },
                None,
            )
            .unwrap_err();
        assert_eq!(error.code, "SEEK_UNAVAILABLE");
        assert_eq!(
            playback.snapshot().unwrap().playback.pending_back.as_ref(),
            Some(&pending)
        );

        playback.publish_event_at_epoch(
            admitted.generation_id,
            PlaybackEvent::BackCommitted {
                operation_id: pending.operation_id.clone(),
            },
            admitted.back_epoch,
        );
        let committed = playback.snapshot().unwrap();
        assert!(committed.playback.pending_back.is_none());
        assert_eq!(
            committed
                .playback
                .back_outcome
                .as_ref()
                .map(|outcome| outcome.operation_id.as_str()),
            Some(pending.operation_id.as_str())
        );
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn failed_replacement_back_fences_prior_worker_and_keeps_audio_inhibited() {
        let (db, playback, snapshot, _rows) = repeated_back_fixture();
        let first = playback
            .control_with_guard(transport(&snapshot, ControlAction::Back), None)
            .unwrap();
        let pending = first.playback.pending_back.as_ref().unwrap().clone();
        db.conn.lock().unwrap().execute_batch(
            "CREATE TEMP TRIGGER fail_replacement_back BEFORE UPDATE ON playback_sessions BEGIN SELECT RAISE(ABORT,'injected replacement back failure'); END;",
        ).unwrap();
        let error = playback
            .control_with_guard(transport(&first, ControlAction::Back), None)
            .unwrap_err();
        assert_eq!(error.code, "PERSISTENCE_FAILED");
        let retained = playback.snapshot().unwrap();
        assert_eq!(retained.generation_id, first.generation_id);
        assert_ne!(retained.resume_epoch, first.back_epoch);
        assert!(retained.playback.pending_back.is_none());
        assert!(!playback.output_gate().load(Ordering::Acquire));
        assert!(!super::super::commands::authorize_prepared_back(
            &playback,
            &first.generation_id,
            first.back_epoch,
            &pending.operation_id,
            true,
            || {
                if playback.control_epoch() != first.back_epoch {
                    return false;
                }
                playback.output_gate().store(true, Ordering::Release);
                true
            },
        ));
        assert!(!playback.output_gate().load(Ordering::Acquire));

        db.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_replacement_back")
            .unwrap();
        playback.publish_event_at_epoch(
            first.generation_id,
            PlaybackEvent::BackCommitted {
                operation_id: pending.operation_id.clone(),
            },
            first.back_epoch,
        );
        let after_worker = playback.snapshot().unwrap();
        assert!(after_worker.playback.back_outcome.is_none());
        assert_eq!(after_worker.playback.status, PlaybackStatus::Error);
        assert!(!playback.output_gate().load(Ordering::Acquire));
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn preview_pause_supersedes_pending_back_without_leaving_it_stuck() {
        let (_db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let preview = playback
            .preview_with_guard(preview_params(&main, "preview-back-race"), None)
            .unwrap();
        let back = playback
            .control_with_guard(transport(&preview, ControlAction::Back), None)
            .unwrap();
        let operation_id = back
            .playback
            .pending_back
            .as_ref()
            .unwrap()
            .operation_id
            .clone();
        let paused = playback
            .control_with_guard(transport(&back, ControlAction::Pause), None)
            .unwrap();
        assert_eq!(paused.playback.status, PlaybackStatus::Paused);
        assert!(paused.playback.pending_back.is_none());

        playback.publish_event_at_epoch(
            back.generation_id,
            PlaybackEvent::BackCommitted { operation_id },
            back.back_epoch,
        );
        let current = playback.snapshot().unwrap();
        assert_eq!(current.playback.status, PlaybackStatus::Paused);
        assert!(current.playback.pending_back.is_none());
        assert!(current.playback.back_outcome.is_none());
    }

    #[test]
    fn failed_back_transaction_keeps_committed_cursor_and_inhibits_audio() {
        let (db, playback, snapshot, _rows) = repeated_back_fixture();
        let stored = db.load_playback_session().unwrap().unwrap();
        db.conn.lock().unwrap().execute_batch(
            "CREATE TEMP TRIGGER fail_back BEFORE UPDATE ON playback_sessions BEGIN SELECT RAISE(ABORT,'injected back failure'); END;",
        ).unwrap();
        let error = playback
            .control_with_guard(transport(&snapshot, ControlAction::Back), None)
            .unwrap_err();
        assert_eq!(error.code, "PERSISTENCE_FAILED");
        let unchanged = db.load_playback_session().unwrap().unwrap();
        assert_eq!(
            unchanged.current_occurrence_id,
            stored.current_occurrence_id
        );
        assert_eq!(unchanged.position_ms, stored.position_ms);
        let failed = playback.snapshot().unwrap();
        assert_eq!(
            failed.playback.error.as_ref().unwrap().code,
            "PERSISTENCE_FAILED"
        );
        assert!(!playback.output_gate().load(Ordering::Acquire));
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn review_pause_rejects_late_worker_activity() {
        let (_, playback, selected) = queued();
        playback
            .control_with_guard(transport(&selected, ControlAction::Pause), None)
            .unwrap();
        playback.publish_event(selected.generation_id.clone(), PlaybackEvent::Active);
        playback.publish_event(selected.generation_id.clone(), PlaybackEvent::Buffering);
        assert_eq!(playback.snapshot().unwrap().state, TransportState::Paused);
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn review_resume_rejects_activity_observed_before_pause() {
        let (_, playback, selected) = queued();
        let old_epoch = playback.control_epoch();
        playback
            .control_with_guard(transport(&selected, ControlAction::Pause), None)
            .unwrap();
        playback
            .control_with_guard(transport(&selected, ControlAction::Resume), None)
            .unwrap();
        playback.publish_event_at_epoch(
            selected.generation_id.clone(),
            PlaybackEvent::Active,
            old_epoch,
        );
        assert_eq!(
            playback.snapshot().unwrap().playback.status,
            PlaybackStatus::Loading
        );
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn review_command_identity_is_shared_across_apply_and_control() {
        let (_, playback, selected) = queued();
        let mut pause = transport(&selected, ControlAction::Pause);
        let apply = params(
            &selected,
            SessionOperation::PlayTrack {
                source: TrackSource {
                    server_id: "server".into(),
                    track_id: "track".into(),
                },
            },
        );
        pause.command_id = apply.command_id.clone();
        playback.control_with_guard(pause, None).unwrap();
        assert_eq!(playback.apply(apply).unwrap_err().code, "COMMAND_ID_REUSED");
        let apply = params(
            &selected,
            SessionOperation::PlayTrack {
                source: TrackSource {
                    server_id: "server".into(),
                    track_id: "track".into(),
                },
            },
        );
        let id = apply.command_id.clone();
        playback.apply(apply).unwrap();
        let mut pause = transport(&playback.snapshot().unwrap(), ControlAction::Pause);
        pause.command_id = id;
        assert_eq!(
            playback.control_with_guard(pause, None).unwrap_err().code,
            "COMMAND_ID_REUSED"
        );
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn review_resume_active_keeps_active_state() {
        let (_, playback, selected) = queued();
        playback
            .control_with_guard(transport(&selected, ControlAction::Resume), None)
            .unwrap();
        playback.publish_event(selected.generation_id.clone(), PlaybackEvent::Active);
        let active = playback.snapshot().unwrap();
        let resumed = playback
            .control_with_guard(transport(&active, ControlAction::Resume), None)
            .unwrap();
        assert_eq!(resumed.playback.status, PlaybackStatus::Active);
        assert_eq!(resumed.state_sequence, active.state_sequence);
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn review_replayed_commands_never_reissue_audio_effects() {
        let (_, playback, selected) = queued();
        let play = params(
            &selected,
            SessionOperation::PlayTrack {
                source: TrackSource {
                    server_id: "server".into(),
                    track_id: "track".into(),
                },
            },
        );
        assert!(playback.apply(play.clone()).unwrap().start_audio);
        assert!(!playback.apply(play).unwrap().start_audio);
        let loading = playback.snapshot().unwrap();
        let paused = playback
            .control_with_guard(transport(&loading, ControlAction::Pause), None)
            .unwrap();
        let resume = transport(&paused, ControlAction::Resume);
        let accepted = playback.control_with_guard(resume.clone(), None).unwrap();
        assert!(accepted.resume_audio);
        playback
            .control_with_guard(transport(&accepted, ControlAction::Pause), None)
            .unwrap();
        assert!(
            !playback
                .control_with_guard(resume, None)
                .unwrap()
                .resume_audio
        );
        assert!(!playback.output_gate().load(Ordering::Acquire));
        assert!(
            !serde_json::to_value(accepted)
                .unwrap()
                .as_object()
                .unwrap()
                .contains_key("resumeAudio")
        );
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn review_terminal_event_survives_full_command_mailbox() {
        let (_, playback, selected) = queued();
        let guard = playback.inner.lock().unwrap();
        let mut replies = Vec::new();
        for _ in 0..65 {
            let (tx, rx) = mpsc::channel();
            if playback
                .command_tx
                .try_send(OwnerCommand::Snapshot(tx))
                .is_ok()
            {
                replies.push(rx);
            }
        }
        let sender = playback.clone();
        let generation = selected.generation_id;
        let (done_tx, done_rx) = mpsc::channel();
        let publisher = std::thread::spawn(move || {
            sender.publish_event(
                generation,
                PlaybackEvent::Failed {
                    code: "SOURCE_UNAVAILABLE".into(),
                    retryable: true,
                },
            );
            done_tx.send(()).unwrap();
        });
        let _ = done_rx.recv_timeout(Duration::from_millis(25));
        drop(guard);
        publisher.join().unwrap();
        for reply in replies {
            reply.recv().unwrap().unwrap();
        }
        assert_eq!(
            playback.snapshot().unwrap().playback.status,
            PlaybackStatus::Error
        );
        assert!(playback.events.lock().unwrap().len() <= 3);
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn append_preserves_active_generation_and_control_dedup_is_payload_checked() {
        let (_db, playback, queued) = queued();
        let generation = queued.generation_id.clone();
        let current = queued.current.as_ref().unwrap().occurrence_id.clone();
        playback
            .control_with_guard(transport(&queued, ControlAction::Resume), None)
            .unwrap();
        playback.publish_event(generation.clone(), PlaybackEvent::Active);

        let active = playback.snapshot().unwrap();
        let appended = playback
            .apply(params(
                &active,
                SessionOperation::AppendQueue {
                    sources: vec![TrackSource {
                        server_id: "other-server".into(),
                        track_id: "other-track".into(),
                    }],
                },
            ))
            .unwrap();
        let after_append = playback.snapshot().unwrap();
        assert_eq!(appended.generation_id, generation);
        assert_eq!(after_append.current.unwrap().occurrence_id, current);
        assert_eq!(after_append.state, TransportState::Playing);
        assert_eq!(after_append.playback.status, PlaybackStatus::Active);

        let pause = ControlParams {
            schema_version: 1,
            instance_id: after_append.instance_id.clone(),
            session_id: after_append.session_id.clone(),
            command_id: Uuid::new_v4().to_string(),
            expected_generation_id: generation,
            occurrence_id: current,
            action: ControlAction::Pause,
        };
        let first = playback.control_with_guard(pause.clone(), None).unwrap();
        let replay = playback.control_with_guard(pause.clone(), None).unwrap();
        assert_eq!(first.state_sequence, replay.state_sequence);

        let mut changed = pause;
        changed.action = ControlAction::Resume;
        assert_eq!(
            playback.control_with_guard(changed, None).unwrap_err().code,
            "COMMAND_ID_REUSED"
        );
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn native_toggle_is_resolved_in_owner_order() {
        let (_db, playback, selected) = queued();
        let first = playback
            .native_control(NativeControlIntent::Toggle, None)
            .unwrap();
        assert_eq!(first.playback.status, PlaybackStatus::Loading);
        let second = playback
            .native_control(NativeControlIntent::Toggle, None)
            .unwrap();
        assert_eq!(second.playback.status, PlaybackStatus::Paused);
        assert_eq!(second.current, selected.current);
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn native_controls_use_current_identity_and_preserve_queue() {
        let (_db, playback, selected) = queued();
        let occurrence = selected.current.as_ref().unwrap().occurrence_id.clone();
        let stopped = playback
            .native_control(NativeControlIntent::Stop, None)
            .unwrap();
        assert_eq!(stopped.playback.status, PlaybackStatus::Stopped);
        assert_eq!(stopped.position_ms, 0);
        assert_eq!(stopped.current.unwrap().occurrence_id, occurrence);
        assert_eq!(stopped.total_occurrence_count, 1);
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn native_control_rejects_empty_and_fenced_sessions() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db, "owner".into());
        assert_eq!(
            playback
                .native_control(NativeControlIntent::Play, None)
                .unwrap_err()
                .code,
            "RESUME_UNAVAILABLE"
        );
        let shutdown = playback.begin_shutdown_checkpoint().unwrap();
        shutdown.recv().unwrap().unwrap();
        assert_eq!(
            playback
                .native_control(NativeControlIntent::Pause, None)
                .unwrap_err()
                .code,
            "DAEMON_STOPPED"
        );
        playback.stop_and_join().unwrap();
    }

    fn qualified_seek(playback: &PlaybackSession, snapshot: &SessionSnapshot) -> SessionSnapshot {
        let source = snapshot.current.as_ref().unwrap().source.clone();
        playback.publish_event(
            snapshot.generation_id.clone(),
            PlaybackEvent::Resolved {
                metadata: PlaybackTrackMetadata {
                    source,
                    title: "fixture".into(),
                    artist: None,
                    album: None,
                },
                duration_ms: Some(10_000),
                representation: "wav".into(),
                selected_quality: crate::playback::model::SelectedPlaybackQuality::fixture("wav"),
                seek: SeekCapability::jellyfin_pcm_wav(),
            },
        );
        playback.snapshot().unwrap()
    }

    fn seek(snapshot: &SessionSnapshot, position_ms: u64) -> SeekParams {
        SeekParams {
            schema_version: 1,
            instance_id: snapshot.instance_id.clone(),
            session_id: snapshot.session_id.clone(),
            command_id: Uuid::new_v4().to_string(),
            expected_generation_id: snapshot.generation_id.clone(),
            occurrence_id: snapshot.current.as_ref().unwrap().occurrence_id.clone(),
            position_ms,
        }
    }

    #[test]
    fn seek_rejects_unavailable_and_out_of_bounds_without_mutation() {
        let (_, playback, selected) = queued();
        let before = playback.snapshot().unwrap();
        assert_eq!(
            playback
                .seek_with_guard(seek(&before, 1), None)
                .unwrap_err()
                .code,
            "SEEK_UNAVAILABLE"
        );
        let qualified = qualified_seek(&playback, &selected);
        assert_eq!(
            playback
                .seek_with_guard(seek(&qualified, 10_001), None)
                .unwrap_err()
                .code,
            "INVALID_SEEK"
        );
        let after = playback.snapshot().unwrap();
        assert_eq!(after.generation_id, qualified.generation_id);
        assert_eq!(after.position_ms, qualified.position_ms);
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn seek_keeps_requested_target_pending_until_matching_commit() {
        let (_, playback, selected) = queued();
        let qualified = qualified_seek(&playback, &selected);
        let request = seek(&qualified, 4_000);
        let operation = request.command_id.clone();
        let pending = playback.seek_with_guard(request.clone(), None).unwrap();
        assert_eq!(pending.position_ms, qualified.position_ms);
        assert_eq!(pending.queue_revision, qualified.queue_revision);
        assert_eq!(pending.current, qualified.current);
        assert_eq!(
            pending
                .playback
                .pending_seek
                .as_ref()
                .unwrap()
                .requested_position_ms,
            4_000
        );
        let replay = playback.seek_with_guard(request, None).unwrap();
        assert_eq!(replay.generation_id, pending.generation_id);
        assert!(!replay.seek_audio);
        playback.publish_event_at_epoch(
            pending.generation_id.clone(),
            PlaybackEvent::SeekCommitted {
                operation_id: operation,
                requested_position_ms: 4_000,
                actual_position_ms: 4_012,
            },
            pending.seek_epoch,
        );
        let committed = playback.snapshot().unwrap();
        assert_eq!(committed.position_ms, 4_012);
        assert!(committed.playback.pending_seek.is_none());
        assert_eq!(
            committed.playback.seek_outcome.unwrap().actual_position_ms,
            Some(4_012)
        );
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn exact_end_seek_commits_terminal_cursor_and_checkpoints() {
        let (_, playback, selected) = queued();
        let qualified = qualified_seek(&playback, &selected);
        let completed = playback
            .seek_with_guard(seek(&qualified, 10_000), None)
            .unwrap();
        assert_eq!(completed.position_ms, 10_000);
        assert_eq!(completed.checkpointed_position_ms, 10_000);
        assert_eq!(completed.playback.status, PlaybackStatus::Completed);
        assert!(!completed.seek_audio);
        assert_eq!(completed.queue_revision, qualified.queue_revision);
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn restored_exact_end_resume_normalizes_to_zero_after_duration_resolves() {
        let (db, playback, selected) = queued();
        let qualified = qualified_seek(&playback, &selected);
        playback
            .seek_with_guard(seek(&qualified, 10_000), None)
            .unwrap();
        playback.stop_and_join().unwrap();

        let restored = PlaybackSession::restore(db, "seek-end-restore".into());
        let paused = restored.snapshot().unwrap();
        assert_eq!(paused.position_ms, 10_000);
        let loading = restored
            .control_with_guard(
                ControlParams {
                    schema_version: 1,
                    instance_id: paused.instance_id,
                    session_id: paused.session_id,
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: paused.generation_id,
                    occurrence_id: paused.current.as_ref().unwrap().occurrence_id.clone(),
                    action: ControlAction::Resume,
                },
                None,
            )
            .unwrap();
        assert_eq!(loading.position_ms, 10_000);
        restored.publish_event(
            loading.generation_id,
            PlaybackEvent::Resolved {
                metadata: PlaybackTrackMetadata {
                    source: loading.current.unwrap().source,
                    title: "fixture".into(),
                    artist: None,
                    album: None,
                },
                duration_ms: Some(10_000),
                representation: "wav".into(),
                selected_quality: crate::playback::model::SelectedPlaybackQuality::fixture("wav"),
                seek: SeekCapability::jellyfin_pcm_wav(),
            },
        );
        assert_eq!(restored.snapshot().unwrap().position_ms, 0);
        restored.stop_and_join().unwrap();
    }

    #[test]
    fn successful_seek_is_durable_but_pending_target_is_not() {
        let (db, playback, selected) = queued();
        let qualified = qualified_seek(&playback, &selected);
        let first = seek(&qualified, 4_000);
        let first_operation = first.command_id.clone();
        let pending = playback.seek_with_guard(first, None).unwrap();
        assert_eq!(db.load_playback_session().unwrap().unwrap().position_ms, 0);
        playback.publish_event_at_epoch(
            pending.generation_id,
            PlaybackEvent::SeekCommitted {
                operation_id: first_operation,
                requested_position_ms: 4_000,
                actual_position_ms: 4_012,
            },
            pending.seek_epoch,
        );
        assert_eq!(playback.snapshot().unwrap().checkpointed_position_ms, 4_012);
        playback.stop_and_join().unwrap();
        let restored = PlaybackSession::restore(db, "seek-restore".into());
        assert_eq!(restored.snapshot().unwrap().position_ms, 4_012);
        restored.stop_and_join().unwrap();
    }

    #[test]
    fn failed_seek_checkpoint_is_observable_and_retryable() {
        let (db, playback, selected) = queued();
        let qualified = qualified_seek(&playback, &selected);
        let request = seek(&qualified, 4_000);
        let operation_id = request.command_id.clone();
        let pending = playback.seek_with_guard(request, None).unwrap();
        db.conn.lock().unwrap().execute_batch("CREATE TRIGGER fail_seek_position BEFORE UPDATE OF position_ms ON playback_sessions BEGIN SELECT RAISE(ABORT,'test'); END").unwrap();
        playback.publish_event_at_epoch(
            pending.generation_id,
            PlaybackEvent::SeekCommitted {
                operation_id,
                requested_position_ms: 4_000,
                actual_position_ms: 4_012,
            },
            pending.seek_epoch,
        );
        let failed = playback.snapshot().unwrap();
        assert_eq!(failed.position_ms, 4_012);
        assert_eq!(failed.checkpointed_position_ms, 0);
        assert_eq!(failed.persistence.status, "error");
        db.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_seek_position")
            .unwrap();
        playback.final_checkpoint().unwrap();
        let retried = playback.snapshot().unwrap();
        assert_eq!(retried.checkpointed_position_ms, 4_012);
        assert_eq!(retried.persistence.status, "ok");
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn pause_during_seek_preserves_paused_intent_and_stale_commit_is_fenced() {
        let (_, playback, selected) = queued();
        let qualified = qualified_seek(&playback, &selected);
        let first = seek(&qualified, 2_000);
        let first_operation = first.command_id.clone();
        let first_pending = playback.seek_with_guard(first, None).unwrap();
        playback
            .control_with_guard(
                ControlParams {
                    schema_version: 1,
                    instance_id: first_pending.instance_id.clone(),
                    session_id: first_pending.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: first_pending.generation_id.clone(),
                    occurrence_id: first_pending
                        .current
                        .as_ref()
                        .unwrap()
                        .occurrence_id
                        .clone(),
                    action: ControlAction::Pause,
                },
                None,
            )
            .unwrap();
        let paused = playback.snapshot().unwrap();
        assert!(paused.playback.pending_seek.is_some());
        let second = seek(&paused, 6_000);
        let second_operation = second.command_id.clone();
        let second_pending = playback.seek_with_guard(second, None).unwrap();
        playback.publish_event_at_epoch(
            first_pending.generation_id,
            PlaybackEvent::SeekCommitted {
                operation_id: first_operation,
                requested_position_ms: 2_000,
                actual_position_ms: 2_000,
            },
            first_pending.seek_epoch,
        );
        assert_eq!(playback.snapshot().unwrap().position_ms, 0);
        playback.publish_event_at_epoch(
            second_pending.generation_id,
            PlaybackEvent::SeekCommitted {
                operation_id: second_operation,
                requested_position_ms: 6_000,
                actual_position_ms: 6_000,
            },
            second_pending.seek_epoch,
        );
        let committed = playback.snapshot().unwrap();
        assert_eq!(committed.position_ms, 6_000);
        assert_eq!(committed.state, TransportState::Paused);
        assert_eq!(committed.playback.status, PlaybackStatus::Paused);
        playback.stop_and_join().unwrap();
    }

    #[test]
    fn native_relative_seek_clamps_protocol_boundaries_before_common_admission() {
        let (_, playback, selected) = queued();
        let _ = qualified_seek(&playback, &selected);
        let zero = playback
            .native_control(NativeControlIntent::SeekRelative(-30_000), None)
            .unwrap();
        assert_eq!(zero.playback.pending_seek.unwrap().requested_position_ms, 0);
        playback.publish_event_at_epoch(
            zero.generation_id.clone(),
            PlaybackEvent::SeekCommitted {
                operation_id: zero
                    .playback
                    .seek_outcome
                    .as_ref()
                    .unwrap()
                    .operation_id
                    .clone(),
                requested_position_ms: 0,
                actual_position_ms: 0,
            },
            zero.seek_epoch,
        );
        let committed = playback.snapshot().unwrap();
        let end = playback
            .native_control(NativeControlIntent::SeekRelative(30_000), None)
            .unwrap();
        assert_eq!(end.position_ms, 10_000);
        assert_eq!(end.playback.status, PlaybackStatus::Completed);
        assert_eq!(end.current, committed.current);
        playback.stop_and_join().unwrap();
    }
    #[test]
    fn review_backward_seek_accepts_progress_and_checkpoints_before_old_cursor() {
        let (db, playback, selected) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let qualified = qualified_seek(&playback, &selected);
        let occurrence = qualified.current.as_ref().unwrap().occurrence_id.clone();
        playback
            .report_progress(&qualified.generation_id, &occurrence, 1, 8_000)
            .unwrap();
        playback.final_checkpoint().unwrap();
        let before = playback.snapshot().unwrap();
        let pending = playback
            .seek_with_guard(seek(&before, 2_000), None)
            .unwrap();
        playback.publish_event_at_epoch(
            pending.generation_id.clone(),
            PlaybackEvent::SeekCommitted {
                operation_id: pending.playback.pending_seek.unwrap().operation_id,
                requested_position_ms: 2_000,
                actual_position_ms: 2_012,
            },
            pending.seek_epoch,
        );
        assert_eq!(playback.snapshot().unwrap().position_ms, 2_012);
        playback
            .report_progress(&pending.generation_id, &occurrence, 1, 2_100)
            .unwrap();
        playback.final_checkpoint().unwrap();
        assert_eq!(playback.snapshot().unwrap().position_ms, 2_100);
        assert_eq!(
            db.load_playback_session().unwrap().unwrap().position_ms,
            2_100
        );
    }

    #[test]
    fn review_seek_pipeline_failure_after_commit_is_terminal() {
        for code in ["DECODE_FAILED", "SOURCE_UNAVAILABLE", "OUTPUT_LOST"] {
            let (_, playback, selected) = queued();
            let _cleanup = OwnerThreadCleanup(playback.clone());
            let qualified = qualified_seek(&playback, &selected);
            let pending = playback
                .seek_with_guard(seek(&qualified, 2_000), None)
                .unwrap();
            let operation = pending.playback.pending_seek.unwrap().operation_id;
            playback.publish_event_at_epoch(
                pending.generation_id.clone(),
                PlaybackEvent::SeekCommitted {
                    operation_id: operation.clone(),
                    requested_position_ms: 2_000,
                    actual_position_ms: 2_012,
                },
                pending.seek_epoch,
            );
            // Do not drain the commit first: the error must not coalesce it away.
            playback.publish_event_at_epoch(
                pending.generation_id.clone(),
                PlaybackEvent::SeekPipelineFailed {
                    operation_id: operation,
                    code: code.into(),
                    retryable: true,
                },
                pending.seek_epoch,
            );
            let failed = playback.snapshot().unwrap();
            assert_eq!(failed.playback.status, PlaybackStatus::Error);
            assert_eq!(failed.playback.error.unwrap().code, code);
            assert_eq!(failed.position_ms, 2_012);
            assert_eq!(failed.playback.seek_outcome.unwrap().status, "succeeded");
            assert!(!playback.output_gate().load(Ordering::Acquire));
        }
    }

    #[test]
    fn review_seek_pipeline_failure_before_commit_keeps_old_cursor() {
        let (_, playback, selected) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let qualified = qualified_seek(&playback, &selected);
        let pending = playback
            .seek_with_guard(seek(&qualified, 2_000), None)
            .unwrap();
        playback.publish_event_at_epoch(
            pending.generation_id,
            PlaybackEvent::SeekPipelineFailed {
                operation_id: pending.playback.pending_seek.unwrap().operation_id,
                code: "DECODE_FAILED".into(),
                retryable: true,
            },
            pending.seek_epoch,
        );
        let failed = playback.snapshot().unwrap();
        assert_eq!(failed.position_ms, qualified.position_ms);
        assert_eq!(failed.playback.seek_outcome.unwrap().status, "failed");
        assert_eq!(failed.playback.error.unwrap().code, "SEEK_FAILED");
    }

    #[test]
    fn review_qualification_and_resolution_have_independent_slots() {
        let (_, playback, selected) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let resolved = PlaybackEvent::Resolved {
            metadata: PlaybackTrackMetadata {
                source: selected.current.as_ref().unwrap().source.clone(),
                title: "fixture".into(),
                artist: None,
                album: None,
            },
            duration_ms: Some(10_000),
            representation: "wav".into(),
            selected_quality: crate::playback::model::SelectedPlaybackQuality::fixture("wav"),
            seek: SeekCapability::unavailable("seek.validating"),
        };
        let qualified = PlaybackEvent::SeekQualified {
            capability: SeekCapability::jellyfin_pcm_wav(),
            duration_ms: Some(10_500),
        };
        // Exercise coalescing while holding the event queue so the owner cannot drain it.
        let serial = playback
            .generation_guard(&selected.generation_id)
            .unwrap()
            .1;
        {
            let mut events = playback.events.lock().unwrap();
            enqueue_event(
                &mut events,
                serial,
                playback.control_epoch(),
                selected.generation_id.clone(),
                resolved,
            );
            enqueue_event(
                &mut events,
                serial,
                playback.control_epoch(),
                selected.generation_id.clone(),
                qualified,
            );
            assert_eq!(events.len(), 2);
        }
        let snapshot = playback.snapshot().unwrap();
        assert_eq!(
            snapshot.playback.metadata.as_ref().unwrap().title,
            "fixture"
        );
        assert_eq!(snapshot.playback.duration_ms, Some(10_500));
        assert!(snapshot.playback.seek.available);
        let completed = playback
            .seek_with_guard(seek(&snapshot, 10_500), None)
            .unwrap();
        assert_eq!(completed.position_ms, 10_500);
    }

    #[test]
    fn terminal_failure_dominates_completion_in_both_delivery_orders() {
        for failed_first in [true, false] {
            let mut events = VecDeque::new();
            let failed = PlaybackEvent::Failed {
                code: "SOURCE_UNAVAILABLE".into(),
                retryable: true,
            };
            let completed = PlaybackEvent::Completed { position_ms: 123 };
            let ordered = if failed_first {
                [failed, completed]
            } else {
                [completed, failed]
            };
            for event in ordered {
                enqueue_event(&mut events, 7, 11, "generation".into(), event);
            }
            assert_eq!(events.len(), 1);
            assert!(matches!(
                events.front().unwrap().3,
                PlaybackEvent::Failed { .. }
            ));
        }
    }

    fn preview_params(snapshot: &SessionSnapshot, track_id: &str) -> PreviewTrackParams {
        PreviewTrackParams {
            schema_version: SCHEMA_VERSION,
            instance_id: snapshot.instance_id.clone(),
            session_id: snapshot.session_id.clone(),
            command_id: Uuid::new_v4().to_string(),
            expected_queue_revision: snapshot.queue_revision.clone(),
            expected_generation_id: snapshot.generation_id.clone(),
            source: TrackSource {
                server_id: "offline".into(),
                track_id: track_id.into(),
            },
        }
    }

    #[test]
    fn back_restarts_preview_without_touching_main_attempt_cursor_or_return_intent() {
        let (db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let main_id = main.current.as_ref().unwrap().occurrence_id.clone();
        let main_attempts = db
            .playback_attempts(&main.session_id, None, 20)
            .unwrap()
            .len();
        let preview = playback
            .preview_with_guard(preview_params(&main, "back-preview"), None)
            .unwrap();
        let audition_id = preview.current.as_ref().unwrap().occurrence_id.clone();
        playback
            .report_progress(&preview.generation_id, &audition_id, 1, 8_000)
            .unwrap();
        let restarted = playback
            .control_with_guard(transport(&preview, ControlAction::Back), None)
            .unwrap();
        assert_eq!(restarted.mode, PlaybackMode::Preview);
        assert_eq!(
            restarted.current.as_ref().unwrap().occurrence_id,
            audition_id
        );
        assert_eq!(restarted.position_ms, 0);
        assert_eq!(
            restarted.main_current.as_ref().unwrap().occurrence_id,
            main_id
        );
        assert_eq!(
            restarted.preview.as_ref().unwrap().saved_main_position_ms,
            main.position_ms
        );
        assert_eq!(
            db.playback_attempts(&main.session_id, None, 20)
                .unwrap()
                .len(),
            main_attempts
        );
        let persisted = db.load_playback_audition().unwrap().unwrap();
        assert!(persisted.coverage_unknown);
        assert!(persisted.seek_discontinuous);
    }

    #[test]
    fn preview_replacement_preserves_one_main_and_stop_returns_paused_at_saved_position() {
        let (db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let main_occurrence = main.current.as_ref().unwrap().occurrence_id.clone();
        playback
            .report_progress(&main.generation_id, &main_occurrence, 1, 4_200)
            .unwrap();
        playback.final_checkpoint().unwrap();
        let main = playback.snapshot().unwrap();

        let first = playback
            .preview_with_guard(preview_params(&main, "audition-a"), None)
            .unwrap();
        assert_eq!(first.mode, PlaybackMode::Preview);
        assert_eq!(
            first.current.as_ref().unwrap().source.track_id,
            "audition-a"
        );
        assert_eq!(first.queue_revision, main.queue_revision);
        assert_eq!(first.occurrences, main.occurrences);
        let summary = first.preview.as_ref().unwrap();
        assert_eq!(
            summary.saved_main_occurrence_id.as_deref(),
            Some(main_occurrence.as_str())
        );
        assert_eq!(summary.saved_main_position_ms, 4_200);

        let second = playback
            .preview_with_guard(preview_params(&first, "audition-b"), None)
            .unwrap();
        assert_eq!(
            second.current.as_ref().unwrap().source.track_id,
            "audition-b"
        );
        assert_eq!(
            second.preview.as_ref().unwrap().saved_main_position_ms,
            4_200
        );
        assert_eq!(db.playback_count(&main.session_id).unwrap(), 1);

        let next = ControlParams {
            schema_version: SCHEMA_VERSION,
            instance_id: second.instance_id.clone(),
            session_id: second.session_id.clone(),
            command_id: Uuid::new_v4().to_string(),
            expected_generation_id: second.generation_id.clone(),
            occurrence_id: second.current.as_ref().unwrap().occurrence_id.clone(),
            action: ControlAction::Next,
        };
        assert_eq!(
            playback.control_with_guard(next, None).unwrap_err().code,
            "PREVIEW_ACTIVE"
        );

        let returned = playback
            .control_with_guard(
                ControlParams {
                    schema_version: SCHEMA_VERSION,
                    instance_id: second.instance_id.clone(),
                    session_id: second.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: second.generation_id.clone(),
                    occurrence_id: second.current.as_ref().unwrap().occurrence_id.clone(),
                    action: ControlAction::Stop,
                },
                None,
            )
            .unwrap();
        assert_eq!(returned.mode, PlaybackMode::Main);
        assert!(returned.preview.is_none());
        assert_eq!(returned.current.unwrap().occurrence_id, main_occurrence);
        assert_eq!(returned.position_ms, 4_200);
        assert_eq!(returned.state, TransportState::Paused);
    }

    #[test]
    fn preview_natural_completion_returns_saved_intent_and_restart_interrupts_once() {
        let (db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let resumed = playback
            .control_with_guard(
                ControlParams {
                    schema_version: SCHEMA_VERSION,
                    instance_id: main.instance_id.clone(),
                    session_id: main.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: main.generation_id.clone(),
                    occurrence_id: main.current.as_ref().unwrap().occurrence_id.clone(),
                    action: ControlAction::Resume,
                },
                None,
            )
            .unwrap();
        let preview = playback
            .preview_with_guard(preview_params(&resumed, "natural"), None)
            .unwrap();
        playback.publish_event(
            preview.generation_id.clone(),
            PlaybackEvent::Resolved {
                metadata: PlaybackTrackMetadata {
                    source: preview.current.as_ref().unwrap().source.clone(),
                    title: "Natural preview".into(),
                    artist: None,
                    album: None,
                },
                duration_ms: Some(8_000),
                representation: "wav".into(),
                selected_quality: crate::playback::model::SelectedPlaybackQuality::fixture("wav"),
                seek: SeekCapability::jellyfin_pcm_wav(),
            },
        );
        playback
            .report_progress(
                &preview.generation_id,
                &preview.current.as_ref().unwrap().occurrence_id,
                1,
                8_000,
            )
            .unwrap();
        playback.final_checkpoint().unwrap();
        playback.publish_event(
            preview.generation_id,
            PlaybackEvent::Completed { position_ms: 8_000 },
        );
        let returned = playback.snapshot().unwrap();
        assert_eq!(returned.mode, PlaybackMode::Main);
        assert_eq!(returned.state, TransportState::Buffering);
        let outcomes = db.audition_outcomes(None, 100).unwrap();
        assert_eq!(outcomes.last().unwrap().disposition, "naturalCompletion");
        assert!(outcomes.last().unwrap().fully_heard);

        let interrupted = playback
            .preview_with_guard(preview_params(&returned, "interrupted"), None)
            .unwrap();
        assert_eq!(interrupted.mode, PlaybackMode::Preview);
        playback.stop_and_join().unwrap();
        let restored = PlaybackSession::restore(db.clone(), "restored".into());
        assert_eq!(restored.snapshot().unwrap().mode, PlaybackMode::Main);
        restored.stop_and_join().unwrap();
        let restored_again = PlaybackSession::restore(db.clone(), "restored-again".into());
        restored_again.stop_and_join().unwrap();
        let interrupted_count = db
            .audition_outcomes(None, 100)
            .unwrap()
            .iter()
            .filter(|outcome| outcome.disposition == "interrupted")
            .count();
        assert_eq!(interrupted_count, 1);
    }

    #[test]
    fn full_preview_reports_once_without_replacing_main_evidence() {
        let (db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let resumed = playback
            .control_with_guard(
                ControlParams {
                    schema_version: SCHEMA_VERSION,
                    instance_id: main.instance_id.clone(),
                    session_id: main.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: main.generation_id.clone(),
                    occurrence_id: main.current.as_ref().unwrap().occurrence_id.clone(),
                    action: ControlAction::Resume,
                },
                None,
            )
            .unwrap();
        playback.publish_event(resumed.generation_id.clone(), PlaybackEvent::Active);
        let deadline = Instant::now() + Duration::from_secs(1);
        while playback.inner.lock().unwrap().reporting_main.is_none() {
            assert!(Instant::now() < deadline, "main evidence did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        let main_attempt = playback
            .inner
            .lock()
            .unwrap()
            .reporting_main
            .as_ref()
            .unwrap()
            .attempt_id
            .clone();
        let preview = playback
            .preview_with_guard(
                preview_params(&playback.snapshot().unwrap(), "full-preview"),
                None,
            )
            .unwrap();
        let preview_id = preview.current.as_ref().unwrap().occurrence_id.clone();
        playback.publish_event(
            preview.generation_id.clone(),
            PlaybackEvent::Resolved {
                metadata: PlaybackTrackMetadata {
                    source: preview.current.as_ref().unwrap().source.clone(),
                    title: "Preview".into(),
                    artist: None,
                    album: None,
                },
                duration_ms: Some(8_000),
                representation: "wav".into(),
                selected_quality: crate::playback::model::SelectedPlaybackQuality::fixture("wav"),
                seek: SeekCapability::unavailable("test"),
            },
        );
        playback.publish_event(preview.generation_id.clone(), PlaybackEvent::Active);
        playback.publish_event(
            preview.generation_id,
            PlaybackEvent::Completed { position_ms: 8_000 },
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let reports = db.list_live_reports(&main.session_id, 10).unwrap();
            if reports.len() == 1 {
                assert_eq!(reports[0].occurrence_id, preview_id);
                assert_eq!(
                    reports[0].status,
                    super::super::reporting::LiveReportStatus::Pending
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "preview did not journal its listen"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(playback.snapshot().unwrap().mode, PlaybackMode::Main);
        assert_eq!(
            playback
                .inner
                .lock()
                .unwrap()
                .reporting_main
                .as_ref()
                .unwrap()
                .attempt_id,
            main_attempt
        );
    }

    #[test]
    fn ordinary_play_supersedes_preview_and_stale_completion_cannot_restore_main() {
        let (db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let preview = playback
            .preview_with_guard(preview_params(&main, "audition"), None)
            .unwrap();
        let stale_generation = preview.generation_id.clone();

        playback
            .apply(params(
                &preview,
                SessionOperation::ReplaceQueue {
                    sources: vec![TrackSource {
                        server_id: "offline".into(),
                        track_id: "ordinary-play".into(),
                    }],
                },
            ))
            .unwrap();
        let replacement = playback.snapshot().unwrap();
        assert_eq!(replacement.mode, PlaybackMode::Main);
        assert_eq!(
            replacement.current.as_ref().unwrap().source.track_id,
            "ordinary-play"
        );
        assert_eq!(
            db.audition_outcomes(None, 100)
                .unwrap()
                .last()
                .unwrap()
                .disposition,
            "superseded"
        );

        playback.publish_event(
            stale_generation,
            PlaybackEvent::Completed {
                position_ms: 99_000,
            },
        );
        let current = playback.snapshot().unwrap();
        assert_eq!(current.mode, PlaybackMode::Main);
        assert_eq!(
            current.current.as_ref().unwrap().source.track_id,
            "ordinary-play"
        );
    }

    #[test]
    fn preview_without_main_completes_to_idle_and_cannot_return() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db.clone(), "owner".into());
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let empty = playback.snapshot().unwrap();
        let preview = playback
            .preview_with_guard(preview_params(&empty, "standalone-audition"), None)
            .unwrap();
        let return_error = playback
            .control_with_guard(
                ControlParams {
                    schema_version: SCHEMA_VERSION,
                    instance_id: preview.instance_id.clone(),
                    session_id: preview.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: preview.generation_id.clone(),
                    occurrence_id: preview.current.as_ref().unwrap().occurrence_id.clone(),
                    action: ControlAction::ReturnToSession,
                },
                None,
            )
            .unwrap_err();
        assert_eq!(return_error.code, "RETURN_UNAVAILABLE");

        playback.publish_event(
            preview.generation_id,
            PlaybackEvent::Completed { position_ms: 3_000 },
        );
        let completed = playback.snapshot().unwrap();
        assert_eq!(completed.mode, PlaybackMode::Main);
        assert_eq!(completed.state, TransportState::Idle);
        assert!(completed.current.is_none());
        let outcomes = db.audition_outcomes(None, 100).unwrap();
        let outcome = outcomes.last().unwrap();
        assert_eq!(outcome.disposition, "naturalCompletion");
        assert!(!outcome.fully_heard);
    }

    #[test]
    fn failed_return_keeps_main_paused_at_saved_position() {
        let (_db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let main_occurrence = main.current.as_ref().unwrap().occurrence_id.clone();
        playback
            .report_progress(&main.generation_id, &main_occurrence, 1, 4_200)
            .unwrap();
        playback.final_checkpoint().unwrap();
        let resumed = playback
            .control_with_guard(
                ControlParams {
                    schema_version: SCHEMA_VERSION,
                    instance_id: main.instance_id.clone(),
                    session_id: main.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: main.generation_id.clone(),
                    occurrence_id: main_occurrence.clone(),
                    action: ControlAction::Resume,
                },
                None,
            )
            .unwrap();
        let preview = playback
            .preview_with_guard(preview_params(&resumed, "failed-return"), None)
            .unwrap();
        let returning = playback
            .control_with_guard(
                ControlParams {
                    schema_version: SCHEMA_VERSION,
                    instance_id: preview.instance_id.clone(),
                    session_id: preview.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: preview.generation_id.clone(),
                    occurrence_id: preview.current.as_ref().unwrap().occurrence_id.clone(),
                    action: ControlAction::ReturnToSession,
                },
                None,
            )
            .unwrap();
        assert_eq!(returning.position_ms, 4_200);
        playback.publish_event(
            returning.generation_id,
            PlaybackEvent::Failed {
                code: "SOURCE_UNAVAILABLE".into(),
                retryable: true,
            },
        );
        let failed = playback.snapshot().unwrap();
        assert_eq!(failed.mode, PlaybackMode::Main);
        assert_eq!(failed.state, TransportState::Paused);
        assert_eq!(failed.position_ms, 4_200);
        assert_eq!(
            failed.playback.error.as_ref().unwrap().code,
            "PREVIEW_RETURN_FAILED"
        );
        assert!(failed.playback.error.as_ref().unwrap().retryable);
        let stopped = playback
            .control_with_guard(
                ControlParams {
                    schema_version: SCHEMA_VERSION,
                    instance_id: failed.instance_id.clone(),
                    session_id: failed.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: failed.generation_id.clone(),
                    occurrence_id: failed.current.as_ref().unwrap().occurrence_id.clone(),
                    action: ControlAction::Stop,
                },
                None,
            )
            .unwrap();
        assert_eq!(stopped.position_ms, 4_200);
        assert_eq!(stopped.state, TransportState::Paused);
    }

    #[test]
    fn retrying_failed_preview_records_terminal_attempt_and_uses_new_identity() {
        let (db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let preview = playback
            .preview_with_guard(preview_params(&main, "retry-preview"), None)
            .unwrap();
        let failed_attempt = preview.current.as_ref().unwrap().occurrence_id.clone();
        playback.publish_event(
            preview.generation_id,
            PlaybackEvent::Failed {
                code: "DECODE_FAILED".into(),
                retryable: true,
            },
        );
        let failed = playback.snapshot().unwrap();
        assert_eq!(
            failed.playback.error.as_ref().unwrap().code,
            "PREVIEW_FAILED"
        );

        let retried = playback
            .control_with_guard(
                ControlParams {
                    schema_version: SCHEMA_VERSION,
                    instance_id: failed.instance_id.clone(),
                    session_id: failed.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: failed.generation_id.clone(),
                    occurrence_id: failed_attempt.clone(),
                    action: ControlAction::Retry,
                },
                None,
            )
            .unwrap();
        assert_ne!(
            retried.current.as_ref().unwrap().occurrence_id,
            failed_attempt
        );
        let outcome = db.audition_outcomes(None, 100).unwrap().pop().unwrap();
        assert_eq!(outcome.audition_id, failed_attempt);
        assert_eq!(outcome.disposition, "technicalFailure");
        assert_eq!(outcome.failure_code.as_deref(), Some("DECODE_FAILED"));
    }

    #[test]
    fn preview_seek_and_native_controls_target_the_audition_identity() {
        let (_db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let preview = playback
            .preview_with_guard(preview_params(&main, "controlled-preview"), None)
            .unwrap();
        playback.publish_event(
            preview.generation_id.clone(),
            PlaybackEvent::Resolved {
                metadata: PlaybackTrackMetadata {
                    source: preview.current.as_ref().unwrap().source.clone(),
                    title: "Controlled preview".into(),
                    artist: None,
                    album: None,
                },
                duration_ms: Some(10_000),
                representation: "wav".into(),
                selected_quality: crate::playback::model::SelectedPlaybackQuality::fixture("wav"),
                seek: SeekCapability::jellyfin_pcm_wav(),
            },
        );
        let qualified = playback.snapshot().unwrap();
        let seeking = playback
            .seek_with_guard(seek(&qualified, 2_000), None)
            .unwrap();
        assert_eq!(
            seeking.current.as_ref().unwrap().occurrence_id,
            qualified.current.as_ref().unwrap().occurrence_id
        );
        playback.publish_event_at_epoch(
            seeking.generation_id.clone(),
            PlaybackEvent::SeekCommitted {
                operation_id: seeking
                    .playback
                    .pending_seek
                    .as_ref()
                    .unwrap()
                    .operation_id
                    .clone(),
                requested_position_ms: 2_000,
                actual_position_ms: 2_000,
            },
            seeking.seek_epoch,
        );
        let paused = playback
            .native_control(NativeControlIntent::Pause, None)
            .unwrap();
        assert_eq!(paused.mode, PlaybackMode::Preview);
        assert_eq!(paused.state, TransportState::Paused);
        assert_eq!(
            playback
                .native_control(NativeControlIntent::Next, None)
                .unwrap_err()
                .code,
            "PREVIEW_ACTIVE"
        );
    }

    #[test]
    fn failed_preview_is_recorded_before_stop_and_nonretryable_retry_is_rejected() {
        let (db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let preview = playback
            .preview_with_guard(preview_params(&main, "terminal-failure"), None)
            .unwrap();
        playback.publish_event(
            preview.generation_id,
            PlaybackEvent::Failed {
                code: "FORMAT_UNSUPPORTED".into(),
                retryable: false,
            },
        );
        let failed = playback.snapshot().unwrap();
        let retry = ControlParams {
            schema_version: SCHEMA_VERSION,
            instance_id: failed.instance_id.clone(),
            session_id: failed.session_id.clone(),
            command_id: Uuid::new_v4().to_string(),
            expected_generation_id: failed.generation_id.clone(),
            occurrence_id: failed.current.as_ref().unwrap().occurrence_id.clone(),
            action: ControlAction::Retry,
        };
        assert_eq!(
            playback.control_with_guard(retry, None).unwrap_err().code,
            "RETRY_UNAVAILABLE"
        );
        let stop = ControlParams {
            schema_version: SCHEMA_VERSION,
            instance_id: failed.instance_id,
            session_id: failed.session_id,
            command_id: Uuid::new_v4().to_string(),
            expected_generation_id: failed.generation_id,
            occurrence_id: failed.current.unwrap().occurrence_id,
            action: ControlAction::Stop,
        };
        playback.control_with_guard(stop, None).unwrap();
        let outcome = db.audition_outcomes(None, 100).unwrap().pop().unwrap();
        assert_eq!(outcome.disposition, "technicalFailure");
        assert_eq!(outcome.failure_code.as_deref(), Some("FORMAT_UNSUPPORTED"));
    }

    #[test]
    fn preview_persistence_failures_leave_the_prior_transport_coherently_paused() {
        let (db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let first = playback
            .preview_with_guard(preview_params(&main, "first-preview"), None)
            .unwrap();
        let first_id = first.current.as_ref().unwrap().occurrence_id.clone();
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TEMP TRIGGER fail_preview_replacement
                 BEFORE INSERT ON playback_audition
                 BEGIN SELECT RAISE(ABORT, 'injected replacement failure'); END;",
            )
            .unwrap();
        let error = playback
            .preview_with_guard(preview_params(&first, "replacement"), None)
            .unwrap_err();
        assert_eq!(error.code, "PERSISTENCE_FAILED");
        let preserved = playback.snapshot().unwrap();
        assert_eq!(preserved.current.as_ref().unwrap().occurrence_id, first_id);
        assert_eq!(preserved.state, TransportState::Paused);
        assert_eq!(preserved.playback.status, PlaybackStatus::Error);
        assert_eq!(
            db.load_playback_audition().unwrap().unwrap().audition_id,
            first_id
        );
        db.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_preview_replacement")
            .unwrap();
    }

    #[test]
    fn natural_completion_persistence_failure_remains_actionable() {
        let (db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let preview = playback
            .preview_with_guard(preview_params(&main, "terminal-write"), None)
            .unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TEMP TRIGGER fail_preview_finish
                 BEFORE DELETE ON playback_audition
                 BEGIN SELECT RAISE(ABORT, 'injected finish failure'); END;",
            )
            .unwrap();
        playback.publish_event(
            preview.generation_id,
            PlaybackEvent::Completed { position_ms: 9_000 },
        );
        let failed = playback.snapshot().unwrap();
        assert_eq!(failed.mode, PlaybackMode::Preview);
        assert_eq!(failed.state, TransportState::Paused);
        assert_eq!(failed.playback.status, PlaybackStatus::Error);
        assert_eq!(
            failed.playback.error.as_ref().unwrap().code,
            "PERSISTENCE_FAILED"
        );
        assert_eq!(failed.persistence.status, "error");
        assert!(db.load_playback_audition().unwrap().is_some());
        db.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_preview_finish")
            .unwrap();
    }

    #[test]
    fn preview_receipts_share_command_namespace_and_expire_after_ten_minutes() {
        let (_db, playback, main) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let request = preview_params(&main, "dedup-preview");
        let command_id = request.command_id.clone();
        let preview = playback.preview_with_guard(request, None).unwrap();
        let mut control = ControlParams {
            schema_version: SCHEMA_VERSION,
            instance_id: preview.instance_id.clone(),
            session_id: preview.session_id.clone(),
            command_id: command_id.clone(),
            expected_generation_id: preview.generation_id.clone(),
            occurrence_id: preview.current.as_ref().unwrap().occurrence_id.clone(),
            action: ControlAction::Pause,
        };
        assert_eq!(
            playback
                .control_with_guard(control.clone(), None)
                .unwrap_err()
                .code,
            "COMMAND_ID_REUSED"
        );
        {
            let mut inner = playback.inner.lock().unwrap();
            inner.preview_dedup.get_mut(&command_id).unwrap().at =
                Instant::now() - Duration::from_secs(601);
        }
        control.command_id = Uuid::new_v4().to_string();
        playback.control_with_guard(control, None).unwrap();
        assert!(
            !playback
                .inner
                .lock()
                .unwrap()
                .preview_dedup
                .contains_key(&command_id)
        );
    }
    #[test]
    fn review_restored_verified_end_restarts_progress_after_media_resolution() {
        let (db, playback, selected) = queued();
        let qualified = qualified_seek(&playback, &selected);
        playback.publish_event(
            qualified.generation_id,
            PlaybackEvent::SeekQualified {
                capability: SeekCapability::jellyfin_pcm_wav(),
                duration_ms: Some(10_500),
            },
        );
        let qualified = playback.snapshot().unwrap();
        playback
            .seek_with_guard(seek(&qualified, 10_500), None)
            .unwrap();
        playback.stop_and_join().unwrap();
        let restored = PlaybackSession::restore(db, "verified-end-restore".into());
        let _cleanup = OwnerThreadCleanup(restored.clone());
        let loading = restored
            .native_control(NativeControlIntent::Play, None)
            .unwrap();
        let occurrence = loading.current.as_ref().unwrap().occurrence_id.clone();
        restored.publish_event(
            loading.generation_id.clone(),
            PlaybackEvent::Resolved {
                metadata: PlaybackTrackMetadata {
                    source: loading.current.unwrap().source,
                    title: "fixture".into(),
                    artist: None,
                    album: None,
                },
                duration_ms: Some(10_000),
                representation: "wav".into(),
                selected_quality: crate::playback::model::SelectedPlaybackQuality::fixture("wav"),
                seek: SeekCapability::unavailable("seek.validating"),
            },
        );
        assert_eq!(restored.snapshot().unwrap().position_ms, 10_500);
        restored.publish_event(
            loading.generation_id.clone(),
            PlaybackEvent::SeekQualified {
                capability: SeekCapability::unavailable("seek.platform_unqualified"),
                duration_ms: Some(10_500),
            },
        );
        assert_eq!(restored.snapshot().unwrap().position_ms, 0);
        restored
            .report_progress(&loading.generation_id, &occurrence, 1, 100)
            .unwrap();
        restored.final_checkpoint().unwrap();
        assert_eq!(restored.snapshot().unwrap().position_ms, 100);
    }

    #[test]
    fn manual_queue_edits_preserve_current_repeats_and_authoritative_order() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db.clone(), "queue-edit-owner".into());
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let initial = playback.snapshot().unwrap();
        let source = |track: &str| TrackSource {
            server_id: "offline".into(),
            track_id: track.into(),
        };
        let admitted = playback
            .apply(params(
                &initial,
                SessionOperation::ReplaceQueue {
                    sources: vec![
                        source("current"),
                        source("repeat"),
                        source("middle"),
                        source("repeat"),
                    ],
                },
            ))
            .unwrap();
        let current_id = admitted.assigned_occurrences[0].occurrence_id.clone();
        let first_repeat = admitted.assigned_occurrences[1].occurrence_id.clone();
        let middle = admitted.assigned_occurrences[2].occurrence_id.clone();
        let last_repeat = admitted.assigned_occurrences[3].occurrence_id.clone();

        let snapshot = playback.snapshot().unwrap();
        let removed = playback
            .apply(params(
                &snapshot,
                SessionOperation::RemoveUpcoming {
                    occurrence_ids: vec![first_repeat],
                },
            ))
            .unwrap();
        assert_eq!(removed.queue_revision, "2");
        let snapshot = playback.snapshot().unwrap();
        assert_eq!(snapshot.current.as_ref().unwrap().occurrence_id, current_id);
        assert_eq!(snapshot.queue_kind, QueueKind::Manual);

        playback
            .apply(params(
                &snapshot,
                SessionOperation::MoveUpcoming {
                    occurrence_id: last_repeat.clone(),
                    before_occurrence_id: Some(middle.clone()),
                },
            ))
            .unwrap();
        let snapshot = playback.snapshot().unwrap();
        let page = playback
            .list(ListOccurrencesParams {
                schema_version: SCHEMA_VERSION,
                session_id: snapshot.session_id.clone(),
                expected_queue_revision: snapshot.queue_revision.clone(),
                section: OccurrenceSection::Upcoming,
                cursor: None,
                around_occurrence_id: None,
                expected_main_occurrence_id: Some(current_id.clone()),
                limit: Some(100),
            })
            .unwrap();
        assert_eq!(
            page.occurrences
                .iter()
                .map(|row| row.occurrence_id.as_str())
                .collect::<Vec<_>>(),
            vec![last_repeat.as_str(), middle.as_str()]
        );
        assert_eq!(page.section_count, 2);
        assert_eq!(
            page.main_current_occurrence_id.as_deref(),
            Some(current_id.as_str())
        );

        drop(_cleanup);
        let restored = PlaybackSession::restore(db, "queue-edit-restored".into());
        let _restored_cleanup = OwnerThreadCleanup(restored.clone());
        let restored_snapshot = restored.snapshot().unwrap();
        assert_eq!(restored_snapshot.state, TransportState::Paused);
        assert_eq!(restored_snapshot.queue_kind, QueueKind::Manual);
        assert_eq!(
            restored_snapshot.main_current.unwrap().occurrence_id,
            current_id
        );
    }

    #[test]
    fn queue_edit_noops_are_stable_and_current_is_never_upcoming() {
        let (_db, playback, snapshot) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let current = snapshot.current.as_ref().unwrap().occurrence_id.clone();
        playback
            .apply(params(
                &snapshot,
                SessionOperation::AppendQueue {
                    sources: vec![TrackSource {
                        server_id: "offline".into(),
                        track_id: "successor".into(),
                    }],
                },
            ))
            .unwrap();
        let snapshot = playback.snapshot().unwrap();
        let upcoming = snapshot.occurrences[1].occurrence_id.clone();
        let no_op = playback
            .apply(params(
                &snapshot,
                SessionOperation::MoveUpcoming {
                    occurrence_id: upcoming,
                    before_occurrence_id: None,
                },
            ))
            .unwrap();
        assert_eq!(no_op.queue_revision, snapshot.queue_revision);
        let conflict = playback
            .apply(params(
                &snapshot,
                SessionOperation::RemoveUpcoming {
                    occurrence_ids: vec![current],
                },
            ))
            .unwrap_err();
        assert_eq!(conflict.code, "OCCURRENCE_NOT_UPCOMING");
        assert_eq!(
            conflict.authoritative.unwrap().queue_revision,
            snapshot.queue_revision
        );
    }

    #[test]
    fn append_after_final_completion_allows_next_without_rewriting_outcome() {
        let (db, playback, selected) = queued();
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let completed_id = selected.current.as_ref().unwrap().occurrence_id.clone();
        playback.publish_event(
            selected.generation_id.clone(),
            PlaybackEvent::Completed { position_ms: 1_234 },
        );
        let completed = playback.snapshot().unwrap();
        assert_eq!(completed.playback.status, PlaybackStatus::Completed);
        assert_eq!(
            db.playback_outcome(&completed_id).unwrap().as_deref(),
            Some("naturalCompletion")
        );

        playback
            .apply(params(
                &completed,
                SessionOperation::AppendQueue {
                    sources: vec![TrackSource {
                        server_id: "offline".into(),
                        track_id: "late-successor".into(),
                    }],
                },
            ))
            .unwrap();
        let appended = playback.snapshot().unwrap();
        assert!(appended.playback.can_go_next);
        let next = playback
            .control_with_guard(transport(&appended, ControlAction::Next), None)
            .unwrap();
        assert_eq!(
            next.current.as_ref().unwrap().source.track_id,
            "late-successor"
        );
        assert_eq!(next.playback.status, PlaybackStatus::Stopped);
        assert_eq!(
            db.playback_outcome(&completed_id).unwrap().as_deref(),
            Some("naturalCompletion")
        );
        assert_eq!(next.persistence.status, "ok");
    }

    #[test]
    fn preview_safe_edits_create_and_preserve_an_empty_main_baseline() {
        let db = Arc::new(Database::memory().unwrap());
        let playback = PlaybackSession::restore(db, "preview-queue-owner".into());
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let empty = playback.snapshot().unwrap();
        let preview = playback
            .preview_with_guard(preview_params(&empty, "audition"), None)
            .unwrap();
        let preview_generation = preview.generation_id.clone();
        let appended = playback
            .apply(params(
                &preview,
                SessionOperation::AppendQueue {
                    sources: vec![
                        TrackSource {
                            server_id: "offline".into(),
                            track_id: "main".into(),
                        },
                        TrackSource {
                            server_id: "offline".into(),
                            track_id: "remove".into(),
                        },
                        TrackSource {
                            server_id: "offline".into(),
                            track_id: "keep".into(),
                        },
                    ],
                },
            ))
            .unwrap();
        assert_eq!(appended.generation_id, preview_generation);
        assert_eq!(appended.assigned_occurrences.len(), 3);
        let main_id = appended.assigned_occurrences[0].occurrence_id.clone();
        let remove_id = appended.assigned_occurrences[1].occurrence_id.clone();
        let keep_id = appended.assigned_occurrences[2].occurrence_id.clone();

        let preview = playback.snapshot().unwrap();
        assert_eq!(preview.mode, PlaybackMode::Preview);
        assert_eq!(
            preview.main_current.as_ref().unwrap().occurrence_id,
            main_id
        );
        playback
            .apply(params(
                &preview,
                SessionOperation::MoveUpcoming {
                    occurrence_id: keep_id.clone(),
                    before_occurrence_id: Some(remove_id.clone()),
                },
            ))
            .unwrap();
        let preview = playback.snapshot().unwrap();
        playback
            .apply(params(
                &preview,
                SessionOperation::RemoveUpcoming {
                    occurrence_ids: vec![remove_id],
                },
            ))
            .unwrap();
        let preview = playback.snapshot().unwrap();
        assert_eq!(preview.generation_id, preview_generation);

        let returned = playback
            .control_with_guard(
                ControlParams {
                    schema_version: SCHEMA_VERSION,
                    instance_id: preview.instance_id.clone(),
                    session_id: preview.session_id.clone(),
                    command_id: Uuid::new_v4().to_string(),
                    expected_generation_id: preview.generation_id.clone(),
                    occurrence_id: preview.current.as_ref().unwrap().occurrence_id.clone(),
                    action: ControlAction::ReturnToSession,
                },
                None,
            )
            .unwrap();
        assert_eq!(returned.mode, PlaybackMode::Main);
        assert_eq!(returned.current.as_ref().unwrap().occurrence_id, main_id);
        assert_eq!(returned.state, TransportState::Paused);
        let page = playback
            .list(ListOccurrencesParams {
                schema_version: SCHEMA_VERSION,
                session_id: returned.session_id.clone(),
                expected_queue_revision: returned.queue_revision.clone(),
                section: OccurrenceSection::Upcoming,
                cursor: None,
                around_occurrence_id: None,
                expected_main_occurrence_id: Some(main_id),
                limit: Some(100),
            })
            .unwrap();
        assert_eq!(page.occurrences.len(), 1);
        assert_eq!(page.occurrences[0].occurrence_id, keep_id);
    }

    fn review_queue_seed(
        count: usize,
        current_index: usize,
        album: bool,
    ) -> (Arc<Database>, PlaybackSession, Vec<Occurrence>) {
        let db = Arc::new(Database::memory().unwrap());
        db.init_playback().unwrap();
        let sources: Vec<_> = (0..count)
            .map(|index| TrackSource {
                server_id: "offline".into(),
                track_id: format!("track-{}", index % 17),
            })
            .collect();
        let rows = make_occurrences(&sources, 0);
        let mut session = fresh_session();
        session.current_occurrence_id = Some(rows[current_index].occurrence_id.clone());
        session.position_ms = 4_200;
        session.state = TransportState::Paused;
        if album {
            session.queue_kind = QueueKind::Album;
            session.album_context = Some(FrozenAlbumContext {
                source: AlbumSource {
                    server_id: "offline".into(),
                    album_id: "album".into(),
                },
                member_count: count as u64,
                membership_digest: album_membership_digest(sources.iter()),
                representations: vec!["flac".into(); count],
                policy: super::super::loudness::AlbumLoudnessPolicy {
                    version: super::super::loudness::ALBUM_LOUDNESS_POLICY_VERSION,
                    scalar_bits: 0.75f32.to_bits(),
                    gain_db_bits: Some(0.0f64.to_bits()),
                    peak_bits: Some((super::super::loudness::SAMPLE_PEAK_CEILING / 0.75).to_bits()),
                    reason: super::super::loudness::AlbumLoudnessReason::OpenSubsonicReplayGain,
                },
            });
            set_current_policy(&db, &mut session, Some(&rows[current_index]));
        }
        db.persist_playback_structure(&session, &rows).unwrap();
        let playback = PlaybackSession::restore(db.clone(), "review-queue-owner".into());
        assert_eq!(playback.snapshot().unwrap().restoration.status, "ok");
        (db, playback, rows)
    }

    #[test]
    fn review_queue_same_revision_advance_rejects_current_targets_and_anchors() {
        let (db, playback, rows) = review_queue_seed(4, 0, false);
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let observed = playback.snapshot().unwrap();
        let rejected = [
            SessionOperation::RemoveUpcoming {
                occurrence_ids: vec![rows[1].occurrence_id.clone()],
            },
            SessionOperation::MoveUpcoming {
                occurrence_id: rows[1].occurrence_id.clone(),
                before_occurrence_id: None,
            },
            SessionOperation::MoveUpcoming {
                occurrence_id: rows[3].occurrence_id.clone(),
                before_occurrence_id: Some(rows[1].occurrence_id.clone()),
            },
        ];
        let advanced = playback
            .control_with_guard(transport(&observed, ControlAction::Next), None)
            .unwrap();
        assert_eq!(advanced.queue_revision, observed.queue_revision);
        assert_eq!(
            advanced.current.as_ref().unwrap().occurrence_id,
            rows[1].occurrence_id
        );
        for operation in rejected {
            let error = playback.apply(params(&observed, operation)).unwrap_err();
            assert_eq!(error.code, "OCCURRENCE_NOT_UPCOMING");
            assert_eq!(
                error.authoritative.unwrap().state_sequence,
                advanced.state_sequence
            );
            let current = playback.snapshot().unwrap();
            assert_eq!(current.current, advanced.current);
            assert_eq!(current.queue_revision, advanced.queue_revision);
            assert_eq!(current.state_sequence, advanced.state_sequence);
        }
        assert_eq!(
            db.playback_page(&observed.session_id, None, 10).unwrap(),
            rows
        );
        assert_eq!(
            db.playback_outcome(&rows[0].occurrence_id)
                .unwrap()
                .as_deref(),
            Some("explicitSkip")
        );
    }

    #[test]
    fn review_queue_album_current_policy_survives_preview_edit_return_and_restart() {
        let (db, playback, rows) = review_queue_seed(3, 0, true);
        let cleanup = OwnerThreadCleanup(playback.clone());
        let main = playback.snapshot().unwrap();
        assert_eq!(main.gain_bits, 0.75f32.to_bits());
        assert_eq!(main.qualified_suffix.as_deref(), Some("flac"));
        let preview = playback
            .preview_with_guard(preview_params(&main, "audition"), None)
            .unwrap();
        playback
            .apply(params(
                &preview,
                SessionOperation::MoveUpcoming {
                    occurrence_id: rows[2].occurrence_id.clone(),
                    before_occurrence_id: Some(rows[1].occurrence_id.clone()),
                },
            ))
            .unwrap();
        let edited = playback.snapshot().unwrap();
        assert_eq!(edited.mode, PlaybackMode::Preview);
        assert_eq!(edited.queue_kind, QueueKind::Manual);
        assert_eq!(edited.current, preview.current);
        assert_eq!(edited.generation_id, preview.generation_id);
        assert_eq!(edited.position_ms, preview.position_ms);
        assert_eq!(edited.preview, preview.preview);
        let stored = db.load_playback_session().unwrap().unwrap();
        assert_eq!(stored.current_gain_bits, main.gain_bits);
        assert_eq!(stored.current_qualified_suffix, main.qualified_suffix);
        let returned = playback
            .control_with_guard(transport(&edited, ControlAction::ReturnToSession), None)
            .unwrap();
        assert_eq!(returned.current, main.current);
        assert_eq!(returned.position_ms, 4_200);
        assert_eq!(returned.gain_bits, main.gain_bits);
        assert_eq!(returned.qualified_suffix, main.qualified_suffix);
        let restarted = playback
            .control_with_guard(transport(&returned, ControlAction::Back), None)
            .unwrap();
        assert_eq!(restarted.current, main.current);
        assert_eq!(restarted.position_ms, 0);
        assert_eq!(restarted.gain_bits, main.gain_bits);
        assert_eq!(restarted.qualified_suffix, main.qualified_suffix);
        drop(cleanup);
        let restored = PlaybackSession::restore(db, "review-queue-relaunch".into());
        let _restored_cleanup = OwnerThreadCleanup(restored.clone());
        let snapshot = restored.snapshot().unwrap();
        assert_eq!(snapshot.state, TransportState::Paused);
        assert_eq!(snapshot.queue_kind, QueueKind::Manual);
        assert_eq!(snapshot.current, main.current);
        assert_eq!(snapshot.gain_bits, main.gain_bits);
        assert_eq!(snapshot.qualified_suffix, main.qualified_suffix);
        let next = restored
            .control_with_guard(transport(&snapshot, ControlAction::Next), None)
            .unwrap();
        assert_eq!(next.current.unwrap().occurrence_id, rows[2].occurrence_id);
        assert_eq!(next.gain_bits, 1.0f32.to_bits());
        assert_eq!(next.qualified_suffix, None);
    }

    #[test]
    fn review_queue_active_capacity_excludes_long_history_and_rejects_whole_batch() {
        let history_count = 10_050;
        let (db, playback, rows) = review_queue_seed(history_count + 9_800, history_count, false);
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let observed = playback.snapshot().unwrap();
        let source = TrackSource {
            server_id: "offline".into(),
            track_id: "repeat".into(),
        };
        let appended = playback
            .apply(params(
                &observed,
                SessionOperation::AppendQueue {
                    sources: vec![source.clone(); 200],
                },
            ))
            .unwrap();
        assert_eq!(appended.assigned_occurrences.len(), 200);
        let full = playback.snapshot().unwrap();
        assert_eq!(
            full.total_occurrence_count,
            (history_count + MAX_MANUAL_ACTIVE_OCCURRENCES) as u64
        );
        assert_eq!(full.current, observed.current);
        let rejected = playback
            .apply(params(
                &full,
                SessionOperation::AppendQueue {
                    sources: vec![source.clone(); 2],
                },
            ))
            .unwrap_err();
        assert_eq!(rejected.code, "QUEUE_LIMIT_EXCEEDED");
        assert_eq!(
            playback.snapshot().unwrap().queue_revision,
            full.queue_revision
        );
        assert_eq!(
            db.playback_count(&full.session_id).unwrap(),
            full.total_occurrence_count
        );
        playback
            .apply(params(
                &full,
                SessionOperation::RemoveUpcoming {
                    occurrence_ids: vec![rows[history_count + 1].occurrence_id.clone()],
                },
            ))
            .unwrap();
        let room = playback.snapshot().unwrap();
        assert_eq!(
            playback
                .apply(params(
                    &room,
                    SessionOperation::AppendQueue {
                        sources: vec![source.clone(); 2],
                    }
                ))
                .unwrap_err()
                .code,
            "QUEUE_LIMIT_EXCEEDED"
        );
        playback
            .apply(params(
                &room,
                SessionOperation::AppendQueue {
                    sources: vec![source],
                },
            ))
            .unwrap();
        assert_eq!(
            db.playback_range_count(&full.session_id, None, Some(history_count as u64))
                .unwrap(),
            history_count as u64
        );
    }

    #[test]
    fn rewound_queue_over_active_cap_still_allows_distant_remove_and_move() {
        let count = MAX_MANUAL_ACTIVE_OCCURRENCES + 25;
        let (db, playback, rows) = review_queue_seed(count, 0, false);
        let _cleanup = OwnerThreadCleanup(playback.clone());
        let observed = playback.snapshot().unwrap();
        let rejected = playback
            .apply(params(
                &observed,
                SessionOperation::AppendQueue {
                    sources: vec![TrackSource {
                        server_id: "offline".into(),
                        track_id: "extra".into(),
                    }],
                },
            ))
            .unwrap_err();
        assert_eq!(rejected.code, "QUEUE_LIMIT_EXCEEDED");
        playback
            .apply(params(
                &observed,
                SessionOperation::RemoveUpcoming {
                    occurrence_ids: vec![rows[count - 1].occurrence_id.clone()],
                },
            ))
            .unwrap();
        let after_remove = playback.snapshot().unwrap();
        playback
            .apply(params(
                &after_remove,
                SessionOperation::MoveUpcoming {
                    occurrence_id: rows[count - 2].occurrence_id.clone(),
                    before_occurrence_id: Some(rows[1].occurrence_id.clone()),
                },
            ))
            .unwrap();
        let current = db
            .playback_occurrence(&observed.session_id, &rows[0].occurrence_id)
            .unwrap()
            .unwrap();
        let first_upcoming = db
            .playback_successor(&observed.session_id, current.ordinal)
            .unwrap()
            .unwrap();
        assert_eq!(first_upcoming.occurrence_id, rows[count - 2].occurrence_id);
        assert!(
            db.playback_occurrence(&observed.session_id, &rows[count - 1].occurrence_id)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn review_queue_failed_structural_edits_roll_back_order_policy_and_allow_retry() {
        for operation_kind in ["append", "remove", "move"] {
            let (db, playback, rows) = review_queue_seed(3, 0, true);
            let _cleanup = OwnerThreadCleanup(playback.clone());
            let before = playback.snapshot().unwrap();
            let stored_before = db.load_playback_session().unwrap().unwrap();
            let operation = match operation_kind {
                "append" => SessionOperation::AppendQueue {
                    sources: vec![TrackSource {
                        server_id: "offline".into(),
                        track_id: "added".into(),
                    }],
                },
                "remove" => SessionOperation::RemoveUpcoming {
                    occurrence_ids: vec![rows[1].occurrence_id.clone()],
                },
                _ => SessionOperation::MoveUpcoming {
                    occurrence_id: rows[2].occurrence_id.clone(),
                    before_occurrence_id: Some(rows[1].occurrence_id.clone()),
                },
            };
            let command = params(&before, operation);
            db.conn.lock().unwrap().execute_batch("CREATE TRIGGER review_fail_queue BEFORE UPDATE OF queue_revision ON playback_sessions BEGIN SELECT RAISE(ABORT,'injected queue failure'); END").unwrap();
            assert_eq!(
                playback.apply(command.clone()).unwrap_err().code,
                "PERSISTENCE_FAILED"
            );
            let failed = playback.snapshot().unwrap();
            assert_eq!(failed.queue_revision, before.queue_revision);
            assert_eq!(failed.state_sequence, before.state_sequence);
            assert_eq!(failed.current, before.current);
            assert_eq!(failed.position_ms, before.position_ms);
            assert_eq!(failed.queue_kind, QueueKind::Album);
            assert_eq!(failed.gain_bits, before.gain_bits);
            assert_eq!(failed.qualified_suffix, before.qualified_suffix);
            assert_eq!(
                db.playback_page(&before.session_id, None, 10).unwrap(),
                rows
            );
            let stored_after = db.load_playback_session().unwrap().unwrap();
            assert_eq!(stored_after.queue_revision, stored_before.queue_revision);
            assert_eq!(
                stored_after.current_occurrence_id,
                stored_before.current_occurrence_id
            );
            assert_eq!(stored_after.position_ms, stored_before.position_ms);
            assert_eq!(stored_after.queue_kind, stored_before.queue_kind);
            assert_eq!(
                stored_after.current_gain_bits,
                stored_before.current_gain_bits
            );
            assert_eq!(
                stored_after.current_qualified_suffix,
                stored_before.current_qualified_suffix
            );
            assert_eq!(
                serde_json::to_value(stored_after.album_context).unwrap(),
                serde_json::to_value(stored_before.album_context).unwrap()
            );
            db.conn
                .lock()
                .unwrap()
                .execute_batch("DROP TRIGGER review_fail_queue")
                .unwrap();
            // A transport retry replays the retained failure; a deliberate new
            // action after storage recovery receives a fresh command identity.
            assert_eq!(
                playback.apply(command.clone()).unwrap_err().code,
                "PERSISTENCE_FAILED"
            );
            let mut command = command;
            command.command_id = Uuid::new_v4().to_string();
            playback.apply(command.clone()).unwrap();
            let accepted = playback.snapshot().unwrap();
            assert_eq!(accepted.queue_revision, "1");
            assert_eq!(accepted.queue_kind, QueueKind::Manual);
            assert_eq!(accepted.gain_bits, before.gain_bits);
            assert_eq!(accepted.qualified_suffix, before.qualified_suffix);
            playback.apply(command).unwrap();
            assert_eq!(
                playback.snapshot().unwrap().queue_revision,
                accepted.queue_revision
            );
        }
    }
}
