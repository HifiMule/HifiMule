use super::super::apple_library::tests::{database, put, written};
use super::*;
use crate::device::{ChapterMember, PlaylistManifestEntry};
use crate::transcoding::local::tests::wav;

const DATABASE: &str = "iPod_Control/iTunes/iTunesDB";

fn ipod(database: &ItunesDb) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    put(root.path(), DATABASE, &written(database));
    for folder in 0..3 {
        std::fs::create_dir_all(root.path().join(format!("{MUSIC}/F{folder:02}"))).unwrap();
    }
    root
}

fn stored(root: &Path) -> ItunesDb {
    open(root).unwrap().1
}

fn item(id: &str, role: MediaRole) -> SyncedItem {
    SyncedItem {
        jellyfin_id: id.into(),
        name: format!("Name {id}"),
        album: Some("Album".into()),
        artist: Some("Artist".into()),
        media_role: role,
        local_path: format!("{MUSIC}/{}", file_name(3, &id, "wav")),
        synced_at: "2026-01-01T00:00:00Z".into(),
        ..serde_json::from_str(
            r#"{"providerItemId":"","name":"","localPath":"","sizeBytes":0,"syncedAt":""}"#,
        )
        .unwrap()
    }
}

/// With a file of one second for each.
fn manifest(root: &Path, items: Vec<SyncedItem>) -> DeviceManifest {
    for item in &items {
        sound(root, &item.local_path, 1);
    }
    DeviceManifest {
        mode: DeviceMode::Apple,
        synced_items: items,
        ..Default::default()
    }
}

fn sound(root: &Path, path: &str, seconds: u32) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    wav(&path, seconds);
}

fn update(
    root: &Path,
    manifest: &DeviceManifest,
    playlists: Option<&[PlannedPlaylist]>,
) -> Updated {
    Session::open(root, manifest)
        .unwrap()
        .update(manifest, playlists)
        .unwrap()
}

fn entry<'a>(db: &'a ItunesDb, path: &str) -> Option<&'a Track> {
    db.tracks
        .iter()
        .find(|track| track_path(track).as_deref() == Some(&key(path)))
}

fn titles(db: &ItunesDb) -> Vec<&str> {
    db.tracks
        .iter()
        .map(|track| track.title.as_deref().unwrap_or_default())
        .collect()
}

#[test]
fn names_are_short_stable_and_recognized() {
    let name = file_name(50, &(Some("server"), "id"), "m4a");
    assert_eq!(name, file_name(50, &(Some("server"), "id"), "m4a"));
    assert_ne!(name, file_name(50, &(Some("other"), "id"), "m4a"));
    assert!(name.len() <= 30, "{name}");
    assert!(is_ours(&format!("{MUSIC}/{name}")));
    assert!(is_ours(&format!(
        "IPOD_CONTROL/music/{}",
        name.to_uppercase()
    )));
    for other in [
        "iPod_Control/Music/F00/ABCD.m4a",
        "iPod_Control/Music/F00/hifimule.mp3",
        "Music/F00/hifimule0123456789ab.mp3",
        "iPod_Control/Music/F00/hifimulelongernames.mp3",
    ] {
        assert!(!is_ours(other), "{other}");
    }
    assert!(file_name(1, &"id", "mp4").ends_with(".m4a"));
    let record = playlist_record(playlist_id("list"));
    assert_eq!(recorded_playlist(&record), Some(playlist_id("list")));
    assert_eq!(
        recorded_playlist(&format!("Old/{record}")),
        Some(playlist_id("list"))
    );
    assert_eq!(recorded_playlist("List.m3u"), None);
}

