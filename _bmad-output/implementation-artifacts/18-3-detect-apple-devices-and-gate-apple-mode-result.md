---
title: "Story 18.3: Detect Apple devices and gate apple mode"
ticket: "18.3"
status: built
interactive: true
review: medium
baseline_revision: db5fc4b3622b9e3b505555d99a1fc05464799d06
---

# Result: Story 18.3 — Detect Apple devices and gate apple mode

`hifimule-daemon/src/device/apple.rs` recognizes iPods through `rpodlib` when a device connects, before and after
setup. `get_daemon_state` gives `isAppleDevice` and `appleModel` for each entry of `connectedDevices` and
`pendingDevices`. This is what Story 18.2 needs.

## Verification & AC Proof

| ID | Implementation | Executed test | Observed result |
| --- | --- | --- | --- |
| AC1 | `detect_apple_device` in `device/apple.rs` | `device::apple::tests` (6 tests) | pass |
| AC2 | `ConnectedDevice.apple`, `UnrecognizedDeviceState.apple`, `get_daemon_state` | `apple_devices_are_announced_before_and_after_setup_and_may_use_apple_mode` | pass |
| AC3 | `update_manifest_checked_result` in `device/mod.rs` | same test, on a device that is not Apple | pass |
| AC4 | `ConnectedDevice::mode`, `apple::recognize` | `a_stored_apple_mode_is_not_used_on_a_device_that_is_not_recognized`, `an_unusable_sysinfo_extended_is_refused_even_beside_a_good_sysinfo` | pass; log wording not asserted |

- Daemon: 1853 tests passed in the main binary and 29 in the other targets, 0 failed.
- `cargo test -p hifimule-cpui --locked`: 0 failed. `node --test scripts/tests/*.test.mjs`: 175 passed, 1 skipped.
- Clippy on the daemon without test targets: no error, nothing on `apple.rs`.
- NOT VERIFIED: a real iPod, and builds on Windows and Linux.

## Rulings

- Approved by the user: without `SysInfoExtended`, a `SysInfo` with a model that `rpodlib` knows is accepted.
- A stored `apple` stays in the manifest when the device is not recognized; the daemon reports `rockbox` or `default` -
  a file that is unreadable once must not erase the choice - if wrong, overwrite it on connection.
- The `rpodlib` submodule uses HTTPS - every cargo command needs it now, and SSH shuts out people without a GitHub key -
  if wrong, restore the address in `.gitmodules`.

## For later stories

- 18.2: check `connected.apple` in the method that sets the mode. The manager accepts `apple` again on a device that
  already stores it.
- 18.4: take the mode from `ConnectedDevice::mode`, not from `manifest.mode`.

## Review

Medium, one independent reviewer, one finding, fixed: the nesting check before the plist reader could be passed with
comments or spaces in tags, and aborted the daemon; it also refused valid files with many empty lists. No findings were
rejected.

## Correction after a real iPod was connected

A restored iPod (USB product 0x1209) was refused: its `SysInfo` is empty and it has no `SysInfoExtended`. Approved by the
user: an `iTunesDB` with the header of a music database and the length it states now identifies an iPod, when `SysInfo`
does not help. The model stays unknown. A damaged `SysInfoExtended` is still refused.

- `a_whole_itunesdb_identifies_an_ipod_whose_sysinfo_says_nothing`: failed before the change, passes after.
- Daemon: 1857 tests passed in the main binary and 29 in the other targets, 0 failed.
- The header of the real `iTunesDB` meets the conditions (244 bytes of header, 12,734 in all, as the file).
- With the iPod connected, the user saw Apple offered in device setup on macOS.
