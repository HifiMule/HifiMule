//! What a radio picks its music from.

mod support;

use std::sync::Arc;

use cpui::Key;
use cpui_test::{Harness, Role};
use serde_json::{Value, json};
use support::world::player::Player;
use support::{Fake, Screens, named, open_library, rpc_error, sees, sees_soon, setup, wait};

type App = Harness<Screens>;

const INPUT: &str = "Playlist, artist or genre";

fn failure(code: i64, name: &str) -> Result<Value, hifimule_cpui::client::RpcError> {
    let mut error = rpc_error(code);
    error.data = json!({ "code": name });
    Err(error)
}

fn with(sources: Value) -> Arc<Fake> {
    let daemon = Arc::new(Fake::with_servers(&["music", "books"]));
    let mut player = Player::playing(5, 1);
    player.config["sources"] = sources;
    player.config["ordering"] = json!(["quality", "favorite"]);
    *daemon.world.player.lock().unwrap() = player;
    daemon
}

fn artist() -> Value {
    json!([{ "serverId": "portable-1", "kind": "artist", "ref": "artist4" }])
}

fn settings(daemon: &Arc<Fake>) -> App {
    let mut harness = open_library(daemon, setup(1280, 1400));
    sees_soon(&mut harness, "Song 1");
    harness.click(Role::Button, "Show Playing");
    wait(&mut harness, "the settings", |app| app.radio().is_loaded());
    harness.frame();
    harness
}

fn value(harness: &App) -> String {
    let input = harness.get(Role::TextInput, INPUT);
    input.node.value().unwrap_or_default().to_owned()
}

fn disabled(harness: &App, button: &str) -> bool {
    harness.get(Role::Button, button).node.is_disabled()
}

#[test]
fn what_was_set_is_shown_by_name() {
    let daemon = with(artist());
    let mut harness = settings(&daemon);
    wait(&mut harness, "the name", |app| {
        app.radio().sources[0].typed == "Chosen artist4"
    });
    harness.frame();
    assert_eq!(value(&harness), "Chosen artist4");
    assert_eq!(daemon.last("playback.selectionOptions")["ref"], "artist4");
    let order = harness.get(Role::ComboBox, "Track order");
    assert_eq!(order.node.value(), Some("Quality first"));
    assert!(disabled(&harness, "Save settings") && !disabled(&harness, "Start Radio"));
    assert!(disabled(&harness, "Cancel start"));
}

#[test]
fn a_source_is_found_by_typing_and_saved() {
    let daemon = with(json!([]));
    let mut harness = settings(&daemon);
    harness.click(Role::Button, "Add source");
    wait(&mut harness, "the first choices", |app| {
        app.radio().sources[0].options.len() == 3
    });
    assert!(disabled(&harness, "Save settings"));
    // Only servers with music are offered.
    harness.click(Role::ComboBox, "Server");
    assert_eq!(harness.all(Role::ListBoxOption).len(), 1);
    harness.key(Key::Escape);
    harness.frame();
    let asked = daemon.called("playback.selectionOptions");
    harness.click(Role::TextInput, INPUT);
    harness.type_text("playlist 4");
    wait(&mut harness, "what was looked for", |app| {
        let found = &app.radio().sources[0].options;
        found.len() == 1 && found[0].id == "playlist4"
    });
    // Not for every letter.
    assert_eq!(daemon.called("playback.selectionOptions"), asked + 1);
    assert_eq!(
        daemon.last("playback.selectionOptions")["query"],
        "playlist 4"
    );
    harness.frame();
    harness.click(Role::ListBoxOption, "The playlist 4");
    harness.frame();
    assert_eq!(value(&harness), "The playlist 4");
    assert!(harness.all(Role::ListBoxOption).is_empty());
    assert!(disabled(&harness, "Start Radio"));
    harness.click(Role::Button, "Save settings");
    sees_soon(&mut harness, "Settings saved for the next Play something.");
    let saved = daemon.last("playback.saveSelectionConfig");
    assert_eq!(
        saved,
        json!({
            "schemaVersion": 1,
            "sources": [{ "serverId": "portable-1", "kind": "playlist", "ref": "playlist4" }],
            "ordering": ["quality", "favorite"], "seed": 7, "maxTracks": 16,
        })
    );
    assert!(!disabled(&harness, "Start Radio"));
}

#[test]
fn a_source_can_be_chosen_with_the_keyboard() {
    let daemon = with(json!([]));
    let mut harness = settings(&daemon);
    harness.click(Role::Button, "Add source");
    wait(&mut harness, "the first choices", |app| {
        app.radio().sources[0].options.len() == 3
    });
    harness.click(Role::TextInput, INPUT);
    harness.key(Key::Down);
    harness.key(Key::Down);
    harness.key(Key::Enter);
    harness.frame();
    assert_eq!(value(&harness), "The playlist 1");
    assert_eq!(harness.app.0.radio().sources[0].reference, "playlist1");
}

#[test]
fn more_sources_are_loaded_when_asked_for() {
    let daemon = with(json!([]));
    let mut harness = settings(&daemon);
    harness.click(Role::Button, "Add source");
    sees_soon(&mut harness, "Load more sources");
    harness.click(Role::Button, "Load more sources");
    wait(&mut harness, "all of them", |app| {
        app.radio().sources[0].options.len() == 5
    });
    assert_eq!(daemon.last("playback.selectionOptions")["offset"], 3);
    harness.frame();
    assert!(named(&harness, Role::Button, "Load more sources").is_empty());
}

