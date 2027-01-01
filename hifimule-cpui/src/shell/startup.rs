//! Finds or starts the daemon, and stays bound to the instance it verified.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use hifimule_lifecycle::{LifecycleErrorCode as Code, LifecycleState, LifecycleStatus};

use super::launch::spawn_detached_daemon;

pub struct StartupState {
    epoch: u64,
    closed: bool,
    ticket: Option<String>,
    status: LifecycleStatus,
    observed: Option<hifimule_lifecycle::OwnerDescriptor>,
    hydrated: Option<(u64, hifimule_lifecycle::OwnerDescriptor)>,
    launch_activation: Option<String>,
}

#[derive(Clone)]
pub struct StartupCoordinator(Arc<Mutex<StartupState>>);

fn status(state: LifecycleState, error_code: Option<Code>) -> LifecycleStatus {
    LifecycleStatus {
        state,
        error_code,
        instance_id: None,
        pid: None,
    }
}

impl StartupCoordinator {
    pub fn new(launch_activation: Option<String>, error: Option<Code>) -> StartupCoordinator {
        let state = match error {
            Some(_) => LifecycleState::Failed,
            None => LifecycleState::Starting,
        };
        StartupCoordinator(Arc::new(Mutex::new(StartupState {
            epoch: 0,
            closed: false,
            ticket: None,
            status: status(state, error),
            observed: None,
            hydrated: None,
            launch_activation,
        })))
    }

    pub fn status(&self) -> LifecycleStatus {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.status.clone()
    }

    pub fn record_health(
        &self,
        epoch: u64,
        owner: &hifimule_lifecycle::OwnerDescriptor,
        health: LifecycleState,
    ) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.epoch == epoch && !state.closed {
            state.status = LifecycleStatus {
                state: health,
                instance_id: Some(owner.instance_id.clone()),
                pid: Some(owner.pid),
                error_code: None,
            };
        }
    }

    /// The daemon answered with its current state, so the main window can show something real.
    pub fn record_hydrated(&self, epoch: u64, owner: hifimule_lifecycle::OwnerDescriptor) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.epoch == epoch && !state.closed {
            state.hydrated = Some((epoch, owner));
        }
    }

    /// Called once the main window shows its first screen. Tells an installer smoke test so, if
    /// one is running, and returns the screen a second launch asked for, if any.
    pub fn report_ready(&self) -> Result<Option<&'static str>, String> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (epoch, owner) = state.hydrated.as_ref().ok_or("UI has not hydrated")?;
        if *epoch != state.epoch || state.closed || state.status.state != LifecycleState::Ready {
            return Err("UI startup attempt was abandoned".into());
        }
        let path = hifimule_lifecycle::resolve_app_data_dir().map_err(|e| e.to_string())?;
        let args: Vec<_> = std::env::args().collect();
        if let Some(pair) = args.windows(2).find(|pair| pair[0] == "--smoke-id") {
            hifimule_lifecycle::publish_ui_ready(&path, &pair[1], owner)
                .map_err(|e| e.to_string())?;
        }
        hifimule_lifecycle::take_ui_activation_destination(&path, &mut state.launch_activation)
            .map_err(|e| e.to_string())
    }

    /// Tells an installer smoke test, if one is running, that the window shows the daemon quitting.
    pub fn report_shutdown(&self, shutdown: &str) -> Result<(), String> {
        let args: Vec<_> = std::env::args().collect();
        let Some(pair) = args.windows(2).find(|pair| pair[0] == "--smoke-id") else {
            return Ok(());
        };
        let path = hifimule_lifecycle::resolve_app_data_dir().map_err(|e| e.to_string())?;
        let (epoch, owner) = self.bound_owner()?;
        let limit = hifimule_lifecycle::HEALTH_TIMEOUT;
        let state = hifimule_lifecycle::check_owner_health(&owner, limit);
        if state.map_err(|e| e.to_string())? != LifecycleState::Stopping {
            return Err("Daemon is not stopping".into());
        }
        if !self.current(epoch) {
            return Err("Observation expired".into());
        }
        hifimule_lifecycle::publish_shutdown_rendered(&path, &pair[1], &owner, shutdown)
            .map_err(|e| e.to_string())
    }

    #[cfg(test)]
    pub fn observe(&self, owner: hifimule_lifecycle::OwnerDescriptor) {
        self.0.lock().unwrap().observed = Some(owner);
    }

    pub fn current(&self, epoch: u64) -> bool {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !state.closed && state.epoch == epoch
    }

    pub fn begin_attempt(&self) -> Option<(u64, Option<String>)> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return None;
        }
        state.epoch += 1;
        state.hydrated = None;
        state.observed = None;
        state.status = status(LifecycleState::Starting, None);
        Some((state.epoch, state.ticket.take()))
    }

    /// Starts over on another thread, then calls `changed` once the outcome is recorded.
    pub fn restart(&self, changed: impl FnOnce() + Send + 'static) {
        let Some((epoch, old_ticket)) = self.begin_attempt() else {
            return;
        };
        let coordinator = self.clone();
        std::thread::spawn(move || {
            if let (Some(ticket), Ok(path)) =
                (old_ticket, hifimule_lifecycle::resolve_app_data_dir())
            {
                let _ = hifimule_lifecycle::cancel_launch_ticket(&path, &ticket);
            }
            let outcome = coordinate_daemon(&coordinator, epoch);
            let mut state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.epoch == epoch && !state.closed {
                state.status = match outcome {
                    Ok(owner) => LifecycleStatus {
                        state: LifecycleState::Ready,
                        instance_id: Some(owner.instance_id),
                        pid: Some(owner.pid),
                        error_code: None,
                    },
                    Err(code) => status(
                        if code == Code::DaemonStopped {
                            LifecycleState::Stopped
                        } else {
                            LifecycleState::Failed
                        },
                        Some(code),
                    ),
                };
                state.ticket = None;
            }
            drop(state);
            changed();
        });
    }

    /// The daemon verified by this attempt. Discovery may by now describe a replacement; a
    /// request never goes to one it has not verified.
    pub fn bound_owner(&self) -> Result<(u64, hifimule_lifecycle::OwnerDescriptor), String> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Err("OWNER_CHANGED: observation closed".into());
        }
        state
            .observed
            .clone()
            .map(|owner| (state.epoch, owner))
            .ok_or_else(|| "OWNER_CHANGED: no verified owner".into())
    }

    pub fn close(&self) {
        let ticket = {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.epoch += 1;
            state.ticket.take()
        };
        if let (Some(ticket), Ok(path)) = (ticket, hifimule_lifecycle::resolve_app_data_dir()) {
            let _ = hifimule_lifecycle::cancel_launch_ticket(&path, &ticket);
        }
    }
}

