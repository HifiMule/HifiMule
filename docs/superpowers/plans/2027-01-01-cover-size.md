# Maximum cover size: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let a device profile limit the size of embedded covers, give converted tracks the server's cover when they have
none, and let the folder thumbnail size be chosen.

**Architecture:** A new daemon module `covers` reduces pictures (`image`), edits embedded ones (`lofty`) and verifies each
rewrite. Sync calls it on staged files; the local encoder reduces pictures while muxing. The size is a top-level profile
field outside the audio fingerprint. The thumbnail size is a separate manifest field.

**Tech Stack:** Rust, `lofty` 0.26, `image` 0.25, `id3`, `mp4ameta`, `ffmpeg-next`, CPUI 0.4.3.

**Spec:** [2027-01-01-cover-size-design.md](../specs/2027-01-01-cover-size-design.md)

## Global constraints

- Cover sizes: `0` (off), `128`, `256`, `512`, `1024`. Absent: 128 if `deviceProfile.TranscodingProfiles` has an entry, else 0.
- Thumbnail sizes: `128`, `256`, `512`, `1024`. Absent: 512. Windows and macOS icons: 256.
- Reduced pictures: baseline JPEG, quality 85, transparency on white, proportions kept, never enlarged.
- Input limits: 32 MiB and 50,000,000 pixels; one decode at a time. JPEG, PNG and WebP.
- A cover problem never fails a track or stops a sync. Warnings about covers: one per album.
- Cover settings never enter the audio fingerprint and never mark a device for rewrite.
- No test for a server type outside providers. No daemon rule repeated in the interface.
- Text in English, French, Spanish and German. Daemon builds and tests only through `npm run build:daemon -- …`.
- Do not run rustfmt on the daemon crate; format changed lines only. Never touch the user's own HifiMule.
- **Commits:** `git commit` is blocked for agents. Work on branch `feat/cover-size`. Each task ends by staging its files and
  giving the user the message; the user commits.

## Review focus

Each has a test in the task named.

1. A picture whose declared type is wrong (PNG labelled JPEG): judged by its bytes, reduced normally. (Task 2)
2. A cover that is not square (1000 × 400 at 128): 128 × 51, not cropped or stretched. (Task 2)
3. A `.ogg` name holding Opus, or a staged file with no extension: recognized by content. (Task 3)
4. An old MP3 tagged ID3v2.2 or v2.3: version and every other frame kept, or the file is left alone. (Tasks 1, 3)
5. The thumbnail size is changed but the server is unreachable: the old `folder.jpg` stays. (Task 8)

## Files

| File | Responsibility |
| --- | --- |
| `hifimule-daemon/src/covers.rs` | Create: sizes, defaults, module root |
| `hifimule-daemon/src/covers/picture.rs` | Create: decode, limits, reduce |
| `hifimule-daemon/src/covers/embedded.rs` | Create: inspect and rewrite pictures in a file |
| `hifimule-daemon/src/covers/verify.rs` | Create: compare a rewrite with its original |
| `hifimule-daemon/src/sync/covers.rs` | Create: server covers, staging room, warnings, one call for sync |
| `hifimule-daemon/src/transcoding.rs`, `transcoding/local.rs` | Profile fields; reduce while encoding |
| `hifimule-daemon/src/sync.rs`, `sync/artwork.rs`, `device/mod.rs`, `device/manifest_codec.rs`, `rpc.rs`, `providers/` | Wiring, thumbnails, storage, RPC |
| `hifimule-cpui/src/state/{profiles,setup,devices,manager}.rs`, `screens/{profiles,device}.rs`, `hifimule-i18n/catalog.json` | Interface |

---

### Task 1: Prove `lofty` is safe enough

**Files:** Modify `hifimule-daemon/Cargo.toml` (`lofty = "0.26"`, `image` with `webp`). Create `covers.rs`,
`covers/embedded.rs` (tests only for now). Declare `mod covers;` beside `mod transcoding;`.

