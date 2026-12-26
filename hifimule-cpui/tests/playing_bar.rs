//! The playback bar, and the buttons that start something.

mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use cpui::Key;
use cpui_test::{Harness, Role};
use serde_json::{Value, json};
use support::world::player::{Player, entry, output};
use support::{
    Fake, Screens, idle, named, open, open_library, rpc_error, sees, sees_soon, setup, wait,
};

fn with(player: Player) -> Arc<Fake> {
    let daemon = Arc::new(Fake::default());
    *daemon.world.player.lock().unwrap() = player;
    daemon
}

fn told(harness: &mut Harness<Screens>, daemon: &Arc<Fake>, method: &'static str) -> Value {
    wait(harness, method, |_| daemon.called(method) > 0);
    daemon.last(method)
}

fn failure(code: i64, name: &str) -> Result<Value, hifimule_cpui::client::RpcError> {
    let mut error = rpc_error(code);
    error.data = json!({ "code": name });
    Err(error)
}

/// The album list, with what plays told in the bar.
fn heard(daemon: &Arc<Fake>) -> Harness<Screens> {
    let mut harness = open_library(daemon, setup(1280, 860));
    sees_soon(&mut harness, "Song 1");
    harness
}

#[test]
fn it_tells_what_plays_and_where_it_is() {
    let daemon = with(Player::playing(3, 1));
    let harness = heard(&daemon);
    for words in [
        "Song 1", "Band", "0:30", "3:00", "Pause", "Stop", "Back", "Next",
    ] {
        assert!(sees(&harness, words), "{words}");
    }
    assert!(!sees(&harness, "Resume") && !sees(&harness, "Play something"));
    let slider = harness.get(Role::Slider, "Playback position");
    assert_eq!(slider.node.value(), Some("0:30 of 3:00"));
}

#[test]
fn each_control_is_for_what_is_seen() {
    let daemon = with(Player::playing(3, 1));
    let mut harness = heard(&daemon);
    harness.click(Role::Button, "Pause");
    sees_soon(&mut harness, "Resume");
    let asked = daemon.last("playback.control");
    let player = daemon.world.player.lock().unwrap();
    assert_eq!(asked["action"], "pause");
    assert_eq!(asked["instanceId"], player.instance);
    assert_eq!(asked["sessionId"], player.session);
    assert_eq!(asked["occurrenceId"], entry(1).occurrence);
    assert!(asked["commandId"].is_string());
    drop(player);
    wait(&mut harness, "the first command to end", |app| {
        !app.player().busy
    });
    harness.click(Role::Button, "Next");
    sees_soon(&mut harness, "Song 2");
    assert_eq!(daemon.last("playback.control")["action"], "next");
    wait(&mut harness, "the second command to end", |app| {
        !app.player().busy
    });
    // It was the last.
    let next = &named(&harness, Role::Button, "Next")[0];
    assert!(next.node.is_disabled());
}

#[test]
fn a_refused_command_is_told_until_something_else_plays() {
    let daemon = with(Player::playing(3, 1));
    let mut harness = heard(&daemon);
    daemon.answer_with("playback.control", failure(409, "PLAYBACK_BUSY"));
    harness.click(Role::Button, "Pause");
    sees_soon(&mut harness, "The playback action failed.");
    wait(&mut harness, "the command to end", |app| !app.player().busy);
    daemon.answer_with("playback.control", failure(409, "PERSISTENCE_FAILED"));
    harness.click(Role::Button, "Pause");
    sees_soon(&mut harness, "The playback position could not be saved.");
    daemon.answer_normally("playback.control");
    wait(&mut harness, "the command to end", |app| !app.player().busy);
    harness.click(Role::Button, "Next");
    sees_soon(&mut harness, "Song 2");
    assert!(!sees(&harness, "could not be saved"));
}

#[test]
fn with_nothing_selected_it_says_how_to_start() {
    let daemon = with(Player::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "Play something to start Radio");
    assert!(sees(&harness, "Nothing selected"));
    assert!(
        !sees(&harness, "Stop") && named(&harness, Role::Slider, "Playback position").is_empty()
    );
    harness.click(Role::Button, "Play something");
    sees_soon(&mut harness, "Radio is starting with the selected track.");
    sees_soon(&mut harness, "Song 0");
    assert_eq!(
        daemon.last("playback.startSelection"),
        json!({ "schemaVersion": 1 })
    );
}

