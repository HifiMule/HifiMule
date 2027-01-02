use super::*;
use crate::api::JellyfinClient;
use crate::device::MediaRole;
use crate::device::apple_plays::tests::{ipod, item, play_counts};
use crate::providers::jellyfin::JellyfinProvider;
use mockito::{Matcher, Mock, Server, ServerGuard};

const NOW: i64 = 1_798_900_000;
const COUNTS: &str = "iPod_Control/iTunes/Play Counts";

/// With one server, and the id it has in manifests.
fn database() -> (Database, String) {
    let db = Database::memory().unwrap();
    db.upsert_server(
        "http://music.test",
        "jellyfin",
        "me",
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let id = db.list_servers().unwrap()[0].server_id.clone().unwrap();
    (db, id)
}

fn song(id: &str, server: &str) -> crate::device::SyncedItem {
    let mut song = item(id, MediaRole::Music);
    song.server_id = Some(server.into());
    song
}

fn played(root: &Path, count: u32, time: i64) {
    let zone = i64::from(rpodlib::tzinfo::timezone_for_mountpoint(root));
    let counts = play_counts(&[(0, 0), (0, 0), (0, 0), (count, time + zone)]);
    std::fs::write(root.join(COUNTS), counts).unwrap();
}

fn times(db: &Database) -> Vec<i64> {
    let waiting = db.waiting_ipod_plays("ipod").unwrap();
    waiting.iter().map(|play| play.played_at).collect()
}

fn new(db: &Database, root: &Path, manifest: &DeviceManifest) -> usize {
    collect(db, root, manifest, NOW).unwrap().0
}

#[test]
fn each_play_is_taken_over_once() {
    let (db, server) = database();
    let (root, manifest) = ipod(&[(song("song", &server), 0)]);
    let root = root.path();
    assert_eq!(new(&db, root, &manifest), 0);
    played(root, 3, NOW - 1000);
    assert_eq!(new(&db, root, &manifest), 3);
    assert_eq!(times(&db), [NOW - 1400, NOW - 1200, NOW - 1000]);
    // Connected again without a sync, and then with two more plays.
    assert_eq!(new(&db, root, &manifest), 0);
    played(root, 5, NOW - 10);
    assert_eq!(new(&db, root, &manifest), 2);
    assert_eq!(times(&db)[3..], [NOW - 210, NOW - 10]);
}

#[test]
fn a_sync_that_adds_plays_to_the_library_changes_nothing() {
    let (db, server) = database();
    let (root, manifest) = ipod(&[(song("song", &server), 2)]);
    let (synced, _) = ipod(&[(song("song", &server), 5)]);
    played(root.path(), 3, NOW);
    assert_eq!(new(&db, root.path(), &manifest), 5);
    assert_eq!(new(&db, synced.path(), &manifest), 0);
    played(synced.path(), 1, NOW);
    assert_eq!(new(&db, synced.path(), &manifest), 1);
}

#[test]
fn another_computer_and_a_lost_record_do_not_repeat_plays() {
    let (db, server) = database();
    let (root, manifest) = ipod(&[(song("song", &server), 4)]);
    let root = root.path();
    assert_eq!(new(&db, root, &manifest), 4);
    let (other, _) = database();
    assert_eq!(new(&other, root, &manifest), 0);
    std::fs::remove_file(root.join("iPod_Control/iTunes/hifimule-plays")).unwrap();
    assert_eq!(new(&db, root, &manifest), 0);
}

#[test]
fn plays_for_an_unknown_server_are_left_to_the_computer_that_knows_it() {
    let (db, server) = database();
    let (root, manifest) = ipod(&[(song("song", &server), 4)]);
    let stranger = Database::memory().unwrap();
    assert_eq!(new(&stranger, root.path(), &manifest), 0);
    assert_eq!(new(&db, root.path(), &manifest), 4);
}

#[test]
fn damaged_counts_are_told_and_neither_lose_nor_repeat_plays() {
    let (db, server) = database();
    let (root, manifest) = ipod(&[(song("song", &server), 1)]);
    let root = root.path();
    played(root, 2, NOW);
    assert_eq!(new(&db, root, &manifest), 3);
    let good = std::fs::read(root.join(COUNTS)).unwrap();
    std::fs::write(root.join(COUNTS), &good[..good.len() - 1]).unwrap();
    let (count, problems) = collect(&db, root, &manifest, NOW).unwrap();
    assert_eq!((count, problems.len()), (0, 1));
    std::fs::write(root.join(COUNTS), good).unwrap();
    assert_eq!(new(&db, root, &manifest), 0);

    played(root, 2_000_000, NOW);
    let (count, problems) = collect(&db, root, &manifest, NOW).unwrap();
    assert_eq!((count, problems.len()), (0, 1));
}

#[test]
fn an_older_library_starts_anew_and_a_wrong_clock_is_not_believed() {
    let (db, server) = database();
    let (root, manifest) = ipod(&[(song("song", &server), 6)]);
    assert_eq!(new(&db, root.path(), &manifest), 6);
    let (older, _) = ipod(&[(song("song", &server), 1)]);
    assert_eq!(new(&db, older.path(), &manifest), 0);
    for (count, time) in [(1, NOW + 5000), (2, 1000)] {
        played(older.path(), count, time);
        assert_eq!(new(&db, older.path(), &manifest), 1);
        assert_eq!(times(&db).last(), Some(&NOW));
    }
}

/// A server that answers about its songs and accepts plays as said.
struct Jellyfin {
    server: ServerGuard,
}

impl Jellyfin {
    async fn new() -> Self {
        Jellyfin {
            server: Server::new_async().await,
        }
    }

    async fn knows(&mut self, id: &str, status: usize) -> Mock {
        let path = Matcher::Regex(format!("^/Items/{id}\\?"));
        let answer = format!(
            r#"{{"Id":"{id}","Name":"Song","Type":"Audio","UserData":{{"PlayCount":1,"IsFavorite":false,"LastPlayedDate":"2026-12-31T00:00:00.0000000Z"}}}}"#
        );
        let mock = self.server.mock("GET", path).with_status(status);
        mock.with_body(answer).create_async().await
    }

    async fn accepts(&mut self, id: &str, date: Matcher, status: usize, times: usize) -> Mock {
        let mock = self
            .server
            .mock("POST", format!("/UserPlayedItems/{id}").as_str());
        mock.match_query(date)
            .with_status(status)
            .expect(times)
            .create_async()
            .await
    }

    async fn send(&self, db: &Database) -> ScrobblerResult {
        let provider = JellyfinProvider::new(
            JellyfinClient::new(),
            self.server.url(),
            "token-1234567890",
            "me",
        );
        let mut result = ScrobblerResult::default();
        let plays = db.waiting_ipod_plays("ipod").unwrap();
        send(db, "ipod", &provider, plays, &|| false, &mut result)
            .await
            .unwrap();
        result
    }
}

fn date(date: &str) -> Matcher {
    Matcher::UrlEncoded("datePlayed".into(), date.into())
}

fn waiting(db: &Database, plays: &[(&str, i64)]) {
    let plays: Vec<_> = plays
        .iter()
        .map(|(id, played_at)| WaitingPlay {
            id: 0,
            server_id: "server".into(),
            item_id: (*id).into(),
            title: format!("Name {id}"),
            artist: "Artist".into(),
            album: "Album".into(),
            played_at: *played_at,
            attempts: 0,
        })
        .collect();
    db.add_ipod_plays("ipod", &BTreeMap::new(), &plays).unwrap();
}

#[tokio::test]
async fn plays_are_sent_with_their_date_but_never_set_the_last_play_back() {
    let (db, _) = database();
    let mut server = Jellyfin::new().await;
    // 2026-12-30 and 2027-01-01, each at midnight.
    waiting(&db, &[("song", 1_798_588_800), ("song", 1_798_761_600)]);
    server.knows("song", 200).await;
    let old = server
        .accepts("song", date("2026-12-31T00:00:00Z"), 204, 1)
        .await;
    let recent = server
        .accepts("song", date("2027-01-01T00:00:00Z"), 204, 1)
        .await;
    let result = server.send(&db).await;
    assert_eq!((result.submitted, result.failed), (2, 0), "{result:?}");
    old.assert_async().await;
    recent.assert_async().await;
    assert!(times(&db).is_empty());
    assert_eq!(db.get_scrobble_count("ipod").unwrap(), 2);
}

#[tokio::test]
async fn songs_that_fail_wait_and_hold_up_no_others() {
    let (db, _) = database();
    let mut server = Jellyfin::new().await;
    waiting(
        &db,
        &[
            ("gone", 1),
            ("refused", 2),
            ("refused", 3),
            ("refused", 4),
            ("song", 5),
        ],
    );
    server.knows("gone", 404).await;
    server.knows("refused", 200).await;
    server.knows("song", 200).await;
    let refused = server.accepts("refused", Matcher::Any, 500, 1).await;
    server.accepts("song", Matcher::Any, 204, 1).await;
    let result = server.send(&db).await;
    assert_eq!(
        (result.unmatched, result.failed, result.submitted),
        (1, 1, 1),
        "{result:?}"
    );
    refused.assert_async().await;
    // What was tried comes last next time.
    assert_eq!(times(&db), [3, 4, 1, 2]);
}

#[tokio::test]
async fn a_song_is_given_up_only_after_many_connections_without_it() {
    let (db, _) = database();
    let mut server = Jellyfin::new().await;
    waiting(&db, &[("gone", 1)]);
    server.knows("gone", 404).await;
    for _ in 1..MOST_ATTEMPTS {
        server.send(&db).await;
    }
    assert_eq!(times(&db), [1]);
    server.send(&db).await;
    assert!(times(&db).is_empty());
}

#[tokio::test]
async fn nothing_is_sent_while_the_daemon_stops() {
    let (db, _) = database();
    waiting(&db, &[("song", 1)]);
    let gone = JellyfinProvider::new(
        JellyfinClient::new(),
        "http://127.0.0.1:1",
        "token-1234567890",
        "me",
    );
    let mut result = ScrobblerResult::default();
    let plays = db.waiting_ipod_plays("ipod").unwrap();
    send(&db, "ipod", &gone, plays, &|| true, &mut result)
        .await
        .unwrap();
    assert_eq!((result.failed, times(&db).len()), (0, 1));
}

#[tokio::test]
async fn a_server_that_is_away_gets_the_plays_later() {
    let (db, _) = database();
    waiting(&db, &[("song", 1), ("song", 2)]);
    let gone = JellyfinProvider::new(
        JellyfinClient::new(),
        "http://127.0.0.1:1",
        "token-1234567890",
        "me",
    );
    let mut result = ScrobblerResult::default();
    let plays = db.waiting_ipod_plays("ipod").unwrap();
    send(&db, "ipod", &gone, plays, &|| false, &mut result)
        .await
        .unwrap();
    assert_eq!((result.submitted, result.failed), (0, 1));
    assert_eq!(times(&db).len(), 2);
}

#[tokio::test]
async fn a_play_whose_fate_is_unknown_is_not_repeated() {
    let (db, _) = database();
    let mut server = Jellyfin::new().await;
    waiting(&db, &[("song", 1), ("song", 2)]);
    server.knows("song", 200).await;
    let sent = server.accepts("song", Matcher::Any, 504, 1).await;
    let result = server.send(&db).await;
    assert_eq!((result.submitted, result.failed), (0, 1));
    sent.assert_async().await;
    assert_eq!(times(&db), [2]);
}

#[tokio::test]
async fn two_connections_at_once_send_a_play_once() {
    let (db, _) = database();
    let mut server = Jellyfin::new().await;
    waiting(&db, &[("song", 1), ("song", 2), ("song", 3)]);
    server.knows("song", 200).await;
    let sent = server.accepts("song", Matcher::Any, 204, 3).await;
    let (one, two) = tokio::join!(server.send(&db), server.send(&db));
    assert_eq!(one.submitted + two.submitted, 3);
    sent.assert_async().await;
}