**Produces:** test helper `pub(crate) fn tagged(dir: &Path, kind: &str, cover: &[u8]) -> PathBuf`, kinds `mp3-v23`, `mp3-v22`,
`mp3-v24`, `m4a`, `m4b-chapters`, `flac`, `vorbis`, `opus`.

- [ ] **Step 1:** Create the branch: `git switch -c feat/cover-size`.
- [ ] **Step 2:** Write `tagged`. Start from `tests/fixtures/generated-seek-*` and `generated-vorbis.ogg`. MP3 files get CHAP, CTOC,
  POPM with and without counter, PRIV, TXXX, an ID3v1 and an APE tag; MP4 files a freeform atom, rating and `tmpo`; Vorbis
  comments a repeated `ARTIST` and an unknown key.
- [ ] **Step 3:** Write `lofty_replaces_a_cover_and_keeps_the_rest`. For each kind, copy it, replace the picture through `lofty`'s
  concrete types (`Id3v2Tag`, `Ilst`, `VorbisComments`, FLAC pictures, never the generic `Tag`), and assert:

```rust
assert_eq!(after_tag_bytes, before_tag_bytes, "{kind}: everything after ID3v2 / FLAC metadata");
assert_eq!(after_packets, before_packets, "{kind}: audio packets and timestamps (Ogg, MP4)");
assert_eq!(after_tags, before_tags, "{kind}: tags without pictures, and the ID3 version");
```

- [ ] **Step 4:** Run `npm run build:daemon -- test -p hifimule-daemon covers::embedded`. Record the result per kind in the spec, as a
  table under "First task of the plan".
- [ ] **Step 5: Gate.** Losses only with a counterless POPM, ID3v2.2 or an APE tag are acceptable, as verification catches them:
  mark those cases as expected refusals in the test. If ID3v2.3/2.4, M4A, FLAC, Vorbis or Opus fail with ordinary tags, **stop and
  return to the user with the table.**
- [ ] **Step 6:** Stage. Message: `Add lofty and check that it keeps tags and audio`

### Task 2: Reduce a picture

**Files:** Create `covers/picture.rs`. Modify `sync/artwork.rs` (delete `jpeg`, `ensure_image_size`, `MAX_RESPONSE`; use this module).

**Produces:**

```rust
pub const MAX_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 50_000_000;
/// None: it already fits. Judged by content, not by declared type.
pub fn reduce(bytes: &[u8], max: u32) -> Result<Option<Vec<u8>>>;
/// Always a JPEG, at most `max` on each side.
pub fn jpeg(bytes: &[u8], max: u32) -> Result<Vec<u8>>;
pub async fn read_limited(response: reqwest::Response) -> Result<Vec<u8>>;
```

- [ ] **Step 1:** Write failing tests in `picture.rs`:
  - `reduces_and_keeps_proportions`: 1000 × 400 at 128 gives 128 × 51; 400 × 1000 gives 51 × 128.
  - `leaves_what_fits`: 128 × 128 at 128, and a heavy 100 × 100 PNG, give `None`.
  - `reads_by_content`: PNG, JPEG and WebP of 300 × 300 at 128 each give a JPEG (`ff d8`) without an SOF2 (`ff c2`) marker.
  - `transparency_becomes_white`: a clear PNG pixel gives at least 250 on each channel.
  - `refuses_what_is_too_big_or_broken`: 32 MiB + 1 byte, a PNG header claiming 50,001 × 1,000, truncated JPEG, GIF: all `Err`.
- [ ] **Step 2:** Run `npm run build:daemon -- test -p hifimule-daemon covers::picture`. Expected: FAIL, functions missing.
- [ ] **Step 3:** Implement, moving the white blending from `artwork::jpeg`. Check dimensions before decoding. Decoder limit 256 MiB.
  A `static Mutex<()>` held during decode and scaling keeps it to one at a time. Move the streamed limit from `artwork::fetch`
  into `read_limited`. `artwork.rs` calls `jpeg(&data, 500)` for now.
- [ ] **Step 4:** Run `… covers::picture` and `… sync::artwork`. Expected: PASS. Update tests that state 8 MiB or 16 million pixels.
- [ ] **Step 5:** Stage. Message: `Reduce pictures in one place, with higher input limits`

