//! Covers inside the audio files of a sync. Nothing here makes a track fail.
use super::*;
use crate::covers::{embedded, picture};
use crate::device::MediaRole;
use crate::providers::ProviderError;
use tokio::sync::OnceCell;

/// Nothing found, or what went wrong, is remembered like a cover.
type Found = std::result::Result<Option<Arc<Vec<u8>>>, String>;

/// Server, and what the cover belongs to: an album, a track or the cover itself.
type Key = (Option<String>, &'static str, String);

/// The covers of one sync.
pub(super) struct Covers {
    max: u32,
    /// How long the server may take for one answer.
    patience: Duration,
    found: Mutex<HashMap<Key, Arc<OnceCell<Found>>>>,
    reported: Mutex<HashSet<Key>>,
}

/// An audio file that is ready to be written to the device.
pub(super) struct Staged<'a> {
    pub path: &'a Path,
    pub size: u64,
    /// The size of all the files made from this item.
    pub total: u64,
    pub item: &'a SyncAddItem,
    /// Only converted files are given a cover when they have none.
    pub converted: bool,
}

impl Covers {
    pub fn new(max: u32) -> Self {
        Self {
            max,
            patience: Duration::from_secs(30),
            found: Default::default(),
            reported: Default::default(),
        }
    }

    pub fn max(&self) -> u32 {
        self.max
    }

    fn key(item: &SyncAddItem) -> Key {
        let (kind, id) = match &item.provider_album_id {
            Some(album) => ("album", album),
            None => ("track", &item.jellyfin_id),
        };
        (item.server_id.clone(), kind, id.clone())
    }

    /// Ok(None): the server has none. Each cover is asked for once in a sync, even after a failure.
    pub async fn ask_server(
        &self,
        provider: &dyn MediaProvider,
        item: &SyncAddItem,
    ) -> std::result::Result<Option<Arc<Vec<u8>>>, String> {
        let max = self.max;
        let named = |cover: String| {
            let key = (item.server_id.clone(), "cover", cover.clone());
            self.once(key, async move { download(provider, &cover, max).await })
        };
        let own = own_cover(item);
        // An episode may have its own.
        if item.media_role != MediaRole::Music
            && let Some(cover) = own
        {
            return named(cover).await;
        }
        if item.media_role == MediaRole::Podcast {
            let find = podcast_cover(provider, item, max);
            return self.once(Self::key(item), find).await;
        }
        let track = || (item.server_id.clone(), "track", item.jellyfin_id.clone());
        // Some plans carry neither.
        let Some(album) = &item.provider_album_id else {
            let find = async {
                let song = provider.get_song(&item.jellyfin_id).await;
                let song = song.map_err(unknown)?;
                if let Some(album) = song.album_id
                    && let Some(cover) = album_cover(provider, &album, max).await?
                {
                    return Ok(Some(cover));
                }
                match own.clone().or(song.cover_art_id) {
                    Some(cover) => download(provider, &cover, max).await,
                    None => Ok(None),
                }
            };
            return self.once(track(), find).await;
        };
        let find = album_cover(provider, album, max);
        if let Some(cover) = self.once(Self::key(item), find).await? {
            return Ok(Some(cover));
        }
        // Not kept for the album: other tracks may have another.
        if let Some(cover) = own {
            return named(cover).await;
        }
        if item.artwork.is_some() {
            return Ok(None);
        }
        let find = async {
            let song = provider.get_song(&item.jellyfin_id).await;
            match song.map_err(unknown)?.cover_art_id {
                Some(cover) => download(provider, &cover, max).await,
                None => Ok(None),
            }
        };
        self.once(track(), find).await
    }

    /// `find` gives the picture as the server has it. It is made smaller here.
    async fn once(&self, key: Key, find: impl Future<Output = Result<Option<Vec<u8>>>>) -> Found {
        let cell = {
            let mut found = self.found.lock().unwrap_or_else(|p| p.into_inner());
            Arc::clone(found.entry(key).or_default())
        };
        let found = cell.get_or_init(|| async {
            let asked = tokio::time::timeout(self.patience, find).await;
            let Some(bytes) = asked
                .unwrap_or_else(|_| Err(anyhow::anyhow!("The server did not answer in time")))
                .map_err(|error| error.to_string())?
            else {
                return Ok(None);
            };
            // Apart from the wait above: other pictures may have to be finished first.
            let max = self.max;
            let small = tokio::task::spawn_blocking(move || picture::jpeg(&bytes, max)).await;
            match small {
                Ok(Ok(small)) => Ok(Some(Arc::new(small))),
                _ => Err("The server's cover cannot be used".into()),
            }
        });
        found.await.clone()
    }

    /// The server did not give a cover. None if this album was already warned about.
    fn warning(&self, item: &SyncAddItem, problem: &str) -> Option<String> {
        let mut reported = self.reported.lock().unwrap_or_else(|p| p.into_inner());
        reported.insert(Self::key(item)).then(|| {
            format!(
                "{}. Other tracks of this album may be affected.",
                about(item, problem)
            )
        })
    }

