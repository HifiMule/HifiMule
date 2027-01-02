---
title: "Story 18.7: Show covers on the iPod"
ticket: "18.7"
status: built
interactive: true
review: medium
baseline_revision: a6e7b0cd
---

# Result: Story 18.7 — Show covers on the iPod

After a sync in `apple` mode has written the music into the iPod's library, HifiMule asks the servers for the covers and
adds them to `ArtworkDB` in the sizes of the model. Tracks synced before get theirs without being transferred again.
`hifimule-daemon/src/device/apple_covers.rs` decides and writes, `sync/ipod.rs` asks the servers, and
`device/apple_snapshot.rs` also saves `ArtworkDB`.

`rpodlib` needed changes, staged there: it scales images given as pixels itself, where it had needed GdkPixbuf; an
`ArtworkDB` it cannot rewrite no longer stops a write without new covers; its caller can limit how many bytes of images one write compacts; the new `ArtworkDB`
is on the disk before the old images go.

## Verification & AC Proof

| ID | Executed test | Observed result |
| --- | --- | --- |
| AC1 | `covers_are_added_replaced_and_removed`, `an_ipod_that_shares_images_stores_each_cover_once` | pass |
| AC2 | `covers_come_with_the_music_and_to_what_was_synced_before` | pass |
| AC3 | `covers_are_added_replaced_and_removed`, `a_file_transferred_again_keeps_its_cover_and_is_asked_for` | pass |
| AC4 | `covers_come_with_the_music_and_to_what_was_synced_before` | pass |
| AC5 | `a_model_without_covers_is_left_alone_and_an_unknown_one_is_named` | pass |
| AC6 | `covers_of_itunes_stay`, `an_artwork_database_that_cannot_be_kept_whole_is_not_changed` | pass |
| AC7 | `covers_lost_when_the_ipod_left_are_found_and_replaced`, `a_first_list_that_was_cut_off_goes_and_images_taken_away_come_back`, and the 60 interrupted writes below | pass |
| AC8 | `covers_are_written_in_parts_and_stop_when_the_ipod_is_full`, `auto_fill_leaves_room_for_covers` | pass |

- Daemon: 1904 tests passed in the main binary and 29 in the other targets. In the last whole run, one test without an iPod
  (`normal_existing_audio_is_reused_but_force_schedules_replacement`) ran into its limit of 5 s while all groups ran at
  once; it passed 8 of 8 times alone, and its group passed when run again. Script tests: 175 passed, 1 skipped. Clippy: no
  error.
- `rpodlib`: all tests passed except `compiled_c_caller_exercises_photodb_write_status_and_errors`, which needs a library
  that `cargo test` does not build and failed before this story too. With GdkPixbuf configured, two of its tests that share
  a temporary folder disturb each other, as they did before.

### Rehearsal on a copy of the user's iPod, 2 January 2027

Its real library and manifest (109 tracks, 24 albums), with empty stand-ins for the music files and made-up images:

- All 109 tracks got a cover: 10.9 MB of images, written in 1.8 s on the computer's disk in a debug build. A second run
  found nothing to do. libgpod reads all 109, with 24 different images for the 24 albums.
- libgpod gave the same tracks covers in another copy. Its `ArtworkDB` has the same 772 records with the same contents,
  except for ids, sizes of the source images and dates.
- The process was killed at 60 moments, spread over the first 1.1 s of writing in three parts, also after the review. Each time the next run had the
  109 tracks and the 109 right covers.
- With the `ArtworkDB` that another program (iOpenPod) had once left on this iPod, covers are refused and the file stays
  as it is.

VERIFIED BY THE USER on 2027-01-02: covers show on a real iPod (Video, 5th generation) after a sync.

NOT VERIFIED: the speed on a real iPod; other models; Windows and Linux.

## Rulings

- The music is written first and the covers after it, so a sync writes the library at least twice - if wrong, syncs with
  new music take longer than needed.
- An `ArtworkDB` that `rpodlib` does not write again byte for byte is left alone, also when it has no cover of a track that
  is still there - if wrong, an iPod used with another program stays without covers until it is restored.
- A cover that failed is asked for by the next sync, but does not start one - if wrong, such tracks wait for other music.

## Review

An independent reading found nine points. Fixed, with tests where marked (T):

- The space reserved to close gaps between images could stop a full iPod from taking new music. Nothing is reserved any
  more: gaps are closed only when there is room.
- A first `ArtworkDB` that was cut off stayed and blocked covers for good (T), and recovery could delete images of other
  programs that had been set aside (T).
- A failed write (T) and a second entry for the same file (T) started a sync at each connection.
- The size of a part was counted too low when albums share a picture (T).
- A server that stopped answering was given up only after failures of 30 s. Now after three in a row of 2 s or more.
- Trouble with the record of covers could fail the music.

Left as they are: the downloaded pictures of one sync stay in memory until its end, scaled down to the size of the iPod's
largest image; items of old manifests that name no server are asked of the sync's first server, as for folder images.
