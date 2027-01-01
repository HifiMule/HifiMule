//! Setting up how a server fills the device.

mod support;

use std::sync::Arc;

use cpui::Key;
use cpui::accesskit::Role;
use cpui_test::Harness;
use serde_json::{Value, json};
use support::{Fake, Screens, named, open, open_library, rpc_error, sees, sees_soon, setup, wait};

const CONFIGURE: &str = "Configure Auto-Fill";

fn filled(daemon: &Fake, pipeline: Value) {
    let mut devices = daemon.world.devices.lock().unwrap();
    devices.pipelines = json!({ "portable-1": pipeline });
}

fn configure(daemon: &Arc<Fake>) -> Harness<Screens> {
    let mut harness = open_library(daemon, setup(1280, 860));
    sees_soon(&mut harness, "Fill basket automatically");
    show(&mut harness);
    harness
}

fn show(harness: &mut Harness<Screens>) {
    harness.click(Role::Button, CONFIGURE);
    wait(harness, "the dialog", |app| app.filler().is_some());
}

/// Scrolls the dialog until this is in the middle of it, then presses it.
fn press(harness: &mut Harness<Screens>, role: Role, name: &str) {
    let at = harness.get(role, name).center().1;
    harness.scroll_at((640.0, 430.0), 0.0, at - 430.0);
    harness.frame();
    harness.click(role, name);
    harness.frame();
}

fn fill(harness: &mut Harness<Screens>, field: &str, words: &str) {
    press(harness, Role::TextInput, field);
    harness.shortcut(cpui::Shortcut::command('a'));
    harness.type_text(words);
}

fn saved(daemon: &Fake) -> Value {
    let asked = daemon.last("autoFill.setPipeline");
    assert_eq!(asked["serverId"], "portable-1");
    asked["pipeline"].clone()
}

#[test]
fn a_server_is_set_to_fill_the_device() {
    let daemon = Arc::new(Fake::default());
    let mut harness = configure(&daemon);
    assert!(sees(&harness, "Auto-Fill · My music"));
    harness.click(Role::Switch, "Enable Auto-Fill");
    fill(&mut harness, "Exclude genres", "Pop, , Rap ");
    fill(&mut harness, "Size budget (GB)", "2");
    harness.click(Role::Button, "Save");
    wait(&mut harness, "the end", |app| app.filler().is_none());
    let saved = saved(&daemon);
    assert_eq!(saved["enabled"], true);
    assert_eq!(saved["filter"]["excludeGenres"], json!(["Pop", "Rap"]));
    assert_eq!(saved["budget"], json!({ "maxBytes": 2_147_483_648_u64 }));
    assert_eq!(saved["sources"], json!([{ "kind": "library" }]));
    sees_soon(&mut harness, "Auto-Fill is on for this server");
    sees_soon(&mut harness, "will fill ~2.0 GB");
}

#[test]
fn a_wrong_number_is_pointed_at() {
    let daemon = Arc::new(Fake::default());
    let mut harness = configure(&daemon);
    harness.click(Role::Button, "Advanced");
    harness.frame();
    let cooldown = harness.get(Role::TextInput, "Cooldown (weeks)");
    assert!(cooldown.node.value().unwrap_or_default().is_empty());
    fill(&mut harness, "Cooldown (weeks)", "1.5");
    harness.frame();
    assert!(sees(&harness, "Enter a whole number."));
    press(&mut harness, Role::Button, "Advanced");
    assert!(harness.find(Role::TextInput, "Cooldown (weeks)").is_none());
    harness.click(Role::Button, "Save");
    harness.frame();
    harness.frame();
    let focused = harness.focused().expect("a field to correct");
    assert_eq!(focused.name(), Some("Cooldown (weeks)"));
    assert_eq!(daemon.called("autoFill.setPipeline"), 0);
    fill(&mut harness, "Cooldown (weeks)", "3");
    harness.click(Role::Button, "Save");
    wait(&mut harness, "the end", |app| app.filler().is_none());
    assert_eq!(saved(&daemon)["memory"], json!({ "cooldownWeeks": 3 }));
}

#[test]
fn a_preview_tells_what_would_come() {
    let daemon = Arc::new(Fake::default());
    let mut harness = configure(&daemon);
    harness.click(Role::Button, "Preview");
    harness.frame();
    assert!(sees(&harness, "No tracks match this configuration"));
    assert_eq!(daemon.called("basket.autoFill"), 0, "it is off");
    harness.click(Role::Switch, "Enable Auto-Fill");
    harness.frame();
    assert!(!sees(&harness, "No tracks match"), "that was before");
    harness.click(Role::Button, "Preview");
    sees_soon(&mut harness, "~7 tracks · ~7 MB");
    let asked = daemon.last("basket.autoFill");
    assert_eq!(asked["excludeItemIds"], json!([]));
    assert!(asked["maxBytes"].as_u64().unwrap() > 0);
    daemon.answer_with("basket.autoFill", Err(rpc_error(-1)));
    harness.click(Role::Button, "Preview");
    sees_soon(&mut harness, "Preview failed");
    assert_eq!(daemon.called("autoFill.setPipeline"), 0);
}