#[test]
fn files_are_listed_with_what_they_are_and_the_rest_is_kept() {
    let root = ipod(&database());
    let root = root.path();
    let mut podcast = item("episode", MediaRole::Podcast);
    podcast.track_number = Some(20_260_131);
    let manifest = manifest(
        root,
        vec![
            item("song", MediaRole::Music),
            item("book", MediaRole::Audiobook),
            podcast,
        ],
    );
    let before = stored(root);
    let original = std::fs::read(root.join(DATABASE)).unwrap();
    assert!(is_out_of_step(root, &manifest).unwrap());

    let result = update(root, &manifest, None);
    assert_eq!(
        (result.written, result.tracks, result.warnings.len()),
        (true, 3, 0)
    );
    assert!(!is_out_of_step(root, &manifest).unwrap());

    let db = stored(root);
    let paths: Vec<_> = manifest
        .synced_items
        .iter()
        .map(|item| item.local_path.as_str())
        .collect();
    let found: Vec<_> = paths.iter().map(|path| entry(&db, path).unwrap()).collect();
    for (track, item) in found.iter().zip(&manifest.synced_items) {
        assert_eq!(track.title.as_ref(), Some(&item.name));
        assert_eq!(track.album.as_deref(), Some("Album"));
        assert_eq!(track.duration_ms, 1000);
        assert_eq!(track.sample_rate, 48000);
        assert_eq!(
            track.size as u64,
            std::fs::metadata(root.join(&item.local_path))
                .unwrap()
                .len()
        );
        let (folder, name) = item.local_path.rsplit_once('/').unwrap();
        let folder = folder.rsplit_once('/').unwrap().1;
        assert_eq!(
            track.ipod_path,
            Some(format!(":iPod_Control:Music:{folder}:{name}"))
        );
    }
    assert_eq!(found[0].media_type, MEDIA_TYPE_MUSIC);
    assert!(!found[0].skip_when_shuffling);
    assert_eq!(found[1].media_type, MEDIA_TYPE_AUDIOBOOK);
    assert!(found[1].remember_playback_position && found[1].skip_when_shuffling);
    assert_eq!(found[2].media_type, MEDIA_TYPE_PODCAST);
    assert_eq!(found[2].time_released, day(20_260_131).unwrap());

    let master = db.master_playlist().unwrap();
    assert!(master.contains_track(found[0].id) && master.contains_track(found[1].id));
    assert!(!master.contains_track(found[2].id));
    assert!(db.podcasts_playlist().unwrap().contains_track(found[2].id));

    // The tracks and playlists of iTunes.
    for old in &before.tracks {
        let kept = db
            .tracks
            .iter()
            .find(|track| track.dbid == old.dbid)
            .unwrap();
        assert_eq!(
            (&kept.title, kept.play_count, &kept.ipod_path),
            (&old.title, old.play_count, &old.ipod_path)
        );
    }
    let names = |db: &ItunesDb, list: &str| -> Vec<String> {
        let list = db.playlist_by_name(list).unwrap();
        list.track_ids
            .iter()
            .map(|id| db.track_by_id(*id).unwrap().title.clone().unwrap())
            .collect()
    };
    for list in ["Mine", "Ann's"] {
        assert_eq!(names(&db, list), names(&before, list));
    }
    let backup = std::fs::read(root.join("iPod_Control/iTunes/iTunesDB.before-hifimule")).unwrap();
    assert!(backup == original);
}

#[test]
fn nothing_is_written_when_nothing_changed() {
    let root = ipod(&database());
    let root = root.path();
    let manifest = manifest(root, vec![item("song", MediaRole::Music)]);
    update(root, &manifest, Some(&[]));
    let bytes = std::fs::read(root.join(DATABASE)).unwrap();
    put(
        root,
        "iPod_Control/iTunes/Play Counts",
        b"waits for a change",
    );
    assert_eq!(update(root, &manifest, Some(&[])), Updated::default());
    assert_eq!(std::fs::read(root.join(DATABASE)).unwrap(), bytes);
    assert!(root.join("iPod_Control/iTunes/Play Counts").exists());
}

#[test]
fn a_file_that_left_takes_its_entry_along_and_one_of_itunes_does_not() {
    let root = ipod(&database());
    let root = root.path();
    let full = manifest(
        root,
        vec![item("a", MediaRole::Music), item("b", MediaRole::Music)],
    );
    let list = |files: &[&SyncedItem]| PlannedPlaylist {
        id: playlist_id("list"),
        name: "List".into(),
        files: files.iter().map(|item| item.local_path.clone()).collect(),
    };
    let (a, b) = (&full.synced_items[0], &full.synced_items[1]);
    update(root, &full, Some(&[list(&[b, a])]));
    assert_eq!(
        stored(root)
            .playlist_by_name("List")
            .unwrap()
            .track_ids
            .len(),
        2
    );

    let mut less = full.clone();
    less.synced_items.remove(0);
    // Still there although not in the manifest: somebody may want it.
    assert!(!update(root, &less, None).written);
    std::fs::remove_file(root.join(&a.local_path)).unwrap();
    assert!(update(root, &less, None).written);
    let db = stored(root);
    // iTunes' files never existed here: their entries stay all the same.
    assert_eq!(titles(&db), ["Été", "Two", "Three", "Name b"]);
    let kept = entry(&db, &b.local_path).unwrap().id;
    assert_eq!(db.playlist_by_name("List").unwrap().track_ids, [kept]);
}