#[test]
fn a_radio_that_cannot_start_leads_to_what_is_missing() {
    let daemon = with(Player::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "Nothing selected");
    let refused = failure(-32603, "PLAYBACK_SELECTION_SETUP");
    daemon.answer_with("playback.startSelection", refused);
    harness.click(Role::Button, "Play something");
    sees_soon(
        &mut harness,
        "Choose a valid source and save settings before starting.",
    );
    assert_eq!(
        named(&harness, Role::Button, "Open Playback settings").len(),
        1
    );
    let refused = failure(-32603, "OUTPUT_UNAVAILABLE");
    daemon.answer_with("playback.startSelection", refused);
    harness.click(Role::Button, "Play something");
    wait(&mut harness, "the second try", |_| {
        daemon.called("playback.startSelection") == 2
    });
    sees_soon(&mut harness, "Choose an audio output");
    harness.click(Role::Button, "Choose an audio output");
    sees_soon(&mut harness, "Refresh outputs");
}

#[test]
fn the_position_moves_when_it_is_let_go() {
    let daemon = with(Player {
        state: "paused",
        ..Player::playing(3, 1)
    });
    let mut harness = heard(&daemon);
    let slider = harness.get(Role::Slider, "Playback position");
    let slider = slider.rect();
    let (x, y, w, h) = (slider.x, slider.y, slider.w, slider.h);
    harness.press_at((x + w * 0.25, y + h / 2.0));
    harness.frame();
    harness.move_to((x + w * 0.5, y + h / 2.0));
    harness.frame();
    assert_eq!(daemon.called("playback.seek"), 0);
    harness.release_at((x + w * 0.5, y + h / 2.0));
    harness.frame();
    let asked = told(&mut harness, &daemon, "playback.seek");
    let position = asked["positionMs"].as_u64().unwrap();
    assert!((88_000..=92_000).contains(&position), "{position}");
    assert_eq!(asked["expectedGenerationId"], "1");
    sees_soon(&mut harness, "1:30");
}

#[test]
fn the_keyboard_moves_the_position_too() {
    let daemon = with(Player {
        state: "paused",
        ..Player::playing(3, 1)
    });
    let mut harness = heard(&daemon);
    daemon.answer_with("playback.seek", failure(-32602, "SEEK_FAILED"));
    let slider = harness.get(Role::Slider, "Playback position");
    let slider = slider.rect();
    harness.click_at((slider.x + 1.0, slider.y + slider.h / 2.0));
    harness.frame();
    sees_soon(
        &mut harness,
        "The track could not be moved to that position.",
    );
    daemon.answer_normally("playback.seek");
    harness.key(Key::End);
    wait(&mut harness, "the second position", |_| {
        daemon.called("playback.seek") > 1 && daemon.last("playback.seek")["positionMs"] == 180_000
    });
}

#[test]
fn a_lost_connection_stops_the_controls_and_can_be_retried() {
    let daemon = with(Player::playing(3, 1));
    let mut harness = heard(&daemon);
    daemon.offline.store(true, Ordering::Relaxed);
    sees_soon(&mut harness, "Connection lost.");
    assert!(named(&harness, Role::Button, "Pause")[0].node.is_disabled());
    daemon.offline.store(false, Ordering::Relaxed);
    harness.click(Role::Button, "Refresh playback status");
    wait(&mut harness, "the connection", |app| {
        app.player().is_fresh()
    });
    assert!(!named(&harness, Role::Button, "Pause")[0].node.is_disabled());
    assert!(!sees(&harness, "Connection lost."));
}

#[test]
fn an_answer_that_does_not_come_is_told() {
    let daemon = with(Player::playing(3, 1));
    let mut harness = heard(&daemon);
    daemon.hold("playback.getSession");
    sees_soon(&mut harness, "Playback status is out of date.");
    daemon.release("playback.getSession");
    wait(&mut harness, "the connection", |app| {
        app.player().is_fresh()
    });
}

#[test]
fn a_title_the_player_does_not_know_is_looked_up() {
    let mut player = Player::playing(3, 1);
    player.over = json!({ "playback": { "metadata": null } });
    let daemon = with(player);
    let mut harness = open_library(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "Song 1");
    let asked = daemon.last("playback.describeOccurrences");
    assert_eq!(asked["occurrenceIds"], json!([entry(1).occurrence]));
}

