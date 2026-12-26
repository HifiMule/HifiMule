//! Repairing a device after a sync that was interrupted.

mod support;

use std::sync::Arc;

use cpui::accesskit::Role;
use cpui_test::Harness;
use serde_json::json;
use support::world::devices::file;
use support::{Fake, Screens, named, open, rpc_error, sees, sees_soon, setup, wait};

fn interrupted(missing: &[&str], orphaned: &[&str]) -> Arc<Fake> {
    let daemon = Arc::new(Fake::default());
    let mut devices = daemon.world.devices.lock().unwrap();
    devices.dirty = true;
    devices.missing = missing.iter().map(|id| file(id)).collect();
    devices.orphaned = orphaned.iter().map(|id| file(id)).collect();
    drop(devices);
    daemon
}

fn opened(daemon: &Arc<Fake>) -> Harness<Screens> {
    let mut harness = open(daemon, setup(1280, 860));
    harness.click(Role::Button, "Open sync repair");
    wait(&mut harness, "the differences", |app| {
        app.repair().is_some_and(|repair| repair.found.is_some())
    });
    harness
}

fn missing(harness: &Harness<Screens>) -> usize {
    harness.app.0.repair().unwrap().all_missing().len()
}

#[test]
fn a_device_to_repair_cannot_be_synced_first() {
    let daemon = interrupted(&[], &[]);
    let mut harness = open(&daemon, setup(1280, 860));
    assert!(sees(&harness, "Repair needed"));
    assert!(
        harness
            .get(Role::Button, "Repair device first")
            .node
            .is_disabled()
    );
    assert!(harness.find(Role::Button, "Start Sync").is_none());
    harness.click(Role::Button, "Open sync repair");
    sees_soon(
        &mut harness,
        "The manifest matches the files on your device.",
    );
    harness.click(Role::Button, "Clear Dirty Flag");
    wait(&mut harness, "the end", |app| app.repair().is_none());
    harness.frame();
    assert!(!sees(&harness, "Repair needed"));
    assert!(harness.find(Role::Button, "Start Sync").is_some());
}

#[test]
fn what_is_missing_can_be_pruned_one_by_one_or_all() {
    let daemon = interrupted(&["a", "b", "c"], &[]);
    let mut harness = opened(&daemon);
    assert!(sees(&harness, "Song a") && sees(&harness, "Music/Band/a.mp3"));
    let prune = named(&harness, Role::Button, "Prune");
    assert_eq!(prune.len(), 3);
    harness.click_at(prune[0].center());
    wait(&mut harness, "the change", |app| {
        app.repair()
            .is_some_and(|repair| !repair.busy && repair.all_missing().len() == 2)
    });
    assert_eq!(daemon.last("manifest_prune"), json!({"itemIds": ["a"]}));
    harness.click(Role::Button, "Prune All Missing (2)");
    sees_soon(&mut harness, "No Discrepancies Found");
    assert_eq!(
        daemon.last("manifest_prune"),
        json!({"itemIds": ["b", "c"]})
    );
}

#[test]
fn a_file_goes_to_the_only_entry_missing() {
    let daemon = interrupted(&["a"], &["x"]);
    let mut harness = opened(&daemon);
    harness.click(Role::Button, "Re-link");
    sees_soon(&mut harness, "No Discrepancies Found");
    assert_eq!(
        daemon.last("manifest_relink"),
        json!({"jellyfinId": "a", "newLocalPath": "Music/Band/x.mp3"})
    );
}

#[test]
fn among_several_entries_one_is_picked() {
    let daemon = interrupted(&["a", "b"], &["x"]);
    let mut harness = opened(&daemon);
    harness.click(Role::Button, "Re-link");
    harness.frame();
    assert_eq!(daemon.called("manifest_relink"), 0);
    harness.click(Role::ComboBox, "Link to...");
    harness.frame();
    harness.click(Role::ListBoxOption, "Song b");
    wait(&mut harness, "the link", |app| {
        app.repair()
            .is_some_and(|repair| !repair.busy && repair.all_missing() == ["a"])
    });
    assert_eq!(daemon.last("manifest_relink")["jellyfinId"], "b");
}

#[test]
fn a_file_without_an_entry_stays_where_it_is() {
    let daemon = interrupted(&[], &["x"]);
    let mut harness = opened(&daemon);
    assert!(harness.get(Role::Button, "Re-link").node.is_disabled());
    assert!(
        harness
            .get(Role::Button, "Prune All Missing (0)")
            .node
            .is_disabled()
    );
    assert!(sees(&harness, "click Finish & Clear Dirty to proceed."));
    harness.click(Role::Button, "Finish & Clear Dirty");
    wait(&mut harness, "the end", |app| app.repair().is_none());
}

#[test]
fn a_repair_that_fails_is_told_and_changes_nothing() {
    let daemon = interrupted(&["a"], &["x"]);
    let mut harness = opened(&daemon);
    daemon.answer_with("manifest_relink", Ok(json!({"success": false})));
    harness.click(Role::Button, "Re-link");
    sees_soon(&mut harness, "Couldn't re-link the file");
    daemon.answer_with("manifest_prune", Err(rpc_error(-1)));
    harness.click(Role::Button, "Prune");
    sees_soon(&mut harness, "Couldn't prune the selected files");
    daemon.answer_with("manifest_clear_dirty", Err(rpc_error(-1)));
    harness.click(Role::Button, "Finish & Clear Dirty");
    sees_soon(&mut harness, "Couldn't clear the dirty flag");
    assert_eq!(missing(&harness), 1);
}

#[test]
fn a_look_that_fails_can_be_tried_again() {
    let daemon = interrupted(&["a"], &[]);
    daemon.answer_with("manifest_get_discrepancies", Err(rpc_error(-1)));
    let mut harness = opened(&daemon);
    assert!(sees(&harness, "Failed to scan device"));
    daemon.answer_normally("manifest_get_discrepancies");
    harness.click(Role::Button, "Retry");
    sees_soon(&mut harness, "Song a");
}

#[test]
fn it_cannot_be_closed_while_it_changes_something() {
    let daemon = interrupted(&["a"], &[]);
    let mut harness = opened(&daemon);
    daemon.hold("manifest_prune");
    harness.click(Role::Button, "Prune");
    harness.key(cpui::Key::Escape);
    harness.frame();
    assert!(harness.app.0.repair().is_some());
    daemon.release("manifest_prune");
    sees_soon(&mut harness, "No Discrepancies Found");
    harness.key(cpui::Key::Escape);
    wait(&mut harness, "the end", |app| app.repair().is_none());
}

#[test]
fn it_can_be_left_for_later() {
    let daemon = interrupted(&["a"], &[]);
    let mut harness = opened(&daemon);
    harness.click(Role::Button, "Close");
    wait(&mut harness, "the end", |app| app.repair().is_none());
    harness.frame();
    assert!(sees(&harness, "Repair needed"), "it is still to do");
}

#[test]
fn it_never_changes_another_device() {
    let daemon = interrupted(&["a", "b"], &[]);
    let mut harness = opened(&daemon);
    let mut devices = daemon.world.devices.lock().unwrap();
    devices.plug_in("other", "Other");
    drop(devices);
    harness.click(Role::Button, "Prune All Missing (2)");
    sees_soon(&mut harness, "Another device was selected in the meantime");
    wait(&mut harness, "the panel to go", |app| {
        app.repair().is_none()
    });
    assert_eq!(daemon.called("manifest_prune"), 0);
}
