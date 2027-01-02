//! Setting up devices, their settings and profiles, and looking through their music.

mod support;

use std::sync::Arc;

use cpui::accesskit::Role;
use cpui_test::Harness;
use hifimule_cpui::app::{HifiMule, Message};
use hifimule_cpui::mailbox::Mailbox;
use hifimule_cpui::text::Strings;
use serde_json::{Value, json};
use support::world::devices::profile;
use support::{
    Fake, Screens, named, open_library, rpc_error, scroll_to, sees, sees_soon, setup, wait,
};

type App = Harness<Screens>;

fn library(daemon: &Arc<Fake>) -> App {
    open_library(daemon, setup(1280, 1000))
}

/// With a device that is not set up yet, and the usual one chosen.
fn with_new_device(scans: bool) -> Arc<Fake> {
    let daemon = Arc::new(Fake::default());
    let mut devices = daemon.world.devices.lock().unwrap();
    devices.pending = vec![("p1".into(), "Walkman".into())];
    devices.scans = scans;
    drop(devices);
    daemon
}

/// Whether these words are part of a text on screen.
fn says(harness: &App, words: &str) -> bool {
    let texts = harness.all(Role::Label);
    texts
        .iter()
        .any(|text| text.name().is_some_and(|name| name.contains(words)))
}

fn fill(harness: &mut App, field: &str, value: &str) {
    harness.click(Role::TextInput, field);
    harness.shortcut(cpui::Shortcut::command('a'));
    harness.type_text(value);
    harness.frame();
}

fn choose(harness: &mut App, select: &str, option: &str) {
    harness.click(Role::ComboBox, select);
    harness.click(Role::ListBoxOption, option);
}

fn open_setup(harness: &mut App) {
    harness.click(Role::Button, "Set up Walkman");
    wait(harness, "the form", |app| {
        app.setup().is_some_and(|setup| setup.form.is_some())
    });
}

fn open_settings(harness: &mut App) {
    harness.click(Role::Button, "Device settings");
    wait(harness, "the form", |app| {
        app.setup().is_some_and(|setup| setup.form.is_some())
    });
}

fn over(harness: &mut App) {
    wait(harness, "the dialog to close", |app| app.setup().is_none());
}

#[test]
fn a_new_device_is_set_up_with_what_its_profile_proposes() {
    let daemon = with_new_device(false);
    let mut harness = library(&daemon);
    open_setup(&mut harness);
    choose(&mut harness, "Transcoding Profile", "Garmin");
    assert!(sees(&harness, "About Garmin"));
    fill(&mut harness, "Device Name", "Watch");
    harness.click(Role::Button, "Confirm");
    over(&mut harness);
    let sent = daemon.last("device_initialize");
    assert_eq!(sent["pendingId"], "p1");
    assert_eq!(sent["profileId"], "ann-id");
    assert_eq!(sent["name"], "Watch");
    assert_eq!(sent["transcodingProfileId"], "garmin");
    assert_eq!(
        (&sent["folderPath"], &sent["playlistFolderPath"]),
        (&json!("Music"), &json!("Lists"))
    );
    assert_eq!(
        sent["folderArtwork"],
        json!({ "enabled": true, "maxSize": 512 })
    );
    wait(&mut harness, "the new device", |app| {
        app.desk().devices.device_id() == Some("new")
    });
    assert!(harness.app.0.scan().is_none());
}

#[test]
fn a_device_without_a_name_cannot_be_set_up() {
    let daemon = with_new_device(false);
    let mut harness = library(&daemon);
    open_setup(&mut harness);
    fill(&mut harness, "Device Name", " ");
    harness.click(Role::Button, "Confirm");
    harness.frame();
    assert_eq!(daemon.called("device_initialize"), 0);
}

