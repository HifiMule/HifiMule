//! A sync from the press of the button to what came of it.

mod support;

use std::sync::Arc;

use cpui::accesskit::Role;
use cpui_test::Harness;
use hifimule_cpui::client::RpcError;
use hifimule_cpui::state::sync::Step;
use serde_json::{Value, json};
use support::world::devices::{Devices, GIB};
use support::{
    Fake, Screens, idle, named, open, open_library, rpc_error, sees, sees_soon, setup, wait,
};

fn item(id: &str) -> Value {
    json!({"id": id, "name": format!("The {id}"), "type": "MusicAlbum", "serverId": "portable-1",
           "childCount": 2, "sizeTicks": 0, "sizeBytes": 0})
}

/// A device that holds one album.
fn ready() -> Arc<Fake> {
    let daemon = Arc::new(Fake::default());
    change(&daemon, |devices| {
        devices
            .baskets
            .insert("player".into(), (vec![item("one")], 0));
    });
    daemon
}

fn change(daemon: &Fake, change: impl FnOnce(&mut Devices)) {
    change(&mut daemon.world.devices.lock().unwrap());
}

fn shown(daemon: &Arc<Fake>) -> Harness<Screens> {
    open_library(daemon, setup(1280, 860))
}

fn start(harness: &mut Harness<Screens>) {
    harness.click(Role::Button, "Start Sync");
}

/// Presses the button of this name that is on top.
fn press(harness: &mut Harness<Screens>, name: &str) {
    harness.frame();
    let all = named(harness, Role::Button, name);
    harness.click_at(all.last().unwrap_or_else(|| panic!("no {name}")).center());
}

fn told(message: &str) -> RpcError {
    RpcError {
        message: message.into(),
        ..rpc_error(-6)
    }
}

#[test]
fn a_sync_tells_how_far_it_is_and_then_what_it_did() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    start(&mut harness);
    harness.frame();
    assert!(sees(&harness, "Starting...") && !sees(&harness, "The one"));
    sees_soon(&mut harness, "0/0");
    let params = daemon.last("sync_prepare");
    assert_eq!(
        params["itemIds"],
        json!([{"id": "one", "serverId": "portable-1"}])
    );
    assert_eq!(params["basketItems"][0]["id"], "one");
    assert_eq!(
        (&params["force"], params.get("autoFill")),
        (&json!(false), None)
    );
    let execute = json!({"planId": "plan", "confirmDestructiveCleanup": false, "force": false});
    assert_eq!(daemon.last("sync_execute"), execute);
    change(&daemon, |devices| {
        devices.progress(
            json!({"currentFile": "Music/a.mp3", "filesCompleted": 1, "filesTotal": 4,
            "averageReadingSpeedMbS": 20.0, "averageWritingSpeedMbS": 4.0}),
        );
    });
    sees_soon(&mut harness, "1/4");
    assert!(sees(&harness, "a.mp3") && sees(&harness, "1 of 4 files"));
    assert!(sees(&harness, "Read 20.0 MB/s - Write 4.0 MB/s"));
    change(&daemon, |devices| {
        devices.progress(json!({"status": "complete", "filesCompleted": 4,
            "bytesTransferred": 4 << 20, "warnings": ["One had no cover"]}));
    });
    sees_soon(&mut harness, "Sync complete with warnings");
    assert!(sees(&harness, "4 files transferred (4 MB)") && sees(&harness, "One had no cover"));
    let asked = daemon.called("get_daemon_state");
    wait(&mut harness, "more news", |_| {
        daemon.called("get_daemon_state") > asked + 1
    });
    assert!(
        sees(&harness, "Sync complete with warnings"),
        "until it is dismissed"
    );
    harness.click(Role::Button, "Done");
    harness.frame();
    assert!(sees(&harness, "The one"));
}

