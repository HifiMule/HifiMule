//! Reference images. Text is drawn differently by each system, and these were recorded on macOS:
//! `CPUI_UPDATE_SNAPSHOTS=1 cargo test -p hifimule-cpui --test looks` records them again.
#![cfg(target_os = "macos")]

mod support;

use std::sync::Arc;

use cpui::Key;
use cpui_test::{Harness, Role};
use hifimule_cpui::app::HifiMule;
use hifimule_cpui::shell::tray_support::TraySupport;
use hifimule_lifecycle::LifecycleErrorCode;
use serde_json::{Value, json};
use support::world::devices::{Devices, GIB, device, file};
use support::world::player::{Player, uuid};
use support::{Fake, Screens, idle, launch, open, open_library, sees_soon, setup, wait};

/// An icon is kept in memory as it was first drawn, and reused up to 1/64 of a pixel from there:
/// its edges depend on what moved before, and come out this many shades apart at most.
const SHADES: u8 = 4;

/// How many pixels may differ so little. More of them are a color that changed.
const FAINT: usize = 100;

/// Whether two images are the same to the eye.
fn looks_same(known: &[u32], drawn: &[u32]) -> bool {
    let apart = |(a, b): (&u32, &u32)| {
        let ([_, a @ ..], [_, b @ ..]) = (a.to_be_bytes(), b.to_be_bytes());
        a.iter().zip(b).map(|(a, b)| a.abs_diff(b)).max()
    };
    let differences = known.iter().zip(drawn).filter_map(apart);
    let differences: Vec<u8> = differences.filter(|shades| *shades > 0).collect();
    known.len() == drawn.len()
        && differences.len() <= FAINT
        && differences.iter().all(|shades| *shades <= SHADES)
}

#[test]
fn only_faint_differences_are_let_through() {
    let known = [0x0040_4040; 1000];
    let with = |count: usize, color: u32| {
        let mut drawn = known;
        drawn[..count].fill(color);
        looks_same(&known, &drawn)
    };
    assert!(with(24, 0xff42_4140), "the edges of a few icons");
    assert!(!with(1, 0x0040_4048), "a pixel of another color");
    assert!(!with(500, 0x0041_4040), "a surface of another shade");
    assert!(!looks_same(&known, &known[1..]), "another size");
}

/// Compares what was drawn with the reference image. The harness, which allows no difference,
/// records the image and shows what differs.
#[track_caller]
fn assert_looks(harness: &Harness<Screens>, name: &str) {
    let package = env!("CARGO_MANIFEST_DIR");
    let reference = image::open(format!("{package}/tests/snapshots/macos/{name}.png"));
    let drawn = harness.snapshot();
    let same = reference.is_ok_and(|reference| {
        let reference = reference.into_rgb8();
        let known = reference.pixels().map(|pixel| {
            let [red, green, blue] = pixel.0;
            u32::from_be_bytes([0, red, green, blue])
        });
        (reference.width(), reference.height()) == (drawn.width, drawn.height)
            && looks_same(&known.collect::<Vec<_>>(), &drawn.pixels)
    });
    if !same || std::env::var_os("CPUI_UPDATE_SNAPSHOTS").is_some() {
        harness.assert_snapshot(name);
    }
}

/// The last covers arrive, or fail to, on threads of their own.
fn artwork_settles(harness: &mut Harness<Screens>) {
    std::thread::sleep(std::time::Duration::from_millis(300));
    harness.app.0.receive();
    harness.frame();
}

#[test]
fn library_and_basket() {
    let daemon = Arc::new(stocked(|_| {}));
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Albums");
    wait(&mut harness, "every cover", |app| {
        // 300 × 300 covers: those in view, and the two in the basket.
        !app.library().loading && app.basket().has("b") && app.artwork_bytes() >= 8 * 360_000
    });
    artwork_settles(&mut harness);
    harness.click(Role::Button, "Add to basket — Album 1");
    sees_soon(&mut harness, "45 tracks | 360 MB");
    shows(&mut harness, "the save", |app| app.desk().is_settled());
    assert_looks(&harness, "library");
}

#[test]
fn compact_window() {
    let daemon = Arc::new(Fake::default());
    let mut harness = open_library(&daemon, setup(900, 640));
    artwork_settles(&mut harness);
    assert_looks(&harness, "compact");
}

#[test]
fn failed_start() {
    let daemon = Arc::new(Fake::default());
    *daemon.startup.lock().unwrap() = Err(LifecycleErrorCode::StartupTimeout);
    let mut harness = launch(&daemon, setup(400, 500));
    harness.app.0.receive();
    harness.frame();
    assert_looks(&harness, "failed-start");
}

/// A picture of what the servers of a daemon look like, after some clicks.
fn look(name: &str, daemon: Fake, clicks: impl FnOnce(&mut Harness<Screens>)) {
    let mut harness = open(&Arc::new(daemon), setup(1280, 860));
    clicks(&mut harness);
    artwork_settles(&mut harness);
    artwork_settles(&mut harness);
    assert_looks(&harness, name);
}

