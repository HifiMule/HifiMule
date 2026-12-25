---
title: Sprint Change Proposal — iPod Support (Apple device mode)
date: 2026-12-25
status: approved
mode: batch
scope: major
source: ad-hoc design session (device mode axis: default / rockbox / apple)
---

# Sprint Change Proposal — iPod Support (Apple device mode)

## 1. Issue Summary

HifiMule currently treats every mass-storage DAP as a plain folder target (file copy + `.m3u` playlists) or, when the Rockbox toggle is enabled, as a Rockbox device (tag database `database_idx.tcd` + `.scrobbler.log`). Native Apple iPods are not supported: their on-device format (iTunesDB, Play Counts / iTunesStats, ArtworkDB) is Apple-specific and requires the vendored `rpodlib` library (`dependencies/rpodlib`) to read and write.

The desired outcome is a per-device **mode** recorded in the `.hifimule.json` manifest, chosen once at device setup and applied automatically on every subsequent connection:

| Mode | Files | Playlists | Tag database | Playback info on device |
| --- | --- | --- | --- | --- |
| `default` | copied as-is | `.m3u` files | none | none |
| `rockbox` | copied as-is | in tag DB | `database_idx.tcd` | `.scrobbler.log` |
| `apple` | via iTunesDB paths | in iTunesDB | iTunesDB (rpodlib) | Play Counts / iTunesStats (rpodlib) |

Constraint: `apple` may only be selected for a recognized Apple device.

## 2. Impact Analysis

### Epic and story impact

No delivered epic or approved story is invalidated. Epic 18 is additive.

| Artifact | Impact |
| --- | --- |
| Epic 1/2 | Device detection gains Apple-hardware recognition (rpodlib `SysInfoExtended` / `Itdb_IpodInfo`); manifest gains the `mode` field. |
| Epic 4 | Sync engine routes on `manifest.mode`; `rockbox` and `default` paths are unchanged, `apple` adds a rpodlib-backed backend. |
| Epic 5 | Scrobbling stays Rockbox `.scrobbler.log` based; apple mode reads Play Counts / iTunesStats instead. |
| Epic 10 | Device setup UI gains a mode picker (default / rockbox / apple), apple option gated on Apple-device detection. |
| `device-profiles.json` | The `defaultRockbox` coupling is replaced by the explicit `mode` field; transcoding profiles remain the encoding axis, with defaults suggested per (mode, model capabilities). |

### Manifest impact (back-compat)

- New `DeviceManifest.mode` field, serde default `"default"`.
- Migration on decode: legacy `rockbox.enabled == true` with no `mode` decodes as `mode: "rockbox"`; `rockbox.format` / `path_prefix` remain the rockbox-mode config block.
- Validation: `mode: "apple"` is rejected unless the device is recognized as Apple hardware.

### PRD impact

Add expansion requirements after FR87:

```text
FR88: During device setup the user selects a device mode — default, rockbox, or apple.
The selection is stored in the device manifest (`mode`) and applied automatically on
subsequent connections of the same device.

FR89: The apple mode is offered only for recognized Apple devices and is rejected for
non-Apple devices. Detection uses the Apple on-device control structures (iPod_Control /
SysInfoExtended) via rpodlib.

FR90: In apple mode the system reads and writes the device iTunesDB (tracks, playlists)
via rpodlib, storing media through iTunesDB path conversion instead of plain folder copy.

FR91: In apple mode the system reads playback information from the device (Play Counts,
iTunesStats, PlayCounts.plist) via rpodlib and reports completed plays to the media
server, without duplicating submissions.
```

### Architecture impact

Three orthogonal axes, no longer conflated:

- **Transport** — `DeviceClass::Msc` / `Mtp` (unchanged; apple mode operates on the mounted MSC filesystem, not MTP).
- **Mode** — new `manifest.mode` selects the device backend: `default` (plain files + M3U), `rockbox` (`rockbox.rs`), `apple` (new rpodlib backend).
- **Encoding** — `transcoding_profile_id` / `device-profiles.json` (unchanged), with per-(mode, model) profile suggestions. Apple mode offers ALAC/AAC profiles filtered by the model capabilities reported by rpodlib; e.g. iPod Classic 5th gen supports ALAC, iPod Nano 1st gen does not.

## 3. Proposed Stories (Epic 18)

| Story | Content |
| --- | --- |
| 18.1 | Add `mode` to `DeviceManifest` with serde default and legacy `rockbox.enabled` migration |
| 18.2 | Setup UI mode picker (default / rockbox / apple), persisted to the manifest |
| 18.3 | Apple-device detection via rpodlib (SysInfoExtended / Itdb_IpodInfo) + manifest validation that apple requires an Apple device |
| 18.4 | Apple backend: parse iTunesDB on mount — tracks, playlists (master, Podcasts, smart, on-the-go) |
| 18.5 | Apple backend: sync media via iTunesDB path conversion and copy/finalize, with transferred-state tracking |
| 18.6 | Apple backend: read Play Counts / iTunesStats / PlayCounts.plist, merge with libgpod priority rules, report plays to the server |

**Dependencies:** Epic 1/2 (device detection, manifest), Epic 4 (sync engine), Epic 10 (device setup UI).

**Out of scope:** MTP transport for iPods (apple mode uses the MSC mount), ArtworkDB/artwork sync in the initial slice, any change to rockbox-mode behavior.
