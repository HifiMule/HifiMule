---
title: "Story 18.5: Sync media to the iPod through iTunesDB paths"
ticket: "18.5"
status: built
interactive: true
review: medium
baseline_revision: 369b1d51
---

# Result: Story 18.5 — Sync media to the iPod through iTunesDB paths

In `apple` mode, a sync writes its files below `iPod_Control/Music/Fnn` and lists them in the iPod's `iTunesDB` through
`rpodlib`, with playlists, podcasts and audiobooks. `hifimule-daemon/src/device/apple_sync.rs` does the work on the
database, `device/apple_snapshot.rs` undoes a write that was cut off, and `sync/ipod.rs` connects them to the end of a
sync. The device form picks the new profile "Apple iPod" with the mode and hides what an iPod does not use.

## Verification & AC Proof

| ID | Executed test | Observed result |
| --- | --- | --- |
| AC1 | `music_goes_where_the_ipod_finds_it_and_modes_can_be_changed`, `files_are_listed_with_what_they_are_and_the_rest_is_kept` | pass |
| AC2 | `files_are_listed_with_what_they_are_and_the_rest_is_kept`, `nothing_is_written_when_nothing_changed` | pass |
| AC3 | `a_sync_that_was_cut_off_is_completed`, `a_write_that_was_cut_off_is_undone_by_the_next_sync`, `a_cut_off_change_of_several_files_is_undone_or_told` | pass |
| AC4 | `files_of_itunes_are_neither_taken_over_nor_offered_for_removal`, `a_file_that_left_takes_its_entry_along_and_one_of_itunes_does_not` | pass |
| AC5 | `music_goes_where_the_ipod_finds_it_and_modes_can_be_changed`, `names_are_short_stable_and_recognized` | pass |

- Daemon: 1891 tests passed in the main binary and 29 in the other targets, 0 failed. Interface: 518 passed. Script tests:
  175 passed, 1 skipped. Clippy: no error in the daemon, no warning in the interface.
- A database of 20,000 tracks (22 MB) on the computer's own disk, in a debug build: 0.12 s to open and check, 0.92 s to
  add 200 files and write.
- All of this ran on temporary folders with databases written by `rpodlib`; the trial below is on a real iPod. NOT
  VERIFIED: models that need a signature beyond the one test of an iPod classic, models with SQLite databases
  (Nano 5G and later) in a whole write, Windows and Linux.

### Trial on a real iPod, 2 January 2027

A restored iPod (`iTunesDB` unsigned, no track), asked for by the user, with its library backed up first. Five sounds
(MP3, AAC, Apple Lossless, an audiobook, a podcast) and a playlist were written in 0.55 s for the library. Read back, the
sounds are identical, every entry is there, and the iPod's name and its five built-in lists are kept. This used the
daemon's file writes and `Session`, not the whole sync engine, to leave no manifest beside the user's running HifiMule.
**They did not play.** By its play counts, the iPod (5th generation) went through the three songs within one second. After
another program had written the library again, the same files at the same paths played for about their length. So the
fault was in the library.

**Cause:** `rpodlib` did not write all records as libgpod and iTunes do. Each text, so also the path of a file, had 0
instead of 1 where its encoding is named. This is the likely cause, but it was not tried alone. The positions of playlist
entries and the section headers were shorter too, two sections lacked their empty list, and the view settings of playlists
(type 100) and the sorting indexes of the main playlist (types 52 and 53) were missing.

**Fixed in `rpodlib`**, staged there, with four new tests. libgpod itself opened a library written by the corrected version
(a copy of the iPod's, with nine tracks) and wrote it again: the compared records are the same except for the ids each
program makes up, the file type field of five tracks whose type names the other program had changed, and composer ids.
The indexes add 2.4 s in a debug build to writing 20,000 tracks (0.3 s before, 2.7 s now), so the 0.92 s above is too low.

**Confirmed on the iPod:** three more songs (MP3, AAC, Apple Lossless) and a playlist were added to the library that the
other program had written. The corrected version wrote the whole library again, and the user reports that they all play.
The user then ran a whole sync from HifiMule on the emptied iPod: an artist with several albums, a playlist, an audiobook
and a podcast (109 tracks in its library). All play. No covers are shown, as `ArtworkDB` is not written (see the rulings).
Not tried: a large library and other models.

## Rulings

- Files go through the existing verified atomic write and `rpodlib` finalizes their entries, instead of its copy function:
  the checks, resuming and protection of the other modes stay - if wrong, a transfer differs from libgpod's in how the
  bytes get there, not in where.
- AC5 is met by the path and name of an item, and by `itunesdb:` before the id of a playlist, not by a new field: older
  versions refuse unknown fields - if the criterion meant a field, one has to be added.
- Nothing is transferred when the database cannot be read, or cannot be signed for the model - if wrong, an iPod that
  would have worked is refused with a reason.
- Entries and files of other programs are never changed. An entry without a file is removed only if HifiMule made it.
- `.mp4` becomes `.m4a`, since iPods take the former for video.
- The profile "Apple iPod" is an addition to the story: with files copied as they are, FLAC would arrive and not play.

## For later stories

- 18.6: the iPod's `Play Counts` are merged into the database and renamed to `.bak` by a sync that changes it. Plays have
  to be reported before that, or read from the database.
- Covers are not shown by the iPod: `ArtworkDB` is outside this epic.

## Review

Medium, one independent reviewer, ten findings, all fixed: a database replaced before the new one was on the disk; a
cut-off write that blocked later iPods for good; auto-fill that left no space for the database; entries forgotten when
leaving the mode; auto-sync that did not repair an iPod with nothing selected; folders counted differently after a first
sync; too small a reserve for compressed databases; a change of mode not announced as moving files; empty folders of the
iPod removed; an unreadable On-The-Go playlist deleted. The fixes were tested, but not reviewed again.
