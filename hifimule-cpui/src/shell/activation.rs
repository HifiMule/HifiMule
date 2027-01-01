//! One UI at a time: a second launch asks the first to come forward and exits.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hifimule_lifecycle::{LifecycleErrorCode, UiActivationRequest, UiInstanceGuard};

use super::log::ui_log;

const HANDOFF: Duration = Duration::from_secs(5);

pub enum Ownership {
    /// This is the only UI. Requests up to `baseline` were for an earlier run.
    Held {
        guard: UiInstanceGuard,
        app_data: PathBuf,
        baseline: Option<String>,
    },
    /// Another UI came forward instead.
    HandedOver,
    /// The profile folder cannot be used; the splash screen explains it.
    Unavailable(LifecycleErrorCode),
}

pub fn take_ownership(launch_request: Option<&str>) -> Ownership {
    match hifimule_lifecycle::resolve_app_data_dir() {
        Ok(app_data) => take_ownership_of(app_data, launch_request, HANDOFF),
        Err(error) => {
            ui_log(&format!("Cannot resolve UI profile: {error}"));
            Ownership::Unavailable(error.code())
        }
    }
}

fn take_ownership_of(
    app_data: PathBuf,
    launch_request: Option<&str>,
    handoff: Duration,
) -> Ownership {
    // Read before taking the lock: a request posted after this point must be delivered, while
    // a previous run's request is ignored.
    let baseline = hifimule_lifecycle::read_ui_activation_request(&app_data).unwrap_or_else(|e| {
        ui_log(&format!("Cannot read prior UI activation request: {e}"));
        None
    });
    match UiInstanceGuard::acquire(&app_data) {
        Ok(Some(guard)) => {
            return Ownership::Held {
                guard,
                app_data,
                baseline,
            };
        }
        Ok(None) => {}
        Err(error) => {
            ui_log(&format!("Cannot acquire UI ownership: {error}"));
            return Ownership::Unavailable(error.code());
        }
    }
    let handed = hifimule_lifecycle::request_ui_activation_for_launch(&app_data, launch_request)
        .and_then(|request| hifimule_lifecycle::wait_for_ui_handoff(&app_data, &request, handoff));
    match handed {
        // The other UI exited before answering, so this one takes over.
        Ok(Some(guard)) => Ownership::Held {
            guard,
            app_data,
            baseline,
        },
        Ok(None) => Ownership::HandedOver,
        Err(error) => {
            ui_log(&format!("Could not complete UI handoff: {error}"));
            Ownership::HandedOver
        }
    }
}

/// Calls `activate` with each new request until `stopping`. The interface acknowledges it once a
/// window came forward.
pub fn watch(
    app_data: &Path,
    baseline: Option<String>,
    stopping: &Arc<AtomicBool>,
    mut activate: impl FnMut(UiActivationRequest),
) {
    let mut handled = baseline;
    let mut last_error = None;
    while !stopping.load(Ordering::Relaxed) {
        match hifimule_lifecycle::read_ui_activation_detail(app_data) {
            Ok(Some(request)) if handled.as_ref() != Some(&request.request_id) => {
                last_error = None;
                handled = Some(request.request_id.clone());
                let answered = hifimule_lifecycle::read_ui_activation_ack(app_data);
                if answered.ok().flatten().as_ref() != Some(&request.request_id) {
                    activate(request);
                }
            }
            Ok(_) => last_error = None,
            Err(error) => {
                let message = format!("Could not read UI activation request: {error}");
                if last_error.as_ref() != Some(&message) {
                    ui_log(&message);
                    last_error = Some(message);
                }
            }
        }
        std::thread::sleep(hifimule_lifecycle::POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn a_second_launch_brings_the_first_forward_and_steps_aside() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().to_path_buf();
        let first = take_ownership_of(path.clone(), None, HANDOFF);
        let Ownership::Held {
            guard, baseline, ..
        } = first
        else {
            panic!("the first launch owns the UI");
        };
        let stopping = Arc::new(AtomicBool::new(false));
        let (seen, requests) = channel();
        let watcher = std::thread::spawn({
            let (path, stopping) = (path.clone(), stopping.clone());
            move || {
                watch(&path, baseline, &stopping, |request| {
                    hifimule_lifecycle::acknowledge_ui_activation(&path, &request.request_id)
                        .unwrap();
                    seen.send(request.request_id).unwrap();
                });
            }
        });
        let second = take_ownership_of(path.clone(), None, HANDOFF);
        assert!(matches!(second, Ownership::HandedOver));
        assert!(requests.recv_timeout(Duration::from_secs(1)).is_ok());
        assert!(requests.try_recv().is_err(), "brought forward once");
        stopping.store(true, Ordering::Relaxed);
        watcher.join().unwrap();
        drop(guard);

        // A later run does not replay that request.
        let Ownership::Held { baseline, .. } = take_ownership_of(path, None, HANDOFF) else {
            panic!("the lock is free again");
        };
        assert!(baseline.is_some());
    }

    #[test]
    fn a_launch_takes_over_when_the_first_ui_exits_without_answering() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().to_path_buf();
        let guard = UiInstanceGuard::acquire(&path).unwrap().unwrap();
        let exit = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(guard);
        });
        let second = take_ownership_of(path, None, HANDOFF);
        assert!(matches!(second, Ownership::Held { .. }));
        exit.join().unwrap();
    }
}