#[test]
fn a_replaced_or_renamed_file_keeps_its_plays() {
    let root = ipod(&database());
    let root = root.path();
    let mut manifest = manifest(root, vec![item("song", MediaRole::Music)]);
    update(root, &manifest, None);
    let path = manifest.synced_items[0].local_path.clone();
    let mut db = stored(root);
    let track = db
        .tracks
        .iter_mut()
        .find(|track| track_path(track).as_deref() == Some(&key(&path)))
        .unwrap();
    (track.play_count, track.rating) = (7, 80);
    let dbid = track.dbid;
    put(root, DATABASE, &written(&db));

    manifest.synced_items[0].name = "New name".into();
    assert!(update(root, &manifest, None).written);
    sound(root, &path, 2);
    assert_eq!(update(root, &manifest, None).tracks, 1);
    let db = stored(root);
    let track = entry(&db, &path).unwrap();
    assert_eq!(
        (track.title.as_deref(), track.duration_ms),
        (Some("New name"), 2000)
    );
    assert_eq!((track.play_count, track.rating, track.dbid), (7, 80, dbid));
    assert_eq!(db.tracks.len(), 4);
}

#[test]
fn playlists_follow_the_plan_and_others_stay() {
    let root = ipod(&database());
    let root = root.path();
    let mut manifest = manifest(
        root,
        vec![item("a", MediaRole::Music), item("b", MediaRole::Music)],
    );
    let files: Vec<_> = manifest
        .synced_items
        .iter()
        .map(|item| item.local_path.clone())
        .collect();
    let plan = |id: &str, name: &str, files: &[String]| PlannedPlaylist {
        id: playlist_id(id),
        name: name.into(),
        files: files.to_vec(),
    };
    let record = |id: &str| PlaylistManifestEntry {
        jellyfin_id: id.into(),
        filename: playlist_record(playlist_id(id)),
        track_count: 1,
        track_ids: vec![],
        last_modified: String::new(),
    };
    update(
        root,
        &manifest,
        Some(&[plan("1", "One", &files), plan("2", "Mine", &files)]),
    );
    manifest.playlists = vec![record("1"), record("2")];
    assert!(!is_out_of_step(root, &manifest).unwrap());

    update(root, &manifest, Some(&[plan("1", "Uno", &files[1..])]));
    let db = stored(root);
    let names: Vec<_> = db.playlists.iter().map(|list| list.name.as_str()).collect();
    assert_eq!(names, ["My iPod", "Podcasts", "Mine", "Ann's", "Uno"]);
    assert_eq!(
        db.playlist_by_name("Uno").unwrap().track_ids,
        [entry(&db, &files[1]).unwrap().id]
    );
    // One that the manifest knows but the iPod lost.
    assert!(is_out_of_step(root, &manifest).unwrap());
}

#[test]
fn every_chapter_of_a_split_book_is_listed() {
    let root = ipod(&database());
    let root = root.path();
    let mut manifest = manifest(root, vec![item("book", MediaRole::Audiobook)]);
    let first = manifest.synced_items[0].local_path.clone();
    let second = format!("{MUSIC}/{}", file_name(1, &"second", "wav"));
    sound(root, &second, 1);
    let part = |path: &str| ChapterMember {
        path: path.into(),
        size_bytes: 1,
    };
    manifest
        .audiobook_exports
        .parts
        .insert(first.clone(), vec![part(&first), part(&second)]);
    update(root, &manifest, None);
    let db = stored(root);
    let chapters: Vec<_> = [&first, &second]
        .map(|path| entry(&db, path).unwrap())
        .into();
    assert_eq!(chapters[0].title.as_deref(), Some("Name book 1"));
    assert_eq!(
        (chapters[1].title.as_deref(), chapters[1].track_number),
        (Some("Name book 2"), 2)
    );
    assert!(!is_out_of_step(root, &manifest).unwrap());
}

