---
title: 'Export audiobook chapters and ordered book playlists'
type: feature
ticket: ''
created: '2026-11-30'
status: built
baseline_revision: '2bc43c7657283c8a547c10a45589a587c5166607'
route: full
route_source: auto
risk: medium
review: quick
review_source: pinned
lenses_ran: [quick]
review_loop_iteration: 0
context:
  - docs/audiobookshelf-implementation.md
---

<frozen-after-approval reason="human-owned intent">

## Intent

When the device profile cannot accept a chaptered M4B source and local encoding is enabled for its source server, convert each chapter to the format resolved from the profile and write it under the existing author and book folder. This applies to every supported local encoding target. Generate a book playlist for split books and for books with multiple synced files, including direct copies. Play files in source part order, then chapter order.

## Boundaries & Constraints

**Always:** Let existing profile compatibility and source-server local encoding policy select direct copy or conversion. Use the resolved encoder, container and output extension for every chapter. Keep the existing track number prefix and add a padded chapter ordinal when the title lacks a usable order prefix. Use portable file names and relative M3U entries. Preserve all decoded narration and protect user files from collisions.

**Never:** Change podcast or music sync behavior, remote catalog or playback, or the contents of native M4B copies beyond existing tag handling.

## I/O & Edge-Case Matrix

| Given | When | Then |
|---|---|---|
| M4B parts with embedded chapters and a profile that cannot accept them | Sync converts the parts with local encoding enabled for the source server | Each chapter has its own playable file in the resolved target format, and the book M3U lists all files by source track then chapter |
| A profile that accepts the M4B source or a server with local encoding disabled | Sync evaluates the source | Existing direct-copy and incompatible-source policies apply, with book playlists for eligible multi-track copies |
| A multi-track book with direct copies or mixed output | Sync completes, including an otherwise unchanged book | The book M3U lists the resident audio files once in numeric track order and expands each split part in place |
| An M4B with no usable embedded chapters | Sync converts it | The ordinary single output retains the narration |
| Missing, unsafe or duplicate chapter titles | Chapter filenames are assigned | Each filename is safe, unique and stable, and chapter order is preserved |
| A chapter write fails or a chapter file disappears | Sync retries or verifies residents | Partial output cannot count as complete, and the next sync can safely repair it |
| A book is removed or drops to one unsplit file | Sync reconciles its folder | Only the playlist recorded as HifiMule-owned is removed |

</frozen-after-approval>

## Code Map

- `hifimule-daemon/src/transcoding/local.rs` and `hifimule-daemon/src/source_audio.rs` provide the native encoder, decoded-frame callback, chapter-capable FFmpeg context, cancellation and output validation.
- `hifimule-daemon/src/sync.rs` handles admission, `construct_desired_file_path`, `StagedTrack`, `encode_and_enqueue`, destination evidence, device writes, repairs, and post-transfer M3U generation.
- `hifimule-daemon/src/device/mod.rs` and `hifimule-daemon/src/device/manifest_codec.rs` persist device metadata. The compressed track columns use a strict v1 schema.
- `hifimule-daemon/src/sync_plan.rs`, `hifimule-daemon/src/device_music_scan.rs`, `hifimule-daemon/src/rpc.rs` and `hifimule-daemon/src/main.rs` cover resident evidence, size reconciliation, manual sync and auto-sync admission.
- `hifimule-daemon/src/rpc/m4b_sync_tests.rs` exercises Audiobookshelf admission and managed transfer using a real two-chapter AAC fixture.

## Tasks & Acceptance