#[test]
fn another_kind_starts_over() {
    let daemon = with(artist());
    let mut harness = settings(&daemon);
    harness.click(Role::ComboBox, "Source type");
    harness.click(Role::ListBoxOption, "Genre");
    wait(&mut harness, "the genres", |app| {
        let source = &app.radio().sources[0];
        source
            .options
            .first()
            .is_some_and(|first| first.id == "genre0")
    });
    harness.frame();
    assert_eq!(value(&harness), "");
    assert!(disabled(&harness, "Save settings"));
    harness.click(Role::Button, "Remove source 1");
    harness.frame();
    assert!(!disabled(&harness, "Save settings"));
    assert!(named(&harness, Role::TextInput, INPUT).is_empty());
}

#[test]
fn a_source_the_server_does_not_have_says_so() {
    let daemon = with(artist());
    daemon.answer_with(
        "playback.selectionOptions",
        Ok(json!({ "data": {
            "supported": false, "reason": "UNSUPPORTED_CAPABILITY", "options": [],
        } })),
    );
    let mut harness = settings(&daemon);
    sees_soon(
        &mut harness,
        "This server does not support that source type.",
    );
}

#[test]
fn a_seed_that_is_none_is_not_saved() {
    let daemon = with(json!([]));
    let mut harness = settings(&daemon);
    assert!(sees(&harness, "0 is a valid seed"));
    harness.click(Role::TextInput, "Selection seed");
    harness.shortcut(cpui::Shortcut::command('a'));
    harness.type_text("4294967296");
    harness.frame();
    assert!(sees(&harness, "Enter 4294967295 or less."));
    harness.click(Role::Button, "Save settings");
    harness.frame();
    assert_eq!(daemon.called("playback.saveSelectionConfig"), 0);
}

#[test]
fn what_cannot_be_saved_says_so() {
    let daemon = with(json!([]));
    let mut harness = settings(&daemon);
    harness.click(Role::ComboBox, "Track order");
    harness.click(Role::ListBoxOption, "Random");
    daemon.answer_with("playback.saveSelectionConfig", failure(-32603, "OTHER"));
    harness.click(Role::Button, "Save settings");
    sees_soon(&mut harness, "Settings could not be saved.");
    daemon.answer_normally("playback.saveSelectionConfig");
    harness.click(Role::Button, "Save settings");
    sees_soon(&mut harness, "Settings saved for the next");
    let saved = daemon.last("playback.saveSelectionConfig");
    assert_eq!(saved["ordering"], json!(["random"]));
}

#[test]
fn a_radio_starts_from_here_and_can_be_called_off() {
    let daemon = with(json!([]));
    let mut harness = settings(&daemon);
    daemon.hold("playback.startSelection");
    harness.click(Role::Button, "Start Radio");
    sees_soon(&mut harness, "Selecting and preparing a track");
    harness.click(Role::Button, "Cancel start");
    sees_soon(&mut harness, "Start request cancelled.");
    daemon.release("playback.startSelection");
    harness.frame();
    wait(&mut harness, "the radio", |app| {
        app.player()
            .session()
            .is_some_and(|session| session.is_radio())
    });
    harness.click(Role::Button, "Start Radio");
    sees_soon(&mut harness, "Radio is starting with the selected track.");
    sees_soon(&mut harness, "Radio is ready.");
}

#[test]
fn leaving_the_page_calls_the_start_off() {
    let daemon = with(json!([]));
    let mut harness = settings(&daemon);
    daemon.hold("playback.startSelection");
    harness.click(Role::Button, "Start Radio");
    wait(&mut harness, "the start", |_| {
        daemon.called("playback.startSelection") > 0
    });
    harness.click(Role::Button, "Browse library");
    wait(&mut harness, "the cancellation", |_| {
        daemon.called("playback.cancelSelectionStart") > 0
    });
    daemon.release("playback.startSelection");
}

#[test]
fn a_problem_of_the_bar_leads_here() {
    let daemon = with(json!([]));
    daemon.world.player.lock().unwrap().state = "paused";
    daemon.answer_with(
        "playback.startSelection",
        failure(-32603, "PLAYBACK_SELECTION_SETUP"),
    );
    let mut harness = open_library(&daemon, setup(1280, 900));
    sees_soon(&mut harness, "Song 1");
    harness.click(Role::Button, "Play something");
    sees_soon(&mut harness, "Open Playback settings");
    harness.click(Role::Button, "Open Playback settings");
    sees_soon(&mut harness, "Playback selection");
    wait(&mut harness, "the settings", |app| app.radio().is_loaded());
    harness.frame();
    harness.frame();
    let focused = harness.focused().expect("something of the settings");
    assert_eq!(focused.name(), Some("Add source"));
}

#[test]
fn nothing_can_be_changed_before_it_is_loaded() {
    let daemon = with(json!([]));
    daemon.hold("playback.getSelectionConfig");
    let mut harness = open_library(&daemon, setup(1280, 1400));
    sees_soon(&mut harness, "Song 1");
    harness.click(Role::Button, "Show Playing");
    sees_soon(&mut harness, "Playback selection");
    harness.frame();
    assert!(
        harness
            .get(Role::TextInput, "Selection seed")
            .node
            .is_disabled()
    );
    assert!(
        harness
            .get(Role::ComboBox, "Track order")
            .node
            .is_disabled()
    );
    daemon.release("playback.getSelectionConfig");
    wait(&mut harness, "the settings", |app| app.radio().is_loaded());
    harness.frame();
    assert!(
        !harness
            .get(Role::TextInput, "Selection seed")
            .node
            .is_disabled()
    );
}
