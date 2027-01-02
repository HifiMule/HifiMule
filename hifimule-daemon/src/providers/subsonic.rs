use crate::domain::models::{
    Album, AlbumLoudnessEvidence, AlbumWithTracks, Artist, ArtistWithAlbums, ChangeEvent,
    ChangeType, Genre, ItemRef, ItemType, Kbps, Library, Playlist, PlaylistWithTracks,
    SearchResult, Seconds, Song,
};
use crate::providers::{
    BrowseCapabilities, BrowseMode, Capabilities, CredentialKind, LiveStatusRequest, MediaProvider,
    PlaybackDescription, PlaybackProvenance, PlaybackRepresentation, PlaybackRequest,
    ProviderChangeContext, ProviderChangeMetadata, ProviderCredentials, ProviderError,
    ProviderSyncedSong, SUBSONIC_PLAYLISTS_LIBRARY_ID, ScrobbleRequest, ScrobbleSubmission,
    ServerType, TrackListFilter, TrackListPage, TranscodeProfile,
};
use async_trait::async_trait;
use md5::{Digest, Md5};
use reqwest::Url;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::{
    collections::{HashMap, HashSet},
    fmt,
};
use uuid::Uuid;

const CLIENT_NAME: &str = "hifimule";
const API_VERSION: &str = "1.16.1";
const REDACTED: &str = "[REDACTED]";
const SUBSONIC_SECRET_QUERY_KEYS: &[&str] = &["password", "u", "p", "t", "s"];
const SONG_CHANGE_PAGE_SIZE: usize = 500;
const PLAYBACK_PLAYLIST_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
#[cfg(not(test))]
const MAX_SONG_DUMP_PAGES: usize = 2000;
#[cfg(test)]
const MAX_SONG_DUMP_PAGES: usize = 2;

#[derive(Clone)]
pub struct SubsonicProvider {
    client: SubsonicClient,
    open_subsonic: bool,
    server_version: Option<String>,
}

impl fmt::Debug for SubsonicProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubsonicProvider")
            .field("client", &self.client)
            .field("open_subsonic", &self.open_subsonic)
            .field("server_version", &self.server_version)
            .finish()
    }
}

impl SubsonicProvider {
    pub async fn connect(credentials: ProviderCredentials) -> Result<Self, ProviderError> {
        let client = SubsonicClient::from_credentials(credentials)?;
        let ping = client.ping().await?;

        Ok(Self {
            client,
            open_subsonic: ping.open_subsonic,
            server_version: ping.server_version,
        })
    }

    pub fn from_stored_config(
        credentials: ProviderCredentials,
        open_subsonic: bool,
        server_version: Option<String>,
    ) -> Result<Self, ProviderError> {
        let client = SubsonicClient::from_credentials(credentials)?;
        Ok(Self {
            client,
            open_subsonic,
            server_version,
        })
    }

    #[cfg(test)]
    fn from_client_for_tests(client: SubsonicClient, open_subsonic: bool) -> Self {
        Self {
            client,
            open_subsonic,
            server_version: None,
        }
    }

    async fn full_song_dump_changes(&self) -> Result<Vec<ChangeEvent>, ProviderError> {

        let mut lifecycle = crate::sync_logging::Step::current("subsonic_full_song_dump");
        let result: Result<Vec<ChangeEvent>, ProviderError> = async {
        let mut changes = Vec::new();
        let mut offset = 0usize;
        let mut pages_fetched = 0usize;
        loop {
            let page = self
                .client
                .search3_paged("", Some(SONG_CHANGE_PAGE_SIZE), Some(offset))
                .await?;
            let songs = page.search_result3.song;
            let count = songs.len();
            changes.extend(songs.into_iter().map(song_created_event));
            pages_fetched += 1;
            if count < SONG_CHANGE_PAGE_SIZE {
                break;
            }
            if pages_fetched >= MAX_SONG_DUMP_PAGES {
                return Err(ProviderError::UnsupportedCapability(format!(
                    "Subsonic full-library dump exceeded {MAX_SONG_DUMP_PAGES} pages without a partial page"
                )));
            }
            offset += SONG_CHANGE_PAGE_SIZE;
        }
        Ok(changes)
        }.await;
        lifecycle.finish(if result.is_err() { "failed" } else { "success" }, result.as_ref().map_or(0, Vec::len));
        result

    }

    async fn album_fallback_changes(
        &self,
        context: &ProviderChangeContext,
    ) -> Result<Vec<ChangeEvent>, ProviderError> {

        let mut lifecycle = crate::sync_logging::Step::current("subsonic_album_fallback");
        let result: Result<Vec<ChangeEvent>, ProviderError> = async {
        let mut by_album: HashMap<String, Vec<&ProviderSyncedSong>> = HashMap::new();
        for song in &context.synced_songs {
            if let Some(album_id) = song.album_id.as_deref().filter(|id| !id.is_empty()) {
                by_album.entry(album_id.to_string()).or_default().push(song);
            }
        }

        let mut changes = Vec::new();
        let mut albums: Vec<_> = by_album.into_iter().collect();
        albums.sort_by(|left, right| left.0.cmp(&right.0));
        let synced_album_ids: HashSet<&str> = context
            .synced_album_ids
            .iter()
            .map(String::as_str)
            .collect();
        for (album_id, expected) in albums {
            let album = self.client.get_album(&album_id).await?;
            changes.extend(album_song_changes(
                &expected,
                &album.album.song,
                synced_album_ids.contains(album_id.as_str()),
            ));
        }
        Ok(changes)
        }.await;
        lifecycle.finish(if result.is_err() { "failed" } else { "success" }, result.as_ref().map_or(0, Vec::len));
        result

    }

    fn change_metadata_from_version(version: Option<&str>) -> Option<ProviderChangeMetadata> {
        let version = version?;
        let payload = version.strip_prefix("subsonic:")?;
        let parts: Vec<&str> = payload.splitn(5, '|').collect();
        if parts.len() != 5 {
            return None;
        }
        let clean = |value: &str| {
            if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            }
        };
        Some(ProviderChangeMetadata {
            album_id: clean(parts[1]),
            size: parts[2].parse::<u64>().ok(),
            content_type: clean(parts[3]),
            suffix: clean(parts[4]),
        })
    }

    fn ensure_open_subsonic_history(&self, mode: &str) -> Result<(), ProviderError> {
        if self.open_subsonic {
            Ok(())
        } else {
            Err(ProviderError::UnsupportedCapability(format!(
                "{mode} requires OpenSubsonic history support"
            )))
        }
    }

    async fn history_songs_from_album_list(
        &self,
        album_list_type: &str,
    ) -> Result<Vec<SongDto>, ProviderError> {
        let albums = self
            .client
            .get_album_list2_all_by_type(album_list_type)
            .await?
            .album_list2
            .album;
        let mut songs = Vec::new();
        for album in albums {
            let album = self.client.get_album(&album.id).await?;
            songs.extend(album.album.song);
        }
        Ok(songs)
    }
}

fn navidrome_seek_mechanism(
    suffix: Option<&str>,
) -> Option<crate::providers::PlaybackSeekMechanism> {
    use crate::providers::PlaybackSeekMechanism;

    match suffix?
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "wav" | "wave" => Some(PlaybackSeekMechanism::NavidromeOriginalPcmWav),
        "m4a" => Some(PlaybackSeekMechanism::NavidromeOriginalM4a),
        "opus" | "oga" | "ogg" => Some(PlaybackSeekMechanism::NavidromeOriginalOpus),
        "mp3" => Some(PlaybackSeekMechanism::NavidromeOriginalMp3),
        "flac" => Some(PlaybackSeekMechanism::NavidromeOriginalFlac),
        _ => None,
    }
}

fn is_navidrome_server_type(server_type: Option<&str>) -> bool {
    server_type.is_some_and(|server_type| server_type.eq_ignore_ascii_case("navidrome"))
}

