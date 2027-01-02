---
title: "Story 18.6: Read playback info from the iPod and report plays"
ticket: "18.6"
status: built
interactive: true
review: medium
baseline_revision: e936cc1d
---

# Result: Story 18.6 — Read playback info from the iPod and report plays

When a registered iPod in `apple` mode connects, the songs played on it are reported to their servers, each play once.
`hifimule-daemon/src/device/apple_plays.rs` reads the plays through `rpodlib`, and `ipod_plays.rs` queues and sends them.
How it works: `docs/data-models-hifimule-daemon.md`, "Plays on an iPod".

## Verification & AC Proof

| ID | Executed test | Observed result |
| --- | --- | --- |
| AC1 | `the_files_of_plays_have_their_order_and_a_damaged_one_is_reported`, `plays_of_songs_of_hifimule_are_added_up`, `plays_in_a_plist_are_added_to_the_library_once` | pass |
| AC2 | `each_play_is_taken_over_once`, `a_sync_that_adds_plays_to_the_library_changes_nothing`, `another_computer_and_a_lost_record_do_not_repeat_plays`, `two_connections_at_once_send_a_play_once`, `a_play_whose_fate_is_unknown_is_not_repeated` | pass |
| AC3 | the existing tests of `scrobbler.rs`, whose logic is unchanged | pass |
| AC4 | `damaged_counts_are_told_and_neither_lose_nor_repeat_plays` | pass |

Daemon: 1923 tests passed in the main binary and 29 in the other targets. Script tests: 175 passed, 1 skipped. Clippy: no error.
The interface is unchanged and its tests were not run.

Rehearsal on a copy of the user's iPod, 2 January 2027: its library, manifest (109 items, 100 of them songs) and, for the plays, a
made-up `Play Counts` with one play each. 100 plays were taken over; none when connected again; none after a sync that
removed a song and wrote the library; 99 after one more play each. This was before the corrections after the review.

VERIFIED BY THE USER on 2027-01-02: songs played on a real iPod (Video, 5th generation) show up on the server.

NOT VERIFIED: other models; Windows and Linux.

## Rulings

- Only music is reported. The user's iPod counted an episode as played at 25 seconds - if wrong, finished podcasts and
  audiobooks have to be marked on the server by hand.
- When it is not known whether the server counted a play, it is not sent again - if wrong, a play is missing. This also
  happens when a Subsonic server refuses a play with an API error other than a login or a missing song.
- Existing scrobble tracking cannot tell several plays of a song apart, because the iPod gives the time of the last one
  only. So totals are compared, and `scrobble_history` records what was sent.
- All plays since HifiMule put a song on the iPod are reported at the first connection.

## Review

An independent reading found seven points. Fixed, with tests where marked (T):

- A "not found" from a proxy or a server without its disk deleted plays at once (T).
- A song that always failed could hold up all later ones (T).
- Plays were not counted after a write that was cut off, before a sync could remove the songs (T).
- `PlayCounts.plist` stayed after a sync and its plays were added again each time (T).
- Quitting waited for the whole queue (T).
- Answers 502 and 524 count as doubtful too.

Left as it is, and logged: after damaged counts and a sync that writes the library, plays up to the next connection are missed.
