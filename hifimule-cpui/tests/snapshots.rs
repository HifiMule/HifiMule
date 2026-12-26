//! Saving what is listened to, looking through what was saved, and making something of it.

mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use cpui::Key;
use cpui_test::{Harness, Role};
use hifimule_cpui::app::{HifiMule, Message};
use hifimule_cpui::mailbox::Mailbox;
use hifimule_cpui::text::Strings;
use serde_json::{Value, json};
use support::world::player::{Player, uuid};
use support::{
    Fake, Screens, idle, launch, named, open_library, rpc_error, sees, sees_soon, setup, wait,
};

type App = Harness<Screens>;

const COMMIT: &str = "playback.commitSnapshotBasketExport";

fn with(player: Player) -> Arc<Fake> {
    let daemon = Arc::new(Fake::default());
    *daemon.world.player.lock().unwrap() = player;
    daemon
}

fn failure(name: &str) -> Result<Value, hifimule_cpui::client::RpcError> {
    let mut error = rpc_error(-32602);
    error.data = json!({ "code": name });
    Err(error)
}

fn playing(daemon: &Arc<Fake>) -> App {
    let mut harness = open_library(daemon, setup(1280, 1600));
    sees_soon(&mut harness, "Song 1");
    harness.click(Role::Button, "Show Playing");
    sees_soon(&mut harness, "3 queued");
    harness
}

/// A player with something saved, whose content is shown.
fn opened(daemon: &Arc<Fake>) -> App {
    let mut harness = playing(daemon);
    harness.click(Role::Button, "Saved snapshots");
    sees_soon(&mut harness, "Evening · 5 tracks");
    let rows = harness.all(Role::Button);
    let row = rows
        .iter()
        .find(|row| row.name().is_some_and(|name| name.starts_with("Evening ·")));
    let rect = row.unwrap().rect();
    harness.click_at((rect.x + 20.0, rect.y + rect.h / 2.0));
    sees_soon(&mut harness, "Song 4");
    wait(&mut harness, "what was made of it", |_| {
        daemon.called("playback.listSnapshotBasketExports") > 0
    });
    idle(&mut harness);
    harness
}

fn with_evening(change: impl FnOnce(&mut Player)) -> Arc<Fake> {
    let mut player = Player::playing(5, 1);
    player.save("Evening", &uuid(90));
    change(&mut player);
    with(player)
}

/// The same with the device chosen again: listening here was the destination till then.
fn on_device(daemon: &Arc<Fake>) -> App {
    let mut harness = opened(daemon);
    harness.click(Role::Button, "Player");
    wait(&mut harness, "the basket", |app| app.desk().is_open());
    idle(&mut harness);
    harness
}

fn request() -> Value {
    json!({ "version": 1, "request": {
        "schemaVersion": 1, "operationId": uuid(90), "instanceId": uuid(1),
        "sessionId": uuid(2), "expectedQueueRevision": "1",
        "expectedMainOccurrenceId": null, "name": "Evening",
    } })
}

#[test]
fn what_is_listened_to_is_saved_under_a_name() {
    let daemon = with(Player::playing(5, 1));
    let mut harness = playing(&daemon);
    daemon.hold("playback.saveSnapshot");
    harness.click(Role::Button, "Save listening snapshot");
    wait(&mut harness, "the request", |_| {
        daemon.called("playback.saveSnapshot") == 1
    });
    // It is on this computer before anything can go wrong.
    let kept = daemon.kept_save.lock().unwrap().clone().unwrap();
    let sent = daemon.last("playback.saveSnapshot");
    assert_eq!(kept, json!({ "version": 1, "request": sent }));
    assert_eq!(sent["expectedMainOccurrenceId"], uuid(1001));
    assert!(sent["name"].as_str().unwrap().starts_with("Listening"));
    daemon.release("playback.saveSnapshot");
    sees_soon(&mut harness, "View saved");
    assert_eq!(*daemon.kept_save.lock().unwrap(), None);
    harness.click(Role::Button, "View saved snapshot");
    sees_soon(&mut harness, "Song 4");
    assert!(!sees(&harness, "Upcoming"));
}

#[test]
fn an_empty_session_is_not_saved() {
    let daemon = with(Player::default());
    let mut harness = open_library(&daemon, setup(1280, 1400));
    harness.click(Role::Button, "Show Playing");
    wait(&mut harness, "the player", |app| {
        app.player().shown && app.player().is_fresh()
    });
    harness.frame();
    harness.click(Role::Button, "Save listening snapshot");
    wait(&mut harness, "the answer", |app| {
        daemon.called("playback.saveSnapshot") > 0 && !app.saves().is_busy()
    });
    assert!(harness.app.0.saves().saved().is_none() && !harness.app.0.saves().is_pending());
}

