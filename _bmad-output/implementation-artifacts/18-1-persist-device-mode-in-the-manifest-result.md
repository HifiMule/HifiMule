---
title: "Story 18.1: Persist device mode in the manifest"
ticket: "18.1"
status: built
interactive: true
review: medium
baseline_revision: 562ea9b6fc2f39f623da2c3629f74b033e538632
---

# Result: Story 18.1 — Persist device mode in the manifest

`DeviceManifest` carries `mode` (`default`, `rockbox`, `apple`). A stored manifest without `mode` takes it from
`rockbox.enabled`. This replaces the version of 2026-12-25 (562ea9b6), after a merge of `main` (be11b144).

Changed since that version:

- The codec reads the typed manifest and a one-field probe, instead of editing a generic JSON value. The migration of
  uncompressed manifests is gone, because `main` no longer reads them.
- `polling_metadata()` includes `mode`. Before, the compact `get_daemon_state` always reported `default`.
- `device_initialize` and `device.update_manifest` store `mode` together with the Rockbox switch. Before, they stored
  `default` for a device with Rockbox on, and the migration could not correct it.

## Verification & AC Proof

| ID | Implementation | Executed test | Observed result |
| --- | --- | --- | --- |
| AC1 | `DeviceMode`, `DeviceManifest.mode` in `hifimule-daemon/src/device/mod.rs` | `a_stored_mode_round_trips_and_wins_over_the_rockbox_switch`, `manifests_without_a_mode_take_it_from_the_rockbox_switch` | pass |
| AC2 | `decode_with_limit` in `hifimule-daemon/src/device/manifest_codec.rs` | `manifests_without_a_mode_take_it_from_the_rockbox_switch` | pass; format and prefix kept |
| AC3 | `encode_with_compressed_limit`, `decode_with_limit` | `a_stored_mode_round_trips_and_wins_over_the_rockbox_switch` | pass |
| AC4 | no refusal of `apple` yet; unknown modes are refused | `unknown_modes_are_refused`, all daemon tests | pass |
| Mode follows the switch | `DeviceManifest::set_rockbox` | `device_initialize_stores_the_mode_of_the_rockbox_switch`, `device_update_manifest_rpc_persists_metadata_and_folder_changes` | failed before the fix, pass after |
| Mode in compact state | `polling_metadata` | `compact_daemon_state_preserves_metadata_and_capacity_without_track_records` | failed before the fix, pass after |

- Daemon: 1845 tests passed in the main binary and 29 in the other targets, 0 failed, 19 ignored.
- `node --test scripts/tests/*.test.mjs`: 175 passed, 1 skipped, 0 failed.
- Clippy on the daemon fails on two errors in files equal to `main`: `src/device_io.rs:1104` and
  `tests/mediacheck_cli.rs:410`. It reports nothing on the changed lines.
- NOT VERIFIED: a running daemon with a real device. `hifimule-cpui` tests were not run; its code equals `main`.

## Rulings

- `mode` follows the Rockbox switch until Story 18.2 - otherwise the two disagree for good once a mode is stored - if
  wrong, remove `set_rockbox`.
- Only `rockbox.enabled` selects `rockbox`, not `importRatings` alone - the story names only `enabled` - if wrong,
  ratings-only devices need a migration in Story 18.2.

## Review

Medium, one independent reviewer, no findings. No findings were rejected.