#[test]
fn an_answer_to_an_older_question_is_dropped() {
    let daemon = Arc::new(Fake::default());
    let mut harness = configure(&daemon);
    harness.click(Role::Switch, "Enable Auto-Fill");
    daemon.hold("basket.autoFill");
    harness.click(Role::Button, "Preview");
    harness.frame();
    assert!(sees(&harness, "Computing preview…"));
    fill(&mut harness, "Size budget (GB)", "1");
    daemon.release("basket.autoFill");
    wait(&mut harness, "the answer", |app| {
        app.filler().is_some_and(|filler| !filler.busy)
    });
    assert!(!sees(&harness, "tracks ·"));
}

#[test]
fn sources_and_order_are_lists() {
    let daemon = Arc::new(Fake::default());
    let mut harness = configure(&daemon);
    harness.click(Role::Button, "Advanced");
    harness.frame();
    press(&mut harness, Role::Button, "Add source: Sources");
    press(&mut harness, Role::ComboBox, "Sources 2");
    harness.click(Role::ListBoxOption, "Playlist");
    harness.frame();
    press(&mut harness, Role::ComboBox, "Sources 2: Pick a playlist");
    harness.click(Role::ListBoxOption, "Calm");
    harness.frame();
    press(&mut harness, Role::Button, "Remove “Sources 1: Library”");
    harness.frame();
    let focused = harness.focused().expect("the list goes on");
    assert_eq!(focused.name(), Some("Remove “Sources 1: Playlist”"));
    press(&mut harness, Role::Button, "Move “Most played” up");
    harness.frame();
    let focused = harness.focused().expect("it is still there");
    assert_eq!(focused.name(), Some("Move “Most played” down"));
    harness.click(Role::Button, "Save");
    wait(&mut harness, "the end", |app| app.filler().is_none());
    let saved = saved(&daemon);
    assert_eq!(
        saved["sources"],
        json!([{ "kind": "playlist", "ref": "calm" }])
    );
    assert_eq!(
        saved["ordering"],
        json!(["playCount", "favorite", "dateCreated"])
    );
}

#[test]
fn podcasts_are_picked_by_show() {
    let daemon = Arc::new(Fake::with_servers(&["podcasts"]));
    let mut harness = open(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "Fill basket automatically");
    show(&mut harness);
    assert!(harness.find(Role::Button, "Advanced").is_none());
    assert!(
        harness
            .find(Role::TextInput, "Latest episodes total")
            .is_some()
    );
    harness.click(Role::ComboBox, "Podcast selection");
    harness.frame();
    harness.click(Role::ListBoxOption, "Selected podcasts");
    harness.frame();
    harness.click(Role::Button, "Save");
    harness.frame();
    assert!(sees(&harness, "Select at least one podcast"));
    harness.click(Role::CheckBox, "Show 1");
    harness.click(Role::Button, "Save");
    wait(&mut harness, "the end", |app| app.filler().is_none());
    let picked = saved(&daemon)["podcastRetention"].clone();
    assert_eq!(picked["mode"], "selectedShows");
    assert_eq!(picked["showIds"], json!(["show1"]));
    assert_eq!(
        daemon.last("browse.listPodcastShows"),
        json!({ "startIndex": 0, "limit": 100 })
    );
}

#[test]
fn what_could_not_be_saved_is_not_lost() {
    let daemon = Arc::new(Fake::default());
    let mut harness = configure(&daemon);
    fill(&mut harness, "Size budget (GB)", "2");
    daemon.answer_with("autoFill.setPipeline", Err(rpc_error(-1)));
    harness.click(Role::Button, "Save");
    sees_soon(&mut harness, "Failed to save Auto-Fill configuration");
    daemon.answer_normally("autoFill.setPipeline");
    // Another device is chosen: this was not set for it.
    daemon
        .world
        .devices
        .lock()
        .unwrap()
        .plug_in("other", "Other");
    let before = daemon.called("autoFill.setPipeline");
    harness.click(Role::Button, "Save");
    wait(&mut harness, "the refusal", |app| {
        app.filler().is_some_and(|filler| !filler.saving)
    });
    assert_eq!(daemon.called("autoFill.setPipeline"), before);
    harness.key(Key::Escape);
    harness.frame();
    wait(&mut harness, "the end", |app| app.filler().is_none());
}

#[test]
fn another_server_closes_it() {
    let daemon = Arc::new(Fake::with_servers(&["music", "podcasts"]));
    filled(
        &daemon,
        json!({ "enabled": true, "sources": [{ "kind": "library" }] }),
    );
    let mut harness = open_library(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "Auto-Fill is on for this server");
    daemon.hold("browse.listPlaylists");
    harness.click(Role::Button, CONFIGURE);
    wait(&mut harness, "the question", |_| {
        daemon.called("browse.listPlaylists") == 1
    });
    harness.click(Role::Button, "My music");
    harness.frame();
    harness.frame();
    harness.click(Role::Label, "My podcasts");
    wait(&mut harness, "the other server", |app| {
        app.servers()
            .current()
            .is_some_and(|server| server.id == "2")
    });
    daemon.release("browse.listPlaylists");
    std::thread::sleep(std::time::Duration::from_millis(50));
    wait(&mut harness, "nothing", |_| true);
    assert!(harness.app.0.filler().is_none());
    assert!(named(&harness, Role::Dialog, "Auto-Fill · My music").is_empty());
}
