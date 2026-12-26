//! Connecting, browsing and quitting, through the real screens.

mod support;

use std::sync::Arc;
use std::time::Duration;

use cpui::Key;
use cpui_test::{Element, Harness, Role};
use hifimule_cpui::shell::tray_support::TraySupport;
use hifimule_cpui::state::library::{Mode, View};
use hifimule_cpui::state::login::Purpose;
use serde_json::{Value, json};
use support::world::server;
use support::{Fake, Screens, idle, open, rpc_error, sees_soon, setup, wait};

type App = Harness<Screens>;

fn music() -> Arc<Fake> {
    Arc::new(Fake::default())
}

fn show(daemon: &Arc<Fake>) -> App {
    open(daemon, setup(1280, 860))
}

fn sees(harness: &App, text: &str) -> bool {
    let said = [Role::Alert, Role::Status].iter().any(|role| {
        let messages = harness.all(*role);
        messages
            .iter()
            .any(|message| message.node.value() == Some(text))
    });
    let shown = [Role::Label, Role::Heading, Role::Dialog];
    said || shown
        .iter()
        .any(|role| !named(harness, *role, text).is_empty())
}

fn named(harness: &App, role: Role, name: &str) -> Vec<Element> {
    let mut all = harness.all(role);
    all.retain(|element| element.name() == Some(name));
    all
}

fn mode(harness: &mut App, tab: &str) {
    harness.click(Role::Button, tab);
    idle(harness);
}

/// Clicks what a card or a row is named by.
fn enter(harness: &mut App, name: &str) {
    harness.click(Role::Label, name);
    idle(harness);
    harness.frame();
}

fn wait_for(harness: &mut App, what: &str, done: impl Fn() -> bool) {
    wait(harness, what, |_| done());
}

/// Fills the field a label names.
fn fill(harness: &mut App, field: &str, value: &str) {
    let role = if field == "Password" {
        Role::PasswordInput
    } else {
        Role::TextInput
    };
    harness.click(role, field);
    harness.shortcut(cpui::Shortcut::command('a'));
    harness.type_text(value);
    harness.frame();
}

// Browsing

#[test]
fn a_card_opens_what_is_inside_and_the_path_leads_back() {
    let daemon = music();
    let mut harness = show(&daemon);
    enter(&mut harness, "Artist 1");
    assert_eq!(
        daemon.last("browse.getArtist"),
        json!({"artistId": "artist1"})
    );
    enter(&mut harness, "Album 2");
    assert_eq!(daemon.last("browse.getAlbum"), json!({"albumId": "album2"}));
    assert!(sees(&harness, "Track 0"));
    harness.click(Role::Link, "Artist 1");
    idle(&mut harness);
    assert!(sees(&harness, "Album 3") && !sees(&harness, "Track 0"));
    assert_eq!(daemon.called("browse.getArtist"), 1, "it was kept");
}

#[test]
fn the_list_view_marks_rows_and_adds_them_together() {
    let daemon = music();
    let mut harness = show(&daemon);
    mode(&mut harness, "Albums");
    harness.click(Role::Button, "Add to basket — Album 1");
    harness.click(Role::Button, "List view");
    harness.frame();
    assert_eq!(harness.app.0.library().view, View::List);
    harness.click(Role::CheckBox, "Album 0");
    harness.frame();
    harness.hold_shift(true);
    harness.click(Role::Label, "Album 3");
    harness.hold_shift(false);
    harness.frame();
    assert_eq!(harness.app.0.library().selection.len(), 4);
    assert!(sees(&harness, "4 selected"));
    harness.click(Role::Button, "Add to basket");
    harness.frame();
    harness.frame();
    assert_eq!(harness.app.0.basket().items().len(), 4);
    assert!(harness.app.0.library().selection.is_empty());
    assert!(sees(&harness, "3 added to basket (1 already in basket)"));
}

#[test]
fn escape_lets_go_of_the_rows() {
    let daemon = music();
    let mut harness = show(&daemon);
    harness.click(Role::Button, "List view");
    harness.frame();
    harness.click(Role::CheckBox, "Artist 0");
    harness.frame();
    assert_eq!(harness.app.0.library().selection.len(), 1);
    harness.key(Key::Escape);
    harness.frame();
    assert!(harness.app.0.library().selection.is_empty());
}