#[test]
fn what_was_just_chosen_is_saved_before_the_sync() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    harness.click(Role::Button, "Add to basket — Album 1");
    assert!(sees(&harness, "Basket changed - ready to sync"));
    start(&mut harness);
    wait(&mut harness, "the sync", |app| {
        app.sync().operation.is_some()
    });
    let calls = daemon.calls.lock().unwrap().clone();
    let at = |method: &str| calls.iter().position(|(name, _)| name == method).unwrap();
    assert!(at("manifest_save_basket") < at("sync_prepare"));
    assert_eq!(
        daemon.last("sync_prepare")["itemIds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    change(&daemon, |devices| {
        devices.progress(json!({"status": "complete"}))
    });
    sees_soon(&mut harness, "Sync Complete");
    harness.click(Role::Button, "Done");
    harness.frame();
    assert!(!sees(&harness, "Basket changed - ready to sync"));
}

#[test]
fn a_basket_that_cannot_be_saved_is_not_synced() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    daemon.answer_with("manifest_save_basket", Err(rpc_error(-1)));
    harness.click(Role::Button, "Add to basket — Album 1");
    start(&mut harness);
    sees_soon(
        &mut harness,
        "Failed to start sync: The basket could not be saved to the device",
    );
    assert_eq!(daemon.called("sync_prepare"), 0);
}

#[test]
fn a_transfer_that_may_not_fit_is_asked_about() {
    let daemon = ready();
    change(&daemon, |devices| {
        devices.plan = json!({"totalBytes": 50 * GIB})
    });
    let mut harness = shown(&daemon);
    start(&mut harness);
    sees_soon(
        &mut harness,
        "Estimated transfer: 50.0 GB; available now: 40.0 GB.",
    );
    press(&mut harness, "Cancel");
    wait(&mut harness, "the plan to go", |_| {
        daemon.called("sync_plan_discard") == 1
    });
    assert!(sees(&harness, "The one") && harness.app.0.sync().is_idle());
    assert_eq!(daemon.called("sync_execute"), 0);
    start(&mut harness);
    sees_soon(&mut harness, "Estimated transfer: 50.0 GB");
    press(&mut harness, "Start Sync");
    wait(&mut harness, "the sync", |app| {
        app.sync().operation.is_some()
    });
}

#[test]
fn what_cannot_be_synced_is_listed_in_pages() {
    let daemon = ready();
    change(&daemon, |devices| {
        let blocked = |name: &str, code: Option<&str>| json!({"name": name, "reason": "as it is", "reasonCode": code});
        devices.blocked = vec![
            blocked("Book", Some("provider-auth")),
            blocked("Talk", None),
            blocked("Last", Some("remote-item-missing")),
        ];
    });
    let mut harness = shown(&daemon);
    start(&mut harness);
    sees_soon(&mut harness, "1–2 / 3");
    assert!(sees(
        &harness,
        "Blocked for this device — Reconnect the Audiobookshelf account"
    ));
    assert!(sees(&harness, "Blocked for this device — as it is"));
    assert!(harness.get(Role::Button, "←").node.is_disabled());
    harness.click(Role::Button, "→");
    sees_soon(&mut harness, "3–3 / 3");
    assert!(sees(&harness, "Last") && !sees(&harness, "Book"));
    harness.click(Role::Button, "←");
    sees_soon(&mut harness, "1–2 / 3");
    press(&mut harness, "Start Sync");
    wait(&mut harness, "the sync", |app| {
        app.sync().operation.is_some()
    });
}

#[test]
fn removing_many_files_is_asked_about() {
    let daemon = ready();
    change(&daemon, |devices| {
        devices.plan = json!({"destructiveCleanupCount": 12,
            "changeReasons": [{"reason": "No longer selected", "count": 12}]});
    });
    let mut harness = shown(&daemon);
    start(&mut harness);
    sees_soon(
        &mut harness,
        "This sync will remove 12 managed files. Continue?",
    );
    assert!(sees(&harness, "12 No longer selected"));
    press(&mut harness, "Start Sync");
    wait(&mut harness, "the sync", |app| {
        app.sync().operation.is_some()
    });
    assert_eq!(
        daemon.last("sync_execute")["confirmDestructiveCleanup"],
        true
    );
}

