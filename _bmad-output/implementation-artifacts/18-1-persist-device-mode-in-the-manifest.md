---
baseline_commit: NO_VCS
---

# Story 18.1: Persist device mode in the manifest

Status: ready-for-dev

## Story

As a developer,
I want the device manifest to carry a `mode` field (`default` | `rockbox` | `apple`) with a serde default of `default` and a migration that decodes legacy `rockbox.enabled == true` as `mode: "rockbox"`,
so that the selected mode is recorded once and applied automatically on every subsequent connection.

## Acceptance Criteria

1. `DeviceManifest` gains `mode: DeviceMode` serialized as `"default"`, `"rockbox"`, or `"apple"`, defaulting to `default` when absent.
2. Legacy manifests with `rockbox.enabled == true` and no `mode` decode as `mode: "rockbox"`, with `rockbox.format` and `rockbox.path_prefix` preserved.
3. New manifests round-trip the mode through the existing atomic manifest codec (`manifest_codec.rs`), including the compressed path.
4. Existing manifest tests keep passing unchanged in behavior; new tests cover the default, the legacy migration, and the apple rejection path stub (full gating lands in Story 18.3).

## Tasks / Subtasks

- [ ] Add `DeviceMode` enum (serde, camelCase/lowercase) and the `mode` field on `DeviceManifest` in `hifimule-daemon/src/device/mod.rs`.
- [ ] Extend `manifest_codec.rs` decode to apply the legacy `rockbox.enabled` → `mode` migration before deserialization completes.
- [ ] Add codec round-trip and migration tests in `device/tests.rs`.

## Dev Notes

- Scope: manifest schema only. No sync-engine routing yet — that is Stories 18.2–18.3.
- Precedence: the approved sprint-change-proposal-2026-12-25-ipod-support.md and the Epic 18 text in `epics.md` are authoritative.
