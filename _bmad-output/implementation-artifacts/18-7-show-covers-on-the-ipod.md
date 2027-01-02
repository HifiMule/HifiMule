---
baseline_commit: a6e7b0cd
---

# Story 18.7: Show covers on the iPod

Status: review

## Story

As a portable-listening user,
I want the covers of my music, audiobooks and podcasts on my iPod in `apple` mode,
so that it shows them while I browse and play, as after a sync with iTunes.

## Acceptance Criteria

1. At the end of a sync, each track of HifiMule gets the cover its server has for it, in the sizes the iPod's model uses.
2. Tracks that were synced before get their covers at the next sync, without being transferred again, also by auto-sync and
   when there is nothing else to do.
3. When a track is transferred again, its cover and those of its album are asked for again: a new one replaces the old
   one, and one the server no longer has is removed. If nothing differs, nothing is written. Covers of removed tracks go.
4. A cover never makes a sync of music fail: the library is written with the music first. What is missing is a warning or a
   line in the log, and is tried again by the next sync.
5. An iPod whose model is unknown gets its music without covers, and the sync says why. One without a color screen gets
   none, and nothing is said.
6. Covers of other programs are kept. Where the existing `ArtworkDB` cannot be kept whole, it is not changed.
7. Pulling out the iPod during a write leaves a library that the next sync can use and complete.
8. Covers take a bounded amount of memory, and auto-fill leaves room for them.

## Tasks / Subtasks

- [x] `rpodlib`: scale images given as pixels without GdkPixbuf; let tracks share them; do not fail a write without new
      covers over an `ArtworkDB` that cannot be written.
- [x] `device/apple_covers.rs`: which tracks need a cover, which covers they have, writing in parts.
- [x] `device/apple_snapshot.rs`: save and restore `ArtworkDB`.
- [x] `sync/ipod.rs`: fetch covers after the music is in the library; `rpc.rs`: the servers of synced items.
- [x] Documentation: `docs/data-models-hifimule-daemon.md`.
- [x] Rehearsal on a copy of the iPod's library.

## Dev Notes

- `rpodlib` decodes and scales only with GdkPixbuf, found through two environment variables. That library cannot be
  expected on macOS or Windows, so HifiMule decodes with its own code and hands over pixels.
- What was given to each file is in `iTunes/hifimule-covers`, not in the manifest: it describes the library beside it,
  disappears with it when the iPod is restored, and older versions refuse unknown fields in the manifest.
- Reuse `sync/covers.rs` (one request per album) and `covers/picture.rs`.
