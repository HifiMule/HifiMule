//! Reference images. Text is drawn differently by each system, and these were recorded on macOS:
//! `CPUI_UPDATE_SNAPSHOTS=1 cargo test -p hifimule-cpui --test looks` records them again.
#![cfg(target_os = "macos")]

mod support;

use std::sync::Arc;

use cpui::Key;
use cpui_test::{Harness, Role};
use hifimule_cpui::shell::tray_support::TraySupport;
use hifimule_lifecycle::LifecycleErrorCode;
use serde_json::json;
use support::{Fake, Screens, idle, launch, open, open_library, setup, wait};

/// The last covers arrive, or fail to, on threads of their own.
fn artwork_settles(harness: &mut Harness<Screens>) {
    std::thread::sleep(std::time::Duration::from_millis(300));
    harness.app.0.receive();
    harness.frame();
}

#[test]
fn library_and_basket() {
    let daemon = Arc::new(Fake::default());
    let saved = json!([
            {"id": "a", "name": "Kind of Blue", "type": "MusicAlbum",
             "childCount": 5, "sizeBytes": 262_144_000},
            {"id": "b", "name": "Road trip", "type": "Playlist",
             "childCount": 30, "sizeBytes": 1_314_572_800}
    ]);
    daemon.answer_with("manifest_get_basket", Ok(json!({ "basketItems": saved })));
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

/// A picture of what the servers of a daemon look like, after some clicks.
fn look(name: &str, daemon: Fake, clicks: impl FnOnce(&mut Harness<Screens>)) {
    let mut harness = open(&Arc::new(daemon), setup(1280, 860));
    clicks(&mut harness);
    artwork_settles(&mut harness);
    artwork_settles(&mut harness);
    harness.assert_snapshot(name);
}

fn press(harness: &mut Harness<Screens>, name: &str) {
    harness.click(Role::Button, name);
    idle(harness);
    harness.frame();
}

#[test]
fn list_with_rows_checked() {
    look("list", Fake::default(), |harness| {
        press(harness, "Albums");
        press(harness, "List view");
        harness.click(Role::CheckBox, "Album 1");
        harness.frame();
        harness.click(Role::CheckBox, "Album 2");
        press(harness, "Add to basket — Album 4");
    });
}

#[test]
fn inside_an_artist() {
    look("inside", Fake::default(), |harness| {
        harness.click(Role::Label, "Artist 1");
        idle(harness);
        harness.leave();
    });
}

#[test]
fn tracks() {
    look("tracks", Fake::default(), |harness| {
        press(harness, "Tracks");
        harness.click(Role::Label, "Artist 1");
        idle(harness);
        harness.click(Role::CheckBox, "Track 1");
        harness.leave();
    });
}

#[test]
fn search() {
    look("search", Fake::default(), |harness| {
        press(harness, "Search");
        let field = harness.all(Role::TextInput)[0].center();
        harness.click_at(field);
        harness.type_text("blue");
        harness.key(Key::Enter);
        idle(harness);
        harness.leave();
    });
}

#[test]
fn a_podcast_show() {
    look("show", Fake::with_servers(&["podcasts"]), |harness| {
        harness.click(Role::Label, "Show 1");
        idle(harness);
        let folds = harness.all(Role::Button);
        let folds = folds
            .iter()
            .filter(|button| button.name() == Some("Show episode description"));
        let fold = folds.map(|button| button.center()).next().unwrap();
        harness.click_at(fold);
        harness.leave();
    });
}

#[test]
fn servers_open() {
    let daemon = Fake::with_servers(&["music", "books", "podcasts"]);
    look("servers", daemon, |harness| {
        press(harness, "My music");
        harness.leave();
    });
}

#[test]
fn server_settings() {
    let daemon = Fake::with_servers(&["music", "books"]);
    look("server-settings", daemon, |harness| {
        press(harness, "My music");
        press(harness, "Edit server settings — My music");
        harness.leave();
    });
}

#[test]
fn first_login() {
    look("first-login", Fake::with_servers(&[]), |harness| {
        harness.click(Role::TextInput, "Server URL");
        harness.type_text("http://music.example.com");
        harness.leave();
    });
}

#[test]
fn playlist_picker() {
    look("playlist", Fake::default(), |harness| {
        press(harness, "Add to playlist… — Artist 1");
        harness.leave();
    });
}

#[test]
fn quitting() {
    let daemon = Fake::default();
    daemon.answer_with(
        "daemon.health",
        Ok(json!({ "data": { "status": "ok", "instanceId": "i",
            "errorCode": "QUIT_PERSISTENCE_FAILED",
            "shutdown": { "shutdownId": "q", "phase": "fenceFailed" } } })),
    );
    look("quitting", daemon, |harness| {
        wait(harness, "the failure", |app| app.shutdown().is_some());
    });
}

#[test]
fn tray_guidance() {
    let daemon = Fake::default();
    *daemon.tray.lock().unwrap() = TraySupport::Missing { fedora: true };
    look("tray", daemon, |_| {});
}

#[test]
fn compact_window_with_a_long_server_name() {
    let daemon = Fake::default();
    daemon.world.servers.lock().unwrap()[0]["name"] =
        "The living room media server on the shelf".into();
    let mut harness = open(&Arc::new(daemon), setup(900, 640));
    artwork_settles(&mut harness);
    harness.assert_snapshot("long-name");
}
