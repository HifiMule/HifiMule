# Audiobookshelf implementation map

**Last Updated:** 2026-10-14 | **Scan depth:** Deep | **Workspace version:** 0.18.0

This page describes the implementation in the current source tree. The [Audiobookshelf integration contract](./audiobookshelf-integration-contract.md) records dated, controlled upstream observations and earlier feature gates; its historical "later story" wording does not describe current feature availability.

## Where the feature lives

| Concern | Current code |
| --- | --- |
| Discovery, scoped provider, catalog, search, grouping, playback, sync media, progress | `hifimule-daemon/src/providers/audiobookshelf.rs` |
| Provider contract and book timing | `hifimule-daemon/src/providers/mod.rs` |
| Server records and portable identity | `hifimule-daemon/src/db.rs`, `hifimule-daemon/src/server_manager.rs` |
| JSON-RPC setup, browse, playback, selection, sync | `hifimule-daemon/src/rpc.rs` |
| Book continuity | `hifimule-daemon/src/playback/book_progress.rs` and `playback/` |
| Manifest roles and device paths | `hifimule-daemon/src/device/mod.rs`, `hifimule-daemon/src/sync.rs` |
| Login, library browser, typed RPC, basket selection | `hifimule-cpui/src/state/{login,library,podcasts,wire,basket}.rs` and the screens of the same names |
| Offline contract and UI tests | `hifimule-daemon/tests/audiobookshelf_contract.rs`, `hifimule-cpui/tests/{browsing,connecting,podcasts_view,autofill}.rs` |

## Connection and identity

`server.audiobookshelf.discover` authenticates in the daemon and returns temporary, opaque library choices with `audiobook` or `podcast` roles. `server.audiobookshelf.commit` consumes one setup and choice, stores the selected upstream library ID and role in `server_config`, persists the credential through `CredentialManager`, and creates a scoped provider. Cancel discards a pending setup. Each selected Books or Podcasts library is a separate configured server. Reauthentication is scoped to that server.

`derive_audiobookshelf_server_id` hashes normalized URL, username, immutable upstream library ID, and role into a portable ID. The machine-local server UUID remains the database/vault/provider-cache key. Provider item IDs are opaque and encode the selected library plus upstream item, media, and part/episode identity; display titles and paths are never identity. The provider rejects items that leave the selected library or change role.

## Browse and search

Books map to the provider-neutral album/track model: an audiobook is an album and each ordered audio file is a track. Authors are the artist-equivalent, with narrator credits exposed as presentation metadata. The UI labels Books and Authors for an audiobook server and can show Series and Collections as ordered, playlist-like groups. The provider fetches the selected library's catalog and grouping endpoints, validates membership, and preserves source order.

Podcasts use dedicated `PodcastShow` and `PodcastEpisode` models and RPCs. The UI has a Shows tab and a Recent Episodes tab. The recent page helper discards stale requests, deduplicates episode IDs, and uses `sourceCount` when the upstream page contains entries that cannot be mapped. Both book and podcast search use bounded upstream requests and report possible truncation rather than claiming complete results. `browse.listModes` advertises only capabilities for the selected library role.

## Playback and progress

Book parts and podcast episodes play through the daemon-owned playback session. `playback.playAlbum` handles a book's ordered parts; `playback.playEpisode` validates the selected podcast role and episode before issuing a track operation. `playback.playPlaylist` can play an ordered grouping. The provider negotiates direct media and validates authenticated range delivery. The player gates seeking on the actual opened container/codec and verified range behavior; the controlled contract supports direct MP3 and AAC/MP4 candidates. HLS/transcode is not an accepted byte-stream representation for this path.

`playback/book_progress.rs` holds player-private whole-book timing and continuity. It verifies the current book identity and part timing before writing progress to Audiobookshelf; progress is not part of ordinary device sync. Podcast episode playback uses the provider playback path without treating an episode as a generic `Song` browse item. See [Playback Guide](./playback.md) and the controlled contract for evidence limits.