### Task 3: Rewrite the pictures in a file, and verify it

**Files:** Modify `covers/embedded.rs`. Create `covers/verify.rs`.

**Consumes:** `picture::reduce`, `tagged`.

**Produces:**

```rust
pub struct Pictures { pub total: usize, pub too_big: usize, pub unreadable: usize }
/// None: a format whose pictures are not handled.
pub fn inspect(path: &Path, max: u32) -> Result<Option<Pictures>>;
/// Writes `copy`, with `add` as front cover if given. Err, and no `copy` left, if anything else would differ.
pub fn rewrite(source: &Path, copy: &Path, max: u32, add: Option<&[u8]>) -> Result<()>;
// verify.rs
pub fn same_except_pictures(before: &Path, after: &Path) -> Result<()>;
```

`too_big` counts pictures that can be reduced; `unreadable` those kept because they are broken, over the limits or unknown.

- [ ] **Step 1:** Write failing tests:
  - `reduces_covers_in_every_format`: each `tagged` kind accepted in Task 1, cover 600 × 600 at 128: one picture, 128 × 128, type and
    description kept.
  - `keeps_secondary_pictures`: front 600 and back 100: both remain, the back one byte-identical.
  - `adds_a_cover`: a file without one gets a front cover with the exact bytes given.
  - `recognizes_by_content`: Opus named `.ogg`, and MP3 with no extension.
  - `counts_without_writing`: small cover `too_big == 0`; corrupt cover `unreadable == 1`; WAV gives `None`.
  - `a_changed_tag_or_sample_is_refused`: `same_except_pictures` is `Err` after changing a title, a POPM, a chapter, one audio
    byte; `Ok` after changing a picture only.
  - `a_refused_rewrite_leaves_no_copy`: the source is byte-identical, `copy` does not exist.
- [ ] **Step 2:** Run `npm run build:daemon -- test -p hifimule-daemon covers`. Expected: FAIL.
- [ ] **Step 3:** Implement. Verification by format, without `lofty`:
  - MP3: bytes after the ID3v2 tag identical; `id3::Tag` equal without `APIC`, same version. Unreadable tag: `Err`.
  - MP4: `mp4ameta` user data equal without artwork, chapters equal, FFmpeg audio packets (bytes and timestamps) equal.
  - FLAC: bytes after the metadata blocks identical; other blocks except padding and pictures identical.
  - Ogg: FFmpeg audio packets equal; the comment list, parsed from the second packet, equal in order without
    `METADATA_BLOCK_PICTURE`.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Stage. Message: `Rewrite embedded covers and verify nothing else changed`

### Task 4: The profile setting

**Files:** Modify `covers.rs`, `transcoding.rs`, `transcoding/local.rs` (`numeric_constraints`), `rpc.rs:5311`, `rpc.rs:10337-10356`.


**Produces:**

```rust
// covers.rs
pub const SIZES: [u32; 4] = [128, 256, 512, 1024];
pub const DEFAULT_WHEN_CONVERTING: u32 = 128;
pub const DEFAULT_THUMBNAIL: u32 = 512;
// transcoding.rs, DeviceProfileEntry; absent when None
pub embedded_cover_max_size: Option<u32>,          // "embeddedCoverMaxSize"
pub default_folder_artwork_max_size: Option<u32>,  // "defaultFolderArtworkMaxSize"
pub fn cover_limit(&self) -> Option<u32>;          // None: off
// rpc.rs
pub(crate) fn load_selected_cover_limit(profile_id: Option<&str>) -> Result<Option<u32>, String>;
```

- [ ] **Step 1:** Write failing tests in `transcoding.rs`:
  - `cover_limit_follows_conversion_unless_set`: every bundled profile except passthrough gives `Some(128)`; passthrough `None`; `0`
    gives `None` on a converting one; `512` gives `Some(512)` on one that keeps originals.
  - `cover_sizes_are_checked`: 200 fails to read and to save, for both fields; `0` is refused for the thumbnail.
  - `cover_size_leaves_the_audio_fingerprint_alone`, and the value survives update and clone.
  - Extend `artwork_defaults_migrate_old_stock_and_preserve_explicit_custom_choices`: the bundled file seeds without the new keys.