    /// Finishes what was made from one item: a file, or one for each chapter of a book.
    pub async fn finish_converted(
        &self,
        track: &mut StagedTrack,
        provider: &dyn MediaProvider,
        operations: &SyncOperationManager,
        operation: &str,
    ) -> Vec<String> {
        let mut warnings = Vec::new();
        for index in 0..track.chapters.len().max(1) {
            let (path, size) = match track.chapters.get(index) {
                Some(chapter) => (chapter.path.to_path_buf(), chapter.size),
                None => (track.staged_path.clone(), track.staged_size),
            };
            let file = Staged {
                path: &path,
                size,
                total: track.staged_size,
                item: &track.add_item,
                converted: true,
            };
            let permit = &mut track._byte_permit;
            let (changed, warning) = self
                .finish(file, provider, permit, operations, operation)
                .await;
            warnings.extend(warning);
            track.staged_size = track.staged_size - size + changed;
            if let Some(chapter) = track.chapters.get_mut(index) {
                chapter.size = changed;
            }
            track._byte_permit.shrink_to(track.staged_size);
        }
        warnings
    }

    /// Reduces the covers of a file, and gives a converted one the server's if it has none.
    /// Returns the file's final size. Never an error: what is wrong with the file goes to the
    /// log only, since the track is complete without it. A failing server becomes a warning.
    pub async fn finish(
        &self,
        file: Staged<'_>,
        provider: &dyn MediaProvider,
        permit: &mut StagedBytePermit,
        operations: &SyncOperationManager,
        operation: &str,
    ) -> (u64, Option<String>) {
        let log = |problem: &str| log(file.item, problem);
        let (path, max) = (file.path.to_path_buf(), self.max);
        let inspected = tokio::task::spawn_blocking(move || embedded::inspect(&path, max)).await;
        let pictures = match inspected {
            Ok(Ok(Some(pictures))) => pictures,
            Ok(Ok(None)) => return (file.size, None),
            Ok(Err(error)) => {
                log(&format!("not read: {error:#}"));
                return (file.size, None);
            }
            Err(_) => {
                log("not read");
                return (file.size, None);
            }
        };
        let kept = "kept as it is, because it is damaged, too large or of an unknown type";
        if pictures.unreadable > 0 {
            log(kept);
        }
        let (mut added, mut warning) = (None, None);
        if file.converted && pictures.total == 0 {
            let found = tokio::select! {
                found = self.ask_server(provider, file.item) => found,
                _ = wait_for_operation_cancellation(operations, operation) => return (file.size, None),
            };
            match found {
                Ok(cover) => added = cover,
                Err(error) => warning = self.warning(file.item, &format!("not added: {error}")),
            }
        }
        if pictures.too_big == 0 && added.is_none() {
            return (file.size, warning);
        }
        if pictures.old_tag {
            log("left as it is, because its tag is an ID3v2.2, which cannot be written");
            return (file.size, warning);
        }
        let more = added.as_ref().map_or(0, |cover| 2 * cover.len() as u64);
        let room = file
            .total
            .saturating_add(file.size)
            .saturating_add(more + 64 * 1024);
        if permit
            .reserve_total(room, operations, operation)
            .await
            .is_err()
        {
            if operations.is_cancelled(operation).await {
                return (file.size, None);
            }
            log("left as it is, because there is no room for a temporary copy");
            return (file.size, warning);
        }
        let path = file.path.to_path_buf();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        let mut work = tokio::task::spawn_blocking(move || -> Result<(u64, usize)> {
            let copy = path.with_extension("cover");
            let cover = added.as_ref().map(|cover| cover.as_slice());
            let unreadable = embedded::rewrite(&path, &copy, max, cover, &stop)?;
            let size = copy.metadata()?.len();
            if let Err(error) = std::fs::rename(&copy, &path) {
                let _ = std::fs::remove_file(&copy);
                return Err(error.into());
            }
            Ok((size, unreadable))
        });
        // Always joined: the copy and its reservation must not outlive this call.
        let written = tokio::select! {
            written = &mut work => written,
            _ = wait_for_operation_cancellation(operations, operation) => {
                cancelled.store(true, Ordering::Relaxed);
                work.await
            }
        };
        match written {
            Ok(Ok((size, unreadable))) => {
                if unreadable > 0 {
                    log(kept);
                }
                (size, warning)
            }
            _ if cancelled.load(Ordering::Relaxed) => (file.size, None),
            Ok(Err(error)) => {
                log(&format!(
                    "left as it is, because it cannot be changed safely: {error:#}"
                ));
                (file.size, warning)
            }
            Err(_) => {
                log("left as it is");
                (file.size, warning)
            }
        }
    }
}

fn about(item: &SyncAddItem, problem: &str) -> String {
    let album = item.album.as_deref().unwrap_or_default();
    format!("[Sync] Cover of '{}' ({album}): {problem}", item.name)
}

/// For what is wrong with a file, and need not be told at the end of the sync.
pub(super) fn log(item: &SyncAddItem, problem: &str) {
    crate::daemon_log!("{}", about(item, problem));
}