#[test]
fn what_was_done_on_the_ipod_is_taken_over_before_tracks_move() {
    let root = ipod(&database());
    let root = root.path();
    let numbers = |numbers: &[u32]| {
        numbers
            .iter()
            .flat_map(|number| number.to_le_bytes())
            .collect::<Vec<_>>()
    };
    let mut plays = [b"mhdp".to_vec(), numbers(&[0x60, 0x10, 3])].concat();
    plays.resize(0x60, 0);
    for (count, rating) in [(0, 0), (5, 60), (0, 0)] {
        plays.extend(numbers(&[count, 0, 0, rating]));
    }
    put(root, "iPod_Control/iTunes/Play Counts", &plays);
    let otg = |positions: &[u32]| {
        [
            b"mhpo".to_vec(),
            numbers(&[0x14, 4, positions.len() as u32, 0]),
            numbers(positions),
        ]
        .concat()
    };
    put(root, "iPod_Control/iTunes/OTGPlaylistInfo", &otg(&[2, 1]));
    put(root, "iPod_Control/iTunes/OTGPlaylistInfo_1", &otg(&[0]));
    let manifest = manifest(root, vec![item("song", MediaRole::Music)]);
    update(root, &manifest, None);

    let db = stored(root);
    let two = db
        .tracks
        .iter()
        .find(|track| track.title.as_deref() == Some("Two"))
        .unwrap();
    assert_eq!((two.play_count, two.rating), (8, 60));
    let made = db.playlist_by_name("On-The-Go 1").unwrap();
    let made: Vec<_> = made
        .track_ids
        .iter()
        .map(|id| db.track_by_id(*id).unwrap().title.as_deref().unwrap())
        .collect();
    assert_eq!(made, ["Three", "Two"]);
    assert_eq!(
        db.playlist_by_name("On-The-Go 2").unwrap().track_ids.len(),
        1
    );
    for file in ["Play Counts", "OTGPlaylistInfo", "OTGPlaylistInfo_1"] {
        assert!(
            !root.join("iPod_Control/iTunes").join(file).exists(),
            "{file}"
        );
    }
    assert!(root.join("iPod_Control/iTunes/Play Counts.bak").exists());
}

#[test]
fn plays_in_a_plist_are_added_to_the_library_once() {
    let root = ipod(&database());
    let root = root.path();
    let (dbid, before) = {
        let track = &stored(root).tracks[0];
        (track.dbid as i64, track.play_count)
    };
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>tracks</key><array><dict><key>persistentID</key><integer>{dbid}</integer><key>playCount</key><integer>4</integer></dict></array></dict></plist>"#
    );
    put(root, "iPod_Control/iTunes/PlayCounts.plist", plist.as_bytes());
    for id in ["one", "two"] {
        let manifest = manifest(root, vec![item(id, MediaRole::Music)]);
        assert!(update(root, &manifest, None).written);
        assert_eq!(stored(root).tracks[0].play_count, before + 4);
    }
    assert!(root.join("iPod_Control/iTunes/PlayCounts.bak").exists());
}

#[test]
fn a_library_that_needs_an_unknown_signature_is_not_touched() {
    let root = ipod(&database());
    let root = root.path();
    let manifest = DeviceManifest {
        mode: DeviceMode::Apple,
        ..Default::default()
    };
    assert!(Session::open(root, &manifest).is_ok());
    let mut bytes = written(&database());
    bytes[0x30] = 1;
    put(root, DATABASE, &bytes);
    let error = Session::open(root, &manifest).err().unwrap();
    assert!(
        format!("{error:#}").contains("which model it is"),
        "{error:#}"
    );

    // An iPod classic, without and with the number its signature is made from.
    put(root, "iPod_Control/Device/SysInfo", b"ModelNumStr: MB029\n");
    let error = Session::open(root, &manifest).err().unwrap();
    assert!(format!("{error:#}").contains("FirewireGuid"), "{error:#}");
    put(
        root,
        "iPod_Control/Device/SysInfo",
        b"ModelNumStr: MB029\nFirewireGuid: 0x000A27001B6C5E2F\n",
    );
    let manifest = self::manifest(root, vec![item("song", MediaRole::Music)]);
    update(root, &manifest, None);
    let bytes = std::fs::read(root.join(DATABASE)).unwrap();
    assert_eq!(bytes[0x30], 1, "signed");
    assert!(bytes[0x58..0x6c].iter().any(|byte| *byte != 0));
}