- [ ] **Step 2:** Run `npm run build:daemon -- test -p hifimule-daemon transcoding::tests`. Expected: FAIL.
- [ ] **Step 3:** Implement. Validate in `read_document` and `validate_entry`. `device_profiles.list` returns
  `defaultFolderArtworkMaxSize`. `device_profiles.constraints` gains
  `"covers": {"sizes": [128,256,512,1024], "converting": 128, "originals": 0, "thumbnail": 512}`; it is used rather than `get`
  because a new profile has no `get`.
- [ ] **Step 4:** Run again, then `… rpc::tests`. Expected: PASS.
- [ ] **Step 5:** Stage. Message: `Add the maximum cover size to device profiles`

### Task 5: Reduce covers while encoding locally

**Files:** Modify `transcoding/local.rs:529-610`, `:1078-1150`.

**Consumes:** `picture::reduce`.

**Produces:** `encode_part(input, output, profile, cancelled, max_output, split_chapters, max_cover: Option<u32>)`; `EncodeReport` gains
`cover_problems: u32`.

- [ ] **Step 1:** Write failing tests:
  - `encoding_reduces_covers`: source cover 600 × 600, size 128, for the six outputs of
    `preserves_metadata_and_supported_attached_artwork`: 128 × 128 JPEG, title kept. Repeat with a Vorbis source, and with an MP3 stored in
    a WAV container, whose tags are restored separately.
  - `encoding_survives_covers_over_16_mib`: a 17 MiB decodable PNG succeeds with `Some(128)`, fails with `None` as today.
  - `encoding_drops_only_what_cannot_fit`: a broken 1 KiB picture is kept, a broken 17 MiB one dropped; `cover_problems == 1` each.
- [ ] **Step 2:** Run `npm run build:daemon -- test -p hifimule-daemon transcoding::local`. Expected: FAIL.
- [ ] **Step 3:** Implement. A reduced packet is a JPEG: set the output stream's `codec_id` to `MJPEG` as well as width and height. Count the
  16 MiB bound after reducing. Apply the same reduction to the pictures in `prefixed_wave_tags`. Existing callers pass `None`.
- [ ] **Step 4:** Run again. Expected: PASS.
- [ ] **Step 5:** Stage. Message: `Reduce covers during local conversion`

### Task 6: The server's cover

**Files:** Create `sync/covers.rs`. Modify `sync.rs` (`mod covers;`), `providers/mod.rs`, `providers/audiobookshelf.rs:3720-3780`.

**Consumes:** `picture::{jpeg, read_limited}`.

**Produces:**

```rust
// MediaProvider, default: self.fetch_cover_art(id)
async fn fetch_cover_art_sized(&self, cover_art_id: &str, at_least: u32) -> Result<reqwest::Response, ProviderError>;
// sync/covers.rs
pub(super) struct Covers { /* max, cache, albums already warned about */ }
impl Covers {
    pub fn new(max: u32) -> Self;
    /// Ok(None): the server has none. Cached for the whole sync, failures included.
    async fn from_server(&self, provider: &dyn MediaProvider, item: &SyncAddItem) -> Result<Option<Arc<Vec<u8>>>>;
}
```

- [ ] **Step 1:** Write failing tests with `mockito`, as in `sync/artwork.rs`:
  - `one_download_serves_an_album`: three tracks asked at once, one album lookup and one image request (`expect(1)`), 128 × 128.
  - `finds_the_cover_without_an_id`: `artwork: None` with an album id; and with neither, through `get_song` then `get_album`.
  - `falls_back_to_the_track`: album without a cover, track with one.
  - `podcasts_and_books_use_their_own_cover`: the item's `cover_id`, else the show's or book's.
  - `failures_are_remembered`: a 500 gives `Err` for two tracks after one request; no cover anywhere gives `Ok(None)`.
  - In `audiobookshelf.rs`: `fetch_cover_art_sized(.., 1024)` asks for `width=1024`; `fetch_cover_art` still asks for 500.
