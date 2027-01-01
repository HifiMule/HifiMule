//! Changing a playlist.

mod support;

use std::sync::Arc;

use cpui::Key;
use cpui::accesskit::Role;
use cpui_test::Harness;
use hifimule_cpui::state::library::Mode;
use serde_json::{Value, json};
use support::{Fake, Screens, idle, open_library, rpc_error, sees, sees_soon, setup, wait};

fn song(id: &str, artist: &str, album: &str) -> Value {
    json!({
        "id": id, "title": format!("Song {id}"), "artistName": artist, "albumName": album,
        "duration": 61.0, "sizeBytes": 1_048_576,
    })
}

fn stocked() -> Arc<Fake> {
    let daemon = Fake::default();
    *daemon.world.playlist.lock().unwrap() = vec![
        song("a", "Miles", "Blue"),
        song("b", "Nina", "Live"),
        song("c", "Miles", "Live"),
    ];
    Arc::new(daemon)
}

fn playlists(daemon: &Arc<Fake>) -> Harness<Screens> {
    let mut harness = open_library(daemon, setup(1280, 860));
    harness.click(Role::Button, "Playlists");
    sees_soon(&mut harness, "Road trip");
    idle(&mut harness);
    harness
}

fn curate(daemon: &Arc<Fake>) -> Harness<Screens> {
    let mut harness = playlists(daemon);
    harness.click(Role::Button, "Curate — Road trip");
    sees_soon(&mut harness, "3 tracks");
    harness
}

fn ready(harness: &mut Harness<Screens>) {
    wait(harness, "the end of it", |app| {
        app.curation().is_none_or(|curation| !curation.busy)
    });
    harness.frame();
}

fn focused(harness: &Harness<Screens>) -> String {
    let focused = harness.focused().expect("something has the keyboard");
    focused.name().unwrap_or_default().to_owned()
}

#[test]
fn a_playlist_is_told_by_artist_and_album() {
    let daemon = stocked();
    let mut harness = curate(&daemon);
    assert_eq!(
        daemon.last("browse.getPlaylist"),
        json!({ "playlistId": "road" })
    );
    assert!(sees(&harness, "3m 3s") && sees(&harness, "3.0 MB"));
    assert!(sees(&harness, "Live · Nina"));
    harness.click(Role::Link, "Miles");
    harness.frame();
    assert!(!sees(&harness, "Song b") && sees(&harness, "Song c"));
    harness.click(Role::Link, "Live");
    harness.frame();
    assert!(!sees(&harness, "Song a") && sees(&harness, "#3"));
}

#[test]
fn tracks_are_moved_and_taken_out() {
    let daemon = stocked();
    let mut harness = curate(&daemon);
    harness.click(Role::Button, "Move “Song a” down");
    ready(&mut harness);
    assert_eq!(
        daemon.last("playlist.reorder")["trackIds"],
        json!(["b", "a", "c"])
    );
    // The keyboard goes along.
    assert_eq!(focused(&harness), "Move “Song a” down");
    harness.key(Key::Enter);
    ready(&mut harness);
    assert_eq!(
        daemon.last("playlist.reorder")["trackIds"],
        json!(["b", "c", "a"])
    );
    assert_eq!(focused(&harness), "Move “Song a” up");
    harness.click(Role::Button, "Remove artist “Miles”");
    ready(&mut harness);
    assert_eq!(
        daemon.last("playlist.removeTracks")["trackIds"],
        json!(["c", "a"])
    );
    assert!(sees(&harness, "1 track"));
    daemon.answer_with("playlist.removeTracks", Err(rpc_error(-1)));
    harness.click(Role::Button, "Remove track “Song b”");
    sees_soon(&mut harness, "Failed to remove tracks");
    assert!(sees(&harness, "Song b"));
}

#[test]
fn it_gets_another_name() {
    let daemon = stocked();
    let mut harness = curate(&daemon);
    harness.click(Role::Button, "Road trip — Rename playlist");
    harness.frame();
    harness.frame();
    assert_eq!(focused(&harness), "Rename playlist");
    harness.shortcut(cpui::Shortcut::command('a'));
    harness.type_text("Way home");
    daemon.answer_with("playlist.rename", Err(rpc_error(-1)));
    harness.key(Key::Enter);
    sees_soon(&mut harness, "Failed to rename playlist");
    daemon.answer_normally("playlist.rename");
    harness.click(Role::Button, "Save name");
    sees_soon(&mut harness, "Way home");
    wait(&mut harness, "the name", |app| {
        app.curation()
            .is_some_and(|curation| curation.name == "Way home")
    });
    harness.frame();
    let expected = json!({ "playlistId": "road", "name": "Way home" });
    assert_eq!(daemon.last("playlist.rename"), expected);
    assert_eq!(focused(&harness), "Way home — Rename playlist");
    harness.key(Key::Enter);
    harness.frame();
    harness.frame();
    harness.key(Key::Escape);
    harness.frame();
    assert_eq!(focused(&harness), "Way home — Rename playlist");
    assert_eq!(daemon.called("playlist.rename"), 2);
}