#[test]
fn everything_can_be_copied_again_once() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    harness.click(Role::Button, "Sync options");
    harness.frame();
    harness.click(Role::MenuItem, "Force Sync");
    wait(&mut harness, "the sync", |app| {
        app.sync().operation.is_some()
    });
    assert_eq!(daemon.last("sync_prepare")["force"], true);
    assert_eq!(daemon.last("sync_execute")["force"], true);
    change(&daemon, |devices| {
        devices.progress(json!({"status": "complete"}))
    });
    sees_soon(&mut harness, "Sync Complete");
    harness.click(Role::Button, "Done");
    harness.frame();
    start(&mut harness);
    wait(&mut harness, "the next one", |app| {
        app.sync().operation.is_some()
    });
    assert_eq!(daemon.last("sync_prepare")["force"], false);
}

#[test]
fn a_sync_under_way_can_be_cancelled() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    start(&mut harness);
    sees_soon(&mut harness, "0/0");
    daemon.hold("sync_cancel");
    harness.click(Role::Button, "Cancel Sync");
    harness.frame();
    assert!(sees(&harness, "Cancelling..."));
    daemon.release("sync_cancel");
    sees_soon(&mut harness, "The one");
    assert_eq!(daemon.last("sync_cancel"), json!({"operationId": "op"}));
    assert!(harness.app.0.sync().is_idle());
}

#[test]
fn a_cancel_that_fails_can_be_tried_again() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    start(&mut harness);
    sees_soon(&mut harness, "0/0");
    daemon.answer_with("sync_cancel", Err(rpc_error(-1)));
    harness.click(Role::Button, "Cancel Sync");
    wait(&mut harness, "the answer", |app| {
        daemon.called("sync_cancel") == 1 && !app.sync().cancelling
    });
    assert!(harness.app.0.sync().is_busy() && sees(&harness, "Cancel Sync"));
}

#[test]
fn a_plan_that_comes_after_the_cancel_is_thrown_away() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    daemon.hold("sync_prepare");
    daemon.answer_with("sync_cancel", Ok(json!({"cancelled": true})));
    start(&mut harness);
    wait(&mut harness, "the preparation", |app| {
        app.sync().is_at(Step::Preparing)
    });
    harness.click(Role::Button, "Cancel Sync");
    wait(&mut harness, "the cancel", |_| {
        daemon.called("sync_cancel") == 1
    });
    assert_eq!(daemon.last("sync_cancel"), json!({}));
    daemon.release("sync_prepare");
    wait(&mut harness, "the end", |app| app.sync().is_idle());
    wait(&mut harness, "the plan to go", |_| {
        daemon.called("sync_plan_discard") == 1
    });
    assert_eq!(daemon.called("sync_execute"), 0);
}

#[test]
fn nothing_to_cancel_yet_ends_it_and_the_late_plan() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    daemon.hold("sync_prepare");
    daemon.answer_with("sync_cancel", Err(rpc_error(-1)));
    start(&mut harness);
    wait(&mut harness, "the preparation", |app| {
        app.sync().is_at(Step::Preparing)
    });
    harness.click(Role::Button, "Cancel Sync");
    wait(&mut harness, "the end", |app| app.sync().is_idle());
    daemon.release("sync_prepare");
    wait(&mut harness, "the plan to go", |_| {
        daemon.called("sync_plan_discard") == 1
    });
    assert!(harness.app.0.sync().is_idle() && daemon.called("sync_execute") == 0);
}