- [ ] **Step 2:** Run `npm run build:daemon -- test -p hifimule-daemon sync::covers`. Expected: FAIL.
- [ ] **Step 3:** Implement. Cache `tokio::sync::OnceCell`s by server and album id, or track id without an album. 30-second timeout for lookup
  and download together.
- [ ] **Step 4:** Run again, then `… providers::audiobookshelf`. Expected: PASS.
- [ ] **Step 5:** Stage. Message: `Find and reduce the server's cover once per album`

### Task 7: Apply it during sync

**Files:** Modify `sync/covers.rs`, `sync.rs:3220-3320` (`encode_and_enqueue`), `:3505-3520`, `:4565-4605`.

**Consumes:** everything above.

**Produces:**

```rust
impl Covers {
    /// Returns the file's final size. Never an error: problems become a warning. Cancellation leaves the file as it is.
    pub async fn finish(&self, path: &Path, size: u64, item: &SyncAddItem, converted: bool, provider: &dyn MediaProvider,
        permit: &mut StagedBytePermit, operations: &SyncOperationManager, operation: &str) -> (u64, Option<String>);
    /// None if this album was already warned about.
    pub fn warning(&self, item: &SyncAddItem, problem: &str) -> Option<String>;
}
```

- [ ] **Step 1:** Write failing tests in `sync/covers.rs`, through `execute_provider_sync`, with a profile file set by
  `TEST_DEVICE_PROFILES_PATH` and the device on that profile:
  - `a_copied_track_gets_a_smaller_cover`: cover 128 × 128 on the device; the manifest's size equals the file's.
  - `a_copied_track_without_a_cover_stays_so`: byte-identical, no image request. Likewise with a small cover, and with size `0`.
  - `converted_tracks_get_the_server_cover`: once for a server conversion, once for a local one.
  - `force_and_auto_fill_items_get_it_too`: items with `artwork: None`.
  - `a_cover_problem_only_warns`: corrupt cover on two tracks of one album, a failed download, a refused rewrite: all synced, one
    warning per album.
  - `no_room_for_a_copy_only_warns`: staging limit just above the file's size.
  - `cancelling_leaves_no_staged_files`.
  - `a_new_size_does_not_mark_the_device`: after a sync, set 512 in the profile: `transcoding_profile_dirty` stays false.
- [ ] **Step 2:** Run `npm run build:daemon -- test -p hifimule-daemon sync::covers`. Expected: FAIL.
- [ ] **Step 3:** Implement `finish`: `inspect`; return at once if nothing is too big and no cover is to be added; otherwise
  `permit.reserve_total(2 × size + added + 64 KiB)`, `rewrite` to a sibling file in `spawn_blocking`, rename over the original, delete the
  copy on any failure. Always join the worker before returning.
- [ ] **Step 4:** Wire it. Build one `Arc<Covers>` beside the other sync setup, from `load_selected_cover_limit` of the manifest's profile;
  `None` skips all of it. Direct path: after `apply_staged_book_tags`, `converted = profile.is_some() && local_profile.is_none()`. Local
  path: pass the size to `encode_part`, then `finish` with `converted = true` **before** `shrink_to`/`mark_complete`, on the first
  chapter only when split, updating that chapter's size and the total. Report `cover_problems` through `warning`.
- [ ] **Step 5:** Run again, then the whole daemon suite: `npm run build:daemon -- test -p hifimule-daemon`. Expected: PASS.
- [ ] **Step 6:** Stage. Message: `Reduce embedded covers during sync and add missing ones`

### Task 8: Choose the thumbnail size

**Files:** Modify `device/mod.rs` (`DeviceManifest`, `FolderArtworkRecord`), `device/manifest_codec.rs`, `sync/artwork.rs`,
`rpc.rs:4415`, `:9391`, `:9473`, `:9591`, `:9707`, `:9849`.