#[test]
fn it_is_deleted_once_that_is_confirmed() {
    let daemon = stocked();
    let mut harness = curate(&daemon);
    harness.click(Role::Button, "Delete playlist");
    harness.frame();
    harness.frame();
    assert!(sees(
        &harness,
        "Delete \"Road trip\"? This cannot be undone."
    ));
    harness.click(Role::Button, "Cancel");
    harness.settle();
    assert_eq!(daemon.called("playlist.delete"), 0);
    let asked = daemon.called("browse.listPlaylists");
    harness.click(Role::Button, "Delete playlist");
    harness.frame();
    harness.frame();
    harness.click(Role::Button, "Delete");
    wait(&mut harness, "the end", |app| app.curation().is_none());
    assert_eq!(
        daemon.last("playlist.delete"),
        json!({ "playlistId": "road" })
    );
    idle(&mut harness);
    assert!(daemon.called("browse.listPlaylists") > asked);
    assert!(sees(&harness, "Calm"));
}

#[test]
fn tracks_are_searched_and_added() {
    let daemon = stocked();
    let mut harness = curate(&daemon);
    harness.click(Role::Button, "Add tracks");
    harness.frame();
    harness.frame();
    assert_eq!(focused(&harness), "Search by title, artist, or album…");
    harness.type_text("tra");
    harness.frame();
    assert_eq!(daemon.called("browse.search"), 0);
    std::thread::sleep(std::time::Duration::from_millis(320));
    sees_soon(&mut harness, "Track 2");
    assert_eq!(daemon.last("browse.search"), json!({ "query": "tra" }));
    let add = harness.get(Role::Button, "Add Selected");
    assert!(add.node.is_disabled());
    harness.click(Role::CheckBox, "Track 2 · Artist 0 · Album 0");
    harness.click(Role::CheckBox, "Track 0 · Artist 0 · Album 0");
    harness.frame();
    harness.click(Role::Button, "Add Selected (2)");
    sees_soon(&mut harness, "5 tracks");
    let expected = json!({ "playlistId": "road", "trackIds": ["track2", "track0"] });
    assert_eq!(daemon.last("playlist.addTracks"), expected);
    assert!(sees(&harness, "Track added to playlist"));
}

#[test]
fn it_closes_with_its_tab_and_its_server() {
    let daemon = stocked();
    let mut harness = curate(&daemon);
    harness.click(Role::Button, "Playlists");
    wait(&mut harness, "the list", |app| app.curation().is_none());
    idle(&mut harness);
    harness.click(Role::Button, "Curate — Calm");
    wait(&mut harness, "the playlist", |app| {
        app.curation().is_some_and(|curation| curation.id == "calm")
    });
    harness.frame();
    harness.click(Role::Button, "Albums");
    wait(&mut harness, "the albums", |app| {
        app.curation().is_none() && app.library().mode == Some(Mode::Albums)
    });
}

#[test]
fn it_is_offered_where_it_can_be_done() {
    let mut world = Fake::default();
    world.world.writes_playlists = false;
    let harness = playlists(&Arc::new(world));
    assert!(harness.find(Role::Button, "Curate — Road trip").is_none());
}

#[test]
fn a_playlist_that_does_not_load_can_be_left_and_asked_for_again() {
    let daemon = stocked();
    let mut harness = playlists(&daemon);
    daemon.answer_with("browse.getPlaylist", Err(rpc_error(-1)));
    harness.click(Role::Button, "Curate — Road trip");
    sees_soon(&mut harness, "Try again");
    daemon.answer_normally("browse.getPlaylist");
    harness.click(Role::Button, "Try again");
    sees_soon(&mut harness, "Song a");
    harness.click(Role::Button, "Close");
    wait(&mut harness, "the list", |app| app.curation().is_none());
}

#[test]
fn a_search_of_a_closed_dialog_is_not_shown_in_the_next() {
    let daemon = stocked();
    let mut harness = curate(&daemon);
    daemon.hold("browse.search");
    for (asked, query) in [(1, "tra"), (2, "red")] {
        harness.click(Role::Button, "Add tracks");
        harness.frame();
        harness.frame();
        harness.type_text(query);
        harness.frame();
        std::thread::sleep(std::time::Duration::from_millis(320));
        wait(&mut harness, "the search", |_| {
            daemon.called("browse.search") == asked
        });
        if query == "tra" {
            harness.click(Role::Button, "Cancel");
            harness.settle();
        }
    }
    let adding = harness.app.0.curation().unwrap().adding.as_ref().unwrap();
    assert!(adding.turn() > 1, "it counts on from the search before");
    daemon.release("browse.search");
}
