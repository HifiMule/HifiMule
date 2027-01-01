---
title: "Story 18.2: Mode picker in device setup"
ticket: "18.2"
status: built
interactive: true
review: medium
baseline_revision: 290276d7d2cac367ece28bc147675948386e07b3
---

# Result: Story 18.2 — Mode picker in device setup

Device setup and device settings have a **Device mode**: Standard, Rockbox, and Apple for iPods only.

## Verification & AC Proof

| ID | Implementation | Executed test | Observed result |
| --- | --- | --- | --- |
| AC1 | `mode()` in `hifimule-cpui/src/screens/device.rs` | `the_apple_mode_is_offered_for_ipods_only`, image `setup.png` | pass |
| AC2 | `mode` in `device_initialize` and `device.update_manifest` | `setup_stores_the_mode_chosen_and_settings_change_it` | pass |
| AC3 | `update_manifest_for_device`, `connectedDevices[].mode` | same, `the_mode_of_a_device_is_shown_and_sent_only_when_changed`, `apple_devices_are_announced_before_and_after_setup_and_may_use_apple_mode` | pass |
| AC4 | `Form.apple`; the daemon refuses it too | `the_apple_mode_is_offered_for_ipods_only`, `setup_stores_the_mode_chosen_and_settings_change_it` | pass |

- Daemon: 1856 tests passed in the main binary and 29 in the other targets, 0 failed.
- Interface: 517 passed, 0 failed; clippy and rustfmt clean. `node --test scripts/tests/*.test.mjs`: 175 passed, 1 skipped.
- The form was looked at in English, and in German with Apple chosen.
- NOT VERIFIED: a real device, Windows and Linux.

## Rulings

- Choosing Rockbox replaces **Maintain database after sync** in device settings - both said the same thing - if wrong,
  show the switch again and separate it from `mode`. Profiles keep the switch: it proposes the mode of a new device.
- `apple` turns the Rockbox ratings off - they come from the Rockbox database - if wrong, change `DeviceMode::apply`.
- An unchanged mode is not sent for a device in use - a stored `apple` must survive a save while the iPod is not
  recognized.

## For later stories

- Sync does not read `mode`: until 18.4 and 18.5, Apple syncs as Standard does, and its music does not appear on the iPod.

## Review

Medium, one independent reviewer, three findings, all fixed:

- Setting up a device while another was selected wrote its mode, Rockbox, thumbnail and folder settings to the selected
  one. This fault was there before.
- Ratings could be stored as on in Apple mode, where their switch is hidden.
- The README described the switch that was replaced.
