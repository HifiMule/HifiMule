use crate::api::{JellyfinClient, JellyfinItem, JellyfinView};
use crate::domain::models::{
    Album, AlbumWithTracks, Artist, ArtistWithAlbums, Bps, ChangeEvent, ChangeType, Genre, ItemRef,
    ItemType, JellyfinTicks, Kbps, Library, Playlist, PlaylistWithTracks, SearchResult, Seconds,
    Song,
};
use crate::providers::{
    BrowseCapabilities, BrowseMode, Capabilities, MediaProvider, PlaybackDescription,
    PlaybackProvenance, PlaybackRepresentation, PlaybackRequest, PlaybackSeekMechanism,
    ProviderChangeContext, ProviderError, ScrobbleRequest, ScrobbleSubmission, ServerType,
    TrackListFilter, TrackListPage, TranscodeProfile,
};
use async_trait::async_trait;
use std::collections::HashMap;

const ALBUM_TYPES: &str = "MusicAlbum";
const AUDIO_TYPES: &str = "Audio,MusicVideo";
const PLAYLIST_TYPES: &str = "Playlist";

#[derive(Clone)]
pub struct JellyfinProvider {
    client: JellyfinClient,
    server_url: String,
    token: String,
    user_id: String,
    server_version: Option<String>,
    /// Server-reported stable id (`System/Info.Id`), captured at connect. Drives the
    /// portable `server_id` `rid:` basis (Story 2.13). `None` when reconstructed from
    /// stored credentials (the reported id is only needed at the initial connect).
    server_reported_id: Option<String>,
}

impl JellyfinProvider {
    fn feedback_request(
        &self,
        method: reqwest::Method,
        segments: &[&str],
    ) -> Result<reqwest::RequestBuilder, ProviderError> {
        let mut url = reqwest::Url::parse(self.url()).map_err(|_| super::feedback::malformed())?;
        url.path_segments_mut()
            .map_err(|_| super::feedback::malformed())?
            .pop_if_empty()
            .extend(segments);
        url.set_query(None);
        Ok(self.client.http_client().request(method, url).header(
            "Authorization",
            format!("MediaBrowser Token=\"{}\"", self.token()),
        ))
    }
    pub fn new(
        client: JellyfinClient,
        server_url: impl Into<String>,
        token: impl Into<String>,
        user_id: impl Into<String>,
    ) -> Self {
        Self {
            client,
            server_url: server_url.into(),
            token: token.into(),
            user_id: user_id.into(),
            server_version: None,
            server_reported_id: None,
        }
    }

    pub fn new_with_version(
        client: JellyfinClient,
        server_url: impl Into<String>,
        token: impl Into<String>,
        user_id: impl Into<String>,
        server_version: Option<String>,
    ) -> Self {
        Self {
            client,
            server_url: server_url.into(),
            token: token.into(),
            user_id: user_id.into(),
            server_version,
            server_reported_id: None,
        }
    }

    /// Records the server-reported stable id (`System/Info.Id`) captured at connect.
    pub fn with_reported_id(mut self, server_reported_id: Option<String>) -> Self {
        self.server_reported_id = server_reported_id;
        self
    }

    fn map_error(error: anyhow::Error) -> ProviderError {
        if let Some(transport) = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
        {
            if transport.is_decode() {
                return ProviderError::Deserialization(format!("{error:#}"));
            }
            crate::log_to_file(&format!(
                "[jellyfin transport] {}",
                super::transport_failure_diagnostic(transport)
            ));
        }
        let message = error.to_string();

        if message.contains("Authentication failed") {
            return ProviderError::Auth(message);
        }

        if let Some(status) = status_from_message(&message) {
            return match status {
                401 | 403 => ProviderError::Auth(message),
                404 => ProviderError::NotFound {
                    item_type: "item".to_string(),
                    id: "unknown".to_string(),
                },
                _ => ProviderError::Http {
                    status: Some(status),
                    message,
                },
            };
        }

        if message.contains("expected")
            || message.contains("invalid type")
            || message.contains("missing field")
            || message.contains("EOF")
            || message.contains("at line ")
            || message.contains("trailing characters")
        {
            return ProviderError::Deserialization(message);
        }

        ProviderError::Other(error)
    }

    fn map_not_found(error: anyhow::Error, item_type: &str, id: &str) -> ProviderError {
        let message = error.to_string();
        if let Some(404) = status_from_message(&message) {
            ProviderError::NotFound {
                item_type: item_type.to_string(),
                id: id.to_string(),
            }
        } else {
            Self::map_error(error)
        }
    }

    async fn playlist_tracks_window(
        &self,
        playlist_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<Song>, ProviderError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        // ponytail: windows rescan O(offset) entries until the provider API carries a raw cursor.
        let page_size = if offset == 0 { limit.min(200) } else { 200 };
        let mut raw_offset = 0u32;
        let mut skip = offset;
        let mut tracks = Vec::new();
        loop {
            let items = self
                .client
                .get_playlist_items_window(
                    self.url(),
                    self.token(),
                    self.user_id(),
                    playlist_id,
                    raw_offset,
                    Some(page_size),
                )
                .await
                .map_err(Self::map_error)?;
            let raw_count = items.len().min(page_size as usize) as u32;
            for item in items.into_iter().take(page_size as usize) {
                if !matches!(item.item_type.as_str(), "Audio" | "MusicVideo") {
                    continue;
                }
                if skip != 0 {
                    skip -= 1;
                    continue;
                }
                tracks.push(song_from_item(item));
                if tracks.len() == limit as usize {
                    return Ok(tracks);
                }
            }
            if raw_count < page_size {
                return Ok(tracks);
            }
            raw_offset = raw_offset.checked_add(raw_count).ok_or_else(|| {
                ProviderError::Other(anyhow::anyhow!("Playlist pagination offset overflow"))
            })?;
        }
    }

    fn token(&self) -> &str {
        &self.token
    }

    fn url(&self) -> &str {
        &self.server_url
    }

    fn user_id(&self) -> &str {
        &self.user_id
    }
}

#[async_trait]
impl MediaProvider for JellyfinProvider {
    async fn read_feedback(
        &self,
        track_id: &str,
    ) -> Result<super::feedback::ProviderFeedback, ProviderError> {
        use super::feedback::*;
        let info = request_json(
            self.feedback_request(reqwest::Method::GET, &["System", "Info", "Public"])?,
        )
        .await?;
        if info.get("Version").and_then(serde_json::Value::as_str) != Some("12.1.0") {
            return Err(unsupported());
        }
        let me =
            request_json(self.feedback_request(reqwest::Method::GET, &["Users", "Me"])?).await?;
        let user = me
            .get("Id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| same_jellyfin_id(id, self.user_id()))
            .ok_or_else(unsupported)?;
        let raw = request_json(
            self.feedback_request(reqwest::Method::GET, &["UserItems", track_id, "UserData"])?
                .query(&[("userId", self.user_id())]),
        )
        .await?;
        let normalized = uuid::Uuid::parse_str(user)
            .map(|id| id.to_string())
            .unwrap_or_else(|_| user.into());
        Ok(ProviderFeedback {
            capabilities: FeedbackCapabilities::ratings(),
            value: jellyfin_value(&raw, track_id)?,
            account_scope: account_scope(&normalized),
        })
    }

    async fn set_feedback(
        &self,
        track_id: &str,
        value: super::feedback::Preference,
    ) -> Result<(), ProviderError> {
        use super::feedback::*;
        self.read_feedback(track_id).await?;
        let method = if value == Preference::Neutral {
            reqwest::Method::DELETE
        } else {
            reqwest::Method::POST
        };
        let mut request = self
            .feedback_request(method, &["UserItems", track_id, "Rating"])?
            .query(&[("userId", self.user_id())]);
        if value != Preference::Neutral {
            request = request.query(&[("likes", value == Preference::Like)]);
        }
        request_json(request).await?;
        Ok(())
    }
    async fn related_artists(
        &self,
        artist_id: &str,
        limit: u32,
    ) -> Result<Vec<crate::providers::ArtistRelation>, ProviderError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut seen = std::collections::HashSet::new();
        let mut related = Vec::new();
        let artist = self.get_artist(artist_id).await?;
        for album in artist.albums.into_iter().take(4) {
            let tracks = self.get_album(&album.id).await?.tracks;
            for song in tracks.into_iter().take(400) {
                let ids = &song.provider_metadata.music_artist_ids;
                if !ids.iter().any(|id| id == artist_id) {
                    continue;
                }
                for id in ids {
                    if !id.is_empty() && id != artist_id && seen.insert(id.clone()) {
                        related.push(crate::providers::ArtistRelation {
                            artist_id: id.clone(),
                            kind: crate::providers::ArtistRelationKind::SharedTrackCredit,
                        });
                    }
                }
            }
        }
        related.sort_by(|a, b| a.artist_id.cmp(&b.artist_id));
        related.truncate(limit.min(8) as usize);
        Ok(related)
    }

    async fn list_libraries(&self) -> Result<Vec<Library>, ProviderError> {
        let views = self
            .client
            .get_views(self.url(), self.token(), self.user_id())
            .await
            .map_err(Self::map_error)?;

        Ok(views.into_iter().filter_map(library_from_view).collect())
    }

    async fn list_artists(
        &self,
        library_id: Option<&str>,
        letter: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Artist>, u32), ProviderError> {
        let limit_param = if limit > 0 { Some(limit) } else { None };
        let response = self
            .client
            .get_album_artists(
                self.url(),
                self.token(),
                self.user_id(),
                library_id,
                letter,
                Some(offset),
                limit_param,
            )
            .await
            .map_err(Self::map_error)?;
        let total = response.total_record_count;
        Ok((
            response.items.into_iter().map(artist_from_item).collect(),
            total,
        ))
    }