fn press(harness: &mut Harness<Screens>, name: &str) {
    harness.click(Role::Button, name);
    idle(harness);
    harness.frame();
}

/// The track plays on while the image is made. It lasts an hour, so that this moves nothing: with
/// a short one, the image would depend on how fast the machine is.
fn listening() -> Fake {
    let daemon = stocked(|_| {});
    let mut player = Player::playing(6, 2);
    (player.position, player.duration) = (600_000, Some(3_600_000));
    player.save("Evening", &uuid(90));
    *daemon.world.player.lock().unwrap() = player;
    daemon
}

/// The queue, with a name for what is saved that does not depend on the time.
fn show_playing(harness: &mut Harness<Screens>) {
    sees_soon(harness, "Song 2");
    harness.click(Role::Button, "Show Playing");
    sees_soon(harness, "3 queued");
    shows(harness, "the settings", |app| app.radio().is_loaded());
    harness.click(Role::TextInput, "Snapshot name");
    harness.shortcut(cpui::Shortcut::command('a'));
    harness.type_text("Tonight");
    harness.key(Key::Tab);
}

#[test]
fn what_plays_and_what_follows() {
    look("playing", listening(), show_playing);
}

#[test]
fn what_was_saved() {
    look("saved", listening(), |harness| {
        show_playing(harness);
        press(harness, "Saved snapshots");
        sees_soon(harness, "Evening · 6 tracks");
        let rows = harness.all(Role::Button);
        let saved = |name: Option<&str>| name.is_some_and(|name| name.starts_with("Evening"));
        let rect = rows.iter().find(|row| saved(row.name())).unwrap().rect();
        harness.click_at((rect.x + 20.0, rect.y + rect.h / 2.0));
        sees_soon(harness, "Song 5");
    });
}

#[test]
fn where_it_is_heard() {
    look("outputs", listening(), |harness| {
        sees_soon(harness, "Song 2");
        press(harness, "Audio output");
        shows(harness, "the outputs", |app| {
            app.player().outputs.list.len() == 2
        });
    });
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
    assert_looks(&harness, "long-name");
}

/// A daemon whose device holds an album, a playlist and what fills the rest.
fn stocked(change: impl FnOnce(&mut Devices)) -> Fake {
    let daemon = Fake::default();
    let item = |id: &str, name: &str, kind: &str, tracks: u32| {
        json!({"id": id, "name": name, "type": kind, "serverId": "portable-1",
               "childCount": tracks, "sizeTicks": 0, "sizeBytes": 0})
    };
    let mut devices = daemon.world.devices.lock().unwrap();
    let items = vec![
        item("a", "Kind of Blue", "MusicAlbum", 5),
        item("b", "Road trip", "Playlist", 30),
    ];
    devices.baskets.insert("player".into(), (items, 0));
    change(&mut devices);
    drop(devices);
    daemon
}

fn shows(harness: &mut Harness<Screens>, what: &str, done: impl Fn(&HifiMule) -> bool) {
    wait(harness, what, done);
    harness.leave();
    harness.frame();
}

#[test]
fn basket_with_its_warnings() {
    let daemon = stocked(|devices| {
        devices.connected.push(device("watch", "Garmin"));
        devices.pending = vec![("p1".into(), "Walkman".into())];
        devices.pipelines = json!({"portable-1": {"enabled": true, "sources": [],
            "budget": {"maxBytes": 2 * GIB}}});
        devices.dirty = true;
    });
    look("basket", daemon, |harness| {
        harness.leave();
    });
}

#[test]
fn setting_up_a_device() {
    let daemon = stocked(|devices| devices.pending = vec![("p1".into(), "Walkman".into())]);
    look("setup", daemon, |harness| {
        harness.click(Role::Button, "Set up Walkman");
        shows(harness, "the form", |app| {
            app.setup().is_some_and(|setup| setup.form.is_some())
        });
    });
}

#[test]
fn device_profiles() {
    look("profiles", stocked(|_| {}), |harness| {
        harness.click(Role::Button, "Device settings");
        shows(harness, "the form", |app| {
            app.setup().is_some_and(|setup| setup.form.is_some())
        });
        harness.click(Role::ComboBox, "Transcoding Profile");
        harness.click(Role::ListBoxOption, "Edit selected profile…");
        shows(harness, "the manager", |app| {
            app.manager().is_some_and(|manager| !manager.busy)
        });
    });
}

/// A sync that something else started, and what became of it.
fn syncing(name: &str, more: Value, words: &str) {
    let daemon = Arc::new(stocked(|devices| devices.progress(json!({}))));
    let mut harness = open(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "0/0");
    daemon.world.devices.lock().unwrap().progress(more);
    sees_soon(&mut harness, words);
    artwork_settles(&mut harness);
    artwork_settles(&mut harness);
    assert_looks(&harness, name);
}

#[test]
fn a_sync_under_way() {
    let more = json!({"currentFile": "Music/Miles Davis/Kind of Blue/01 So What.flac",
        "filesCompleted": 14, "filesTotal": 35, "averageReadingSpeedMbS": 41.3,
        "averageWritingSpeedMbS": 12.8});
    syncing("sync-running", more, "14/35");
}

