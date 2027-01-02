use super::super::tests::{
    add_item_with_provider_format, execute_test_provider_sync, subsonic_provider,
    unique_operation_id,
};
use super::*;
use crate::device::apple_library::tests::{database, put, written};
use crate::device::{DeviceManager, DeviceMode};
use crate::device_io::MscBackend;
use crate::transcoding::local::tests::wav;
use std::path::PathBuf;

const DATABASE: &str = "iPod_Control/iTunes/iTunesDB";

/// An iPod with the library of iTunes, and a server with sounds.
struct Bench {
    root: tempfile::TempDir,
    server: mockito::ServerGuard,
    devices: Arc<DeviceManager>,
}

async fn bench(mode: DeviceMode) -> Bench {
    let root = tempfile::tempdir().unwrap();
    put(root.path(), DATABASE, &written(&database()));
    put(
        root.path(),
        "iPod_Control/Device/SysInfo",
        b"ModelNumStr: MA146\n",
    );
    put(root.path(), "iPod_Control/Music/F00/T1.mp3", b"from iTunes");
    std::fs::create_dir_all(root.path().join("iPod_Control/Music/F01")).unwrap();
    let io = Arc::new(MscBackend::new(root.path().into()));
    let manifest = DeviceManifest {
        device_id: "ipod".into(),
        version: "1.0".into(),
        managed_paths: vec!["Music".into()],
        playlist_path: Some("Lists".into()),
        mode,
        ..Default::default()
    };
    crate::device::write_manifest(io.clone(), &manifest)
        .await
        .unwrap();
    let devices = Arc::new(DeviceManager::new(Arc::new(
        crate::db::Database::memory().unwrap(),
    )));
    devices
        .handle_device_detected(root.path().into(), manifest, io)
        .await
        .unwrap();
    Bench {
        root,
        server: mockito::Server::new_async().await,
        devices,
    }
}

impl Bench {
    fn path(&self) -> PathBuf {
        self.root.path().to_path_buf()
    }

    async fn serve(&mut self, id: &str) -> SyncAddItem {
        let sound = tempfile::NamedTempFile::new().unwrap();
        wav(sound.path(), 1);
        let sound = std::fs::read(sound.path()).unwrap();
        let size = sound.len() as u64;
        self.server
            .mock("GET", "/rest/download.view")
            .match_query(mockito::Matcher::UrlEncoded("id".into(), id.into()))
            .with_header("content-type", "audio/wav")
            .with_body(sound)
            .create_async()
            .await;
        add_item_with_provider_format(id, "wav", "audio/wav", size)
    }

    async fn sync(&self, delta: SyncDelta) -> Result<Vec<SyncFileError>> {
        let operations = Arc::new(SyncOperationManager::new());
        let id = unique_operation_id("ipod");
        operations
            .create_operation(id.clone(), delta.adds.len())
            .await;
        let source = ProviderSyncSource {
            local_encoding_servers: HashSet::new(),
            provider: subsonic_provider(self.server.url()),
            transcoding_profile: None,
            providers_by_server: Default::default(),
        };
        let io = Arc::new(MscBackend::new(self.path()));
        let root = self.root.path();
        let (_, errors) = execute_test_provider_sync(
            &delta,
            root,
            source,
            operations,
            id,
            self.devices.clone(),
            io,
        )
        .await?;
        if errors.is_empty() {
            // As the daemon does after a complete sync.
            let fingerprint = crate::transcoding::audio_fingerprint(None);
            self.devices
                .update_manifest(|manifest| {
                    manifest.record_completed_audio_profile(None, &fingerprint)
                })
                .await?;
        }
        Ok(errors)
    }

    async fn manifest(&self) -> DeviceManifest {
        self.devices.get_current_device().await.unwrap()
    }

    /// The titles of the tracks, and of those in each playlist.
    fn library(&self) -> (Vec<String>, HashMap<String, Vec<String>>) {
        let library = crate::device::apple_library::read(self.root.path()).unwrap();
        let titles: Vec<_> = library
            .tracks
            .iter()
            .map(|track| track.song.title.clone())
            .collect();
        let lists = library.playlists.iter();
        let lists = lists
            .map(|list| {
                (
                    list.playlist.name.clone(),
                    list.tracks.iter().map(|at| titles[*at].clone()).collect(),
                )
            })
            .collect();
        (titles, lists)
    }

    fn exists(&self, path: &str) -> bool {
        self.root.path().join(path).exists()
    }
}