    async fn search_artists(
        &self,
        query: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<Artist>, ProviderError> {
        let response = self
            .client
            .search_audio_items_page(
                self.url(),
                self.token(),
                self.user_id(),
                query,
                "MusicArtist",
                offset,
                limit,
            )
            .await
            .map_err(Self::map_error)?;
        Ok(response.items.into_iter().map(artist_from_item).collect())
    }

    async fn get_artist_tracks_page(
        &self,
        artist_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Option<TrackListPage>, ProviderError> {
        let response = self
            .client
            .get_artist_tracks_page(
                self.url(),
                self.token(),
                self.user_id(),
                artist_id,
                offset,
                limit,
            )
            .await
            .map_err(Self::map_error)?;
        Ok(Some(TrackListPage {
            tracks: response.items.into_iter().map(song_from_item).collect(),
            total: response.total_record_count,
            start_index: response.start_index,
            limit,
        }))
    }

    async fn get_artist(&self, artist_id: &str) -> Result<ArtistWithAlbums, ProviderError> {
        let item = self
            .client
            .get_item_details(self.url(), self.token(), self.user_id(), artist_id)
            .await
            .map_err(|err| Self::map_not_found(err, "artist", artist_id))?;
        if item.item_type != "MusicArtist" {
            return Err(ProviderError::NotFound {
                item_type: "artist".to_string(),
                id: artist_id.to_string(),
            });
        }
        let albums = self
            .client
            .get_albums_by_artist(self.url(), self.token(), self.user_id(), artist_id)
            .await
            .map_err(Self::map_error)?
            .items
            .into_iter()
            .map(album_from_item)
            .collect();

        Ok(ArtistWithAlbums {
            artist: artist_from_item(item),
            albums,
        })
    }

    async fn list_albums(
        &self,
        library_id: Option<&str>,
        letter: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Album>, u32), ProviderError> {
        let limit_param = if limit > 0 { Some(limit) } else { None };
        let response = self
            .client
            .get_items(
                self.url(),
                self.token(),
                self.user_id(),
                library_id,
                Some(ALBUM_TYPES),
                Some(offset),
                limit_param,
                letter,
                None,
                None,
                None,
                None,
            )
            .await
            .map_err(Self::map_error)?;
        let total = response.total_record_count;
        Ok((
            response.items.into_iter().map(album_from_item).collect(),
            total,
        ))
    }

    async fn get_album(&self, album_id: &str) -> Result<AlbumWithTracks, ProviderError> {
        let album = self
            .client
            .get_item_details(self.url(), self.token(), self.user_id(), album_id)
            .await
            .map_err(|err| Self::map_not_found(err, "album", album_id))?;
        if album.item_type != "MusicAlbum" {
            return Err(ProviderError::NotFound {
                item_type: "album".to_string(),
                id: album_id.to_string(),
            });
        }
        let tracks = self
            .client
            .get_child_items_with_sizes(self.url(), self.token(), self.user_id(), album_id)
            .await
            .map_err(Self::map_error)?
            .into_iter()
            .map(song_from_item)
            .collect();

        Ok(AlbumWithTracks {
            album: album_from_item(album),
            tracks,
            provider_metadata: Default::default(),
        })
    }

    async fn list_playlists(&self) -> Result<Vec<Playlist>, ProviderError> {
        let response = self
            .client
            .get_items(
                self.url(),
                self.token(),
                self.user_id(),
                None,
                Some(PLAYLIST_TYPES),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .map_err(Self::map_error)?;

        Ok(response.items.into_iter().map(playlist_from_item).collect())
    }

    async fn get_playlist(&self, playlist_id: &str) -> Result<PlaylistWithTracks, ProviderError> {
        let playlist = self
            .client
            .get_item_details(self.url(), self.token(), self.user_id(), playlist_id)
            .await
            .map_err(|err| Self::map_not_found(err, "playlist", playlist_id))?;
        if playlist.item_type != "Playlist" {
            return Err(ProviderError::NotFound {
                item_type: "playlist".to_string(),
                id: playlist_id.to_string(),
            });
        }
        let tracks = self
            .client
            .get_playlist_items(self.url(), self.token(), self.user_id(), playlist_id)
            .await
            .map_err(Self::map_error)?
            .into_iter()
            .filter(|item| matches!(item.item_type.as_str(), "Audio" | "MusicVideo"))
            .map(song_from_item)
            .collect();

        Ok(PlaylistWithTracks {
            playlist: playlist_from_item(playlist),
            tracks,
        })
    }

    async fn get_playlist_tracks_bounded(
        &self,
        playlist_id: &str,
        limit: u32,
    ) -> Result<Vec<Song>, ProviderError> {
        self.playlist_tracks_window(playlist_id, 0, limit).await
    }

    async fn get_playlist_tracks_window(
        &self,
        playlist_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<Song>, ProviderError> {
        self.playlist_tracks_window(playlist_id, offset, limit)
            .await
    }

    async fn get_song(&self, song_id: &str) -> Result<Song, ProviderError> {
        let item = self
            .client
            .get_item_details(self.url(), self.token(), self.user_id(), song_id)
            .await
            .map_err(|err| Self::map_not_found(err, "song", song_id))?;
        if item.item_type != "Audio" && item.item_type != "MusicVideo" {
            return Err(ProviderError::NotFound {
                item_type: "song".to_string(),
                id: song_id.to_string(),
            });
        }
        Ok(song_from_item(item))
    }

    async fn create_playlist(
        &self,
        name: &str,
        track_ids: &[String],
    ) -> Result<String, ProviderError> {
        self.client
            .create_playlist(self.url(), self.token(), self.user_id(), name, track_ids)
            .await
            .map_err(Self::map_error)
    }

    async fn add_to_playlist(
        &self,
        playlist_id: &str,
        track_ids: &[String],
    ) -> Result<(), ProviderError> {
        if track_ids.is_empty() {
            return Ok(());
        }
        self.client
            .add_tracks_to_playlist(
                self.url(),
                self.token(),
                self.user_id(),
                playlist_id,
                track_ids,
            )
            .await
            .map_err(Self::map_error)
    }

    fn playlist_export_support(&self) -> Option<crate::providers::PlaylistExportSupport> {
        Some(crate::providers::PlaylistExportSupport {
            max_create_ids: 1_000,
            max_append_ids: 1_000,
            preserves_order_and_repeats: true,
            reliable_ordered_read_back: true,
        })
    }

    async fn remove_from_playlist(
        &self,
        playlist_id: &str,
        track_ids: &[String],
    ) -> Result<(), ProviderError> {
        if track_ids.is_empty() {
            return Ok(());
        }

        let items = self
            .client
            .get_playlist_items(self.url(), self.token(), self.user_id(), playlist_id)
            .await
            .map_err(Self::map_error)?;

        let mut remaining_by_track_id: HashMap<&str, usize> = HashMap::new();
        for track_id in track_ids {
            *remaining_by_track_id.entry(track_id.as_str()).or_insert(0) += 1;
        }

        let mut entry_ids = Vec::new();
        let mut missing_entry_ids = Vec::new();
        for item in items {
            let Some(remaining) = remaining_by_track_id.get_mut(item.id.as_str()) else {
                continue;
            };
            if *remaining == 0 {
                continue;
            }
            *remaining -= 1;

            match item.playlist_item_id {
                Some(entry_id) => entry_ids.push(entry_id),
                None => missing_entry_ids.push(item.id),
            }
        }

        if !missing_entry_ids.is_empty() {
            return Err(ProviderError::Deserialization(format!(
                "Playlist item(s) missing PlaylistItemId: {}",
                missing_entry_ids.join(",")
            )));
        }

        if entry_ids.is_empty() {
            return Ok(());
        }

        self.client
            .delete_playlist_items(self.url(), self.token(), playlist_id, &entry_ids)
            .await
            .map_err(Self::map_error)
    }

    async fn delete_playlist(&self, playlist_id: &str) -> Result<(), ProviderError> {
        self.client
            .delete_item(self.url(), self.token(), playlist_id)
            .await
            .map_err(Self::map_error)
    }

    async fn rename_playlist(
        &self,
        playlist_id: &str,
        new_name: &str,
    ) -> Result<(), ProviderError> {
        self.client
            .update_playlist_name(self.url(), self.token(), playlist_id, new_name)
            .await
            .map_err(Self::map_error)
    }

    async fn reorder_playlist(
        &self,
        playlist_id: &str,
        ordered_track_ids: &[String],
    ) -> Result<(), ProviderError> {
        let items = self
            .client
            .get_playlist_items(self.url(), self.token(), self.user_id(), playlist_id)
            .await
            .map_err(Self::map_error)?;

        let mut current: Vec<(String, String)> = Vec::with_capacity(items.len());
        for item in items {
            match item.playlist_item_id {
                Some(entry_id) => current.push((item.id, entry_id)),
                None => {
                    return Err(ProviderError::Deserialization(format!(
                        "Playlist item missing PlaylistItemId: {}",
                        item.id
                    )));
                }
            }
        }

        for (target_index, wanted_track_id) in ordered_track_ids.iter().enumerate() {
            if target_index >= current.len() {
                break;
            }
            if &current[target_index].0 == wanted_track_id {
                continue;
            }
            let Some(found) =
                (target_index..current.len()).find(|&j| &current[j].0 == wanted_track_id)
            else {
                return Err(ProviderError::UnsupportedCapability(format!(
                    "reorder_playlist: track {wanted_track_id} is not in playlist {playlist_id}"
                )));
            };

            let (_, entry_id) = current[found].clone();
            self.client
                .move_playlist_item(
                    self.url(),
                    self.token(),
                    playlist_id,
                    &entry_id,
                    target_index,
                )
                .await
                .map_err(Self::map_error)?;

            let moved = current.remove(found);
            current.insert(target_index, moved);
        }

        Ok(())
    }

    async fn search(&self, query: &str) -> Result<SearchResult, ProviderError> {
        if query.trim().is_empty() {
            return Ok(SearchResult::default());
        }
        let artists = self
            .client
            .search_audio_items(
                self.url(),
                self.token(),
                self.user_id(),
                query,
                "MusicArtist",
            )
            .await
            .map_err(Self::map_error)?;
        let albums = self
            .client
            .search_audio_items(
                self.url(),
                self.token(),
                self.user_id(),
                query,
                "MusicAlbum",
            )
            .await
            .map_err(Self::map_error)?;
        let songs = self
            .client
            .search_audio_items(self.url(), self.token(), self.user_id(), query, "Audio")
            .await
            .map_err(Self::map_error)?;
        let possibly_truncated = artists.total_record_count > artists.items.len() as u32
            || albums.total_record_count > albums.items.len() as u32
            || songs.total_record_count > songs.items.len() as u32;
        let result = SearchResult {
            artists: artists.items.into_iter().map(artist_from_item).collect(),
            albums: albums.items.into_iter().map(album_from_item).collect(),
            songs: songs.items.into_iter().map(song_from_item).collect(),
            possibly_truncated,
            ..SearchResult::default()
        };
        Ok(result)
    }

    async fn download_url(
        &self,
        song_id: &str,
        profile: Option<&TranscodeProfile>,
    ) -> Result<String, ProviderError> {
        // All returned URLs must be fetchable without auth headers because
        // `execute_provider_sync` uses a plain `reqwest::get(url)`.  Jellyfin
        // supports URL-based auth via `?ApiKey=<token>`, which we always append
        // so that direct-play downloads and transcoding fallbacks both work in the
        // multi-server provider sync path.
        let url = if let Some(profile) = profile {
            let profile = transcode_profile_to_device_profile(profile);
            self.client
                .resolve_stream_url(self.url(), self.token(), self.user_id(), song_id, &profile)
                .await
                .map(|(url, _is_transcoded)| url)
                .map_err(Self::map_error)?
        } else {
            format!(
                "{}/Items/{}/Download",
                self.url().trim_end_matches('/'),
                song_id
            )
        };
        // Prefer existing supported authorization, then normalize legacy server
        // URLs. Structured queries avoid interpreting substrings or fragments as
        // credentials, and encode tokens without changing their value.
        let mut url = reqwest::Url::parse(&url)
            .map_err(|_| ProviderError::Other(anyhow::anyhow!("Invalid Jellyfin download URL")))?;
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        let token = pairs
            .iter()
            .find(|(key, value)| key == "ApiKey" && !value.is_empty())
            .or_else(|| {
                pairs
                    .iter()
                    .find(|(key, value)| key == "api_key" && !value.is_empty())
            })
            .map(|(_, value)| value.as_str())
            .unwrap_or(self.token());
        {
            let mut query = url.query_pairs_mut();
            query.clear();
            for (key, value) in &pairs {
                if key != "ApiKey" && key != "api_key" {
                    query.append_pair(key, value);
                }
            }
            query.append_pair("ApiKey", token);
        }
        Ok(url.into())
    }

    async fn resolve_playback(&self, song_id: &str) -> Result<PlaybackDescription, ProviderError> {
        let song = self.get_song(song_id).await?;
        let container = jellyfin_playback_container(song.suffix.as_deref()).map(str::to_owned);
        let url = reqwest::Url::parse(&format!(
            "{}/Items/{}/Download",
            self.url().trim_end_matches('/'),
            song_id
        ))
        .map_err(|_| {
            ProviderError::UnsupportedCapability("invalid Jellyfin playback route".into())
        })?;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::AUTHORIZATION,
            reqwest::header::HeaderValue::from_str(&format!(
                "MediaBrowser Token=\"{}\"",
                self.token()
            ))
            .map_err(|_| ProviderError::Auth("invalid Jellyfin credential".into()))?,
        );
        Ok(PlaybackDescription {
            representations: vec![PlaybackRepresentation {
                id: crate::providers::RepresentationId(format!(
                    "jellyfin-original-{}",
                    container.as_deref().unwrap_or("unknown")
                )),
                quality: crate::providers::PlaybackQuality {
                    tier: 100,
                    required_bytes_per_second: song
                        .bitrate_kbps
                        .map(|value| u64::from(value) * 125),
                },
                codec: container.clone(),
                container: container.clone(),
                bitrate_kbps: song.bitrate_kbps,
                sample_rate: None,
                bit_depth: None,
                provenance: PlaybackProvenance::Original,
                seek_mechanism: jellyfin_seek_mechanism(container.as_deref()),
                request: PlaybackRequest {
                    url,
                    headers,
                    range_supported: true,
                    cleanup: None,
                    refresh: None,
                    expected_content_type: None,
                },
            }],
            song,
        })
    }

    async fn fetch_cover_art(&self, cover_art_id: &str) -> Result<reqwest::Response, ProviderError> {
        self.client.get_image(self.url(), self.token(), cover_art_id).await.map_err(Self::map_error)
    }

    async fn cover_art_url(&self, cover_art_id: &str) -> Result<String, ProviderError> {
        Ok(format!(
            "{}/Items/{}/Images/Primary",
            self.url().trim_end_matches('/'),
            cover_art_id
        ))
    }

    async fn changes_since_with_context(
        &self,
        token: Option<&str>,
        _context: &ProviderChangeContext,
    ) -> Result<Vec<ChangeEvent>, ProviderError> {
        let response = self
            .client
            .get_items_changed_since(self.url(), self.token(), self.user_id(), token)
            .await
            .map_err(Self::map_error)?;

        Ok(response
            .items
            .into_iter()
            .filter_map(change_event_from_item)
            .collect())
    }

    async fn scrobble(&self, request: ScrobbleRequest) -> Result<(), ProviderError> {
        match request.submission {
            ScrobbleSubmission::Played => {
                let song = &request.song_id;
                let played_at = request.played_at_unix_seconds;
                let mut date = played_at.and_then(|at| {
                    chrono::DateTime::from_timestamp(i64::try_from(at).ok()?, 0)
                });
                // Jellyfin only adds a play that has a date, and takes that date for the last play even when
                // it knows a later one.
                if date.is_some()
                    && let Ok(known) = self.get_song(song).await
                    && let Some(last) = known.last_played_at
                    && let Ok(last) = chrono::DateTime::parse_from_rfc3339(&last)
                {
                    date = date.max(Some(last.to_utc()));
                }
                let date =
                    date.map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
                self.client
                    .report_item_played_at(
                        self.url(),
                        self.token(),
                        self.user_id(),
                        song,
                        date.as_deref(),
                    )
                    .await
                    .map_err(Self::map_error)
            }
            ScrobbleSubmission::Playing => Err(ProviderError::UnsupportedCapability(
                "Jellyfin now-playing scrobble is not implemented by the existing client"
                    .to_string(),
            )),
        }
    }

    fn server_type(&self) -> ServerType {
        ServerType::Jellyfin
    }

    fn server_version(&self) -> Option<&str> {
        self.server_version.as_deref()
    }

    fn access_token(&self) -> Option<&str> {
        Some(&self.token)
    }

    fn provider_user_id(&self) -> Option<&str> {
        Some(&self.user_id)
    }

    fn server_reported_id(&self) -> Option<&str> {
        self.server_reported_id.as_deref()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            open_subsonic: false,
            supports_changes_since: true,
            supports_server_transcoding: true,
            supports_playlist_write: true,
            browse: BrowseCapabilities {
                list_modes: vec![
                    BrowseMode::Artists,
                    BrowseMode::Albums,
                    BrowseMode::Playlists,
                    BrowseMode::Tracks,
                    BrowseMode::Genres,
                    BrowseMode::RecentlyAdded,
                    BrowseMode::FrequentlyPlayed,
                    BrowseMode::RecentlyPlayed,
                    BrowseMode::Favorites,
                ],
            },
        }
    }

    async fn list_genres(
        &self,
        library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Genre>, u64), ProviderError> {
        let response = self
            .client
            .get_music_genres(
                self.url(),
                self.token(),
                self.user_id(),
                library_id,
                offset,
                limit,
            )
            .await
            .map_err(Self::map_error)?;
        let total = response.total_record_count as u64;
        let genres = response.items.into_iter().map(genre_from_item).collect();
        Ok((genres, total))
    }

    async fn get_genre_tracks(
        &self,
        genre_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Song>, u32), ProviderError> {
        let response = self
            .client
            .get_songs_by_genre(
                self.url(),
                self.token(),
                self.user_id(),
                genre_id,
                offset,
                limit,
            )
            .await
            .map_err(Self::map_error)?;
        Ok((
            response.items.into_iter().map(song_from_item).collect(),
            response.total_record_count,
        ))
    }

    async fn list_recently_added(
        &self,
        library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Album>, u32), ProviderError> {
        let response = self
            .client
            .get_recently_added_albums(
                self.url(),
                self.token(),
                self.user_id(),
                library_id,
                offset,
                limit,
            )
            .await
            .map_err(Self::map_error)?;
        Ok((
            response.items.into_iter().map(album_from_item).collect(),
            response.total_record_count,
        ))
    }

    async fn list_frequently_played(
        &self,
        library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Song>, u32), ProviderError> {
        let response = self
            .client
            .get_frequently_played_songs(
                self.url(),
                self.token(),
                self.user_id(),
                library_id,
                offset,
                limit,
            )
            .await
            .map_err(Self::map_error)?;
        Ok((
            response.items.into_iter().map(song_from_item).collect(),
            response.total_record_count,
        ))
    }

    async fn list_recently_played(
        &self,
        library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Song>, u32), ProviderError> {
        let response = self
            .client
            .get_recently_played_songs(
                self.url(),
                self.token(),
                self.user_id(),
                library_id,
                offset,
                limit,
            )
            .await
            .map_err(Self::map_error)?;
        Ok((
            response.items.into_iter().map(song_from_item).collect(),
            response.total_record_count,
        ))
    }

    async fn list_favorites(
        &self,
        library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Song>, u32), ProviderError> {
        let response = self
            .client
            .get_favorite_songs(
                self.url(),
                self.token(),
                self.user_id(),
                library_id,
                offset,
                limit,
            )
            .await
            .map_err(Self::map_error)?;
        Ok((
            response.items.into_iter().map(song_from_item).collect(),
            response.total_record_count,
        ))
    }

    async fn list_favorite_items(
        &self,
        library_id: Option<&str>,
    ) -> Result<SearchResult, ProviderError> {
        let response = self
            .client
            .get_favorite_music_items(self.url(), self.token(), self.user_id(), library_id)
            .await
            .map_err(Self::map_error)?;
        let mut result = SearchResult::default();
        for item in response.items {
            match item.item_type.as_str() {
                "MusicArtist" => result.artists.push(artist_from_item(item)),
                "MusicAlbum" => result.albums.push(album_from_item(item)),
                "Audio" => result.songs.push(song_from_item(item)),
                _ => {}
            }
        }
        Ok(result)
    }

    async fn list_tracks(&self, filter: TrackListFilter) -> Result<TrackListPage, ProviderError> {
        let limit_param = if filter.limit > 0 {
            Some(filter.limit)
        } else {
            None
        };
        // Album implies its artist; when album_id is set, do not pass artist_id (AC 4).
        let (album_artist_ids, album_ids) =
            match (filter.album_id.as_deref(), filter.artist_id.as_deref()) {
                (Some(album), _) => (None, Some(album)),
                (None, Some(artist)) => (Some(artist), None),
                (None, None) => (None, None),
            };
        let response = self
            .client
            .get_items(
                self.url(),
                self.token(),
                self.user_id(),
                filter.library_id.as_deref(),
                Some("Audio"),
                Some(filter.start_index),
                limit_param,
                filter.letter.as_deref(),
                None,
                album_artist_ids,
                album_ids,
                Some("Name,Album"),
            )
            .await
            .map_err(Self::map_error)?;
        let total = response.total_record_count;
        let tracks: Vec<Song> = response.items.into_iter().map(song_from_item).collect();
        Ok(TrackListPage {
            tracks,
            total,
            start_index: filter.start_index,
            limit: filter.limit,
        })
    }

    async fn list_all_songs_page(
        &self,
        library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Song>, u32), ProviderError> {
        // Unfiltered audio enumeration via the same /Items endpoint as `list_tracks`.
        // `get_items` already sets Recursive=true; `IncludeItemTypes=Audio` scopes to songs.
        let limit_param = (limit > 0).then_some(limit);
        let response = self
            .client
            .get_items(
                self.url(),
                self.token(),
                self.user_id(),
                library_id,
                Some("Audio"),
                Some(offset),
                limit_param,
                None,
                None,
                None,
                None,
                Some("Name"),
            )
            .await
            .map_err(Self::map_error)?;
        let total = response.total_record_count;
        let songs: Vec<Song> = response.items.into_iter().map(song_from_item).collect();
        Ok((songs, total))
    }
}

fn jellyfin_playback_container(container: Option<&str>) -> Option<&str> {
    container.map(|container| {
        // FFmpeg reports MP4-family containers as aliases such as "mov,mp4,m4a,3gp,3g2,mj2".
        // Keep this playback hint separate from the source suffix used by sync.
        if container.split(',').all(|alias| {
            matches!(
                alias.trim().to_ascii_lowercase().as_str(),
                "mov" | "mp4" | "m4a" | "3gp" | "3g2" | "mj2"
            )
        }) {
            "m4a"
        } else {
            container
        }
    })
}

fn jellyfin_seek_mechanism(suffix: Option<&str>) -> Option<PlaybackSeekMechanism> {
    match suffix?
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "wav" | "wave" => Some(PlaybackSeekMechanism::JellyfinOriginalPcmWav),
        "m4a" => Some(PlaybackSeekMechanism::JellyfinOriginalM4a),
        "opus" | "oga" | "ogg" => Some(PlaybackSeekMechanism::JellyfinOriginalOpus),
        "mp3" => Some(PlaybackSeekMechanism::JellyfinOriginalMp3),
        "flac" => Some(PlaybackSeekMechanism::JellyfinOriginalFlac),
        _ => None,
    }
}

pub(crate) fn library_from_view(view: JellyfinView) -> Option<Library> {
    let is_music = view
        .collection_type
        .as_deref()
        .map(|collection| collection.eq_ignore_ascii_case("music"))
        .unwrap_or(false);
    if !is_music {
        return None;
    }

    Some(Library {
        cover_art_id: Some(view.id.clone()),
        id: view.id,
        name: view.name,
        item_type: ItemType::Library,
    })
}

pub(crate) fn artist_from_item(item: JellyfinItem) -> Artist {
    let cover_art_id = cover_art_id(&item);
    Artist {
        id: item.id.clone(),
        name: item.name,
        album_count: item.recursive_item_count,
        song_count: None,
        cover_art_id,
    }
}

pub(crate) fn album_from_item(item: JellyfinItem) -> Album {
    let cover_art_id = cover_art_id(&item);
    Album {
        id: item.id.clone(),
        title: item.name,
        artist_id: item
            .artist_items
            .as_ref()
            .and_then(|items| items.first())
            .map(|artist| artist.id.clone()),
        artist_name: item.album_artist,
        year: item.production_year,
        song_count: item.recursive_item_count,
        duration_seconds: item
            .cumulative_run_time_ticks
            .map(|ticks| u32::from(Seconds::from(JellyfinTicks(ticks)))),
        cover_art_id,
        provider_metadata: Default::default(),
    }
}

pub(crate) fn playlist_from_item(item: JellyfinItem) -> Playlist {
    let cover_art_id = cover_art_id(&item);
    Playlist {
        id: item.id.clone(),
        name: item.name,
        song_count: item.recursive_item_count,
        duration_seconds: item
            .cumulative_run_time_ticks
            .map(|ticks| u32::from(Seconds::from(JellyfinTicks(ticks)))),
        cover_art_id,
    }
}

pub(crate) fn song_from_item(item: JellyfinItem) -> Song {
    let recording = {
        use crate::playback::recording::{RecordingEvidence, RecordingProvenance};
        let values: Vec<_> = item
            .provider_ids
            .as_ref()
            .into_iter()
            .flat_map(|ids| ids.iter())
            .filter(|(name, _)| name.eq_ignore_ascii_case("MusicBrainzRecording"))
            .collect();
        (item.item_type == "Audio" && values.len() == 1).then(|| {
            RecordingEvidence::from_recording_fields(
                RecordingProvenance::JellyfinRecording,
                values[0].1.as_str(),
                &item.name,
                item.album.as_deref(),
            )
        })
    };
    let cover_art_id = cover_art_id(&item);
    let source_audio = item.source_audio_properties();
    let bitrate = item.audio_bitrate_bps()
        .map(|bps| u32::from(Kbps::from(Bps(bps))));
    let artist = item.artist_items.as_ref().and_then(|items| items.first());
    let ambiguous_music_artist = item
        .artist_items
        .as_ref()
        .is_some_and(|items| items.len() > 1);
    let suffix = item
        .media_sources
        .as_ref()
        .and_then(|sources| sources.first())
        .and_then(|source| source.container.clone())
        .or_else(|| item.container.clone());

    Song {
        album_artist: item
            .album_artist
            .as_deref()
            .map(str::trim)
            .filter(|artist| !artist.is_empty())
            .map(str::to_owned),
        id: item.id.clone(),
        title: item.name,
        artist_id: artist.map(|artist| artist.id.clone()),
        artist_name: artist.map(|artist| artist.name.clone()).or_else(|| {
            item.artists
                .as_ref()
                .and_then(|artists| artists.first())
                .cloned()
                .or(item.album_artist.clone())
        }),
        album_id: item.album_id,
        album_title: item.album,
        duration_seconds: item
            .run_time_ticks
            .map(|ticks| u32::from(Seconds::from(JellyfinTicks(ticks))))
            .unwrap_or_default(),
        bitrate_kbps: bitrate,
        track_number: item.index_number,
        disc_number: item.parent_index_number,
        cover_art_id,
        date_added: item.date_created.clone(),
        last_played_at: item
            .user_data
            .as_ref()
            .and_then(|ud| ud.last_played_date.clone()),
        play_count: item.user_data.as_ref().map(|ud| ud.play_count),
        is_favorite: item.user_data.as_ref().map(|ud| ud.is_favorite),
        content_type: None,
        suffix,
        size_bytes: item
            .media_sources
            .as_ref()
            .and_then(|sources| sources.first())
            .and_then(|source| source.size)
            .and_then(|s| u64::try_from(s).ok()),
        album_loudness: Default::default(),
        track_loudness: Default::default(),
        provider_metadata: crate::domain::models::ProviderItemMetadata {
            source_audio,
            recording,
            ambiguous_music_artist,
            music_artist_ids: item
                .artist_items
                .as_ref()
                .map(|items| items.iter().map(|artist| artist.id.clone()).collect())
                .unwrap_or_default(),
            ..Default::default()
        },
    }
}

pub(crate) fn genre_from_item(item: JellyfinItem) -> Genre {
    let cover_art_id = cover_art_id(&item);
    // /MusicGenres returns SongCount; /Genres (legacy) returns RecursiveItemCount
    let song_count = item.song_count.or(item.recursive_item_count);
    Genre {
        id: item.id,
        name: item.name,
        song_count,
        cover_art_id,
    }
}

fn change_event_from_item(item: JellyfinItem) -> Option<ChangeEvent> {
    let item_type = match item.item_type.as_str() {
        "Audio" | "MusicVideo" => ItemType::Song,
        "MusicAlbum" => ItemType::Album,
        "MusicArtist" => ItemType::Artist,
        "Playlist" => ItemType::Playlist,
        _ => return None,
    };

    Some(ChangeEvent {
        item: ItemRef {
            id: item.id,
            item_type,
        },
        change_type: ChangeType::Updated,
        version: item.etag,
    })
}

fn cover_art_id(item: &JellyfinItem) -> Option<String> {
    item.image_tags
        .as_ref()
        .and_then(|tags| tags.get("Primary"))
        .map(|_| item.id.clone())
}

fn transcode_profile_to_device_profile(profile: &TranscodeProfile) -> serde_json::Value {
    let profile = profile.normalized_for_source(Default::default());
    let container = profile.container.as_deref().unwrap_or("mp3");
    let audio_codec = profile.audio_codec.as_deref().unwrap_or(container);
    let mut conditions = Vec::new();
    for (property, limit) in [("AudioSampleRate", profile.max_sample_rate_hz),
        ("AudioBitDepth", profile.max_bit_depth), ("AudioChannels", profile.max_channels)] {
        if let Some(limit) = limit {
            conditions.push(serde_json::json!({"Condition":"LessThanEqual", "Property":property,
                "Value":limit.to_string(), "IsRequired":true}));
        }
    }
    serde_json::json!({
        "MaxStreamingBitrate": profile.max_bitrate_kbps.map(|kbps| kbps * 1_000),
        "MusicStreamingTranscodingBitrate": profile.max_bitrate_kbps.map(|kbps| kbps * 1_000),
        "MaxAudioSampleRate": profile.max_sample_rate_hz,
        "MaxAudioBitDepth": profile.max_bit_depth,
        "MaxAudioChannels": profile.max_channels,
        "DirectPlayProfiles": [],
        "TranscodingProfiles": [
            {
                "Container": container,
                "Type": "Audio",
                "AudioCodec": audio_codec,
                "MaxAudioChannels": profile.max_channels.map(|value| value.to_string()),
                "Protocol": "http",
                "EstimateContentLength": true,
                "EnableMpegtsM2TsMode": false
            }
        ],
        "CodecProfiles": if conditions.is_empty() { Vec::<serde_json::Value>::new() }
            else { vec![serde_json::json!({"Type":"Audio", "Codec":audio_codec, "Conditions":conditions})] }
    })
}

fn status_from_message(message: &str) -> Option<u16> {
    message.split("status: ").nth(1).and_then(|tail| {
        tail.split_whitespace().next().and_then(|s| {
            s.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u16>()
                .ok()
        })
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn album_artist_is_independent_of_guest_performer() {
        for (album_artist, expected) in [
            (Some("  Main Artist  "), Some("Main Artist")),
            (Some(" "), None),
            (None, None),
        ] {
            let item: JellyfinItem = serde_json::from_value(serde_json::json!({
                "Id":"guest-track", "Name":"Duet", "Type":"Audio", "Album":"Album",
                "AlbumArtist":album_artist, "Artists":["Main feat. Guest"],
                "ArtistItems":[{"Id":"performer", "Name":"Main feat. Guest"}]
            }))
            .unwrap();
            let song = song_from_item(item);
            assert_eq!(song.album_artist.as_deref(), expected);
            assert_eq!(song.artist_name.as_deref(), Some("Main feat. Guest"));
            assert_eq!(song.artist_id.as_deref(), Some("performer"));
        }
    }

    use super::*;
    use crate::api::{JellyfinClient, JellyfinItem, JellyfinView, MediaSource};
    use crate::domain::models::{ChangeType, ItemType};
    use crate::providers::{
        BrowseCapabilities, BrowseMode, Capabilities, MediaProvider, ScrobbleSubmission, ServerType,
    };
    use mockito::{Matcher, Server};

    const TOKEN: &str = "test-token-1234567890";
    const USER_ID: &str = "user1";

    #[test]
    fn playback_container_normalizes_only_mp4_family_aliases() {
        for container in [
            "mov",
            "mp4",
            "m4a",
            "3gp",
            "3g2",
            "mj2",
            " MOV ",
            "mov,mp4,m4a,3gp,3g2,mj2",
            " MoV, MP4 , M4A, 3GP,3G2, MJ2 ",
        ] {
            assert_eq!(jellyfin_playback_container(Some(container)), Some("m4a"));
        }
        for container in [
            "mp3",
            "flac",
            "wav",
            "opus",
            "MP3",
            "unknown",
            "",
            "mp3,flac",
            "mov,unknown",
            "mov,",
            "not-mov",
        ] {
            assert_eq!(
                jellyfin_playback_container(Some(container)),
                Some(container)
            );
        }
        assert_eq!(jellyfin_playback_container(None), None);
    }

    #[tokio::test]
    async fn playback_admits_aac_and_alac_mp4_samples_without_changing_source_metadata() {
        for codec in ["aac", "alac"] {
            for source_container in [Some("mov"), None] {
                let mut server = Server::new_async().await;
                let url = server.url();
                let item_container = "mov,mp4,m4a,3gp,3g2,mj2";
                let id = format!("sample-{codec}");
                let mock = server
                    .mock("GET", format!("/Items/{id}").as_str())
                    .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
                    .match_header(
                        "Authorization",
                        format!("MediaBrowser Token=\"{TOKEN}\"").as_str(),
                    )
                    .with_status(200)
                    .with_header("content-type", "application/json")
                    .with_body(
                        serde_json::json!({
                            "Id": id, "Name": id, "Type": "Audio",
                            "Path": format!("/music/{id}.{codec}"),
                            "Container": item_container,
                            "MediaSources": [{
                                "Container": source_container,
                                "MediaStreams": [{
                                    "Type": "Audio", "Codec": codec, "Channels": 2,
                                    "SampleRate": 44100, "BitRate": 128000
                                }]
                            }]
                        })
                        .to_string(),
                    )
                    .expect(1)
                    .create_async()
                    .await;
                let provider = JellyfinProvider::new(JellyfinClient::new(), &url, TOKEN, USER_ID);

                let description = provider.resolve_playback(&id).await.unwrap();

                assert_eq!(
                    description.song.suffix.as_deref(),
                    Some(source_container.unwrap_or(item_container))
                );
                assert_eq!(description.representations.len(), 1);
                let selected =
                    crate::providers::select_playback_representation(description.representations)
                        .expect("MP4-family AAC and ALAC originals should be admitted");
                assert_eq!(selected.id.0, "jellyfin-original-m4a");
                assert_eq!(selected.codec.as_deref(), Some("m4a"));
                assert_eq!(selected.container.as_deref(), Some("m4a"));
                assert_eq!(selected.provenance, PlaybackProvenance::Original);
                assert_eq!(
                    selected.seek_mechanism,
                    Some(PlaybackSeekMechanism::JellyfinOriginalM4a)
                );
                assert_eq!(
                    selected.request.url.as_str(),
                    format!("{url}/Items/{id}/Download")
                );
                assert_eq!(
                    selected.request.headers[reqwest::header::AUTHORIZATION],
                    format!("MediaBrowser Token=\"{TOKEN}\"")
                );
                assert!(selected.request.range_supported);
                assert!(selected.request.cleanup.is_none());
                assert!(selected.request.refresh.is_none());
                mock.assert_async().await;
            }
        }
    }

    #[tokio::test]
    async fn playback_preserves_other_formats_and_missing_metadata_admission() {
        for suffix in [
            Some("mp3"),
            Some("flac"),
            Some("wav"),
            Some("opus"),
            Some("unknown"),
            None,
        ] {
            let mut server = Server::new_async().await;
            let mock = server
                .mock("GET", "/Items/track")
                .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(
                    serde_json::json!({
                        "Id": "track", "Name": "Track", "Type": "Audio", "Container": suffix
                    })
                    .to_string(),
                )
                .expect(1)
                .create_async()
                .await;
            let provider =
                JellyfinProvider::new(JellyfinClient::new(), server.url(), TOKEN, USER_ID);

            let description = provider.resolve_playback("track").await.unwrap();

            assert_eq!(description.song.suffix.as_deref(), suffix);
            let representation = &description.representations[0];
            assert_eq!(
                representation.id.0,
                format!("jellyfin-original-{}", suffix.unwrap_or("unknown"))
            );
            assert_eq!(representation.codec.as_deref(), suffix);
            assert_eq!(representation.container.as_deref(), suffix);
            assert_eq!(
                representation.seek_mechanism,
                jellyfin_seek_mechanism(suffix)
            );
            // Missing codec metadata remains eligible for decoder sniffing.
            assert_eq!(
                crate::providers::select_playback_representation(description.representations)
                    .is_ok(),
                suffix != Some("unknown")
            );
            mock.assert_async().await;
        }
    }

    #[test]
    fn jellyfin_view_maps_music_library() {
        let view = JellyfinView {
            id: "lib1".to_string(),
            name: "Music".to_string(),
            view_type: "CollectionFolder".to_string(),
            collection_type: Some("music".to_string()),
        };

        let library = library_from_view(view).expect("music view should map");

        assert_eq!(library.id, "lib1");
        assert_eq!(library.name, "Music");
        assert_eq!(library.item_type, ItemType::Library);
        assert_eq!(library.cover_art_id.as_deref(), Some("lib1"));
    }

    #[test]
    fn jellyfin_item_maps_song_normalized_fields() {
        let item = JellyfinItem {
            id: "song-uuid".to_string(),
            provider_ids: None,
            name: "Track 1".to_string(),
            item_type: "Audio".to_string(),
            album: Some("Album A".to_string()),
            album_artist: Some("Artist A".to_string()),
            artists: Some(vec!["Artist A".to_string()]),
            index_number: Some(3),
            parent_index_number: Some(2),
            parent_id: Some("album-id".to_string()),
            album_id: Some("album-id".to_string()),
            artist_items: Some(vec![crate::api::NameIdPair {
                id: "artist-id".to_string(),
                name: "Artist A".to_string(),
            }]),
            container: None,
            production_year: None,
            recursive_item_count: None,
            song_count: None,
            cumulative_run_time_ticks: None,
            run_time_ticks: Some(215_000_0000),
            bitrate: Some(1_411_200),
            media_sources: Some(vec![MediaSource {
                size: Some(5_242_880),
                container: Some("flac".to_string()),
                bitrate: Some(1_411_200),
                media_streams: None,
            }]),
            image_tags: Some(std::collections::HashMap::from([(
                "Primary".to_string(),
                "image-etag".to_string(),
            )])),
            etag: Some("song-etag".to_string()),
            user_data: None,
            date_created: None,
            playlist_item_id: None,
        };

        let mut duet = item.clone();
        duet.artist_items
            .as_mut()
            .unwrap()
            .push(crate::api::NameIdPair {
                id: "second-artist".into(),
                name: "Artist B".into(),
            });
        let duet = song_from_item(duet);
        assert!(duet.provider_metadata.ambiguous_music_artist);
        assert_eq!(
            duet.provider_metadata.music_artist_ids,
            vec!["artist-id", "second-artist"]
        );
        let song = song_from_item(item);

        assert_eq!(song.id, "song-uuid");
        assert_eq!(song.duration_seconds, 215);
        assert_eq!(song.bitrate_kbps, Some(1_411));
        assert_eq!(song.track_number, Some(3));
        assert_eq!(song.disc_number, Some(2));
        assert_eq!(song.album_id.as_deref(), Some("album-id"));
        assert_eq!(song.artist_id.as_deref(), Some("artist-id"));
        assert_eq!(song.cover_art_id.as_deref(), Some("song-uuid"));
    }

    #[test]
    fn recording_provider_id_is_private_and_entity_specific() {
        let item: JellyfinItem = serde_json::from_value(serde_json::json!({
            "Id":"local", "Name":"Take", "Type":"Audio",
            "ProviderIds":{"MusicBrainzRecording":"189002e7-3285-4e2e-92a3-7f6c30d407a2", "MusicBrainzTrack":"aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa"}
        })).unwrap();
        assert!(
            serde_json::to_value(&item)
                .unwrap()
                .get("ProviderIds")
                .is_none()
        );
        let song = song_from_item(item);
        assert_eq!(
            song.provider_metadata
                .recording
                .as_ref()
                .and_then(|e| e.key())
                .map(|k| k.as_str()),
            Some("mbrec:1:189002e7-3285-4e2e-92a3-7f6c30d407a2:plain")
        );
        assert!(
            serde_json::to_value(&song)
                .unwrap()
                .get("providerMetadata")
                .is_none()
        );
        let wrong: JellyfinItem = serde_json::from_value(serde_json::json!({"Id":"local","Name":"Take","Type":"Audio","ProviderIds":{"MusicBrainzTrack":"189002e7-3285-4e2e-92a3-7f6c30d407a2"}})).unwrap();
        assert!(song_from_item(wrong).provider_metadata.recording.is_none());
        let multiple: JellyfinItem = serde_json::from_value(serde_json::json!({"Id":"local","Name":"Take","Type":"Audio","ProviderIds":{"MusicBrainzRecording":"189002e7-3285-4e2e-92a3-7f6c30d407a2","musicbrainzrecording":"aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa"}})).unwrap();
        assert!(
            song_from_item(multiple)
                .provider_metadata
                .recording
                .is_none()
        );
    }

    #[test]
    fn jellyfin_item_missing_optional_fields_remain_none() {
        let item = JellyfinItem {
            id: "song-uuid".to_string(),
            provider_ids: None,
            name: "Track 1".to_string(),
            item_type: "Audio".to_string(),
            album: None,
            album_artist: None,
            artists: None,
            index_number: None,
            parent_index_number: None,
            parent_id: None,
            album_id: None,
            artist_items: None,
            container: None,
            production_year: None,
            recursive_item_count: None,
            song_count: None,
            cumulative_run_time_ticks: None,
            run_time_ticks: None,
            bitrate: None,
            media_sources: None,
            image_tags: None,
            etag: None,
            user_data: None,
            date_created: None,
            playlist_item_id: None,
        };

        let song = song_from_item(item);

        assert_eq!(song.duration_seconds, 0);
        assert_eq!(song.bitrate_kbps, None);
        assert_eq!(song.track_number, None);
        assert_eq!(song.album_id, None);
        assert_eq!(song.artist_id, None);
        assert_eq!(song.cover_art_id, None);
    }

    #[tokio::test]
    async fn provider_exposes_capabilities() {
        let provider =
            JellyfinProvider::new(JellyfinClient::new(), "http://localhost", TOKEN, USER_ID);

        assert_eq!(provider.server_type(), ServerType::Jellyfin);
        assert_eq!(
            provider.capabilities(),
            Capabilities {
                open_subsonic: false,
                supports_changes_since: true,
                supports_server_transcoding: true,
                supports_playlist_write: true,
                browse: BrowseCapabilities {
                    list_modes: vec![
                        BrowseMode::Artists,
                        BrowseMode::Albums,
                        BrowseMode::Playlists,
                        BrowseMode::Tracks,
                        BrowseMode::Genres,
                        BrowseMode::RecentlyAdded,
                        BrowseMode::FrequentlyPlayed,
                        BrowseMode::RecentlyPlayed,
                        BrowseMode::Favorites,
                    ],
                },
            }
        );
    }

    #[tokio::test]
    async fn provider_lists_libraries_from_user_views() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/UserViews")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"lib1","Name":"Music","Type":"CollectionFolder","CollectionType":"music"},{"Id":"tv1","Name":"TV","Type":"CollectionFolder","CollectionType":"tvshows"}],"TotalRecordCount":2}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let libraries = provider.list_libraries().await.expect("libraries");

        assert_eq!(libraries.len(), 1);
        assert_eq!(libraries[0].id, "lib1");
    }

    #[tokio::test]
    async fn provider_get_album_returns_tracks() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _album = server
            .mock("GET", "/Items/album1")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("Fields".into(), "RecursiveItemCount,CumulativeRunTimeTicks".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Id":"album1","Name":"Album","Type":"MusicAlbum","AlbumArtist":"Artist","ProductionYear":2024,"RecursiveItemCount":1,"CumulativeRunTimeTicks":100000000}"#)
            .create_async()
            .await;
        let _tracks = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("ParentId".into(), "album1".into()),
                Matcher::UrlEncoded("IncludeItemTypes".into(), "Audio,MusicVideo".into()),
                Matcher::UrlEncoded("Fields".into(), "MediaSources,ProviderIds".into()),
                Matcher::UrlEncoded("Recursive".into(), "true".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"song1","Name":"Track","Type":"Audio","RunTimeTicks":100000000,"MediaSources":[{"Size":1000,"Bitrate":320000}]}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let album = provider.get_album("album1").await.expect("album");

        assert_eq!(album.album.id, "album1");
        assert_eq!(album.tracks.len(), 1);
        assert_eq!(album.tracks[0].bitrate_kbps, Some(320));
    }

    #[tokio::test]
    async fn provider_search_maps_artist_album_and_song_results() {
        let mut server = Server::new_async().await;
        let url = server.url();
        for (item_type, body) in [
            (
                "MusicArtist",
                r#"{"Items":[{"Id":"artist1","Name":"Artist","Type":"MusicArtist"}],"TotalRecordCount":1,"StartIndex":0}"#,
            ),
            (
                "MusicAlbum",
                r#"{"Items":[{"Id":"album1","Name":"Album","Type":"MusicAlbum","AlbumArtist":"Artist"}],"TotalRecordCount":1,"StartIndex":0}"#,
            ),
            (
                "Audio",
                r#"{"Items":[{"Id":"song1","Name":"Track","Type":"Audio","Album":"Album","AlbumArtist":"Artist","RunTimeTicks":100000000}],"TotalRecordCount":90,"StartIndex":0}"#,
            ),
        ] {
            server
                .mock("GET", "/Items")
                .match_query(Matcher::AllOf(vec![
                    Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                    Matcher::UrlEncoded("SearchTerm".into(), "Track".into()),
                    Matcher::UrlEncoded("IncludeItemTypes".into(), item_type.into()),
                    Matcher::UrlEncoded("Recursive".into(), "true".into()),
                    Matcher::UrlEncoded("Limit".into(), "50".into()),
                ]))
                .match_header(
                    "Authorization",
                    format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
                )
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(body)
                .expect(1)
                .create_async()
                .await;
        }

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let result = provider.search("Track").await.expect("search");

        assert_eq!(result.songs.len(), 1);
        assert_eq!(result.songs[0].title, "Track");
        assert_eq!(result.artists[0].name, "Artist");
        assert_eq!(result.albums[0].title, "Album");
        assert!(result.possibly_truncated);
    }

    #[tokio::test]
    async fn list_all_songs_page_enumerates_audio() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("IncludeItemTypes".into(), "Audio".into()),
                Matcher::UrlEncoded("Recursive".into(), "true".into()),
                Matcher::UrlEncoded("StartIndex".into(), "0".into()),
                Matcher::UrlEncoded("Limit".into(), "200".into()),
                Matcher::UrlEncoded("SortBy".into(), "Name".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"song1","Name":"Track","Type":"Audio","RunTimeTicks":100000000}],"TotalRecordCount":42,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let (songs, total) = provider
            .list_all_songs_page(None, 0, 200)
            .await
            .expect("list_all_songs_page");

        assert_eq!(total, 42);
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].id, "song1");
        assert_eq!(songs[0].title, "Track");
    }

    #[tokio::test]
    async fn provider_lists_and_gets_playlist_tracks() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _playlists = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("IncludeItemTypes".into(), "Playlist".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"playlist1","Name":"Road Trip","Type":"Playlist","RecursiveItemCount":1,"CumulativeRunTimeTicks":100000000}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;
        let _playlist = server
            .mock("GET", "/Items/playlist1")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Id":"playlist1","Name":"Road Trip","Type":"Playlist","RecursiveItemCount":1,"CumulativeRunTimeTicks":100000000}"#)
            .create_async()
            .await;
        let _tracks = server
            .mock("GET", "/Playlists/playlist1/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("Fields".into(), "MediaSources,ProviderIds".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[
                {"Id":"song3","Name":"Third","Type":"Audio","IndexNumber":3,"RunTimeTicks":100000000,"MediaSources":[{"Size":12345,"Container":"flac"}],"ProviderIds":{"MusicBrainzRecording":"189002e7-3285-4e2e-92a3-7f6c30d407a2"}},
                {"Id":"folder","Name":"Folder","Type":"Folder"},
                {"Id":"song1","Name":"First","Type":"Audio","IndexNumber":1},
                {"Id":"song3","Name":"Third","Type":"Audio","IndexNumber":3},
                {"Id":"video","Name":"Music Video","Type":"MusicVideo"}
            ],"TotalRecordCount":5,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let playlists = provider.list_playlists().await.expect("playlists");
        let playlist = provider.get_playlist("playlist1").await.expect("playlist");

        assert_eq!(playlists[0].name, "Road Trip");
        assert_eq!(playlist.playlist.duration_seconds, Some(10));
        assert_eq!(
            playlist
                .tracks
                .iter()
                .map(|track| track.id.as_str())
                .collect::<Vec<_>>(),
            vec!["song3", "song1", "song3", "video"]
        );
        assert_eq!(playlist.tracks[0].track_number, Some(3));
        assert_eq!(playlist.tracks[1].track_number, Some(1));
        assert_eq!(playlist.tracks[0].size_bytes, Some(12345));
        assert_eq!(playlist.tracks[0].suffix.as_deref(), Some("flac"));
        assert!(playlist.tracks[0].provider_metadata.recording.is_some());
        _tracks.assert_async().await;
    }

    #[tokio::test]
    async fn playback_playlist_retrieval_requests_a_server_side_limit() {
        let mut server = Server::new_async().await;
        let _tracks = server
            .mock("GET", "/Playlists/playlist2/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("Fields".into(), "MediaSources,ProviderIds".into()),
                Matcher::UrlEncoded("Limit".into(), "1".into()),
            ]))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"song3","Name":"Third","Type":"Audio","IndexNumber":3},{"Id":"song1","Name":"First","Type":"Audio","IndexNumber":1}],"TotalRecordCount":2,"StartIndex":0}"#)
            .create_async()
            .await;
        let provider = JellyfinProvider::new(JellyfinClient::new(), server.url(), TOKEN, USER_ID);
        let tracks = provider
            .get_playlist_tracks_bounded("playlist2", 1)
            .await
            .unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "song3");
        _tracks.assert_async().await;
    }

    #[tokio::test]
    async fn playlist_windows_count_playable_entries_across_raw_pages() {
        let mut server = Server::new_async().await;
        let mut first = vec![serde_json::json!({"Id":"folder","Name":"Folder","Type":"Folder"})];
        first.extend((1..200).map(|id| {
            serde_json::json!({
                "Id":format!("song{id}"), "Name":"Track", "Type":"Audio"
            })
        }));
        let first_page = server
            .mock("GET", "/Playlists/playlist2/Items")
            .match_query(Matcher::Regex(
                "^userId=user1&Fields=MediaSources%2CProviderIds&Limit=200$".into(),
            ))
            .with_status(200)
            .with_body(
                serde_json::json!({"Items":first,"TotalRecordCount":205,"StartIndex":0})
                    .to_string(),
            )
            .expect(2)
            .create_async()
            .await;
        let next_page = server
            .mock("GET", "/Playlists/playlist2/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("Limit".into(), "200".into()),
                Matcher::UrlEncoded("StartIndex".into(), "200".into()),
            ]))
            .with_status(200)
            .with_body(
                r#"{"Items":[
                {"Id":"folder2","Name":"Folder","Type":"Folder"},
                {"Id":"song200","Name":"Track","Type":"Audio"},
                {"Id":"song201","Name":"Track","Type":"Audio"},
                {"Id":"song202","Name":"Track","Type":"Audio"},
                {"Id":"song203","Name":"Track","Type":"Audio"}
            ],"TotalRecordCount":205,"StartIndex":200}"#,
            )
            .expect(2)
            .create_async()
            .await;
        let provider = JellyfinProvider::new(JellyfinClient::new(), server.url(), TOKEN, USER_ID);
        let first = provider
            .get_playlist_tracks_window("playlist2", 198, 3)
            .await
            .unwrap();
        let next = provider
            .get_playlist_tracks_window("playlist2", 201, 2)
            .await
            .unwrap();
        assert_eq!(
            first
                .iter()
                .map(|song| song.id.as_str())
                .collect::<Vec<_>>(),
            vec!["song199", "song200", "song201"]
        );
        assert_eq!(
            next.iter().map(|song| song.id.as_str()).collect::<Vec<_>>(),
            vec!["song202", "song203"]
        );
        first_page.assert_async().await;
        next_page.assert_async().await;
    }

    #[tokio::test]
    async fn bounded_playlist_skips_non_audio_prefix_and_zero_limit_makes_no_requests() {
        let mut server = Server::new_async().await;
        let prefix = server.mock("GET", "/Playlists/playlist2/Items")
            .match_query(Matcher::Regex("^userId=user1&Fields=MediaSources%2CProviderIds&Limit=1$".into()))
            .with_status(200)
            .with_body(r#"{"Items":[{"Id":"folder","Name":"Folder","Type":"Folder"}],"TotalRecordCount":2,"StartIndex":0}"#)
            .expect(1).create_async().await;
        let audio = server.mock("GET", "/Playlists/playlist2/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("Limit".into(), "1".into()),
                Matcher::UrlEncoded("StartIndex".into(), "1".into()),
            ]))
            .with_status(200)
            .with_body(r#"{"Items":[{"Id":"song","Name":"Song","Type":"Audio"}],"TotalRecordCount":2,"StartIndex":1}"#)
            .expect(1).create_async().await;
        let no_request = server
            .mock("GET", "/Playlists/zero/Items")
            .match_query(Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let provider = JellyfinProvider::new(JellyfinClient::new(), server.url(), TOKEN, USER_ID);
        assert!(
            provider
                .get_playlist_tracks_bounded("zero", 0)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            provider
                .get_playlist_tracks_window("zero", 400, 0)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            provider
                .get_playlist_tracks_bounded("playlist2", 1)
                .await
                .unwrap()[0]
                .id,
            "song"
        );
        prefix.assert_async().await;
        audio.assert_async().await;
        no_request.assert_async().await;
    }

    #[tokio::test]
    async fn playlist_reads_handle_empty_results_and_propagate_failures() {
        let mut server = Server::new_async().await;
        let playlist = server
            .mock("GET", "/Items/playlist1")
            .match_query(Matcher::Any)
            .with_status(200)
            .with_body(r#"{"Id":"playlist1","Name":"Empty","Type":"Playlist"}"#)
            .expect(2)
            .create_async()
            .await;
        let items = server
            .mock("GET", "/Playlists/playlist1/Items")
            .match_query(Matcher::Any)
            .with_status(200)
            .with_body(r#"{"Items":[],"TotalRecordCount":0,"StartIndex":0}"#)
            .expect(3)
            .create_async()
            .await;
        let provider = JellyfinProvider::new(JellyfinClient::new(), server.url(), TOKEN, USER_ID);
        assert!(
            provider
                .get_playlist("playlist1")
                .await
                .unwrap()
                .tracks
                .is_empty()
        );
        assert!(
            provider
                .get_playlist_tracks_bounded("playlist1", 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            provider
                .get_playlist_tracks_window("playlist1", 400, 10)
                .await
                .unwrap()
                .is_empty()
        );
        items.assert_async().await;
        items.remove_async().await;
        let failure = server
            .mock("GET", "/Playlists/playlist1/Items")
            .match_query(Matcher::Any)
            .with_status(500)
            .with_body("Playlist unavailable")
            .expect(3)
            .create_async()
            .await;
        assert!(
            provider
                .get_playlist("playlist1")
                .await
                .unwrap_err()
                .to_string()
                .contains("Playlist unavailable")
        );
        assert!(
            provider
                .get_playlist_tracks_bounded("playlist1", 10)
                .await
                .is_err()
        );
        assert!(
            provider
                .get_playlist_tracks_window("playlist1", 400, 10)
                .await
                .is_err()
        );
        failure.assert_async().await;
        playlist.assert_async().await;
    }

    #[tokio::test]
    async fn provider_creates_playlist_returns_server_id() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("POST", "/Playlists")
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .match_body(Matcher::PartialJson(serde_json::json!({
                "Name": "Road Trip",
                "MediaType": "Audio",
                "Ids": ["song1", "song2"],
                "UserId": USER_ID,
            })))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Id":"playlist99","Name":"Road Trip"}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        let id = provider
            .create_playlist("Road Trip", &["song1".to_string(), "song2".to_string()])
            .await
            .expect("create_playlist");

        assert_eq!(id, "playlist99");
    }

    #[tokio::test]
    async fn provider_renames_playlist_with_playlist_update_dto() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("POST", "/Playlists/playlist99")
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .match_body(Matcher::Json(serde_json::json!({
                "Name": "Renamed Road Trip",
            })))
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        provider
            .rename_playlist("playlist99", "Renamed Road Trip")
            .await
            .expect("rename_playlist");
    }

    #[tokio::test]
    async fn provider_add_to_playlist_posts_ids() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("POST", "/Playlists/playlist99/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("Ids".into(), "song1,song2".into()),
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
            ]))
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(204)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        provider
            .add_to_playlist("playlist99", &["song1".to_string(), "song2".to_string()])
            .await
            .expect("add_to_playlist");
    }

    #[tokio::test]
    async fn provider_remove_from_playlist_resolves_entry_ids_then_deletes() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _get = server
            .mock("GET", "/Playlists/playlist99/Items")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"Items":[
                    {"Id":"song1","Name":"Track 1","Type":"Audio","PlaylistItemId":"entry-a"},
                    {"Id":"song2","Name":"Track 2","Type":"Audio","PlaylistItemId":"entry-b"},
                    {"Id":"song3","Name":"Track 3","Type":"Audio","PlaylistItemId":"entry-c"}
                ],"TotalRecordCount":3,"StartIndex":0}"#,
            )
            .create_async()
            .await;
        let _delete = server
            .mock("DELETE", "/Playlists/playlist99/Items")
            .match_query(Matcher::UrlEncoded(
                "EntryIds".into(),
                "entry-a,entry-b".into(),
            ))
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(204)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        provider
            .remove_from_playlist("playlist99", &["song1".to_string(), "song2".to_string()])
            .await
            .expect("remove_from_playlist");
    }

    #[tokio::test]
    async fn provider_remove_from_playlist_respects_requested_duplicate_count() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _get = server
            .mock("GET", "/Playlists/playlist99/Items")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"Items":[
                    {"Id":"song1","Name":"Track 1","Type":"Audio","PlaylistItemId":"entry-a"},
                    {"Id":"song1","Name":"Track 1","Type":"Audio","PlaylistItemId":"entry-b"},
                    {"Id":"song2","Name":"Track 2","Type":"Audio","PlaylistItemId":"entry-c"}
                ],"TotalRecordCount":3,"StartIndex":0}"#,
            )
            .create_async()
            .await;
        let _delete = server
            .mock("DELETE", "/Playlists/playlist99/Items")
            .match_query(Matcher::UrlEncoded("EntryIds".into(), "entry-a".into()))
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(204)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        provider
            .remove_from_playlist("playlist99", &["song1".to_string()])
            .await
            .expect("remove_from_playlist should delete one duplicate");
    }

    #[tokio::test]
    async fn provider_remove_from_playlist_errors_when_match_lacks_playlist_item_id() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _get = server
            .mock("GET", "/Playlists/playlist99/Items")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"Items":[
                    {"Id":"song1","Name":"Track 1","Type":"Audio"}
                ],"TotalRecordCount":1,"StartIndex":0}"#,
            )
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        let result = provider
            .remove_from_playlist("playlist99", &["song1".to_string()])
            .await;

        assert!(
            matches!(result, Err(ProviderError::Deserialization(_))),
            "missing PlaylistItemId should be treated as malformed provider response, got: {:?}",
            result
        );
    }

    #[tokio::test]
    async fn provider_remove_from_playlist_skips_delete_when_no_entries_match() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _get = server
            .mock("GET", "/Playlists/playlist99/Items")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"song3","Name":"Track 3","Type":"Audio","PlaylistItemId":"entry-c"}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;
        // No DELETE mock — if DELETE is issued the test would fail (unexpected request)

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        // Removing tracks that are NOT in the playlist → should silently succeed
        provider
            .remove_from_playlist("playlist99", &["song1".to_string()])
            .await
            .expect("remove_from_playlist when no match should succeed");
    }

    #[tokio::test]
    async fn provider_delete_playlist_issues_delete_items_endpoint() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("DELETE", "/Items/playlist99")
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(204)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        provider
            .delete_playlist("playlist99")
            .await
            .expect("delete_playlist");
    }

    #[tokio::test]
    async fn provider_download_url_uses_direct_download_without_profile() {
        let provider = JellyfinProvider::new(
            JellyfinClient::new(),
            "http://host/jellyfin/",
            TOKEN,
            USER_ID,
        );

        let url = provider.download_url("song1", None).await.expect("url");

        assert_eq!(
            url,
            format!("http://host/jellyfin/Items/song1/Download?ApiKey={TOKEN}")
        );
    }

    #[tokio::test]
    async fn provider_download_url_normalizes_auth_query() {
        for (query, expected_token) in [
            ("format=mp3", TOKEN),
            ("ApiKey=existing&format=mp3", "existing"),
            ("api_key=legacy&format=mp3", "legacy"),
            ("ApiKey=&api_key=legacy&format=mp3", "legacy"),
            ("ApiKey=&api_key=&format=mp3", TOKEN),
            ("ApiKey=&ApiKey=valid&format=mp3", "valid"),
            (
                "api_key=old&ApiKey=preferred&ApiKey=duplicate&format=mp3",
                "preferred",
            ),
            ("note=api_key%3Dfake&format=mp3", TOKEN),
            ("ApiKey=encoded%2B%26%3D%23&format=mp3", "encoded+&=#"),
        ] {
            let mut server = Server::new_async().await;
            let playback = server.mock("POST", "/Items/song1/PlaybackInfo")
                .match_query(Matcher::Any)
                .with_status(200)
                .with_body(serde_json::json!({"MediaSources":[{"SupportsDirectPlay":false,"TranscodingUrl":format!("/stream?{query}#part")}]}).to_string())
                .create_async().await;
            let provider =
                JellyfinProvider::new(JellyfinClient::new(), server.url(), TOKEN, USER_ID);
            let result = provider
                .download_url(
                    "song1",
                    Some(&TranscodeProfile {max_sample_rate_hz: None, max_bit_depth: None, max_channels: None,
                        container: Some("mp3".into()),
                        audio_codec: None,
                        max_bitrate_kbps: None,
                    }),
                )
                .await
                .unwrap();
            let parsed = reqwest::Url::parse(&result).unwrap();
            assert_eq!(parsed.path(), "/stream");
            assert_eq!(parsed.fragment(), Some("part"));
            let pairs: Vec<_> = parsed.query_pairs().collect();
            assert_eq!(pairs.iter().filter(|(key, _)| key == "ApiKey").count(), 1);
            assert!(!pairs.iter().any(|(key, _)| key == "api_key"));
            assert!(
                pairs
                    .iter()
                    .any(|(key, value)| key == "ApiKey" && value == expected_token)
            );
            assert!(
                pairs
                    .iter()
                    .any(|(key, value)| key == "format" && value == "mp3")
            );
            if query.starts_with("note=") {
                assert!(
                    pairs
                        .iter()
                        .any(|(key, value)| key == "note" && value == "api_key=fake")
                );
            }
            playback.assert_async().await;
        }
        let provider = JellyfinProvider::new(
            JellyfinClient::new(),
            "http://host/jellyfin",
            "special+&=#token",
            USER_ID,
        );
        let url = provider.download_url("song1", None).await.unwrap();
        let parsed = reqwest::Url::parse(&url).unwrap();
        assert_eq!(
            parsed.query_pairs().collect::<Vec<_>>(),
            vec![("ApiKey".into(), "special+&=#token".into())]
        );
    }

    #[tokio::test]
    async fn provider_download_url_uses_playback_info_transcoding_url() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("POST", "/Items/song1/PlaybackInfo")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"MediaSources":[{"SupportsDirectPlay":false,"TranscodingUrl":"/Videos/song1/stream.mp3?api_key=redacted"}]}"#,
            )
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url.clone(), TOKEN, USER_ID);

        let resolved = provider
            .download_url(
                "song1",
                Some(&crate::providers::TranscodeProfile {max_sample_rate_hz: None, max_bit_depth: None, max_channels: None,
                    container: Some("mp3".to_string()),
                    audio_codec: Some("mp3".to_string()),
                    max_bitrate_kbps: Some(320),
                }),
            )
            .await
            .expect("url");

        assert_eq!(
            resolved,
            format!("{url}/Videos/song1/stream.mp3?ApiKey=redacted")
        );
    }

    #[tokio::test]
    async fn provider_cover_art_url_uses_primary_image_endpoint() {
        let provider = JellyfinProvider::new(
            JellyfinClient::new(),
            "http://host/jellyfin",
            TOKEN,
            USER_ID,
        );

        let url = provider.cover_art_url("item1").await.expect("url");

        assert_eq!(url, "http://host/jellyfin/Items/item1/Images/Primary");
    }

    #[tokio::test]
    async fn provider_scrobble_reports_played() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("POST", "/UserPlayedItems/song1")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(204)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        provider
            .scrobble(crate::providers::ScrobbleRequest {
                song_id: "song1".to_string(),
                submission: ScrobbleSubmission::Played,
                position_seconds: None,
                played_at_unix_seconds: None,
            })
            .await
            .expect("scrobble");
    }

    #[tokio::test]
    async fn provider_changes_since_sends_min_date_last_saved() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("minDateLastSaved".into(), "2026-05-09T10:00:00Z".into()),
                Matcher::UrlEncoded("Fields".into(), "MediaSources,ProviderIds".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"song1","Name":"Track","Type":"Audio","Etag":"v1"},{"Id":"album1","Name":"Album","Type":"MusicAlbum"}],"TotalRecordCount":2,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let changes = provider
            .changes_since(Some("2026-05-09T10:00:00Z"))
            .await
            .expect("changes");

        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].item.item_type, ItemType::Song);
        assert_eq!(changes[0].change_type, ChangeType::Updated);
        assert_eq!(changes[0].version.as_deref(), Some("v1"));
        assert_eq!(changes[1].item.item_type, ItemType::Album);
    }

    #[tokio::test]
    async fn provider_changes_since_accepts_missing_token() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("Fields".into(), "MediaSources,ProviderIds".into()),
            ]))
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[],"TotalRecordCount":0,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let changes = provider.changes_since(None).await.expect("changes");

        assert!(changes.is_empty());
    }

    #[tokio::test]
    async fn provider_changes_since_invalid_token_returns_error() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items")
            .match_query(Matcher::Any)
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body("not valid json{{{")
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let result = provider
            .changes_since(Some("not-a-valid-iso-timestamp"))
            .await;

        assert!(
            matches!(result, Err(ProviderError::Deserialization(_))),
            "invalid response body should map to Deserialization error, got: {:?}",
            result
        );
    }

    #[tokio::test]
    async fn provider_list_artists_returns_artist_list() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Artists/AlbumArtists")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("SortBy".into(), "SortName".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"artist1","Name":"The Beatles","Type":"MusicArtist","RecursiveItemCount":13}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let (artists, total) = provider
            .list_artists(None, None, 0, 0)
            .await
            .expect("artists");

        assert_eq!(total, 1);
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0].id, "artist1");
        assert_eq!(artists[0].name, "The Beatles");
        assert_eq!(artists[0].album_count, Some(13));
    }

    #[tokio::test]
    async fn provider_get_artist_uses_album_artist_ids_query() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _artist = server
            .mock("GET", "/Items/artist1")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Id":"artist1","Name":"The Beatles","Type":"MusicArtist","RecursiveItemCount":13}"#)
            .create_async()
            .await;
        let _albums = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("AlbumArtistIds".into(), "artist1".into()),
                Matcher::UrlEncoded("IncludeItemTypes".into(), "MusicAlbum".into()),
                Matcher::UrlEncoded("Recursive".into(), "true".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"album1","Name":"Abbey Road","Type":"MusicAlbum","ProductionYear":1969}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let artist = provider.get_artist("artist1").await.expect("artist");

        assert_eq!(artist.artist.id, "artist1");
        assert_eq!(artist.albums.len(), 1);
        assert_eq!(artist.albums[0].id, "album1");
    }

    #[tokio::test]
    async fn radio_artist_start_fetches_bounded_tracks_without_expanding_every_album() {
        use crate::playback::selection::{self, SelectionKind, SelectionSource};
        let mut server = Server::new_async().await;
        let tracks = server.mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("AlbumArtistIds".into(), "late-artist".into()),
                Matcher::UrlEncoded("IncludeItemTypes".into(), "Audio".into()),
                Matcher::UrlEncoded("StartIndex".into(), "0".into()),
                Matcher::UrlEncoded("Limit".into(), "400".into()),
                Matcher::UrlEncoded("Fields".into(), "MediaSources,ProviderIds,ArtistItems".into()),
            ]))
            .with_status(200).with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"track","Name":"Song","Type":"Audio","ArtistItems":[{"Id":"late-artist","Name":"Warrant"}]}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async().await;
        let provider = JellyfinProvider::new(JellyfinClient::new(), server.url(), TOKEN, USER_ID);
        let source = SelectionSource {
            server_id: "portable".into(),
            kind: SelectionKind::Artist,
            ref_id: "late-artist".into(),
        };
        let pool = selection::fetch_source(&provider, &source)
            .await
            .expect("bounded artist source");
        assert_eq!(pool.tracks.len(), 1);
        assert_eq!(pool.tracks[0].id, "track");
        assert_eq!(pool.tracks[0].artist_id.as_deref(), Some("late-artist"));
        tracks.assert_async().await;
    }

    #[tokio::test]
    async fn radio_artist_native_windows_resume_at_the_next_track_offset() {
        use crate::playback::selection::{self, RadioSourceCursor, SelectionKind, SelectionSource};
        let mut server = Server::new_async().await;
        let first = server.mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("AlbumArtistIds".into(), "artist".into()),
                Matcher::UrlEncoded("StartIndex".into(), "0".into()),
                Matcher::UrlEncoded("Limit".into(), "400".into()),
            ]))
            .with_status(200).with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"first","Name":"First","Type":"Audio"}],"TotalRecordCount":2,"StartIndex":0}"#)
            .create_async().await;
        let second = server.mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("AlbumArtistIds".into(), "artist".into()),
                Matcher::UrlEncoded("StartIndex".into(), "1".into()),
            ]))
            .with_status(200).with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"second","Name":"Second","Type":"Audio"}],"TotalRecordCount":2,"StartIndex":1}"#)
            .create_async().await;
        let provider = JellyfinProvider::new(JellyfinClient::new(), server.url(), TOKEN, USER_ID);
        let source = SelectionSource {
            server_id: "portable".into(),
            kind: SelectionKind::Artist,
            ref_id: "artist".into(),
        };
        let (page, cursor) =
            selection::fetch_radio_window(&provider, &source, RadioSourceCursor::default())
                .await
                .unwrap();
        assert_eq!(page.tracks[0].id, "first");
        // Round trip the same cursor that durable Radio stores for reconnects.
        let restored =
            serde_json::from_str(&serde_json::to_string(&cursor.unwrap()).unwrap()).unwrap();
        let (page, next) = selection::fetch_radio_window(&provider, &source, restored)
            .await
            .unwrap();
        assert_eq!(page.tracks[0].id, "second");
        assert!(next.is_none());
        first.assert_async().await;
        second.assert_async().await;
    }

    #[tokio::test]
    async fn radio_artist_autocomplete_search_is_paged_and_resolves_an_off_page_name() {
        use crate::playback::selection::{self, SelectionKind, SelectionSource};
        let mut server = Server::new_async().await;
        let search = server.mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("SearchTerm".into(), "Warrant".into()),
                Matcher::UrlEncoded("IncludeItemTypes".into(), "MusicArtist".into()),
                Matcher::UrlEncoded("StartIndex".into(), "400".into()),
                Matcher::UrlEncoded("Limit".into(), "401".into()),
            ]))
            .with_status(200).with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"late","Name":"Warrant","Type":"MusicArtist"}],"TotalRecordCount":401,"StartIndex":400}"#)
            .create_async().await;
        let artist = server
            .mock("GET", "/Items/late")
            .match_query(Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Id":"late","Name":"Warrant","Type":"MusicArtist"}"#)
            .create_async()
            .await;
        let albums = server
            .mock("GET", "/Items")
            .match_query(Matcher::UrlEncoded("AlbumArtistIds".into(), "late".into()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[],"TotalRecordCount":0,"StartIndex":0}"#)
            .create_async()
            .await;
        let provider = JellyfinProvider::new(JellyfinClient::new(), server.url(), TOKEN, USER_ID);
        let page = selection::search_options_page(&provider, SelectionKind::Artist, 400, "Warrant")
            .await
            .unwrap();
        assert_eq!(page.options[0].id, "late");
        assert!(!page.has_more);
        let selected = selection::resolve_option(
            &provider,
            &SelectionSource {
                server_id: "portable".into(),
                kind: SelectionKind::Artist,
                ref_id: "late".into(),
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(selected.name, "Warrant");
        search.assert_async().await;
        artist.assert_async().await;
        albums.assert_async().await;
    }

    #[tokio::test]
    async fn provider_maps_401_to_auth_error() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/UserViews")
            .match_query(Matcher::Any)
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(401)
            .with_body("Unauthorized")
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let result = provider.list_libraries().await;

        assert!(
            matches!(result, Err(ProviderError::Auth(_))),
            "HTTP 401 should map to ProviderError::Auth, got: {:?}",
            result
        );
    }

    #[tokio::test]
    async fn provider_maps_404_to_not_found_error() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items/missing-id")
            .match_query(Matcher::Any)
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(404)
            .with_body("Not Found")
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let result = provider.get_album("missing-id").await;

        assert!(
            matches!(result, Err(ProviderError::NotFound { .. })),
            "HTTP 404 should map to ProviderError::NotFound, got: {:?}",
            result
        );
    }

    #[tokio::test]
    async fn provider_maps_malformed_json_to_deserialization_error() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/UserViews")
            .match_query(Matcher::Any)
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body("{not valid json}")
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let result = provider.list_libraries().await;

        assert!(
            matches!(result, Err(ProviderError::Deserialization(_))),
            "malformed JSON should map to ProviderError::Deserialization, got: {:?}",
            result
        );
    }

    #[tokio::test]
    async fn provider_scrobble_playing_returns_unsupported_capability() {
        let provider =
            JellyfinProvider::new(JellyfinClient::new(), "http://localhost", TOKEN, USER_ID);

        let result = provider
            .scrobble(crate::providers::ScrobbleRequest {
                song_id: "song1".to_string(),
                submission: ScrobbleSubmission::Playing,
                position_seconds: None,
                played_at_unix_seconds: None,
            })
            .await;

        assert!(
            matches!(result, Err(ProviderError::UnsupportedCapability(_))),
            "ScrobbleSubmission::Playing should return UnsupportedCapability, got: {:?}",
            result
        );
    }

    #[tokio::test]
    async fn provider_list_genres_calls_music_genres_endpoint() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/MusicGenres")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("Recursive".into(), "true".into()),
                Matcher::UrlEncoded("StartIndex".into(), "0".into()),
                Matcher::UrlEncoded("Limit".into(), "50".into()),
                Matcher::UrlEncoded("Fields".into(), "RecursiveItemCount".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"genre1","Name":"Rock","Type":"MusicGenre","RecursiveItemCount":42,"ImageTags":{"Primary":"abc123"}}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        let (genres, total) = provider.list_genres(None, 0, 50).await.expect("genres");

        assert_eq!(total, 1);
        assert_eq!(genres.len(), 1);
        assert_eq!(genres[0].id, "genre1");
        assert_eq!(genres[0].name, "Rock");
        assert_eq!(genres[0].song_count, Some(42));
        assert_eq!(genres[0].cover_art_id.as_deref(), Some("genre1")); // ImageTags.Primary present → id used
    }

    #[tokio::test]
    async fn provider_get_genre_tracks_uses_genre_ids_param() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("GenreIds".into(), "genre1".into()),
                Matcher::UrlEncoded("Fields".into(), "MediaSources,UserData,DateCreated,ProviderIds".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"song1","Name":"Rock Track","Type":"Audio","RunTimeTicks":200000000}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        let (tracks, total) = provider
            .get_genre_tracks("genre1", 0, 50)
            .await
            .expect("tracks");

        assert_eq!(total, 1);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "song1");
    }

    #[tokio::test]
    async fn provider_list_recently_added_returns_albums_sorted_by_date_created_descending() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("IncludeItemTypes".into(), "MusicAlbum".into()),
                Matcher::UrlEncoded("SortBy".into(), "DateCreated".into()),
                Matcher::UrlEncoded("SortOrder".into(), "Descending".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"album1","Name":"New Album","Type":"MusicAlbum","AlbumArtist":"The Artist","ProductionYear":2024}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        let (albums, total) = provider
            .list_recently_added(None, 0, 50)
            .await
            .expect("albums");

        assert_eq!(total, 1);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].id, "album1");
        assert_eq!(albums[0].title, "New Album");
        assert_eq!(albums[0].artist_name.as_deref(), Some("The Artist"));
    }

    #[tokio::test]
    async fn provider_list_frequently_played_sorts_by_play_count_descending() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("SortBy".into(), "PlayCount".into()),
                Matcher::UrlEncoded("SortOrder".into(), "Descending".into()),
                Matcher::UrlEncoded("Fields".into(), "MediaSources,UserData,DateCreated,ProviderIds".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"song1","Name":"Played Track","Type":"Audio","UserData":{"PlayCount":15,"IsFavorite":false}}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        let (tracks, total) = provider
            .list_frequently_played(None, 0, 50)
            .await
            .expect("tracks");

        assert_eq!(total, 1);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "song1");
        assert_eq!(tracks[0].play_count, Some(15));
    }

    #[tokio::test]
    async fn provider_list_recently_played_sorts_by_date_played_descending() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("SortBy".into(), "DatePlayed".into()),
                Matcher::UrlEncoded("SortOrder".into(), "Descending".into()),
                Matcher::UrlEncoded("Fields".into(), "MediaSources,UserData,DateCreated,ProviderIds".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"song1","Name":"Played Track","Type":"Audio","UserData":{"PlayCount":3,"IsFavorite":false,"LastPlayedDate":"2024-04-01T10:00:00Z"}}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        let (tracks, total) = provider
            .list_recently_played(None, 0, 50)
            .await
            .expect("tracks");

        assert_eq!(total, 1);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "song1");
        assert_eq!(
            tracks[0].last_played_at.as_deref(),
            Some("2024-04-01T10:00:00Z")
        );
    }

    #[tokio::test]
    async fn provider_list_favorites_filters_is_favorite_true() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("IsFavorite".into(), "true".into()),
                Matcher::UrlEncoded("Fields".into(), "MediaSources,UserData,DateCreated,ProviderIds".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"fav1","Name":"Favorite Track","Type":"Audio","UserData":{"PlayCount":0,"IsFavorite":true}}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        let (tracks, total) = provider.list_favorites(None, 0, 50).await.expect("tracks");

        assert_eq!(total, 1);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "fav1");
        assert_eq!(tracks[0].is_favorite, Some(true));
    }

    #[tokio::test]
    async fn provider_list_favorite_items_maps_artists_albums_and_songs() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("IncludeItemTypes".into(), "MusicArtist,MusicAlbum,Audio".into()),
                Matcher::UrlEncoded("IsFavorite".into(), "true".into()),
                Matcher::UrlEncoded("SortBy".into(), "SortName".into()),
                Matcher::UrlEncoded("SortOrder".into(), "Ascending".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"Items":[
                    {"Id":"artist1","Name":"Favorite Artist","Type":"MusicArtist","RecursiveItemCount":2},
                    {"Id":"album1","Name":"Favorite Album","Type":"MusicAlbum","AlbumArtist":"Favorite Artist","ArtistItems":[{"Id":"artist1","Name":"Favorite Artist"}],"RecursiveItemCount":10},
                    {"Id":"song1","Name":"Favorite Track","Type":"Audio","AlbumId":"album1","Album":"Favorite Album","ArtistItems":[{"Id":"artist1","Name":"Favorite Artist"}],"RunTimeTicks":200000000,"UserData":{"IsFavorite":true}}
                ],"TotalRecordCount":3,"StartIndex":0}"#,
            )
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        let favorites = provider
            .list_favorite_items(None)
            .await
            .expect("favorite items");

        assert_eq!(favorites.artists.len(), 1);
        assert_eq!(favorites.albums.len(), 1);
        assert_eq!(favorites.songs.len(), 1);
        assert_eq!(favorites.artists[0].id, "artist1");
        assert_eq!(favorites.albums[0].id, "album1");
        assert_eq!(favorites.albums[0].artist_id.as_deref(), Some("artist1"));
        assert_eq!(favorites.songs[0].id, "song1");
        assert_eq!(favorites.songs[0].album_id.as_deref(), Some("album1"));
        assert_eq!(favorites.songs[0].artist_id.as_deref(), Some("artist1"));
        assert_eq!(favorites.songs[0].is_favorite, Some(true));
    }

    #[tokio::test]
    async fn provider_reorder_playlist_issues_move_calls_in_selection_sort_order() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _get = server
            .mock("GET", "/Playlists/playlist99/Items")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"Items":[
                    {"Id":"song1","Name":"Track 1","Type":"Audio","PlaylistItemId":"entry-a"},
                    {"Id":"song2","Name":"Track 2","Type":"Audio","PlaylistItemId":"entry-b"}
                ],"TotalRecordCount":2,"StartIndex":0}"#,
            )
            .create_async()
            .await;
        // Want order: song2, song1 → selection sort moves entry-b to index 0
        let _move = server
            .mock("POST", "/Playlists/playlist99/Items/entry-b/Move/0")
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(204)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        provider
            .reorder_playlist("playlist99", &["song2".to_string(), "song1".to_string()])
            .await
            .expect("reorder_playlist");
    }

    #[tokio::test]
    async fn provider_reorder_playlist_issues_no_moves_when_already_sorted() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _get = server
            .mock("GET", "/Playlists/playlist99/Items")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"Items":[
                    {"Id":"song1","Name":"Track 1","Type":"Audio","PlaylistItemId":"entry-a"},
                    {"Id":"song2","Name":"Track 2","Type":"Audio","PlaylistItemId":"entry-b"}
                ],"TotalRecordCount":2,"StartIndex":0}"#,
            )
            .create_async()
            .await;
        // No POST mock — if a Move is issued the test would fail (unexpected request)

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        provider
            .reorder_playlist("playlist99", &["song1".to_string(), "song2".to_string()])
            .await
            .expect("reorder_playlist already sorted should succeed without moves");
    }

    #[tokio::test]
    async fn provider_reorder_playlist_multi_move_keeps_local_mirror_in_sync() {
        // 3 entries requiring 2 moves — exercises the local-mirror index math across
        // successive moves (a single-move test cannot catch a mirror/server desync). (Code review 11.9)
        let mut server = Server::new_async().await;
        let url = server.url();
        let _get = server
            .mock("GET", "/Playlists/playlist99/Items")
            .match_query(Matcher::UrlEncoded("userId".into(), USER_ID.into()))
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"Items":[
                    {"Id":"song1","Name":"Track 1","Type":"Audio","PlaylistItemId":"entry-a"},
                    {"Id":"song2","Name":"Track 2","Type":"Audio","PlaylistItemId":"entry-b"},
                    {"Id":"song3","Name":"Track 3","Type":"Audio","PlaylistItemId":"entry-c"}
                ],"TotalRecordCount":3,"StartIndex":0}"#,
            )
            .create_async()
            .await;
        // Want order song3, song2, song1 → selection sort issues exactly:
        //   move entry-c to index 0, then (mirror updated) move entry-b to index 1.
        let move_c = server
            .mock("POST", "/Playlists/playlist99/Items/entry-c/Move/0")
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(204)
            .expect(1)
            .create_async()
            .await;
        let move_b = server
            .mock("POST", "/Playlists/playlist99/Items/entry-b/Move/1")
            .match_header(
                "Authorization",
                format!("MediaBrowser Token=\"{}\"", TOKEN).as_str(),
            )
            .with_status(204)
            .expect(1)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);
        provider
            .reorder_playlist(
                "playlist99",
                &[
                    "song3".to_string(),
                    "song2".to_string(),
                    "song1".to_string(),
                ],
            )
            .await
            .expect("reorder_playlist");

        move_c.assert_async().await;
        move_b.assert_async().await;
    }

    #[tokio::test]
    async fn provider_list_tracks_by_artist_uses_album_artist_ids() {
        let mut server = Server::new_async().await;
        let url = server.url();
        let _mock = server
            .mock("GET", "/Items")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("userId".into(), USER_ID.into()),
                Matcher::UrlEncoded("AlbumArtistIds".into(), "artist1".into()),
                Matcher::UrlEncoded("IncludeItemTypes".into(), "Audio".into()),
                Matcher::UrlEncoded("Recursive".into(), "true".into()),
            ]))
            .match_header("Authorization", format!("MediaBrowser Token=\"{}\"", TOKEN).as_str())
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"Items":[{"Id":"track1","Name":"Highway to Hell","Type":"Audio","Artists":["AC/DC"],"AlbumArtist":"AC/DC","Album":"Highway to Hell","Duration":208}],"TotalRecordCount":1,"StartIndex":0}"#)
            .create_async()
            .await;

        let provider = JellyfinProvider::new(JellyfinClient::new(), url, TOKEN, USER_ID);

        let page = provider
            .list_tracks(TrackListFilter {
                artist_id: Some("artist1".to_string()),
                album_id: None,
                library_id: None,
                letter: None,
                start_index: 0,
                limit: 50,
            })
            .await
            .expect("list_tracks");

        assert_eq!(page.tracks.len(), 1);
        assert_eq!(page.tracks[0].id, "track1");
        assert_eq!(page.total, 1);
    }
}
#[test]
fn seek_capability_is_limited_to_verified_jellyfin_original_candidates() {
    for suffix in [Some("wav"), Some("WAVE"), Some(".Wav")] {
        assert_eq!(
            jellyfin_seek_mechanism(suffix),
            Some(PlaybackSeekMechanism::JellyfinOriginalPcmWav)
        );
    }
    assert_eq!(
        jellyfin_seek_mechanism(Some("m4a")),
        Some(PlaybackSeekMechanism::JellyfinOriginalM4a)
    );
    for suffix in [Some("opus"), Some("OGA"), Some(".Opus"), Some("ogg")] {
        assert_eq!(
            jellyfin_seek_mechanism(suffix),
            Some(PlaybackSeekMechanism::JellyfinOriginalOpus)
        );
    }
    assert_eq!(
        jellyfin_seek_mechanism(Some("MP3")),
        Some(PlaybackSeekMechanism::JellyfinOriginalMp3)
    );
    assert_eq!(
        jellyfin_seek_mechanism(Some("flac")),
        Some(PlaybackSeekMechanism::JellyfinOriginalFlac)
    );
    for suffix in [None, Some("aac"), Some("alac"), Some("wav?transcoded=true")] {
        assert_eq!(jellyfin_seek_mechanism(suffix), None);
    }
}