#[test]
fn a_lost_answer_is_found_out_about() {
    let daemon = with(Player::playing(5, 1));
    let mut harness = playing(&daemon);
    daemon.answer_with("playback.saveSnapshot", Err(rpc_error(-1)));
    harness.click(Role::Button, "Save listening snapshot");
    wait(&mut harness, "the failure", |app| {
        app.saves().is_pending() && !app.saves().is_busy()
    });
    harness.frame();
    let first = daemon.last("playback.saveSnapshot");
    assert!(
        harness
            .get(Role::Button, "Save listening snapshot")
            .node
            .is_disabled()
    );
    daemon.answer_normally("playback.saveSnapshot");
    // The daemon never had it: the very same request goes out again.
    daemon.answer_with("playback.getSnapshot", failure("SNAPSHOT_NOT_FOUND"));
    let recover = harness.app.0.saves().is_pending();
    assert!(recover);
    harness.click(Role::Button, "Recover save result");
    wait(&mut harness, "the save", |app| {
        app.saves().saved().is_some()
    });
    assert_eq!(daemon.last("playback.saveSnapshot"), first);
}

#[test]
fn a_request_of_before_is_taken_up_when_the_page_opens() {
    let daemon = with_evening(|_| {});
    *daemon.kept_save.lock().unwrap() = Some(request());
    let mut harness = playing(&daemon);
    wait(&mut harness, "the save", |app| {
        app.saves().saved().is_some()
    });
    assert_eq!(daemon.last("playback.getSnapshot")["operationId"], uuid(90));
    assert_eq!(daemon.called("playback.saveSnapshot"), 0);
    assert_eq!(*daemon.kept_save.lock().unwrap(), None);
}

#[test]
fn a_request_to_another_daemon_is_not_sent_again() {
    let daemon = with(Player::playing(5, 1));
    let mut old = request();
    old["request"]["instanceId"] = uuid(66).into();
    *daemon.kept_save.lock().unwrap() = Some(old);
    daemon.answer_with("playback.getSnapshot", failure("SNAPSHOT_NOT_FOUND"));
    let mut harness = playing(&daemon);
    wait(&mut harness, "the answer", |app| !app.saves().is_pending());
    assert_eq!(daemon.called("playback.getSnapshot"), 2);
    assert_eq!(daemon.called("playback.saveSnapshot"), 0);
    // The session was looked at since: another can be saved.
    wait(&mut harness, "the player", |app| app.saves().can_save());
}

#[test]
fn nothing_is_sent_that_could_not_be_found_again() {
    let daemon = with(Player::playing(5, 1));
    let mut harness = playing(&daemon);
    daemon.no_record.store(true, Ordering::Relaxed);
    harness.click(Role::Button, "Save listening snapshot");
    wait(&mut harness, "the refusal", |app| app.saves().failed());
    assert_eq!(daemon.called("playback.saveSnapshot"), 0);
}

#[test]
fn what_was_saved_is_looked_through() {
    let mut player = Player::playing(120, 1);
    for n in 0..60 {
        player.save(&format!("Night {n}"), &uuid(100 + n));
    }
    let daemon = with(player);
    let mut harness = open_library(&daemon, setup(1280, 3200));
    harness.click(Role::Button, "Show Playing");
    sees_soon(&mut harness, "Upcoming");
    harness.click(Role::Button, "Saved snapshots");
    sees_soon(&mut harness, "Night 59 ·");
    assert!(!sees(&harness, "Upcoming") && !sees(&harness, "Night 9 ·"));
    harness.click(Role::Button, "Next page");
    sees_soon(&mut harness, "Night 9 ·");
    assert_eq!(daemon.last("playback.listSnapshots")["cursor"], "50");
    harness.click(Role::Button, "Previous page");
    sees_soon(&mut harness, "Night 59 ·");
    harness.key(Key::Escape);
    harness.frame();
    assert!(sees(&harness, "Upcoming") && !sees(&harness, "Night 59 ·"));
}