fn delta(adds: Vec<SyncAddItem>, playlist: &[&str]) -> SyncDelta {
    let mut delta = calculate_delta(&[], &DeviceManifest::default());
    delta.adds = adds;
    if !playlist.is_empty() {
        let track = |id: &&str| PlaylistTrackInfo {
            jellyfin_id: (*id).into(),
            artist: None,
            run_time_seconds: 1,
        };
        delta.playlists = vec![PlaylistSyncItem {
            jellyfin_id: "list".into(),
            name: "From the server".into(),
            tracks: playlist.iter().map(track).collect(),
        }];
    }
    delta
}

/// The delta for what was synced before, in the present mode.
fn again(manifest: &DeviceManifest) -> SyncDelta {
    let desired: Vec<_> = manifest
        .synced_items
        .iter()
        .map(|item| DesiredItem {
            jellyfin_id: item.jellyfin_id.clone(),
            name: item.name.clone(),
            album: item.album.clone(),
            artist: item.artist.clone(),
            size_bytes: item.size_bytes,
            provider_suffix: item.provider_suffix.clone(),
            provider_content_type: item.provider_content_type.clone(),
            media_role: item.media_role,
            etag: item.etag.clone(),
            provider_album_id: item.provider_album_id.clone(),
            original_bitrate: item.original_bitrate,
            track_number: item.track_number,
            server_id: item.server_id.clone(),
            artwork: None,
            source_audio: Default::default(),
            disc_number: None,
            duration_seconds: 0,
            album_artist: None,
        })
        .collect();
    calculate_delta(&desired, manifest)
}

#[tokio::test]
async fn music_goes_where_the_ipod_finds_it_and_modes_can_be_changed() {
    let mut bench = bench(DeviceMode::Apple).await;
    let adds = vec![bench.serve("1").await, bench.serve("2").await];
    let errors = bench.sync(delta(adds, &["2", "1"])).await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");

    let manifest = bench.manifest().await;
    assert_eq!(manifest.synced_items.len(), 2);
    for item in &manifest.synced_items {
        assert!(
            apple_sync::is_ours(&item.local_path) && bench.exists(&item.local_path),
            "{}",
            item.local_path
        );
    }
    let itunes = ["Été", "Two", "Three"];
    let (titles, lists) = bench.library();
    assert_eq!(titles, [&itunes[..], &["Track 1", "Track 2"]].concat());
    assert_eq!(lists["My iPod"], titles);
    assert_eq!(lists["From the server"], ["Track 2", "Track 1"]);
    assert_eq!(lists["Mine"], ["Three", "Été", "Three"]);
    assert!(
        !bench.exists("Music") && !bench.exists("Lists"),
        "nothing outside of its folders"
    );
    assert!(bench.exists("iPod_Control/Music/F01"));

    // Nothing to do: nothing is written.
    let before = std::fs::read(bench.path().join(DATABASE)).unwrap();
    let mut same = again(&manifest);
    assert!(same.adds.is_empty() && same.deletes.is_empty(), "{same:?}");
    same.playlists = delta(vec![], &["2", "1"]).playlists;
    assert!(bench.sync(same).await.unwrap().is_empty());
    assert_eq!(std::fs::read(bench.path().join(DATABASE)).unwrap(), before);

    // Another mode: the files move, and the library is as iTunes left it.
    bench
        .devices
        .update_manifest(|manifest| manifest.mode = DeviceMode::Default)
        .await
        .unwrap();
    // The library cannot be changed at first: what is left in it is not forgotten.
    let library = std::fs::read(bench.path().join(DATABASE)).unwrap();
    put(&bench.path(), DATABASE, b"damaged");
    let errors = bench.sync(again(&bench.manifest().await)).await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let known = bench.manifest().await;
    assert!(
        known
            .synced_items
            .iter()
            .all(|item| item.local_path.starts_with("Music/"))
    );
    assert_eq!(known.playlists.len(), 1);
    put(&bench.path(), DATABASE, &library);
    assert!(apple_sync::is_needed(&bench.path(), &known));
    let mut moved = again(&known);
    assert!(moved.adds.is_empty() && moved.deletes.is_empty());
    moved.playlists = delta(vec![], &["2", "1"]).playlists;
    let errors = bench.sync(moved).await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(!apple_sync::is_needed(
        &bench.path(),
        &bench.manifest().await
    ));
    let (titles, lists) = bench.library();
    assert_eq!(titles, itunes);
    assert!(!lists.contains_key("From the server"));
    assert!(
        bench.exists("Music/Artist/Album/1-00 Track 1.wav")
            && bench.exists("Lists/From the server.m3u")
    );
    assert!(
        manifest
            .synced_items
            .iter()
            .all(|item| !bench.exists(&item.local_path))
    );
    assert!(
        bench.exists("iPod_Control/Music/F01") && bench.exists("iPod_Control/Music/F00/T1.mp3")
    );

    // And back.
    bench
        .devices
        .update_manifest(|manifest| manifest.mode = DeviceMode::Apple)
        .await
        .unwrap();
    let mut back = again(&bench.manifest().await);
    back.playlists = delta(vec![], &["2", "1"]).playlists;
    let errors = bench.sync(back).await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(bench.library().1["From the server"], ["Track 2", "Track 1"]);
    assert!(!bench.exists("Lists/From the server.m3u") && !bench.exists("Music/Artist"));
}