#[test]
fn a_file_ipods_cannot_play_is_reported() {
    assert_eq!(kind("flac"), None);
    assert_eq!(kind("mp3"), Some(("MPEG audio file", true)));
    let root = ipod(&database());
    let root = root.path();
    let manifest = manifest(root, vec![item("song", MediaRole::Music)]);
    put(root, &manifest.synced_items[0].local_path, b"not audio");
    let warnings = update(root, &manifest, None).warnings;
    assert!(
        warnings[0].contains("1 files could not be examined"),
        "{warnings:?}"
    );
    assert!(entry(&stored(root), &manifest.synced_items[0].local_path).is_some());
}

/// rpodlib reads these files too, and a panic would end the daemon.
#[test]
fn damaged_files_beside_the_database_do_not_end_the_daemon() {
    let root = ipod(&database());
    let root = root.path();
    let thumbnail = rpodlib::artwork::IpodThumbItem {
        filename: ":F1028_1.ithmb".into(),
        ..Default::default()
    };
    let cover = rpodlib::artwork::Artwork {
        id: 64,
        dbid: 1,
        thumbnail: Some(rpodlib::artwork::Thumb::Ipod {
            items: vec![thumbnail],
            rotation: 0,
        }),
        ..Default::default()
    };
    let covers = rpodlib::artworkdb::serialize_artwork_db(&[cover], &[]).unwrap();
    put(root, "iPod_Control/Artwork/ArtworkDB", &covers);
    assert!(load(root).is_ok());
    for at in 0..covers.len() {
        for value in [0, 1, 0x7f, 0xff] {
            let mut bytes = covers.clone();
            bytes[at] = value;
            put(root, "iPod_Control/Artwork/ArtworkDB", &bytes);
            let _ = load(root);
        }
        put(root, "iPod_Control/Artwork/ArtworkDB", &covers[..at]);
        let _ = load(root);
    }
}

/// As if the iPod was pulled out while its database was replaced.
fn cut_off(root: &Path, files: &[(&str, &[u8])]) {
    let itunes = root.join("iPod_Control/iTunes");
    snapshot::save(&itunes).unwrap();
    for (file, bytes) in files {
        put(root, &format!("iPod_Control/iTunes/{file}"), bytes);
    }
}

#[test]
fn a_write_that_was_cut_off_is_undone_by_the_next_sync() {
    let root = ipod(&database());
    let root = root.path();
    let manifest = manifest(root, vec![item("song", MediaRole::Music)]);
    update(root, &manifest, None);
    assert!(!snapshot::exists(&root.join("iPod_Control/iTunes")));
    let good = std::fs::read(root.join(DATABASE)).unwrap();
    cut_off(root, &[("iTunesDB", &good[..good.len() / 2])]);
    assert!(is_out_of_step(root, &manifest).unwrap());
    Session::open(root, &manifest).unwrap();
    assert!(std::fs::read(root.join(DATABASE)).unwrap() == good);
    assert!(!is_out_of_step(root, &manifest).unwrap());

    // The new one is complete, and the iPod counted plays since.
    let newer = written(&database());
    put(root, "iPod_Control/iTunes/Play Counts", b"before");
    cut_off(root, &[("iTunesDB", &newer), ("Play Counts", b"since")]);
    Session::open(root, &manifest).unwrap();
    assert!(std::fs::read(root.join(DATABASE)).unwrap() == newer);

    // The plays were already added to the new one, but are still there.
    put(root, DATABASE, &good);
    cut_off(root, &[("iTunesDB", &newer)]);
    Session::open(root, &manifest).unwrap();
    assert!(std::fs::read(root.join(DATABASE)).unwrap() == good);
}