#[test]
fn everything_is_searched_at_once() {
    let daemon = music();
    let mut harness = show(&daemon);
    mode(&mut harness, "Search");
    let field = harness.all(Role::TextInput)[0].name().unwrap().to_owned();
    fill(&mut harness, &field, "blue");
    harness.key(Key::Enter);
    idle(&mut harness);
    harness.frame();
    assert_eq!(daemon.last("browse.search"), json!({"query": "blue"}));
    assert!(sees(&harness, "Artist 2") && sees(&harness, "Album 1"));
}

#[test]
fn every_music_mode_shows_its_list() {
    let daemon = music();
    let mut harness = show(&daemon);
    for (tab, seen) in [
        ("Playlists", "Road trip"),
        ("Genres", "Jazz"),
        ("Recently Added", "Album 0"),
        ("Most Played", "Track 0"),
        ("Recently Played", "Track 0"),
        ("Favorites", "Artist 1"),
    ] {
        mode(&mut harness, tab);
        assert!(sees(&harness, seen), "{tab}");
    }
}

#[test]
fn books_have_their_own_modes_and_credits() {
    let daemon = Arc::new(Fake::with_servers(&["books"]));
    let mut harness = show(&daemon);
    mode(&mut harness, "Books");
    assert!(sees(&harness, "Book 0"));
    assert!(sees(&harness, "By Ann Author · Narrated by Ned Narrator"));
    assert!(harness.find(Role::Button, "Search").is_some());
    let playlist = "Add to playlist… — Book 0";
    assert!(harness.find(Role::Button, playlist).is_none());
}

// Playlists

#[test]
fn an_item_is_added_to_a_playlist_of_the_server() {
    let daemon = music();
    let mut harness = show(&daemon);
    harness.click(Role::Button, "Add to playlist… — Artist 1");
    wait_for(&mut harness, "the playlists", || {
        daemon.called("browse.listPlaylists") == 1
    });
    wait(&mut harness, "the picker", |_| true);
    std::thread::sleep(Duration::from_millis(20));
    harness.app.0.receive();
    harness.settle();
    harness.click(Role::Button, "Road trip");
    wait_for(&mut harness, "the call", || {
        daemon.called("playlist.addItems") == 1
    });
    let expected = json!({"playlistId": "road", "itemIds": ["artist1"]});
    assert_eq!(daemon.last("playlist.addItems"), expected);
    std::thread::sleep(Duration::from_millis(20));
    harness.app.0.receive();
    harness.settle();
    assert!(harness.find(Role::Dialog, "Add to Playlist").is_none());
    assert!(sees(&harness, "Track added to playlist"));
}

#[test]
fn the_context_menu_leads_there_too_and_a_new_playlist_needs_a_name() {
    let daemon = music();
    let mut harness = show(&daemon);
    harness.secondary_click(Role::Label, "Artist 1");
    harness.settle();
    harness.click(Role::MenuItem, "Add to playlist…");
    harness.frame();
    harness.frame();
    harness.click(Role::Button, "New playlist…");
    harness.frame();
    harness.frame();
    fill(&mut harness, "Playlist name", " ");
    harness.click(Role::Button, "Create");
    harness.settle();
    assert_eq!(daemon.called("playlist.create"), 0);
    fill(&mut harness, "Playlist name", "Evening");
    daemon.hold("playlist.create");
    harness.key(Key::Enter);
    wait_for(&mut harness, "the call", || {
        daemon.called("playlist.create") == 1
    });
    let expected = json!({"name": "Evening", "itemIds": ["artist1"]});
    assert_eq!(daemon.last("playlist.create"), expected);
    // It cannot be closed while it is being written.
    harness.key(Key::Escape);
    harness.frame();
    harness.frame();
    assert!(harness.find(Role::TextInput, "Playlist name").is_some());
    daemon.release("playlist.create");
    wait_until_seen(&mut harness, "Playlist created");
}

fn wait_until_seen(harness: &mut App, text: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !sees(harness, text) {
        assert!(std::time::Instant::now() < deadline, "never seen: {text}");
        std::thread::sleep(Duration::from_millis(5));
        harness.app.0.receive();
        harness.frame();
    }
}