#[cfg(test)]
mod source_audio_sync_tests {
    use super::*;

    #[test]
    fn song_uses_audio_bitrate_instead_of_container_overhead_and_keeps_resolution() {
        let item: JellyfinItem = serde_json::from_value(serde_json::json!({"Id":"track","Name":"Track","Type":"Audio",
            "Bitrate":323634,"RunTimeTicks":2400000000u64,"MediaSources":[{"Size":9709020,"Container":"mp3","Bitrate":323634,
                "MediaStreams":[{"Type":"Audio","BitRate":320000,"SampleRate":44100,"BitDepth":16,"Channels":2}]}]})).unwrap();
        let song = song_from_item(item);
        assert_eq!(song.bitrate_kbps, Some(320));
        assert_eq!(song.provider_metadata.source_audio.sample_rate_hz, Some(44_100));
        assert_eq!(song.provider_metadata.source_audio.bit_depth, Some(16));
        assert_eq!(song.provider_metadata.source_audio.channels, Some(2));
        assert_eq!(song.provider_metadata.source_audio.average_bitrate_bps, Some(323_634));
        let profile = serde_json::json!({"MusicStreamingTranscodingBitrate":320000,
            "DirectPlayProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}],
            "TranscodingProfiles":[{"Type":"Audio","Container":"mp3","AudioCodec":"mp3"}]});
        assert_eq!(crate::sync::planned_song_bytes(&song, Some(&profile), None), 9_709_020);
    }