#[test]
fn a_cut_off_change_of_several_files_is_undone_or_told() {
    let root = ipod(&database());
    let root = root.path();
    let itunes = root.join("iPod_Control/iTunes");
    let manifest = manifest(root, vec![]);
    let locations = "iTunes Library.itlp/Locations.itdb";
    put(root, &format!("iPod_Control/iTunes/{locations}"), b"old");
    cut_off(
        root,
        &[
            (locations, b"new"),
            ("iTunesCDB", b"new"),
            (".rpodlib-stage-1/.rpodlib-backup/iTunesDB", b"old"),
        ],
    );
    Session::open(root, &manifest).unwrap();
    assert_eq!(std::fs::read(itunes.join(locations)).unwrap(), b"old");
    assert!(!itunes.join("iTunesCDB").exists() && !itunes.join(".rpodlib-stage-1").exists());
    assert!(!snapshot::exists(&itunes));

    // Left by another program: nothing here says what was where.
    put(
        root,
        "iPod_Control/iTunes/.rpodlib-stage-1/.rpodlib-backup/iTunesDB",
        b"old",
    );
    let error = Session::open(root, &manifest).err().unwrap();
    assert!(
        format!("{error:#}").contains("another program was cut off"),
        "{error:#}"
    );
}

#[test]
fn folders_for_music_are_complete_from_the_start() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(music_folders(root.path()).unwrap(), 20);
    assert_eq!(music_folders(root.path()).unwrap(), 20);
    let music = root.path().join(MUSIC);
    assert!((0..20).all(|number| music.join(format!("F{number:02}")).is_dir()));
    std::fs::remove_dir(music.join("F03")).unwrap();
    std::fs::create_dir(music.join("F21")).unwrap();
    std::fs::write(music.join("F49"), b"a file").unwrap();
    assert_eq!(music_folders(root.path()).unwrap(), 22);
    assert!(music.join("F03").is_dir());
}

#[test]
fn space_is_left_for_the_database_only_where_it_is_used() {
    let root = ipod(&database());
    let root = root.path();
    let size = std::fs::metadata(root.join(DATABASE)).unwrap().len();
    let mut manifest = DeviceManifest::default();
    let free = 10_000_000_000;
    assert_eq!(usable_space(free, root, &manifest), free);
    manifest.mode = DeviceMode::Apple;
    let usable = usable_space(free, root, &manifest);
    // As many tracks of a megabyte as fit, with what the transfers keep free.
    let tracks = (usable / 1_048_576) as usize;
    assert!(usable + 3 * size + 1_048_576 + entries_space(tracks) <= free);
    assert!(usable > free / 100 * 99);
    assert_eq!(usable_space(10, root, &manifest), 0);
}

#[test]
fn a_playlist_of_the_ipod_that_cannot_be_read_is_kept() {
    let root = ipod(&database());
    let root = root.path();
    put(root, "iPod_Control/iTunes/OTGPlaylistInfo", b"damaged");
    update(
        root,
        &manifest(root, vec![item("song", MediaRole::Music)]),
        None,
    );
    assert_eq!(
        std::fs::read(root.join("iPod_Control/iTunes/OTGPlaylistInfo.bak")).unwrap(),
        b"damaged"
    );
    assert!(!root.join("iPod_Control/iTunes/OTGPlaylistInfo").exists());
}

#[test]
fn what_another_mode_has_to_clean_is_remembered_until_it_is_done() {
    let root = ipod(&database());
    let root = root.path();
    let mut manifest = manifest(root, vec![item("song", MediaRole::Music)]);
    update(root, &manifest, Some(&[]));
    std::fs::remove_file(root.join(&manifest.synced_items[0].local_path)).unwrap();
    // The files have moved already, and the manifest no longer tells.
    manifest.mode = DeviceMode::Default;
    manifest.synced_items[0].local_path = "Music/song.wav".into();
    assert!(is_needed(root, &manifest));
    let cancelled = None;
    update(root, &manifest, cancelled);
    assert!(is_needed(root, &manifest));
    update(root, &manifest, Some(&[]));
    assert!(!is_needed(root, &manifest));
    assert_eq!(stored(root).tracks.len(), 3);
}
