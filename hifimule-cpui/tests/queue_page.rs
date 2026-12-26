//! What is shown in place of the library: the queue, what was heard, and the state of a radio.

mod support;

use std::sync::Arc;

use cpui_test::{Element, Harness, Role};
use serde_json::{Value, json};
use support::world::player::{Player, entry};
use support::{Fake, Screens, idle, named, open_library, rpc_error, sees, sees_soon, setup, wait};

type App = Harness<Screens>;

fn with(player: Player) -> Arc<Fake> {
    let daemon = Arc::new(Fake::default());
    *daemon.world.player.lock().unwrap() = player;
    daemon
}

fn failure(code: i64, name: &str) -> Result<Value, hifimule_cpui::client::RpcError> {
    let mut error = rpc_error(code);
    error.data = json!({ "code": name });
    Err(error)
}

/// The queue of a player that is at its second track of five.
fn playing(daemon: &Arc<Fake>) -> App {
    let mut harness = open_library(daemon, setup(1280, 1400));
    sees_soon(&mut harness, "Song 1");
    harness.click(Role::Button, "Show Playing");
    sees_soon(&mut harness, "3 queued");
    // Until the device is no longer told to be the one chosen, a press on it does nothing.
    wait(&mut harness, "the queue at rest", |app| {
        app.desk().devices.selected_path.is_none() && !app.queue().is_busy()
    });
    harness
}

/// The titles in the order they are shown, of what comes next.
fn upcoming(harness: &App) -> Vec<String> {
    let queue = harness.app.0.queue();
    let rows = queue.upcoming.rows.iter();
    rows.map(|row| row.title.clone().unwrap_or_default())
        .collect()
}

fn press(harness: &mut App, button: &Element) {
    let rect = button.rect();
    harness.click_at((rect.x + rect.w / 2.0, rect.y + rect.h / 2.0));
}

fn settled(harness: &mut App) {
    wait(harness, "the queue", |app| !app.queue().is_busy());
}

#[test]
fn the_queue_takes_the_place_of_the_library() {
    let daemon = with(Player::playing(5, 1));
    let mut harness = playing(&daemon);
    assert_eq!(
        daemon.last("destination.select"),
        json!({ "kind": "playback" })
    );
    for words in ["Playing", "Upcoming", "History", "1 queued"] {
        assert!(sees(&harness, words), "{words}");
    }
    let row = format!("Song 2 — Band · {}", "My music");
    assert!(sees(&harness, &row));
    assert!(sees(&harness, "Song 0 — Band"));
    assert!(!sees(&harness, "Album 1"));
    harness.click(Role::Button, "Browse library");
    harness.frame();
    assert!(!sees(&harness, "Upcoming") && named(&harness, Role::Button, "Artists").len() == 1);
}

#[test]
fn the_library_stays_where_playing_cannot_be_chosen() {
    let daemon = with(Player::playing(5, 1));
    let mut harness = open_library(&daemon, setup(1280, 900));
    daemon.answer_with("destination.select", Err(rpc_error(-32000)));
    harness.click(Role::Button, "Show Playing");
    wait(&mut harness, "the refusal", |_| {
        daemon.called("destination.select") > 0
    });
    idle(&mut harness);
    assert!(!sees(&harness, "Upcoming"));
}

#[test]
fn a_device_chosen_brings_the_library_back() {
    let daemon = with(Player::playing(5, 1));
    let mut harness = playing(&daemon);
    harness.click(Role::Button, "Player");
    wait(&mut harness, "the library", |app| !app.player().shown);
    assert!(!sees(&harness, "Upcoming"));
}

#[test]
fn a_track_is_moved_and_removed() {
    let daemon = with(Player::playing(5, 1));
    let mut harness = playing(&daemon);
    let up = &named(&harness, Role::Button, "Move up");
    assert!(up[0].node.is_disabled() && !up[1].node.is_disabled());
    let down = &named(&harness, Role::Button, "Move down");
    assert!(down[2].node.is_disabled() && !down[1].node.is_disabled());

    press(&mut harness, &up[2]);
    sees_soon(&mut harness, "Queue order updated.");
    settled(&mut harness);
    assert_eq!(upcoming(&harness), ["Song 2", "Song 4", "Song 3"]);
    assert_eq!(
        daemon.last("playback.applySession")["operation"],
        json!({ "type": "moveUpcoming", "occurrenceId": entry(4).occurrence,
                "beforeOccurrenceId": entry(3).occurrence })
    );
    harness.frame();
    // The same button again would move the same track further.
    let focused = harness.focused().expect("the button is still focused");
    assert_eq!(focused.name(), Some("Move up"));

    let down = &named(&harness, Role::Button, "Move down");
    press(&mut harness, &down[0]);
    wait(&mut harness, "the next order", |app| {
        app.queue().upcoming.rows[0].title.as_deref() == Some("Song 4")
    });
    settled(&mut harness);
    assert_eq!(upcoming(&harness), ["Song 4", "Song 2", "Song 3"]);

    let remove = &named(&harness, Role::Button, "Remove");
    press(&mut harness, &remove[1]);
    sees_soon(&mut harness, "Upcoming occurrence removed.");
    settled(&mut harness);
    assert_eq!(upcoming(&harness), ["Song 4", "Song 3"]);
    assert!(sees(&harness, "2 queued"));
}