#[test]
fn a_setup_that_fails_keeps_what_was_typed() {
    let daemon = with_new_device(false);
    daemon.answer_with("device_initialize", Err(rpc_error(-32000)));
    let mut harness = library(&daemon);
    open_setup(&mut harness);
    fill(&mut harness, "Device Name", "Watch");
    harness.click(Role::Button, "Confirm");
    sees_soon(&mut harness, "Initialization Failed");
    // Another device was plugged in meanwhile.
    daemon.answer_normally("device_initialize");
    daemon.world.devices.lock().unwrap().revision = 7;
    wait(&mut harness, "the change", |app| {
        app.desk().devices.revision == "7"
    });
    harness.click(Role::Button, "Retry");
    harness.frame();
    harness.click(Role::Button, "Confirm");
    over(&mut harness);
    assert_eq!(daemon.last("device_initialize")["name"], "Watch");
}

#[test]
fn the_basket_is_saved_before_a_new_device_takes_over() {
    let daemon = with_new_device(false);
    daemon.hold("manifest_save_basket");
    let mut harness = library(&daemon);
    harness.click(Role::Button, "Albums");
    support::idle(&mut harness);
    harness.click(Role::Button, "Add to basket — Album 1");
    open_setup(&mut harness);
    harness.click(Role::Button, "Confirm");
    sees_soon(&mut harness, "Initializing device");
    wait(&mut harness, "the save to begin", |_| {
        daemon.called("manifest_save_basket") == 1
    });
    assert_eq!(daemon.called("device_initialize"), 0);
    daemon.release("manifest_save_basket");
    over(&mut harness);
    let calls = daemon.calls.lock().unwrap();
    let at = |method: &str| calls.iter().position(|(name, _)| name == method);
    assert!(at("manifest_save_basket").unwrap() < at("device_initialize").unwrap());
}

#[test]
fn nobody_signed_in_is_told_before_anything_is_typed() {
    let daemon = with_new_device(false);
    daemon.answer_with("get_credentials", Ok(json!({ "userId": null })));
    let mut harness = library(&daemon);
    harness.click(Role::Button, "Set up Walkman");
    sees_soon(&mut harness, "Connect to a media server first");
    daemon.answer_normally("get_credentials");
    harness.click(Role::Button, "Retry");
    wait(&mut harness, "the form", |app| {
        app.setup().is_some_and(|setup| setup.form.is_some())
    });
}

#[test]
fn settings_are_changed_and_a_moved_folder_is_announced() {
    let daemon = Arc::new(Fake::default());
    let mut harness = library(&daemon);
    open_settings(&mut harness);
    fill(&mut harness, "Name", "Pocket");
    fill(&mut harness, "Music folder", "Songs");
    harness.click(Role::Button, "Save");
    over(&mut harness);
    let sent = daemon.last("device.update_manifest");
    assert_eq!(
        (&sent["deviceId"], &sent["name"]),
        (&json!("player"), &json!("Pocket"))
    );
    assert_eq!(sent["musicFolderPath"], "Songs");
    assert!(sent.get("allowAutomaticScrobbling").is_none());
    sees_soon(&mut harness, "Folder layout changed");
    sees_soon(&mut harness, "Pocket");
}

#[test]
fn the_apple_mode_is_offered_for_ipods_only() {
    for ipod in [true, false] {
        let daemon = with_new_device(false);
        if ipod {
            let mut devices = daemon.world.devices.lock().unwrap();
            devices.apples = vec!["p1".into()];
            let own = profile("system:apple-ipod", "Apple iPod", "system");
            devices.profiles.push(own);
        }
        let mut harness = library(&daemon);
        open_setup(&mut harness);
        scroll_to(&mut harness, Role::ComboBox, "Device mode");
        harness.click(Role::ComboBox, "Device mode");
        let offered = harness.all(Role::ListBoxOption);
        let offered: Vec<_> = offered.iter().filter_map(|option| option.name()).collect();
        let all = ["Standard", "Rockbox", "Apple (alpha)"];
        assert_eq!(offered, all[..if ipod { 3 } else { 2 }]);
        let picked = if ipod { "Apple (alpha)" } else { "Rockbox" };
        harness.click(Role::ListBoxOption, picked);
        assert_eq!(says(&harness, "Rockbox database"), !ipod);
        let inputs = harness.all(Role::TextInput);
        let mut inputs = inputs.iter().filter_map(|input| input.name());
        let folders = inputs.any(|name| name.contains("older"));
        assert_eq!(folders, !ipod, "an iPod has its own folders");
        harness.click(Role::Button, "Confirm");
        over(&mut harness);
        let sent = daemon.last("device_initialize");
        let profile = if ipod {
            "system:apple-ipod"
        } else {
            "passthrough"
        };
        assert_eq!(sent["transcodingProfileId"], profile);
        assert_eq!(sent["mode"], if ipod { "apple" } else { "rockbox" });
    }
}

