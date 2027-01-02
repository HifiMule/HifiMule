use super::super::apple_library::tests::{database, put, written};
use super::super::apple_sync::{MUSIC, Session, file_name, is_out_of_step, key, usable_space};
use super::*;
use crate::covers::embedded::tests::image;
use crate::device::DeviceMode;
use crate::transcoding::local::tests::wav;

const ARTWORK: &str = "iPod_Control/Artwork/ArtworkDB";
const SYSINFO: &str = "iPod_Control/Device/SysInfo";

fn item(id: &str, album: &str) -> SyncedItem {
    SyncedItem {
        jellyfin_id: id.into(),
        name: id.into(),
        provider_album_id: Some(album.into()),
        local_path: format!("{MUSIC}/{}", file_name(3, &id, "wav")),
        ..serde_json::from_str(
            r#"{"providerItemId":"","name":"","localPath":"","sizeBytes":0,"syncedAt":""}"#,
        )
        .unwrap()
    }
}

/// An iPod of this model with the library of iTunes, and these tracks of HifiMule.
fn ipod(model: &str, items: Vec<SyncedItem>) -> (tempfile::TempDir, DeviceManifest) {
    let root = tempfile::tempdir().unwrap();
    put(
        root.path(),
        "iPod_Control/iTunes/iTunesDB",
        &written(&database()),
    );
    put(
        root.path(),
        SYSINFO,
        format!("ModelNumStr: {model}\n").as_bytes(),
    );
    let manifest = DeviceManifest {
        mode: DeviceMode::Apple,
        synced_items: items,
        ..Default::default()
    };
    update(root.path(), &manifest);
    (root, manifest)
}