#[test]
fn a_change_that_comes_too_late_is_not_repeated() {
    let daemon = with(Player::playing(5, 1));
    let mut harness = playing(&daemon);
    daemon.answer_with(
        "playback.applySession",
        failure(409, "QUEUE_REVISION_CONFLICT"),
    );
    let remove = &named(&harness, Role::Button, "Remove");
    let loaded = daemon.called("playback.listOccurrences");
    press(&mut harness, &remove[0]);
    sees_soon(&mut harness, "the edit was not repeated");
    settled(&mut harness);
    assert_eq!(daemon.called("playback.applySession"), 1);
    assert!(daemon.called("playback.listOccurrences") > loaded);
    assert_eq!(upcoming(&harness).len(), 3);
}

#[test]
fn a_change_that_fails_says_so() {
    let daemon = with(Player::playing(5, 1));
    let mut harness = playing(&daemon);
    daemon.answer_with("playback.applySession", failure(-32603, "OTHER"));
    let remove = &named(&harness, Role::Button, "Remove");
    press(&mut harness, &remove[0]);
    sees_soon(
        &mut harness,
        "The playback action failed. Check the current state and try again.",
    );
    settled(&mut harness);
    assert_eq!(upcoming(&harness).len(), 3);
}

#[test]
fn a_long_queue_is_shown_in_pages() {
    let daemon = with(Player::playing(252, 1));
    // Tall enough for a whole page.
    let mut harness = open_library(&daemon, setup(1280, 8000));
    sees_soon(&mut harness, "Song 1");
    harness.click(Role::Button, "Show Playing");
    sees_soon(&mut harness, "250 queued");
    settled(&mut harness);
    assert_eq!(upcoming(&harness)[0], "Song 2");
    let page = |harness: &mut App, label: &str, first: &str| {
        let button = named(harness, Role::Button, label).remove(0);
        press(harness, &button);
        let first = first.to_owned();
        wait(harness, "the page", move |app| {
            !app.queue().is_busy() && app.queue().upcoming.rows[0].title.as_deref() == Some(&*first)
        });
    };
    page(&mut harness, "Next page", "Song 102");
    page(&mut harness, "Next page", "Song 202");
    let next = &named(&harness, Role::Button, "Next page")[0];
    assert!(next.node.is_disabled());
    page(&mut harness, "Previous page", "Song 102");
    page(&mut harness, "Previous page", "Song 2");
}

#[test]
fn another_track_brings_another_queue() {
    let daemon = with(Player::playing(5, 1));
    let mut harness = playing(&daemon);
    harness.click(Role::Button, "Next");
    sees_soon(&mut harness, "2 queued");
    settled(&mut harness);
    assert_eq!(upcoming(&harness), ["Song 3", "Song 4"]);
    assert_eq!(harness.app.0.queue().history.rows.len(), 2);
}

#[test]
fn a_queue_that_cannot_be_read_can_be_tried_again() {
    let daemon = with(Player::playing(5, 1));
    daemon.answer_with("playback.listOccurrences", failure(-32603, "OTHER"));
    let mut harness = open_library(&daemon, setup(1280, 900));
    sees_soon(&mut harness, "Song 1");
    harness.click(Role::Button, "Show Playing");
    sees_soon(&mut harness, "could not be loaded");
    settled(&mut harness);
    daemon.answer_normally("playback.listOccurrences");
    // The bar can have one of its own.
    let retry = named(&harness, Role::Button, "Retry").remove(0);
    press(&mut harness, &retry);
    sees_soon(&mut harness, "3 queued");
    settled(&mut harness);
    assert!(!sees(&harness, "could not be loaded"));
}

#[test]
fn a_queue_that_changed_meanwhile_is_read_again() {
    let daemon = with(Player::playing(5, 1));
    daemon.answer_with("playback.listOccurrences", failure(-7, "QUEUE_CONFLICT"));
    let mut harness = open_library(&daemon, setup(1280, 900));
    sees_soon(&mut harness, "Song 1");
    harness.click(Role::Button, "Show Playing");
    wait(&mut harness, "both lists, twice", |_| {
        daemon.called("playback.listOccurrences") >= 4
    });
    daemon.answer_normally("playback.listOccurrences");
    // The third time comes by itself.
    sees_soon(&mut harness, "3 queued");
}

#[test]
fn an_empty_queue_says_so() {
    let daemon = with(Player::playing(1, 0));
    let mut harness = open_library(&daemon, setup(1280, 900));
    sees_soon(&mut harness, "Song 0");
    harness.click(Role::Button, "Show Playing");
    sees_soon(&mut harness, "No upcoming tracks.");
    sees_soon(&mut harness, "No listening history yet.");
}

#[test]
fn a_radio_that_waits_can_be_tried_again() {
    let mut player = Player::playing(5, 1);
    player.kind = "radio";
    player.radio = json!({
        "logicalId": "l", "status": "waiting", "reason": "radio.sourceFailure",
        "transition": { "reason": "radio.similarArtist" },
    });
    let daemon = with(player);
    let mut harness = playing(&daemon);
    sees_soon(
        &mut harness,
        "suggested as similar by the music server. A music source failed temporarily.",
    );
    harness.click(Role::Button, "Retry Radio");
    wait(&mut harness, "the retry", |_| {
        daemon.called("playback.control") > 0
    });
    assert_eq!(daemon.last("playback.control")["action"], "retry");
    daemon.answer_with("playback.control", failure(-32603, "OTHER"));
    wait(&mut harness, "the button again", |app| {
        !app.queue().retrying_radio
    });
    harness.click(Role::Button, "Retry Radio");
    sees_soon(&mut harness, "Radio could not retry.");
}
