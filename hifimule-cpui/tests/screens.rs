mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use cpui::Key;
use cpui_test::{Harness, Role};
use hifimule_cpui::state::library::Mode;
use hifimule_lifecycle::LifecycleErrorCode;
use serde_json::json;
use support::world::World;
use support::{Fake, Screens, idle, launch, open_library, sees_soon, setup, wait};

#[test]
fn a_failed_start_is_explained_and_can_be_retried() {
    let daemon = Arc::new(Fake::default());
    *daemon.startup.lock().unwrap() = Err(LifecycleErrorCode::SpawnFailed);
    let mut harness = launch(&daemon, setup(400, 500));
    harness.app.0.receive();
    harness.frame();
    let alert = harness.only(Role::Alert);
    assert!(alert.name().unwrap().contains("could not start"));

    *daemon.startup.lock().unwrap() = Ok(());
    harness.click(Role::Button, "Retry");
    wait(&mut harness, "the main window", |app| app.is_hub());
}

#[test]
fn an_unreachable_state_fails_the_start_instead_of_hanging() {
    let daemon = Arc::new(Fake::default());
    daemon.offline.store(true, Ordering::Relaxed);
    let mut harness = launch(&daemon, setup(400, 500));
    wait(&mut harness, "the answer", |_| {
        daemon.called("get_daemon_state") == 1
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    harness.app.0.receive();
    harness.frame();
    assert!(harness.find(Role::Button, "Retry").is_some());
}

#[test]
fn artists_open_first_and_tabs_switch() {
    let daemon = Arc::new(Fake::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    assert_eq!(harness.app.0.library().mode, Some(Mode::Artists));
    assert!(harness.find(Role::Label, "Artist 0").is_some());
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    assert_eq!(harness.app.0.library().mode, Some(Mode::Albums));
    assert!(harness.find(Role::Label, "Album 0").is_some());
    harness.click(Role::Button, "Genres");
    idle(&mut harness);
    assert_eq!(harness.app.0.library().mode, Some(Mode::Genres));
    assert!(harness.find(Role::Label, "Jazz").is_some());
}

fn albums(daemon: &Arc<Fake>) -> Harness<Screens> {
    let mut harness = open_library(daemon, setup(1280, 860));
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    harness
}

#[test]
fn a_card_goes_into_the_basket_and_out_again() {
    let daemon = Arc::new(Fake::default());
    let mut harness = albums(&daemon);
    assert!(harness.find(Role::Label, "Your basket is empty").is_some());
    let button = harness.get(Role::Button, "Add to basket — Album 1");
    assert!(button.rect().h >= 24.0, "large enough to press");
    harness.click(Role::Button, "Add to basket — Album 1");
    harness.frame();
    assert!(harness.app.0.basket().has("album1"));
    sees_soon(&mut harness, "Album - ~10 tracks - ~80 MB");
    harness.click(Role::Button, "Remove Album 1 from basket");
    assert!(harness.app.0.basket().items().is_empty());
    harness.frame();
    harness.click(Role::Button, "Add to basket — Album 1");
    harness.frame();
    harness.click(Role::Button, "Remove from basket — Album 1");
    assert!(harness.app.0.basket().items().is_empty());
}

#[test]
fn a_devices_saved_basket_is_shown() {
    let daemon = Arc::new(Fake::default());
    let saved = json!({"id": "p", "name": "Road trip", "type": "Playlist", "childCount": 30,
                       "serverId": "portable-1", "sizeTicks": 0, "sizeBytes": 0});
    let mut devices = daemon.world.devices.lock().unwrap();
    devices.baskets.insert("player".into(), (vec![saved], 0));
    drop(devices);
    let mut harness = open_library(&daemon, setup(1280, 860));
    wait(&mut harness, "the basket", |app| app.basket().has("p"));
    sees_soon(&mut harness, "30 tracks | 240 MB");
}

#[test]
fn letters_narrow_the_list() {
    let daemon = Arc::new(Fake::default());
    let mut harness = albums(&daemon);
    harness.click(Role::Button, "B");
    idle(&mut harness);
    assert_eq!(harness.app.0.library().shown.items.len(), 2);
    let calls = daemon.calls.lock().unwrap();
    assert_eq!(calls.last().unwrap().1["letter"], "B");
}

#[test]
fn load_more_appends_the_next_page() {
    let daemon = Arc::new(Fake::default());
    let mut harness = albums(&daemon);
    for _ in 0..60 {
        harness.scroll_at((300.0, 600.0), 0.0, 400.0);
    }
    harness.settle();
    harness.click(Role::Button, "Load 70 more");
    idle(&mut harness);
    assert_eq!(harness.app.0.library().shown.items.len(), 100);
}

#[test]
fn an_unreachable_library_offers_a_retry() {
    let daemon = Arc::new(Fake::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    daemon.offline.store(true, Ordering::Relaxed);
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    daemon.offline.store(false, Ordering::Relaxed);
    harness.click(Role::Button, "Try again");
    idle(&mut harness);
    assert_eq!(harness.app.0.library().shown.items.len(), 50);
}

#[test]
fn without_a_server_the_library_says_so_and_asks_nothing() {
    let daemon = Arc::new(Fake::default());
    *daemon.world.selected.lock().unwrap() = None;
    let mut harness = launch(&daemon, setup(1280, 860));
    wait(&mut harness, "the main window", |app| app.is_hub());
    let message = "Select a server to browse your library.";
    assert!(harness.find(Role::Label, message).is_some());
    assert_eq!(daemon.called("browse.listModes"), 0);
}

#[test]
fn a_large_library_draws_and_downloads_only_what_is_seen() {
    let daemon = Arc::new(Fake {
        world: World {
            artists: 0,
            albums: 5000,
            ..World::default()
        },
        ..Fake::default()
    });
    let mut harness = launch(&daemon, setup(1280, 860));
    wait(&mut harness, "the empty list", |app| {
        app.is_hub() && app.library().mode.is_some() && !app.library().loading
    });
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    let cards = harness.all(Role::Button);
    let cards = cards.iter().filter_map(|button| button.name());
    let cards = cards
        .filter(|name| name.starts_with("Add to basket"))
        .count();
    assert!((4..=24).contains(&cards), "{cards} cards built");
    assert!(daemon.images.lock().unwrap().len() <= 24);
}

#[test]
fn the_keyboard_reaches_a_card_and_adds_it() {
    let daemon = Arc::new(Fake::default());
    let mut harness = albums(&daemon);
    for _ in 0..60 {
        harness.key(Key::Tab);
        harness.frame();
        let on = harness.focused();
        let name = on.as_ref().and_then(|on| on.name()).unwrap_or_default();
        if name.starts_with("Add to basket") {
            harness.key(Key::Enter);
            idle(&mut harness);
            assert_eq!(harness.app.0.basket().items().len(), 1);
            return;
        }
    }
    panic!("Tab never reached a card");
}

#[test]
fn an_artists_albums_are_not_counted_as_tracks() {
    let daemon = Arc::new(Fake::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    // Until the daemon has counted.
    daemon.hold("basket.estimate");
    harness.click(Role::Button, "Add to basket — Artist 0");
    harness.frame();
    assert!(harness.find(Role::Label, "… tracks | …").is_some());
    assert!(
        harness
            .find(Role::Label, "Artist - ~… tracks - ~…")
            .is_some()
    );
    daemon.release("basket.estimate");
    sees_soon(&mut harness, "4 tracks | 32 MB");
}

#[test]
fn artwork_is_asked_for_by_item_when_the_server_names_none() {
    let daemon = Arc::new(Fake::default());
    let _harness = open_library(&daemon, setup(1280, 860));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !daemon.asked("artist0") {
        assert!(std::time::Instant::now() < deadline, "never asked");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}