#[test]
fn a_page_that_cannot_be_read_is_asked_for_again() {
    let daemon = with_evening(|_| {});
    let mut harness = playing(&daemon);
    daemon.answer_with("playback.listSnapshots", failure("SNAPSHOT_CORRUPT"));
    harness.click(Role::Button, "Saved snapshots");
    wait(&mut harness, "the failure", |app| {
        app.browser().error.is_some()
    });
    harness.frame();
    daemon.answer_normally("playback.listSnapshots");
    harness.click(Role::Button, "Retry");
    sees_soon(&mut harness, "Evening · 5 tracks");
}

#[test]
fn playlists_are_made_once_agreed_to_and_followed() {
    let daemon = with_evening(|_| {});
    let mut harness = opened(&daemon);
    harness.click(Role::Button, "Save to server playlists");
    wait(&mut harness, "the question", |app| {
        app.browser().exports.question.is_some()
    });
    harness.frame();
    assert!(sees(&harness, "My music: 5"));
    assert_eq!(daemon.called("playback.startSnapshotPlaylistExport"), 0);
    let agree = named(&harness, Role::Button, "Save to server playlists")
        .pop()
        .unwrap()
        .rect();
    harness.click_at((agree.x + 5.0, agree.y + 5.0));
    wait(&mut harness, "the end", |app| {
        let made = app.browser().exports.playlists.as_ref();
        made.is_some_and(|made| made.status == "succeeded")
    });
    let sent = daemon.last("playback.startSnapshotPlaylistExport");
    assert_eq!(sent["name"], "Evening");
    assert_eq!(
        daemon.last("playback.getSnapshotPlaylistExport")["operationId"],
        sent["operationId"]
    );
    harness.advance(std::time::Duration::from_secs(3));
    idle(&mut harness);
    assert_eq!(daemon.called("playback.getSnapshotPlaylistExport"), 1);
}

#[test]
fn a_playlist_that_failed_is_made_again() {
    let daemon = with_evening(|player| {
        player.playlist_exports = vec![json!({
            "operationId": uuid(70), "snapshotId": uuid(5001), "name": "Evening",
            "status": "partial", "createdAt": null, "parts": [{
                "serverId": "portable-1", "sourceLabel": "My music", "state": "failed",
                "expectedCount": "5", "confirmedCount": "0", "playlistId": null,
                "reason": null, "attempt": 1, "safeToRetry": true,
            }],
        })];
    });
    let mut harness = opened(&daemon);
    harness.click(Role::Button, "Retry");
    wait(&mut harness, "the end", |app| {
        let made = app.browser().exports.playlists.as_ref();
        made.is_some_and(|made| made.status == "succeeded")
    });
    assert_eq!(
        daemon.last("playback.retrySnapshotPlaylistExport"),
        json!({ "schemaVersion": 1, "operationId": uuid(70), "serverId": "portable-1" })
    );
}

#[test]
fn without_a_device_there_is_no_basket_to_fill() {
    let daemon = with_evening(|_| {});
    let harness = opened(&daemon);
    assert!(
        harness
            .get(Role::Button, "Add to basket")
            .node
            .is_disabled()
    );
    assert!(
        harness
            .get(Role::Button, "Replace basket")
            .node
            .is_disabled()
    );
}

#[test]
fn a_basket_is_replaced_once_agreed_to() {
    let daemon = with_evening(|_| {});
    let mut harness = on_device(&daemon);
    // Choosing the device did not close what is to go into its basket.
    assert!(sees(&harness, "Song 4"));
    harness.click(Role::Button, "Replace basket");
    wait(&mut harness, "the question", |app| {
        app.browser().exports.question.is_some()
    });
    harness.frame();
    assert_eq!(daemon.called(COMMIT), 0);
    let agree = named(&harness, Role::Button, "Replace basket")
        .pop()
        .unwrap()
        .rect();
    harness.click_at((agree.x + 5.0, agree.y + 5.0));
    sees_soon(&mut harness, "Saved song");
    let sent = daemon.last(COMMIT);
    assert_eq!(
        (&sent["action"], &sent["expectedBasketHash"]),
        (&json!("replace"), &json!("before"))
    );
    let basket = harness.app.0.basket();
    assert_eq!(basket.items().len(), 1);
    // What is chosen next is saved against the basket as it is now.
    wait(&mut harness, "the rest", |app| {
        !app.desk().is_going() && app.desk().is_settled()
    });
}

