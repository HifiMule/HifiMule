---
title: 'Admit local Audiobookshelf conversion in sync preview'
type: bugfix
ticket: ''
created: '2026-11-30'
status: built
baseline_revision: 'a24b968d4e5231569fef78b08d46b9dd5868f1ac'
route: oneshot
route_source: pinned
risk: low
review: quick
review_source: pinned
lenses_ran: [quick]
review_loop_iteration: 0
context: []
---

<frozen-after-approval reason="human-owned intent">

## Intent

Sync preview currently discards verified Audiobookshelf M4B sources when a device cannot copy the original, even when a supported MP3 target and source-server local encoding are configured. Admit a verified direct source for local conversion using the same device profile and source-server policy as transfer. Preserve direct copy and reasons for sources that remain blocked.

</frozen-after-approval>

## Implementation Notes

The preview and transfer already share direct format rules. Extend the preview's admission decision with the existing local encoder and the stored encoding choice. Reuse the real Audiobookshelf M4B fixture to exercise both enabled and disabled modes.

The real M4B fixture now goes through preview before transfer, including Generic MP3 Player with local encoding enabled and disabled. The M4B and podcast/MP3 copy checks passed.

## Plan Change Log

## Review Triage Log

- Medium, fixed. Preview uses the encoded target for capacity estimates after local admission. The Generic MP3 test checks the reservation exceeds the fixture's source size.
- Medium, fixed. Transfer resolves verified Audiobookshelf media before deciding whether it needs a conversion target. The direct-only MP3 test runs with local encoding enabled.
- Medium, fixed. The M4B test stores opposite choices for the selected server and the source server, then uses the shared policy lookup for preview and transfer.

## Verification

- `rtk npm run build:daemon -- test -p hifimule-daemon m4b` covers preview admission and managed conversion.
- `rtk npm run build:daemon -- test -p hifimule-daemon podcast_preflight` covers direct-copy reason preservation.
