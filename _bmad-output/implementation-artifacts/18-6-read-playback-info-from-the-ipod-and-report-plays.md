---
baseline_commit: NO_VCS
---

# Story 18.6: Read playback info from the iPod and report plays

Status: ready-for-dev

## Story

As a listener,
I want plays recorded on my iPod to reach my media server when running in `apple` mode,
so that my play history stays consistent between the iPod and the server.

## Acceptance Criteria

1. Play Counts, iTunesStats, and PlayCounts.plist are discovered on the device and merged with libgpod priority rules via rpodlib.
2. Completed plays are reported to the media server without duplicating submissions (existing scrobble tracking reused).
3. Rockbox `.scrobbler.log` behavior is unchanged; default mode remains play-info-free on device.
4. Missing or corrupt play-count files produce a logged warning, not a failed sync.

## Tasks / Subtasks

- [ ] Add play-count discovery/merge through rpodlib in apple mode.
- [ ] Feed merged play/skip deltas into the existing scrobbler submission path (`scrobbler.rs`, FR18/FR19).
- [ ] Fixture tests: merge priority between Play Counts/iTunesStats/PlayCounts.plist, deduplication of reported plays, corrupt-file handling.

## Dev Notes

- Depends on Story 18.4 (apple backend) and reuses Epic 5 scrobbling. Do not alter the Rockbox path.
