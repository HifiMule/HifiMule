//! Reference images. Text is drawn differently by each system, and these were recorded on macOS:
//! `CPUI_UPDATE_SNAPSHOTS=1 cargo test -p hifimule-cpui --test looks` records them again.
#![cfg(target_os = "macos")]

mod support;

use std::sync::Arc;

use cpui_test::{Harness, Role};
use hifimule_lifecycle::LifecycleErrorCode;
use serde_json::json;
use support::{Fake, Screens, launch, open_library, setup, wait};

/// The last covers arrive, or fail to, on threads of their own.
fn artwork_settles(harness: &mut Harness<Screens>) {
    std::thread::sleep(std::time::Duration::from_millis(300));
    harness.app.0.receive();
    harness.frame();
}

#[test]
fn library_and_basket() {
    let daemon = Arc::new(Fake {
        basket: json!([
            {"id": "a", "name": "Kind of Blue", "type": "MusicAlbum",
             "childCount": 5, "sizeBytes": 262_144_000},
            {"id": "b", "name": "Road trip", "type": "Playlist",
             "childCount": 30, "sizeBytes": 1_314_572_800}
        ]),
        ..Fake::default()
    });
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Albums");
    wait(&mut harness, "every cover", |app| {
        // 300 × 300 covers: those in view, and the two in the basket.
        !app.library().loading && app.basket().has("b") && app.artwork_bytes() >= 8 * 360_000
    });
    artwork_settles(&mut harness);
    harness.click(Role::Button, "Add to basket — Album 1");
    harness.leave();
    harness.frame();
    harness.assert_snapshot("library");
}

#[test]
fn compact_window() {
    let daemon = Arc::new(Fake::default());
    let mut harness = open_library(&daemon, setup(900, 640));
    artwork_settles(&mut harness);
    harness.assert_snapshot("compact");
}

#[test]
fn failed_start() {
    let daemon = Arc::new(Fake::default());
    *daemon.startup.lock().unwrap() = Err(LifecycleErrorCode::StartupTimeout);
    let mut harness = launch(&daemon, setup(400, 500));
    harness.app.0.receive();
    harness.frame();
    harness.assert_snapshot("failed-start");
}