fn coordinate_daemon(
    coordinator: &StartupCoordinator,
    epoch: u64,
) -> Result<hifimule_lifecycle::OwnerDescriptor, Code> {
    let deadline = Instant::now() + hifimule_lifecycle::STARTUP_DEADLINE;
    let app_data = hifimule_lifecycle::resolve_app_data_dir().map_err(|e| e.code())?;
    coordinate_daemon_at(
        &app_data,
        coordinator,
        epoch,
        deadline,
        spawn_detached_daemon,
    )
}

fn coordinate_daemon_at(
    app_data: &std::path::Path,
    coordinator: &StartupCoordinator,
    epoch: u64,
    deadline: Instant,
    mut spawn: impl FnMut(u64, &str) -> Result<(), String>,
) -> Result<hifimule_lifecycle::OwnerDescriptor, Code> {
    let generation = hifimule_lifecycle::read_generation(app_data).map_err(|e| e.code())?;
    let mut observed_owner = false;
    let mut ticket: Option<String> = None;
    let result = (|| {
        loop {
            if !coordinator.current(epoch) {
                return Err(Code::DaemonStopped);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Code::StartupTimeout);
            }
            if hifimule_lifecycle::read_generation(app_data).map_err(|e| e.code())? != generation {
                return Err(Code::DaemonStopped);
            }
            if let Some(id) = ticket.as_deref()
                && let Some(code) =
                    hifimule_lifecycle::read_launch_failure(app_data, id).map_err(|e| e.code())?
            {
                return Err(code);
            }
            let mut incompatible_discovery = false;
            match hifimule_lifecycle::read_descriptor(app_data) {
                Ok(descriptor) => {
                    match hifimule_lifecycle::check_owner_health(&descriptor, remaining) {
                        Ok(LifecycleState::Ready) => {
                            if !coordinator.current(epoch) {
                                return Err(Code::DaemonStopped);
                            }
                            let mut state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
                            if state.epoch != epoch || state.closed {
                                return Err(Code::DaemonStopped);
                            }
                            state.observed = Some(descriptor.clone());
                            return Ok(descriptor);
                        }
                        Ok(_) => {
                            let mut state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
                            if state.epoch == epoch && !state.closed {
                                state.observed = Some(descriptor);
                            }
                            return Err(Code::DaemonStopped);
                        }
                        Err(error) if !error.is_retryable() => {
                            return Err(error.code());
                        }
                        Err(_) => {}
                    }
                }
                Err(error) if error.code() == Code::UnsafeRuntimePath => return Err(error.code()),
                Err(error) if error.code() == Code::ProtocolMismatch => {
                    if observed_owner {
                        return Err(Code::ProtocolMismatch);
                    }
                    incompatible_discovery = true;
                }
                Err(_) => {}
            }
            if ticket.is_none() && !observed_owner {
                match hifimule_lifecycle::OwnerGuard::acquire(app_data) {
                    Ok(owner) => {
                        owner
                            .verify_expected_generation(generation)
                            .map_err(|e| e.code())?;
                        drop(owner);
                        let mut state = coordinator.0.lock().unwrap_or_else(|e| e.into_inner());
                        if state.closed || state.epoch != epoch {
                            return Err(Code::DaemonStopped);
                        }
                        if Instant::now() >= deadline {
                            return Err(Code::StartupTimeout);
                        }
                        let id = hifimule_lifecycle::create_launch_ticket_until(
                            app_data, generation, deadline,
                        )
                        .map_err(|e| e.code())?;
                        state.ticket = Some(id.clone());
                        ticket = Some(id.clone());
                        spawn(generation, &id).map_err(|_| Code::SpawnFailed)?;
                    }
                    Err(error) if error.code() == Code::OwnerChanged => {
                        if incompatible_discovery {
                            return Err(Code::ProtocolMismatch);
                        }
                        observed_owner = true;
                    }
                    Err(error) => return Err(error.code()),
                }
            }
            std::thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(hifimule_lifecycle::POLL_INTERVAL),
            );
        }
    })();
    if let Some(id) = ticket {
        let _ = hifimule_lifecycle::cancel_launch_ticket_until(app_data, &id, deadline);
        hifimule_lifecycle::clear_launch_failure(app_data, &id);
    }
    result
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use std::time::Duration;

    fn coordinator() -> StartupCoordinator {
        StartupCoordinator(Arc::new(Mutex::new(StartupState {
            epoch: 1,
            closed: false,
            ticket: None,
            observed: None,
            hydrated: None,
            launch_activation: None,
            status: status(LifecycleState::Starting, None),
        })))
    }

    #[test]
    fn observation_remains_bound_and_is_invalidated_by_retry_or_close() {
        let coordinator = coordinator();
        let owner = hifimule_lifecycle::OwnerDescriptor {
            schema_version: 1,
            protocol_version: hifimule_lifecycle::PROTOCOL_VERSION,
            instance_id: "original-owner".into(),
            pid: 123,
            port: 32123,
            token: "private-token".into(),
            launch_generation: "0".into(),
        };
        coordinator.0.lock().unwrap().observed = Some(owner.clone());
        let (epoch, observed) = coordinator.bound_owner().unwrap();
        assert_eq!(observed.instance_id, owner.instance_id);
        assert!(coordinator.current(epoch));
        coordinator.begin_attempt().unwrap();
        assert!(!coordinator.current(epoch));
        assert!(coordinator.bound_owner().is_err());
        coordinator.0.lock().unwrap().observed = Some(owner);
        coordinator.close();
        assert!(coordinator.bound_owner().is_err());
    }

    #[test]
    fn pre_quit_waiter_never_adopts_new_generation() {
        let temp = tempfile::tempdir().unwrap();
        let owner = hifimule_lifecycle::OwnerGuard::acquire(temp.path()).unwrap();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            owner.advance_generation().unwrap();
            drop(owner);
        });
        let mut spawned = false;
        let result = coordinate_daemon_at(
            temp.path(),
            &coordinator(),
            1,
            Instant::now() + Duration::from_secs(1),
            |_, _| {
                spawned = true;
                Ok(())
            },
        );
        worker.join().unwrap();
        assert_eq!(result.err(), Some(Code::DaemonStopped));
        assert!(!spawned);
    }

    #[test]
    fn observed_slow_owner_never_authorizes_later_election() {
        let temp = tempfile::tempdir().unwrap();
        let owner = hifimule_lifecycle::OwnerGuard::acquire(temp.path()).unwrap();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(owner);
        });
        let mut spawned = false;
        let result = coordinate_daemon_at(
            temp.path(),
            &coordinator(),
            1,
            Instant::now() + Duration::from_millis(450),
            |_, _| {
                spawned = true;
                Ok(())
            },
        );
        worker.join().unwrap();
        assert_eq!(result.err(), Some(Code::StartupTimeout));
        assert!(!spawned);
    }

    #[test]
    fn candidate_failure_is_reported_without_waiting_for_timeout() {
        let temp = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let result = coordinate_daemon_at(
            temp.path(),
            &coordinator(),
            1,
            started + Duration::from_secs(2),
            |_, id| {
                hifimule_lifecycle::publish_launch_failure(
                    temp.path(),
                    id,
                    Code::LegacyEndpointOccupied,
                )
                .unwrap();
                Ok(())
            },
        );
        assert_eq!(result.err(), Some(Code::LegacyEndpointOccupied));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn retry_replaces_failed_attempt_and_invalidates_old_results() {
        let coordinator = coordinator();
        coordinator.0.lock().unwrap().status =
            status(LifecycleState::Failed, Some(Code::SpawnFailed));
        let (epoch, _) = coordinator.begin_attempt().unwrap();
        assert_eq!(epoch, 2);
        assert!(!coordinator.current(1));
        assert!(coordinator.current(2));
        assert_eq!(
            coordinator.0.lock().unwrap().status.state,
            LifecycleState::Starting
        );
        coordinator.close();
        assert!(!coordinator.current(2));
        assert!(coordinator.begin_attempt().is_none());
    }
}
