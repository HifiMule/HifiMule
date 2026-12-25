---
title: "Story 18.1: Persist device mode in the manifest — Result"
ticket: "18.1"
status: built
interactive: false
review: medium
baseline_revision: a13ac255276012cf4cbc53d5d6e6f910cb87bd8e
---

# Result: Story 18.1 — Persist device mode in the manifest

## Summary

Added `DeviceMode` enum (`default` | `rockbox` | `apple`) and a `mode` field on `DeviceManifest` with serde default of `default`. Extended both compressed and legacy manifest codec decode paths to migrate `rockbox.enabled == true` (without an explicit `mode`) to `mode: "rockbox"`. All 168 device tests pass, including 6 new tests covering default, legacy migration (compressed + uncompressed), explicit-mode precedence, full round-trip of all variants, and the apple stub.

## Changed Files

- `hifimule-daemon/src/device/mod.rs` — `DeviceMode` enum + `mode` field on `DeviceManifest`; added `mode: Default::default()` to the explicit initializer at line ~2613.
- `hifimule-daemon/src/device/manifest_codec.rs` — added `mode` to encode destructuring and metadata reconstruction; changed `Stored.manifest` to `serde_json::Value` with legacy migration injected before deserialization; same migration on the uncompressed legacy path.
- `hifimule-daemon/src/device/tests.rs` — 6 new tests.
- `hifimule-daemon/src/rpc.rs` — added `mode: Default::default()` to test fixture initializer.

## Verification

- `cargo test -p hifimule-daemon --bin hifimule-daemon device::` → 168 passed, 1 ignored.
- 13 unrelated failures in `playback::decoder::continuity_tests`, `rpc::tests` (mp3/m4b), and `sync::tests` — confirmed pre-existing on baseline (`git stash` + rerun).

## Acceptance Criteria

1. `DeviceManifest` gains `mode: DeviceMode` serialized as `"default"`, `"rockbox"`, or `"apple"`, defaulting to `default` when absent. — Done.
2. Legacy manifests with `rockbox.enabled == true` and no `mode` decode as `mode: "rockbox"`, with `rockbox.format` and `rockbox.path_prefix` preserved. — Done (both compressed and uncompressed paths).
3. New manifests round-trip the mode through the existing atomic manifest codec, including the compressed path. — Done.
4. Existing manifest tests keep passing unchanged; new tests cover the default, the legacy migration, and the apple rejection path stub. — Done.

## Notes

- Scope: manifest schema only. No sync-engine routing (Stories 18.2–18.3).
- The apple rejection path is a stub — full gating lands in Story 18.3.
