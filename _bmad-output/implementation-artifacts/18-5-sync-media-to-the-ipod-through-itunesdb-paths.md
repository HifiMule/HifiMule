---
baseline_commit: NO_VCS
---

# Story 18.5: Sync media to the iPod through iTunesDB paths

Status: ready-for-dev

## Story

As a portable-listening user,
I want music synced to my iPod in `apple` mode via iTunesDB path conversion,
so that files land where the iPod expects them and the iTunesDB stays consistent.

## Acceptance Criteria

1. In `apple` mode, media is copied/finalized through rpodlib using iTunesDB path conversion (colon-separated `ipod_path` to resolved on-device filenames).
2. Transferred-state is tracked in the iTunesDB, with pending-track counting matching libgpod behavior.
3. Interrupted syncs resume without restarting from scratch, as in other modes.
4. Unmanaged user files remain protected; managed-path reconciliation works as in default mode.
5. The `.hifimule.json` manifest records apple-mode synced items distinctly from default-mode items.

## Tasks / Subtasks

- [ ] Route the sync engine on `manifest.mode == apple` to the rpodlib backend in `sync.rs`.
- [ ] Implement add/delete/id-change transfers through rpodlib copy/finalize and iTunesDB updates.
- [ ] Persist manifest state after sync and handle dirty/interrupted markers in apple mode.
- [ ] Fixture tests: transfer, resume after interruption, unmanaged-file protection.

## Dev Notes

- Depends on Stories 18.1, 18.3, 18.4. Reuse the existing sync plan/delta machinery; only the device-side write path changes.
- Encoding still comes from `transcoding_profile_id`; apple mode only changes where/how files are written.
