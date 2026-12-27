# HifiMule CPUI interface — Architecture

**Part:** `hifimule-cpui`

`hifimule-cpui` is the desktop interface that HifiMule packages. It is a native Rust program drawn by
[CPUI](https://github.com/DEEIX-AI/cpui) on the processor: no web view, no JavaScript. It replaces
[`hifimule-ui`](./architecture-hifimule-ui.md), which stays in the repository until its removal is decided.

## Structure

| Folder of `hifimule-cpui/src` | Role |
| --- | --- |
| `shell/` | Finds or starts the daemon, holds the one-window-per-profile lock, reads the settings of the system |
| `client/` | Authenticated JSON-RPC and artwork requests to the daemon, on worker threads |
| `state/` | Logic without a window: basket, playback, auto-fill, sync, profiles. Most tests are here |
| `app/` | Turns what the user does and what the daemon answers into changes of state |
| `screens/` | One file per screen or dialog |
| `widgets/` | Thin wrappers over CPUI, so that a change in CPUI touches few files |
| `text.rs` | Words, dates and numbers, from the shared `hifimule-i18n` catalog |

Requests run on worker threads. Answers come back through a mailbox that wakes the window, so the window
never waits for the daemon.

## Daemon

The daemon keeps every decision about servers, playback, devices and sync. `hifimule-lifecycle` gives both
programs the same rules for ownership, discovery and activation; see
[Lifecycle Architecture](./architecture-hifimule-lifecycle.md). The interface looks for `hifimule-daemon`
beside itself, which is where the packages install it.

The packaged program is named `hifimule-ui`, as in earlier versions, so that shortcuts, login entries and
upgrades keep working.

## Local state

The basket, pending snapshot saves and similar interface state are files in the HifiMule data folder.
The web view storage of version 0.23 and earlier is not read. See
[Upgrading from 0.23](./deployment-guide.md#upgrading-from-023-or-earlier).

## Tests

`cargo test -p hifimule-cpui` needs no daemon and no display: `cpui-test` clicks and types by role and
name, a fake client answers, and reference images live in `hifimule-cpui/tests/snapshots`.
`hifimule-cpui/examples/fake_daemon.rs` serves a large made-up library for speed measurements.