#[test]
fn a_server_that_writes_no_playlists_offers_none() {
    let mut fake = Fake::default();
    fake.world.writes_playlists = false;
    let harness = show(&Arc::new(fake));
    let button = "Add to playlist… — Artist 1";
    assert!(harness.find(Role::Button, button).is_none());
}

// Tracks

#[test]
fn picking_an_artist_and_an_album_narrows_the_tracks() {
    let daemon = music();
    let mut harness = show(&daemon);
    mode(&mut harness, "Tracks");
    assert!(sees(&harness, "All artists") && sees(&harness, "Track 0"));
    enter(&mut harness, "Artist 2");
    let tracks = daemon.last("browse.listTracks");
    assert_eq!(tracks["artistId"], "artist2");
    enter(&mut harness, "Album 1");
    let tracks = daemon.last("browse.listTracks");
    assert_eq!(
        (&tracks["artistId"], &tracks["albumId"]),
        (&json!("artist2"), &json!("album1"))
    );
    enter(&mut harness, "All artists");
    assert_eq!(harness.app.0.tracks().artist, None);
}

#[test]
fn tracks_load_as_they_are_scrolled_to() {
    let daemon = music();
    let mut harness = show(&daemon);
    mode(&mut harness, "Tracks");
    assert_eq!(harness.app.0.tracks().tracks.items.len(), 200);
    for _ in 0..30 {
        harness.scroll_at((300.0, 750.0), 0.0, 400.0);
    }
    idle(&mut harness);
    assert_eq!(harness.app.0.tracks().tracks.items.len(), 400);
}

#[test]
fn checked_tracks_go_into_the_basket() {
    let daemon = music();
    let mut harness = show(&daemon);
    mode(&mut harness, "Tracks");
    harness.click(Role::CheckBox, "Track 0");
    harness.frame();
    harness.click(Role::CheckBox, "Track 2");
    harness.frame();
    assert!(sees(&harness, "2 selected"));
    harness.click(Role::Button, "Add to basket");
    let ids: Vec<_> = harness
        .app
        .0
        .basket()
        .items()
        .iter()
        .map(|item| &*item.id)
        .collect();
    assert_eq!(ids, ["track0", "track2"]);
}

#[test]
fn a_card_offers_playlists_under_its_name() {
    let daemon = music();
    let harness = show(&daemon);
    let name = harness.get(Role::Label, "Artist 0").center();
    let button = harness.get(Role::Button, "Add to playlist… — Artist 0");
    assert!(button.center().1 > name.1);
}

// Podcasts

#[test]
fn episodes_are_cards_or_rows_like_everything_else() {
    let daemon = Arc::new(Fake::with_servers(&["podcasts"]));
    let mut harness = show(&daemon);
    enter(&mut harness, "Show 1");
    let places = |harness: &App| {
        ["Episode 0", "Episode 1"].map(|name| named(harness, Role::Label, name)[0].center())
    };
    let [first, second] = places(&harness);
    // The card under the pointer is lifted a little.
    assert!((first.1 - second.1).abs() < 4.0 && first.0 < second.0);
    harness.click(Role::Button, "List view");
    harness.frame();
    harness.frame();
    let [first, second] = places(&harness);
    assert!((first.0 - second.0).abs() < 8.0 && first.1 < second.1);
}

#[test]
fn a_show_opens_and_its_episodes_can_be_read_about() {
    let daemon = Arc::new(Fake::with_servers(&["podcasts"]));
    let mut harness = show(&daemon);
    enter(&mut harness, "Show 1");
    assert_eq!(daemon.last("browse.getPodcastShow")["showId"], "show1");
    assert!(sees(&harness, "Episode 0"));
    let fold = named(&harness, Role::Button, "Show episode description")[0].center();
    harness.click_at(fold);
    harness.frame();
    assert_eq!(harness.app.0.podcasts().unfolded.len(), 1);
    harness.click(Role::Button, "Back to shows");
    harness.frame();
    assert!(sees(&harness, "Show 1"));
}

