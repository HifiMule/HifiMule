---
title: "Story 18.4: Read the iPod iTunesDB in apple mode"
ticket: "18.4"
status: built
interactive: true
review: medium
baseline_revision: 20eef7af
---

# Result: Story 18.4 — Read the iPod iTunesDB in apple mode

`hifimule-daemon/src/device/apple_library.rs` reads the tracks and playlists of an iPod through `rpodlib` when it is
mounted in `apple` mode, and again when asked after the file changed. `device.library.listTracks`, `.listPlaylists` and
`.getPlaylist` give them in the shapes of `browse`. Nothing is written to the iPod. The interface does not show them yet.

## Verification & AC Proof

| ID | Executed test | Observed result |
| --- | --- | --- |
| AC1 | `the_library_is_read_on_mount_in_apple_mode_only_and_an_unusable_one_does_not_stop_it` | pass |
| AC2 | `tracks_and_every_kind_of_playlist_are_read`, `podcasts_grouped_by_show_are_read_without_their_groups`, `an_ipod_in_apple_mode_shows_its_library` | pass |
| AC3 | `damage_anywhere_gives_an_error_or_every_track`, `a_database_that_cannot_be_used_says_why`, `an_ipod_in_apple_mode_shows_its_library` | pass |
| AC4 | the first and last tests above, in `rockbox` and `default` modes | pass |

- Daemon: 1869 tests passed in the main binary and 29 in the other targets, 0 failed. Script tests: 175 passed, 1 skipped.
- Clippy on the daemon without test targets: no error.
- The `iTunesDB` of a real iPod (14,478 bytes, written by iTunes or Finder) was read in 16 ms in a debug build, and its
  checksum did not change. It holds the master playlist and no track. This was before the changes after review, which do
  not concern such a file.
- NOT VERIFIED: a real iPod with music, podcasts or On-The-Go playlists, `iTunesCDB` from a real device, builds on Windows
  and Linux.

## Rulings

- The structure is checked before `rpodlib` parses it: a wrong count ends the daemon or hides tracks - if wrong, a valid
  file with an unexpected layout is refused whole.
- Test databases are written by `rpodlib`, not taken from an iPod: no personal data in the repository.
- Smart playlists keep the tracks iTunes stored, although the story prefers evaluating them with `rpodlib`: see Review.
- Tracks are not matched with the server or added to the manifest: until 18.5, sync would treat these files as its own and
  could delete them behind the database.

## For later stories

- **18.5, blocking:** `rpodlib` 2.1.5 writes the track of a playlist entry (`mhip`) at offset 20, where its own reader and
  the format have it at 24, so playlists come back empty. It also writes the playlist section of type 2 empty, which older
  firmware may use. Correct `write_playlist_mhsd` before anything writes to an iPod. The test helper `written` works around
  the first.
- 18.6: play counts are those in the database; the `Play Counts` file is not merged.

## Review

Medium, one independent reviewer, four findings, all fixed: smart playlists worked out with `rpodlib` lost tracks when a
rule named a playlist not on the iPod, or excluded a text and the field was empty, and chose others when limited by name;
podcast groups and the entries of iTunes before 4.8 were not tested. A gap the reviewer thought unlikely was closed too.
