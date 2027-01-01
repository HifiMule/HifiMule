//! The basket panel, with a device that keeps what is chosen.

mod support;

use std::sync::Arc;

use cpui::accesskit::Role;
use cpui_test::Harness;
use hifimule_cpui::state::capacity::Zone;
use serde_json::{Value, json};
use support::world::devices::{GIB, device};
use support::{
    Fake, Screens, idle, named, open, open_library, rpc_error, sees, sees_soon, setup, wait,
};

fn albums(daemon: &Arc<Fake>) -> Harness<Screens> {
    let mut harness = open_library(daemon, setup(1280, 860));
    harness.click(Role::Button, "Albums");
    idle(&mut harness);
    harness
}

fn item(id: &str, server: &str) -> Value {
    json!({"id": id, "name": format!("The {id}"), "type": "MusicAlbum", "serverId": server,
           "childCount": 2, "sizeTicks": 0, "sizeBytes": 0})
}

fn holding(items: Vec<Value>) -> Arc<Fake> {
    let daemon = Arc::new(Fake::default());
    let mut devices = daemon.world.devices.lock().unwrap();
    devices.baskets.insert("player".into(), (items, 4));
    drop(devices);
    daemon
}

fn saved(daemon: &Fake, id: &str) -> Vec<String> {
    let devices = daemon.world.devices.lock().unwrap();
    let items = devices.baskets.get(id).map(|(items, _)| items.clone());
    let items = items.unwrap_or_default().into_iter();
    items
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn what_is_added_reaches_the_device() {
    let daemon = Arc::new(Fake::default());
    let mut harness = albums(&daemon);
    harness.click(Role::Button, "Add to basket — Album 1");
    assert_eq!(daemon.called("manifest_save_basket"), 0, "not at once");
    assert!(sees(&harness, "Basket changed - ready to sync"));
    wait(&mut harness, "the save", |app| app.desk().is_settled());
    assert_eq!(saved(&daemon, "player"), ["album1"]);
    // On top of the first save, which the made-up daemon insists on.
    harness.click(Role::Button, "Add to basket — Album 2");
    wait(&mut harness, "the second save", |app| {
        app.desk().is_settled()
    });
    assert_eq!(saved(&daemon, "player"), ["album1", "album2"]);
}

#[test]
fn the_daemon_measures_what_is_chosen() {
    let daemon = Arc::new(Fake::default());
    let mut harness = albums(&daemon);
    harness.click(Role::Button, "Add to basket — Album 1");
    sees_soon(&mut harness, "10 tracks | 80 MB");
    assert!(sees(&harness, "Album - ~10 tracks - ~80 MB"));
    assert!(sees(&harness, "39.9 GB remaining"));
    let asked = daemon.last("basket.estimate");
    assert_eq!(asked["targetDeviceId"], "player");
    assert_eq!(asked["expectedProfileId"], "passthrough");
    assert_eq!(asked["force"], false);
    assert_eq!(
        daemon.called("basket.estimate"),
        1,
        "measuring is no change"
    );
}

#[test]
fn what_is_added_moves_the_gauge_only_once_it_is_measured() {
    let daemon = holding(vec![item("one", "portable-1")]);
    // What the daemon says of a device that converts without a limit.
    daemon.world.devices.lock().unwrap().current = json!({"plannedBitrateKbps": 9216});
    // Converted, it takes less than its files do now.
    daemon.answer_with(
        "basket.estimate",
        Ok(
            json!({"targetDeviceId": "player", "selectedBytes": 5 << 20, "expectedBytes": 5 << 20,
                  "reserveBytes": 0, "trackCount": 2, "items": [
                    {"id": "one", "serverId": "portable-1", "childCount": 2,
                     "sizeTicks": 36_000_000_000_u64, "sizeBytes": 90 << 20,
                     "plannedBytes": 5 << 20, "expectedBytes": 5 << 20, "reserveBytes": 0}]}),
        ),
    );
    let mut harness = albums(&daemon);
    sees_soon(&mut harness, "2 tracks | 5 MB");
    daemon.answer_normally("basket.estimate");
    daemon.hold("basket.estimate");
    harness.click(Role::Button, "Add to basket — Album 1");
    harness.frame();
    assert!(harness.app.0.basket().has("album1"));
    assert_eq!(harness.app.0.desk().size.bytes, 5 << 20);
    assert!(sees(&harness, "Album - ~10 tracks - ~…"));
    assert!(sees(&harness, "12 tracks | 5 MB"));
    daemon.release("basket.estimate");
    sees_soon(&mut harness, "12 tracks | 96 MB");
}

#[test]
fn a_selection_too_large_says_by_how_much() {
    let daemon = holding(vec![item("one", "portable-1")]);
    daemon.answer_with(
        "basket.estimate",
        Ok(
            json!({"targetDeviceId": "player", "selectedBytes": 42 * GIB, "expectedBytes": 41 * GIB,
                  "reserveBytes": GIB, "trackCount": 2, "items": []}),
        ),
    );
    let mut harness = open_library(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "Selection exceeds available space by 2.0 GB");
    assert!(sees(&harness, "2 tracks | 41.0 GB"));
    assert!(sees(&harness, "Safety reserve: 1.0 GB"));
    assert_eq!(harness.app.0.desk().capacity.unwrap().zone, Zone::Over);
}

#[test]
fn a_save_that_fails_is_told_and_kept_here() {
    let daemon = Arc::new(Fake::default());
    daemon.answer_with("manifest_save_basket", Err(rpc_error(-32010)));
    let mut harness = albums(&daemon);
    harness.click(Role::Button, "Add to basket — Album 1");
    sees_soon(&mut harness, "The basket could not be saved to the device");
    assert!(harness.app.0.basket().has("album1"));
    drop(harness);
    let kept = daemon.kept.lock().unwrap().clone().unwrap();
    assert_eq!(
        (&kept["unsaved"], &kept["basketItems"][0]["id"]),
        (&json!(true), &json!("album1"))
    );
    // The next start takes it up again, and saves it.
    daemon.answer_normally("manifest_save_basket");
    let mut harness = albums(&daemon);
    assert!(harness.app.0.basket().has("album1"));
    wait(&mut harness, "the save", |app| app.desk().is_settled());
    assert_eq!(saved(&daemon, "player"), ["album1"]);
}

#[test]
fn closing_the_window_saves_first() {
    let daemon = Arc::new(Fake::default());
    let mut harness = albums(&daemon);
    harness.click(Role::Button, "Add to basket — Album 1");
    drop(harness);
    assert_eq!(saved(&daemon, "player"), ["album1"]);
    let kept = daemon.kept.lock().unwrap().clone().unwrap();
    assert_eq!(
        (&kept["unsaved"], &kept["proposed"]),
        (&json!(false), &json!(true))
    );
}

#[test]
fn a_basket_changed_elsewhere_replaces_this_one() {
    let daemon = Arc::new(Fake::default());
    let mut harness = albums(&daemon);
    daemon.answer_with("manifest_save_basket", Err(rpc_error(-32009)));
    let theirs = vec![item("theirs", "portable-1")];
    daemon
        .world
        .devices
        .lock()
        .unwrap()
        .baskets
        .insert("player".into(), (theirs, 9));
    harness.click(Role::Button, "Add to basket — Album 1");
    wait(&mut harness, "the device's basket", |app| {
        app.basket().has("theirs")
    });
    assert!(!harness.app.0.basket().has("album1"));
    sees_soon(
        &mut harness,
        "The basket of this device was changed elsewhere",
    );
}

#[test]
fn a_save_the_daemon_kept_only_in_memory_loses_nothing() {
    let daemon = Arc::new(Fake::default());
    let mut harness = albums(&daemon);
    daemon.answer_with("manifest_save_basket", Err(rpc_error(-32010)));
    harness.click(Role::Button, "Add to basket — Album 1");
    sees_soon(&mut harness, "The basket could not be saved to the device");
    // The device could not be written to, but the daemon goes by what it was given.
    let given = daemon.last("manifest_save_basket")["basketItems"].clone();
    let mut devices = daemon.world.devices.lock().unwrap();
    let given = given.as_array().unwrap().clone();
    devices.baskets.insert("player".into(), (given, 1));
    drop(devices);
    daemon.answer_with("manifest_save_basket", Err(rpc_error(-32009)));
    let read = daemon.called("manifest_get_basket");
    harness.click(Role::Button, "Add to basket — Album 2");
    wait(&mut harness, "another look", |_| {
        daemon.called("manifest_get_basket") > read
    });
    daemon.answer_normally("manifest_save_basket");
    wait(&mut harness, "the save", |app| {
        app.desk().is_settled() && app.desk().is_open()
    });
    assert_eq!(saved(&daemon, "player"), ["album1", "album2"]);
    assert!(harness.app.0.basket().has("album2"));
}

#[test]
fn without_a_device_nothing_can_be_chosen() {
    let daemon = Arc::new(Fake::default());
    {
        let mut devices = daemon.world.devices.lock().unwrap();
        devices.connected.clear();
        devices.selected = None;
    }
    let mut harness = albums(&daemon);
    assert!(sees(&harness, "Select a device to start curating"));
    sees_soon(&mut harness, "Connect a device to view folders");
    assert!(harness.get(Role::Button, "Start Sync").node.is_disabled());
    harness.click(Role::Button, "Add to basket — Album 1");
    assert!(sees(&harness, "No device connected"));
    assert!(harness.app.0.basket().items().is_empty());
}

#[test]
fn unplugging_the_device_takes_its_basket_away() {
    let daemon = holding(vec![item("one", "portable-1")]);
    let mut harness = open_library(&daemon, setup(1280, 860));
    assert!(harness.app.0.basket().has("one"));
    {
        let mut devices = daemon.world.devices.lock().unwrap();
        devices.connected.clear();
        devices.selected = None;
    }
    wait(&mut harness, "the device to go", |app| {
        app.basket().items().is_empty()
    });
    assert!(sees(&harness, "Select a device to start curating"));
    let mut devices = daemon.world.devices.lock().unwrap();
    devices.connected.push(device("player", "Player"));
    devices.selected = Some("/player".into());
    drop(devices);
    wait(&mut harness, "the device to come back", |app| {
        app.basket().has("one")
    });
}

#[test]
fn choosing_another_device_saves_and_shows_its_basket() {
    let daemon = holding(Vec::new());
    {
        let mut devices = daemon.world.devices.lock().unwrap();
        devices.connected.push(device("phone", "Phone"));
        devices
            .baskets
            .insert("phone".into(), (vec![item("one", "portable-1")], 0));
    }
    let mut harness = albums(&daemon);
    harness.click(Role::Button, "Add to basket — Album 1");
    harness.click(Role::Button, "Phone");
    wait(&mut harness, "the phone's basket", |app| {
        app.basket().has("one")
    });
    assert_eq!(
        saved(&daemon, "player"),
        ["album1"],
        "saved before the change"
    );
    assert_eq!(
        daemon.last("destination.select"),
        json!({"kind": "device", "path": "/phone"})
    );
    assert!(!harness.app.0.basket().has("album1"));
}

#[test]
fn a_device_that_cannot_be_saved_to_is_not_left() {
    let daemon = holding(Vec::new());
    daemon
        .world
        .devices
        .lock()
        .unwrap()
        .connected
        .push(device("phone", "Phone"));
    daemon.answer_with("manifest_save_basket", Err(rpc_error(-1)));
    let mut harness = albums(&daemon);
    harness.click(Role::Button, "Add to basket — Album 1");
    harness.click(Role::Button, "Phone");
    sees_soon(&mut harness, "The basket could not be saved to the device");
    assert_eq!(daemon.called("destination.select"), 0);
    assert!(harness.app.0.basket().has("album1"));
}

#[test]
fn items_are_grouped_by_server_and_those_of_others_are_locked() {
    let mine = "portable-1";
    let daemon = holding(vec![
        item("one", mine),
        item("two", "gone"),
        item("three", mine),
    ]);
    let harness = open_library(&daemon, setup(1280, 860));
    let top = |words: &str| {
        let all = named(&harness, Role::Label, words);
        all.iter()
            .map(|label| label.rect().y)
            .fold(f32::MAX, f32::min)
    };
    assert!(top("The one") < top("The three") && top("The three") < top("Other server"));
    assert!(top("Other server") < top("The two"));
    assert!(
        harness
            .find(Role::Button, "Remove The one from basket")
            .is_some()
    );
    assert!(
        harness
            .find(Role::Button, "Remove The two from basket")
            .is_none()
    );
}

#[test]
fn clearing_the_basket_asks_first() {
    let daemon = holding(vec![item("one", "portable-1"), item("two", "portable-1")]);
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Clear All");
    harness.frame();
    assert!(sees(&harness, "Clear basket? This will remove 2 items."));
    harness.click(Role::Button, "Cancel");
    assert_eq!(harness.app.0.basket().items().len(), 2);
    harness.click(Role::Button, "Clear All");
    harness.frame();
    let clear = named(&harness, Role::Button, "Clear All");
    harness.click_at(clear.last().unwrap().center());
    assert!(harness.app.0.basket().items().is_empty());
    wait(&mut harness, "the save", |app| app.desk().is_settled());
    assert_eq!(saved(&daemon, "player"), Vec::<String>::new());
}

fn pipeline() -> Value {
    json!({"enabled": true, "sources": [{"kind": "library"}], "fallback": [{"kind": "library"}],
           "budget": {"maxBytes": 2 * GIB, "targetDurationSecs": 9000}, "unit": "album"})
}

#[test]
fn auto_fill_has_a_card_and_can_be_turned_off() {
    let daemon = Arc::new(Fake::default());
    daemon.world.devices.lock().unwrap().pipelines = json!({ "portable-1": pipeline() });
    let mut harness = open_library(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "will fill ~2.0 GB / ~2.5 h at sync time");
    assert!(sees(&harness, "fallback fills the rest"));
    assert!(sees(&harness, "Auto-Fill is on for this server"));
    harness.click(Role::Button, "Remove Auto-Fill Slot from basket");
    wait(&mut harness, "the change", |app| {
        !app.desk().devices.pipelines["portable-1"].enabled
    });
    let mut off = pipeline();
    off["enabled"] = false.into();
    let asked = daemon.last("autoFill.setPipeline");
    assert_eq!(asked, json!({"serverId": "portable-1", "pipeline": off}));
    assert_eq!(daemon.called("manifest_save_basket"), 0, "it is no item");
}

#[test]
fn auto_fill_of_another_device_is_left_alone() {
    let daemon = Arc::new(Fake::default());
    let mut devices = daemon.world.devices.lock().unwrap();
    devices.pipelines = json!({ "portable-1": pipeline() });
    drop(devices);
    let mut harness = open_library(&daemon, setup(1280, 860));
    let mut devices = daemon.world.devices.lock().unwrap();
    devices.plug_in("other", "Other");
    drop(devices);
    harness.click(Role::Button, "Remove Auto-Fill Slot from basket");
    sees_soon(&mut harness, "Failed to save Auto-Fill configuration");
    assert_eq!(daemon.called("autoFill.setPipeline"), 0);
}

#[test]
fn syncing_on_connect_is_a_switch() {
    let daemon = Arc::new(Fake::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "Auto-Sync on Connect");
    harness.click(Role::Switch, "Auto-Sync on Connect");
    wait(&mut harness, "the switch", |app| {
        app.desk().devices.auto_sync && daemon.called("device_set_auto_sync_on_connect") == 1
    });
    let asked = daemon.last("device_set_auto_sync_on_connect");
    assert_eq!(asked, json!({"deviceId": "player", "enabled": true}));
}

#[test]
fn the_folders_of_the_device_can_be_unfolded() {
    let daemon = Arc::new(Fake::default());
    let mut harness = open_library(&daemon, setup(1280, 860));
    sees_soon(&mut harness, "1 managed | 1 protected");
    assert!(!sees(&harness, "Photos"));
    let title = harness.get(Role::Button, "DEVICE FOLDERS").center();
    harness.click_at(title);
    harness.frame();
    assert!(sees(&harness, "Photos") && sees(&harness, "Protected"));
}

#[test]
fn a_device_that_could_not_be_read_is_told() {
    let daemon = Arc::new(Fake::default());
    daemon.world.devices.lock().unwrap().issues = vec![
        json!({"discoveryId": "d", "code": "DEVICE_OPEN_FAILED", "displayName": null, "retryable": true}),
    ];
    let harness = open_library(&daemon, setup(1280, 860));
    assert!(sees(
        &harness,
        "Could not open Device. Reconnect it or retry shortly."
    ));
}

#[test]
fn the_basket_can_become_a_playlist() {
    let daemon = holding(vec![item("one", "portable-1"), item("two", "gone")]);
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "Save as Playlist");
    harness.frame();
    assert!(sees(&harness, "Only items from My music will be saved."));
    assert!(sees(&harness, "1 item(s) will be saved."));
    harness.click(Role::Button, "Create Playlist");
    harness.frame();
    assert!(sees(&harness, "Enter a playlist name."));
    harness.click(Role::TextInput, "Playlist name");
    harness.type_text("Trip");
    harness.click(Role::Button, "Create Playlist");
    sees_soon(&mut harness, "Playlist created");
    assert_eq!(
        daemon.last("playlist.create"),
        json!({"name": "Trip", "itemIds": ["one"], "items": [{"id": "one", "serverId": "portable-1"}]})
    );
}

#[test]
fn signing_out_leaves_the_devices_basket_alone() {
    let daemon = holding(vec![item("one", "portable-1")]);
    let mut harness = open_library(&daemon, setup(1280, 860));
    harness.click(Role::Button, "My music");
    harness.frame();
    harness.click(Role::Button, "Log out");
    wait(&mut harness, "the end of the session", |app| {
        app.servers().current().is_none()
    });
    assert!(harness.app.0.basket().has("one"));
    assert_eq!(daemon.called("manifest_save_basket"), 0);
}

#[test]
fn an_empty_basket_can_still_take_files_away() {
    let daemon = Arc::new(Fake::default());
    let mut harness = open(&daemon, setup(1280, 860));
    assert!(harness.get(Role::Button, "Start Sync").node.is_disabled());
    daemon.world.devices.lock().unwrap().current = json!({ "syncedItemCount": 3 });
    wait(&mut harness, "the synced files", |app| {
        app.desk().devices.syncs_without_items()
    });
    assert!(!harness.get(Role::Button, "Start Sync").node.is_disabled());
}