#[test]
fn a_sync_that_fails_says_why_and_can_be_tried_again() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    start(&mut harness);
    sees_soon(&mut harness, "0/0");
    change(&daemon, |devices| {
        devices.progress(json!({"status": "failed", "errors": [
            {"jellyfinId": "x", "filename": "a.mp3", "errorMessage": "disk full"},
            {"jellyfinId": "y", "filename": "", "errorMessage": ""}]}));
    });
    sees_soon(&mut harness, "Sync Failed");
    assert!(sees(&harness, "a.mp3: disk full") && sees(&harness, "y: Unknown file error"));
    wait(&mut harness, "the state of the device", |app| {
        app.desk().devices.dirty
    });
    harness.click(Role::Button, "Retry Sync");
    sees_soon(&mut harness, "0/0");
    assert_eq!(daemon.called("sync_execute"), 2);
}

#[test]
fn a_sync_that_cannot_start_can_be_dismissed() {
    let daemon = ready();
    daemon.answer_with("sync_prepare", Err(told("The device is locked")));
    let mut harness = shown(&daemon);
    start(&mut harness);
    sees_soon(&mut harness, "Failed to start sync: The device is locked");
    harness.click(Role::Button, "Dismiss");
    harness.frame();
    assert!(sees(&harness, "The one"));
}

#[test]
fn when_another_sync_was_faster_it_is_followed() {
    let daemon = ready();
    daemon.answer_with(
        "sync_execute",
        Err(told("A sync operation is already in progress")),
    );
    let mut harness = shown(&daemon);
    daemon.hold("sync_execute");
    start(&mut harness);
    wait(&mut harness, "the start", |app| {
        app.sync().is_at(Step::Executing)
    });
    // While it prepares itself, one waits for it.
    change(&daemon, |devices| devices.preparing = true);
    daemon.release("sync_execute");
    wait(&mut harness, "the wait", |app| {
        app.sync().is_at(Step::Looking)
    });
    change(&daemon, |devices| {
        devices.preparing = false;
        devices.progress(json!({"id": "theirs", "filesTotal": 7}));
    });
    sees_soon(&mut harness, "0/7");
    assert_eq!(harness.app.0.sync().operation.as_deref(), Some("theirs"));
}

#[test]
fn a_sync_started_by_plugging_in_is_shown_once() {
    let daemon = ready();
    change(&daemon, |devices| {
        devices.progress(json!({"filesCompleted": 2, "filesTotal": 9}))
    });
    let mut harness = open(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "2/9");
    assert_eq!(daemon.called("sync_prepare"), 0);
    change(&daemon, |devices| {
        devices.progress(json!({"status": "complete"}))
    });
    sees_soon(&mut harness, "Sync Complete");
    // The state may still name it for a moment.
    change(&daemon, |devices| {
        devices.progress(json!({"status": "running"}))
    });
    harness.click(Role::Button, "Done");
    let asked = daemon.called("get_daemon_state");
    wait(&mut harness, "more news", |_| {
        daemon.called("get_daemon_state") > asked + 1
    });
    assert!(harness.app.0.sync().is_idle());
}

#[test]
fn a_connection_lost_is_no_end_of_the_sync() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    start(&mut harness);
    sees_soon(&mut harness, "0/0");
    daemon.answer_with("sync_get_operation_status", Err(rpc_error(-1)));
    sees_soon(&mut harness, "Sync status unavailable");
    assert!(harness.app.0.sync().is_busy() && !sees(&harness, "The one"));
    daemon.answer_normally("sync_get_operation_status");
    harness.click(Role::Button, "Check status");
    sees_soon(&mut harness, "Sync status restored.");
    assert!(sees(&harness, "0/0"));
}

#[test]
fn auto_fill_goes_with_the_sync() {
    let daemon = ready();
    change(&daemon, |devices| {
        devices.pipelines = json!({"portable-1": {"enabled": true, "sources": [],
            "budget": {"maxBytes": 2 * GIB}}});
    });
    let mut harness = shown(&daemon);
    start(&mut harness);
    wait(&mut harness, "the sync", |app| {
        app.sync().operation.is_some()
    });
    let fill = json!([{"serverId": "portable-1", "enabled": true, "maxBytes": 2 * GIB,
        "excludeItemIds": ["one"]}]);
    assert_eq!(daemon.last("sync_prepare")["autoFill"], fill);
}

