//! The smallest window there is, in the languages with the longest words.

mod support;

use std::sync::Arc;

use cpui_test::{Harness, Role};
use serde_json::json;
use support::world::devices::device;
use support::world::player::Player;
use support::{Fake, Screens, idle, open, open_in, scroll_to, sees_soon, setup, wait};

const WIDTH: f32 = 900.0;
const HEIGHT: f32 = 640.0;
/// The narrowest the basket can be, with its divider.
const BASKET: f32 = 305.0;

/// Everything to press or to fill in is whole: nothing leaves the window or lies on the basket.
fn fits(harness: &Harness<Screens>, screen: &str, wrong: &mut Vec<String>) {
    let headings = harness.all(Role::Heading);
    let basket = headings.iter().map(|heading| heading.rect().x);
    let basket = basket.filter(|x| *x > WIDTH - BASKET).count();
    assert!(
        basket > 0,
        "{screen}: the basket has no title in the window"
    );
    for role in [
        Role::Button,
        Role::Switch,
        Role::TextInput,
        Role::ComboBox,
        Role::Link,
    ] {
        for element in harness.all(role) {
            let rect = element.rect();
            let (left, right) = (rect.x, rect.x + rect.w);
            // The padding of the basket is 24, and of what lies in it at least 8.
            let edge = if left >= WIDTH - BASKET {
                WIDTH - 24.0
            } else {
                WIDTH - BASKET + 0.5
            };
            if left < 0.0 || right > edge + 0.5 {
                wrong.push(format!(
                    "{screen}: {role:?} {:?} {left}–{right}",
                    element.name()
                ));
            }
        }
    }
}

fn busy() -> Fake {
    let daemon = Fake::default();
    let mut devices = daemon.world.devices.lock().unwrap();
    let item = json!({"id": "a", "name": "Kind of Blue", "type": "MusicAlbum",
        "serverId": "portable-1", "childCount": 5, "sizeTicks": 0, "sizeBytes": 0});
    devices.baskets.insert("player".into(), (vec![item], 0));
    devices.connected.push(device("watch", "Garmin"));
    devices.pending = vec![("p1".into(), "Walkman".into())];
    devices.dirty = true;
    drop(devices);
    *daemon.world.player.lock().unwrap() = Player::playing(6, 2);
    daemon
}

