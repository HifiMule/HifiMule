---
baseline_commit: NO_VCS
---

# Story 18.4: Read the iPod iTunesDB in apple mode

Status: ready-for-dev

## Story

As a listener,
I want my iPod's tracks and playlists read through rpodlib in `apple` mode,
so that HifiMule sees the same library the iPod itself shows.

## Acceptance Criteria

1. In `apple` mode the iTunesDB is parsed on device mount via rpodlib.
2. Tracks, the master playlist, Podcasts, smart playlists, and on-the-go playlists are exposed through the existing browse/scan conventions.
3. A missing or unreadable iTunesDB produces a recoverable error with a clear message, not a crash.
4. Rockbox and default modes are unaffected.

## Tasks / Subtasks

- [ ] Add an apple device backend module that opens the iTunesDB through rpodlib on the mounted device.
- [ ] Map parsed tracks/playlists into the existing device scan structures used by the manifest.
- [ ] Add fixture-based tests (redacted iTunesDB samples) covering master/Podcasts/smart/OTG playlists and a corrupt DB.

## Dev Notes

- Depends on Stories 18.1 and 18.3. Read-only in this story: no writes to the iTunesDB yet (that is 18.5).
- rpodlib playlist helpers cover lookup by index/ID/name, smart playlist evaluation, and OTG parsing — prefer those over re-implementing.