#[test]
fn the_mode_of_a_device_is_shown_and_sent_only_when_changed() {
    let daemon = Arc::new(Fake::default());
    daemon.world.devices.lock().unwrap().connected[0]["mode"] = "rockbox".into();
    let mut harness = library(&daemon);
    open_settings(&mut harness);
    harness.click(Role::Button, "Save");
    over(&mut harness);
    assert!(daemon.last("device.update_manifest").get("mode").is_none());
    open_settings(&mut harness);
    scroll_to(&mut harness, Role::ComboBox, "Device mode");
    choose(&mut harness, "Device mode", "Standard");
    harness.click(Role::Button, "Save");
    over(&mut harness);
    assert_eq!(daemon.last("device.update_manifest")["mode"], "default");
}

#[test]
fn settings_that_are_refused_stay_open() {
    let daemon = Arc::new(Fake::default());
    daemon.answer_with("device.update_manifest", Err(rpc_error(-32000)));
    let mut harness = library(&daemon);
    open_settings(&mut harness);
    fill(&mut harness, "Name", "Pocket");
    harness.click(Role::Button, "Save");
    sees_soon(&mut harness, "error -32000");
    assert_eq!(
        harness.app.0.setup().unwrap().form.as_ref().unwrap().name,
        "Pocket"
    );
    harness.click(Role::Button, "Cancel");
    over(&mut harness);
}

#[test]
fn files_can_be_declared_to_be_the_originals() {
    let daemon = Arc::new(Fake::default());
    daemon.world.devices.lock().unwrap().current = json!({ "transcoding_profile_dirty": true });
    let mut harness = library(&daemon);
    open_settings(&mut harness);
    harness.click(
        Role::CheckBox,
        "These files were copied without transcoding",
    );
    harness.click(Role::Button, "Keep existing files");
    over(&mut harness);
    let sent = daemon.last("device.confirm_passthrough_profile");
    assert_eq!(sent, json!({ "deviceId": "player", "confirmed": true }));
}

#[test]
fn a_profile_made_from_the_form_is_the_one_picked() {
    let daemon = Arc::new(Fake::default());
    let mut harness = library(&daemon);
    open_settings(&mut harness);
    choose(&mut harness, "Transcoding Profile", "New profile");
    wait(&mut harness, "the manager", |app| {
        app.manager().is_some_and(|manager| !manager.busy)
    });
    fill(&mut harness, "Name", "Fresh");
    harness.click(Role::Button, "Save profile");
    wait(&mut harness, "the save", |app| {
        app.manager().is_some_and(|manager| !manager.busy)
    });
    assert_eq!(
        daemon.last("device_profiles.create")["profile"]["name"],
        "Fresh"
    );
    harness.click(Role::Button, "Close");
    wait(&mut harness, "the manager to close", |app| {
        app.manager().is_none()
    });
    assert_eq!(
        harness
            .app
            .0
            .setup()
            .unwrap()
            .form
            .as_ref()
            .unwrap()
            .profile,
        "made"
    );
    harness.click(Role::Button, "Save");
    over(&mut harness);
    assert_eq!(
        daemon.last("device.update_manifest")["transcodingProfileId"],
        "made"
    );
}

fn manage(daemon: &Arc<Fake>) -> App {
    *daemon.opened_for.lock().unwrap() = Some("profiles");
    let mut harness = library(daemon);
    wait(&mut harness, "the manager", |app| {
        app.manager().is_some_and(|manager| !manager.busy)
    });
    harness
}