#[test]
fn an_empty_basket_takes_the_files_away() {
    let daemon = Arc::new(Fake::default());
    change(&daemon, |devices| {
        devices.current = json!({"syncedItemCount": 3})
    });
    let mut harness = open(&daemon, setup(1280, 860));
    assert!(harness.find(Role::Button, "Sync options").is_none());
    start(&mut harness);
    wait(&mut harness, "the sync", |app| {
        app.sync().operation.is_some()
    });
    assert_eq!(daemon.last("sync_prepare")["itemIds"], json!([]));
}

#[test]
fn after_a_sync_the_device_is_looked_at_again() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    sees_soon(&mut harness, "1 managed | 1 protected");
    start(&mut harness);
    sees_soon(&mut harness, "0/0");
    change(&daemon, |devices| {
        devices.synced_at = Some(1_798_314_517);
        devices.free = 30 * GIB;
        devices.progress(json!({"status": "complete"}));
    });
    sees_soon(&mut harness, "Sync Complete");
    harness.click(Role::Button, "Done");
    sees_soon(&mut harness, "30.0 GB remaining");
    // The next start finds a device that was synced.
    drop(harness);
    assert!(sees(&shown(&daemon), "The one"));
}

const ANOTHER: &str = "Another device was selected in the meantime";

#[test]
fn what_was_chosen_for_one_device_is_not_put_on_one_just_plugged_in() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    change(&daemon, |devices| devices.plug_in("other", "Other"));
    start(&mut harness);
    sees_soon(&mut harness, ANOTHER);
    assert_eq!(daemon.called("sync_prepare"), 0);
}

#[test]
fn a_plan_made_for_another_device_is_thrown_away() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    daemon.hold("sync_prepare");
    start(&mut harness);
    wait(&mut harness, "the preparation", |_| {
        daemon.called("sync_prepare") == 1
    });
    change(&daemon, |devices| devices.plug_in("other", "Other"));
    daemon.release("sync_prepare");
    sees_soon(&mut harness, ANOTHER);
    wait(&mut harness, "the plan to go", |_| {
        daemon.called("sync_plan_discard") == 1
    });
    assert_eq!(daemon.called("sync_execute"), 0);
}

#[test]
fn a_size_measured_before_a_change_limits_nothing_after_it() {
    let daemon = ready();
    change(&daemon, |devices| {
        devices.pipelines = json!({"portable-1": {"enabled": true, "sources": [], "budget": {}}});
    });
    let mut harness = shown(&daemon);
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    sees_soon(&mut harness, "2 tracks | 16 MB");
    daemon.hold("basket.estimate");
    start(&mut harness);
    wait(&mut harness, "the measuring", |app| {
        app.sync().is_at(Step::Measuring)
    });
    harness.click(Role::Button, "Add to basket — Album 1");
    daemon.release("basket.estimate");
    wait(&mut harness, "the sync", |app| {
        app.sync().operation.is_some()
    });
    let asked = daemon.last("sync_prepare");
    assert_eq!(asked["itemIds"].as_array().unwrap().len(), 2);
    assert_eq!(asked["autoFill"][0].get("maxBytes"), None);
}

#[test]
fn a_sync_that_something_else_took_the_place_of_can_be_started_again() {
    let daemon = ready();
    let mut harness = shown(&daemon);
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    daemon.hold("manifest_save_basket");
    harness.click(Role::Button, "Add to basket — Album 1");
    start(&mut harness);
    harness.frame();
    assert!(harness.app.0.sync().is_busy());
    harness.click(Role::Button, "Show Playing");
    harness.frame();
    assert!(!harness.app.0.sync().is_busy());
    daemon.release("manifest_save_basket");
    wait(&mut harness, "the page", |app| app.player().shown);
    assert_eq!(daemon.called("sync_prepare"), 0);
}