fn update(root: &Path, manifest: &DeviceManifest) {
    for item in &manifest.synced_items {
        let path = root.join(&item.local_path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        wav(&path, 1);
    }
    Session::open(root, manifest)
        .unwrap()
        .update(manifest, None)
        .unwrap();
}

fn plan(root: &Path, manifest: &DeviceManifest) -> Covers {
    match Plan::new(root, manifest).unwrap() {
        Plan::Covers(covers) => covers,
        _ => panic!("no covers"),
    }
}

fn wanted(root: &Path, manifest: &DeviceManifest) -> Vec<String> {
    if matches!(Plan::new(root, manifest).unwrap(), Plan::Nothing) {
        return Vec::new();
    }
    let mut names: Vec<_> = plan(root, manifest)
        .wanted
        .iter()
        .map(|wanted| wanted.item.jellyfin_id.clone())
        .collect();
    names.sort();
    names
}

/// Gives every wanted track what the server has.
fn give(root: &Path, manifest: &DeviceManifest, answer: impl Fn(&str) -> Found) {
    let mut covers = plan(root, manifest);
    for wanted in std::mem::take(&mut covers.wanted) {
        let found = answer(&wanted.item.jellyfin_id);
        covers.take(&wanted, found).unwrap();
    }
    covers.write().unwrap();
}

fn jpeg(level: u8) -> Found {
    let picture = ::image::RgbImage::from_pixel(64, 64, ::image::Rgb([level; 3]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    picture
        .write_to(&mut bytes, ::image::ImageFormat::Png)
        .unwrap();
    Found::Cover(Arc::new(bytes.into_inner()))
}

/// The brightness in the middle of the cover that the iPod shows for this track.
fn shown(root: &Path, item: &SyncedItem) -> Option<u8> {
    let loaded = load(root).unwrap();
    let path = key(&item.local_path);
    let track = loaded.database.tracks.iter();
    let track = { track }
        .find(|track| track_path(track) == Some(path.clone()))
        .unwrap();
    if track.has_artwork != 1 {
        return None;
    }
    let photo = loaded.covers.iter();
    let photo = { photo }
        .find(|photo| photo.id == track.mhii_link)
        .expect("the named cover exists");
    let thumb = photo.thumbnail.as_ref().unwrap();
    let Thumb::Ipod { items, .. } = thumb else {
        panic!("not on the iPod");
    };
    let image = &items[0];
    let file = root.join("iPod_Control/Artwork").join(&image.filename[1..]);
    let bytes = std::fs::read(file).unwrap();
    let middle = image.offset as usize + image.size as usize / 2 + image.width as usize;
    let pixel = u16::from_le_bytes([bytes[middle], bytes[middle + 1]]);
    Some((pixel >> 11 << 3) as u8)
}

#[test]
fn covers_are_added_replaced_and_removed() {
    let (root, mut manifest) = ipod(
        "MA146",
        vec![
            item("a1", "a"),
            item("a2", "a"),
            item("b1", "b"),
            item("c1", "c"),
        ],
    );
    let root = root.path();
    assert!(is_out_of_step(root, &manifest).unwrap());
    assert_eq!(wanted(root, &manifest), ["a1", "a2", "b1", "c1"]);
    give(root, &manifest, |id| match &id[..1] {
        "a" => jpeg(200),
        "b" => Found::Nothing,
        _ => Found::Failed,
    });
    let levels = |manifest: &DeviceManifest| -> Vec<_> {
        let items = manifest.synced_items.iter();
        items.map(|item| shown(root, item)).collect()
    };
    assert_eq!(levels(&manifest), [Some(200), Some(200), None, None]);
    // Only what failed is asked for again, and not by auto-sync alone.
    assert_eq!(wanted(root, &manifest), ["c1"]);
    assert!(!is_out_of_step(root, &manifest).unwrap());

    // The same answer changes nothing.
    let before = std::fs::read(root.join(ARTWORK)).unwrap();
    forget(
        root,
        &HashSet::from([key(&manifest.synced_items[0].local_path)]),
    )
    .unwrap();
    assert_eq!(wanted(root, &manifest), ["a1", "a2", "c1"], "a whole album");
    assert!(is_out_of_step(root, &manifest).unwrap());
    give(root, &manifest, |id| match id {
        "c1" => Found::Failed,
        _ => jpeg(200),
    });
    assert_eq!(levels(&manifest), [Some(200), Some(200), None, None]);
    assert!(std::fs::read(root.join(ARTWORK)).unwrap() == before);
    assert!(!is_out_of_step(root, &manifest).unwrap());

    // Another cover for one album, none any more for the other tracks.
    for at in [0, 2] {
        forget(
            root,
            &HashSet::from([key(&manifest.synced_items[at].local_path)]),
        )
        .unwrap();
    }
    give(root, &manifest, |id| match id {
        "a1" => jpeg(80),
        "a2" => Found::Nothing,
        _ => jpeg(160),
    });
    assert_eq!(levels(&manifest), [Some(80), None, Some(160), Some(160)]);

    // A track that leaves takes its cover along.
    let gone = manifest.synced_items.remove(0);
    std::fs::remove_file(root.join(&gone.local_path)).unwrap();
    Session::open(root, &manifest)
        .unwrap()
        .update(&manifest, None)
        .unwrap();
    assert_eq!(load(root).unwrap().covers.len(), 2);
    assert_eq!(levels(&manifest), [None, Some(160), Some(160)]);
    assert!(!is_out_of_step(root, &manifest).unwrap());
    let names = std::fs::read_dir(root.join("iPod_Control/Artwork")).unwrap();
    assert_eq!(names.count(), 3, "ArtworkDB and one file for each size");
}

#[test]
fn a_file_transferred_again_keeps_its_cover_and_is_asked_for() {
    let (root, manifest) = ipod("MA146", vec![item("a1", "a")]);
    let root = root.path();
    give(root, &manifest, |_| jpeg(120));
    let path = root.join(&manifest.synced_items[0].local_path);
    wav(&path, 2);
    Session::open(root, &manifest)
        .unwrap()
        .update(&manifest, None)
        .unwrap();
    assert_eq!(shown(root, &manifest.synced_items[0]), Some(120));
    assert_eq!(wanted(root, &manifest), ["a1"]);
    // A failure leaves the old one.
    give(root, &manifest, |_| Found::Failed);
    assert_eq!(shown(root, &manifest.synced_items[0]), Some(120));
}

#[test]
fn a_model_without_covers_is_left_alone_and_an_unknown_one_is_named() {
    for (model, unknown) in [("M9160", false), ("none", true)] {
        let (root, manifest) = ipod(model, vec![item("a1", "a")]);
        let plan = Plan::new(root.path(), &manifest).unwrap();
        assert_eq!(matches!(plan, Plan::LeftOut(_)), unknown, "{model}");
        assert_eq!(matches!(plan, Plan::Nothing), !unknown, "{model}");
        assert!(!is_out_of_step(root.path(), &manifest).unwrap());
    }
}

#[test]
fn an_artwork_database_that_cannot_be_kept_whole_is_not_changed() {
    let (root, mut manifest) = ipod("MA146", vec![item("a1", "a"), item("b1", "b")]);
    let root = root.path();
    for foreign in [&b"unknown"[..], &[0; 64]] {
        put(root, ARTWORK, foreign);
        assert!(matches!(
            Plan::new(root, &manifest).unwrap(),
            Plan::LeftOut(_)
        ));
        assert!(!is_out_of_step(root, &manifest).unwrap());
        // Music can still come and go.
        let gone = manifest.synced_items.remove(0);
        std::fs::remove_file(root.join(&gone.local_path)).unwrap();
        update(root, &manifest);
        assert_eq!(std::fs::read(root.join(ARTWORK)).unwrap(), foreign);
        manifest.synced_items.push(gone);
        update(root, &manifest);
    }
}

#[test]
fn covers_of_itunes_stay() {
    let (root, manifest) = ipod("MA146", vec![item("a1", "a")]);
    let root = root.path();
    // iTunes gives one to a track of its own.
    let mut loaded = load(root).unwrap();
    let theirs = { loaded.database.tracks.iter_mut() }
        .find(|track| !super::super::apple_sync::is_ours(&track_path(track).unwrap_or_default()))
        .unwrap();
    let dbid = theirs.dbid;
    theirs
        .set_pixbuf_thumbnail(pixels(&image(20, 20, ::image::ImageFormat::Png), 200).unwrap())
        .unwrap();
    std::fs::create_dir_all(root.join("iPod_Control/Artwork")).unwrap();
    loaded.database.write_to_mountpoint().unwrap();
    give(root, &manifest, |_| jpeg(120));
    forget(
        root,
        &HashSet::from([key(&manifest.synced_items[0].local_path)]),
    )
    .unwrap();
    give(root, &manifest, |_| Found::Nothing);
    let covers = load(root).unwrap().covers;
    assert_eq!(covers.len(), 1);
    assert_eq!(covers[0].dbid, dbid);
}

#[test]
fn covers_lost_when_the_ipod_left_are_found_and_replaced() {
    for damage in ["database", "images", "gone"] {
        let (root, manifest) = ipod("MA146", vec![item("a1", "a"), item("b1", "b")]);
        let root = root.path();
        give(root, &manifest, |_| jpeg(120));
        let itunes = root.join("iPod_Control/iTunes");
        let good = std::fs::read(root.join(ARTWORK)).unwrap();
        match damage {
            // Cut off while it was replaced: the saved one takes its place.
            "database" => {
                snapshot::save(&itunes).unwrap();
                put(root, ARTWORK, &good[..good.len() / 2]);
                Session::open(root, &manifest).unwrap();
                assert!(std::fs::read(root.join(ARTWORK)).unwrap() == good);
                assert!(wanted(root, &manifest).is_empty());
            }
            "images" => {
                std::fs::write(root.join("iPod_Control/Artwork/F1029_1.ithmb"), b"").unwrap()
            }
            _ => std::fs::remove_dir_all(root.join("iPod_Control/Artwork")).unwrap(),
        }
        assert_eq!(
            is_out_of_step(root, &manifest).unwrap(),
            damage != "database"
        );
        if damage != "database" {
            give(root, &manifest, |_| jpeg(120));
        }
        for item in &manifest.synced_items {
            assert_eq!(shown(root, item), Some(120), "{damage}");
        }
        assert!(!is_out_of_step(root, &manifest).unwrap());
    }
}

#[test]
fn an_ipod_that_shares_images_stores_each_cover_once() {
    // A Nano of the third generation, which needs a signature.
    let items = (0..6)
        .map(|number| item(&format!("a{number}"), "a"))
        .collect();
    let (root, manifest) = {
        let (root, manifest) = ipod("MA146", items);
        put(
            root.path(),
            SYSINFO,
            b"ModelNumStr: MA978\nFirewireGuid: 0x000A270012345678\n",
        );
        (root, manifest)
    };
    let root = root.path();
    let mut covers = plan(root, &manifest);
    for wanted in std::mem::take(&mut covers.wanted) {
        covers.take(&wanted, jpeg(96)).unwrap();
    }
    let one = covers.bytes;
    assert!(one < 1_000_000, "one picture is held, not six: {one}");
    let other = Wanted {
        path: String::new(),
        item: item("b", "b"),
        shown: None,
        has_image: false,
        album: Some("Another".into()),
    };
    covers.take(&other, jpeg(96)).unwrap();
    assert_eq!(covers.bytes, 2 * one, "albums do not share");
    covers.write().unwrap();
    assert_eq!(load(root).unwrap().covers.len(), 1);
    for item in &manifest.synced_items {
        assert_eq!(shown(root, item), Some(96));
    }
}

#[test]
fn auto_fill_leaves_room_for_covers() {
    let (root, manifest) = ipod("none", vec![item("a1", "a")]);
    let free = 10_000_000_000;
    let without = usable_space(free, root.path(), &manifest);
    put(root.path(), SYSINFO, b"ModelNumStr: MA146\n");
    let with = usable_space(free, root.path(), &manifest);
    // Tracks of four megabytes, each with its 100,000 bytes of images.
    assert!(
        with + with / 4_194_304 * 100_000 <= without,
        "{with} {without}"
    );
    assert!(with > without / 100 * 97);
}

#[test]
fn covers_are_written_in_parts_and_stop_when_the_ipod_is_full() {
    let items = ["a", "b", "c"].map(|name| item(name, name)).to_vec();
    let (root, manifest) = ipod("MA146", items);
    let root = root.path();
    let mut covers = plan(root, &manifest);
    let wanted = std::mem::take(&mut covers.wanted);
    let free = 10_000_000_000;
    assert_eq!(
        covers.is_part_complete(0),
        Some(false),
        "nothing is waiting"
    );
    covers.take(&wanted[0], jpeg(48)).unwrap();
    assert_eq!(covers.is_part_complete(free), Some(false));
    covers.bytes = PART_BYTES;
    assert_eq!(covers.is_part_complete(free), Some(true));
    assert_eq!(covers.write().unwrap(), 1);
    covers.take(&wanted[1], jpeg(100)).unwrap();
    assert_eq!(covers.is_part_complete(1024 * 1024), None);
    assert_eq!(covers.give_up(&wanted).unwrap(), 1);
    let levels: Vec<_> = { manifest.synced_items.iter() }
        .map(|item| shown(root, item))
        .collect();
    assert_eq!(levels, [Some(48), None, None]);
    // The next sync goes on, but none is started for it.
    assert!(!is_out_of_step(root, &manifest).unwrap());
    assert_eq!(super::tests::wanted(root, &manifest), ["b", "c"]);
}

#[test]
fn a_first_list_that_was_cut_off_goes_and_images_taken_away_come_back() {
    let (root, manifest) = ipod("MA146", vec![item("a1", "a")]);
    let root = root.path();
    let itunes = root.join("iPod_Control/iTunes");
    snapshot::save(&itunes).unwrap();
    put(root, ARTWORK, b"");
    Session::open(root, &manifest).unwrap();
    assert!(!root.join(ARTWORK).exists());
    give(root, &manifest, |_| jpeg(120));
    assert_eq!(shown(root, &manifest.synced_items[0]), Some(120));

    // The new list was cut off after the images of the old one were set aside.
    snapshot::save(&itunes).unwrap();
    put(root, ARTWORK, b"");
    let aside = itunes.join(".rpodlib-stage-1/.rpodlib-backup");
    std::fs::create_dir_all(&aside).unwrap();
    for name in ["F1028_1.ithmb", "F1029_1.ithmb"] {
        let image = root.join("iPod_Control/Artwork").join(name);
        std::fs::rename(image, aside.join(name)).unwrap();
    }
    Session::open(root, &manifest).unwrap();
    assert_eq!(shown(root, &manifest.synced_items[0]), Some(120));
    assert!(!is_out_of_step(root, &manifest).unwrap());
}

#[test]
fn a_write_that_fails_does_not_start_syncs() {
    let (root, manifest) = ipod("MA146", vec![item("a1", "a")]);
    let root = root.path();
    let mut covers = plan(root, &manifest);
    let wanted = std::mem::take(&mut covers.wanted);
    covers.take(&wanted[0], jpeg(120)).unwrap();
    // A file is where the folder should be.
    put(root, "iPod_Control/Artwork", b"");
    covers.write().unwrap_err();
    std::fs::remove_file(root.join("iPod_Control/Artwork")).unwrap();
    assert!(!is_out_of_step(root, &manifest).unwrap());
    assert_eq!(super::tests::wanted(root, &manifest), ["a1"]);
}

#[test]
fn a_second_entry_for_a_file_does_not_start_syncs() {
    let (root, manifest) = ipod("MA146", vec![item("a1", "a")]);
    let root = root.path();
    let mut loaded = load(root).unwrap();
    let path = key(&manifest.synced_items[0].local_path);
    let track = { loaded.database.tracks.iter() }
        .find(|track| track_path(track) == Some(path.clone()))
        .unwrap();
    let mut second = track.clone();
    (second.id, second.dbid) = (9999, 9999);
    loaded.database.tracks.push(second);
    write(root, loaded).unwrap();
    give(root, &manifest, |_| jpeg(120));
    assert!(!is_out_of_step(root, &manifest).unwrap());
}