fn own_cover(item: &SyncAddItem) -> Option<String> {
    item.artwork.as_ref().and_then(|art| art.cover_id.clone())
}

fn unknown(error: ProviderError) -> anyhow::Error {
    anyhow::anyhow!(
        "The server did not say which cover to use ({})",
        why(&error)
    )
}

async fn podcast_cover(
    provider: &dyn MediaProvider,
    item: &SyncAddItem,
    max: u32,
) -> Result<Option<Vec<u8>>> {
    let show = match &item.provider_album_id {
        Some(show) => show.clone(),
        None => {
            let episode = provider.get_podcast_episode(&item.jellyfin_id).await;
            episode.map_err(unknown)?.show_id
        }
    };
    let show = provider.get_podcast_show(&show).await.map_err(unknown)?;
    match show.show.cover_art_id {
        Some(cover) => download(provider, &cover, max).await,
        None => Ok(None),
    }
}

async fn album_cover(
    provider: &dyn MediaProvider,
    album: &str,
    max: u32,
) -> Result<Option<Vec<u8>>> {
    match provider.get_album(album).await {
        Ok(album) => match album.album.cover_art_id {
            Some(cover) => download(provider, &cover, max).await,
            None => Ok(None),
        },
        Err(ProviderError::NotFound { .. }) => Ok(None),
        Err(error) => Err(unknown(error)),
    }
}

/// Ok(None): the server named a cover that it does not have.
pub(super) async fn download(
    provider: &dyn MediaProvider,
    cover: &str,
    max: u32,
) -> Result<Option<Vec<u8>>> {
    let response = match provider.fetch_cover_art_sized(cover, max).await {
        Ok(response) if response.status() == reqwest::StatusCode::NOT_FOUND => return Ok(None),
        Ok(response) => response,
        Err(
            ProviderError::NotFound { .. }
            | ProviderError::Http {
                status: Some(404), ..
            },
        ) => return Ok(None),
        Err(error) => anyhow::bail!("The cover could not be downloaded ({})", why(&error)),
    };
    picture::read_limited(response).await.map(Some)
}