#[test]
fn nothing_is_changed_without_agreement() {
    let daemon = with_evening(|_| {});
    let mut harness = on_device(&daemon);
    harness.click(Role::Button, "Add to basket");
    wait(&mut harness, "the question", |app| {
        app.browser().exports.question.is_some()
    });
    harness.frame();
    harness.click(Role::Button, "Cancel");
    harness.frame();
    assert_eq!(daemon.called(COMMIT), 0);
    // It can be asked for again, and the basket can be changed by hand.
    assert!(
        !harness
            .get(Role::Button, "Add to basket")
            .node
            .is_disabled()
    );
    assert!(!harness.app.0.desk().is_exporting());
}

#[test]
fn a_basket_that_would_not_be_the_same_is_not_made() {
    let daemon = with_evening(|player| {
        player.limitations = vec![json!({
            "ordinal": "2", "code": "repeatUnsupported", "serverId": "portable-1",
            "trackId": "track2",
        })];
    });
    let mut harness = on_device(&daemon);
    harness.click(Role::Button, "Add to basket");
    wait(&mut harness, "the refusal", |app| {
        !app.browser().exports.filling
    });
    assert!(harness.app.0.browser().exports.question.is_none());
    assert!(!harness.app.0.desk().is_exporting());
    assert_eq!(daemon.called(COMMIT), 0);
}

#[test]
fn an_uncertain_change_of_a_basket_is_asked_about() {
    let daemon = with_evening(|player| {
        player.basket_exports = vec![json!({
            "operationId": uuid(71), "snapshotId": uuid(5001), "targetDeviceId": "player",
            "action": "add", "state": "commitUncertain", "preBasketHash": "a",
            "postBasketHash": null, "basketItems": null, "reason": null,
        })];
    });
    let mut harness = opened(&daemon);
    harness.click(Role::Button, "Review uncertain result");
    wait(&mut harness, "the answer", |app| {
        let changes = &app.browser().exports.uncertain;
        changes.iter().all(|(change, _)| change.state == "failed")
    });
    harness.frame();
    assert!(named(&harness, Role::Button, "Review uncertain result").is_empty());
}

#[test]
fn what_was_saved_is_reached_without_a_server() {
    let daemon = with_evening(|_| {});
    daemon.world.servers.lock().unwrap().clear();
    let mut harness = launch(&daemon, setup(1280, 1400));
    wait(&mut harness, "the player", |app| {
        app.is_hub() && app.player().shown
    });
    assert_eq!(daemon.called("destination.select"), 0);
    sees_soon(&mut harness, "Saved snapshots");
}

#[test]
fn a_request_of_before_is_reached_without_a_server() {
    let daemon = with(Player::default());
    daemon.world.servers.lock().unwrap().clear();
    *daemon.kept_save.lock().unwrap() = Some(request());
    let mut harness = launch(&daemon, setup(1280, 1400));
    wait(&mut harness, "the player", |app| {
        app.is_hub() && app.player().shown
    });
}

#[test]
fn the_tray_opens_the_outputs_and_the_settings() {
    let daemon = with(Player::playing(5, 1));
    let (mailbox, messages) = Mailbox::new();
    let app = HifiMule::new(
        daemon.clone(),
        (mailbox.clone(), messages),
        Strings::new("en"),
    );
    let mut harness = Harness::with(setup(1280, 1400), Screens(app));
    harness.app.0.start();
    wait(&mut harness, "the player", |app| app.player().is_fresh());
    mailbox.send(Message::Activate("r1".into(), Some("output")));
    wait(&mut harness, "the outputs", |app| app.player().outputs.open);
    mailbox.send(Message::Activate("r2".into(), Some("settings")));
    wait(&mut harness, "the settings", |app| app.player().shown);
    wait(&mut harness, "the page", |app| {
        app.radio().focus.is_none() && app.radio().is_loaded()
    });
    harness.frame();
    assert_eq!(harness.focused().unwrap().name(), Some("Add source"));
}

#[test]
fn a_basket_whose_answer_was_lost_is_read_again() {
    let daemon = with_evening(|_| {});
    let mut harness = on_device(&daemon);
    harness.click(Role::Button, "Replace basket");
    wait(&mut harness, "the question", |app| {
        app.browser().exports.question.is_some()
    });
    harness.frame();
    let lost = hifimule_cpui::client::RpcError {
        data: Value::Null,
        ..failure("LOST").unwrap_err()
    };
    daemon.answer_with(COMMIT, Err(lost));
    let read = daemon.called("manifest_get_basket");
    let agree = named(&harness, Role::Button, "Replace basket")
        .pop()
        .unwrap();
    harness.click_at(agree.center());
    wait(&mut harness, "the basket", |app| {
        daemon.called("manifest_get_basket") > read && app.desk().is_open()
    });
}
