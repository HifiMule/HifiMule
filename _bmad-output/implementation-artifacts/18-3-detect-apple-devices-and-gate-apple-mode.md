---
baseline_commit: NO_VCS
---

# Story 18.3: Detect Apple devices and gate apple mode

Status: ready-for-dev

## Story

As a user,
I want `apple` mode to be available only on a recognized Apple device,
so that I cannot select a mode the device cannot support.

## Acceptance Criteria

1. Apple detection uses rpodlib: presence of the `iPod_Control` directory, parseable `SysInfoExtended`, and `Itdb_IpodInfo` model lookup.
2. The detected Apple capability (and model, when available) is exposed to the daemon's device record and the setup UI.
3. Manifest validation rejects `mode: "apple"` on non-Apple devices.
4. Detection failure on a connected device falls back to non-apple modes with a clear, logged explanation — never a crash or a silent wrong mode.

## Tasks / Subtasks

- [ ] Wire `rpodlib` into `hifimule-daemon` (workspace dependency on `dependencies/rpodlib`).
- [ ] Implement `detect_apple_device(root) -> Option<AppleDeviceInfo>` using rpodlib SysInfoExtended / Itdb_IpodInfo.
- [ ] Expose the capability flag through device discovery and the RPC surface used by Story 18.2.
- [ ] Add manifest validation rejecting `mode: "apple"` when the device is not Apple.
- [ ] Unit tests with fixture directory trees (iPod_Control present/absent, corrupt SysInfoExtended).

## Dev Notes

- rpodlib is already vendored at `dependencies/rpodlib` (CHANGELOG-0.23.0); this story adds the workspace wiring, not a new submodule.
- Keep detection read-only; no iTunesDB writes in this story.
