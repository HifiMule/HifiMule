# HifiMule interface — Architecture

**Part:** `hifimule-cpui` | **Last Updated:** 2027-01-01 | **Workspace version:** 0.23.0

`hifimule-cpui` is the desktop interface of HifiMule. It is a native Rust program drawn by
[CPUI](https://github.com/DEEIX-AI/cpui) on the processor: no web view, no JavaScript, no graphics driver
needed. Version 0.23.0 was the last one with the former Tauri interface, `hifimule-ui`; its source is in
the git history up to tag `v0.23.0`.

## Structure

| Folder of `hifimule-cpui/src` | Role |
| --- | --- |
| `shell/` | Finds or starts the daemon, holds the one-window-per-profile lock, reads the settings of the system |
| `client/` | Authenticated JSON-RPC and artwork requests to the daemon |
| `daemon.rs` | The `Daemon` trait: everything the interface needs from outside. Tests replace it |
| `state/` | Logic without a window or a network: basket, playback, auto-fill, sync, profiles |
| `app.rs`, `app/` | The application: `Message`s from the workers and `Action`s of the user change the state |
| `screens/` | One file per screen or dialog. Each draws state and says what the user asked for |
| `widgets/` | Pieces shared by the screens, mostly wrappers over CPUI |
| `images.rs` | Artwork: a bounded download queue and a cache limited to 64 MB of pixels |
| `mailbox.rs` | Carries results from worker threads to the window and wakes it |
| `text.rs`, `theme.rs` | Words, dates and numbers from the `hifimule-i18n` catalog; colours and sizes |

The files are listed in the [component inventory](./component-inventory-hifimule-cpui.md).

## One frame

CPUI is an immediate-mode toolkit: `HifiMule::ui` runs for each frame and describes the whole window from
the state. Nothing is kept of the last frame by our code except that state.

```text
worker threads ── Message ──▶ Mailbox ──▶ app/receive.rs ──▶ state/
      ▲                       (wakes the window)               │
      │                                                        ▼
app/act.rs ◀── Action ── screens/ and widgets/ ◀── read by ── state/
```

1. Messages that arrived are applied to the state (`app/receive.rs`).
2. Screens draw the state and push `Action`s for what the user did.
3. `app/act.rs` changes the state and starts the requests that follow, each on a worker thread.

**The window never waits.** Every method of `Daemon` except `status`, `retry_needs_restart` and `close` may block, so it
is called from a worker. Six workers fetch and decode artwork. An answer that comes too late, for another
server, page or device, is recognised by the turn or generation it was asked in and dropped.

## Daemon

The daemon keeps every decision about servers, playback, devices and sync. `hifimule-lifecycle` gives both
programs the same rules for ownership, discovery and activation; see
[Lifecycle Architecture](./architecture-hifimule-lifecycle.md). The interface looks for `hifimule-daemon`
beside itself, which is where the packages install it. Closing the window leaves the daemon running.

The tray menu belongs to the daemon. To open the window it starts the interface beside itself: `hifimule-ui`
in the packages, `hifimule-cpui` in `target/`.

**The packaged program is named `hifimule-ui`** on purpose, as in earlier versions. Shortcuts, login
entries, the daemon and the upgrade logic of the installers know it by that name. Only the crate and the
program in `target/` are called `hifimule-cpui`.

## Windows

The splash is the main window of CPUI. The Hub (`Window::named("hub")`) opens when the daemon is ready,
1280 × 860 where it fits and never under 900 × 640. Every window must be given its icon (`window_icon()` in
`app.rs`); CPUI does not take it from the program.

## What to know about CPUI

CPUI is young and pinned to an exact version (`cpui` and `cpui-test`, `=0.4.3`). Upgrade both on purpose and
together, then look at the reference images.

| Behaviour | What we do |
| --- | --- |
| It draws on the processor | `Cargo.toml` builds `cpui`, `cpui-render`, `zune-jpeg` and `image-webp` with `opt-level = 3` in every profile. The size-first setting of the release profile would make scrolling slow |
| It fades hover colours in by setting their opacity, so a translucent `muted` ends up opaque white | Use the opaque `theme::HOVER` as `muted` for toggles, tabs and folding titles (`widgets/fold.rs`) |
| The words of a button never wrap | `widgets/long_button.rs`, for narrow panels and long German words |
| Only its toasts are announced to screen readers | `app/announce.rs` says the rest |
| It does not read the system's reduced-motion and similar settings | `shell/comfort.rs` does |
| A bare surface cannot be pressed with the keyboard | `widgets/press.rs` |
| Libraries for the display are opened at run time | `package-cpui.mjs` declares them, since `ldd` does not see them |

## Local state

The unsaved basket and pending snapshot saves are files in the HifiMule data folder, written by `daemon.rs`.
The web view storage of version 0.23 and earlier is not read. See
[Upgrading from 0.23](./deployment-guide.md#upgrading-from-023-or-earlier).

## Memory compared with the Tauri interface

| With a library of 5,000 albums, 300 px covers | Tauri interface 0.23.0 | CPUI interface | |
| --- | --- | --- | --- |
| First page of 50 albums shown | 265–273 MB | 54 MB | 5 times less |
| All 5,000 albums loaded, after 9 s | 1,055–1,109 MB | 57–58 MB | 18 times less |
| The same, once settled (30 s and 50 s) | 1,064 MB | 47 MB | 22 times less |
| After scrolling through the list for 10 s | not measured | up to 156 MB | |

The Tauri figure is the sum of four processes. With all albums loaded: the program 39 MB, WebKit's page
process 903 MB, its graphics process 117 MB and its network process 5 MB. CPUI has one process.

**Why the difference grows with the library.** The web page kept elements for the albums that were loaded.
CPUI describes only the rows in view, and keeps the albums themselves as plain data. Its memory rises while
scrolling because covers are kept, up to 64 MB of pixels.

**How it was measured.** 1 January 2027, Apple M5 Pro, macOS 27.2.1, release builds, windows at their
default size, `examples/fake_daemon.rs` as the daemon. Figures are the *footprint* given by macOS, three
runs each except the settled and scrolling ones, which were run once. The daemon is left out: it is the same program for both.
The former interface starts with the system's web view on the other platforms too, but **Windows and Linux
were not measured**. To repeat the CPUI half:

```bash
cargo build --release -p hifimule-cpui --example fake_daemon --example gate --bin hifimule-cpui
target/release/examples/fake_daemon /absolute/empty/folder 5000 all &
HIFIMULE_APP_DATA_DIR=/absolute/empty/folder target/release/hifimule-cpui &
footprint hifimule-cpui
```

Without `all`, albums arrive page by page. `target/release/examples/gate` scrolls in place of the program
and prints what frames cost.

Not having a web view also removes WebView2 on Windows, and WebKitGTK and libsoup on Linux, from what has to
be installed.

## Tests

`cargo test -p hifimule-cpui` needs no daemon and no display: `cpui-test` clicks and types by role and
name, a made-up daemon (`tests/support`) answers, and reference images live in
`hifimule-cpui/tests/snapshots/macos`. See the [Development Guide](./development-guide.md#test-the-interface).