#[tokio::test]
async fn the_whole_device_as_music_folder_does_not_keep_files_named_for_the_ipod() {
    let mut bench = bench(DeviceMode::Apple).await;
    bench
        .devices
        .update_manifest(|manifest| manifest.managed_paths.clear())
        .await
        .unwrap();
    let adds = vec![bench.serve("1").await];
    assert!(bench.sync(delta(adds, &[])).await.unwrap().is_empty());
    bench
        .devices
        .update_manifest(|manifest| manifest.mode = DeviceMode::Default)
        .await
        .unwrap();
    let errors = bench.sync(again(&bench.manifest().await)).await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        bench.manifest().await.synced_items[0].local_path,
        "Artist/Album/1-00 Track 1.wav"
    );
    assert!(
        bench.exists("iPod_Control/Music/F01"),
        "empty folders of the iPod stay"
    );
}

#[tokio::test]
async fn a_sync_that_was_cut_off_is_completed() {
    let mut bench = bench(DeviceMode::Apple).await;
    let first = bench.serve("1").await;
    // The second is missing from the server, which ends the sync.
    let missing = add_item_with_provider_format("missing", "wav", "audio/wav", 4);
    let errors = bench
        .sync(delta(vec![first.clone()], &["1"]))
        .await
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let lists = bench.library().1;
    let second = bench.serve("2").await;
    assert!(
        !bench
            .sync(delta(vec![second, missing], &["2"]))
            .await
            .unwrap()
            .is_empty()
    );
    let (titles, after) = bench.library();
    let synced = bench.manifest().await.synced_items.len();
    assert_eq!(titles.len(), 3 + synced, "what arrived plays");
    assert_eq!(
        after["From the server"], lists["From the server"],
        "playlists wait for a complete sync"
    );

    // As if the iPod was pulled out before its library was written.
    put(&bench.path(), DATABASE, &written(&database()));
    let manifest = bench.manifest().await;
    assert!(apple_sync::is_out_of_step(&bench.path(), &manifest).unwrap());
    // And while a file had arrived that the manifest does not know yet.
    let lost = manifest
        .synced_items
        .iter()
        .find(|item| item.jellyfin_id == "1")
        .unwrap()
        .local_path
        .clone();
    bench
        .devices
        .update_manifest(|manifest| manifest.synced_items.retain(|item| item.jellyfin_id != "1"))
        .await
        .unwrap();
    let errors = bench.sync(delta(vec![first], &["1"])).await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let manifest = bench.manifest().await;
    assert!(
        manifest
            .synced_items
            .iter()
            .any(|item| item.local_path == lost)
    );
    assert!(!apple_sync::is_out_of_step(&bench.path(), &manifest).unwrap());
    assert_eq!(bench.library().1["From the server"], ["Track 1"]);
}

#[tokio::test]
async fn nothing_is_transferred_to_an_ipod_whose_library_cannot_be_used() {
    let mut signed = written(&database());
    signed[0x30] = 1;
    // Its SysInfo names a model without a signature.
    for database in [&b"damaged"[..], &signed] {
        let mut bench = bench(DeviceMode::Apple).await;
        put(&bench.path(), DATABASE, database);
        let adds = vec![bench.serve("1").await];
        let error = bench.sync(delta(adds, &[])).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("music library of this iPod"),
            "{error:#}"
        );
        assert!(bench.manifest().await.synced_items.is_empty());
        assert_eq!(
            std::fs::read(bench.path().join(DATABASE)).unwrap(),
            database
        );
    }
}

