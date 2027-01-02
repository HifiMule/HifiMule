# HifiMule Daemon — Architecture

**Part:** `hifimule-daemon` | **Last Updated:** 2026-11-05 | **Scan depth:** Deep | **Workspace version:** 0.21.0

## Process model

`src/main.rs` owns the interactive daemon process, tray event loop, startup and Quit coordination, device observers, and auto-sync. A background OS thread runs the Tokio runtime (max 4 worker threads) so the native event loop can stay on the required main thread. Windows service behavior is in `service.rs`. `hifimule-lifecycle` establishes one daemon owner per app-data profile through an OS lock, validates generation-bound launch tickets, and publishes a private descriptor only after readiness. The daemon binds `127.0.0.1` on an available port; the descriptor supplies that port and a bearer token.

The current `DaemonState` variants are `Idle`, `Syncing`, `Scanning`, `DeviceFound`, `DeviceRecognized`, and `Error`. Explicit Quit (`daemon.quit` / `daemon.retryQuit`) stops new mutations, drains or cancels active work, checkpoints playback, and advances the durable launch generation so older launch attempts cannot revive the daemon. See [Lifecycle Architecture](./architecture-hifimule-lifecycle.md).

A second binary, `mediacheck` (`src/bin/mediacheck.rs`), is a packaged library audit tool that inspects audio files for format compatibility.

## Runtime state and RPC

`rpc.rs` (~19,000 lines) builds `AppState` around `ServerManager`, SQLite `Database`, `DeviceManager`, `SyncOperationManager`, daemon-owned `PlaybackSession`, state sender, caches, and pending Audiobookshelf setup choices. The dispatch match handles **~130 JSON-RPC methods** grouped by prefix:

| Prefix | Examples |
|--------|----------|
| `server.*` | `connect`, `probe`, `reauthenticate`, `logout`, `list`, `select`, `update`, `remove`, `audiobookshelf.discover/commit/cancelSetup` |
| `browse.*` | `listModes`, `listArtists`, `listAlbums`, `listPodcastShows`, `listRecentPodcastEpisodes`, `listTracks`, `search`, `listFavorites`, `listRecentlyPlayed` |
| `playback.*` | `getSession`, `control`, `seek`, `listOutputs`, `selectOutput`, `playAlbum/playPlaylist/playEpisode/previewTrack`, `getFeedback/setFeedback`, snapshots, exports |
| `device.*` / `device_profiles.*` | `list`, `select`, `initialize`, `update_manifest`, `music_scan_*`, `get/set/create/update/clone/constraints` |
| `sync.*` | `calculate_delta`, `prepare`, `plan_details`, `detect_changes`, `execute`, `cancel`, `setAutoFill` |
| `basket.*` / `autoFill.*` | `estimate`, `autoFill`, `setPipeline` |
| `manifest.*` | `get_basket`, `save_basket`, `get_discrepancies`, `prune`, `relink`, `clear_dirty` |
| `playlist.*` | `create`, `addItems`, `removeTracks`, `delete`, `rename`, `reorder` |
| `daemon.*` | `health`, `quit`, `retryQuit` |

Mutating methods acquire a `MutationGuard` from `SyncOperationManager` (shutdown fence). Heavy sync reads are spawned with admission control. Axum exposes JSON-RPC 2.0 at `POST /` and an authenticated provider-aware image route at `GET /jellyfin/image/:id`. Local bearer authentication compares the descriptor token and binds health to the owner instance. See [API Contracts](./api-contracts-hifimule-daemon.md).

## Provider boundary

`providers/mod.rs` defines the `MediaProvider` trait (async via `async_trait`), provider errors, capabilities, playback descriptions, sync media representations, book timing, library roles, feedback (0–5 ratings), and scrobbling. Consumers resolve the selected provider through `ServerManager` or a portable server ID. `domain/models.rs` holds neutral music DTOs plus dedicated `PodcastShow`, `PodcastEpisode`, and search models.

| Adapter | Role |
| --- | --- |
| `providers/jellyfin.rs` | Jellyfin catalog, playlists, change feed, artwork, streams, AAC/ALAC MP4 aliases |
| `providers/subsonic.rs` | Subsonic/OpenSubsonic/Navidrome catalog, signed requests, playlist and history capabilities |
| `providers/audiobookshelf.rs` | One selected Books or Podcasts library per configured server; authenticated discovery, catalog, grouping, search, direct playback, sync media, book progress, direct-copy MP3 |

## Rockbox tagcache (NEW)