#[async_trait]
impl MediaProvider for SubsonicProvider {
    fn numeric_rating_account(&self)->Option<String> {Some(super::feedback::account_scope(&self.client.username))}
    async fn numeric_ratings_page(&self, offset: u32) -> Result<(Vec<(String, u8)>, Option<u32>), ProviderError> {
        use super::feedback::*;
        const PAGE: u32 = 500;
        if offset > 1_000_000 || offset % PAGE != 0 { return Err(malformed()); }
        if offset == 0 {
            let ping: SubsonicEnvelope<PingBody> = self.client.get_envelope_url_with_limit(
                self.client.signed_url("ping", &[])?, Some(MAX_FEEDBACK_RESPONSE_BYTES)).await
                .map_err(|error| match error { ProviderError::UnsupportedCapability(_) => malformed(), other => other })?;
            if !is_navidrome_server_type(ping.response.server_type.as_deref()) {
                return Err(unsupported());
            }
        }
        #[derive(Default, Deserialize)]
        struct Results { #[serde(default)] song: Vec<serde_json::Value> }
        #[derive(Default, Deserialize)]
        struct Body { #[serde(rename="searchResult3")] result: Option<Results> }
        let offset_text = offset.to_string();
        let response: SubsonicEnvelope<Body> = self.client.get_envelope_url_with_limit(
            self.client.signed_url("search3", &[("query", ""), ("artistCount", "0"), ("albumCount", "0"),
                ("songCount", "500"), ("songOffset", &offset_text)])?, Some(8 * 1024 * 1024)).await
                .map_err(|error| match error { ProviderError::UnsupportedCapability(_) => malformed(), other => other })?;
        let songs = response.response.body.result.ok_or_else(malformed)?.song;
        if songs.len() > PAGE as usize { return Err(malformed()); }
        let next = (songs.len() == PAGE as usize).then_some(offset + PAGE);
        let mut ratings = Vec::with_capacity(songs.len());
        for song in songs {
            let id = song.get("id").and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty() && id.len() <= 4096).ok_or_else(malformed)?.to_owned();
            let rating = match song.get("userRating") {
                None => 0,
                Some(value) => value.as_u64().filter(|v| *v <= 5).ok_or_else(malformed)? as u8,
            };
            ratings.push((id, rating));
        }
        Ok((ratings, next))
    }
    async fn read_numeric_rating(&self,track:&str)->Result<u8,ProviderError> {
        use super::feedback::*;
        let ping:SubsonicEnvelope<PingBody>=self.client.get_envelope_url_with_limit(self.client.signed_url("ping",&[])?,Some(MAX_FEEDBACK_RESPONSE_BYTES)).await?;
        if !is_navidrome_server_type(ping.response.server_type.as_deref()) {return Err(unsupported());}
        #[derive(Default,Deserialize)] struct Body {song:Option<serde_json::Value>}
        let response:SubsonicEnvelope<Body>=self.client.get_envelope_url_with_limit(self.client.signed_url("getSong",&[("id",track)])?,Some(MAX_FEEDBACK_RESPONSE_BYTES)).await?;
        let song=response.response.body.song.ok_or_else(malformed)?;
        if song.get("id").and_then(serde_json::Value::as_str)!=Some(track) {return Err(malformed());}
        match song.get("userRating") {None=>Ok(0),Some(value)=>value.as_u64().filter(|v|*v<=5).map(|v|v as u8).ok_or_else(malformed)}
    }
    async fn set_numeric_rating(&self,track:&str,rating:u8)->Result<(),ProviderError> {
        use super::feedback::*;
        if rating>5 {return Err(malformed());}
        self.read_numeric_rating(track).await?;
        let value=rating.to_string();
        let _:SubsonicEnvelope<NoBody>=self.client.get_envelope_url_with_limit(self.client.signed_url("setRating",&[("id",track),("rating",&value)])?,Some(MAX_FEEDBACK_RESPONSE_BYTES)).await?;
        Ok(())
    }
    async fn read_feedback(
        &self,
        track_id: &str,
    ) -> Result<super::feedback::ProviderFeedback, ProviderError> {
        use super::feedback::*;
        // Feedback qualification is independent of playbackReport and scrobbling.
        let ping: SubsonicEnvelope<PingBody> = self
            .client
            .get_envelope_url_with_limit(
                self.client.signed_url("ping", &[])?,
                Some(MAX_FEEDBACK_RESPONSE_BYTES),
            )
            .await?;
        let version = ping
            .response
            .body
            .implementation_version
            .as_deref()
            .unwrap_or_default();
        if !is_navidrome_server_type(ping.response.server_type.as_deref())
            || ping.response.open_subsonic != Some(true)
            || version.split([' ', '(']).next() != Some("0.64.2")
        {
            return Err(unsupported());
        }
        #[derive(Default, Deserialize)]
        struct FeedbackSong {
            song: Option<serde_json::Value>,
        }
        let result: SubsonicEnvelope<FeedbackSong> = self
            .client
            .get_envelope_url_with_limit(
                self.client.signed_url("getSong", &[("id", track_id)])?,
                Some(MAX_FEEDBACK_RESPONSE_BYTES),
            )
            .await?;
        let song = result.response.body.song.ok_or_else(malformed)?;
        Ok(ProviderFeedback {
            capabilities: FeedbackCapabilities::favorites(),
            value: navidrome_value(&song, track_id)?,
            account_scope: account_scope(&self.client.username),
        })
    }

    async fn set_feedback(
        &self,
        track_id: &str,
        value: super::feedback::Preference,
    ) -> Result<(), ProviderError> {
        use super::feedback::*;
        if value == Preference::Dislike {
            return Err(unsupported());
        }
        self.read_feedback(track_id).await?;
        let endpoint = if value == Preference::Like {
            "star"
        } else {
            "unstar"
        };
        let _: SubsonicEnvelope<NoBody> = self
            .client
            .get_envelope_url_with_limit(
                self.client.signed_url(endpoint, &[("id", track_id)])?,
                Some(MAX_FEEDBACK_RESPONSE_BYTES),
            )
            .await
            .map_err(|error| match error {
                // This helper's size-limit error occurs after sending the mutation.
                // It cannot establish rejection or revoke the verified capability.
                ProviderError::UnsupportedCapability(_) => malformed(),
                other => other,
            })?;
        Ok(())
    }
    async fn related_artists(
        &self,
        artist_id: &str,
        limit: u32,
    ) -> Result<Vec<crate::providers::ArtistRelation>, ProviderError> {
        let limit = limit.min(8);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        let artist = self.get_artist(artist_id).await?;
        for album in artist.albums.into_iter().take(4) {
            let tracks = self.get_album(&album.id).await?.tracks;
            for song in tracks.into_iter().take(400) {
                let credits = &song.provider_metadata.music_artist_ids;
                if !credits.iter().any(|id| id == artist_id) {
                    continue;
                }
                for id in credits {
                    if !id.is_empty() && id != artist_id && seen.insert(id.clone()) {
                        ids.push(crate::providers::ArtistRelation {
                            artist_id: id.clone(),
                            kind: crate::providers::ArtistRelationKind::SharedTrackCredit,
                        });
                    }
                }
            }
        }
        ids.sort_by(|a, b| a.artist_id.cmp(&b.artist_id));
        if ids.len() >= limit as usize {
            ids.truncate(limit as usize);
            return Ok(ids);
        }
        let count = limit.to_string();
        let body: ArtistInfo2Body = match self
            .client
            .get(
                "getArtistInfo2",
                &[
                    ("id", artist_id),
                    ("count", &count),
                    ("includeNotPresent", "false"),
                ],
            )
            .await
        {
            Ok(body) => body,
            // Shared-track credits are independently verified evidence. An
            // unavailable optional similar-artist endpoint must not erase them.
            Err(_) if !ids.is_empty() => return Ok(ids),
            Err(error) => return Err(error),
        };
        for artist in body
            .artist_info2
            .similar_artist
            .into_iter()
            .take(limit as usize)
        {
            if artist.id.is_empty() || artist.id == artist_id || !seen.insert(artist.id.clone()) {
                continue;
            }
            // Some compatible servers return remote, unindexed artists despite
            // includeNotPresent=false. Resolve each ID against this library.
            if let Ok(resolved) = self.client.get_artist(&artist.id).await
                && resolved.artist.id == artist.id
            {
                ids.push(crate::providers::ArtistRelation {
                    artist_id: artist.id,
                    kind: crate::providers::ArtistRelationKind::SimilarArtist,
                });
                if ids.len() >= limit as usize {
                    break;
                }
            }
        }
        Ok(ids)
    }

    async fn list_libraries(&self) -> Result<Vec<Library>, ProviderError> {
        Ok(vec![
            Library {
                id: "all".to_string(),
                name: "All Music".to_string(),
                item_type: ItemType::Library,
                cover_art_id: None,
            },
            Library {
                id: SUBSONIC_PLAYLISTS_LIBRARY_ID.to_string(),
                name: "Playlists".to_string(),
                item_type: ItemType::Library,
                cover_art_id: None,
            },
        ])
    }

    async fn list_artists(
        &self,
        _library_id: Option<&str>,
        letter: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Artist>, u32), ProviderError> {
        let response = self.client.get_artists().await?;
        let all_artists: Vec<Artist> = response
            .artists
            .index
            .into_iter()
            .filter(|idx| {
                letter.is_none_or(|l| {
                    idx.name
                        .as_deref()
                        .is_some_and(|n| n.eq_ignore_ascii_case(l))
                })
            })
            .flat_map(|idx| idx.artist)
            .map(artist_from_dto)
            .collect();
        let total = all_artists.len() as u32;
        let page: Vec<Artist> = if limit > 0 {
            all_artists
                .into_iter()
                .skip(offset as usize)
                .take(limit as usize)
                .collect()
        } else {
            all_artists.into_iter().skip(offset as usize).collect()
        };
        Ok((page, total))
    }

    async fn search_artists(
        &self,
        query: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<Artist>, ProviderError> {
        let count = limit.to_string();
        let offset = offset.to_string();
        let response: Search3Body = self
            .client
            .get(
                "search3",
                &[
                    ("query", query),
                    ("artistCount", &count),
                    ("artistOffset", &offset),
                    ("albumCount", "0"),
                    ("songCount", "0"),
                ],
            )
            .await?;
        Ok(response
            .search_result3
            .artist
            .into_iter()
            .map(artist_from_dto)
            .collect())
    }

    async fn get_artist(&self, artist_id: &str) -> Result<ArtistWithAlbums, ProviderError> {
        let artist = self.client.get_artist(artist_id).await?;
        let albums = artist
            .artist
            .album
            .iter()
            .cloned()
            .map(album_from_dto)
            .collect();

        Ok(ArtistWithAlbums {
            artist: artist_from_with_albums_dto(artist.artist),
            albums,
        })
    }

    async fn list_albums(
        &self,
        _library_id: Option<&str>,
        letter: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Album>, u32), ProviderError> {
        let response = self.client.get_album_list2().await?;
        let all_albums: Vec<Album> = response
            .album_list2
            .album
            .into_iter()
            .filter(|album| album_matches_letter(&album.name, letter))
            .map(album_from_dto)
            .collect();
        let total = all_albums.len() as u32;
        let page: Vec<Album> = if limit > 0 {
            all_albums
                .into_iter()
                .skip(offset as usize)
                .take(limit as usize)
                .collect()
        } else {
            all_albums.into_iter().skip(offset as usize).collect()
        };
        Ok((page, total))
    }

    async fn get_album(&self, album_id: &str) -> Result<AlbumWithTracks, ProviderError> {
        let album = self.client.get_album(album_id).await?;
        let open_subsonic = self.open_subsonic;
        let tracks = album
            .album
            .song
            .iter()
            .cloned()
            .map(|song| song_from_dto_with_capability(song, open_subsonic))
            .collect();

        Ok(AlbumWithTracks {
            album: album_from_with_songs_dto(album.album),
            tracks,
            provider_metadata: Default::default(),
        })
    }

    async fn get_song(&self, song_id: &str) -> Result<Song, ProviderError> {
        let song = self.client.get_song(song_id).await?;
        Ok(song_from_dto_with_capability(song.song, self.open_subsonic))
    }

    async fn list_playlists(&self) -> Result<Vec<Playlist>, ProviderError> {
        let playlists = self.client.get_playlists().await?;
        Ok(playlists
            .playlists
            .playlist
            .into_iter()
            .map(playlist_from_dto)
            .collect())
    }

    async fn get_playlist(&self, playlist_id: &str) -> Result<PlaylistWithTracks, ProviderError> {
        let playlist = self.client.get_playlist(playlist_id).await?;
        let tracks = playlist
            .playlist
            .entry
            .iter()
            .cloned()
            .map(|song| song_from_dto_with_capability(song, self.open_subsonic))
            .collect();

        Ok(PlaylistWithTracks {
            playlist: playlist_from_with_songs_dto(playlist.playlist),
            tracks,
        })
    }

    async fn get_playlist_tracks_bounded(
        &self,
        playlist_id: &str,
        limit: u32,
    ) -> Result<Vec<Song>, ProviderError> {
        let playlist = self.client.get_playlist_limited(playlist_id).await?;
        Ok(playlist
            .playlist
            .entry
            .into_iter()
            .take(limit as usize)
            .map(|song| song_from_dto_with_capability(song, self.open_subsonic))
            .collect())
    }

    async fn get_playlist_tracks_window(
        &self,
        playlist_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<Song>, ProviderError> {
        let playlist = self.client.get_playlist_limited(playlist_id).await?;
        Ok(playlist
            .playlist
            .entry
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|song| song_from_dto_with_capability(song, self.open_subsonic))
            .collect())
    }

    async fn create_playlist(
        &self,
        name: &str,
        track_ids: &[String],
    ) -> Result<String, ProviderError> {
        self.client.create_playlist(name, track_ids).await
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
            .update_playlist_add(playlist_id, track_ids)
            .await
    }

    fn playlist_export_support(&self) -> Option<crate::providers::PlaylistExportSupport> {
        self.open_subsonic
            .then_some(crate::providers::PlaylistExportSupport {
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

        let playlist = self.client.get_playlist(playlist_id).await?;

        // Count requested occurrences per track id so a track passed N times removes
        // exactly N entries — matching the Jellyfin adapter's count semantics rather
        // than removing every matching entry. (Code review 11.3)
        let mut remaining_by_track_id: HashMap<&str, usize> = HashMap::new();
        for track_id in track_ids {
            *remaining_by_track_id.entry(track_id.as_str()).or_insert(0) += 1;
        }

        let indices: Vec<usize> = playlist
            .playlist
            .entry
            .iter()
            .enumerate()
            .filter_map(|(idx, song)| {
                let remaining = remaining_by_track_id.get_mut(song.id.as_str())?;
                if *remaining == 0 {
                    return None;
                }
                *remaining -= 1;
                Some(idx)
            })
            .collect();

        if indices.is_empty() {
            return Ok(());
        }

        self.client
            .update_playlist_remove_by_indices(playlist_id, &indices)
            .await
    }

    async fn delete_playlist(&self, playlist_id: &str) -> Result<(), ProviderError> {
        self.client.delete_playlist(playlist_id).await
    }

    async fn rename_playlist(
        &self,
        playlist_id: &str,
        new_name: &str,
    ) -> Result<(), ProviderError> {
        self.client
            .update_playlist_rename(playlist_id, new_name)
            .await
    }

    async fn reorder_playlist(
        &self,
        playlist_id: &str,
        ordered_track_ids: &[String],
    ) -> Result<(), ProviderError> {
        self.client
            .set_playlist_order(playlist_id, ordered_track_ids)
            .await
    }

    async fn search(&self, query: &str) -> Result<SearchResult, ProviderError> {
        if query.trim().is_empty() {
            return Ok(SearchResult::default());
        }
        let result = self.client.search3(query).await?.search_result3;

        let possibly_truncated =
            result.artist.len() >= 50 || result.album.len() >= 50 || result.song.len() >= 50;

        Ok(SearchResult {
            artists: result.artist.into_iter().map(artist_from_dto).collect(),
            albums: result.album.into_iter().map(album_from_dto).collect(),
            songs: result
                .song
                .into_iter()
                .map(|song| song_from_dto_with_capability(song, self.open_subsonic))
                .collect(),
            playlists: result.playlist.into_iter().map(playlist_from_dto).collect(),
            possibly_truncated,
        })
    }

    async fn download_url(
        &self,
        song_id: &str,
        profile: Option<&TranscodeProfile>,
    ) -> Result<String, ProviderError> {
        match profile {
            Some(profile) => self.client.stream_url(song_id, profile),
            None => self.client.download_url(song_id),
        }
    }

    async fn resolve_playback(&self, song_id: &str) -> Result<PlaybackDescription, ProviderError> {
        let song = self.get_song(song_id).await?;
        // Only Navidrome's raw stream contract is qualified here. A fresh ping
        // avoids extending its range guarantee to other compatible servers.
        let ping = self.client.ping().await?;
        let navidrome = is_navidrome_server_type(ping.server_type.as_deref());
        let seek_mechanism = navidrome
            .then(|| navidrome_seek_mechanism(song.suffix.as_deref()))
            .flatten();
        let url = reqwest::Url::parse(&self.client.stream_url(
            song_id,
            &TranscodeProfile {max_sample_rate_hz: None, max_bit_depth: None, max_channels: None,
                container: Some("raw".into()),
                audio_codec: None,
                max_bitrate_kbps: None,
            },
        )?)
        .map_err(|_| {
            ProviderError::UnsupportedCapability("invalid Subsonic playback route".into())
        })?;
        let mut representations = vec![PlaybackRepresentation {
            id: crate::providers::RepresentationId(format!(
                "subsonic-original-{}-{}kbps",
                song.suffix.as_deref().unwrap_or("unknown"),
                song.bitrate_kbps
                    .map_or_else(|| "unknown".to_owned(), |value| value.to_string())
            )),
            quality: crate::providers::PlaybackQuality {
                tier: 100,
                required_bytes_per_second: song.bitrate_kbps.map(|value| u64::from(value) * 125),
            },
            codec: song.suffix.clone(),
            container: song.suffix.clone(),
            bitrate_kbps: song.bitrate_kbps,
            sample_rate: None,
            bit_depth: None,
            provenance: PlaybackProvenance::Original,
            seek_mechanism,
            request: PlaybackRequest {
                url,
                headers: reqwest::header::HeaderMap::new(),
                range_supported: navidrome,
                cleanup: None,
                refresh: None,
                expected_content_type: None,
            },
        }];
        // Navidrome's OpenSubsonic stream endpoint is the shipped, verified
        // playback-alternative path. Generic Subsonic servers remain explicit
        // single-representation providers because their transcode behavior is
        // not assumed from protocol compatibility alone.
        if navidrome && song.bitrate_kbps.is_some_and(|bitrate| bitrate > 192) {
            let transcode_url = reqwest::Url::parse(&self.client.stream_url(
                song_id,
                &TranscodeProfile {max_sample_rate_hz: None, max_bit_depth: None, max_channels: None,
                    container: Some("mp3".into()),
                    audio_codec: Some("mp3".into()),
                    max_bitrate_kbps: Some(192),
                },
            )?)
            .map_err(|_| {
                ProviderError::UnsupportedCapability(
                    "invalid Navidrome playback transcode route".into(),
                )
            })?;
            representations.push(PlaybackRepresentation {
                id: crate::providers::RepresentationId("navidrome-mp3-192".into()),
                quality: crate::providers::PlaybackQuality {
                    tier: 50,
                    required_bytes_per_second: Some(24_000),
                },
                codec: Some("mp3".into()),
                container: Some("mp3".into()),
                bitrate_kbps: Some(192),
                sample_rate: None,
                bit_depth: None,
                provenance: PlaybackProvenance::Alternative,
                seek_mechanism: None,
                request: PlaybackRequest {
                    url: transcode_url,
                    headers: reqwest::header::HeaderMap::new(),
                    range_supported: false,
                    cleanup: None,
                    refresh: None,
                    expected_content_type: Some("audio/mpeg".into()),
                },
            });
        }
        Ok(PlaybackDescription {
            representations,
            song,
        })
    }

    async fn cover_art_url(&self, cover_art_id: &str) -> Result<String, ProviderError> {
        self.client.cover_art_url(cover_art_id)
    }

    async fn changes_since_with_context(
        &self,
        token: Option<&str>,
        context: &ProviderChangeContext,
    ) -> Result<Vec<ChangeEvent>, ProviderError> {
        let token = token.map(str::trim).filter(|token| !token.is_empty());
        if matches!(token, None | Some("0")) {
            return self.full_song_dump_changes().await;
        }

        let if_modified_since = match token {
            Some(token) => token.parse::<i64>().map_err(|_| {
                ProviderError::UnsupportedCapability(
                    "Subsonic changes_since token must be epoch milliseconds".to_string(),
                )
            })?,
            None => unreachable!("initial tokens are handled before numeric parsing"),
        };
        let indexes = self.client.get_indexes(Some(if_modified_since)).await?;
        let index_changes: Vec<ChangeEvent> = indexes
            .indexes
            .index
            .into_iter()
            .flat_map(|index| index.artist)
            .map(|artist| ChangeEvent {
                item: ItemRef {
                    id: artist.id,
                    item_type: ItemType::Artist,
                },
                change_type: ChangeType::Updated,
                version: None,
            })
            .collect();

        if index_changes.is_empty() {
            self.album_fallback_changes(context).await
        } else {
            Ok(index_changes)
        }
    }

    async fn scrobble(&self, request: ScrobbleRequest) -> Result<(), ProviderError> {
        match request.submission {
            ScrobbleSubmission::Played => {
                let played_at = request.played_at_unix_seconds;
                self.client
                    .scrobble(&request.song_id, true, played_at)
                    .await
            }
            ScrobbleSubmission::Playing => Err(ProviderError::UnsupportedCapability(
                "Subsonic now-playing scrobble is not implemented by this adapter".to_string(),
            )),
        }
    }

    async fn report_live_status(&self, request: LiveStatusRequest) -> Result<(), ProviderError> {
        self.client.verify_live_navidrome().await?;
        let extensions: OpenSubsonicExtensionsBody =
            self.client.get("getOpenSubsonicExtensions", &[]).await?;
        if !extensions
            .open_subsonic_extensions
            .iter()
            .any(|extension| extension.name == "playbackReport" && extension.versions.contains(&1))
        {
            return Err(ProviderError::UnsupportedCapability(
                "playbackReport v1 is not advertised".into(),
            ));
        }
        let position_ms = request.position_ms.to_string();
        let _: NoBody = self
            .client
            .get(
                "reportPlayback",
                &[
                    ("mediaId", &request.song_id),
                    ("mediaType", "song"),
                    ("positionMs", &position_ms),
                    ("state", request.state.as_str()),
                    ("ignoreScrobble", "true"),
                ],
            )
            .await?;
        Ok(())
    }

    async fn verify_live_completion(&self) -> Result<(), ProviderError> {
        self.client.verify_live_navidrome().await
    }

    async fn report_live_completed(&self, song_id: &str) -> Result<(), ProviderError> {
        self.client.scrobble(song_id, true, None).await
    }

    fn change_metadata(&self, event: &ChangeEvent) -> Option<ProviderChangeMetadata> {
        Self::change_metadata_from_version(event.version.as_deref())
    }

    fn server_type(&self) -> ServerType {
        if self.open_subsonic {
            ServerType::OpenSubsonic
        } else {
            ServerType::Subsonic
        }
    }

    fn server_version(&self) -> Option<&str> {
        self.server_version.as_deref()
    }

    fn capabilities(&self) -> Capabilities {
        let mut list_modes = vec![
            BrowseMode::Artists,
            BrowseMode::Albums,
            BrowseMode::Playlists,
            BrowseMode::Genres,
        ];
        if self.open_subsonic {
            list_modes.extend([
                BrowseMode::Tracks,
                BrowseMode::RecentlyAdded,
                BrowseMode::FrequentlyPlayed,
                BrowseMode::RecentlyPlayed,
            ]);
        }
        list_modes.push(BrowseMode::Favorites);

        Capabilities {
            open_subsonic: self.open_subsonic,
            supports_changes_since: true,
            supports_server_transcoding: self.open_subsonic,
            supports_playlist_write: true,
            browse: BrowseCapabilities { list_modes },
        }
    }

    async fn list_recently_added(
        &self,
        _library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Album>, u32), ProviderError> {
        self.ensure_open_subsonic_history("list_recently_added")?;
        let response = self.client.get_album_list2_all_by_type("newest").await?;
        let albums: Vec<Album> = response
            .album_list2
            .album
            .into_iter()
            .map(album_from_dto)
            .collect();
        let total = albums.len() as u32;
        Ok(page_vec(albums, offset, limit, total))
    }

    async fn list_frequently_played(
        &self,
        _library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Song>, u32), ProviderError> {
        self.ensure_open_subsonic_history("list_frequently_played")?;
        let mut songs: Vec<Song> = self
            .history_songs_from_album_list("frequent")
            .await?
            .into_iter()
            .filter(|song| song.play_count.unwrap_or_default() > 0)
            .map(|song| song_from_dto_with_capability(song, self.open_subsonic))
            .collect();
        songs.sort_by(|left, right| {
            right
                .play_count
                .cmp(&left.play_count)
                .then_with(|| right.last_played_at.cmp(&left.last_played_at))
                .then_with(|| left.title.cmp(&right.title))
        });
        let total = songs.len() as u32;
        Ok(page_vec(songs, offset, limit, total))
    }

    async fn list_recently_played(
        &self,
        _library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Song>, u32), ProviderError> {
        self.ensure_open_subsonic_history("list_recently_played")?;
        let mut songs: Vec<Song> = self
            .history_songs_from_album_list("recent")
            .await?
            .into_iter()
            .filter(|song| {
                song.played
                    .as_deref()
                    .is_some_and(|played| !played.is_empty())
            })
            .map(|song| song_from_dto_with_capability(song, self.open_subsonic))
            .collect();
        songs.sort_by(|left, right| {
            right
                .last_played_at
                .cmp(&left.last_played_at)
                .then_with(|| left.title.cmp(&right.title))
        });
        let total = songs.len() as u32;
        Ok(page_vec(songs, offset, limit, total))
    }

    async fn list_genres(
        &self,
        _library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Genre>, u64), ProviderError> {
        let all = self.client.get_genres().await?.genres.genre;
        let total = all.len() as u64;
        let page = all
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(genre_from_dto)
            .collect();
        Ok((page, total))
    }

    async fn get_genre_tracks(
        &self,
        genre_id_or_name: &str,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Song>, u32), ProviderError> {
        // getSongsByGenre doesn't return a total count, so fetch all and paginate locally
        let body = self
            .client
            .get_songs_by_genre(genre_id_or_name, 0, 10_000)
            .await?;
        let all_songs: Vec<Song> = body
            .songs_by_genre
            .song
            .into_iter()
            .map(|song| song_from_dto_with_capability(song, self.open_subsonic))
            .collect();
        let total = all_songs.len() as u32;
        let page: Vec<Song> = all_songs
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect();
        Ok((page, total))
    }

    async fn get_genre_tracks_bounded(
        &self,
        genre_id_or_name: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<Song>, ProviderError> {
        let body = self
            .client
            .get_songs_by_genre(genre_id_or_name, offset, limit)
            .await?;
        Ok(body
            .songs_by_genre
            .song
            .into_iter()
            .map(|song| song_from_dto_with_capability(song, self.open_subsonic))
            .collect())
    }

    async fn list_favorites(
        &self,
        _library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Song>, u32), ProviderError> {
        let starred = self.client.get_starred2().await?;
        let all_songs: Vec<Song> = starred
            .starred2
            .song
            .into_iter()
            .map(|s| {
                let mut song = song_from_dto_with_capability(s, self.open_subsonic);
                song.is_favorite = Some(true);
                song
            })
            .collect();
        let total = all_songs.len() as u32;
        let page: Vec<Song> = all_songs
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect();
        Ok((page, total))
    }

    async fn list_all_songs_page(
        &self,
        _library_id: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<Song>, u32), ProviderError> {
        let response = self
            .client
            .search3_paged("", Some(limit as usize), Some(offset as usize))
            .await?;
        let songs: Vec<Song> = response
            .search_result3
            .song
            .into_iter()
            .map(|song| song_from_dto_with_capability(song, self.open_subsonic))
            .collect();
        let count = songs.len() as u32;
        Ok((songs, count))
    }

    async fn list_favorite_items(
        &self,
        _library_id: Option<&str>,
    ) -> Result<SearchResult, ProviderError> {
        let starred = self.client.get_starred2().await?;
        let artists = starred
            .starred2
            .artist
            .into_iter()
            .map(artist_from_dto)
            .collect();
        let albums = starred
            .starred2
            .album
            .into_iter()
            .map(album_from_dto)
            .collect();
        let songs = starred
            .starred2
            .song
            .into_iter()
            .map(|s| {
                let mut song = song_from_dto_with_capability(s, self.open_subsonic);
                song.is_favorite = Some(true);
                song
            })
            .collect();
        Ok(SearchResult {
            artists,
            albums,
            songs,
            playlists: vec![],
            possibly_truncated: false,
        })
    }

    async fn list_tracks(&self, filter: TrackListFilter) -> Result<TrackListPage, ProviderError> {
        // Subsonic has no native track-title prefix filter — apply `letter` in-process
        // across all three branches. See story 9.9 Dev Notes (Letter Caveat).
        let start = filter.start_index as usize;
        let limit = filter.limit as usize;

        let all_songs: Vec<Song> = if let Some(album_id) = filter.album_id.as_deref() {
            // Branch 1: album-scoped (album implies its artist — AC 4).
            let album = self.client.get_album(album_id).await?;
            album
                .album
                .song
                .into_iter()
                .map(|song| song_from_dto_with_capability(song, self.open_subsonic))
                .collect()
        } else if let Some(artist_id) = filter.artist_id.as_deref() {
            // Branch 2: artist-scoped — fetch all albums for the artist and flatten.
            let artist = self.client.get_artist(artist_id).await?;
            let mut songs = Vec::new();
            for album_summary in artist.artist.album {
                let album = self.client.get_album(&album_summary.id).await?;
                songs.extend(
                    album
                        .album
                        .song
                        .into_iter()
                        .map(|song| song_from_dto_with_capability(song, self.open_subsonic)),
                );
            }
            songs
        } else {
            // Branch 3: unfiltered enumeration — requires OpenSubsonic search3.
            if !self.open_subsonic {
                return Err(ProviderError::UnsupportedCapability(
                    "list_tracks requires OpenSubsonic search3 support".to_string(),
                ));
            }
            let response = self
                .client
                .search3_paged("", Some(limit), Some(start))
                .await?;
            let songs: Vec<Song> = response
                .search_result3
                .song
                .into_iter()
                .map(|song| song_from_dto_with_capability(song, self.open_subsonic))
                .collect();
            // search3 does not return a total; mirror list_all_songs_page and return
            // page-length as total. The UI uses "page length < limit" as exhaustion.
            let filtered = apply_letter_filter(songs, filter.letter.as_deref());
            let total = filtered.len() as u32;
            return Ok(TrackListPage {
                tracks: filtered,
                total,
                start_index: filter.start_index,
                limit: filter.limit,
            });
        };

        // Branches 1 and 2: filter in-process, then slice the page locally.
        let filtered = apply_letter_filter(all_songs, filter.letter.as_deref());
        let total = filtered.len() as u32;
        let page: Vec<Song> = if limit > 0 {
            filtered.into_iter().skip(start).take(limit).collect()
        } else {
            filtered.into_iter().skip(start).collect()
        };
        Ok(TrackListPage {
            tracks: page,
            total,
            start_index: filter.start_index,
            limit: filter.limit,
        })
    }
}

fn apply_letter_filter(songs: Vec<Song>, letter: Option<&str>) -> Vec<Song> {
    let Some(letter) = letter.map(str::trim).filter(|l| !l.is_empty()) else {
        return songs;
    };
    // "#" matches titles whose first non-whitespace char is non-alphabetic (mirrors album_matches_letter).
    if letter == "#" {
        return songs
            .into_iter()
            .filter(|s| {
                s.title
                    .chars()
                    .find(|c| !c.is_whitespace())
                    .is_none_or(|c| !c.is_ascii_alphabetic())
            })
            .collect();
    }
    // Compare only the first character of `letter` (consistent with album_matches_letter).
    let Some(expected) = letter.chars().next() else {
        return songs;
    };
    songs
        .into_iter()
        .filter(|s| {
            s.title
                .chars()
                .find(|c| !c.is_whitespace())
                .is_some_and(|c| c.eq_ignore_ascii_case(&expected))
        })
        .collect()
}

#[derive(Clone)]
struct SubsonicClient {
    http: reqwest::Client,
    server_url: Url,
    username: String,
    password: String,
}

impl fmt::Debug for SubsonicClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubsonicClient")
            .field("server_url", &self.server_url.as_str())
            .field("username", &self.username)
            .field("password", &"[redacted]")
            .finish()
    }
}

impl SubsonicClient {
    fn from_credentials(credentials: ProviderCredentials) -> Result<Self, ProviderError> {
        match credentials.credential {
            CredentialKind::Password { username, password } => {
                Self::new(credentials.server_url, username, password)
            }
            CredentialKind::Token(_) => Err(ProviderError::UnsupportedCapability(
                "Subsonic token credentials are not supported; use username and password"
                    .to_string(),
            )),
        }
    }

    fn new(
        server_url: impl AsRef<str>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Result<Self, ProviderError> {
        let server_url = Url::parse(server_url.as_ref()).map_err(|error| {
            ProviderError::Auth(format!("invalid Subsonic server URL: {error}"))
        })?;

        Ok(Self {
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .timeout(std::time::Duration::from_secs(120))
                .build()
                .map_err(map_reqwest_error)?,
            server_url,
            username: username.into(),
            password: password.into(),
        })
    }

    async fn ping(&self) -> Result<PingResult, ProviderError> {
        let envelope: SubsonicEnvelope<PingBody> = self.get_envelope("ping", &[]).await?;
        Ok(PingResult {
            open_subsonic: envelope.response.open_subsonic.unwrap_or(false),
            server_version: envelope.response.server_version,
            server_type: envelope.response.server_type,
            implementation_version: envelope.response.body.implementation_version,
        })
    }

    async fn verify_live_navidrome(&self) -> Result<(), ProviderError> {
        let ping = self.ping().await?;
        let verified_version = ping
            .implementation_version
            .as_deref()
            .is_some_and(|version| {
                version.strip_prefix("0.64.2").is_some_and(|suffix| {
                    suffix.is_empty() || suffix.starts_with(' ') || suffix.starts_with('(')
                })
            });
        if !ping.open_subsonic
            || !is_navidrome_server_type(ping.server_type.as_deref())
            || !verified_version
        {
            return Err(ProviderError::UnsupportedCapability(
                "live reporting is not verified for this server version".into(),
            ));
        }
        Ok(())
    }

    async fn get_artists(&self) -> Result<ArtistsBody, ProviderError> {
        self.get("getArtists", &[]).await
    }

    async fn get_artist(&self, id: &str) -> Result<ArtistWithAlbumsBody, ProviderError> {
        self.get("getArtist", &[("id", id)]).await
    }

    async fn get_album_list2(&self) -> Result<AlbumList2Body, ProviderError> {
        self.get_album_list2_all_by_type("alphabeticalByName").await
    }

    async fn get_album_list2_all_by_type(
        &self,
        album_list_type: &str,
    ) -> Result<AlbumList2Body, ProviderError> {
        const PAGE_SIZE: usize = 500;
        let mut all_albums = Vec::new();
        let mut offset = 0usize;
        loop {
            let size_str = PAGE_SIZE.to_string();
            let offset_str = offset.to_string();
            let page: AlbumList2Body = self
                .get(
                    "getAlbumList2",
                    &[
                        ("type", album_list_type),
                        ("size", &size_str),
                        ("offset", &offset_str),
                    ],
                )
                .await?;
            let count = page.album_list2.album.len();
            all_albums.extend(page.album_list2.album);
            if count < PAGE_SIZE {
                break;
            }
            offset += PAGE_SIZE;
        }
        Ok(AlbumList2Body {
            album_list2: AlbumListDto { album: all_albums },
        })
    }

    async fn get_album(&self, id: &str) -> Result<AlbumWithSongsBody, ProviderError> {
        self.get("getAlbum", &[("id", id)]).await
    }

    async fn get_song(&self, id: &str) -> Result<SongBody, ProviderError> {
        self.get("getSong", &[("id", id)]).await
    }

    async fn get_playlists(&self) -> Result<PlaylistsBody, ProviderError> {
        self.get("getPlaylists", &[]).await
    }

    async fn get_playlist(&self, id: &str) -> Result<PlaylistWithSongsBody, ProviderError> {
        self.get("getPlaylist", &[("id", id)]).await
    }

    async fn get_playlist_limited(&self, id: &str) -> Result<PlaylistWithSongsBody, ProviderError> {
        let url = self.signed_url("getPlaylist", &[("id", id)])?;
        let envelope: SubsonicEnvelope<PlaylistWithSongsBody> = self
            .get_envelope_url_with_limit(url, Some(PLAYBACK_PLAYLIST_RESPONSE_BYTES))
            .await?;
        Ok(envelope.response.body)
    }

    async fn create_playlist(
        &self,
        name: &str,
        track_ids: &[String],
    ) -> Result<String, ProviderError> {
        let mut params: Vec<(&str, &str)> = vec![("name", name)];
        for id in track_ids {
            params.push(("songId", id.as_str()));
        }
        let body: PlaylistWithSongsBody = self.get("createPlaylist", &params).await?;
        Ok(body.playlist.id)
    }

    async fn update_playlist_add(
        &self,
        playlist_id: &str,
        track_ids: &[String],
    ) -> Result<(), ProviderError> {
        let mut params: Vec<(&str, &str)> = vec![("playlistId", playlist_id)];
        for id in track_ids {
            params.push(("songIdToAdd", id.as_str()));
        }
        let _: NoBody = self.get("updatePlaylist", &params).await?;
        Ok(())
    }

    async fn update_playlist_remove_by_indices(
        &self,
        playlist_id: &str,
        indices: &[usize],
    ) -> Result<(), ProviderError> {
        // Emit indices high-to-low. Servers that apply songIndexToRemove sequentially
        // against a mutating list would otherwise shift later positions and delete the
        // wrong tracks; descending order is also correct for snapshot-based servers. (Code review 11.3)
        let mut sorted_indices = indices.to_vec();
        sorted_indices.sort_unstable_by(|a, b| b.cmp(a));
        let index_strings: Vec<String> = sorted_indices.iter().map(|i| i.to_string()).collect();
        let mut params: Vec<(&str, &str)> = vec![("playlistId", playlist_id)];
        for s in &index_strings {
            params.push(("songIndexToRemove", s.as_str()));
        }
        let _: NoBody = self.get("updatePlaylist", &params).await?;
        Ok(())
    }

    async fn delete_playlist(&self, playlist_id: &str) -> Result<(), ProviderError> {
        let _: NoBody = self.get("deletePlaylist", &[("id", playlist_id)]).await?;
        Ok(())
    }

    async fn update_playlist_rename(
        &self,
        playlist_id: &str,
        new_name: &str,
    ) -> Result<(), ProviderError> {
        let _: NoBody = self
            .get(
                "updatePlaylist",
                &[("playlistId", playlist_id), ("name", new_name)],
            )
            .await?;
        Ok(())
    }

    async fn set_playlist_order(
        &self,
        playlist_id: &str,
        ordered_track_ids: &[String],
    ) -> Result<(), ProviderError> {
        // `createPlaylist` with an existing playlistId REPLACES the playlist contents, so a
        // request whose id set differs from the current playlist would silently add/drop
        // tracks (and an empty list would empty the playlist). Validate the request is a pure
        // reorder — same tracks, same multiplicity — to match the Jellyfin contract and honor
        // AC1 ("same track set, only the sequence changes"). (Code review 11.9)
        let current = self.get_playlist(playlist_id).await?;
        let mut current_ids: Vec<&str> = current
            .playlist
            .entry
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        let mut requested_ids: Vec<&str> = ordered_track_ids.iter().map(|s| s.as_str()).collect();
        current_ids.sort_unstable();
        requested_ids.sort_unstable();
        if current_ids != requested_ids {
            return Err(ProviderError::UnsupportedCapability(format!(
                "reorder_playlist: requested track set does not match playlist {playlist_id} (reorder must preserve the same tracks)"
            )));
        }

        let mut params: Vec<(&str, &str)> = vec![("playlistId", playlist_id)];
        for id in ordered_track_ids {
            params.push(("songId", id.as_str()));
        }
        let _: PlaylistWithSongsBody = self.get("createPlaylist", &params).await?;
        Ok(())
    }

    async fn search3(&self, query: &str) -> Result<Search3Body, ProviderError> {
        self.get(
            "search3",
            &[
                ("query", query),
                ("artistCount", "50"),
                ("albumCount", "50"),
                ("songCount", "50"),
            ],
        )
        .await
    }

    async fn search3_paged(
        &self,
        query: &str,
        song_count: Option<usize>,
        song_offset: Option<usize>,
    ) -> Result<Search3Body, ProviderError> {
        let song_count = song_count.map(|value| value.to_string());
        let song_offset = song_offset.map(|value| value.to_string());
        let mut params = vec![("query", query)];
        if let Some(value) = song_count.as_deref() {
            params.push(("songCount", value));
        }
        if let Some(value) = song_offset.as_deref() {
            params.push(("songOffset", value));
        }
        self.get("search3", &params).await
    }

    async fn get_indexes(
        &self,
        if_modified_since: Option<i64>,
    ) -> Result<IndexesBody, ProviderError> {

        let mut lifecycle = crate::sync_logging::Step::current("subsonic_indexes");
        let result: Result<IndexesBody, ProviderError> = async {
        let if_modified_since = if_modified_since.map(|value| value.to_string());
        let mut params = Vec::new();
        if let Some(value) = if_modified_since.as_deref() {
            params.push(("ifModifiedSince", value));
        }
        self.get("getIndexes", &params).await
        }.await;
        lifecycle.finish(if result.is_err() { "failed" } else { "success" }, result.as_ref().map_or(0, |body| body.indexes.index.iter().map(|index| index.artist.len()).sum()));
        result

    }

    async fn get_genres(&self) -> Result<GenresBody, ProviderError> {
        self.get("getGenres", &[]).await
    }

    async fn get_songs_by_genre(
        &self,
        genre: &str,
        offset: u32,
        count: u32,
    ) -> Result<SongsByGenreBody, ProviderError> {
        let count_str = count.to_string();
        let offset_str = offset.to_string();
        self.get(
            "getSongsByGenre",
            &[
                ("genre", genre),
                ("count", &count_str),
                ("offset", &offset_str),
            ],
        )
        .await
    }

    async fn get_starred2(&self) -> Result<Starred2Body, ProviderError> {
        self.get("getStarred2", &[]).await
    }

    async fn scrobble(
        &self,
        id: &str,
        submission: bool,
        played_at: Option<u64>,
    ) -> Result<(), ProviderError> {
        let submission = if submission { "true" } else { "false" };
        let mut params = vec![("id", id), ("submission", submission)];
        // In milliseconds. Without it, the server takes the current time.
        let time = played_at.map(|seconds| seconds.saturating_mul(1000).to_string());
        if let Some(time) = &time {
            params.push(("time", time));
        }
        let _: NoBody = self.get("scrobble", &params).await?;
        Ok(())
    }

    fn download_url(&self, id: &str) -> Result<String, ProviderError> {
        self.signed_url("download", &[("id", id)])
    }

    fn stream_url(&self, id: &str, profile: &TranscodeProfile) -> Result<String, ProviderError> {
        let profile = profile.normalized_for_source(Default::default());
        let format = profile.container.as_deref().unwrap_or("mp3");
        let max_bit_rate = profile.max_bitrate_kbps.map(|kbps| kbps.to_string());
        let mut params = vec![("id", id), ("format", format)];
        if let Some(value) = max_bit_rate.as_deref() {
            params.push(("maxBitRate", value));
        }
        self.signed_url("stream", &params)
    }

    fn cover_art_url(&self, id: &str) -> Result<String, ProviderError> {
        self.signed_url("getCoverArt", &[("id", id)])
    }

    async fn get<T: DeserializeOwned + Default>(
        &self,
        endpoint: &str,
        params: &[(&str, &str)],
    ) -> Result<T, ProviderError> {
        let url = self.signed_url(endpoint, params)?;
        let envelope: SubsonicEnvelope<T> = self.get_envelope_url(url).await?;
        Ok(envelope.response.body)
    }

    async fn get_envelope<T: DeserializeOwned + Default>(
        &self,
        endpoint: &str,
        params: &[(&str, &str)],
    ) -> Result<SubsonicEnvelope<T>, ProviderError> {
        let url = self.signed_url(endpoint, params)?;
        self.get_envelope_url(url).await
    }

    async fn get_envelope_url<T: DeserializeOwned + Default>(
        &self,
        url: String,
    ) -> Result<SubsonicEnvelope<T>, ProviderError> {
        self.get_envelope_url_with_limit(url, None).await
    }

    async fn get_envelope_url_with_limit<T: DeserializeOwned + Default>(
        &self,
        url: String,
        byte_limit: Option<usize>,
    ) -> Result<SubsonicEnvelope<T>, ProviderError> {
        let mut response = self.http.get(url).send().await.map_err(map_reqwest_error)?;
        let status = response.status();
        let mut bytes = Vec::new();
        const MAX_SUBSONIC_RESPONSE_BYTES: usize = 128 * 1024 * 1024;
        let limit = byte_limit.unwrap_or(MAX_SUBSONIC_RESPONSE_BYTES);
        let limit_error = || ProviderError::UnsupportedCapability(
            if byte_limit.is_some() {
                "playlist response exceeds Playback selection limit"
            } else {
                "Subsonic response exceeds configured limit"
            }.into(),
        );
        if response.content_length().is_some_and(|size| size > limit as u64) {
            return Err(limit_error());
        }
        while let Some(chunk) = response.chunk().await.map_err(map_reqwest_error)? {
            if chunk.len() > limit - bytes.len() {
                return Err(limit_error());
            }
            bytes.extend_from_slice(&chunk);
        }

        if !status.is_success() {
            return Err(match status.as_u16() {
                401 | 403 => ProviderError::Auth(format!("Subsonic request failed with {status}")),
                404 => ProviderError::NotFound {
                    item_type: "item".to_string(),
                    id: "unknown".to_string(),
                },
                _ => ProviderError::Http {
                    status: Some(status.as_u16()),
                    message: format!("Subsonic request failed with {status}"),
                },
            });
        }

        let raw: RawSubsonicEnvelope = serde_json::from_slice(&bytes)
            .map_err(|error| ProviderError::Deserialization(error.to_string()))?;
        let metadata: SubsonicResponseMetadata = serde_json::from_str(raw.response.get())
            .map_err(|error| ProviderError::Deserialization(error.to_string()))?;
        let api_error = metadata.error.as_deref().map(parse_api_error);
        if metadata.status.eq_ignore_ascii_case("failed") {
            let code = api_error.as_ref().and_then(|error| error.code);
            let message = api_error
                .as_ref()
                .and_then(|error| error.message.as_deref())
                .map(sanitize_subsonic_message)
                .unwrap_or_else(|| "Subsonic API request failed".to_string());
            return Err(match code {
                Some(40 | 41) => ProviderError::Auth(message),
                Some(70) => ProviderError::NotFound {
                    item_type: "item".to_string(),
                    id: "unknown".to_string(),
                },
                _ => ProviderError::Http {
                    status: None,
                    message,
                },
            });
        }

        let body = serde_json::from_str(raw.response.get())
            .map_err(|error| ProviderError::Deserialization(error.to_string()))?;
        let envelope = SubsonicEnvelope {
            response: SubsonicResponse {
                status: metadata.status,
                server_version: metadata.server_version,
                server_type: metadata.server_type,
                open_subsonic: metadata.open_subsonic,
                error: api_error,
                body,
            },
        };

        Ok(envelope)
    }

    fn signed_url(&self, endpoint: &str, params: &[(&str, &str)]) -> Result<String, ProviderError> {
        let mut url = self
            .server_url
            .join(&format!("rest/{endpoint}.view"))
            .map_err(|error| ProviderError::Other(error.into()))?;
        let salt = Uuid::new_v4().simple().to_string();
        let token = auth_token(&self.password, &salt);

        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("u", &self.username)
                .append_pair("t", &token)
                .append_pair("s", &salt)
                .append_pair("v", API_VERSION)
                .append_pair("c", CLIENT_NAME)
                .append_pair("f", "json");
            for (key, value) in params {
                query.append_pair(key, value);
            }
        }

        Ok(url.into())
    }
}

fn auth_token(password: &str, salt: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(password.as_bytes());
    hasher.update(salt.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn map_reqwest_error(error: reqwest::Error) -> ProviderError {
    if error.status().is_none() && !error.is_decode() {
        crate::log_to_file(&format!(
            "[subsonic transport] {}",
            super::transport_failure_diagnostic(&error)
        ));
    }
    if error.is_decode() {
        ProviderError::Deserialization(sanitize_subsonic_message(&error.to_string()))
    } else if let Some(status) = error.status() {
        match status.as_u16() {
            401 | 403 => ProviderError::Auth(sanitize_subsonic_message(&error.to_string())),
            404 => ProviderError::NotFound {
                item_type: "item".to_string(),
                id: "unknown".to_string(),
            },
            _ => ProviderError::Http {
                status: Some(status.as_u16()),
                message: sanitize_subsonic_message(&error.to_string()),
            },
        }
    } else {
        ProviderError::Http {
            status: None,
            message: sanitize_subsonic_message(&error.to_string()),
        }
    }
}

pub(crate) fn sanitize_subsonic_message(message: &str) -> String {
    super::redact_query_values(message.to_string(), SUBSONIC_SECRET_QUERY_KEYS, REDACTED)
}

fn artist_from_dto(artist: ArtistDto) -> Artist {
    Artist {
        id: artist.id,
        name: artist.name,
        album_count: non_negative_i32(artist.album_count),
        song_count: non_negative_i32(artist.song_count),
        cover_art_id: artist.cover_art,
    }
}

fn artist_from_with_albums_dto(artist: ArtistWithAlbumsDto) -> Artist {
    Artist {
        id: artist.id,
        name: artist.name,
        album_count: non_negative_i32(artist.album_count).or(Some(artist.album.len() as u32)),
        song_count: None,
        cover_art_id: artist.cover_art,
    }
}

fn album_from_dto(album: AlbumDto) -> Album {
    Album {
        id: album.id,
        title: album.name,
        artist_id: album.artist_id,
        artist_name: album.artist,
        year: non_negative_i32(album.year),
        song_count: non_negative_i32(album.song_count),
        duration_seconds: non_negative_i64(album.duration)
            .map(|seconds| u32::from(Seconds(seconds))),
        cover_art_id: album.cover_art,
        provider_metadata: Default::default(),
    }
}

fn album_from_with_songs_dto(album: AlbumWithSongsDto) -> Album {
    Album {
        id: album.id,
        title: album.name,
        artist_id: album.artist_id,
        artist_name: album.artist,
        year: non_negative_i32(album.year),
        song_count: non_negative_i32(album.song_count).or(Some(album.song.len() as u32)),
        duration_seconds: non_negative_i64(album.duration)
            .map(|seconds| u32::from(Seconds(seconds))),
        cover_art_id: album.cover_art,
        provider_metadata: Default::default(),
    }
}

fn playlist_from_dto(playlist: PlaylistDto) -> Playlist {
    Playlist {
        id: playlist.id,
        name: playlist.name,
        song_count: non_negative_i32(playlist.song_count),
        duration_seconds: non_negative_i32(playlist.duration),
        cover_art_id: playlist.cover_art,
    }
}

fn playlist_from_with_songs_dto(playlist: PlaylistWithSongsDto) -> Playlist {
    Playlist {
        id: playlist.id,
        name: playlist.name,
        song_count: non_negative_i32(playlist.song_count).or(Some(playlist.entry.len() as u32)),
        duration_seconds: non_negative_i32(playlist.duration),
        cover_art_id: playlist.cover_art,
    }
}

fn song_from_dto(song: SongDto) -> Song {
    let source_audio = crate::domain::models::SourceAudioProperties {
        transcode_limits_supported: false,
        sample_rate_hz: song.sampling_rate.filter(|v| *v > 0),
        bit_depth: song.bit_depth.filter(|v| *v > 0),
        channels: song.channel_count.filter(|v| *v > 0),
        original_size_bytes: song.size.filter(|v| *v > 0),
        audio_bitrate_bps: non_negative_i32(song.bit_rate).and_then(|v| v.checked_mul(1000)).filter(|v| *v > 0),
        average_bitrate_bps: non_negative_i32(song.bit_rate).and_then(|v| v.checked_mul(1000)).filter(|v| *v > 0),
    };
    let recording = (song.media_type.as_deref() == Some("song")
        && song
            .media_kind
            .as_deref()
            .is_none_or(|kind| kind == "music"))
    .then(|| {
        crate::playback::recording::RecordingEvidence::from_recording_fields(
            crate::playback::recording::RecordingProvenance::OpenSubsonicSong,
            song.music_brainz_id
                .as_ref()
                .and_then(serde_json::Value::as_str),
            &song.title,
            song.album.as_deref(),
        )
    });
    let artist = song.artists.as_ref().and_then(|artists| artists.first());
    let ambiguous_music_artist = song
        .artists
        .as_ref()
        .is_some_and(|artists| artists.len() > 1);
    let music_artist_ids = song
        .artists
        .as_ref()
        .map(|artists| artists.iter().map(|artist| artist.id.clone()).collect())
        .unwrap_or_else(|| song.artist_id.clone().into_iter().collect());
    let album_artist = song
        .display_album_artist
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let names: Vec<_> = song
                .album_artists
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|artist| artist.name.trim())
                .filter(|name| !name.is_empty())
                .collect();
            (!names.is_empty()).then(|| names.join(", "))
        });
    let album_loudness = parse_album_loudness(song.replay_gain.as_deref());
    let track_loudness = parse_track_loudness(song.replay_gain.as_deref());

    Song {
        album_artist,
        id: song.id,
        title: song.title,
        artist_id: song
            .artist_id
            .or_else(|| artist.map(|artist| artist.id.clone())),
        artist_name: song
            .artist
            .or_else(|| artist.map(|artist| artist.name.clone())),
        album_id: song.album_id,
        album_title: song.album,
        duration_seconds: non_negative_i64(song.duration)
            .map(|seconds| u32::from(Seconds(seconds)))
            .unwrap_or_default(),
        bitrate_kbps: non_negative_i32(song.bit_rate).map(|kbps| u32::from(Kbps(kbps))),
        track_number: non_negative_i32(song.track),
        disc_number: non_negative_i32(song.disc_number),
        cover_art_id: song.cover_art,
        date_added: song.created,
        last_played_at: song.played,
        play_count: non_negative_i32(song.play_count),
        is_favorite: Some(
            song.starred
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty()),
        ),
        content_type: song.content_type,
        suffix: song.suffix,
        size_bytes: song.size,
        album_loudness,
        track_loudness,
        provider_metadata: crate::domain::models::ProviderItemMetadata {
            source_audio,
            recording,
            ambiguous_music_artist,
            music_artist_ids,
            ..Default::default()
        },
    }
}

fn song_from_dto_with_capability(song: SongDto, open_subsonic: bool) -> Song {
    let mut song = song_from_dto(song);
    if !open_subsonic {
        song.album_loudness = AlbumLoudnessEvidence::Absent;
        song.track_loudness = crate::domain::models::TrackLoudnessEvidence::Absent;
    }
    song
}

fn parse_api_error(value: &serde_json::value::RawValue) -> ApiErrorDto {
    let value = serde_json::from_str::<serde_json::Value>(value.get()).ok();
    let object = value.as_ref().and_then(serde_json::Value::as_object);
    ApiErrorDto {
        code: object
            .and_then(|object| object.get("code"))
            .and_then(serde_json::Value::as_i64)
            .and_then(|code| i32::try_from(code).ok()),
        message: object
            .and_then(|object| object.get("message"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
    }
}

fn parse_album_loudness(value: Option<&serde_json::value::RawValue>) -> AlbumLoudnessEvidence {
    let Some(value) = value else {
        return AlbumLoudnessEvidence::Absent;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(value.get()) else {
        return AlbumLoudnessEvidence::Rejected;
    };
    let Some(object) = value.as_object() else {
        return AlbumLoudnessEvidence::Rejected;
    };
    if object.get("baseGain").is_some_and(|value| {
        value
            .as_f64()
            .is_none_or(|gain| !gain.is_finite() || gain != 0.0)
    }) {
        return AlbumLoudnessEvidence::Rejected;
    }
    let (Some(gain), Some(peak)) = (
        object.get("albumGain").and_then(serde_json::Value::as_f64),
        object.get("albumPeak").and_then(serde_json::Value::as_f64),
    ) else {
        return AlbumLoudnessEvidence::Rejected;
    };
    AlbumLoudnessEvidence::open_subsonic(gain, peak)
}

fn parse_track_loudness(
    value: Option<&serde_json::value::RawValue>,
) -> crate::domain::models::TrackLoudnessEvidence {
    use crate::domain::models::TrackLoudnessEvidence;
    let Some(value) = value else {
        return TrackLoudnessEvidence::Absent;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(value.get()) else {
        return TrackLoudnessEvidence::Rejected;
    };
    let Some(object) = value.as_object() else {
        return TrackLoudnessEvidence::Rejected;
    };
    if object.get("baseGain").is_some_and(|value| {
        value
            .as_f64()
            .is_none_or(|gain| !gain.is_finite() || gain != 0.0)
    }) {
        return TrackLoudnessEvidence::Rejected;
    }
    let (Some(gain), Some(peak)) = (
        object.get("trackGain").and_then(serde_json::Value::as_f64),
        object.get("trackPeak").and_then(serde_json::Value::as_f64),
    ) else {
        return TrackLoudnessEvidence::Rejected;
    };
    TrackLoudnessEvidence::open_subsonic(gain, peak)
}

fn album_matches_letter(name: &str, letter: Option<&str>) -> bool {
    let Some(letter) = letter.map(str::trim).filter(|letter| !letter.is_empty()) else {
        return true;
    };
    let Some(first) = name.chars().find(|ch| !ch.is_whitespace()) else {
        return letter == "#";
    };
    if letter == "#" {
        return !first.is_ascii_alphabetic();
    }
    let Some(expected) = letter.chars().next() else {
        return true;
    };
    first.eq_ignore_ascii_case(&expected)
}

fn page_vec<T>(items: Vec<T>, offset: u32, limit: u32, total: u32) -> (Vec<T>, u32) {
    let page = if limit > 0 {
        items
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect()
    } else {
        items.into_iter().skip(offset as usize).collect()
    };
    (page, total)
}

fn song_created_event(song: SongDto) -> ChangeEvent {
    ChangeEvent {
        item: ItemRef {
            id: song.id.clone(),
            item_type: ItemType::Song,
        },
        change_type: ChangeType::Created,
        version: subsonic_song_version(&song),
    }
}

fn song_metadata_changed(expected: &ProviderSyncedSong, actual: &SongDto) -> bool {
    let mut compared = false;
    let mut changed = false;

    if expected.size.is_some() && actual.size.is_some() {
        compared = true;
        changed |= expected.size != actual.size;
    }
    if expected.content_type.is_some() && actual.content_type.is_some() {
        compared = true;
        changed |= expected.content_type.as_deref() != actual.content_type.as_deref();
    }
    if expected.suffix.is_some() && actual.suffix.is_some() {
        compared = true;
        changed |= expected.suffix.as_deref() != actual.suffix.as_deref();
    }

    compared && changed
}

fn album_song_changes(
    expected: &[&ProviderSyncedSong],
    actual: &[SongDto],
    emit_created: bool,
) -> Vec<ChangeEvent> {
    let expected_by_id: HashMap<&str, &ProviderSyncedSong> = expected
        .iter()
        .map(|song| (song.song_id.as_str(), *song))
        .collect();
    let actual_by_id: HashMap<&str, &SongDto> =
        actual.iter().map(|song| (song.id.as_str(), song)).collect();
    let mut changes = Vec::new();

    let mut actual_songs: Vec<&SongDto> = actual.iter().collect();
    actual_songs.sort_by(|left, right| left.id.cmp(&right.id));
    for song in actual_songs {
        match expected_by_id.get(song.id.as_str()) {
            None if emit_created => changes.push(song_created_event(song.clone())),
            None => {}
            Some(expected) if song_metadata_changed(expected, song) => changes.push(ChangeEvent {
                item: ItemRef {
                    id: song.id.clone(),
                    item_type: ItemType::Song,
                },
                change_type: ChangeType::Updated,
                version: subsonic_song_version(song),
            }),
            Some(_) => {}
        }
    }

    let mut removed: Vec<&ProviderSyncedSong> = expected
        .iter()
        .copied()
        .filter(|song| !actual_by_id.contains_key(song.song_id.as_str()))
        .collect();
    removed.sort_by(|left, right| left.song_id.cmp(&right.song_id));
    for song in removed {
        changes.push(ChangeEvent {
            item: ItemRef {
                id: song.song_id.clone(),
                item_type: ItemType::Song,
            },
            change_type: ChangeType::Deleted,
            version: song.version.clone(),
        });
    }

    changes
}

fn subsonic_song_version(song: &SongDto) -> Option<String> {
    match (&song.album_id, &song.size, &song.content_type, &song.suffix) {
        (Some(album_id), Some(size), Some(content_type), Some(suffix)) => Some(format!(
            "subsonic:{}|{}|{}|{}|{}",
            song.id, album_id, size, content_type, suffix
        )),
        _ => None,
    }
}

fn non_negative_i32(value: Option<i32>) -> Option<u32> {
    value.and_then(|value| u32::try_from(value).ok())
}

fn non_negative_i64(value: Option<i64>) -> Option<u32> {
    value.and_then(|value| u32::try_from(value).ok())
}

#[derive(Debug)]
struct SubsonicEnvelope<T> {
    response: SubsonicResponse<T>,
}

#[derive(Debug)]
struct SubsonicResponse<T> {
    status: String,
    server_version: Option<String>,
    server_type: Option<String>,
    open_subsonic: Option<bool>,
    error: Option<ApiErrorDto>,
    body: T,
}

#[derive(Debug, Deserialize)]
struct RawSubsonicEnvelope {
    #[serde(rename = "subsonic-response")]
    response: Box<serde_json::value::RawValue>,
}

#[derive(Debug, Deserialize)]
struct SubsonicResponseMetadata {
    status: String,
    #[serde(default, rename = "version")]
    server_version: Option<String>,
    #[serde(default, rename = "type")]
    server_type: Option<String>,
    #[serde(default, rename = "openSubsonic")]
    open_subsonic: Option<bool>,
    #[serde(default)]
    error: Option<Box<serde_json::value::RawValue>>,
}

struct PingResult {
    open_subsonic: bool,
    server_version: Option<String>,
    server_type: Option<String>,
    implementation_version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiErrorDto {
    code: Option<i32>,
    message: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct NoBody {}

#[derive(Debug, Default, Deserialize)]
struct PingBody {
    #[serde(default, rename = "serverVersion")]
    implementation_version: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct OpenSubsonicExtensionsBody {
    #[serde(default, rename = "openSubsonicExtensions")]
    open_subsonic_extensions: Vec<OpenSubsonicExtension>,
}

#[derive(Debug, Deserialize)]
struct OpenSubsonicExtension {
    name: String,
    #[serde(default)]
    versions: Vec<u32>,
}

#[derive(Debug, Default, Deserialize)]
struct ArtistsBody {
    artists: ArtistsDto,
}

#[derive(Debug, Default, Deserialize)]
struct ArtistsDto {
    #[serde(default)]
    index: Vec<ArtistIndexDto>,
}

#[derive(Debug, Default, Deserialize)]
struct ArtistIndexDto {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    artist: Vec<ArtistDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct ArtistDto {
    id: String,
    name: String,
    #[serde(rename = "albumCount")]
    album_count: Option<i32>,
    #[serde(rename = "songCount")]
    song_count: Option<i32>,
    #[serde(rename = "coverArt")]
    cover_art: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ArtistWithAlbumsBody {
    artist: ArtistWithAlbumsDto,
}

#[derive(Debug, Default, Deserialize)]
struct ArtistInfo2Body {
    #[serde(default, rename = "artistInfo2")]
    artist_info2: ArtistInfo2Dto,
}

#[derive(Debug, Default, Deserialize)]
struct ArtistInfo2Dto {
    #[serde(default, rename = "similarArtist")]
    similar_artist: Vec<ArtistDto>,
}

#[derive(Debug, Default, Deserialize)]
struct ArtistWithAlbumsDto {
    id: String,
    name: String,
    #[serde(rename = "albumCount")]
    album_count: Option<i32>,
    #[serde(rename = "coverArt")]
    cover_art: Option<String>,
    #[serde(default)]
    album: Vec<AlbumDto>,
}

#[derive(Debug, Default, Deserialize)]
struct AlbumList2Body {
    #[serde(rename = "albumList2")]
    album_list2: AlbumListDto,
}

#[derive(Debug, Default, Deserialize)]
struct AlbumListDto {
    #[serde(default)]
    album: Vec<AlbumDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct AlbumDto {
    id: String,
    name: String,
    artist: Option<String>,
    #[serde(rename = "artistId")]
    artist_id: Option<String>,
    year: Option<i32>,
    #[serde(rename = "songCount")]
    song_count: Option<i32>,
    duration: Option<i64>,
    #[serde(rename = "coverArt")]
    cover_art: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct AlbumWithSongsBody {
    album: AlbumWithSongsDto,
}

#[derive(Debug, Default, Deserialize)]
struct AlbumWithSongsDto {
    id: String,
    name: String,
    artist: Option<String>,
    #[serde(rename = "artistId")]
    artist_id: Option<String>,
    year: Option<i32>,
    #[serde(rename = "songCount")]
    song_count: Option<i32>,
    duration: Option<i64>,
    #[serde(rename = "coverArt")]
    cover_art: Option<String>,
    #[serde(default)]
    song: Vec<SongDto>,
}

#[derive(Debug, Default, Deserialize)]
struct PlaylistsBody {
    playlists: PlaylistsDto,
}

#[derive(Debug, Default, Deserialize)]
struct PlaylistsDto {
    #[serde(default)]
    playlist: Vec<PlaylistDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct PlaylistDto {
    id: String,
    name: String,
    #[serde(rename = "songCount")]
    song_count: Option<i32>,
    duration: Option<i32>,
    #[serde(rename = "coverArt")]
    cover_art: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct PlaylistWithSongsBody {
    playlist: PlaylistWithSongsDto,
}

#[derive(Debug, Default, Deserialize)]
struct PlaylistWithSongsDto {
    id: String,
    name: String,
    #[serde(rename = "songCount")]
    song_count: Option<i32>,
    duration: Option<i32>,
    #[serde(rename = "coverArt")]
    cover_art: Option<String>,
    #[serde(default)]
    entry: Vec<SongDto>,
}

#[derive(Debug, Default, Deserialize)]
struct Search3Body {
    #[serde(rename = "searchResult3")]
    search_result3: Search3Dto,
}

#[derive(Debug, Default, Deserialize)]
struct SongBody {
    song: SongDto,
}

#[derive(Debug, Default, Deserialize)]
struct Search3Dto {
    #[serde(default)]
    artist: Vec<ArtistDto>,
    #[serde(default)]
    album: Vec<AlbumDto>,
    #[serde(default)]
    song: Vec<SongDto>,
    #[serde(default)]
    playlist: Vec<PlaylistDto>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct SongDto {
    id: String,
    title: String,
    #[serde(default, rename = "musicBrainzId")]
    music_brainz_id: Option<serde_json::Value>,
    #[serde(default, rename = "mediaType")]
    media_type: Option<String>,
    #[serde(default, rename = "type")]
    media_kind: Option<String>,
    album: Option<String>,
    artist: Option<String>,
    #[serde(default, rename = "displayAlbumArtist")]
    display_album_artist: Option<String>,
    #[serde(default, rename = "albumArtists")]
    album_artists: Option<Vec<ArtistDto>>,
    #[serde(rename = "albumId")]
    album_id: Option<String>,
    #[serde(rename = "artistId")]
    artist_id: Option<String>,
    duration: Option<i64>,
    #[serde(rename = "bitRate")]
    bit_rate: Option<i32>,
    #[serde(default, rename = "samplingRate")]
    sampling_rate: Option<u32>,
    #[serde(default, rename = "bitDepth")]
    bit_depth: Option<u32>,
    #[serde(default, rename = "channelCount")]
    channel_count: Option<u32>,
    track: Option<i32>,
    #[serde(rename = "discNumber")]
    disc_number: Option<i32>,
    #[serde(rename = "coverArt")]
    cover_art: Option<String>,
    size: Option<u64>,
    #[serde(rename = "contentType")]
    content_type: Option<String>,
    suffix: Option<String>,
    #[serde(rename = "playCount")]
    play_count: Option<i32>,
    starred: Option<String>,
    played: Option<String>,
    created: Option<String>,
    #[serde(default)]
    artists: Option<Vec<ArtistDto>>,
    #[serde(default, rename = "replayGain")]
    replay_gain: Option<Box<serde_json::value::RawValue>>,
}

#[derive(Debug, Default, Deserialize)]
struct IndexesBody {
    indexes: IndexesDto,
}

#[derive(Debug, Default, Deserialize)]
struct IndexesDto {
    #[serde(default)]
    index: Vec<ArtistIndexDto>,
}

#[derive(Debug, Default, Deserialize)]
struct GenresBody {
    genres: GenresDto,
}

#[derive(Debug, Default, Deserialize)]
struct GenresDto {
    #[serde(default)]
    genre: Vec<GenreDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct GenreDto {
    #[serde(rename = "value")]
    name: String,
    #[serde(rename = "songCount")]
    song_count: Option<i32>,
    #[serde(rename = "albumCount")]
    _album_count: Option<i32>,
}

#[derive(Debug, Default, Deserialize)]
struct SongsByGenreBody {
    #[serde(rename = "songsByGenre")]
    songs_by_genre: SongsByGenreDto,
}

#[derive(Debug, Default, Deserialize)]
struct SongsByGenreDto {
    #[serde(default)]
    song: Vec<SongDto>,
}

#[derive(Debug, Default, Deserialize)]
struct Starred2Body {
    starred2: Starred2Dto,
}

#[derive(Debug, Default, Deserialize)]
struct Starred2Dto {
    #[serde(default)]
    artist: Vec<ArtistDto>,
    #[serde(default)]
    album: Vec<AlbumDto>,
    #[serde(default)]
    song: Vec<SongDto>,
}

fn genre_from_dto(genre: GenreDto) -> Genre {
    Genre {
        id: genre.name.clone(),
        name: genre.name,
        song_count: non_negative_i32(genre.song_count),
        cover_art_id: None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn open_subsonic_album_artists_use_display_then_nonblank_names() {
        for (extra, expected) in [
            (
                serde_json::json!({"displayAlbumArtist":" Various Artists ", "albumArtists":[{"id":"a", "name":"Other"}]}),
                Some("Various Artists"),
            ),
            (
                serde_json::json!({"displayAlbumArtist":" ", "albumArtists":[{"id":"a", "name":" First "}, {"id":"blank", "name":" "}, {"id":"b", "name":"Second"}]}),
                Some("First, Second"),
            ),
            (
                serde_json::json!({"albumArtists":[{"id":"blank", "name":" "}]}),
                None,
            ),
            (serde_json::json!({}), None),
        ] {
            let mut value = serde_json::json!({"id":"guest-track", "title":"Duet", "artist":"Main feat. Guest", "artistId":"performer"});
            value
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let song = song_from_dto(serde_json::from_value(value).unwrap());
            assert_eq!(song.album_artist.as_deref(), expected);
            assert_eq!(song.artist_name.as_deref(), Some("Main feat. Guest"));
            assert_eq!(song.artist_id.as_deref(), Some("performer"));
        }
    }

    use super::*;
    use crate::providers::{BrowseCapabilities, BrowseMode, MediaProvider, ScrobbleSubmission};
    use mockito::{Matcher, Server};

    const USERNAME: &str = "arthur";
    const PASSWORD: &str = "raw-password";

    fn ok(body: &str) -> String {
        format!(
            r#"{{"subsonic-response":{{"status":"ok","version":"1.16.1","openSubsonic":true,{body}}}}}"#
        )
    }

    async fn provider(server: &Server) -> SubsonicProvider {
        let client = SubsonicClient::new(server.url(), USERNAME, PASSWORD).expect("client");
        SubsonicProvider::from_client_for_tests(client, true)
    }
    #[tokio::test]
    async fn numeric_rating_pages_are_bounded_and_qualify_once() {
        let mut server = Server::new_async().await;
        let ping = server.mock("GET","/rest/ping.view").match_query(Matcher::Any)
            .with_body(ok(r#""type":"navidrome""#)).expect(1).create_async().await;
        let songs: Vec<_> = (0..500).map(|i| serde_json::json!({"id":i.to_string(),"userRating":i%6})).collect();
        let first = server.mock("GET","/rest/search3.view")
            .match_query(Matcher::AllOf(vec![Matcher::UrlEncoded("songOffset".into(),"0".into()),Matcher::UrlEncoded("songCount".into(),"500".into()),Matcher::UrlEncoded("query".into(),"".into())]))
            .with_body(serde_json::json!({"subsonic-response":{"status":"ok","searchResult3":{"song":songs}}}).to_string()).expect(1).create_async().await;
        let last = server.mock("GET","/rest/search3.view").match_query(Matcher::UrlEncoded("songOffset".into(),"500".into()))
            .with_body(ok(r#""searchResult3":{"song":[{"id":"last"}]}"#)).expect(1).create_async().await;
        let provider = provider(&server).await;
        let (ratings,next) = provider.numeric_ratings_page(0).await.unwrap();
        assert_eq!(ratings.len(),500); assert_eq!(next,Some(500));
        assert_eq!(ratings[4],("4".into(),4));
        assert_eq!(provider.numeric_ratings_page(500).await.unwrap(),(vec![("last".into(),0)],None));
        assert!(provider.numeric_ratings_page(1).await.is_err());
        assert!(provider.numeric_ratings_page(1_000_500).await.is_err());
        ping.assert_async().await; first.assert_async().await; last.assert_async().await;
    }
    #[tokio::test]
    async fn numeric_rating_response_limits_are_reported_as_failures() {
        for endpoint in ["ping", "search3"] {
            let mut server = Server::new_async().await;
            let _ping = if endpoint == "search3" {Some(server.mock("GET","/rest/ping.view").match_query(Matcher::Any)
                .with_body(ok(r#""type":"navidrome""#)).create_async().await)} else {None};
            let oversized = server.mock("GET",format!("/rest/{endpoint}.view").as_str()).match_query(Matcher::Any)
                .with_body("x".repeat(if endpoint == "ping" {64 * 1024 + 1} else {8 * 1024 * 1024 + 1}))
                .expect(1).create_async().await;
            let result = provider(&server).await.numeric_ratings_page(0).await;
            assert!(matches!(result, Err(ProviderError::Deserialization(_))), "{endpoint}: {result:?}");
            oversized.assert_async().await;
        }
    }
    #[tokio::test]
    async fn numeric_rating_pages_reject_unsupported_and_invalid_values() {
        for (server_type, songs) in [
            ("generic",serde_json::json!([])),
            ("navidrome",serde_json::json!([{"id":"track","userRating":6}])),
            ("navidrome",serde_json::json!([{"id":"track","userRating":-1}])),
            ("navidrome",serde_json::json!([{"id":"track","userRating":"4"}])),
            ("navidrome",serde_json::json!([{"userRating":4}])),
            ("navidrome",serde_json::json!([{"id":"","userRating":4}])),
            ("navidrome",serde_json::json!((0..501).map(|i|serde_json::json!({"id":i.to_string()})).collect::<Vec<_>>())),
        ] {
            let mut server = Server::new_async().await;
            let _ping = server.mock("GET","/rest/ping.view").match_query(Matcher::Any)
                .with_body(serde_json::json!({"subsonic-response":{"status":"ok","type":server_type}}).to_string()).create_async().await;
            let request = server.mock("GET","/rest/search3.view").match_query(Matcher::Any)
                .with_body(serde_json::json!({"subsonic-response":{"status":"ok","searchResult3":{"song":songs}}}).to_string())
                .expect(if server_type == "generic" {0} else {1}).create_async().await;
            assert!(provider(&server).await.numeric_ratings_page(0).await.is_err());
            request.assert_async().await;
        }
    }

    fn auth_matchers() -> Vec<Matcher> {
        vec![
            Matcher::UrlEncoded("u".into(), USERNAME.into()),
            Matcher::UrlEncoded("v".into(), API_VERSION.into()),
            Matcher::UrlEncoded("c".into(), CLIENT_NAME.into()),
            Matcher::UrlEncoded("f".into(), "json".into()),
        ]
    }

    #[tokio::test]
    async fn library_page_preserves_navidrome_starred_and_play_count() {
        let mut server = Server::new_async().await;
        let mock = server.mock("GET", "/rest/search3.view")
            .match_query(Matcher::AllOf(vec![Matcher::UrlEncoded("songOffset".into(), "0".into()), Matcher::UrlEncoded("songCount".into(), "100".into())]))
            .with_body(ok(r#""searchResult3":{"song":[{"id":"fav","title":"Favorite","starred":"2026-10-02T12:00:00Z","playCount":37},{"id":"plain","title":"Other","playCount":2}]}"#))
            .create_async().await;
        let page = provider(&server)
            .await
            .list_all_songs_page(None, 0, 100)
            .await
            .unwrap()
            .0;
        assert_eq!(page[0].is_favorite, Some(true));
        assert_eq!(page[0].play_count, Some(37));
        assert_eq!(page[1].is_favorite, Some(false));
        assert_eq!(page[1].play_count, Some(2));
        mock.assert_async().await;
    }

    #[test]
    fn song_conversion_preserves_subsonic_units_and_optional_fields() {
        let song = song_from_dto(SongDto {
            id: "song-id".to_string(),
            title: "Track".to_string(),
            music_brainz_id: None,
            media_type: None,
            media_kind: None,
            album: Some("Album".to_string()),
            artist: Some("Artist".to_string()),
            display_album_artist: None,
            album_artists: None,
            album_id: Some("album-id".to_string()),
            artist_id: Some("artist-id".to_string()),
            duration: Some(319),
            bit_rate: Some(256),
            sampling_rate: Some(96_000), bit_depth: Some(24), channel_count: Some(6),
            track: Some(7),
            disc_number: Some(2),
            cover_art: Some("cover-id".to_string()),
            size: Some(1_234),
            content_type: Some("audio/flac".to_string()),
            suffix: Some("flac".to_string()),
            play_count: Some(12),
            starred: Some("2026-05-22T12:00:00Z".into()),
            played: Some("2026-05-22T12:00:00Z".to_string()),
            created: Some("2026-05-01T00:00:00Z".to_string()),
            artists: None,
            replay_gain: None,
        });

        assert_eq!(song.id, "song-id");
        assert_eq!(song.duration_seconds, 319);
        assert_eq!(song.disc_number, Some(2));
        assert_eq!(song.track_number, Some(7));
        assert_eq!(song.bitrate_kbps, Some(256));
        assert_eq!(song.provider_metadata.source_audio.sample_rate_hz, Some(96_000));
        assert_eq!(song.provider_metadata.source_audio.bit_depth, Some(24));
        assert_eq!(song.provider_metadata.source_audio.channels, Some(6));
        assert!(!song.provider_metadata.source_audio.transcode_limits_supported);
        assert_eq!(song.album_id.as_deref(), Some("album-id"));
        assert_eq!(song.artist_id.as_deref(), Some("artist-id"));
        assert_eq!(song.cover_art_id.as_deref(), Some("cover-id"));
        assert_eq!(song.content_type.as_deref(), Some("audio/flac"));
        assert_eq!(song.suffix.as_deref(), Some("flac"));
        assert_eq!(song.play_count, Some(12));
        assert_eq!(song.is_favorite, Some(true));
        assert_eq!(song.last_played_at.as_deref(), Some("2026-05-22T12:00:00Z"));
        assert_eq!(song.date_added.as_deref(), Some("2026-05-01T00:00:00Z"));
        assert_ne!(song.cover_art_id.as_deref(), Some("song-id"));
    }

    #[test]
    fn open_subsonic_recording_requires_song_entity_and_one_uuid() {
        let id = "189002e7-3285-4e2e-92a3-7f6c30d407a2";
        let make = |extra: serde_json::Value| {
            let mut value = serde_json::json!({"id":"local", "title":"Take"});
            value
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            song_from_dto(serde_json::from_value(value).unwrap())
        };
        let exact = make(serde_json::json!({"mediaType":"song","type":"music","musicBrainzId":id}));
        assert_eq!(
            exact
                .provider_metadata
                .recording
                .as_ref()
                .and_then(|e| e.key())
                .map(|k| k.as_str()),
            Some("mbrec:1:189002e7-3285-4e2e-92a3-7f6c30d407a2:plain")
        );
        for metadata in [
            serde_json::json!({"musicBrainzId":id}),
            serde_json::json!({"mediaType":"album","musicBrainzId":id}),
            serde_json::json!({"mediaType":"song","musicBrainzId":"bad"}),
            serde_json::json!({"mediaType":"song","musicBrainzId":[id,id]}),
            serde_json::json!({"mediaType":"song","isrc":["USSM18300073"]}),
        ] {
            assert!(
                make(metadata)
                    .provider_metadata
                    .recording
                    .as_ref()
                    .and_then(|e| e.key())
                    .is_none()
            );
        }
    }

    #[test]
    fn song_conversion_keeps_missing_optional_fields_none() {
        let song = song_from_dto(SongDto {
            id: "song-id".to_string(),
            title: "Track".to_string(),
            music_brainz_id: None,
            media_type: None,
            media_kind: None,
            album: None,
            artist: None,
            display_album_artist: None,
            album_artists: None,
            album_id: None,
            artist_id: None,
            duration: None,
            bit_rate: None,
            sampling_rate: None, bit_depth: None, channel_count: None,
            track: None,
            disc_number: None,
            cover_art: None,
            size: None,
            content_type: None,
            suffix: None,
            play_count: None,
            starred: None,
            played: None,
            created: None,
            artists: None,
            replay_gain: None,
        });

        assert_eq!(song.is_favorite, Some(false));
        assert_eq!(song.duration_seconds, 0);
        assert_eq!(song.bitrate_kbps, None);
        assert_eq!(song.cover_art_id, None);
    }

    #[test]
    fn multiple_music_artists_are_flagged_for_radio_even_with_a_primary_id() {
        let dto: SongDto = serde_json::from_value(serde_json::json!({
            "id":"track", "title":"Duet", "artistId":"first",
            "artists":[{"id":"first","name":"First"},{"id":"second","name":"Second"}]
        }))
        .unwrap();
        let song = song_from_dto(dto);
        assert_eq!(song.artist_id.as_deref(), Some("first"));
        assert!(song.provider_metadata.ambiguous_music_artist);
        assert_eq!(
            song.provider_metadata.music_artist_ids,
            vec!["first", "second"]
        );
    }

    #[test]
    fn optional_similar_artist_response_requires_stable_ids() {
        let body: ArtistInfo2Body = serde_json::from_value(serde_json::json!({
            "artistInfo2": {"similarArtist": [{"id":"local-1","name":"Artist"}]}
        }))
        .unwrap();
        assert_eq!(body.artist_info2.similar_artist[0].id, "local-1");
        let empty: ArtistInfo2Body =
            serde_json::from_value(serde_json::json!({"artistInfo2": {}})).unwrap();
        assert!(empty.artist_info2.similar_artist.is_empty());
        assert!(
            serde_json::from_value::<ArtistInfo2Body>(serde_json::json!({
                "artistInfo2": {"similarArtist": [{"name":"Name without ID"}]}
            }))
            .is_err()
        );
    }

    #[tokio::test]
    async fn shared_track_credit_survives_unavailable_artist_info() {
        let mut server = Server::new_async().await;
        let _artist = server
            .mock("GET", "/rest/getArtist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "first".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""artist":{"id":"first","name":"First","album":[{"id":"album","name":"Album"}]}"#,
            ))
            .create_async()
            .await;
        let _album = server
            .mock("GET", "/rest/getAlbum.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "album".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""album":{"id":"album","name":"Album","song":[{"id":"track","title":"Duet","artists":[{"id":"first","name":"First"},{"id":"second","name":"Second"}]}]}"#,
            ))
            .create_async()
            .await;
        let _artist_info = server
            .mock("GET", "/rest/getArtistInfo2.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "first".into()));
                matchers
            }))
            .with_status(404)
            .create_async()
            .await;

        let relations = provider(&server)
            .await
            .related_artists("first", 8)
            .await
            .expect("verified credits remain usable");
        assert_eq!(relations.len(), 1);
        assert_eq!(relations[0].artist_id, "second");
        assert_eq!(
            relations[0].kind,
            crate::providers::ArtistRelationKind::SharedTrackCredit
        );
    }

    #[test]
    fn open_subsonic_album_replay_gain_is_tolerant_and_pair_complete() {
        let base = serde_json::json!({
            "id":"song", "title":"Track", "albumId":"album",
            "suffix":"flac", "contentType":"audio/flac"
        });
        let mut valid = base.clone();
        valid.as_object_mut().unwrap().insert(
            "replayGain".into(),
            serde_json::json!({"albumGain":-7.25,"albumPeak":0.91}),
        );
        let song = song_from_dto(serde_json::from_value(valid).unwrap());
        assert_eq!(song.album_loudness.values(), Some((-7.25, 0.91)));

        for replay_gain in [
            serde_json::json!({"albumGain":-7.25}),
            serde_json::json!({"albumPeak":0.91}),
            serde_json::json!({"albumGain":"-7.25","albumPeak":0.91}),
            serde_json::json!({"albumGain":-7.25,"albumPeak":null}),
            serde_json::json!([]),
            serde_json::json!({"albumGain":-7.25,"albumPeak":0.91,"baseGain":1.0}),
        ] {
            let mut value = base.clone();
            value
                .as_object_mut()
                .unwrap()
                .insert("replayGain".into(), replay_gain);
            let song = song_from_dto(serde_json::from_value(value).unwrap());
            assert_eq!(song.album_loudness, AlbumLoudnessEvidence::Rejected);
        }
        let absent = song_from_dto(serde_json::from_value(base).unwrap());
        assert_eq!(absent.album_loudness, AlbumLoudnessEvidence::Absent);

        let with_ignored_track_fields: SongDto = serde_json::from_value(serde_json::json!({
            "id":"song", "title":"Track", "albumId":"album", "suffix":"flac",
            "replayGain":{"albumGain":-7.25,"albumPeak":0.91,"baseGain":0.0,
                "trackGain":12.0,"trackPeak":4.0,"fallbackGain":20.0}
        }))
        .unwrap();
        assert_eq!(
            song_from_dto(with_ignored_track_fields)
                .album_loudness
                .values(),
            Some((-7.25, 0.91))
        );

        let overflow: SongDto = serde_json::from_str(
            r#"{"id":"song","title":"Track","replayGain":{"albumGain":1e400,"albumPeak":1}}"#,
        )
        .expect("overflow in optional loudness metadata must not reject the song DTO");
        assert_eq!(
            song_from_dto(overflow).album_loudness,
            AlbumLoudnessEvidence::Rejected
        );
    }

    #[test]
    fn track_replay_gain_is_independent_of_album_fields_and_capability_gated() {
        let row: SongDto = serde_json::from_value(serde_json::json!({
            "id":"song", "title":"Track", "suffix":"flac", "contentType":"audio/flac",
            "replayGain":{"trackGain":-4.0,"trackPeak":1.2,
                          "albumGain":"broken","albumPeak":0.8}
        }))
        .unwrap();
        let song = song_from_dto_with_capability(row.clone(), true);
        assert_eq!(song.track_loudness.values(), Some((-4.0, 1.2)));
        assert_eq!(song.album_loudness, AlbumLoudnessEvidence::Rejected);
        assert_eq!(
            song_from_dto_with_capability(row, false).track_loudness,
            crate::domain::models::TrackLoudnessEvidence::Absent
        );
    }

    #[test]
    fn track_replay_gain_rejects_partial_malformed_base_gain_and_overflow() {
        use crate::domain::models::TrackLoudnessEvidence;
        let base = serde_json::json!({"id":"song", "title":"Track"});
        for replay_gain in [
            serde_json::json!({"trackGain":-4.0}),
            serde_json::json!({"trackPeak":0.8}),
            serde_json::json!({"trackGain":"-4.0","trackPeak":0.8}),
            serde_json::json!({"trackGain":-4.0,"trackPeak":null}),
            serde_json::json!({"trackGain":-4.0,"trackPeak":0.8,"baseGain":1.0}),
            serde_json::json!({"albumGain":-4.0,"albumPeak":0.8}),
            serde_json::json!([]),
        ] {
            let mut row = base.clone();
            row.as_object_mut()
                .unwrap()
                .insert("replayGain".into(), replay_gain);
            let song = song_from_dto_with_capability(serde_json::from_value(row).unwrap(), true);
            assert_eq!(song.track_loudness, TrackLoudnessEvidence::Rejected);
        }
        let overflow: SongDto = serde_json::from_str(
            r#"{"id":"song","title":"Track","replayGain":{"trackGain":1e400,"trackPeak":1}}"#,
        )
        .unwrap();
        assert_eq!(
            song_from_dto(overflow).track_loudness,
            TrackLoudnessEvidence::Rejected
        );
        let valid: SongDto = serde_json::from_value(serde_json::json!({
            "id":"song","title":"Track","replayGain":{"trackGain":0.0,"trackPeak":1.2}
        }))
        .unwrap();
        assert_eq!(
            song_from_dto(valid).track_loudness.values(),
            Some((0.0, 1.2))
        );
        let malformed_track: SongDto = serde_json::from_value(serde_json::json!({
            "id":"song","title":"Track","replayGain":{
                "trackGain":"not dB","trackPeak":0.8,"albumGain":-3.0,"albumPeak":0.9
            }
        }))
        .unwrap();
        let song = song_from_dto(malformed_track);
        assert_eq!(song.track_loudness, TrackLoudnessEvidence::Rejected);
        assert_eq!(song.album_loudness.values(), Some((-3.0, 0.9)));
    }

    #[tokio::test]
    async fn connect_pings_once_and_caches_capabilities() {
        let mut server = Server::new_async().await;
        let _ping = server
            .mock("GET", "/rest/ping.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"subsonic-response":{"status":"ok","version":"1.16.1","openSubsonic":true}}"#,
            )
            .expect(1)
            .create_async()
            .await;

        let provider = SubsonicProvider::connect(ProviderCredentials {
            server_url: server.url(),
            credential: CredentialKind::Password {
                username: USERNAME.to_string(),
                password: PASSWORD.to_string(),
            },
        })
        .await
        .expect("provider");

        assert_eq!(provider.server_type(), ServerType::OpenSubsonic);
        assert_eq!(
            provider.capabilities(),
            Capabilities {
                open_subsonic: true,
                supports_changes_since: true,
                supports_server_transcoding: true,
                supports_playlist_write: true,
                browse: BrowseCapabilities {
                    list_modes: vec![
                        BrowseMode::Artists,
                        BrowseMode::Albums,
                        BrowseMode::Playlists,
                        BrowseMode::Genres,
                        BrowseMode::Tracks,
                        BrowseMode::RecentlyAdded,
                        BrowseMode::FrequentlyPlayed,
                        BrowseMode::RecentlyPlayed,
                        BrowseMode::Favorites,
                    ],
                },
            }
        );
        assert!(provider.capabilities().open_subsonic);
    }

    #[test]
    fn classic_subsonic_keeps_history_modes_hidden() {
        let provider = SubsonicProvider::from_client_for_tests(
            SubsonicClient::new("http://localhost", USERNAME, PASSWORD).expect("client"),
            false,
        );

        assert_eq!(
            provider.capabilities().browse.list_modes,
            vec![
                BrowseMode::Artists,
                BrowseMode::Albums,
                BrowseMode::Playlists,
                BrowseMode::Genres,
                BrowseMode::Favorites,
            ]
        );
        assert!(
            !provider
                .capabilities()
                .browse
                .list_modes
                .contains(&BrowseMode::Tracks)
        );
    }

    #[tokio::test]
    async fn classic_subsonic_list_tracks_unfiltered_unsupported() {
        let provider = SubsonicProvider::from_client_for_tests(
            SubsonicClient::new("http://localhost", USERNAME, PASSWORD).expect("client"),
            false,
        );
        let result = provider
            .list_tracks(crate::providers::TrackListFilter {
                start_index: 0,
                limit: 50,
                ..Default::default()
            })
            .await;
        assert!(matches!(
            result,
            Err(ProviderError::UnsupportedCapability(_))
        ));
    }

    #[tokio::test]
    async fn rejects_token_credentials() {
        let result = SubsonicProvider::connect(ProviderCredentials {
            server_url: "http://localhost".to_string(),
            credential: CredentialKind::Token("token".to_string()),
        })
        .await;

        assert!(matches!(
            result,
            Err(ProviderError::UnsupportedCapability(_))
        ));
    }

    #[tokio::test]
    async fn lists_artists_from_get_artists() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/getArtists.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""artists":{"index":[{"name":"A","artist":[{"id":"artist1","name":"Artist","albumCount":2,"coverArt":"artist-cover"}]}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let (artists, total) = provider
            .list_artists(Some("ignored"), None, 0, 0)
            .await
            .expect("artists");

        assert_eq!(total, 1);
        assert_eq!(artists[0].id, "artist1");
        assert_eq!(artists[0].album_count, Some(2));
        assert_eq!(artists[0].cover_art_id.as_deref(), Some("artist-cover"));
    }

    #[tokio::test]
    async fn get_album_maps_tracks_from_get_album() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/getAlbum.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "album1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""album":{"id":"album1","name":"Album","artist":"Artist","artistId":"artist1","songCount":1,"duration":319,"coverArt":"album-cover","song":[{"id":"song1","title":"Track","album":"Album","artist":"Artist","albumId":"album1","artistId":"artist1","duration":319,"bitRate":320,"coverArt":"song-cover","suffix":"flac","contentType":"audio/flac","replayGain":{"albumGain":-7.25,"albumPeak":0.91}}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let album = provider.get_album("album1").await.expect("album");

        assert_eq!(album.album.id, "album1");
        assert_eq!(album.album.duration_seconds, Some(319));
        assert_eq!(album.tracks[0].bitrate_kbps, Some(320));
        assert_eq!(album.tracks[0].album_loudness.values(), Some((-7.25, 0.91)));
    }

    #[tokio::test]
    async fn get_album_rejects_overflowing_optional_replay_gain_without_rejecting_album() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/getAlbum.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "album1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""album":{"id":"album1","name":"Album","songCount":1,"song":[{"id":"song1","title":"Track","albumId":"album1","suffix":"flac","contentType":"audio/flac","replayGain":{"albumGain":1e400,"albumPeak":1}}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let album = provider.get_album("album1").await.expect("album");

        assert_eq!(album.tracks.len(), 1);
        assert_eq!(
            album.tracks[0].album_loudness,
            AlbumLoudnessEvidence::Rejected
        );
    }

    #[tokio::test]
    async fn classic_subsonic_album_ignores_replay_gain_fields() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/getAlbum.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "album1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""album":{"id":"album1","name":"Album","songCount":1,"song":[{"id":"song1","title":"Track","albumId":"album1","suffix":"flac","contentType":"audio/flac","replayGain":{"albumGain":-7.25,"albumPeak":0.91}}]}"#,
            ))
            .create_async()
            .await;
        let client = SubsonicClient::new(server.url(), USERNAME, PASSWORD).expect("client");
        let provider = SubsonicProvider::from_client_for_tests(client, false);

        let album = provider.get_album("album1").await.expect("album");

        assert_eq!(
            album.tracks[0].album_loudness,
            AlbumLoudnessEvidence::Absent
        );
    }

    #[tokio::test]
    async fn get_song_maps_track_from_get_song() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/getSong.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "song1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""song":{"id":"song1","title":"Track","album":"Album","artist":"Artist","albumId":"album1","artistId":"artist1","duration":319,"bitRate":320,"track":1,"coverArt":"song-cover"}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let song = provider.get_song("song1").await.expect("song");

        assert_eq!(song.id, "song1");
        assert_eq!(song.title, "Track");
        assert_eq!(song.album_id.as_deref(), Some("album1"));
        assert_eq!(song.artist_name.as_deref(), Some("Artist"));
        assert_eq!(song.duration_seconds, 319);
        assert_eq!(song.bitrate_kbps, Some(320));
    }

    #[tokio::test]
    async fn navidrome_raw_playback_enables_verified_seek_candidate() {
        let mut server = Server::new_async().await;
        let _song = server
            .mock("GET", "/rest/getSong.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "song1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""song":{"id":"song1","title":"Track","duration":319,"suffix":"flac"}"#,
            ))
            .create_async()
            .await;
        let _ping = server
            .mock("GET", "/rest/ping.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1","type":"navidrome","serverVersion":"0.64.0","openSubsonic":true}}"#)
            .create_async()
            .await;
        let provider = SubsonicProvider::from_client_for_tests(
            SubsonicClient::new(server.url(), USERNAME, PASSWORD).expect("client"),
            true,
        );

        let playback = provider.resolve_playback("song1").await.expect("playback");

        assert_eq!(playback.representations.len(), 1);
        let representation = &playback.representations[0];
        assert_eq!(
            representation.seek_mechanism,
            Some(crate::providers::PlaybackSeekMechanism::NavidromeOriginalFlac)
        );
        assert!(representation.request.range_supported);
        assert_eq!(
            representation
                .request
                .url
                .query_pairs()
                .find(|(key, _)| key == "format")
                .map(|(_, value)| value.into_owned())
                .as_deref(),
            Some("raw")
        );
    }

    #[tokio::test]
    async fn navidrome_high_bitrate_playback_exposes_stable_scoped_fallback() {
        let mut server = Server::new_async().await;
        let _song = server
            .mock("GET", "/rest/getSong.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "song1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""song":{"id":"song1","title":"Track","duration":319,"suffix":"flac","bitRate":320}"#,
            ))
            .create_async()
            .await;
        let _ping = server
            .mock("GET", "/rest/ping.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1","type":"navidrome","serverVersion":"0.64.0","openSubsonic":true}}"#)
            .create_async()
            .await;
        let provider = SubsonicProvider::from_client_for_tests(
            SubsonicClient::new(server.url(), USERNAME, PASSWORD).expect("client"),
            true,
        );

        let playback = provider.resolve_playback("song1").await.expect("playback");

        assert_eq!(playback.representations.len(), 2);
        assert_eq!(
            playback.representations[0].id.0,
            "subsonic-original-flac-320kbps"
        );
        assert_eq!(playback.representations[1].id.0, "navidrome-mp3-192");
        assert_eq!(
            playback.representations[1]
                .request
                .url
                .query_pairs()
                .find(|(key, _)| key == "maxBitRate")
                .map(|(_, value)| value.into_owned())
                .as_deref(),
            Some("192")
        );
    }

    #[test]
    fn navidrome_seek_candidates_are_limited_to_verified_format_families() {
        use crate::providers::PlaybackSeekMechanism;

        assert_eq!(
            navidrome_seek_mechanism(Some("wav")),
            Some(PlaybackSeekMechanism::NavidromeOriginalPcmWav)
        );
        assert_eq!(
            navidrome_seek_mechanism(Some("m4a")),
            Some(PlaybackSeekMechanism::NavidromeOriginalM4a)
        );
        assert_eq!(
            navidrome_seek_mechanism(Some("ogg")),
            Some(PlaybackSeekMechanism::NavidromeOriginalOpus)
        );
        assert_eq!(
            navidrome_seek_mechanism(Some("mp3")),
            Some(PlaybackSeekMechanism::NavidromeOriginalMp3)
        );
        assert_eq!(
            navidrome_seek_mechanism(Some("flac")),
            Some(PlaybackSeekMechanism::NavidromeOriginalFlac)
        );
        assert_eq!(navidrome_seek_mechanism(Some("wma")), None);
        assert!(is_navidrome_server_type(Some("navidrome")));
        assert!(is_navidrome_server_type(Some("Navidrome")));
        assert!(!is_navidrome_server_type(Some("gonic")));
        assert!(!is_navidrome_server_type(None));
    }

    #[tokio::test]
    async fn get_artist_and_list_albums_use_id3_browse_endpoints() {
        let mut server = Server::new_async().await;
        let _artist = server
            .mock("GET", "/rest/getArtist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "artist1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""artist":{"id":"artist1","name":"Artist","albumCount":1,"coverArt":"artist-cover","album":[{"id":"album1","name":"Album","artist":"Artist","artistId":"artist1"}]}"#,
            ))
            .create_async()
            .await;
        let _albums = server
            .mock("GET", "/rest/getAlbumList2.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("type".into(), "alphabeticalByName".into()));
                matchers.push(Matcher::UrlEncoded("size".into(), "500".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""albumList2":{"album":[{"id":"album1","name":"Album","artist":"Artist","artistId":"artist1","songCount":4,"coverArt":"album-cover"}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let artist = provider.get_artist("artist1").await.expect("artist");
        let (albums, total) = provider
            .list_albums(Some("ignored"), None, 0, 0)
            .await
            .expect("albums");

        assert_eq!(artist.artist.cover_art_id.as_deref(), Some("artist-cover"));
        assert_eq!(artist.albums[0].id, "album1");
        assert_eq!(total, 1);
        assert_eq!(albums[0].song_count, Some(4));
        assert_eq!(albums[0].cover_art_id.as_deref(), Some("album-cover"));
    }

    #[tokio::test]
    async fn lists_and_gets_playlists() {
        let mut server = Server::new_async().await;
        let _playlists = server
            .mock("GET", "/rest/getPlaylists.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""playlists":{"playlist":[{"id":"playlist1","name":"Road","songCount":1,"duration":60,"coverArt":"playlist-cover"}]}"#,
            ))
            .create_async()
            .await;
        let _playlist = server
            .mock("GET", "/rest/getPlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "playlist1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""playlist":{"id":"playlist1","name":"Road","songCount":1,"duration":60,"entry":[{"id":"song1","title":"Track","duration":60}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let playlists = provider.list_playlists().await.expect("playlists");
        let playlist = provider.get_playlist("playlist1").await.expect("playlist");
        let bounded = provider
            .get_playlist_tracks_bounded("playlist1", 1)
            .await
            .expect("bounded playlist");

        assert_eq!(playlists[0].cover_art_id.as_deref(), Some("playlist-cover"));
        assert_eq!(playlist.tracks[0].id, "song1");
        assert_eq!(bounded.len(), 1);
    }

    #[tokio::test]
    async fn search3_maps_available_result_types() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/search3.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("query".into(), "road".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""searchResult3":{"artist":[{"id":"artist1","name":"Artist"}],"album":[{"id":"album1","name":"Album"}],"song":[{"id":"song1","title":"Track"}],"playlist":[{"id":"playlist1","name":"Road"}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let result = provider.search("road").await.expect("search");

        assert_eq!(result.artists.len(), 1);
        assert_eq!(result.albums.len(), 1);
        assert_eq!(result.songs.len(), 1);
        assert_eq!(result.playlists.len(), 1);
    }

    #[tokio::test]
    async fn radio_artist_autocomplete_uses_artist_offsets_without_fetching_albums_or_songs() {
        let mut server = Server::new_async().await;
        let search = server
            .mock("GET", "/rest/search3.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                for (key, value) in [
                    ("query", "Warrant"),
                    ("artistCount", "401"),
                    ("artistOffset", "400"),
                    ("albumCount", "0"),
                    ("songCount", "0"),
                ] {
                    matchers.push(Matcher::UrlEncoded(key.into(), value.into()));
                }
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""searchResult3":{"artist":[{"id":"late","name":"Warrant"}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;
        let page = crate::playback::selection::search_options_page(
            &provider,
            crate::playback::selection::SelectionKind::Artist,
            400,
            "Warrant",
        )
        .await
        .unwrap();
        assert_eq!(page.options[0].id, "late");
        assert_eq!(page.options[0].name, "Warrant");
        assert!(!page.has_more);
        search.assert_async().await;
    }

    #[tokio::test]
    async fn list_libraries_returns_synthetic_all_music() {
        let provider = SubsonicProvider::from_client_for_tests(
            SubsonicClient::new("http://localhost", USERNAME, PASSWORD).expect("client"),
            false,
        );

        let libraries = provider.list_libraries().await.expect("libraries");

        assert_eq!(libraries.len(), 2);
        assert_eq!(libraries[0].id, "all");
        assert_eq!(libraries[0].name, "All Music");
        assert_eq!(libraries[0].item_type, ItemType::Library);
        assert_eq!(libraries[0].cover_art_id, None);
        assert_eq!(libraries[1].id, "playlists");
        assert_eq!(libraries[1].name, "Playlists");
        assert_eq!(libraries[1].item_type, ItemType::Library);
        assert_eq!(libraries[1].cover_art_id, None);
    }

    #[tokio::test]
    async fn download_stream_and_cover_urls_are_signed_without_raw_password() {
        let provider = SubsonicProvider::from_client_for_tests(
            SubsonicClient::new("http://music.example", USERNAME, PASSWORD).expect("client"),
            false,
        );

        let download = provider
            .download_url("song1", None)
            .await
            .expect("download");
        let stream = provider
            .download_url(
                "song1",
                Some(&TranscodeProfile {max_sample_rate_hz: None, max_bit_depth: None, max_channels: None,
                    container: Some("mp3".to_string()),
                    audio_codec: Some("mp3".to_string()),
                    max_bitrate_kbps: Some(192),
                }),
            )
            .await
            .expect("stream");
        let cover = provider.cover_art_url("cover1").await.expect("cover");

        assert!(download.contains("/rest/download.view"));
        assert!(stream.contains("/rest/stream.view"));
        assert!(cover.contains("/rest/getCoverArt.view"));
        assert!(stream.contains("format=mp3"));
        assert!(stream.contains("maxBitRate=192"));
        assert!(
            !stream.contains("maxBitRate=192000"),
            "maxBitRate must be kbps, not bps"
        );
        assert!(!download.contains(PASSWORD));
        assert!(!stream.contains(PASSWORD));
        assert!(!cover.contains(PASSWORD));
    }

    #[test]
    fn sanitize_subsonic_message_avoids_mid_word_false_positives() {
        let message = "status=ok type=json artist=The Smiths already u=[REDACTED] ?t=token&s=salt";

        let sanitized = sanitize_subsonic_message(message);

        assert!(sanitized.contains("status=ok"));
        assert!(sanitized.contains("type=json"));
        assert!(sanitized.contains("artist=The Smiths"));
        assert!(sanitized.contains("u=[REDACTED]"));
        assert!(sanitized.contains("?t=[REDACTED]&s=[REDACTED]"));
        assert!(!sanitized.contains("token"));
        assert!(!sanitized.contains("salt"));
    }

    #[test]
    fn sanitize_subsonic_message_handles_malformed_relative_text() {
        let message =
            "failed relative/rest/download.view?u=arthur&p=raw-password&t=token&s=salt id=song1";

        let sanitized = sanitize_subsonic_message(message);

        assert!(sanitized.contains("relative/rest/download.view?u=[REDACTED]"));
        assert!(sanitized.contains("id=song1"));
        assert!(!sanitized.contains("arthur"));
        assert!(!sanitized.contains("raw-password"));
        assert!(!sanitized.contains("token"));
        assert!(!sanitized.contains("salt"));
    }

    #[tokio::test]
    async fn changes_since_sends_epoch_milliseconds_to_get_indexes() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/getIndexes.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded(
                    "ifModifiedSince".into(),
                    "1710000000000".into(),
                ));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""indexes":{"index":[{"name":"A","artist":[{"id":"artist1","name":"Artist"}]}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let changes = provider
            .changes_since(Some("1710000000000"))
            .await
            .expect("changes");

        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].item.id, "artist1");
        assert_eq!(changes[0].item.item_type, ItemType::Artist);
        assert_eq!(changes[0].change_type, ChangeType::Updated);
    }

    #[tokio::test]
    async fn changes_since_initial_full_dump_pages_search3_songs() {
        let mut server = Server::new_async().await;
        let first_page_songs = (0..500)
            .map(|idx| {
                format!(
                    r#"{{"id":"song{idx}","title":"Track {idx}","albumId":"album1","size":{size},"contentType":"audio/mpeg","suffix":"mp3"}}"#,
                    size = 1_000 + idx
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let second_page_songs = (500..503)
            .map(|idx| {
                format!(
                    r#"{{"id":"song{idx}","title":"Track {idx}","albumId":"album1","size":{size},"contentType":"audio/mpeg","suffix":"mp3"}}"#,
                    size = 1_000 + idx
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let _first = server
            .mock("GET", "/rest/search3.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("query".into(), "".into()));
                matchers.push(Matcher::UrlEncoded("songCount".into(), "500".into()));
                matchers.push(Matcher::UrlEncoded("songOffset".into(), "0".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(&format!(
                r#""searchResult3":{{"song":[{first_page_songs}]}}"#
            )))
            .expect(1)
            .create_async()
            .await;
        let _second = server
            .mock("GET", "/rest/search3.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("query".into(), "".into()));
                matchers.push(Matcher::UrlEncoded("songCount".into(), "500".into()));
                matchers.push(Matcher::UrlEncoded("songOffset".into(), "500".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(&format!(
                r#""searchResult3":{{"song":[{second_page_songs}]}}"#
            )))
            .expect(1)
            .create_async()
            .await;
        let _indexes = server
            .mock("GET", "/rest/getIndexes.view")
            .expect(0)
            .create_async()
            .await;
        let provider = provider(&server).await;

        let changes = provider.changes_since(None).await.expect("changes");

        assert_eq!(changes.len(), 503);
        assert_eq!(changes[0].item.item_type, ItemType::Song);
        assert_eq!(changes[0].change_type, ChangeType::Created);
        assert_eq!(
            changes[0].version.as_deref(),
            Some("subsonic:song0|album1|1000|audio/mpeg|mp3")
        );
    }

    #[tokio::test]
    async fn changes_since_initial_full_dump_errors_when_page_cap_is_hit() {
        let mut server = Server::new_async().await;
        for offset in [0, 500] {
            let songs = (offset..offset + 500)
                .map(|idx| format!(r#"{{"id":"song{idx}","title":"Track {idx}"}}"#))
                .collect::<Vec<_>>()
                .join(",");
            let _page = server
                .mock("GET", "/rest/search3.view")
                .match_query(Matcher::AllOf({
                    let mut matchers = auth_matchers();
                    matchers.push(Matcher::UrlEncoded("query".into(), "".into()));
                    matchers.push(Matcher::UrlEncoded("songCount".into(), "500".into()));
                    matchers.push(Matcher::UrlEncoded("songOffset".into(), offset.to_string()));
                    matchers
                }))
                .with_status(200)
                .with_header("content-type", "application/json")
                .with_body(&ok(&format!(r#""searchResult3":{{"song":[{songs}]}}"#)))
                .expect(1)
                .create_async()
                .await;
        }
        let provider = provider(&server).await;

        let result = provider.changes_since(None).await;

        assert!(matches!(
            result,
            Err(ProviderError::UnsupportedCapability(message))
                if message.contains("full-library dump exceeded")
        ));
    }

    #[tokio::test]
    async fn changes_since_zero_uses_search3_not_get_indexes() {
        let mut server = Server::new_async().await;
        let _search = server
            .mock("GET", "/rest/search3.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("query".into(), "".into()));
                matchers.push(Matcher::UrlEncoded("songCount".into(), "500".into()));
                matchers.push(Matcher::UrlEncoded("songOffset".into(), "0".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""searchResult3":{"song":[{"id":"song1","title":"Track","albumId":"album1"}]}"#,
            ))
            .expect(1)
            .create_async()
            .await;
        let _indexes = server
            .mock("GET", "/rest/getIndexes.view")
            .expect(0)
            .create_async()
            .await;
        let provider = provider(&server).await;

        let changes = provider.changes_since(Some("0")).await.expect("changes");

        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].item.id, "song1");
    }

    #[tokio::test]
    async fn changes_since_album_fallback_detects_created_deleted_and_metadata_updates() {
        let mut server = Server::new_async().await;
        let _indexes = server
            .mock("GET", "/rest/getIndexes.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded(
                    "ifModifiedSince".into(),
                    "1710000000000".into(),
                ));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""indexes":{"index":[]}"#))
            .expect(1)
            .create_async()
            .await;
        let _album = server
            .mock("GET", "/rest/getAlbum.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "album1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""album":{"id":"album1","name":"Album","song":[{"id":"song1","title":"Existing","albumId":"album1","size":1200,"contentType":"audio/mpeg","suffix":"mp3"},{"id":"song3","title":"New","albumId":"album1","size":3000,"contentType":"audio/flac","suffix":"flac"}]}"#,
            ))
            .expect(1)
            .create_async()
            .await;
        let provider = provider(&server).await;
        let context = ProviderChangeContext {
            synced_songs: vec![
                ProviderSyncedSong {
                    song_id: "song1".to_string(),
                    album_id: Some("album1".to_string()),
                    size: Some(1000),
                    content_type: Some("audio/mpeg".to_string()),
                    suffix: Some("mp3".to_string()),
                    version: Some("old-v1".to_string()),
                },
                ProviderSyncedSong {
                    song_id: "song2".to_string(),
                    album_id: Some("album1".to_string()),
                    size: Some(2000),
                    content_type: Some("audio/mpeg".to_string()),
                    suffix: Some("mp3".to_string()),
                    version: Some("old-v2".to_string()),
                },
            ],
            synced_album_ids: vec!["album1".to_string()],
        };

        let changes = provider
            .changes_since_with_context(Some("1710000000000"), &context)
            .await
            .expect("changes");

        assert_eq!(changes.len(), 3);
        assert!(
            changes.iter().any(
                |change| change.item.id == "song1" && change.change_type == ChangeType::Updated
            )
        );
        assert!(
            changes.iter().any(
                |change| change.item.id == "song2" && change.change_type == ChangeType::Deleted
            )
        );
        assert!(
            changes.iter().any(
                |change| change.item.id == "song3" && change.change_type == ChangeType::Created
            )
        );
    }

    #[tokio::test]
    async fn changes_since_album_fallback_does_not_create_unselected_album_tracks() {
        let mut server = Server::new_async().await;
        let _indexes = server
            .mock("GET", "/rest/getIndexes.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded(
                    "ifModifiedSince".into(),
                    "1710000000000".into(),
                ));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""indexes":{"index":[]}"#))
            .expect(1)
            .create_async()
            .await;
        let _album = server
            .mock("GET", "/rest/getAlbum.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "album1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""album":{"id":"album1","name":"Album","song":[{"id":"song1","title":"Track 1","albumId":"album1","size":1000,"contentType":"audio/mpeg","suffix":"mp3"},{"id":"song2","title":"Track 2","albumId":"album1","size":2000,"contentType":"audio/mpeg","suffix":"mp3"}]}"#,
            ))
            .expect(1)
            .create_async()
            .await;
        let provider = provider(&server).await;
        let context = ProviderChangeContext {
            synced_songs: vec![ProviderSyncedSong {
                song_id: "song1".to_string(),
                album_id: Some("album1".to_string()),
                size: Some(1000),
                content_type: Some("audio/mpeg".to_string()),
                suffix: Some("mp3".to_string()),
                version: Some("old-v1".to_string()),
            }],
            synced_album_ids: vec![],
        };

        let changes = provider
            .changes_since_with_context(Some("1710000000000"), &context)
            .await
            .expect("changes");

        assert!(
            changes.is_empty(),
            "single-track sync must not create sibling album tracks"
        );
    }

    #[tokio::test]
    async fn changes_since_album_fallback_propagates_album_fetch_errors() {
        let mut server = Server::new_async().await;
        let _indexes = server
            .mock("GET", "/rest/getIndexes.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded(
                    "ifModifiedSince".into(),
                    "1710000000000".into(),
                ));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""indexes":{"index":[]}"#))
            .expect(1)
            .create_async()
            .await;
        let _album = server
            .mock("GET", "/rest/getAlbum.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "album1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":70,"message":"Album missing"}}}"#,
            )
            .expect(1)
            .create_async()
            .await;
        let provider = provider(&server).await;
        let context = ProviderChangeContext {
            synced_songs: vec![ProviderSyncedSong {
                song_id: "song1".to_string(),
                album_id: Some("album1".to_string()),
                size: Some(1000),
                content_type: Some("audio/mpeg".to_string()),
                suffix: Some("mp3".to_string()),
                version: Some("old-v1".to_string()),
            }],
            synced_album_ids: vec![],
        };

        let result = provider
            .changes_since_with_context(Some("1710000000000"), &context)
            .await;

        assert!(matches!(result, Err(ProviderError::NotFound { .. })));
    }

    #[test]
    fn album_song_changes_ignores_missing_legacy_metadata_when_actual_has_metadata() {
        let expected = ProviderSyncedSong {
            song_id: "song1".to_string(),
            album_id: Some("album1".to_string()),
            size: None,
            content_type: None,
            suffix: None,
            version: Some("old-v1".to_string()),
        };
        let actual = SongDto {
            id: "song1".to_string(),
            title: "Track".to_string(),
            music_brainz_id: None,
            media_type: None,
            media_kind: None,
            album: None,
            artist: None,
            display_album_artist: None,
            album_artists: None,
            album_id: Some("album1".to_string()),
            artist_id: None,
            duration: None,
            bit_rate: None,
            sampling_rate: None, bit_depth: None, channel_count: None,
            track: None,
            disc_number: None,
            cover_art: None,
            size: Some(1000),
            content_type: Some("audio/mpeg".to_string()),
            suffix: Some("mp3".to_string()),
            play_count: None,
            starred: None,
            played: None,
            created: None,
            artists: None,
            replay_gain: None,
        };

        let changes = album_song_changes(&[&expected], &[actual], true);

        assert!(changes.is_empty());
    }

    #[test]
    fn change_metadata_from_version_filters_empty_fields() {
        let metadata = SubsonicProvider::change_metadata_from_version(Some(
            "subsonic:song1|album1|3000|audio/flac|flac",
        ))
        .expect("metadata");

        assert_eq!(metadata.album_id.as_deref(), Some("album1"));
        assert_eq!(metadata.size, Some(3000));
        assert_eq!(metadata.content_type.as_deref(), Some("audio/flac"));
        assert_eq!(metadata.suffix.as_deref(), Some("flac"));

        let sparse = SubsonicProvider::change_metadata_from_version(Some("subsonic:song1||||"))
            .expect("sparse metadata");
        assert_eq!(sparse.album_id, None);
        assert_eq!(sparse.size, None);
        assert_eq!(sparse.content_type, None);
        assert_eq!(sparse.suffix, None);
    }

    #[tokio::test]
    async fn malformed_changes_token_returns_focused_error() {
        let provider = SubsonicProvider::from_client_for_tests(
            SubsonicClient::new("http://localhost", USERNAME, PASSWORD).expect("client"),
            false,
        );

        let result = provider.changes_since(Some("not-a-number")).await;

        assert!(matches!(
            result,
            Err(ProviderError::UnsupportedCapability(_))
        ));
    }

    #[tokio::test]
    async fn maps_subsonic_api_and_json_errors() {
        let mut server = Server::new_async().await;
        let _auth = server
            .mock("GET", "/rest/getArtists.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong password=raw-password"}}}"#,
            )
            .create_async()
            .await;
        let auth_provider = provider(&server).await;

        let auth = auth_provider.list_artists(None, None, 0, 0).await;

        assert!(
            matches!(auth, Err(ProviderError::Auth(ref message)) if !message.contains(PASSWORD)),
            "Subsonic code 40 should map to sanitized auth error, got: {:?}",
            auth
        );

        let mut server = Server::new_async().await;
        let _json = server
            .mock("GET", "/rest/getArtists.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body("{not json")
            .create_async()
            .await;
        let json_provider = provider(&server).await;

        let malformed = json_provider.list_artists(None, None, 0, 0).await;

        assert!(matches!(malformed, Err(ProviderError::Deserialization(_))));
    }

    #[tokio::test]
    async fn malformed_api_error_fields_still_map_to_sanitized_generic_failure() {
        let mut server = Server::new_async().await;
        let _failure = server
            .mock("GET", "/rest/getArtists.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":"invalid","message":{"password":"raw-password"}}}}"#,
            )
            .create_async()
            .await;
        let provider = provider(&server).await;

        let result = provider.list_artists(None, None, 0, 0).await;

        assert!(matches!(
            result,
            Err(ProviderError::Http { status: None, ref message })
                if message == "Subsonic API request failed"
        ));
    }

    #[tokio::test]
    async fn scrobble_played_calls_submission_true() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/scrobble.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "song1".into()));
                matchers.push(Matcher::UrlEncoded("submission".into(), "true".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#)
            .create_async()
            .await;
        let provider = provider(&server).await;

        provider
            .scrobble(ScrobbleRequest {
                song_id: "song1".to_string(),
                submission: ScrobbleSubmission::Played,
                position_seconds: None,
                played_at_unix_seconds: None,
            })
            .await
            .expect("scrobble");
    }

    #[tokio::test]
    async fn scrobble_tells_when_the_song_was_played() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/scrobble.view")
            .match_query(Matcher::UrlEncoded("time".into(), "1798588800000".into()))
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#)
            .create_async()
            .await;
        let provider = provider(&server).await;
        provider
            .scrobble(ScrobbleRequest {
                song_id: "song1".to_string(),
                submission: ScrobbleSubmission::Played,
                position_seconds: None,
                played_at_unix_seconds: Some(1_798_588_800),
            })
            .await
            .expect("scrobble");
    }

    #[tokio::test]
    async fn scrobble_playing_returns_unsupported_capability() {
        let provider = SubsonicProvider::from_client_for_tests(
            SubsonicClient::new("http://localhost", USERNAME, PASSWORD).expect("client"),
            false,
        );

        let result = provider
            .scrobble(ScrobbleRequest {
                song_id: "song1".to_string(),
                submission: ScrobbleSubmission::Playing,
                position_seconds: None,
                played_at_unix_seconds: None,
            })
            .await;

        assert!(matches!(
            result,
            Err(ProviderError::UnsupportedCapability(_))
        ));
    }

    #[tokio::test]
    async fn live_status_uses_advertised_navidrome_report_with_counting_disabled() {
        let mut server = Server::new_async().await;
        let _ping = server.mock("GET", "/rest/ping.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1","type":"navidrome","serverVersion":"0.64.2 (fixture)","openSubsonic":true}}"#)
            .create_async().await;
        let _extensions = server.mock("GET", "/rest/getOpenSubsonicExtensions.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1","openSubsonicExtensions":[{"name":"playbackReport","versions":[1]}]}}"#)
            .create_async().await;
        let _report = server
            .mock("GET", "/rest/reportPlayback.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                for (key, value) in [
                    ("mediaId", "song1"),
                    ("mediaType", "song"),
                    ("positionMs", "1234"),
                    ("state", "paused"),
                    ("ignoreScrobble", "true"),
                ] {
                    matchers.push(Matcher::UrlEncoded(key.into(), value.into()));
                }
                matchers
            }))
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#)
            .create_async()
            .await;
        let provider = provider(&server).await;
        provider
            .report_live_status(crate::providers::LiveStatusRequest {
                song_id: "song1".into(),
                position_ms: 1234,
                state: crate::providers::LivePlaybackState::Paused,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn live_completed_submits_once_only_for_verified_navidrome_version() {
        let mut server = Server::new_async().await;
        let _ping = server.mock("GET", "/rest/ping.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1","type":"navidrome","serverVersion":"0.64.2 (fixture)","openSubsonic":true}}"#)
            .create_async().await;
        let _report = server
            .mock("GET", "/rest/scrobble.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "song1".into()));
                matchers.push(Matcher::UrlEncoded("submission".into(), "true".into()));
                matchers
            }))
            .expect(1)
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#)
            .create_async()
            .await;
        let provider = provider(&server).await;
        provider.verify_live_completion().await.unwrap();
        provider.report_live_completed("song1").await.unwrap();
    }

    #[tokio::test]
    async fn live_completion_rejects_other_navidrome_version_before_scrobble() {
        let mut server = Server::new_async().await;
        let _ping = server.mock("GET", "/rest/ping.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1","type":"navidrome","serverVersion":"0.64.3","openSubsonic":true}}"#)
            .create_async().await;
        let result = provider(&server).await.verify_live_completion().await;
        assert!(matches!(
            result,
            Err(ProviderError::UnsupportedCapability(_))
        ));
    }

    #[tokio::test]
    async fn live_status_rejects_missing_playback_report_extension() {
        let mut server = Server::new_async().await;
        let _ping = server.mock("GET", "/rest/ping.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1","type":"navidrome","serverVersion":"0.64.2","openSubsonic":true}}"#)
            .create_async().await;
        let _extensions = server.mock("GET", "/rest/getOpenSubsonicExtensions.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1","openSubsonicExtensions":[]}}"#)
            .create_async().await;
        let result = provider(&server)
            .await
            .report_live_status(crate::providers::LiveStatusRequest {
                song_id: "song1".into(),
                position_ms: 0,
                state: crate::providers::LivePlaybackState::Playing,
            })
            .await;
        assert!(matches!(
            result,
            Err(ProviderError::UnsupportedCapability(_))
        ));
    }

    #[tokio::test]
    async fn changes_since_empty_token_uses_initial_search3_dump() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/search3.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("query".into(), "".into()));
                matchers.push(Matcher::UrlEncoded("songCount".into(), "500".into()));
                matchers.push(Matcher::UrlEncoded("songOffset".into(), "0".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""searchResult3":{"song":[]}"#))
            .expect(1)
            .create_async()
            .await;
        let provider = provider(&server).await;

        let changes_empty = provider
            .changes_since(Some(""))
            .await
            .expect("changes(empty)");

        assert!(changes_empty.is_empty());
    }

    #[tokio::test]
    async fn maps_http_error_status_codes_to_provider_errors() {
        let mut server = Server::new_async().await;
        let _auth_mock = server
            .mock("GET", "/rest/getArtists.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(401)
            .create_async()
            .await;
        let provider = provider(&server).await;

        let auth_result = provider.list_artists(None, None, 0, 0).await;

        assert!(
            matches!(auth_result, Err(ProviderError::Auth(_))),
            "HTTP 401 should map to Auth error, got: {auth_result:?}"
        );

        let mut server2 = Server::new_async().await;
        let _not_found_mock = server2
            .mock("GET", "/rest/getAlbum.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "missing".into()));
                matchers
            }))
            .with_status(404)
            .create_async()
            .await;
        let client2 = SubsonicClient::new(server2.url(), USERNAME, PASSWORD).expect("client");
        let provider2 = SubsonicProvider::from_client_for_tests(client2, true);

        let not_found_result = provider2.get_album("missing").await;

        assert!(
            matches!(not_found_result, Err(ProviderError::NotFound { .. })),
            "HTTP 404 should map to NotFound error, got: {not_found_result:?}"
        );
    }

    #[tokio::test]
    async fn debug_and_errors_redact_password() {
        let client = SubsonicClient::new("http://localhost", USERNAME, PASSWORD).expect("client");
        let debug = format!("{client:?}");
        let credential_debug = format!(
            "{:?}",
            ProviderCredentials {
                server_url: "http://localhost".to_string(),
                credential: CredentialKind::Token("secret-token".to_string()),
            }
        );
        let sanitized = sanitize_subsonic_message(
            "failed u=alexis p=raw-password t=token-value s=salt-value password=raw-password",
        );

        assert!(!debug.contains(PASSWORD));
        assert!(!credential_debug.contains("secret-token"));
        assert!(!sanitized.contains(PASSWORD));
        assert!(!sanitized.contains("alexis"));
        assert!(!sanitized.contains("token-value"));
        assert!(!sanitized.contains("salt-value"));
        assert!(debug.contains("[redacted]"));
    }

    #[tokio::test]
    async fn provider_list_genres_calls_get_genres_endpoint() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/getGenres.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""genres":{"genre":[{"value":"Rock","songCount":42,"albumCount":5}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let (genres, total) = provider.list_genres(None, 0, 50).await.expect("genres");

        assert_eq!(total, 1);
        assert_eq!(genres.len(), 1);
        assert_eq!(genres[0].id, "Rock");
        assert_eq!(genres[0].name, "Rock");
        assert_eq!(genres[0].song_count, Some(42));
    }

    #[tokio::test]
    async fn provider_get_genre_tracks_calls_songs_by_genre() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/getSongsByGenre.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("genre".into(), "Rock".into()));
                // Production fetches up to the 10k cap, then paginates in-process
                // (see get_genre_tracks impl). Tracked as a deferred follow-up
                // from the 9.8 review.
                matchers.push(Matcher::UrlEncoded("count".into(), "10000".into()));
                matchers.push(Matcher::UrlEncoded("offset".into(), "0".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""songsByGenre":{"song":[{"id":"song1","title":"Rock Track","duration":180}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let (tracks, total) = provider
            .get_genre_tracks("Rock", 0, 20)
            .await
            .expect("tracks");

        assert_eq!(total, 1);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "song1");
        assert_eq!(tracks[0].title, "Rock Track");
    }

    #[tokio::test]
    async fn playback_genre_fetch_uses_server_side_page_bounds() {
        let mut server = Server::new_async().await;
        let mock = server
            .mock("GET", "/rest/getSongsByGenre.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("genre".into(), "Rock".into()));
                matchers.push(Matcher::UrlEncoded("count".into(), "100".into()));
                matchers.push(Matcher::UrlEncoded("offset".into(), "100".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""songsByGenre":{"song":[{"id":"song2","title":"More Rock","duration":180}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;
        let tracks = provider
            .get_genre_tracks_bounded("Rock", 100, 100)
            .await
            .unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "song2");
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn provider_list_favorites_calls_starred2_and_marks_is_favorite() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/getStarred2.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""starred2":{"song":[{"id":"fav1","title":"Starred Song","duration":200}]}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let (tracks, total) = provider.list_favorites(None, 0, 50).await.expect("tracks");

        assert_eq!(total, 1);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, "fav1");
        assert_eq!(
            tracks[0].is_favorite,
            Some(true),
            "list_favorites must set is_favorite=true on all returned songs"
        );
    }

    #[tokio::test]
    async fn provider_list_favorites_applies_client_side_pagination() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/getStarred2.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""starred2":{"song":[
                    {"id":"fav1","title":"Song A","duration":200},
                    {"id":"fav2","title":"Song B","duration":210},
                    {"id":"fav3","title":"Song C","duration":220}
                ]}"#))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let (tracks, total) = provider.list_favorites(None, 1, 1).await.expect("tracks");

        assert_eq!(
            total, 3,
            "total must reflect full collection before slicing"
        );
        assert_eq!(tracks.len(), 1, "page must respect limit");
        assert_eq!(tracks[0].id, "fav2", "page must respect offset");
    }

    #[tokio::test]
    async fn provider_list_favorite_items_maps_starred2_artists_albums_and_songs() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/getStarred2.view")
            .match_query(Matcher::AllOf(auth_matchers()))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""starred2":{
                    "artist":[{"id":"artist1","name":"Favorite Artist","albumCount":2}],
                    "album":[{"id":"album1","name":"Favorite Album","artist":"Favorite Artist","artistId":"artist1","songCount":10}],
                    "song":[{"id":"song1","title":"Favorite Track","artist":"Favorite Artist","artistId":"artist1","album":"Favorite Album","albumId":"album1","duration":200}]
                }"#))
            .create_async()
            .await;
        let provider = provider(&server).await;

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
    async fn classic_subsonic_history_methods_return_unsupported_capability() {
        let provider = SubsonicProvider::from_client_for_tests(
            SubsonicClient::new("http://localhost", USERNAME, PASSWORD).expect("client"),
            false,
        );

        let recently_added = provider.list_recently_added(None, 0, 50).await;
        let frequently_played = provider.list_frequently_played(None, 0, 50).await;
        let recently_played = provider.list_recently_played(None, 0, 50).await;

        assert!(
            matches!(recently_added, Err(ProviderError::UnsupportedCapability(_))),
            "list_recently_added must be unsupported on classic Subsonic, got: {recently_added:?}"
        );
        assert!(matches!(
            frequently_played,
            Err(ProviderError::UnsupportedCapability(_))
        ));
        assert!(matches!(
            recently_played,
            Err(ProviderError::UnsupportedCapability(_))
        ));
    }

    #[tokio::test]
    async fn open_subsonic_recently_added_uses_newest_album_list() {
        let mut server = Server::new_async().await;
        let _albums = server
            .mock("GET", "/rest/getAlbumList2.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("type".into(), "newest".into()));
                matchers.push(Matcher::UrlEncoded("size".into(), "500".into()));
                matchers.push(Matcher::UrlEncoded("offset".into(), "0".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""albumList2":{"album":[
                {"id":"new","name":"Newest","artist":"Artist B","artistId":"artist-b","songCount":8,"duration":2400,"coverArt":"cover-new"},
                {"id":"old","name":"Older","artist":"Artist A","artistId":"artist-a","songCount":4,"duration":1200,"coverArt":"cover-old"}
            ]}"#))
            .expect(1)
            .create_async()
            .await;
        let provider = provider(&server).await;

        let (albums, total) = provider
            .list_recently_added(None, 0, 50)
            .await
            .expect("recently added");

        assert_eq!(total, 2);
        assert_eq!(albums[0].id, "new");
        assert_eq!(albums[0].artist_id.as_deref(), Some("artist-b"));
        assert_eq!(albums[0].duration_seconds, Some(2400));
        assert_eq!(albums[0].cover_art_id.as_deref(), Some("cover-new"));
    }

    #[tokio::test]
    async fn open_subsonic_recently_added_pages_after_calculating_total() {
        let mut server = Server::new_async().await;
        let _albums = server
            .mock("GET", "/rest/getAlbumList2.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("type".into(), "newest".into()));
                matchers.push(Matcher::UrlEncoded("size".into(), "500".into()));
                matchers.push(Matcher::UrlEncoded("offset".into(), "0".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""albumList2":{"album":[
                {"id":"first","name":"First"},
                {"id":"second","name":"Second"},
                {"id":"third","name":"Third"}
            ]}"#))
            .expect(1)
            .create_async()
            .await;
        let provider = provider(&server).await;

        let (albums, total) = provider
            .list_recently_added(None, 1, 1)
            .await
            .expect("paged recently added");

        assert_eq!(total, 3);
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].id, "second");
    }

    #[tokio::test]
    async fn open_subsonic_frequently_played_sorts_tracks_by_play_count_descending() {
        let mut server = Server::new_async().await;
        let _albums = server
            .mock("GET", "/rest/getAlbumList2.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("type".into(), "frequent".into()));
                matchers.push(Matcher::UrlEncoded("size".into(), "500".into()));
                matchers.push(Matcher::UrlEncoded("offset".into(), "0".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""albumList2":{"album":[{"id":"album1","name":"Album"}]}"#,
            ))
            .expect(1)
            .create_async()
            .await;
        let _album = server
            .mock("GET", "/rest/getAlbum.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "album1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""album":{"id":"album1","name":"Album","song":[
                {"id":"low","title":"Low","album":"Album","albumId":"album1","artist":"Artist","artistId":"artist1","duration":180,"bitRate":192,"coverArt":"cover-low","playCount":2,"played":"2026-05-20T12:00:00Z","created":"2026-05-01T00:00:00Z"},
                {"id":"high","title":"High","album":"Album","albumId":"album1","artist":"Artist","artistId":"artist1","duration":200,"bitRate":320,"coverArt":"cover-high","playCount":9,"played":"2026-05-21T12:00:00Z","created":"2026-05-02T00:00:00Z"},
                {"id":"none","title":"None","album":"Album","albumId":"album1","duration":210}
            ]}"#))
            .expect(1)
            .create_async()
            .await;
        let provider = provider(&server).await;

        let (tracks, total) = provider
            .list_frequently_played(None, 0, 10)
            .await
            .expect("frequently played");

        assert_eq!(total, 2);
        assert_eq!(
            tracks
                .iter()
                .map(|song| song.id.as_str())
                .collect::<Vec<_>>(),
            vec!["high", "low"]
        );
        assert_eq!(tracks[0].play_count, Some(9));
        assert_eq!(
            tracks[0].last_played_at.as_deref(),
            Some("2026-05-21T12:00:00Z")
        );
        assert_eq!(
            tracks[0].date_added.as_deref(),
            Some("2026-05-02T00:00:00Z")
        );
        assert_eq!(tracks[0].bitrate_kbps, Some(320));
        assert_eq!(tracks[0].cover_art_id.as_deref(), Some("cover-high"));
    }

    #[tokio::test]
    async fn open_subsonic_recently_played_sorts_tracks_by_last_played_descending() {
        let mut server = Server::new_async().await;
        let _albums = server
            .mock("GET", "/rest/getAlbumList2.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("type".into(), "recent".into()));
                matchers.push(Matcher::UrlEncoded("size".into(), "500".into()));
                matchers.push(Matcher::UrlEncoded("offset".into(), "0".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""albumList2":{"album":[{"id":"album1","name":"Album"}]}"#,
            ))
            .expect(1)
            .create_async()
            .await;
        let _album = server
            .mock("GET", "/rest/getAlbum.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "album1".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""album":{"id":"album1","name":"Album","song":[
                {"id":"older","title":"Older","duration":180,"playCount":4,"played":"2026-05-20T12:00:00Z"},
                {"id":"newer","title":"Newer","duration":200,"playCount":1,"played":"2026-05-22T12:00:00Z"},
                {"id":"never","title":"Never","duration":210}
            ]}"#))
            .expect(1)
            .create_async()
            .await;
        let provider = provider(&server).await;

        let (tracks, total) = provider
            .list_recently_played(None, 0, 10)
            .await
            .expect("recently played");

        assert_eq!(total, 2);
        assert_eq!(
            tracks
                .iter()
                .map(|song| song.id.as_str())
                .collect::<Vec<_>>(),
            vec!["newer", "older"]
        );
        assert_eq!(
            tracks[0].last_played_at.as_deref(),
            Some("2026-05-22T12:00:00Z")
        );
        assert_eq!(tracks[0].play_count, Some(1));
    }

    #[tokio::test]
    async fn list_albums_letter_filter_matches_alpha_and_hash_quick_nav() {
        let mut server = Server::new_async().await;
        let _albums = server
            .mock("GET", "/rest/getAlbumList2.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded(
                    "type".into(),
                    "alphabeticalByName".into(),
                ));
                matchers.push(Matcher::UrlEncoded("size".into(), "500".into()));
                matchers.push(Matcher::UrlEncoded("offset".into(), "0".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""albumList2":{"album":[
                {"id":"alpha","name":"Alpha"},
                {"id":"accent","name":"a softer dawn"},
                {"id":"number","name":"1999"},
                {"id":"symbol","name":"_Collected"}
            ]}"#))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let (a_albums, a_total) = provider
            .list_albums(None, Some("A"), 0, 50)
            .await
            .expect("A albums");
        let (hash_albums, hash_total) = provider
            .list_albums(None, Some("#"), 0, 50)
            .await
            .expect("# albums");

        assert_eq!(a_total, 2);
        assert_eq!(
            a_albums
                .iter()
                .map(|album| album.id.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "accent"]
        );
        assert_eq!(hash_total, 2);
        assert_eq!(
            hash_albums
                .iter()
                .map(|album| album.id.as_str())
                .collect::<Vec<_>>(),
            vec!["number", "symbol"]
        );
    }

    #[tokio::test]
    async fn provider_creates_playlist_returns_server_id() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/createPlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("name".into(), "Road Trip".into()));
                // Matcher::UrlEncoded uses HashMap and drops duplicate keys; use Regex for
                // repeated params so both values are verified in the raw query string.
                matchers.push(Matcher::Regex(r"[?&]songId=song1(&|$)".into()));
                matchers.push(Matcher::Regex(r"[?&]songId=song2(&|$)".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""playlist":{"id":"playlist99","name":"Road Trip","songCount":2,"duration":0}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        let id = provider
            .create_playlist("Road Trip", &["song1".to_string(), "song2".to_string()])
            .await
            .expect("create_playlist");

        assert_eq!(id, "playlist99");
    }

    #[tokio::test]
    async fn provider_add_to_playlist_posts_song_id_to_add() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/updatePlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded(
                    "playlistId".into(),
                    "playlist99".into(),
                ));
                matchers.push(Matcher::Regex(r"[?&]songIdToAdd=song1(&|$)".into()));
                matchers.push(Matcher::Regex(r"[?&]songIdToAdd=song2(&|$)".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#)
            .create_async()
            .await;
        let provider = provider(&server).await;

        provider
            .add_to_playlist("playlist99", &["song1".to_string(), "song2".to_string()])
            .await
            .expect("add_to_playlist");
    }

    #[tokio::test]
    async fn provider_remove_from_playlist_resolves_indices_then_updates() {
        let mut server = Server::new_async().await;
        let _get = server
            .mock("GET", "/rest/getPlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "playlist99".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""playlist":{"id":"playlist99","name":"Road Trip","songCount":3,"duration":0,"entry":[
                {"id":"song1","title":"Track 1"},
                {"id":"song2","title":"Track 2"},
                {"id":"song3","title":"Track 3"}
            ]}"#))
            .create_async()
            .await;
        let _update = server
            .mock("GET", "/rest/updatePlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded(
                    "playlistId".into(),
                    "playlist99".into(),
                ));
                matchers.push(Matcher::Regex(r"[?&]songIndexToRemove=0(&|$)".into()));
                matchers.push(Matcher::Regex(r"[?&]songIndexToRemove=2(&|$)".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#)
            .create_async()
            .await;
        let provider = provider(&server).await;

        provider
            .remove_from_playlist("playlist99", &["song1".to_string(), "song3".to_string()])
            .await
            .expect("remove_from_playlist");
    }

    #[tokio::test]
    async fn provider_remove_from_playlist_skips_update_when_no_entries_match() {
        let mut server = Server::new_async().await;
        let _get = server
            .mock("GET", "/rest/getPlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "playlist99".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""playlist":{"id":"playlist99","name":"Road Trip","songCount":1,"duration":0,"entry":[
                {"id":"song3","title":"Track 3"}
            ]}"#))
            .create_async()
            .await;
        // No updatePlaylist mock — if it is called, mockito will fail the test (unexpected request).
        let provider = provider(&server).await;

        provider
            .remove_from_playlist("playlist99", &["song1".to_string()])
            .await
            .expect("remove_from_playlist when no match should succeed");
    }

    #[tokio::test]
    async fn provider_delete_playlist_calls_delete_playlist_endpoint() {
        let mut server = Server::new_async().await;
        let _mock = server
            .mock("GET", "/rest/deletePlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "playlist99".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#)
            .create_async()
            .await;
        let provider = provider(&server).await;

        provider
            .delete_playlist("playlist99")
            .await
            .expect("delete_playlist");
    }

    #[tokio::test]
    async fn provider_remove_from_playlist_removes_one_instance_per_requested_id() {
        // Playlist contains song1 twice; requesting a single removal of song1 must
        // remove exactly one entry (the first occurrence, index 0) — count semantics,
        // matching the Jellyfin adapter — not every matching entry. (Code review 11.3)
        let mut server = Server::new_async().await;
        let _get = server
            .mock("GET", "/rest/getPlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "playlist99".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""playlist":{"id":"playlist99","name":"Road Trip","songCount":3,"duration":0,"entry":[
                {"id":"song1","title":"Track 1"},
                {"id":"song2","title":"Track 2"},
                {"id":"song1","title":"Track 1 again"}
            ]}"#))
            .create_async()
            .await;
        let _update = server
            .mock("GET", "/rest/updatePlaylist.view")
            // Exactly one songIndexToRemove (index 0) and never index 2 — proves only one
            // of the two song1 entries is removed.
            .match_query(Matcher::AllOf(vec![Matcher::Regex(
                r"[?&]songIndexToRemove=0(&|$)".into(),
            )]))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#)
            .create_async()
            .await;
        let provider = provider(&server).await;

        provider
            .remove_from_playlist("playlist99", &["song1".to_string()])
            .await
            .expect("remove_from_playlist removes one instance");
    }

    #[tokio::test]
    async fn provider_remove_from_playlist_sends_indices_descending() {
        // Removing adjacent entries song1 (index 0) and song2 (index 1) must emit
        // songIndexToRemove in descending order (1 before 0) so a server applying
        // removals sequentially does not shift positions onto the wrong track. (Code review 11.3)
        let mut server = Server::new_async().await;
        let _get = server
            .mock("GET", "/rest/getPlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "playlist99".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""playlist":{"id":"playlist99","name":"Road Trip","songCount":3,"duration":0,"entry":[
                {"id":"song1","title":"Track 1"},
                {"id":"song2","title":"Track 2"},
                {"id":"song3","title":"Track 3"}
            ]}"#))
            .create_async()
            .await;
        let _update = server
            .mock("GET", "/rest/updatePlaylist.view")
            // Indices must appear contiguously as 1 then 0 (descending).
            .match_query(Matcher::Regex(
                r"songIndexToRemove=1&songIndexToRemove=0".into(),
            ))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#)
            .create_async()
            .await;
        let provider = provider(&server).await;

        provider
            .remove_from_playlist("playlist99", &["song1".to_string(), "song2".to_string()])
            .await
            .expect("remove_from_playlist sends descending indices");
    }

    #[tokio::test]
    async fn provider_reorder_playlist_calls_create_playlist_with_ordered_song_ids() {
        let mut server = Server::new_async().await;
        // Reorder validates the requested set against the current playlist first.
        let _get = server
            .mock("GET", "/rest/getPlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "playlist99".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""playlist":{"id":"playlist99","name":"Road Trip","songCount":2,"duration":0,"entry":[
                {"id":"song1","title":"Track 1"},
                {"id":"song2","title":"Track 2"}
            ]}"#))
            .create_async()
            .await;
        let _mock = server
            .mock("GET", "/rest/createPlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded(
                    "playlistId".into(),
                    "playlist99".into(),
                ));
                matchers.push(Matcher::Regex(r"[?&]songId=song2(&|$)".into()));
                matchers.push(Matcher::Regex(r"[?&]songId=song1(&|$)".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(
                r#""playlist":{"id":"playlist99","name":"Road Trip","songCount":2,"duration":0}"#,
            ))
            .create_async()
            .await;
        let provider = provider(&server).await;

        provider
            .reorder_playlist("playlist99", &["song2".to_string(), "song1".to_string()])
            .await
            .expect("reorder_playlist");
    }

    #[tokio::test]
    async fn provider_reorder_playlist_rejects_mismatched_track_set_without_replacing() {
        let mut server = Server::new_async().await;
        let _get = server
            .mock("GET", "/rest/getPlaylist.view")
            .match_query(Matcher::AllOf({
                let mut matchers = auth_matchers();
                matchers.push(Matcher::UrlEncoded("id".into(), "playlist99".into()));
                matchers
            }))
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(&ok(r#""playlist":{"id":"playlist99","name":"Road Trip","songCount":2,"duration":0,"entry":[
                {"id":"song1","title":"Track 1"},
                {"id":"song2","title":"Track 2"}
            ]}"#))
            .create_async()
            .await;
        // No createPlaylist mock: a destructive replace must NOT be issued for a mismatched set.
        let _no_create = server
            .mock("GET", "/rest/createPlaylist.view")
            .expect(0)
            .create_async()
            .await;
        let provider = provider(&server).await;

        // Requested set drops song2 — a subset request must be rejected, not silently applied.
        let err = provider
            .reorder_playlist("playlist99", &["song1".to_string()])
            .await
            .expect_err("mismatched track set must be rejected");
        assert!(
            matches!(err, ProviderError::UnsupportedCapability(_)),
            "got {err:?}"
        );
        _no_create.assert_async().await;
    }
}