#[test]
fn guidance_can_be_hidden_and_shown() {
    let daemon = with(Player::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "Play something to start Radio");
    harness.click(Role::Button, "Hide playback guidance");
    harness.frame();
    assert!(!sees(&harness, "Play something to start Radio"));
    harness.click(Role::Button, "Show playback guidance");
    harness.frame();
    assert!(sees(&harness, "Play something to start Radio"));
}

#[test]
fn another_output_can_be_chosen() {
    let mut player = Player::playing(3, 1);
    let mut gone = output("hdmi", "Screen");
    gone["available"] = false.into();
    player.outputs.push(gone);
    let daemon = with(player);
    let mut harness = heard(&daemon);
    harness.click(Role::Button, "Audio output");
    sees_soon(&mut harness, "Output available");
    wait(&mut harness, "the outputs", |_| {
        daemon.called("playback.listOutputs") > 0
    });
    harness.frame();
    let choice = harness.get(Role::ComboBox, "Audio output");
    assert!(choice.node.value().unwrap().contains("Speakers · Built in"));
    harness.click(Role::ComboBox, "Audio output");
    harness.frame();
    harness.click(Role::ListBoxOption, "DAC · Built in");
    let asked = told(&mut harness, &daemon, "playback.selectOutput");
    assert_eq!(asked["outputId"], "dac");
    assert_eq!(asked["replaceInvalidConfig"], false);
    assert_eq!(asked["expectedOutputRevision"], "1");
    wait(&mut harness, "the other output", |app| {
        app.player()
            .session()
            .unwrap()
            .output
            .selected
            .as_ref()
            .unwrap()
            .output_id
            == "dac"
    });
    harness.key(Key::Escape);
    harness.frame();
    assert!(!sees(&harness, "Refresh outputs"));
}

#[test]
fn a_broken_output_setting_is_reset_by_a_choice() {
    let mut player = Player::playing(3, 1);
    player.output = None;
    player.over = json!({ "output": {
        "status": "error", "error": { "code": "OUTPUT_CONFIG_INVALID", "retryable": false },
    } });
    let daemon = with(player);
    let mut harness = heard(&daemon);
    harness.click(Role::Button, "Audio output");
    sees_soon(&mut harness, "Reset output setting");
    harness.click(Role::Button, "Reset output setting");
    sees_soon(
        &mut harness,
        "Choose an output to archive and reset the invalid setting.",
    );
    wait(&mut harness, "the outputs", |app| {
        !app.player().outputs.list.is_empty()
    });
    harness.click(Role::ComboBox, "Audio output");
    harness.frame();
    harness.click(Role::ListBoxOption, "DAC · Built in");
    let asked = told(&mut harness, &daemon, "playback.selectOutput");
    assert_eq!(asked["replaceInvalidConfig"], true);
}

#[test]
fn the_opinion_goes_to_the_server_of_the_track() {
    let daemon = with(Player::playing(3, 1));
    let mut harness = heard(&daemon);
    wait(&mut harness, "the buttons", |_| {
        daemon.called("playback.getFeedback") > 0
    });
    sees_soon(&mut harness, "Like on source server");
    harness.click(Role::Button, "Like on source server");
    let asked = told(&mut harness, &daemon, "playback.setFeedback");
    assert_eq!(asked["value"], "like");
    assert_eq!(asked["occurrenceId"], entry(1).occurrence);
    sees_soon(&mut harness, "The source server confirmed this action");
}

#[test]
fn a_source_without_preferences_has_no_buttons_for_them() {
    let daemon = with(Player {
        likes: false,
        ..Player::playing(3, 1)
    });
    let mut harness = heard(&daemon);
    wait(&mut harness, "the preference", |_| {
        daemon.called("playback.getFeedback") > 0
    });
    idle(&mut harness);
    assert!(!sees(&harness, "Like on source server"));
}

#[test]
fn reports_of_what_was_heard_are_told() {
    let mut player = Player::playing(3, 1);
    player.reports = vec![json!({
        "occurrenceId": entry(1).occurrence, "serverId": "portable-1", "status": "pending",
    })];
    let daemon = with(player);
    let mut harness = heard(&daemon);
    wait(&mut harness, "the reports", |_| {
        daemon.called("playback.listLiveReports") > 0
    });
    harness.click(Role::Button, "Show playback guidance");
    sees_soon(
        &mut harness,
        "My music (00000000): Listening report is waiting to send.",
    );
}