#[test]
fn the_tray_opens_the_profiles() {
    let daemon = Arc::new(Fake::default());
    let (mailbox, messages) = Mailbox::new();
    let app = HifiMule::new(
        daemon.clone(),
        (mailbox.clone(), messages),
        Strings::new("en"),
    );
    let mut harness = Harness::with(setup(1280, 860), Screens(app));
    // Asked for while the daemon still starts.
    mailbox.send(Message::Activate("r1".into(), Some("profiles")));
    harness.app.0.start();
    wait(&mut harness, "the manager", |app| app.manager().is_some());
    sees_soon(&mut harness, "Device profiles");
}

#[test]
fn a_changed_profile_is_not_left_without_asking() {
    let daemon = Arc::new(Fake::default());
    let mut harness = manage(&daemon);
    harness.click(Role::Button, "Garmin");
    wait(&mut harness, "the profile", |app| {
        app.manager().unwrap().id() == "garmin"
    });
    assert!(
        named(&harness, Role::Button, "Save profile").is_empty(),
        "the program's own"
    );
    harness.click(Role::Button, "Mine");
    wait(&mut harness, "the profile", |app| {
        app.manager().unwrap().id() == "mine"
    });
    fill(&mut harness, "Name", "Yours");
    harness.click(Role::Button, "Close");
    harness.frame();
    harness.click(Role::Button, "Keep editing");
    harness.frame();
    assert_eq!(
        harness
            .app
            .0
            .manager()
            .unwrap()
            .draft
            .as_ref()
            .unwrap()
            .name,
        "Yours"
    );
    harness.click(Role::Button, "Save profile");
    wait(&mut harness, "the save", |app| !app.manager().unwrap().busy);
    let sent = daemon.last("device_profiles.update");
    assert_eq!(
        (&sent["revision"], &sent["profile"]["name"]),
        (&json!(1), &json!("Yours"))
    );
    fill(&mut harness, "Name", "Theirs");
    harness.click(Role::Button, "Close");
    harness.frame();
    harness.click(Role::Button, "Discard changes");
    wait(&mut harness, "the manager to close", |app| {
        app.manager().is_none()
    });
}

#[test]
fn a_wrong_number_is_told_where_it_is() {
    let daemon = Arc::new(Fake::default());
    let mut harness = manage(&daemon);
    harness.click(Role::Button, "New profile");
    harness.frame();
    fill(&mut harness, "Output bitrate (kbps)", "loud");
    sees_soon(&mut harness, "Enter a finite number.");
    harness.click(Role::Button, "Save profile");
    harness.frame();
    assert_eq!(daemon.called("device_profiles.create"), 0);
}

#[test]
fn the_size_of_covers_and_thumbnails_is_chosen_in_a_profile() {
    let daemon = Arc::new(Fake::default());
    let mut harness = manage(&daemon);
    harness.click(Role::Button, "Mine");
    wait(&mut harness, "the profile", |app| {
        app.manager().unwrap().id() == "mine"
    });
    let promise = "without a cover get the server";
    assert!(!says(&harness, promise), "covers are left alone");
    choose(&mut harness, "Maximum cover size", "256 × 256");
    harness.frame();
    assert!(says(&harness, promise));
    harness.click(Role::Button, "Default folders");
    harness.frame();
    scroll_to(
        &mut harness,
        Role::CheckBox,
        "Create folder.jpg thumbnails by default",
    );
    assert!(named(&harness, Role::ComboBox, "Maximum thumbnail size").is_empty());
    harness.click(Role::CheckBox, "Create folder.jpg thumbnails by default");
    harness.frame();
    scroll_to(&mut harness, Role::ComboBox, "Maximum thumbnail size");
    choose(&mut harness, "Maximum thumbnail size", "1024 × 1024");
    harness.click(Role::Button, "Save profile");
    wait(&mut harness, "the save", |app| !app.manager().unwrap().busy);
    let sent = &daemon.last("device_profiles.update")["profile"];
    assert_eq!(sent["embeddedCoverMaxSize"], 256);
    assert_eq!(sent["defaultFolderArtworkMaxSize"], 1024);
}