#[test]
fn every_page_fits_beside_the_basket() {
    let mut wrong = Vec::new();
    for language in ["en", "fr", "es", "de"] {
        let words = |key: &str| hifimule_i18n::translate(language, key);
        let daemon = Arc::new(busy());
        let mut harness = open_in(&daemon, setup(WIDTH as u32, HEIGHT as u32), language);
        sees_soon(&mut harness, "Song 2");
        for mode in [
            "artists",
            "albums",
            "tracks",
            "playlists",
            "genres",
            "favorites",
            "search",
        ] {
            harness.click(Role::Button, &words(&format!("library.mode.{mode}")));
            idle(&mut harness);
            harness.frame();
            fits(&harness, &format!("{language} {mode}"), &mut wrong);
            if mode == "tracks" {
                harness.click(Role::CheckBox, "Track 1");
                harness.frame();
                harness.frame();
                fits(
                    &harness,
                    &format!("{language} with a track checked"),
                    &mut wrong,
                );
            }
        }
        harness.click(Role::Button, &words("playback.show_playing"));
        wait(&mut harness, "the settings", |app| app.radio().is_loaded());
        harness.frame();
        fits(&harness, &format!("{language} playing"), &mut wrong);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The basket keeps room for its items, and what is under them can be scrolled to.
#[test]
fn a_basket_with_every_warning_can_be_scrolled() {
    let daemon = Arc::new(busy());
    let mut harness = open_in(&daemon, setup(WIDTH as u32, HEIGHT as u32), "de");
    sees_soon(&mut harness, "Kind of Blue");
    let words = |key: &str| hifimule_i18n::translate("de", key);
    let shown = |harness: &Harness<Screens>, key: &str| {
        let button = harness.find(Role::Button, &words(key));
        button.is_some_and(|button| button.rect().y + button.rect().h <= HEIGHT)
    };
    let remove = hifimule_i18n::translate_with(
        "de",
        "basket.actions.remove_named",
        &[("name", "Kind of Blue")],
    );
    let card = harness
        .find(Role::Button, &remove)
        .map(|button| button.rect());
    assert!(card.is_some_and(|card| card.y + card.h < 200.0), "{card:?}");
    assert!(!shown(&harness, "basket.actions.clear_all"));
    harness.scroll_at((WIDTH - 150.0, HEIGHT - 60.0), 0.0, 3000.0);
    for _ in 0..60 {
        harness.frame();
    }
    assert!(shown(&harness, "basket.actions.repair_manifest_first"));
    assert!(shown(&harness, "basket.actions.clear_all"));
}

/// Where the library is narrow, the servers get a line of their own.
#[test]
fn the_servers_are_as_wide_as_a_narrow_library() {
    let daemon = Arc::new(Fake::default());
    let mut harness = open_in(&daemon, setup(WIDTH as u32, HEIGHT as u32), "en");
    harness.frame();
    let chip = harness.get(Role::Button, "My music").rect();
    assert!(
        (chip.x, chip.w) == (16.0, WIDTH - BASKET - 32.0),
        "{chip:?}"
    );
}

#[test]
fn every_state_of_a_sync_fits() {
    let mut wrong = Vec::new();
    for language in ["en", "fr", "es", "de"] {
        let words = |key: &str| hifimule_i18n::translate(language, key);
        for (state, told) in [("running", None), ("failed", Some("basket.sync.failed"))] {
            let daemon = Arc::new(busy());
            daemon.world.devices.lock().unwrap().progress(json!({}));
            let mut harness = open_in(&daemon, setup(WIDTH as u32, HEIGHT as u32), language);
            let more = json!({ "status": state, "filesCompleted": 14, "filesTotal": 35 });
            daemon.world.devices.lock().unwrap().progress(more);
            sees_soon(&mut harness, &told.map_or("14/35".into(), words));
            harness.frame();
            fits(&harness, &format!("{language} {state}"), &mut wrong);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The sizes of covers and thumbnails are whole and can be chosen in every language.
#[test]
fn the_sizes_of_pictures_fit() {
    for language in ["en", "fr", "es", "de"] {
        let words = |key: &str| hifimule_i18n::translate(language, key);
        let daemon = Arc::new(Fake::default());
        let mut harness = open_in(&daemon, setup(WIDTH as u32, HEIGHT as u32), language);
        let choose = |harness: &mut Harness<Screens>, field: &str| {
            scroll_to(harness, Role::ComboBox, &words(field));
            let rect = harness.get(Role::ComboBox, &words(field)).rect();
            assert!(
                rect.x >= 0.0 && rect.right() <= WIDTH,
                "{language} {rect:?}"
            );
            harness.click(Role::ComboBox, &words(field));
            harness.click(Role::ListBoxOption, "256 × 256");
            harness.frame();
        };
        harness.click(Role::Button, &words("basket.device.settings"));
        wait(&mut harness, "the form", |app| {
            app.setup().is_some_and(|setup| setup.form.is_some())
        });
        let thumbnail = words("basket.device.artwork");
        scroll_to(&mut harness, Role::CheckBox, &thumbnail);
        harness.click(Role::CheckBox, &thumbnail);
        harness.frame();
        choose(&mut harness, "artwork_size.label");
        let profile = words("basket.device.transcoding_profile");
        scroll_to(&mut harness, Role::ComboBox, &profile);
        harness.click(Role::ComboBox, &profile);
        harness.click(Role::ListBoxOption, &words("profiles.new"));
        wait(&mut harness, "the manager", |app| {
            app.manager().is_some_and(|manager| !manager.busy)
        });
        choose(&mut harness, "profiles.cover_size");
        let draft = harness.app.0.manager().unwrap().draft.clone().unwrap();
        assert_eq!(draft.cover_size, Some(256));
    }
}

#[test]
fn with_nothing_playing_the_buttons_stay_beside_the_title() {
    let daemon = Arc::new(Fake::default());
    let harness = open(&daemon, setup(900, 640));
    let title = harness.get(Role::Label, "Nothing selected").rect();
    let button = harness.get(Role::Button, "Audio output").rect();
    assert!(button.y < title.bottom(), "{button:?} is under {title:?}");
}
