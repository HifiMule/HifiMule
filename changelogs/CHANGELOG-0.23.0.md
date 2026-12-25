# HifiMule 0.23.0

Release date: 2026-12-25

## Highlights

- **Audiobookshelf 3.x support**: Listen to audiobooks and podcast episodes from Audiobookshelf 3.x servers without playback being rejected.
- **Local encoding fallback**: When a server cannot provide a format your device needs, HifiMule now falls back to converting the original locally instead of skipping the file.
- **Playback retry on error**: Playback now retries with an incremented attempt when a track fails, recovering from transient errors without manual intervention.

---

## Added

### Audiobookshelf 3.x

- Accept direct-play sessions from Audiobookshelf 3.x servers alongside the existing 2.x version line, keeping format and streaming checks intact.

### Local encoding fallback

- When a server returns an unconfirmed or incompatible content type during sync, resolve the local encoder target and convert the already-fetched original bytes to the desired device format instead of skipping the file.
- Create the encoding session whenever a transcode profile is active, not only when a server is configured for local encoding, making the local encoder available as a fallback.
- Allow local encoding fallback for M4B audiobooks in sync preview so they are no longer blocked when the server cannot confirm the format.

### Playback retry on error

- Retry playback with an incremented attempt counter when a track fails, up to a configured limit, recovering from transient playback errors without requiring manual restart.

---

## Changed

- When no local encoder is available for a skipped format, sync warnings now include "try local encoding" so the workaround is clear.
- Select the newly created server automatically in the browser after adding it in the Server Hub, instead of leaving the previous server active.

---

## Fixed

- Fix local encoding for Ogg Vorbis sources so they convert correctly when a device profile requires a different format.

---

## Internal

- Refresh app logos, favicons, and tray icons across all platforms with new SVG sources and regenerated raster assets.
- Add `rpodlib` as a git submodule dependency and bump its gitlink.
- Bump Rust dependencies.
- Add regression tests for Server Hub hardening when selecting a newly created server.
