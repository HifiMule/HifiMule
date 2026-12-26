#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use hifimule_cpui::app::{HifiMule, Message, splash_options};
use hifimule_cpui::daemon::LocalDaemon;
use hifimule_cpui::mailbox::Mailbox;
use hifimule_cpui::shell::activation::{Ownership, take_ownership, watch};
use hifimule_cpui::shell::log::ui_log;
use hifimule_cpui::shell::startup::StartupCoordinator;
use hifimule_cpui::text::Strings;

fn main() {
    ui_log(&format!(
        "HifiMule UI (CPUI) starting (release={})",
        !cfg!(debug_assertions)
    ));
    let arguments = std::env::args_os().skip(1);
    let launch_request = match hifimule_lifecycle::parse_ui_activation_request_args(arguments) {
        Ok(request) => request,
        Err(error) => {
            ui_log(&format!(
                "Cannot read UI launch activation request: {error}"
            ));
            return;
        }
    };
    // Decided before any window opens or any daemon starts.
    let (guard, app_data, baseline, error) = match take_ownership(launch_request.as_deref()) {
        Ownership::Held {
            guard,
            app_data,
            baseline,
        } => (Some(guard), Some(app_data), baseline, None),
        Ownership::HandedOver => return,
        Ownership::Unavailable(error) => (None, None, None, Some(error)),
    };
    let startup = StartupCoordinator::new(launch_request, error);
    let daemon = match LocalDaemon::new(startup, app_data.clone()) {
        Ok(daemon) => Arc::new(daemon),
        Err(error) => {
            ui_log(&format!("Cannot prepare the daemon connection: {error}"));
            return;
        }
    };
    let (mailbox, messages) = Mailbox::new();
    let stopping = Arc::new(AtomicBool::new(false));
    let watcher = app_data.map(|app_data| {
        let (mailbox, stopping) = (mailbox.clone(), stopping.clone());
        std::thread::spawn(move || {
            watch(&app_data, baseline, &stopping, |request| {
                let destination = if request.open_device_profiles {
                    Some("profiles")
                } else if request.open_audio_output {
                    Some("output")
                } else if request.open_playback_settings {
                    Some("settings")
                } else {
                    None
                };
                mailbox.send(Message::Activate(request.request_id, destination));
            });
        })
    });
    let text = Strings::system();
    let options = splash_options(&text);
    let app = HifiMule::new(daemon, (mailbox, messages), text);
    if let Err(error) = cpui::run(options, app) {
        ui_log(&format!("The interface stopped: {error}"));
    }
    stopping.store(true, Ordering::Relaxed);
    if let Some(watcher) = watcher {
        let _ = watcher.join();
    }
    drop(guard);
}
