# HifiMule 0.22.0

Release date: 2026-11-30

## Highlights

- **Audiobook chapter exports**: Split M4B audiobooks at embedded chapter markers when converting them locally for your player.
- **Ordered book playlists**: Play exported chapters and multi-file books in order with an automatically maintained M3U playlist in the book folder.
- **Local conversion in sync preview**: Prepare Audiobookshelf transfers that need conversion on your computer without having them incorrectly blocked as incompatible.

---

## Added

### Audiobook chapter exports

- Export separate chapter files when an M4B audiobook needs local conversion, using the device profile's target format. Compatible originals remain direct copies, and sources without usable chapter markers produce a single converted file.
- Name chapter files with the source part number and ordered chapter title, filling in missing titles and keeping names within device path limits. Preserve existing chapter numbers when they already follow playback order, including numbering from zero or continuing across parts.
- Track all chapter files belonging to each source part so later syncs can detect missing or size-mismatched outputs, replace exports, and remove chapters together when a book part leaves the device.
- Record pending chapter writes before publication and recover interrupted exports on a later sync using file size and content hashes.

### Ordered book playlists

- Create a book-named `.m3u` file beside exported chapters or multi-file audiobooks, ordered numerically by source part and then by chapter.
- Reconcile playlists even when no audio transfers are needed, recreate missing managed playlists, and retire managed playlists when they are no longer needed.
- Keep books from different servers or provider identities separate when they share a folder, and avoid overwriting unrelated or externally edited playlists.

---

## Changed

- Allow a known-size M4B chapter conversion to exceed the configured staging budget by reserving temporary space exclusively after other staged work drains. Check available disk space and retain the overall staging limit.
- Apply the device's individual file-size limit to the largest exported chapter rather than the combined size of all chapters.
- Retry a failed staged audio write to the device once before reporting the failure.

---

## Fixed

- Stop sync preview from rejecting Audiobookshelf books and podcast episodes whose original audio can be converted locally to the selected device format. Respect each source server's encoding setting and estimate converted output after compatibility checks.
- Avoid charging audiobook tag-rewrite workspace and encoder output space simultaneously when the two phases can reuse the same temporary space.
- Avoid duplicated chapter-number prefixes and preserve collision suffixes when long chapter filenames are shortened.

---

## Internal

- Move FFmpeg provisioning to pinned prebuilt runtime archives for Linux x64, Windows x64, and Intel and Apple Silicon macOS, with archive checksums, producer identity checks, cache locking, and installation verification.
- Upgrade the FFmpeg runtime to 9.1 and its Rust bindings to `ffmpeg-next` 9.1.0 and `ffmpeg-sys-next` 9.1.1; refresh Rust, Tauri, and frontend dependencies.
- Add manifest state and regression coverage for chapter exports, ordered playlists, interrupted writes, filename collisions, large audiobook staging, and local-conversion preview.
- Refresh architecture, development, Audiobookshelf, and release documentation, including the independent FFmpeg runtime release and pinning workflow.