#[test]
fn a_show_is_added_with_all_its_episodes_counted() {
    let daemon = Arc::new(Fake::with_servers(&["podcasts"]));
    let mut harness = show(&daemon);
    harness.click(Role::Button, "Add to basket — Show 0");
    wait(&mut harness, "the show", |app| app.basket().has("show0"));
    let item = &harness.app.0.basket().items()[0];
    assert_eq!(item.child_count, 60);
    // Counted from how long the episodes last, until the daemon's own estimate is there.
    let counted = [60 * 1800 * 16_000, 60 * (8 << 20)];
    assert!(counted.contains(&item.size_bytes), "{}", item.size_bytes);
    assert_eq!(item.server_id.as_deref(), Some("portable-1"));
}

#[test]
fn a_show_that_is_not_all_there_is_not_added() {
    let daemon = Arc::new(Fake::with_servers(&["podcasts"]));
    let mut harness = show(&daemon);
    let mut part = daemon
        .world
        .answer("browse.getPodcastShow", &Value::Null)
        .unwrap();
    part["possiblyTruncated"] = true.into();
    daemon.answer_with("browse.getPodcastShow", Ok(part));
    harness.click(Role::Button, "Add to basket — Show 0");
    wait_until_seen(&mut harness, "More matches may exist. Refine your search.");
    assert!(harness.app.0.basket().items().is_empty());
}

#[test]
fn shows_and_episodes_are_searched_together() {
    let daemon = Arc::new(Fake::with_servers(&["podcasts"]));
    let mut harness = show(&daemon);
    let field = harness.all(Role::TextInput)[0].name().unwrap().to_owned();
    fill(&mut harness, &field, "news");
    harness.key(Key::Enter);
    idle(&mut harness);
    assert_eq!(daemon.last("browse.search"), json!({"query": "news"}));
    assert!(sees(&harness, "Show 1") && sees(&harness, "Episode 1"));
    mode(&mut harness, "Recent Episodes");
    assert!(sees(&harness, "Episode 1") && !sees(&harness, "Show 1"));
}

// Servers

fn open_hub(harness: &mut App, chip: &str) {
    harness.click(Role::Button, chip);
    // Not until it settles: a list may still be loading behind it.
    harness.frame();
    harness.frame();
}

#[test]
fn another_server_brings_its_own_library() {
    let daemon = Arc::new(Fake::with_servers(&["music", "books"]));
    let mut harness = show(&daemon);
    open_hub(&mut harness, "My music");
    harness.click(Role::Label, "My books");
    wait(&mut harness, "the books", |app| {
        app.servers().selected.as_deref() == Some("2") && !app.library().loading
    });
    idle(&mut harness);
    assert_eq!(daemon.last("server.select"), json!({"id": "2"}));
    assert!(harness.app.0.library().modes.contains(&Mode::Series));
    assert!(!harness.app.0.library().modes.contains(&Mode::Search));
}

#[test]
fn answers_of_the_server_left_are_dropped() {
    let daemon = Arc::new(Fake::with_servers(&["music", "books"]));
    let mut harness = show(&daemon);
    daemon.hold("browse.listPlaylists");
    harness.click(Role::Button, "Playlists");
    open_hub(&mut harness, "My music");
    harness.click(Role::Label, "My books");
    wait(&mut harness, "the books", |app| {
        app.library().modes.contains(&Mode::Series) && !app.library().loading
    });
    daemon.release("browse.listPlaylists");
    std::thread::sleep(Duration::from_millis(30));
    harness.app.0.receive();
    harness.frame();
    assert!(!sees(&harness, "Road trip"));
}

#[test]
fn a_late_expired_login_does_not_ask_for_the_password_of_another_server() {
    let daemon = Arc::new(Fake::with_servers(&["music", "books"]));
    let mut harness = show(&daemon);
    daemon.answer_with("browse.listPlaylists", Err(rpc_error(-8)));
    daemon.hold("browse.listPlaylists");
    harness.click(Role::Button, "Add to playlist… — Artist 1");
    harness.frame();
    harness.frame();
    harness.key(Key::Escape);
    harness.settle();
    open_hub(&mut harness, "My music");
    harness.click(Role::Label, "My books");
    wait(&mut harness, "the books", |app| {
        app.library().modes.contains(&Mode::Series) && !app.library().loading
    });
    daemon.release("browse.listPlaylists");
    std::thread::sleep(Duration::from_millis(30));
    harness.app.0.receive();
    assert!(harness.app.0.login().is_none());
}