/// The cause in a few words: a whole message could hold an address.
fn why(error: &ProviderError) -> String {
    match error {
        ProviderError::Http {
            status: Some(status),
            ..
        } => format!("status {status}"),
        ProviderError::Http { .. } => "no answer".into(),
        ProviderError::Auth(_) | ProviderError::Forbidden => "not allowed".into(),
        ProviderError::NotFound { .. } => "not found".into(),
        _ => "unexpected answer".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{
        add_item_with_provider_format, execute_test_provider_sync,
        provider_staging_dirs_for_operation, setup_provider_sync_device, subsonic_provider,
        unique_operation_id,
    };
    use super::*;
    use crate::covers::embedded::tests::{image, tagged};
    use ::image::ImageFormat::Png;
    use mockito::{Matcher, Mock, ServerGuard};
    use serde_json::{Value, json};

    async fn mock(
        server: &mut ServerGuard,
        path: &str,
        id: &str,
        body: Value,
        hits: usize,
    ) -> Mock {
        let key = if path == "getSong" { "song" } else { "album" };
        let mut answer = json!({"status": "ok", "version": "1.16.1"});
        answer[key] = body;
        server
            .mock("GET", format!("/rest/{path}.view").as_str())
            .match_query(Matcher::UrlEncoded("id".into(), id.into()))
            .with_header("content-type", "application/json")
            .with_body(json!({"subsonic-response": answer}).to_string())
            .expect(hits)
            .create_async()
            .await
    }

    async fn album(server: &mut ServerGuard, cover: Option<&str>, hits: usize) -> Mock {
        let body = json!({"id": "album1", "name": "Album", "coverArt": cover, "song": []});
        mock(server, "getAlbum", "album1", body, hits).await
    }

    async fn song(server: &mut ServerGuard, id: &str, album: Option<&str>, hits: usize) -> Mock {
        let body = json!({"id": id, "title": "Song", "albumId": album, "coverArt": "song-art"});
        mock(server, "getSong", id, body, hits).await
    }

    async fn art(server: &mut ServerGuard, id: &str, status: usize, hits: usize) -> Mock {
        server
            .mock("GET", "/rest/getCoverArt.view")
            .match_query(Matcher::UrlEncoded("id".into(), id.into()))
            .with_status(status)
            .with_body(image(300, 300, Png))
            .expect(hits)
            .create_async()
            .await
    }

    fn item(id: &str) -> SyncAddItem {
        add_item_with_provider_format(id, "mp3", "audio/mpeg", 1)
    }

    fn size(bytes: &[u8]) -> (u32, u32) {
        let image = ::image::load_from_memory(bytes).unwrap();
        (image.width(), image.height())
    }

    #[tokio::test]
    async fn one_download_serves_an_album() {
        let mut server = mockito::Server::new_async().await;
        let lookup = album(&mut server, Some("art"), 1).await;
        let download = art(&mut server, "art", 200, 1).await;
        let provider = subsonic_provider(server.url());
        let covers = Covers::new(128);
        let (a, b, c) = (item("a"), item("b"), item("c"));
        let found = tokio::join!(
            covers.ask_server(provider.as_ref(), &a),
            covers.ask_server(provider.as_ref(), &b),
            covers.ask_server(provider.as_ref(), &c),
        );
        for cover in [found.0, found.1, found.2] {
            assert_eq!(size(&cover.unwrap().unwrap()), (128, 128));
        }
        lookup.assert_async().await;
        download.assert_async().await;
    }

    #[tokio::test]
    async fn finds_the_cover_without_an_id() {
        let mut server = mockito::Server::new_async().await;
        let lookup = album(&mut server, Some("art"), 1).await;
        let _track = song(&mut server, "a", Some("album1"), 1).await;
        let download = art(&mut server, "art", 200, 1).await;
        let mut item = item("a");
        item.provider_album_id = None;
        let provider = subsonic_provider(server.url());
        let found = Covers::new(128).ask_server(provider.as_ref(), &item).await;
        assert!(found.unwrap().is_some());
        lookup.assert_async().await;
        download.assert_async().await;
    }

    #[tokio::test]
    async fn falls_back_to_the_track() {
        for (known, missing) in [(true, false), (false, false), (true, true)] {
            let mut server = mockito::Server::new_async().await;
            // Some servers name a cover that they do not have.
            let _lookup = album(&mut server, missing.then_some("gone"), 1).await;
            let _gone = art(&mut server, "gone", 404, usize::from(missing)).await;
            let _track = song(&mut server, "a", Some("album1"), 1).await;
            let download = art(&mut server, "song-art", 200, 1).await;
            let mut item = item("a");
            item.artwork = known.then(|| artwork::TrackArtwork {
                artist_id: None,
                cover_id: Some("song-art".into()),
            });
            let provider = subsonic_provider(server.url());
            let found = Covers::new(128).ask_server(provider.as_ref(), &item).await;
            assert!(found.unwrap().is_some());
            download.assert_async().await;
        }
    }

    #[tokio::test]
    async fn tracks_of_an_album_without_a_cover_keep_their_own() {
        for known in [true, false] {
            let mut server = mockito::Server::new_async().await;
            let lookup = album(&mut server, None, 1).await;
            let mut mocks = vec![lookup];
            let provider = subsonic_provider(server.url());
            let covers = Covers::new(128);
            for (id, side) in [("a", 40), ("b", 50)] {
                let body = json!({"id": id, "title": "Song", "albumId": "album1", "coverArt": id});
                mocks.push(mock(&mut server, "getSong", id, body, usize::from(!known)).await);
                let picture = server
                    .mock("GET", "/rest/getCoverArt.view")
                    .match_query(Matcher::UrlEncoded("id".into(), id.into()))
                    .with_body(image(side, side, Png))
                    .expect(1);
                mocks.push(picture.create_async().await);
                let mut item = item(id);
                item.artwork = known.then(|| artwork::TrackArtwork {
                    artist_id: None,
                    cover_id: Some(id.into()),
                });
                // A book in parts asks again for the same track.
                for _ in 0..2 {
                    let found = covers.ask_server(provider.as_ref(), &item).await;
                    assert_eq!(size(&found.unwrap().unwrap()), (side, side));
                }
            }
            for mock in mocks {
                mock.assert_async().await;
            }
        }
    }

    #[tokio::test]
    async fn a_busy_computer_is_not_a_slow_server() {
        let mut server = mockito::Server::new_async().await;
        let _lookup = album(&mut server, Some("art"), 1).await;
        let _art = art(&mut server, "art", 200, 1).await;
        let provider = subsonic_provider(server.url());
        let mut covers = Covers::new(128);
        covers.patience = Duration::from_millis(1500);
        let (held, ready) = std::sync::mpsc::channel();
        let busy = std::thread::spawn(move || {
            let _one = picture::DECODING.lock();
            held.send(()).unwrap();
            std::thread::sleep(Duration::from_secs(2));
        });
        ready.recv().unwrap();
        let found = covers.ask_server(provider.as_ref(), &item("a")).await;
        assert!(found.unwrap().is_some());
        busy.join().unwrap();
    }

    #[tokio::test]
    async fn files_that_cannot_be_changed_do_not_warn() {
        let mut server = mockito::Server::new_async().await;
        let bytes = mp3("mp3-v22", &image(600, 600, Png));
        let _download = audio(&mut server, "download", &bytes, "audio/mpeg").await;
        let mut adds = vec![item("a"), item("b")];
        adds[1].provider_album_id = Some("album2".into());
        let synced = sync(&server, adds, (Some(128), None), false).await;
        assert!(synced.file(0) == bytes && synced.file(1) == bytes);
        assert!(synced.warnings.is_empty(), "{:?}", synced.warnings);
    }

    #[tokio::test]
    async fn a_picture_left_out_by_the_encoder_does_not_warn() {
        let mut broken = image(600, 600, Png);
        broken.truncate(1024);
        broken.resize(17 * 1024 * 1024, 0);
        let mut server = mockito::Server::new_async().await;
        let bytes = mp3("mp3-v24", &broken);
        let _original = audio(&mut server, "download", &bytes, "audio/mpeg").await;
        let _lookup = album(&mut server, Some("art"), 1).await;
        let _art = art(&mut server, "art", 200, 1).await;
        let synced = sync(&server, vec![item("a")], (None, Some(converting())), true).await;
        assert_eq!(synced.cover(0), Some((128, 128)));
        assert!(synced.warnings.is_empty(), "{:?}", synced.warnings);
    }

    #[tokio::test]
    async fn cancelling_stops_a_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = tagged(dir.path(), "mp3-v24", &image(600, 600, Png));
        let before = std::fs::read(&path).unwrap();
        let size = before.len() as u64;
        let operations = SyncOperationManager::new();
        operations.create_operation("stop".into(), 1).await;
        let limiter = Arc::new(StagedByteLimiter::new(3 * size));
        let (mut permit, _) = limiter.acquire(size, &operations, "stop").await.unwrap();
        let (held, ready) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let busy = std::thread::spawn(move || {
            let _one = picture::DECODING.lock();
            held.send(()).unwrap();
            released.recv().unwrap();
        });
        ready.recv().unwrap();
        let (provider, item) = (subsonic_provider("http://127.0.0.1:9".into()), item("a"));
        let covers = Covers::new(128);
        let file = Staged {
            path: &path,
            size,
            total: size,
            item: &item,
            converted: false,
        };
        let work = covers.finish(file, provider.as_ref(), &mut permit, &operations, "stop");
        let cancel = async {
            let copy = path.with_extension("cover");
            let begun = async {
                while !copy.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let begun = tokio::time::timeout(Duration::from_secs(5), begun).await;
            operations.request_cancel("stop").await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            release.send(()).unwrap();
            begun.expect("the rewrite did not begin");
        };
        let ((after, warning), ()) = tokio::join!(work, cancel);
        assert_eq!((after, warning), (size, None));
        assert!(std::fs::read(&path).unwrap() == before);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        busy.join().unwrap();
    }

    #[tokio::test]
    async fn podcasts_and_books_use_their_own_cover() {
        let mut server = mockito::Server::new_async().await;
        let lookup = album(&mut server, Some("book-art"), 1).await;
        let own = art(&mut server, "own-art", 200, 1).await;
        let book = art(&mut server, "book-art", 200, 1).await;
        let provider = subsonic_provider(server.url());
        let covers = Covers::new(128);
        for role in [MediaRole::Podcast, MediaRole::Audiobook] {
            let mut item = item("a");
            item.media_role = role;
            item.artwork = Some(artwork::TrackArtwork {
                artist_id: None,
                cover_id: Some("own-art".into()),
            });
            let found = covers.ask_server(provider.as_ref(), &item).await;
            assert!(found.unwrap().is_some());
        }
        let mut item = item("b");
        item.media_role = MediaRole::Audiobook;
        let found = covers.ask_server(provider.as_ref(), &item).await;
        assert!(found.unwrap().is_some());
        for mock in [lookup, own, book] {
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn failures_are_remembered() {
        let mut server = mockito::Server::new_async().await;
        let _lookup = album(&mut server, Some("art"), 1).await;
        let download = art(&mut server, "art", 500, 1).await;
        let provider = subsonic_provider(server.url());
        let covers = Covers::new(128);
        for id in ["a", "b"] {
            assert!(
                covers
                    .ask_server(provider.as_ref(), &item(id))
                    .await
                    .is_err()
            );
        }
        download.assert_async().await;
        let mut server = mockito::Server::new_async().await;
        let lookup = album(&mut server, None, 1).await;
        let provider = subsonic_provider(server.url());
        let covers = Covers::new(128);
        let mut item = item("a");
        item.artwork = Some(Default::default());
        for _ in 0..2 {
            let found = covers.ask_server(provider.as_ref(), &item).await;
            assert!(found.unwrap().is_none());
        }
        lookup.assert_async().await;
    }

    struct Synced {
        root: tempfile::TempDir,
        devices: Arc<crate::device::DeviceManager>,
        items: Vec<crate::device::SyncedItem>,
        warnings: Vec<String>,
        operation: String,
    }

    impl Synced {
        fn file(&self, index: usize) -> Vec<u8> {
            let item = &self.items[index];
            let bytes = std::fs::read(self.root.path().join(&item.local_path)).unwrap();
            assert_eq!(item.size_bytes, bytes.len() as u64);
            bytes
        }

        fn cover(&self, index: usize) -> Option<(u32, u32)> {
            let tag = id3::Tag::read_from2(std::io::Cursor::new(self.file(index))).ok()?;
            tag.pictures().next().map(|picture| size(&picture.data))
        }
    }

    fn converting() -> Value {
        json!({"DirectPlayProfiles": [], "MaxStreamingBitrate": 128000,
            "TranscodingProfiles": [{"Type": "Audio", "Container": "mp3", "AudioCodec": "mp3"}]})
    }

    /// `profile`: the cover size set in the device's profile, and what it converts.
    async fn sync(
        server: &ServerGuard,
        adds: Vec<SyncAddItem>,
        profile: (Option<u32>, Option<Value>),
        local: bool,
    ) -> Synced {
        let root = tempfile::tempdir().unwrap();
        let profiles = tempfile::tempdir().unwrap();
        let path = profiles.path().join("profiles.json");
        write_profile(&path, &profile);
        let (devices, io) = setup_provider_sync_device(root.path()).await;
        devices
            .update_manifest(|m| m.transcoding_profile_id = Some("mine".into()))
            .await
            .unwrap();
        let operations = Arc::new(SyncOperationManager::new());
        let operation = unique_operation_id("covers");
        operations
            .create_operation(operation.clone(), adds.len())
            .await;
        let delta = SyncDelta {
            provenance_updates: HashMap::new(),
            blocked: vec![],
            adds,
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };
        let source = ProviderSyncSource {
            local_encoding_servers: local.then(String::new).into_iter().collect(),
            provider: subsonic_provider(server.url()),
            transcoding_profile: profile.1,
            providers_by_server: HashMap::new(),
        };
        let (items, errors) = crate::paths::TEST_DEVICE_PROFILES_PATH
            .scope(
                path,
                execute_test_provider_sync(
                    &delta,
                    root.path(),
                    source,
                    operations.clone(),
                    operation.clone(),
                    devices.clone(),
                    io,
                ),
            )
            .await
            .unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        let warnings = operations.warning_details(&operation, 0).unwrap().0;
        assert!(provider_staging_dirs_for_operation(&operation).is_empty());
        Synced {
            root,
            devices,
            items,
            warnings,
            operation,
        }
    }

    fn write_profile(path: &Path, (size, converts): &(Option<u32>, Option<Value>)) {
        let mut profile = json!({"id": "mine", "name": "Mine", "description": ""});
        if let Some(size) = size {
            profile["embeddedCoverMaxSize"] = json!(size);
        }
        if let Some(converts) = converts {
            profile["deviceProfile"] = converts.clone();
        }
        std::fs::write(path, json!({"profiles": [profile]}).to_string()).unwrap();
    }

    /// An audio file served to every track.
    async fn audio(server: &mut ServerGuard, path: &str, bytes: &[u8], mime: &str) -> Mock {
        server
            .mock("GET", format!("/rest/{path}.view").as_str())
            .match_query(Matcher::Any)
            .with_header("content-type", mime)
            .with_body(bytes)
            .create_async()
            .await
    }

    fn mp3(kind: &str, cover: &[u8]) -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::read(tagged(dir.path(), kind, cover)).unwrap()
    }

    fn flac(id: &str) -> SyncAddItem {
        add_item_with_provider_format(id, "flac", "audio/flac", 1)
    }

    fn bare_flac() -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::read(tagged(dir.path(), "flac", &[])).unwrap()
    }

    #[tokio::test]
    async fn a_copied_track_gets_a_smaller_cover() {
        let mut server = mockito::Server::new_async().await;
        let bytes = mp3("mp3-v24", &image(600, 600, Png));
        let _download = audio(&mut server, "download", &bytes, "audio/mpeg").await;
        let synced = sync(&server, vec![item("a")], (Some(128), None), false).await;
        assert_eq!(synced.cover(0), Some((128, 128)));
        assert!(synced.warnings.is_empty(), "{:?}", synced.warnings);
    }

    #[tokio::test]
    async fn a_copied_track_without_a_cover_stays_so() {
        let small = image(100, 100, Png);
        let large = image(600, 600, Png);
        for (cover, size) in [(&[][..], 128), (&small, 128), (&large, 0)] {
            let mut server = mockito::Server::new_async().await;
            let bytes = mp3("mp3-v24", cover);
            let _download = audio(&mut server, "download", &bytes, "audio/mpeg").await;
            let lookup = album(&mut server, Some("art"), 0).await;
            let synced = sync(&server, vec![item("a")], (Some(size), None), false).await;
            assert!(synced.file(0) == bytes);
            assert!(synced.warnings.is_empty(), "{:?}", synced.warnings);
            lookup.assert_async().await;
        }
    }

    #[tokio::test]
    async fn converted_tracks_get_the_server_cover() {
        for local in [false, true] {
            let mut server = mockito::Server::new_async().await;
            let _original = audio(&mut server, "download", &bare_flac(), "audio/flac").await;
            let converted = mp3("mp3-v24", &[]);
            let _converted = audio(&mut server, "stream", &converted, "audio/mpeg").await;
            let _lookup = album(&mut server, Some("art"), 1).await;
            let download = art(&mut server, "art", 200, 1).await;
            let adds = vec![flac("a"), flac("b")];
            let synced = sync(&server, adds, (None, Some(converting())), local).await;
            assert_eq!(synced.items.len(), 2);
            for index in 0..2 {
                assert_eq!(
                    synced.cover(index),
                    Some((128, 128)),
                    "local={local} {:?}",
                    synced.warnings
                );
            }
            assert!(synced.warnings.is_empty(), "{:?}", synced.warnings);
            download.assert_async().await;
        }
    }

    #[tokio::test]
    async fn every_file_of_a_split_book_gets_the_cover() {
        let mut server = mockito::Server::new_async().await;
        let lookup = album(&mut server, Some("art"), 1).await;
        let download = art(&mut server, "art", 200, 1).await;
        let provider = subsonic_provider(server.url());
        let operations = SyncOperationManager::new();
        operations.create_operation("book".into(), 1).await;
        let dir = tempfile::tempdir().unwrap();
        let chapters: Vec<_> = (0..3)
            .map(|index| {
                let path = dir.path().join(format!("chapter-{index}"));
                std::fs::rename(tagged(dir.path(), "mp3-v24", &[]), &path).unwrap();
                crate::transcoding::local::EncodedChapter {
                    size: path.metadata().unwrap().len(),
                    path: tempfile::TempPath::from_path(path),
                    title: None,
                }
            })
            .collect();
        let size = chapters.iter().map(|chapter| chapter.size).sum();
        let limiter = Arc::new(StagedByteLimiter::new(3 * size));
        let (permit, _) = limiter.acquire(size, &operations, "book").await.unwrap();
        let count = Arc::new(tokio::sync::Semaphore::new(1));
        let mut item = item("a");
        item.media_role = MediaRole::Audiobook;
        let mut track = StagedTrack {
            staged_path: dir.path().join("whole"),
            staged_size: size,
            chapters,
            add_item: item,
            rel_path: String::new(),
            staging_timing: transfer_timing(size, Duration::ZERO),
            original_name: None,
            add_index: 0,
            _count_permit: count.acquire_owned().await.unwrap(),
            _byte_permit: permit,
        };
        let warnings = Covers::new(128)
            .finish_converted(&mut track, provider.as_ref(), &operations, "book")
            .await;
        assert!(warnings.is_empty(), "{warnings:?}");
        for chapter in &track.chapters {
            let tag = id3::Tag::read_from_path(&chapter.path).unwrap();
            let covers: Vec<_> = tag.pictures().map(|p| self::size(&p.data)).collect();
            assert_eq!(covers, [(128, 128)]);
            assert_eq!(chapter.size, chapter.path.metadata().unwrap().len());
        }
        let total: u64 = track.chapters.iter().map(|chapter| chapter.size).sum();
        assert_eq!((track.staged_size, limiter.used()), (total, total));
        lookup.assert_async().await;
        download.assert_async().await;
    }

    #[tokio::test]
    async fn force_and_auto_fill_items_get_it_too() {
        let mut server = mockito::Server::new_async().await;
        let converted = mp3("mp3-v24", &[]);
        let _converted = audio(&mut server, "stream", &converted, "audio/mpeg").await;
        let _lookup = album(&mut server, Some("art"), 1).await;
        let _track = song(&mut server, "a", Some("album1"), 1).await;
        let _download = art(&mut server, "art", 200, 1).await;
        let mut add = flac("a");
        add.provider_album_id = None;
        add.is_auto_fill = true;
        assert!(add.artwork.is_none());
        let synced = sync(&server, vec![add], (None, Some(converting())), false).await;
        assert_eq!(synced.cover(0), Some((128, 128)));
    }

    #[tokio::test]
    async fn only_a_failing_server_warns() {
        let adds = || vec![item("a"), item("b")];
        let broken = mp3("mp3-v24", b"not a picture");
        let refused = mp3("mp3-v22", &image(600, 600, Png));
        for bytes in [broken, refused] {
            let mut server = mockito::Server::new_async().await;
            let _download = audio(&mut server, "download", &bytes, "audio/mpeg").await;
            let synced = sync(&server, adds(), (Some(128), None), false).await;
            assert!(synced.file(0) == bytes && synced.file(1) == bytes);
            assert!(synced.warnings.is_empty(), "{:?}", synced.warnings);
        }
        for local in [false, true] {
            let mut server = mockito::Server::new_async().await;
            let _original = audio(&mut server, "download", &bare_flac(), "audio/flac").await;
            let converted = mp3("mp3-v24", &[]);
            let _converted = audio(&mut server, "stream", &converted, "audio/mpeg").await;
            let _lookup = album(&mut server, Some("art"), 1).await;
            let _art = art(&mut server, "art", 500, 1).await;
            let adds = vec![flac("a"), flac("b")];
            let synced = sync(&server, adds, (None, Some(converting())), local).await;
            assert_eq!((synced.items.len(), synced.cover(0)), (2, None));
            assert_eq!(synced.warnings.len(), 1, "{:?}", synced.warnings);
        }
    }

    #[tokio::test]
    async fn a_picture_the_encoder_cannot_reduce_does_not_warn() {
        let dir = tempfile::tempdir().unwrap();
        let mut broken = image(600, 600, Png);
        broken.truncate(1024);
        let bytes = std::fs::read(tagged(dir.path(), "flac", &broken)).unwrap();
        let mut server = mockito::Server::new_async().await;
        let _original = audio(&mut server, "download", &bytes, "audio/flac").await;
        let adds = vec![flac("a"), flac("b")];
        let synced = sync(&server, adds, (None, Some(converting())), true).await;
        assert_eq!(synced.items.len(), 2);
        assert!(synced.warnings.is_empty(), "{:?}", synced.warnings);
    }

    #[tokio::test]
    async fn no_room_for_a_copy_does_not_warn() {
        let dir = tempfile::tempdir().unwrap();
        let path = tagged(dir.path(), "mp3-v24", &image(600, 600, Png));
        let before = std::fs::read(&path).unwrap();
        let size = before.len() as u64;
        let operations = SyncOperationManager::new();
        operations.create_operation("room".into(), 1).await;
        let provider = subsonic_provider("http://127.0.0.1:9".into());
        for (room, fits) in [(size + 1000, false), (3 * size, true)] {
            let limiter = Arc::new(StagedByteLimiter::new(room));
            let (mut permit, _) = limiter.acquire(size, &operations, "room").await.unwrap();
            let (after, warning) = Covers::new(128)
                .finish(
                    Staged {
                        path: &path,
                        size,
                        total: size,
                        item: &item("a"),
                        converted: false,
                    },
                    provider.as_ref(),
                    &mut permit,
                    &operations,
                    "room",
                )
                .await;
            assert_eq!(after, path.metadata().unwrap().len());
            assert_eq!(warning, None);
            assert_eq!(std::fs::read(&path).unwrap() == before, !fits);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[tokio::test]
    async fn cancelling_leaves_no_staged_files() {
        let mut server = mockito::Server::new_async().await;
        let _converted = audio(&mut server, "stream", &mp3("mp3-v24", &[]), "audio/mpeg").await;
        let _lookup = album(&mut server, Some("art"), 1).await;
        let asked = Arc::new(AtomicBool::new(false));
        let signal = asked.clone();
        // The cover is only sent once the sync has ended.
        let ended = Arc::new(AtomicBool::new(false));
        let release = ended.clone();
        let _art = server
            .mock("GET", "/rest/getCoverArt.view")
            .match_query(Matcher::Any)
            .with_chunked_body(move |_| {
                signal.store(true, Ordering::Release);
                while !release.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(())
            })
            .create_async()
            .await;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("profiles.json");
        write_profile(&path, &(None, Some(converting())));
        let device = tempfile::tempdir().unwrap();
        let (devices, io) = setup_provider_sync_device(device.path()).await;
        devices
            .update_manifest(|m| m.transcoding_profile_id = Some("mine".into()))
            .await
            .unwrap();
        let operations = Arc::new(SyncOperationManager::new());
        let operation = unique_operation_id("covers-cancel");
        operations.create_operation(operation.clone(), 1).await;
        let delta = SyncDelta {
            provenance_updates: HashMap::new(),
            blocked: vec![],
            adds: vec![flac("a")],
            deletes: vec![],
            id_changes: vec![],
            unchanged: 0,
            playlists: vec![],
            pity_fired_servers: vec![],
        };
        let source = ProviderSyncSource {
            local_encoding_servers: HashSet::new(),
            provider: subsonic_provider(server.url()),
            transcoding_profile: Some(converting()),
            providers_by_server: HashMap::new(),
        };
        let run = crate::paths::TEST_DEVICE_PROFILES_PATH.scope(
            path,
            execute_test_provider_sync(
                &delta,
                device.path(),
                source,
                operations.clone(),
                operation.clone(),
                devices.clone(),
                io,
            ),
        );
        let cancel = async {
            while !asked.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            operations.request_cancel(&operation).await;
        };
        let both = async { tokio::join!(run, cancel) };
        let result = tokio::time::timeout(Duration::from_secs(20), both).await;
        ended.store(true, Ordering::Release);
        let (result, ()) = result.expect("the sync did not stop");
        assert!(result.unwrap().0.is_empty());
        assert!(provider_staging_dirs_for_operation(&operation).is_empty());
    }

    #[tokio::test]
    async fn a_new_size_does_not_mark_the_device() {
        let mut server = mockito::Server::new_async().await;
        let _converted = audio(&mut server, "stream", &mp3("mp3-v24", &[]), "audio/mpeg").await;
        let _lookup = album(&mut server, None, 1).await;
        let _track = song(&mut server, "a", Some("album1"), 1).await;
        let _art = art(&mut server, "song-art", 200, 1).await;
        let synced = sync(&server, vec![flac("a")], (None, Some(converting())), false).await;
        let fingerprint = crate::transcoding::audio_fingerprint(Some(&converting()));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.json");
        write_profile(&path, &(None, Some(converting())));
        let devices = &synced.devices;
        crate::paths::TEST_DEVICE_PROFILES_PATH
            .scope(path.clone(), async {
                devices
                    .update_manifest(|m| {
                        m.record_completed_audio_profile(Some("mine"), &fingerprint)
                    })
                    .await
                    .unwrap();
                write_profile(&path, &(Some(512), Some(converting())));
                let target = devices.get_selected_sync_target().await.unwrap();
                assert!(!target.1.transcoding_profile_dirty);
                assert!(!synced.operation.is_empty());
            })
            .await;
    }
}