- [x] `hifimule-daemon/src/transcoding/local.rs` and `hifimule-daemon/src/source_audio.rs` — extract validated embedded chapter boundaries and reuse the native encode pipeline for each output within one input decode, with cancellation and a shared output cap.
- [x] `hifimule-daemon/src/sync.rs`, `hifimule-daemon/src/sync_plan.rs`, `hifimule-daemon/src/device/mod.rs`, `hifimule-daemon/src/device/manifest_codec.rs` and `hifimule-daemon/src/device_music_scan.rs` — stage and verify the audio outputs as one source part, persist ordered member paths and summed bytes, and apply the same ownership and recovery checks to each member.
- [x] `hifimule-daemon/src/sync.rs`, `hifimule-daemon/src/rpc.rs` and `hifimule-daemon/src/main.rs` — reconcile book playlists from the current resident snapshot using verified device I/O and admit playlist-only work for existing books.
- [x] `hifimule-daemon/src/rpc/m4b_sync_tests.rs`, `hifimule-daemon/src/sync.rs` and `hifimule-daemon/src/device/manifest_codec.rs` — cover the matrix with real chapter audio converted to MP3 and FLAC, multi-track direct copies, failure/retry and legacy manifests.
- [x] `docs/audiobookshelf-implementation.md` — describe chapter export and ordered book playlists in the sync section.

**Acceptance Criteria**

- Given a mixed-format book with source tracks 2 and 10, when sync finishes, then the device can open the book-named M3U and play every exported file in source order.
- Given an already-synced multi-track book, when sync runs without audio changes, then a missing book playlist is created without downloading audio again.

## Implementation Notes

The native encoder splits at chapter starts after resampling within one decode pass. The device manifest stores the ordered chapter paths and persists write evidence before transfer. Book playlists can be reconciled without a provider for unchanged audio. The M4B, sync and manifest checks passed.

Quick review fixes added durable playlist publication evidence, recovery for repeated chapter interruptions, device-size verification, and portable filename handling. For split parts, the first chapter carries embedded cover art. Books that share a playlist filename receive stable suffixes. The final run passed 9 M4B tests, 160 sync tests, 3 manifest codec tests, 20 local encoding tests, and the MTP path lookup test. Four opt-in benchmark and diagnostic checks were ignored by the harness.

## Plan Change Log

## Review Triage Log

Quick review verified 3 high and 6 medium findings. The implementation pass also caught a chapter ordering edge case.

| Finding | Verdict | Route | Evidence |
|---|---|---|---|
| MTP case variants | High | Patch | The device length lookup matches exact paths, while MTP replacement resolves file names case-insensitively. |
| Owned M3U temporary file | High | Patch | The MSC replacement writer truncates the fixed sibling before moving it over the playlist. |
| Playlist publication checkpoint | Medium | Patch | Publishing before ownership is durable leaves the next run unable to identify the generated bytes after an interruption. |
| Repeated chapter interruption | High | Patch | Recovery discards pending records for known residents, so same-size partial replacements can pass later verification. |
| MTP chapter length | Medium | Patch | The MTP verification flag bypasses the chapter check, but its backend can return success without matching file sizes. |
| Shared folder | Medium | Patch | Reconciliation suppresses all playlists where different provider book IDs share a canonical folder. |
| Repeated embedded cover | Medium | Patch | Per-chapter cover copies multiply one valid attachment beyond the shared staging allowance. |
| Multibyte file names | Medium | Patch | A Unicode scalar limit alone permits UTF-8 components exceeding the filesystem byte limit. |
| Playlist operation status | Medium | Patch | The caller records a reconciliation error as a warning and can report the playlist-only sync as successful. |
| Overpadded chapter number | Low | Patch | A title beginning with `0002` can sort before `01` despite having the right numeric value. |

## Design Notes

Use chapter starts as split points and include audio before the first marker and after the last. Use one staging permit and one progress item for the group. Store chapter ownership in sparse, defaulted manifest metadata to preserve the existing track columns. Publish a completed part only after verification and roll back or retain durable recovery ownership for partial writes. Use the artwork sidecar content-hash pattern to protect user-managed M3Us. Keep book playlist records independent of the basket playlist folder and derive their contents from verified resident paths. Previously converted audio follows existing replacement rules, including Force Sync.

## Verification

- `rtk npm run build:daemon -- test -p hifimule-daemon m4b` exercises M4B copy and chapter conversion to MP3 and FLAC through the real fixture.
- `rtk npm run build:daemon -- test -p hifimule-daemon sync::tests` covers transfer recovery, device ownership and playlist behavior.
- `rtk npm run build:daemon -- test -p hifimule-daemon manifest_codec` verifies legacy storage and new ownership round trips.