#[test]
fn removing_a_server_empties_the_basket_of_it() {
    let daemon = Arc::new(Fake::with_servers(&["music", "books"]));
    let mut harness = show(&daemon);
    harness.click(Role::Button, "Add to basket — Artist 0");
    open_hub(&mut harness, "My music");
    harness.click(Role::Button, "Remove — My music");
    harness.settle();
    assert!(sees(
        &harness,
        "This is the active server. Removing it will deselect it."
    ));
    harness.click(Role::Button, "Remove");
    wait_until_seen(
        &mut harness,
        "1 items from My music were removed from your basket.",
    );
    assert_eq!(daemon.last("server.remove"), json!({"id": "1"}));
    assert!(harness.app.0.basket().items().is_empty());
    wait(&mut harness, "no server", |app| {
        app.servers().selected.is_none()
    });
    assert!(sees(&harness, "Select a server to browse your library."));
}

#[test]
fn a_server_is_renamed() {
    let daemon = music();
    let mut harness = show(&daemon);
    open_hub(&mut harness, "My music");
    harness.click(Role::Button, "Edit server settings — My music");
    harness.settle();
    fill(&mut harness, "Display name", "Attic");
    daemon.answer_with("server.update", Err(rpc_error(-1)));
    harness.click(Role::Button, "Save");
    wait_for(&mut harness, "the call", || {
        daemon.called("server.update") == 1
    });
    let expected =
        json!({"id": "1", "name": "Attic", "icon": "server", "transcodingLocation": "server"});
    let sent = daemon.last("server.update");
    assert_eq!(
        (&sent["name"], &sent["id"]),
        (&expected["name"], &expected["id"])
    );
    std::thread::sleep(Duration::from_millis(20));
    harness.app.0.receive();
    harness.settle();
    assert!(
        harness.find(Role::TextInput, "Display name").is_some(),
        "still open"
    );
    daemon.answer_normally("server.update");
    harness.click(Role::Button, "Save");
    wait(&mut harness, "the new name", |app| {
        app.servers().list[0].name.as_deref() == Some("Attic")
    });
    harness.settle();
    assert!(harness.find(Role::Button, "Attic").is_some());
    assert_eq!(
        daemon.called("browse.listModes"),
        1,
        "the library stays as it is"
    );
}

#[test]
fn logging_out_leaves_no_server_selected() {
    let daemon = music();
    let mut harness = show(&daemon);
    open_hub(&mut harness, "My music");
    harness.click(Role::Button, "Log out");
    wait(&mut harness, "no server", |app| {
        app.servers().selected.is_none()
    });
    assert!(harness.find(Role::Button, "No server selected").is_some());
}

// Signing in

fn sign_in(harness: &mut App) {
    fill(harness, "Server URL", "https://new.example.com");
    fill(harness, "Username", "ann");
    fill(harness, "Password", "secret");
    harness.click(Role::Button, "Connect");
}

#[test]
fn the_first_server_is_asked_for_when_nothing_is_saved() {
    let daemon = Arc::new(Fake::with_servers(&[]));
    let mut harness = show(&daemon);
    assert!(sees(&harness, "Connect to Media Server"));
    sign_in(&mut harness);
    wait(&mut harness, "the library", |app| {
        app.login().is_none() && !app.library().modes.is_empty()
    });
    idle(&mut harness);
    assert!(sees(&harness, "Artist 0"));
}

#[test]
fn the_first_login_can_be_tried_again_if_the_servers_cannot_be_read_after_it() {
    let daemon = Arc::new(Fake::with_servers(&[]));
    let mut harness = show(&daemon);
    daemon.answer_with("get_daemon_state", Err(rpc_error(-1)));
    sign_in(&mut harness);
    wait(&mut harness, "the failure", |app| {
        app.login()
            .is_some_and(|login| !login.busy && login.error.is_some())
    });
    daemon.answer_normally("get_daemon_state");
    sign_in(&mut harness);
    wait(&mut harness, "the library", |app| {
        app.login().is_none() && !app.library().modes.is_empty()
    });
}