#[test]
fn the_cover_size_of_the_programs_own_profiles_is_only_shown() {
    let daemon = Arc::new(Fake::default());
    let mut harness = manage(&daemon);
    harness.click(Role::Button, "Garmin");
    wait(&mut harness, "the profile", |app| {
        app.manager().unwrap().id() == "garmin"
    });
    assert_eq!(
        named(&harness, Role::ComboBox, "Maximum cover size").len(),
        1
    );
    harness.click(Role::ComboBox, "Maximum cover size");
    harness.frame();
    assert!(named(&harness, Role::ListBoxOption, "256 × 256").is_empty());
}

#[test]
fn the_cover_size_can_be_chosen_beside_rules_that_cannot_be_shown() {
    let daemon = Arc::new(Fake::default());
    let mut odd = profile("mine", "Mine", "custom");
    odd["deviceProfile"] = json!({ "FutureAudioRule": 1, "TranscodingProfiles": [
        { "Container": "mp3", "AudioCodec": "mp3", "Type": "Audio" }] });
    let rules = odd["deviceProfile"].clone();
    daemon.world.devices.lock().unwrap().profiles = vec![odd];
    let mut harness = manage(&daemon);
    choose(&mut harness, "Maximum cover size", "Keep original size");
    harness.click(Role::Button, "Save profile");
    wait(&mut harness, "the save", |app| !app.manager().unwrap().busy);
    let sent = &daemon.last("device_profiles.update")["profile"];
    assert_eq!(
        (&sent["embeddedCoverMaxSize"], &sent["deviceProfile"]),
        (&json!(0), &rules)
    );
}

#[test]
fn the_thumbnail_size_of_a_device_is_chosen_with_its_thumbnails() {
    let daemon = Arc::new(Fake::default());
    let mut harness = library(&daemon);
    open_settings(&mut harness);
    assert!(named(&harness, Role::ComboBox, "Maximum thumbnail size").is_empty());
    scroll_to(&mut harness, Role::CheckBox, "Add thumbnail");
    harness.click(Role::CheckBox, "Add thumbnail");
    harness.frame();
    scroll_to(&mut harness, Role::ComboBox, "Maximum thumbnail size");
    choose(&mut harness, "Maximum thumbnail size", "128 × 128");
    harness.click(Role::Button, "Save");
    over(&mut harness);
    assert_eq!(
        daemon.last("device.update_manifest")["folderArtwork"],
        json!({ "enabled": true, "maxSize": 128 })
    );
}

#[test]
fn a_profile_that_changed_elsewhere_can_be_loaded_again() {
    let daemon = Arc::new(Fake::default());
    daemon.world.devices.lock().unwrap().profiles = vec![profile("mine", "Mine", "custom")];
    let mut harness = manage(&daemon);
    fill(&mut harness, "Name", "Yours");
    let mut conflict = rpc_error(-1);
    conflict.data = json!({"errorCode": "PROFILE_SAVE_FAILED", "i18nKey": "profiles.conflict"});
    daemon.answer_with("device_profiles.update", Err(conflict));
    harness.click(Role::Button, "Save profile");
    sees_soon(&mut harness, "This profile changed elsewhere");
    harness.click(Role::Button, "Reload saved profile");
    harness.frame();
    harness.click(Role::Button, "Discard changes");
    wait(&mut harness, "the profile", |app| {
        let manager = app.manager().unwrap();
        !manager.busy && !manager.is_changed()
    });
}

fn scanning(daemon: &Arc<Fake>) -> App {
    let mut harness = library(daemon);
    open_setup(&mut harness);
    harness.click(Role::Button, "Confirm");
    sees_soon(&mut harness, "Scan the music already in this folder?");
    harness
}

#[test]
fn music_already_there_is_put_in_the_basket() {
    let daemon = with_new_device(true);
    let mut harness = scanning(&daemon);
    daemon.hold("device.music_scan_start");
    harness.click(Role::Button, "Scan existing music");
    sees_soon(&mut harness, "Scanned 3 of 12 files");
    daemon.release("device.music_scan_start");
    sees_soon(&mut harness, "Imported: 9. Unmatched: 2.");
    harness.click(Role::Button, "Done");
    wait(&mut harness, "the end", |app| app.scan().is_none());
    assert_eq!(
        daemon.last("device.music_scan_start"),
        json!({ "scanId": "scan" })
    );
    wait(&mut harness, "the basket", |app| app.basket().has("found"));
}