**Consumes:** `picture::jpeg`, `fetch_cover_art_sized`, `covers::{SIZES, DEFAULT_THUMBNAIL}`.

**Produces:** `DeviceManifest::folder_artwork_max_size: Option<u32>` (`folderArtworkMaxSize`, absent when `None`),
`DeviceManifest::thumbnail_size(&self) -> u32`, `FolderArtworkRecord::max_size: Option<u32>`; RPC `folderArtwork: {enabled, maxSize}` in and out.

- [ ] **Step 1:** Write failing tests:
  - `thumbnail_size_is_kept_outside_folder_artwork`: the stored `folderArtwork` is exactly `{"enabled":true}`; the size survives the codec; an
    old manifest reads as 512.
  - RPC: `maxSize` 256 is stored and returned; `{"enabled": false}` alone keeps it; 200, `"256"` and `null` are refused; it works
    on creation too.
  - `folder_jpg_has_the_chosen_size` for the four sizes from a 2000 × 2000 source; a 300 × 300 source stays 300 at 1024.
  - `icons_stay_sharp`: at 128, `.hifimule-folder.ico` is 256 wide and differs from an enlarged `folder.jpg`.
  - `a_new_size_replaces_our_image_when_touched`, and not one the user modified.
  - `a_failed_replacement_keeps_the_old_image`: server down; and publishing fails after the deletion.
  - `records_without_a_size_are_left_alone` at 512.
- [ ] **Step 2:** Run `npm run build:daemon -- test -p hifimule-daemon artwork`. Expected: FAIL.
- [ ] **Step 3:** Implement. `fetch` returns the JPEG and a 256 one for `windows` and `macos`; KDE and GNOME use `folder.jpg`. To replace: fetch
  and check space, delete the old file, publish, and on failure publish the old bytes again. Ask the provider for
  `max(size, 256)`. Keep native icon tokens when replacing.
- [ ] **Step 4:** Run `… artwork` and `… rpc::tests`. Expected: PASS. Existing tests expecting 500 become 512.
- [ ] **Step 5:** Stage. Message: `Let the folder thumbnail size be chosen`

### Task 9: The interface

**Files:** Modify `hifimule-i18n/catalog.json`, `state/{profiles,setup,devices,manager}.rs`, `screens/{profiles,device}.rs`. Test:
`hifimule-cpui/tests/devices.rs`, `tests/support/devices.rs` (serve `covers` constraints), `tests/looks.rs`.

**Consumes:** the `covers` constraints, `folderArtwork.maxSize`, `defaultFolderArtworkMaxSize`.

**Produces:** `Draft::{cover_size, artwork_size}: Option<u32>`, `Draft::shown_cover_size(&self, &Constraints) -> u32`,
`Proposal::artwork_size: u32`, `Profile::artwork_size: Option<u32>`.

Texts (`{size}` is a number):

| Key | English | French | Spanish | German |
| --- | --- | --- | --- | --- |
| `cover_size.original` | Keep original size | Garder la taille d’origine | Conservar el tamaño original | Originalgröße beibehalten |
| `cover_size.pixels` | {size} × {size} | same | same | same |
| `profiles.cover_size` | Maximum cover size | Taille maximale des pochettes | Tamaño máximo de las portadas | Maximale Covergröße |
| `profiles.cover_size_help` | Larger covers are reduced in the audio files; smaller ones are kept. Converted tracks without a cover get the server’s. Existing tracks change when they are updated, or all at once with a full sync. | Les pochettes plus grandes sont réduites dans les fichiers audio ; les plus petites sont conservées. Les pistes converties sans pochette reçoivent celle du serveur. Les pistes existantes changent lors de leur mise à jour, ou toutes ensemble avec une synchronisation complète. | Las portadas más grandes se reducen en los archivos de audio; las más pequeñas se conservan. Las pistas convertidas sin portada reciben la del servidor. Las pistas existentes cambian al actualizarse, o todas a la vez con una sincronización completa. | Größere Cover werden in den Audiodateien verkleinert, kleinere bleiben erhalten. Konvertierte Titel ohne Cover erhalten das des Servers. Vorhandene Titel ändern sich bei ihrer Aktualisierung oder alle zusammen bei einer vollständigen Synchronisierung. |
| `artwork_size.label` | Maximum thumbnail size | Taille maximale des miniatures | Tamaño máximo de las miniaturas | Maximale Vorschaubildgröße |
| `artwork_size.help` | Applies to folder.jpg. Windows and macOS folder icons keep their own size. | S’applique à folder.jpg. Les icônes de dossier Windows et macOS gardent leur propre taille. | Se aplica a folder.jpg. Los iconos de carpeta de Windows y macOS conservan su propio tamaño. | Gilt für folder.jpg. Ordnersymbole unter Windows und macOS behalten ihre eigene Größe. |