## Device sync and auto-fill

The device manifest records `MediaRole` (`music`, `audiobook`, `podcast`) on synced items. Optional `audiobookPath` and `podcastPath` route those roles to separate managed folders; each falls back to the primary managed path. The basket supports `Book`, `PodcastShow`, and `PodcastEpisode` selections. Sync planning expands them to real parts/episodes, checks direct media representation for non-music items, and retains media role in the delta. Podcast filenames include show and publication-date context when available. The transfer path stages media with bounded memory before device writes.

For verified AAC/MP4 book parts and podcast episodes, sync preserves `.m4b` when the selected audio file's authenticated `metadata.ext` identifies M4B. Uppercase `.M4B` is normalized. Missing or malformed optional extension metadata retains the existing M4A representation; filenames alone do not establish the format. Playback admission remains unchanged. M4B must appear explicitly in the target's direct-play containers: the shared `audio/mp4` MIME type does not grant M4B support to an M4A-only device.

Choose **Modern DAP — Lossless + M4B Audiobooks** for a compatible DAP/app while retaining the existing Lossless Friendly profile for devices without M4B recognition. **Audiobooks / Podcasts — Preserve M4B**, **Rockbox — M4B Audiobooks**, **PocketBook — M4B Audiobooks** and **Android / Voice — M4B Audiobooks** preserve supported MP3/AAC originals up to 320 kbps, stereo and 48 kHz, with MP3 96 kbps conversion for incompatible audio. PocketBook additionally permits Ogg/Vorbis; Voice also permits Opus. Use the PocketBook preset only on audiobook-capable models, and grant Voice access to the copied folder. The Garmin music preset now explicitly permits AAC/M4B. The existing compact MP3, Sony, generic player and car presets retain their output policies.

Audiobookshelf conversion requires **local encoding enabled on the source server**. Without it, incompatible direct media is reported in preview and skipped during transfer. Existing M4B originals can be copied with the original-download preset regardless of the target; that selection leaves device compatibility to the user. HifiMule retains the existing author and book folders when it converts audiobook files. ALAC-in-M4B and DRM-protected media are not newly admitted.

AAC-LC is the conservative device choice, but Audiobookshelf exposes only the AAC codec family here. HifiMule does not detect or enforce LC/HE/xHE variants. Check the particular device, firmware and playback app. Book direct-copy tagging preserves embedded MP4 chapter lists, chapter tracks and audio; podcast direct copies retain the original bytes. When a device profile requires local conversion of an M4B book part, HifiMule exports its embedded chapters as individual files in the target format. Each file starts with the source track number and includes an ordered chapter title or number. The first and last files include narration outside the chapter markers. Every chapter file carries the supported embedded cover art or, with a maximum cover size in the profile, the server's cover if there is none. With that size off, original covers are repeated up to 16 MiB in all, and later files go without. A part without usable chapter markers converts to one file.

HifiMule writes a book-named M3U in the book folder for split books and books with multiple synced files. It lists files by numeric source track number, then by chapter order. Sync can recreate a missing playlist without transferring audio again. HifiMule preserves existing or edited user playlists and retires a playlist it owns when the book is removed or has only one unsplit file. A format profile does not establish device chapter navigation or resume behavior. No physical-device certification is implied by the presets.

When folder artwork is enabled, audiobook author/title folders and podcast show folders use the shared folder-preview pipeline: bounded image fetching, JPEG previews of the size chosen for the device (512 pixels unless changed), portable publication, native icons, and ownership-aware cleanup. Author portraits take precedence over the existing first-book cover fallback. Covers and portraits are fetched by the daemon with bearer authentication and scoped opaque identities; author portraits require membership in the selected Books library. Requests explicitly select JPEG at least as wide as the preview and the 256-pixel native icons, preserving aspect ratio; the shared preview helper applies the final bound. This avoids the server's default WebP response. Series and collections keep the ordinary author/title layout. Each preview folder must be below its own physical media-role root, and managed roots themselves receive no preview.