#[test]
fn a_scan_can_be_skipped_or_given_up() {
    let daemon = with_new_device(true);
    let mut harness = scanning(&daemon);
    daemon.answer_with("device.music_scan_cancel", Err(rpc_error(-5)));
    harness.click(Role::Button, "Skip scan");
    sees_soon(&mut harness, "Could not cancel the scan");
    assert_eq!(named(&harness, Role::Button, "Dismiss").len(), 1);
    daemon.answer_normally("device.music_scan_cancel");
    daemon.hold("device.music_scan_start");
    harness.click(Role::Button, "Scan existing music");
    sees_soon(&mut harness, "Scanning music");
    harness.click(Role::Button, "Cancel scan");
    sees_soon(&mut harness, "Cancelling scan");
    daemon.answer_with("device.music_scan_start", Err(rpc_error(-6)));
    daemon.release("device.music_scan_start");
    wait(&mut harness, "the end", |app| app.scan().is_none());
}

#[test]
fn a_device_that_cannot_be_looked_at_is_still_set_up() {
    let daemon = with_new_device(false);
    let warned: Value = json!({ "status": "success", "data": {
        "deviceId": "new", "musicScanId": null, "musicScanWarning": "no access" } });
    daemon.answer_with("device_initialize", Ok(warned));
    let mut harness = library(&daemon);
    open_setup(&mut harness);
    harness.click(Role::Button, "Confirm");
    sees_soon(
        &mut harness,
        "Existing music could not be checked. no access",
    );
    harness.click(Role::Button, "Done");
    over(&mut harness);
}

/// Those the daemon comes with that have the longest names, and one longer still.
const LONG: [&str; 4] = [
    "Modern DAP — Lossless + M4B Audiobooks",
    "Livres audio / Podcasts — MP3 96 kbit/s",
    "No Transcoding (Download Original)",
    "The player in the kitchen that only takes MP3 files of 128 kbps",
];

/// Shows the manager with long names, and returns how tall each is once nothing of it is cut off.
fn whole_names(width: u32, height: u32) -> Vec<f32> {
    let daemon = Arc::new(Fake::default());
    let more = (0..16).map(|index| profile(&format!("more-{index}"), "Another", "system"));
    let long = LONG.iter().map(|name| profile(name, name, "system"));
    let profiles = long.chain(more).collect::<Vec<_>>();
    (daemon.world.devices.lock().unwrap().profiles).extend(profiles);
    *daemon.opened_for.lock().unwrap() = Some("profiles");
    let mut harness = open_library(&daemon, setup(width, height));
    wait(&mut harness, "the manager", |app| {
        app.manager().is_some_and(|manager| !manager.busy)
    });
    harness.settle();
    let drawn = harness.snapshot();
    let tall = LONG.iter().map(|name| {
        let row = harness.get(Role::Button, name).rect();
        // Words that go too far reach the edge, where there should be nothing but the ground.
        let edge = (row.x + row.w) as u32;
        let ground = drawn.pixels[((row.y as u32 + 1) * drawn.width + edge - 2) as usize];
        for y in row.y as u32 + 1..(row.y + row.h) as u32 - 1 {
            for x in edge - 8..edge - 1 {
                let found = drawn.pixels[(y * drawn.width + x) as usize];
                assert_eq!(found, ground, "{name} is cut off at {width} x {height}");
            }
        }
        row.h
    });
    tall.collect()
}

#[test]
fn the_names_of_the_profiles_have_the_room_they_need() {
    let tall = whole_names(1280, 860);
    // On one line each, except for the one nobody would expect.
    assert!(
        tall[0] == tall[1] && tall[1] == tall[2] && tall[2] < tall[3],
        "{tall:?}"
    );
}

#[test]
fn in_a_small_window_the_names_of_the_profiles_take_more_lines() {
    let tall = whole_names(900, 640);
    assert!(tall[3] > tall[2], "{tall:?}");
}
