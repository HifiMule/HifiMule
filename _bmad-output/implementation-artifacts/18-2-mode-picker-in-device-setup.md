---
baseline_commit: NO_VCS
---

# Story 18.2: Mode picker in device setup

Status: ready-for-dev

## Story

As a portable-listening user,
I want to choose between `default`, `rockbox`, and `apple` mode when setting up my device,
so that the device is synced the way its firmware expects without reconfiguring it every time.

## Acceptance Criteria

1. The device setup UI offers the three modes (default / rockbox / apple).
2. The selection is written to the manifest `mode` field via the existing device-config RPC path.
3. On reconnect, the stored mode is read from the manifest and applied automatically; changing the mode in setup updates the manifest atomically.
4. The apple option is hidden for non-Apple devices (detection itself lands in Story 18.3; this story consumes an `isAppleDevice` capability flag).

## Tasks / Subtasks

- [ ] Add the mode selector to the device setup UI, bound to the manifest `mode` field.
- [ ] Extend the device-config RPC to accept and validate a mode change.
- [ ] Gate the apple option on the Apple-device capability flag; show default/rockbox otherwise.

## Dev Notes

- Depends on Story 18.1 (manifest field). Consumes Story 18.3's detection flag; do not implement detection here.
- Profile defaults (`device-profiles.json`) stay the encoding axis; this story only picks the mode.
