use super::super::apple_library::tests::{database, put, written};
use super::super::apple_sync::{MUSIC, file_name};
use super::*;
use crate::device::{DeviceMode, SyncedItem};
use rpodlib::Track;

const ITUNES: &str = "iPod_Control/iTunes";

pub(crate) fn item(id: &str, role: MediaRole) -> SyncedItem {
    SyncedItem {
        jellyfin_id: id.into(),
        name: format!("Name {id}"),
        artist: Some("Artist".into()),
        album: Some("Album".into()),
        server_id: Some("server".into()),
        media_role: role,
        local_path: format!("{MUSIC}/{}", file_name(1, &id, "mp3")),
        ..serde_json::from_str(
            r#"{"providerItemId":"","name":"","localPath":"","sizeBytes":0,"syncedAt":""}"#,
        )
        .unwrap()
    }
}

/// An iPod with three tracks of iTunes and then these, each played as often as said in the library.
pub(crate) fn ipod(items: &[(SyncedItem, u32)]) -> (tempfile::TempDir, DeviceManifest) {
    let root = tempfile::tempdir().unwrap();
    let mut db = database();
    for (number, (item, plays)) in (10..).zip(items) {
        let mut track = Track::new();
        track.id = number;
        track.dbid = number.into();
        track.ipod_path = Some(rpodlib::filename_fs_to_ipod(&format!(
            "/{}",
            item.local_path
        )));
        track.duration_ms = 200_000;
        track.play_count = *plays;
        db.playlists[0].track_ids.push(track.id);
        db.tracks.push(track);
    }
    put(root.path(), &format!("{ITUNES}/iTunesDB"), &written(&db));
    let manifest = DeviceManifest {
        device_id: "ipod".into(),
        mode: DeviceMode::Apple,
        synced_items: items.iter().map(|(item, _)| item.clone()).collect(),
        ..Default::default()
    };
    (root, manifest)
}

/// What the iPod writes: plays and their time, for each track in the order of the library.
pub(crate) fn play_counts(plays: &[(u32, i64)]) -> Vec<u8> {
    let number = |number: u32| number.to_le_bytes();
    let mut bytes = b"mhdp".to_vec();
    bytes.extend([0x60, 0x10, plays.len() as u32].map(number).concat());
    bytes.resize(0x60, 0);
    for (count, time) in plays {
        let time = if *time == 0 { 0 } else { time + 2_082_844_800 };
        bytes.extend([*count, time as u32, 0, 0].map(number).concat());
    }
    bytes
}

fn totals(plays: &Plays) -> Vec<(&str, u32, u32)> {
    let heard = plays.heard.iter();
    heard
        .map(|heard| (heard.item_id.as_str(), heard.total, heard.counted))
        .collect()
}

#[test]
fn plays_of_songs_of_hifimule_are_added_up() {
    let (root, manifest) = ipod(&[
        (item("song", MediaRole::Music), 2),
        (item("episode", MediaRole::Podcast), 1),
        (item("book", MediaRole::Audiobook), 1),
        (item("other", MediaRole::Music), 0),
    ]);
    let root = root.path();
    let time = 1_798_000_000;
    let counts = [
        (9, time),
        (0, 0),
        (0, 0),
        (3, time),
        (1, time),
        (0, 0),
        (0, 0),
    ];
    put(
        root,
        &format!("{ITUNES}/Play Counts"),
        &play_counts(&counts),
    );
    let before = std::fs::read_dir(root.join(ITUNES)).unwrap().count();
    let plays = read(root, &manifest).unwrap();
    assert_eq!(totals(&plays), [("song", 5, 0), ("other", 0, 0)]);
    let zone = i64::from(rpodlib::tzinfo::timezone_for_mountpoint(root));
    assert_eq!(plays.heard[0].last_played, time - zone);
    assert_eq!(plays.heard[0].seconds, 200);
    assert!(plays.problem.is_none());
    assert_eq!(
        std::fs::read_dir(root.join(ITUNES)).unwrap().count(),
        before
    );
}

#[test]
fn the_files_of_plays_have_their_order_and_a_damaged_one_is_reported() {
    let (root, manifest) = ipod(&[(item("song", MediaRole::Music), 2)]);
    let root = root.path();
    let plist = |plays: u32| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>tracks</key><array><dict><key>persistentID</key><integer>10</integer><key>playCount</key><integer>{plays}</integer></dict></array></dict></plist>"#
        )
    };
    put(
        root,
        &format!("{ITUNES}/PlayCounts.plist"),
        plist(1).as_bytes(),
    );
    assert_eq!(totals(&read(root, &manifest).unwrap()), [("song", 3, 0)]);

    let mut stats = [4u32, 0].map(u32::to_le_bytes).concat();
    for plays in [0u32, 0, 0, 10] {
        stats.extend([32, 0, plays, 0, 0, 0, 0, 0].map(u32::to_le_bytes).concat());
    }
    put(root, &format!("{ITUNES}/iTunesStats"), &stats);
    assert_eq!(totals(&read(root, &manifest).unwrap()), [("song", 12, 0)]);

    let counts = play_counts(&[(0, 0), (0, 0), (0, 0), (20, 0)]);
    put(root, &format!("{ITUNES}/Play Counts"), &counts);
    assert_eq!(totals(&read(root, &manifest).unwrap()), [("song", 22, 0)]);

    put(
        root,
        &format!("{ITUNES}/Play Counts"),
        &counts[..counts.len() - 1],
    );
    let plays = read(root, &manifest).unwrap();
    assert_eq!(totals(&plays), [("song", 2, 0)]);
    assert!(plays.problem.is_some());
}

#[test]
fn what_was_counted_is_remembered_on_the_ipod() {
    let (root, manifest) = ipod(&[(item("song", MediaRole::Music), 5)]);
    let root = root.path();
    remember(root, &BTreeMap::from([(10, 4)])).unwrap();
    assert_eq!(totals(&read(root, &manifest).unwrap()), [("song", 5, 4)]);
    put(root, &format!("{ITUNES}/{COUNTED}"), b"{damaged");
    assert_eq!(totals(&read(root, &manifest).unwrap()), [("song", 5, 0)]);
}

#[test]
fn a_write_that_was_cut_off_is_undone_before_plays_are_counted() {
    let (root, manifest) = ipod(&[(item("song", MediaRole::Music), 5)]);
    let itunes = root.path().join(ITUNES);
    snapshot::save(&itunes).unwrap();
    std::fs::write(itunes.join("iTunesDB"), b"cut off").unwrap();
    let plays = read(root.path(), &manifest).unwrap();
    assert_eq!(totals(&plays), [("song", 5, 0)]);
    assert!(!snapshot::exists(&itunes));
}