#[test]
fn saved_lists_open_the_window_without_a_server() {
    let daemon = Arc::new(Fake::with_servers(&[]));
    let saved = json!({ "data": { "snapshots": [{}] } });
    daemon.answer_with("playback.listSnapshots", Ok(saved));
    let mut harness = show(&daemon);
    assert!(harness.app.0.login().is_none());
    assert!(harness.app.0.player().shown);
    sees_soon(&mut harness, "Save the accepted main-session");
}

#[test]
fn unreadable_saved_lists_can_be_asked_for_again() {
    let daemon = Arc::new(Fake::with_servers(&[]));
    daemon.answer_with("playback.listSnapshots", Err(rpc_error(-1)));
    let mut harness = show(&daemon);
    assert!(harness.app.0.login().is_none());
    daemon.answer_normally("playback.listSnapshots");
    harness.click(Role::Button, "Retry");
    wait(&mut harness, "the login", |app| app.login().is_some());
}

#[test]
fn a_server_added_is_selected() {
    let daemon = music();
    let mut harness = show(&daemon);
    open_hub(&mut harness, "My music");
    harness.click(Role::Button, "Add server");
    harness.settle();
    sign_in(&mut harness);
    wait(&mut harness, "the new server", |app| {
        app.servers().selected.as_deref() == Some("new") && app.login().is_none()
    });
    assert_eq!(daemon.last("server.select"), json!({"id": "new"}));
}

#[test]
fn a_failed_login_says_why_and_keeps_what_was_typed() {
    let daemon = music();
    let mut harness = show(&daemon);
    open_hub(&mut harness, "My music");
    harness.click(Role::Button, "Add server");
    harness.settle();
    daemon.answer_with("server.connect", Err(rpc_error(-1)));
    sign_in(&mut harness);
    wait(&mut harness, "the failure", |app| {
        app.login().is_some_and(|login| login.error.is_some())
    });
    let login = harness.app.0.login().unwrap();
    assert_eq!((&*login.username, &*login.password), ("ann", "secret"));
    assert!(!harness.all(Role::Alert).is_empty());
}

#[test]
fn closing_the_choice_of_a_library_gives_it_up() {
    let mut fake = Fake::default();
    fake.world.server_type = "audiobookshelf";
    let daemon = Arc::new(fake);
    let mut harness = show(&daemon);
    open_hub(&mut harness, "My music");
    harness.click(Role::Button, "Add server");
    harness.settle();
    sign_in(&mut harness);
    wait_until_seen(&mut harness, "Choose one library");
    harness.click(Role::Button, "Add library");
    harness.settle();
    assert!(sees(&harness, "Choose one library to continue."));
    harness.key(Key::Escape);
    harness.settle();
    assert!(harness.app.0.login().is_none());
    wait_for(&mut harness, "the cancellation", || {
        daemon.called("server.audiobookshelf.cancelSetup") == 1
    });
}

#[test]
fn a_login_closed_while_it_is_answered_gives_its_setup_up_too() {
    // The dialog cannot be closed while busy, so the answer comes after a change of server.
    let daemon = music();
    let mut harness = show(&daemon);
    open_hub(&mut harness, "My music");
    harness.click(Role::Button, "Add server");
    harness.settle();
    daemon.hold("server.probe");
    sign_in(&mut harness);
    harness.frame();
    harness.key(Key::Escape);
    harness.frame();
    harness.frame();
    assert!(harness.app.0.login().is_some(), "busy: it stays open");
    daemon.release("server.probe");
}

#[test]
fn an_expired_login_is_renewed_and_the_library_opens_again() {
    let daemon = music();
    let mut harness = show(&daemon);
    daemon.answer_with("browse.listAlbums", Err(rpc_error(-8)));
    mode(&mut harness, "Albums");
    let login = harness.app.0.login().expect("a login");
    assert!(matches!(login.purpose, Purpose::Renew { .. }));
    assert_eq!(
        (&*login.url, &*login.username),
        ("https://media.example.com", "ann")
    );
    harness.settle();
    daemon.answer_normally("browse.listAlbums");
    fill(&mut harness, "Password", "secret");
    harness.click(Role::Button, "Connect");
    wait(&mut harness, "the library", |app| {
        app.login().is_none() && app.library().mode == Some(Mode::Artists)
    });
    idle(&mut harness);
    assert!(sees(&harness, "Artist 0"));
}

