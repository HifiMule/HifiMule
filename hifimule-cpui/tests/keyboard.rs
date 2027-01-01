//! Without a mouse, without seeing the window, and without movement.

mod support;

use std::sync::Arc;
use std::time::Duration;

use cpui::accesskit::Role;
use cpui::{Key, Theme};
use cpui_test::{Harness, Setup};
use hifimule_cpui::shell::comfort::Comfort;
use hifimule_cpui::state::library::Target;
use hifimule_cpui::theme;
use serde_json::json;
use support::world::player::Player;
use support::{Fake, Screens, idle, named, open, open_library, rpc_error, sees_soon, setup, wait};

type App = Harness<Screens>;

fn show(daemon: &Arc<Fake>) -> App {
    open(daemon, setup(1280, 860))
}

fn mode(harness: &mut App, tab: &str) {
    harness.click(Role::Button, tab);
    idle(harness);
}

/// Presses Tab until the keyboard is on what has this name.
fn tab_to(harness: &mut App, name: &str) {
    let mut seen = Vec::new();
    for _ in 0..400 {
        harness.key(Key::Tab);
        harness.frame();
        seen.extend(
            harness
                .focused()
                .and_then(|on| on.name().map(str::to_owned)),
        );
        if harness
            .focused()
            .is_some_and(|on| on.name() == Some(name) && on.node.role() == Role::Button)
        {
            return;
        }
    }
    panic!("Tab never comes to {name}: {seen:?}");
}

fn press(harness: &mut App, name: &str) {
    tab_to(harness, name);
    harness.key(Key::Enter);
    harness.frame();
    idle(harness);
}

/// What was told to a screen reader, and is on the screen still.
fn told(harness: &App) -> Vec<String> {
    let all = harness.all(Role::Status);
    let names = all.iter().filter_map(|status| status.name());
    names.map(str::to_owned).collect()
}

fn told_soon(harness: &mut App, words: &str) {
    wait_frames(harness, words, |harness| {
        told(harness).iter().any(|told| told.contains(words))
    });
}

