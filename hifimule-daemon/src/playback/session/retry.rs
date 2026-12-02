use super::*;

const DELAYS_MS: [u64; 7] = [0, 100, 200, 500, 1_000, 2_000, 4_000];
// A decoder can become active before reaching the same damaged packet again.
// Replenish the budget only after ten seconds of forward playback progress.
const RECOVERED_PROGRESS_MS: u64 = 10_000;

pub(super) struct Recovery {
    generation: String,
    epoch: u64,
    occurrence: Option<String>,
    attempts: usize,
    position_ms: u64,
    due: Option<Instant>,
}

fn is_current(i: &Inner, recovery: &Recovery) -> bool {
    recovery.generation == i.generation_id
        && recovery.epoch == i.control_epoch.load(Ordering::Acquire)
        && recovery.occurrence == active_occurrence_id(i)
        && matches!(
            active_state(i),
            TransportState::Playing | TransportState::Buffering
        )
}

pub(super) fn dispatch_due(i: &mut Inner, now: Instant, fenced: bool) {
    let Some(recovery) = i.retry.as_ref() else {
        return;
    };
    if fenced || !is_current(i, recovery) {
        if let Some(outputs) = i.outputs.as_mut()
            && outputs.effect.as_ref() == Some(&recovery.generation)
        {
            outputs.effect = None;
        }
        i.retry = None;
        return;
    }
    if recovery.due.is_some_and(|due| now >= due) {
        if let Some(outputs) = i.outputs.as_mut() {
            outputs.effect = Some(i.generation_id.clone());
            i.output_gate.store(true, Ordering::Release);
        }
        i.retry.as_mut().unwrap().due = None;
    }
}

pub(super) fn schedule(
    i: &mut Inner,
    ingress: &Mutex<ProgressIngress>,
    generation_serial: &AtomicU64,
    code: &str,
    now: Instant,
) -> bool {
    if !matches!(
        code,
        "DECODE_FAILED" | "SOURCE_UNAVAILABLE" | "PLAYBACK_TIMEOUT"
    ) || i.outputs.is_none()
        || output_policy(i).is_err()
        || active_occurrence_id(i).is_none()
        || !matches!(
            active_state(i),
            TransportState::Playing | TransportState::Buffering
        )
        || i.playback.pending_seek.is_some()
        || i.playback.pending_back.is_some()
    {
        return false;
    }
    if sample_progress(i, ingress).is_err() {
        return false;
    }
    if let Some(position) = super::super::audio::global().captured_position(&i.generation_id) {
        if let Some(preview) = i.preview.as_mut() {
            preview.position_ms = position;
        } else {
            i.session.position_ms = position;
        }
    }
    let position_ms = active_position(i);
    let attempts = i
        .retry
        .as_ref()
        .filter(|r| {
            is_current(i, r) && position_ms.saturating_sub(r.position_ms) < RECOVERED_PROGRESS_MS
        })
        .map_or(0, |r| r.attempts);
    let Some(delay_ms) = DELAYS_MS.get(attempts).copied() else {
        return false;
    };

    i.output_gate.store(false, Ordering::Release);
    super::super::audio::global().control(ControlAction::Stop);
    generation_serial.fetch_add(1, Ordering::AcqRel);
    i.generation_id = Uuid::new_v4().to_string();
    if let Some(preview) = i.preview.as_mut() {
        preview.state = TransportState::Buffering;
    } else {
        i.session.state = TransportState::Buffering;
    }
    i.playback.status = PlaybackStatus::Loading;
    i.playback.error = None;
    i.state_sequence = i.state_sequence.saturating_add(1);
    i.dirty = true;
    if let Some(outputs) = i.outputs.as_mut() {
        outputs.effect = None;
    }
    i.retry = Some(Recovery {
        generation: i.generation_id.clone(),
        epoch: i.control_epoch.load(Ordering::Acquire),
        occurrence: active_occurrence_id(i),
        attempts: attempts + 1,
        position_ms,
        due: Some(now + Duration::from_millis(delay_ms)),
    });
    crate::daemon_log!(
        "[Playback] retry attempt={} delay_ms={} position_ms={} code={}",
        attempts + 1,
        delay_ms,
        position_ms,
        code
    );
    dispatch_due(i, now, false);
    true
}