    #[test]
    fn stream_only_bitrate_is_available_to_song_and_raw_desired_adapters() {
        let item: JellyfinItem = serde_json::from_value(serde_json::json!({"Id":"track","Name":"Track","Type":"Audio",
            "MediaSources":[{"Container":"m4a","MediaStreams":[{"Type":"Audio","BitRate":128000}]}]})).unwrap();
        assert_eq!(item.audio_bitrate_bps(), Some(128_000));
        assert_eq!(song_from_item(item).bitrate_kbps, Some(128));
    }

    #[test]
    fn requested_profile_retains_effective_audio_limits_as_server_conditions() {
        let profile = TranscodeProfile { container: Some("flac".into()), audio_codec: Some("flac".into()),
            max_sample_rate_hz: Some(96_000), max_bit_depth: Some(24), max_channels: Some(2), ..Default::default() };
        let json = transcode_profile_to_device_profile(&profile);
        assert_eq!(json["MaxAudioSampleRate"], 96_000);
        assert_eq!(json["TranscodingProfiles"][0]["MaxAudioChannels"], "2");
        let conditions = json["CodecProfiles"][0]["Conditions"].as_array().unwrap();
        for (property, value) in [("AudioSampleRate", "96000"), ("AudioBitDepth", "24"), ("AudioChannels", "2")] {
            assert!(conditions.iter().any(|c| c["Property"] == property && c["Value"] == value && c["Condition"] == "LessThanEqual"));
        }
    }
}