#[test]
fn an_album_is_played_from_its_card() {
    let daemon = with(Player::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    harness.click(Role::Button, "Play album Album 1");
    let asked = told(&mut harness, &daemon, "playback.playAlbum");
    assert_eq!(
        asked["source"],
        json!({ "serverId": "portable-1", "albumId": "album1" })
    );
    assert_eq!(asked["expectedQueueRevision"], "1");
    sees_soon(&mut harness, "Song 0");
}

#[test]
fn a_failure_to_play_is_told() {
    let daemon = with(Player::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    daemon.answer_with("playback.playAlbum", failure(-1, "ALBUM_SUPERSEDED"));
    harness.click(Role::Button, "Play album Album 1");
    told(&mut harness, &daemon, "playback.playAlbum");
    wait(&mut harness, "the end", |app| {
        !app.player().is_starting_any()
    });
    assert!(!sees(&harness, "error -1"), "another album took its place");
    daemon.answer_with("playback.playAlbum", Err(rpc_error(-1)));
    harness.click(Role::Button, "Play album Album 1");
    sees_soon(&mut harness, "error -1");
}

#[test]
fn a_track_is_played_previewed_and_queued_from_its_row() {
    let daemon = with(Player::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Tracks");
    idle(&mut harness);
    harness.click(Role::Button, "Play Track 2");
    let asked = told(&mut harness, &daemon, "playback.applySession");
    let source = json!({ "serverId": "portable-1", "trackId": "track2" });
    assert_eq!(
        asked["operation"],
        json!({ "type": "playTrack", "source": source })
    );
    sees_soon(&mut harness, "Asked for");
    harness.click(Role::Button, "Add Track 1 to queue");
    sees_soon(&mut harness, "Added 1 track(s) to the queue");
    let source = json!({ "serverId": "portable-1", "trackId": "track1" });
    let asked = daemon.last("playback.applySession");
    assert_eq!(
        asked["operation"],
        json!({ "type": "appendQueue", "sources": [source] })
    );
    harness.click(Role::Button, "Preview Track 1");
    sees_soon(&mut harness, "Song 77");
    assert_eq!(daemon.last("playback.previewTrack")["source"], source);
    sees_soon(&mut harness, "Preview · Playing");
    harness.click(Role::Button, "Return to session");
    sees_soon(&mut harness, "Asked for");
}

#[test]
fn a_queue_that_is_full_or_changed_says_so() {
    let daemon = with(Player::playing(1, 0));
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Tracks");
    idle(&mut harness);
    for (error, says) in [
        (
            failure(-32602, "QUEUE_LIMIT_EXCEEDED"),
            "The queue is full.",
        ),
        (
            failure(409, "QUEUE_REVISION_CONFLICT"),
            "The latest queue has been loaded",
        ),
        (failure(-1, "OTHER"), "The playback action failed."),
    ] {
        daemon.answer_with("playback.applySession", error);
        harness.click(Role::Button, "Add Track 1 to queue");
        sees_soon(&mut harness, says);
        wait(&mut harness, "the end", |app| {
            !app.player().is_starting_any()
        });
    }
}

#[test]
fn tracks_checked_are_queued_together() {
    let daemon = with(Player::playing(1, 0));
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Tracks");
    idle(&mut harness);
    for track in ["Track 0", "Track 2"] {
        harness.click(Role::CheckBox, track);
        harness.frame();
    }
    harness.click(Role::Button, "Add selection to queue");
    sees_soon(&mut harness, "Added 2 track(s) to the queue");
    let sources = &daemon.last("playback.applySession")["operation"]["sources"];
    assert_eq!(sources[0]["trackId"], "track0");
    assert_eq!(sources[1]["trackId"], "track2");
}

#[test]
fn only_tracks_can_be_queued() {
    let daemon = with(Player::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    harness.click(Role::Button, "List view");
    harness.frame();
    harness.click(Role::CheckBox, "Album 1");
    harness.frame();
    let add = &named(&harness, Role::Button, "Add selection to queue")[0];
    assert!(add.node.is_disabled());
}

#[test]
fn radio_starts_from_an_artist() {
    let daemon = with(Player::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Start radio from artist Artist 1");
    sees_soon(&mut harness, "Radio is starting with the selected track.");
    let saved = daemon.last("playback.saveSelectionConfig");
    let source = json!({ "serverId": "portable-1", "kind": "artist", "ref": "artist1" });
    assert_eq!(saved["sources"], json!([source]));
    assert_eq!(saved["maxTracks"], 16, "the rest stays as it was");
    assert_eq!(daemon.called("playback.startSelection"), 1);
}

#[test]
fn a_radio_whose_settings_cannot_be_kept_does_not_start() {
    let daemon = with(Player::default());
    daemon.answer_with("playback.saveSelectionConfig", Err(rpc_error(-1)));
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Start radio from artist Artist 1");
    sees_soon(&mut harness, "Settings could not be saved.");
    assert_eq!(daemon.called("playback.startSelection"), 0);
}

#[test]
fn an_episode_is_played() {
    let daemon = Arc::new(Fake::with_servers(&["podcasts"]));
    let mut harness = open(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Recent Episodes");
    idle(&mut harness);
    let play = named(&harness, Role::Button, "Play episode")[0].rect();
    harness.click_at((play.x + play.w / 2.0, play.y + play.h / 2.0));
    let asked = told(&mut harness, &daemon, "playback.playEpisode");
    assert_eq!(asked["episodeId"], "episode0");
    assert_eq!(asked["serverId"], "portable-1");
    assert!(
        asked.get("expectedGenerationId").is_none(),
        "it is not taken"
    );
}

#[test]
fn a_book_and_its_parts_can_be_played_but_not_queued() {
    let daemon = Arc::new(Fake::with_servers(&["books"]));
    let harness = open(&daemon, setup(1280, 860));
    assert_eq!(named(&harness, Role::Button, "Play book Book 1").len(), 1);
    assert!(!sees(&harness, "to queue"));
}

#[test]
fn the_reason_an_output_was_refused_stays() {
    let daemon = with(Player::playing(3, 1));
    let mut harness = heard(&daemon);
    harness.click(Role::Button, "Audio output");
    wait(&mut harness, "the outputs", |app| {
        !app.player().outputs.list.is_empty()
    });
    harness.frame();
    let refused = failure(-32603, "OUTPUT_UNAVAILABLE");
    daemon.answer_with("playback.selectOutput", refused);
    harness.click(Role::ComboBox, "Audio output");
    harness.frame();
    harness.click(Role::ListBoxOption, "DAC · Built in");
    told(&mut harness, &daemon, "playback.selectOutput");
    let before = daemon.called("playback.listOutputs");
    wait(&mut harness, "the outputs twice", |_| {
        daemon.called("playback.listOutputs") > before + 1
    });
    assert!(harness.app.0.player().outputs.refused.is_some());
}

#[test]
fn moving_the_track_keeps_the_opinion_of_it() {
    let daemon = with(Player::playing(3, 1));
    let mut harness = heard(&daemon);
    sees_soon(&mut harness, "Like on source server");
    daemon.hold("playback.getFeedback");
    daemon.hold("playback.setFeedback");
    harness.click(Role::Button, "Like on source server");
    harness.frame();
    harness.click(Role::Button, "Clear preference on source server");
    harness.click(Role::Slider, "Playback position");
    wait(&mut harness, "the new position", |app| {
        app.player().session().unwrap().generation_id == "2"
    });
    harness.frame();
    assert!(sees(&harness, "Like on source server"));
    daemon.release("playback.setFeedback");
    wait(&mut harness, "the second opinion", |_| {
        daemon.called("playback.setFeedback") == 2
    });
    assert_eq!(daemon.last("playback.setFeedback")["value"], "neutral");
    daemon.release("playback.getFeedback");
}

#[test]
fn the_last_position_wanted_is_where_it_ends() {
    let daemon = with(Player {
        state: "paused",
        ..Player::playing(3, 1)
    });
    let mut harness = heard(&daemon);
    daemon.hold("playback.seek");
    harness.click(Role::Slider, "Playback position");
    harness.frame();
    harness.key(Key::End);
    harness.frame();
    daemon.release("playback.seek");
    wait(&mut harness, "the last position", |app| {
        app.player().session().unwrap().position_ms == 180_000
    });
}