In `basket.device.artwork_hint`, remove the parenthesis about 500 pixels in all four languages.

- [ ] **Step 1:** Write failing unit tests:
  - `the_cover_size_follows_the_conversion_until_chosen`: 128 shown for Compatible, 0 for Originals; the saved profile has no
    `embeddedCoverMaxSize`. Once 256 is chosen it stays through a change of mode and is saved. Choosing 0 saves `0`.
  - `a_device_takes_the_profile_thumbnail_size`, only when new and not changed by hand; absent means 512. `request` sends
    `"folderArtwork": {"enabled": true, "maxSize": 256}`.
- [ ] **Step 2:** Write failing screen tests in `tests/devices.rs`: choose "256 × 256" under "Maximum cover size" and check
  `device_profiles.update`; "Maximum thumbnail size" appears only once the thumbnail box is ticked, on both screens; a system
  profile shows the cover size disabled; both screens open in German at the small window size.
- [ ] **Step 3:** Run `cargo test -p hifimule-cpui`. Expected: FAIL.
- [ ] **Step 4:** Implement. Defaults come from the constraints, falling back to 128, 0 and 512 as the other limits do. The cover size sits in
  `audio()` after the conversion fields, shown in every mode, and can be changed even when `unsupported` rules are present.
- [ ] **Step 5:** Run again. Expected: PASS except looks. Record only those concerned
  (`CPUI_UPDATE_SNAPSHOTS=1 cargo test -p hifimule-cpui --test looks -- profiles`, and the device form), and look at each image.
- [ ] **Step 6:** Run `cargo clippy -p hifimule-cpui --all-targets -- -D warnings` and `cargo fmt -p hifimule-cpui`. Expected: no warning.
- [ ] **Step 7:** Stage. Message: `Add cover and thumbnail sizes to the profile and device screens`

### Task 10: Documentation and final check

**Files:** Modify `docs/api-contracts-hifimule-daemon.md` (`:182`, `:223`, `:758`, constraints), `docs/data-models-hifimule-daemon.md`,
`docs/architecture-hifimule-daemon.md:55`, `docs/sharing-device-profiles.md`, `docs/audiobookshelf-implementation.md:52`,
`docs/component-inventory-hifimule-cpui.md`.

- [ ] **Step 1:** Document both profile fields with their defaults, the manifest field and why it is separate, the RPC changes, the
  `covers` module and what a user sees. Replace the 500-pixel claim. State that changed sizes reach old tracks on update or full sync.
- [ ] **Step 2:** Check whether third-party licenses are listed for Rust crates; if so add `lofty` (MIT or Apache-2.0).
- [ ] **Step 3:** Run everything, and report real output:
  `npm run build:daemon -- test -p hifimule-daemon`, `npm run build:daemon -- clippy -p hifimule-daemon`, `cargo test -p hifimule-cpui`,
  `cargo test -p hifimule-i18n`, `node --test scripts/tests/*.test.mjs`. Expected: PASS, no new clippy warning.
- [ ] **Step 4:** Open the interface on the made-up library (`fake_daemon`, temporary `HIFIMULE_APP_DATA_DIR`) and look at both screens.
- [ ] **Step 5:** Stage. Message: `Document cover and thumbnail sizes`

Not covered by these tests: a real Rockbox player. Ask the user to try one before release.