Artwork runs inline after an audio write and before that track reports completion. Transfers and full sync can populate or repair previews; an unchanged sync does not backfill missing artwork. Missing artwork and image/provider failures remain nonfatal to audio synchronization. Existing user images are preserved, and owned previews are retired only after their final retained descendant is removed.

Auto-fill remains per `(device, portable serverId)` in the manifest. Audiobookshelf Book and Podcast selections use role-aware candidates; podcast configuration includes a `podcastRetention` policy with recent-count and show selection. The daemon's auto-sync path loads the selected server's saved pipeline. Consult [Auto-Fill Deep-Dive](./deep-dive-autofill.md) for the general pipeline; that older page predates Audiobookshelf and should be read with this page for role-specific behavior.

## Embedded tags on downloaded books

New audiobook transfers update embedded tags from the authenticated Audiobookshelf item API (the metadata also represented in its `metadata.json`). No server filesystem access is required. MP3 and admitted AAC/MP4 files (M4A/M4B) receive the book title as album, all authors joined with `; ` as artist and album artist, HifiMule's part title, validated server track number/total, and publication year when valid. Disc number/total becomes 1/1 so stale disc tags do not change book-wide ordering. Missing optional values preserve existing tags.

Editing happens locally before device transfer, without re-encoding or replacement cover downloads. Existing ID3 versions are retained. Untagged MP3 gets ID3v2.3, and MP4 chapter lists and chapter tracks are retained. Ambiguous part order, malformed metadata, fragmented MP4 layouts or ID3 chapters using absolute byte offsets or an unsafe tag rewrite fail the item under the existing explicit-selection/auto-fill policy. Compressed ID3 frames and extended-header/footer layouts are rejected before decoding because they cannot meet the bounded rewrite guarantees. Metadata is bounded to 16 MiB. MP3 tagging stages a replacement file. MP4 tagging appends a bounded copy of the movie metadata when needed, then edits it in place. Audio and chapter media keep their original offsets. Device capacity and manifest size use the final tagged byte count.

After each successful local tag rewrite, the daemon logs the book/part and each changed field as `old -> new` (or `no tag values changed`). These messages describe the staged file; normal transfer logs confirm the subsequent device write. Long values are truncated and control characters escaped.

Ordinary sync keeps existing copies unchanged. Use forced sync to refresh their tags after correcting server metadata. Music and podcasts retain their existing transfer behavior; no listening-progress operations are involved.

## Evidence and limits

The provider has offline DTO, authentication, identity, catalog, search, playback, and sync tests; the UI has Audiobookshelf browse and policy tests. The controlled [integration contract](./audiobookshelf-integration-contract.md) records Audiobookshelf v2.36.1 and v2.37.1 observations and distinguishes transport shape from installed-app playback evidence. Direct-play admission checks major version 2, allowing future minor and patch releases, and retains the configured deployment prefix when resolving validated item-file routes for books and podcast episodes. Other major versions remain unsupported. Scoped identity, format, and authenticated range checks still apply to every session. Its direct-media seek qualification does not by itself prove installed playback on every platform or server version.

## Useful starting points for changes

- New server setup or credentials: inspect `handle_audiobookshelf_discover` and `handle_audiobookshelf_commit` in `rpc.rs`, then `AudiobookshelfProvider::discover` and `scope_to`.
- Browse shape: change provider models and mapping first, then what is read of the answer in `hifimule-cpui/src/state/wire.rs`, then `screens/library.rs`.
- Playback: preserve session and progress ownership; verify direct representation before altering decoder or seek capability.
- Sync: preserve role, stable ID, managed folder, and manifest compatibility across `rpc.rs`, `sync.rs`, and `device/mod.rs`.