`rockbox.rs` (~4,100 lines) is a reader/writer for the Rockbox `apps/tagcache.{c,h}` binary format — the on-device music database. It decodes/encodes `database_idx.tcd` and related files, with journal/backup/ownership sidecar files. `Session::open()` prepares a tagcache update from the device manifest; `Session::import_ratings()` syncs ratings both ways with Navidrome. Settings (`enabled`, `import_ratings`, `path_prefix`) are stored per server in `server_config`. See [Rockbox Database](./rockbox-database.md).

## Playback

`playback/` (~30 modules) owns the session, queue/history, persistence, direct HTTP source, FFmpeg decoding, CPAL/Pulse/WASAPI output routing, native media controls (Souvlaki), and seek qualification. UI actions go through `playback.*` RPC methods; the interface is never an audio engine. Book playback uses ordered audio-file parts with `book_progress.rs`. Supported formats include MP3, FLAC, AAC/ALAC (M4A/MP4), Opus, Vorbis, WAV, and AC3. See [Playback Guide](./playback.md).

## Device and sync

`device/mod.rs` defines `DeviceManifest`, `BasketItem`, `SyncedItem`, `MediaRole`, and `DeviceManager`. The manifest at the device root (`.hifimule.json.zst`) is authoritative for MSC; MTP uses the local `manifests/<device_id>.json.zst` cache. `device/manifest_codec.rs` streams typed fields into column arrays compressed in a checksummed Zstd level 9 frame. `device/apple.rs` recognizes iPods through the `rpodlib` submodule when a mounted device connects. In `apple` mode, `device/apple_library.rs` reads its music database, and `device/apple_sync.rs` with `sync/ipod.rs` updates it at the end of a sync, followed by its covers (`device/apple_covers.rs`, see [data models](data-models-hifimule-daemon.md)). When an iPod connects, `ipod_plays.rs` reports the songs it counted as played. `device_music_scan.rs` provides read-only music discovery on connected devices.

`folder_icons.rs` publishes album artwork as folder icons/thumbnails on mounted devices (KDE `.directory`, Windows `desktop.ini`, macOS `.VolumeIcon.icns`) with symlink-safe path validation and atomic staging.

`sync.rs` (~14,000 lines) expands basket selections, computes deltas, stages and transfers media, generates paths/playlists, and records results. `sync/artwork.rs` automates folder artwork during sync. `sync/covers.rs` finds the server's cover once per album and reduces the covers inside audio files. `sync/protection.rs` implements the playback/sync coexistence policy. `auto_fill/` separates provider-bound candidate fetching from a pure pipeline engine. `transcoding.rs` + `transcoding/local.rs` manage device profiles and FFmpeg-based local transcoding.

### Covers inside audio files

`covers/` holds what has to do with pictures. `picture.rs` reads any picture within 32 MiB and 50 million pixels and makes
a JPEG no larger than asked; smaller pictures are not enlarged. `embedded.rs` rewrites the covers of MP3, MP4, FLAC, Opus
and Ogg Vorbis files with `lofty`, except that `id3v2.rs` writes MP3 tags: it copies every frame but the pictures as it
is, because `lofty` refuses some that are common, such as comments without a valid language. `verify.rs` then compares the result with the original: if anything but the covers
changed, tags or audio, or if a picture was lost, the original is sent instead. Cancelling the sync stops a rewrite
between two of its steps.

With a maximum size in the profile, each track passes here in its staging folder on the computer, before it is sent:

- covers larger than the size are reduced, smaller ones are kept byte for byte;
- a converted track without a cover gets the album's from the server, or the track's own if the album has none;
- a copied track without a cover stays without one.

A cover never fails a track: it is sent as it was, and `daemon.log` says why. Only a server that fails to give a
cover leads to a warning at the end of the sync, one per album. A changed size reaches the tracks already on
a device when they are updated, or all at once with a full sync. WAV files have no covers to reduce, and MP4 and Ogg files
over 512 MiB are left as they are. So are MP3 files with an ID3v2.2 tag.

### Changing the size of `folder.jpg`

`sync/artwork.rs` replaces an image made for another size. On a mounted device the new file takes the place of the old one
in one step. MTP cannot do that: the old file is deleted first, and written again if the new one fails. If the server
answers that it does not have the image any more, the old one is kept and recorded with the new size, so that it is not
asked for again. If the server is not connected, the old one is kept and tried again at the next sync.

## Database

`db.rs` defines the SQLite schema: `devices`, `server_config` (multi-server with portable `server_id`, ABS `provider_library_id/role`), `scrobble_history`, `ipod_plays_counted`, `ipod_plays_waiting`, `autofill_history`, `autofill_rotation`, `autofill_pity`, `rockbox_ratings`, and `rockbox_rating_backfills`. Credentials live in a separate encrypted vault (`vault.rs`, ChaCha20-Poly1305 + secrecy).
