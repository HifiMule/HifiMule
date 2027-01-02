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

- **18.5:** `rpodlib` 2.1.5 wrote playlists that could not be read back: see "Correction of rpodlib". It is needed before
  anything writes to an iPod.
- 18.6: play counts are those in the database; the `Play Counts` file is not merged.

## Review

Medium, one independent reviewer, four findings, all fixed: smart playlists worked out with `rpodlib` lost tracks when a
rule named a playlist not on the iPod, or excluded a text and the field was empty, and chose others when limited by name;
podcast groups and the entries of iTunes before 4.8 were not tested. A gap the reviewer thought unlikely was closed too.

## Correction of rpodlib

Asked by the user. In `dependencies/rpodlib/src/itunesdb.rs`, compared with `itdb_itunesdb.c` of libgpod:

- The track of a playlist entry is written at offset 24, not 20. Before, every entry came back with the same wrong number.
- The playlists are written in the section of type 2 as well, which was empty, and podcasts are grouped by show in type 3.
- The headings of podcast shows are no longer read as members. Members that are no track are not written: their old number
  could be that of another track in the new file.

The three new tests failed before and pass after. All tests of `rpodlib` pass but one,
`compiled_c_caller_exercises_photodb_write_status_and_errors`, which does not find the built library and fails the same way
without the change (cargo 1.101.0; the project asks for 1.95.0). The test helper `written` no longer corrects anything.
HifiMule: 1869 and 29 daemon tests passed, 0 failed. NOT VERIFIED: a database written this way, on a real iPod.