fn wait_frames(harness: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    for _ in 0..2000 {
        if done(harness) {
            return;
        }
        harness.app.0.receive();
        harness.frame();
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("never: {what}; told: {:?}", told(harness));
}

fn heard() -> Arc<Fake> {
    let daemon = Arc::new(Fake::default());
    *daemon.comfort.lock().unwrap() = Comfort {
        reader: true,
        still: false,
    };
    daemon
}

#[test]
fn a_card_opens_with_the_keyboard() {
    let daemon = Arc::new(Fake::default());
    let mut harness = show(&daemon);
    press(&mut harness, "Artist 1");
    let target = harness.app.0.library().target();
    assert!(matches!(target, Target::Artist(_)), "{target:?}");
}

#[test]
fn a_row_opens_with_the_keyboard() {
    let daemon = Arc::new(Fake::default());
    let mut harness = show(&daemon);
    harness.click(Role::Button, "List view");
    harness.frame();
    press(&mut harness, "Artist 1");
    let target = harness.app.0.library().target();
    assert!(matches!(target, Target::Artist(_)), "{target:?}");
}

#[test]
fn a_long_list_is_gone_through_with_tab() {
    let daemon = Arc::new(Fake::default());
    let mut harness = show(&daemon);
    mode(&mut harness, "Albums");
    harness.click(Role::Button, "List view");
    harness.frame();
    assert!(named(&harness, Role::Button, "Album 40").is_empty());
    tab_to(&mut harness, "Album 40");
    let on = harness.focused().unwrap().rect();
    assert!(on.y > 0.0 && on.bottom() < 860.0, "out of sight: {on:?}");
}

#[test]
fn artists_and_albums_beside_the_tracks_are_picked_with_the_keyboard() {
    let daemon = Arc::new(Fake::default());
    let mut harness = show(&daemon);
    mode(&mut harness, "Tracks");
    press(&mut harness, "Artist 1");
    assert_eq!(harness.app.0.tracks().artist.as_deref(), Some("artist1"));
    press(&mut harness, "Album 1");
    assert!(harness.app.0.tracks().album.is_some());
}

#[test]
fn a_show_opens_with_the_keyboard() {
    let daemon = Arc::new(Fake::with_servers(&["podcasts"]));
    let mut harness = show(&daemon);
    harness.click(Role::Button, "List view");
    harness.frame();
    press(&mut harness, "Show 1");
    assert_eq!(daemon.last("browse.getPodcastShow")["showId"], "show1");
}

#[test]
fn another_server_is_chosen_with_the_keyboard() {
    let daemon = Arc::new(Fake::with_servers(&["music", "books"]));
    let mut harness = show(&daemon);
    harness.click(Role::Button, "My music");
    harness.frame();
    harness.frame();
    tab_to(&mut harness, "My books");
    harness.key(Key::Enter);
    wait(&mut harness, "the books", |app| {
        app.servers().selected.as_deref() == Some("2")
    });
}

#[test]
fn a_screen_reader_is_told_what_came_of_loading() {
    let daemon = heard();
    let mut harness = show(&daemon);
    told_soon(&mut harness, "Loaded items: ");
    let refused = Err(rpc_error(-1));
    daemon.answer_with("browse.listAlbums", refused);
    mode(&mut harness, "Albums");
    told_soon(&mut harness, "Could not load the library. Try again.");
    daemon.answer_with("browse.listGenres", Ok(json!({"genres": [], "total": 0})));
    mode(&mut harness, "Genres");
    told_soon(&mut harness, "No items found.");
}

#[test]
fn a_screen_reader_is_told_how_a_sync_goes() {
    let daemon = heard();
    let item = json!({"id": "one", "name": "The one", "type": "MusicAlbum",
        "serverId": "portable-1", "childCount": 2, "sizeTicks": 0, "sizeBytes": 0});
    let mut devices = daemon.world.devices.lock().unwrap();
    devices.baskets.insert("player".into(), (vec![item], 0));
    drop(devices);
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Start Sync");
    told_soon(&mut harness, "Syncing");
    let mut devices = daemon.world.devices.lock().unwrap();
    devices.progress(json!({"status": "complete", "filesCompleted": 4,
        "bytesTransferred": 4 << 20, "warnings": ["One had no cover"]}));
    drop(devices);
    told_soon(
        &mut harness,
        "Sync complete with warnings. 4 files transferred (4 MB). One had no cover",
    );
}

#[test]
fn a_screen_reader_is_told_how_many_are_chosen() {
    let daemon = heard();
    let mut harness = show(&daemon);
    mode(&mut harness, "Tracks");
    harness.click(Role::CheckBox, "Track 0");
    told_soon(&mut harness, "1 selected");
    harness.click(Role::CheckBox, "Track 2");
    told_soon(&mut harness, "2 selected");
}

#[test]
fn nothing_more_is_shown_without_a_screen_reader() {
    let daemon = Arc::new(Fake::default());
    let mut harness = show(&daemon);
    mode(&mut harness, "Tracks");
    harness.click(Role::CheckBox, "Track 0");
    sees_soon(&mut harness, "1 selected");
    for _ in 0..5 {
        harness.frame();
    }
    assert_eq!(told(&harness), Vec::<String>::new());
}

fn moving() -> Setup {
    let theme: Theme = theme::theme();
    assert!(theme.motion > 0.0);
    Setup::new()
        .size(1280, 860)
        .theme(theme)
        .motion(true)
        .fonts(theme::fonts())
}

/// How far a card rises under the mouse.
fn rise(still: bool) -> f32 {
    let daemon = Arc::new(Fake::default());
    *daemon.comfort.lock().unwrap() = Comfort {
        reader: false,
        still,
    };
    let mut harness = open(&daemon, moving());
    wait_frames(&mut harness, "what the system asks", |harness| {
        harness.app.0.comfort().still == still
    });
    harness.frame();
    let height = |harness: &App| named(harness, Role::Label, "Artist 1")[0].rect().y;
    let before = height(&harness);
    harness.hover(Role::Label, "Artist 1");
    for _ in 0..30 {
        harness.advance(Duration::from_millis(20));
    }
    before - height(&harness)
}

#[test]
fn a_card_rises_unless_the_system_asks_for_stillness() {
    assert!(rise(false) > 1.9);
    assert_eq!(rise(true), 0.0);
}

#[test]
fn a_screen_reader_is_told_what_went_wrong_in_a_dialog() {
    let daemon = heard();
    let refused = Err(rpc_error(-1));
    daemon.answer_with("server.update", refused);
    let mut harness = show(&daemon);
    harness.click(Role::Button, "My music");
    harness.frame();
    harness.frame();
    harness.click(Role::Button, "Edit server settings — My music");
    harness.frame();
    harness.click(Role::Button, "Save");
    wait_frames(&mut harness, "the error", |harness| {
        !harness.all(Role::Alert).is_empty()
    });
    let shown = harness.only(Role::Alert);
    let words = shown.node.value().or(shown.name()).unwrap().to_owned();
    drop(shown);
    told_soon(&mut harness, &words);
}

#[test]
fn a_screen_reader_is_told_what_plays() {
    let daemon = heard();
    *daemon.world.player.lock().unwrap() = Player::playing(3, 1);
    let mut harness = show(&daemon);
    told_soon(&mut harness, "Playing");
    harness.click(Role::Button, "Pause");
    told_soon(&mut harness, "Paused");
}

#[test]
fn a_screen_reader_started_in_the_meantime_is_noticed() {
    let daemon = Arc::new(Fake::default());
    let mut harness = show(&daemon);
    assert!(!harness.app.0.comfort().reader);
    daemon.comfort.lock().unwrap().reader = true;
    wait_frames(&mut harness, "the screen reader", |harness| {
        harness.app.0.comfort().reader
    });
}

#[test]
fn a_screen_reader_is_told_what_auto_fill_would_bring() {
    let daemon = heard();
    let mut harness = show(&daemon);
    sees_soon(&mut harness, "Fill basket automatically");
    harness.click(Role::Button, "Configure Auto-Fill");
    wait(&mut harness, "the dialog", |app| app.filler().is_some());
    harness.click(Role::Switch, "Enable Auto-Fill");
    harness.frame();
    harness.click(Role::Button, "Preview");
    told_soon(&mut harness, "~7 tracks · ~7 MB");
}