#[test]
fn a_sync_done_with_warnings() {
    let more = json!({"status": "complete", "filesCompleted": 35,
        "bytesTransferred": 1_314_572_800_u64,
        "warnings": ["Cover of Road trip: not found", "02 Blue in Green: shortened name"]});
    syncing("sync-complete", more, "Sync complete");
}

#[test]
fn a_sync_that_failed() {
    let error = json!({"jellyfinId": "x", "filename": "01 So What.flac",
        "errorMessage": "No space left on device"});
    let more = json!({"status": "failed", "errors": [error]});
    syncing("sync-failed", more, "Sync Failed");
}

#[test]
fn what_cannot_be_synced() {
    let daemon = stocked(|devices| {
        let blocked = |name: &str, code: &str| json!({"name": name, "reasonCode": code});
        devices.blocked = vec![
            blocked("The long way home", "provider-auth"),
            blocked("Evening talk 12", "incompatible-direct-format"),
            blocked("Last", "remote-item-missing"),
        ];
    });
    look("sync-blocked", daemon, |harness| {
        harness.click(Role::Button, "Start Sync");
        sees_soon(harness, "1–2 / 3");
        harness.leave();
    });
}

#[test]
fn repairing_a_device() {
    let daemon = stocked(|devices| {
        devices.dirty = true;
        devices.missing = ["one", "two", "three"].map(file).into();
        devices.orphaned = ["four", "five"].map(file).into();
    });
    look("repair", daemon, |harness| {
        harness.click(Role::Button, "Open sync repair");
        sees_soon(harness, "Song five");
        harness.leave();
    });
}

#[test]
fn looking_through_the_music() {
    let daemon = stocked(|devices| {
        devices.pending = vec![("p1".into(), "Walkman".into())];
        devices.scans = true;
    });
    look("scan", daemon, |harness| {
        harness.click(Role::Button, "Set up Walkman");
        shows(harness, "the form", |app| {
            app.setup().is_some_and(|setup| setup.form.is_some())
        });
        harness.click(Role::Button, "Confirm");
        sees_soon(harness, "Scan the music already in this folder?");
        harness.leave();
    });
}

fn filler(pipeline: Value) -> Harness<Screens> {
    let daemon = Arc::new(stocked(|devices| {
        devices.pipelines = json!({ "portable-1": pipeline });
    }));
    let mut harness = open_library(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "Auto-Fill is on for this server");
    artwork_settles(&mut harness);
    harness.click(Role::Button, "Configure Auto-Fill");
    wait(&mut harness, "the dialog", |app| app.filler().is_some());
    harness
}

#[test]
fn auto_fill() {
    let budget = json!({ "maxBytes": 2 * GIB });
    let mut harness = filler(json!({ "enabled": true, "budget": budget }));
    harness.click(Role::Button, "Preview");
    sees_soon(&mut harness, "~7 tracks");
    artwork_settles(&mut harness);
    assert_looks(&harness, "auto-fill");
}

#[test]
fn auto_fill_in_detail() {
    let mut harness = filler(json!({
        "enabled": true,
        "sources": [{ "kind": "playlist", "ref": "calm", "share": 0.25 }, { "kind": "favorites" }],
    }));
    harness.click(Role::Button, "Advanced");
    harness.frame();
    assert_looks(&harness, "auto-fill-advanced");
}

fn curating(width: u32, artist: &str, name: &str) {
    let daemon = stocked(|_| {});
    let song = |place: usize, title: &str, artist: &str, album: &str| {
        json!({
            "id": place, "title": title, "artistName": artist, "albumName": album,
            "duration": 187.0 + place as f64 * 31.0, "sizeBytes": 9_437_184,
        })
    };
    let mut songs = vec![
        song(1, "So What", "Miles Davis", "Kind of Blue"),
        song(2, "Naima", "John Coltrane", "Giant Steps"),
        song(3, "Blue in Green", "Miles Davis", "Kind of Blue"),
        song(4, "Goodbye Pork Pie Hat", "Charles Mingus", "Mingus Ah Um"),
        song(5, "Untitled recording", "", ""),
    ];
    for song in &mut songs {
        song["id"] = song["id"].to_string().into();
    }
    *daemon.world.playlist.lock().unwrap() = songs;
    let mut harness = open_library(&Arc::new(daemon), setup(width, 860));
    harness.click(Role::Button, "Playlists");
    sees_soon(&mut harness, "Calm");
    harness.click(Role::Button, "Curate — Road trip");
    sees_soon(&mut harness, "So What");
    harness.click(Role::Link, artist);
    artwork_settles(&mut harness);
    harness.leave();
    harness.settle();
    assert_looks(&harness, name);
}

#[test]
fn changing_a_playlist() {
    curating(1280, "Miles Davis", "curation");
}

#[test]
fn changing_a_playlist_in_a_small_window() {
    curating(900, "All artists", "curation-narrow");
}