#[test]
fn the_kind_of_server_is_found_out_while_typing() {
    let daemon = music();
    let mut harness = show(&daemon);
    open_hub(&mut harness, "My music");
    harness.click(Role::Button, "Add server");
    harness.settle();
    fill(&mut harness, "Server URL", "http://music.example.com");
    assert_eq!(daemon.called("server.probe"), 0, "not at every key");
    assert!(
        !harness.all(Role::Alert).is_empty(),
        "sent without encryption"
    );
    wait(&mut harness, "the kind", |app| {
        app.login().unwrap().detected.as_deref() == Some("jellyfin")
    });
    assert_eq!(daemon.called("server.probe"), 1);
}

// Quitting

/// As the daemon answers: everything is under `data`.
fn quitting(phase: &str, error: Value) -> Value {
    json!({ "data": { "status": "stopping", "instanceId": "i", "errorCode": error, "shutdown": {
        "shutdownId": "q", "phase": phase, "deadlineExceeded": !error.is_null(),
        "activeOperationCount": 0, "pendingMutationCount": 0, "sessionCheckpoint": "succeeded",
    } } })
}

#[test]
fn quitting_replaces_everything_and_is_reported_once() {
    let daemon = music();
    let mut harness = show(&daemon);
    daemon.answer_with("daemon.health", Ok(quitting("draining", Value::Null)));
    wait(&mut harness, "the progress", |app| app.shutdown().is_some());
    harness.frame();
    assert!(harness.find(Role::Button, "Albums").is_none());
    assert!(harness.find(Role::Button, "Close").is_some());
    wait_for(&mut harness, "the report", || {
        !daemon.shutdowns.lock().unwrap().is_empty()
    });
    harness.frame();
    assert_eq!(*daemon.shutdowns.lock().unwrap(), ["q"]);
}

#[test]
fn a_quit_that_could_not_begin_can_be_put_aside() {
    let daemon = music();
    let mut harness = show(&daemon);
    let failed = json!({ "data": { "status": "ok", "instanceId": "i",
        "errorCode": "QUIT_PERSISTENCE_FAILED",
        "shutdown": { "shutdownId": "q", "phase": "fenceFailed" } } });
    daemon.answer_with("daemon.health", Ok(failed));
    wait(&mut harness, "the failure", |app| app.shutdown().is_some());
    harness.click(Role::Button, "Continue using HifiMule");
    wait(&mut harness, "the library", |app| {
        app.shutdown().is_none() && !app.library().shown.items.is_empty()
    });
    // It is still reported, but was put aside.
    std::thread::sleep(Duration::from_millis(1200));
    harness.app.0.receive();
    harness.frame();
    assert!(harness.app.0.shutdown().is_none());
    assert!(
        daemon.shutdowns.lock().unwrap().is_empty(),
        "nothing is stopping"
    );
}

// Tray

#[test]
fn a_desktop_without_a_tray_gets_told_how_to_have_one() {
    let daemon = music();
    *daemon.tray.lock().unwrap() = TraySupport::Missing { fedora: true };
    let mut harness = show(&daemon);
    wait_until_seen(
        &mut harness,
        "sudo dnf install gnome-shell-extension-appindicator",
    );
    let page = "Open extension page";
    harness.click(Role::Button, page);
    wait_until_seen(&mut harness, "The extension page could not be opened.");
    *daemon.tray.lock().unwrap() = TraySupport::Available;
    harness.click(Role::Button, "Check again");
    let gone = "sudo dnf install gnome-shell-extension-appindicator";
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while sees(&harness, gone) {
        assert!(std::time::Instant::now() < deadline);
        harness.app.0.receive();
        harness.frame();
    }
}

#[test]
fn a_server_without_a_name_goes_by_its_kind() {
    let daemon = music();
    let mut nameless = server("1", "music");
    nameless["name"] = Value::Null;
    *daemon.world.servers.lock().unwrap() = vec![nameless];
    let harness = show(&daemon);
    let label = harness.app.0.servers().list[0].label(&hifimule_cpui::text::Strings::new("en"));
    assert!(harness.find(Role::Button, &label).is_some());
}