#[tokio::test]
async fn files_of_itunes_are_neither_taken_over_nor_offered_for_removal() {
    let bench = bench(DeviceMode::Apple).await;
    let (root, io) = (bench.path(), MscBackend::new(bench.path()));
    let ours = format!(
        "iPod_Control/Music/{}",
        apple_sync::file_name(2, &"lost", "mp3")
    );
    put(&root, &ours, b"left over");
    let found = bench.devices.get_discrepancies().await.unwrap().unwrap();
    let orphaned: Vec<_> = found
        .orphaned
        .iter()
        .map(|item| item.local_path.as_str())
        .collect();
    assert_eq!(orphaned, [ours.as_str()]);

    bench
        .devices
        .update_manifest(|manifest| manifest.reconcile_before_sync = true)
        .await
        .unwrap();
    // It would be examined, and fail for not being audio, if it was looked at.
    let (_sound, _, _) = crate::device_music_scan::tests::fixture().await;
    let mut wanted = delta(
        vec![add_item_with_provider_format("1", "flac", "audio/flac", 4)],
        &[],
    );
    let manifest = bench.manifest().await;
    crate::device_music_scan::reconcile(&mut wanted, &manifest, &io, None, None)
        .await
        .unwrap();
    assert_eq!((wanted.adds.len(), wanted.id_changes.len()), (1, 0));
}

/// The server answers for the album of all tracks, and has this picture.
async fn cover(bench: &mut Bench, level: Option<u8>) -> Vec<mockito::Mock> {
    use mockito::Matcher::UrlEncoded;
    let album = serde_json::json!({"subsonic-response": {"status": "ok", "version": "1.16.1",
        "album": {"id": "album1", "name": "Album", "coverArt": "cover1", "song": []}}});
    let album = bench
        .server
        .mock("GET", "/rest/getAlbum.view")
        .match_query(UrlEncoded("id".into(), "album1".into()))
        .with_header("content-type", "application/json")
        .with_body(album.to_string())
        .expect(1)
        .create_async()
        .await;
    let picture = bench
        .server
        .mock("GET", "/rest/getCoverArt.view")
        .match_query(UrlEncoded("id".into(), "cover1".into()));
    let picture = match level {
        Some(level) => {
            let pixels = ::image::RgbImage::from_pixel(300, 300, ::image::Rgb([level; 3]));
            let mut bytes = std::io::Cursor::new(Vec::new());
            let format = ::image::ImageFormat::Png;
            pixels.write_to(&mut bytes, format).unwrap();
            picture
                .with_header("content-type", "image/png")
                .with_body(bytes.into_inner())
        }
        None => picture.with_status(500),
    };
    vec![album, picture.expect(1).create_async().await]
}

fn covered(bench: &Bench) -> usize {
    let bytes = std::fs::read(bench.path().join(DATABASE)).unwrap();
    let database = rpodlib::ItunesDb::parse(&bytes).unwrap();
    database
        .tracks
        .iter()
        .filter(|track| track.has_thumbnails())
        .count()
}

#[tokio::test]
async fn covers_come_with_the_music_and_to_what_was_synced_before() {
    let mut bench = bench(DeviceMode::Apple).await;
    let adds = vec![bench.serve("1").await, bench.serve("2").await];
    // The server fails to give it: the music arrives all the same.
    let failing = cover(&mut bench, None).await;
    let errors = bench.sync(delta(adds, &["1"])).await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    for mock in &failing {
        mock.assert_async().await;
        mock.remove_async().await;
    }
    assert_eq!((bench.library().0.len(), covered(&bench)), (5, 0));

    // With nothing to transfer, they still get it. An album is asked for once.
    let working = cover(&mut bench, Some(90)).await;
    let mut same = again(&bench.manifest().await);
    assert!(same.adds.is_empty() && same.deletes.is_empty());
    same.playlists = delta(vec![], &["1"]).playlists;
    assert!(bench.sync(same.clone()).await.unwrap().is_empty());
    for mock in &working {
        mock.assert_async().await;
    }
    assert_eq!(covered(&bench), 2);
    assert!(bench.exists("iPod_Control/Artwork/F1029_1.ithmb"));
    // And then neither ask nor write.
    let before = std::fs::read(bench.path().join(DATABASE)).unwrap();
    assert!(bench.sync(same).await.unwrap().is_empty());
    for mock in &working {
        mock.assert_async().await;
    }
    assert_eq!(std::fs::read(bench.path().join(DATABASE)).unwrap(), before);

    // In another mode, nothing of this stays.
    bench
        .devices
        .update_manifest(|manifest| manifest.mode = DeviceMode::Default)
        .await
        .unwrap();
    let errors = bench.sync(again(&bench.manifest().await)).await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(covered(&bench), 0);
    assert!(!bench.exists("iPod_Control/iTunes/hifimule-covers"));
    assert!(!bench.exists("iPod_Control/Artwork/F1029_1.ithmb"));
}
