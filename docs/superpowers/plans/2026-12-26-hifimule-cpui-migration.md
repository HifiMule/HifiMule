# HifiMule on CPUI: migration plan

Status: **validated on 2026-12-26**, with D1 answered: **GPL-3.0-or-later**. The other
recommendations in section 2 stand. All seven phases are
implemented, and `hifimule-ui` was removed on 2027-01-01. This page is kept as the record of the migration;
where it says what `hifimule-ui` holds or what is left to do, it speaks of the time it was written. Current
facts are in the [architecture page](../../architecture-hifimule-cpui.md).

### Phase 1 results

Measured on an Apple M5 Pro, macOS 27.2, release build, window 1280 × 809 at scale 2, against
`examples/fake_daemon.rs` with 5,000 albums and a 300 px cover each.

| Criterion | Result |
| --- | --- |
| Scrolling at 2,500 px/s for 10 s | about 95 frames/s; work per frame median 10.8 ms, 99% 13.2 ms, worst 15.0 ms. Longest gap between frames 31.8 ms |
| Memory, first 50 albums | 59 to 73 MB, against 132 to 138 MB for the installed 0.23.0 UI and its WebKit processes |
| Memory, 5,000 albums loaded | 62 MB, against 685 MB |
| Text and artwork look right | your call: `hifimule-cpui/tests/snapshots/macos` |
| CI on Windows and Linux | job added, not run yet. Windows compiles and lints cleanly from the Mac, without linking or running; Linux is unverified |

The finished interface was measured again on 2027-01-01, with every WebKit process counted: see the
architecture page. Use those figures.

Memory is the footprint with the list at the top. The CPUI slice has only the library and the basket, so
its figure will grow; the artwork cache alone may add up to 64 MB after scrolling. A 120 Hz display
would need 8.3 ms a frame, which full-window scrolling at this size does not reach.

CPUI 0.4.3 does not read the system's reduced-motion setting. The theme can turn motion off, so we read
the setting ourselves in phase 6.

### Phase 2 results

`node scripts/package-cpui.mjs` builds and packages the current platform, and
`node scripts/verify-cpui-packages.mjs` opens the result and runs the existing bundle checks.

| Platform | Installer | Checked | Not checked |
| --- | --- | --- | --- |
| macOS arm64 | `.dmg`, 14 MB | Built on the Mac and opened: programs, libraries, signatures. The app from the image started, attached to its daemon, and the daemon survived closing the UI | Install into `/Applications`, tray, other Macs |
| macOS Intel | `.dmg` | Nothing yet | Everything: needs the CI run |
| Linux x64 | `.deb`, 21 MB | Built in an emulated Ubuntu 22.04. `smoke-linux.sh` passes on a separate Ubuntu 22.04. Installs over the published 0.23.0 and uninstalls cleanly | A real desktop, Wayland, newer releases |
| Linux x64 | `.AppImage`, 32 MB | Unpacked, it starts, shows its window and attaches to its daemon | Starting the file itself (impossible under emulation), newer releases |
| Linux x64 | `.rpm`, 22 MB | Contents, libraries and metadata | Installing it on Fedora, including whether every dependency name exists |
| Windows x64 | `-setup.exe` | The interface type-checks for Windows and its icon resource builds, with the GNU toolchain. The installer script compiles, with dummy programs | Building with the real programs, installing, upgrading |
| Windows x64 | `.msi` | The WiX template is well-formed XML | Building, installing, upgrading |

In phase 2 a separate candidate workflow, since merged into `release.yml`, was to cover the rows above that need a real
Windows, Intel Mac or Linux machine.

What phase 2 leaves for phase 7:

- Developer ID signing, notarization and Authenticode. Candidates are ad-hoc signed or unsigned.
- Icons, `Info.plist`, the Linux login entry and the WiX fragment are still read from
  `hifimule-ui/src-tauri`. They must move before that folder is deleted.
- Upgrade tests from 0.23.0 on real machines.

### Phase 3 results

Signing in, switching between servers and browsing them work against the made-up daemon of
`hifimule-cpui/tests/support/world.rs`. Nothing was tried yet against a real server.

- **Compared with the current UI.** Its built files were served to a browser with the same made-up daemon
  behind them, and each screen was put beside the new one. Reference images are in
  `hifimule-cpui/tests/snapshots/macos`.
- **Speed.** The scroll test of phase 1, on 5,000 artists: 10.7 ms of work per frame (median), 12.6 ms
  (99%), as before. Measured before cards and rows were brought in line with the current UI; to be
  repeated.
- **Real daemon.** Start, state and quit were read from the real daemon, in an empty profile.
- **Systems.** Lint is clean on macOS, Windows and Linux. The tests pass on macOS and Linux, where the
  reference images are not compared.
- **Tray guidance on Linux** was run in a container against a real D-Bus session: KDE, no tray service,
  a service without a host, one with a host, one that hangs, and no D-Bus at all.

Left to later phases, where the plan puts them: play, preview, queue and radio buttons, and offline
content on the first screen (5); playlist curation and opening a whole card with the keyboard (6). The
basket was kept in memory only, and needed no device, until phase 4.

Small differences that stay: the letter bar takes one line where the current one wraps to two, the name
in the server button is centred, and some icons come from CPUI's own set.

### Phase 4 results

The basket, device setup and settings, device profiles, the music scan, syncing and repair work.

- **Real daemon.** Tried in an empty profile, with a disk image as the player and a small made-up
  Subsonic server: setting the player up, adding an album, syncing it, a sync that fails, one that is
  cancelled, and a repair that removes, re-links and clears. Nothing was tried yet with a real music
  server or a real player, nor over MTP.
- **What that found.** The daemon tells the time of the last sync as a number, where text was expected:
  the program no longer started once a device had been synced. Fixed, with a test.
- **An older fault, in the daemon.** With the music folder left empty, which the form allows, every sync
  fails with "Cannot resolve configured music folder". Both interfaces are affected. Not changed here.
- **The device that is meant.** The daemon selects a device that is plugged in by itself, and several of
  its requests name none. The program therefore asks which one is selected just before a sync, a repair
  or an auto-fill change, and once more when the plan of a sync is made. For repair and auto-fill a few
  milliseconds remain, which only a change in the daemon can close. The current UI has no such check.
- **Systems.** Lint is clean on macOS, Windows and Linux. The tests pass on macOS and Linux.
- **Speed.** The scroll test on 5,000 artists: 9.8 ms of work per frame (median), 12.2 ms (99%).
  That includes the changes made to cards and rows in phase 3.

What is chosen but not saved yet is kept in `ui-basket.json`, in the HifiMule data folder.

Left to later phases: setting up auto-fill (what is set up already shows, runs and can be turned off),
what a sync tells screen readers (6), and listening as a destination (5).

Small differences that stay: profiles and repair open as wide panels at the side, since CPUI's dialogs
have one width; the watch and memory card icons are stand-ins.

### Phase 5 results

The playback bar, the queue, the choice of output, radio and its settings, listening snapshots, their
exports and like or dislike work.

- **Real daemon.** Tried in an empty profile, with silent tracks from a small made-up Subsonic server and
  a disk image as the player: playing an album, reordering the queue, pausing, going to the next track,
  saving a snapshot, adding it to the basket, replacing the basket with it, and starting a radio. Nothing
  was tried yet with a real music server, and nobody has listened to the sound.
- **What that found.** The queue stayed empty: the daemon wants to know which track is current, and the
  made-up daemon of the tests did not check it. Both are fixed.
- **An older fault, in the daemon.** Confirming "Save to server playlists" froze it, for both interfaces.
  Corrected in `66f1bd4f`. With that correction the playlist is made and confirmed.
- **Compared with the current UI.** The bar, the queue page and the saved snapshots were put side by side
  with it.
- **Speed.** The scroll test on 5,000 artists: 8.2 ms of work per frame (median), 10.0 ms (99%).
- **Systems.** Lint is clean on macOS, Windows and Linux. The tests pass on macOS and Linux; one test of the
  auto-fill card failed once on Linux and not again in 98 repeats.

A save that was not confirmed is kept in `ui-snapshot-save.json`, in the HifiMule data folder, and
finished at the next start.

Small differences that stay: dates read `2026-12-26 22:07` whatever the language, until phase 6; the
browser's confirmation boxes are now dialogs of the program.

### Phase 6 results

The auto-fill editor, the playlist editor, the four languages, the keyboard, screen readers, reduced
motion and small windows are in place.

- **Real daemon.** Tried in an isolated profile with a made-up Subsonic server and a disk image as the
  player: a playlist was opened, reordered, renamed, added to, taken from and deleted; auto-fill was
  previewed and saved, and a sync then used it. Not tried yet: a real music server, a real player, and a
  real screen reader.
- **Languages.** English, French, German and Spanish follow the first language preferred in the system,
  or `HIFIMULE_LANG`. Dates are written in that language.
- **Keyboard.** Everything the mouse opens can be reached with Tab and opened with Enter; the keyboard
  stays where it was after a change to a playlist.
- **Screen readers.** CPUI only announces its short notices. While a screen reader runs, what the current
  UI says in invisible regions is therefore said in such notices.
- **Reduced motion.** Follows the setting of the system, except the turning circle that shows that work
  goes on.
- **Small windows.** Every screen was looked at in 900 × 640, also in German.
- **Compared with the current UI.** Side by side: artists and tracks at 1280 × 860 and 900 × 640, playlists,
  the playlist editor and the auto-fill editor at 1280 × 860. The other screens were compared in the phase
  that made them, or only against its code. Small differences that stay:
  the server name is centred in its button, the folder counts are under their title, and the icons are
  those of CPUI.
- **Speed.** The scroll test on 5,000 artists: 7.5 ms of work per frame (median), 8.5 ms (99%).
- **Systems.** Lint is clean on macOS, Windows and Linux. The tests pass on macOS and Linux; on Windows they
  run in CI only.
- **Independent review.** It found that reading the animation setting never ended on Linux, that taking an
  artist with the same track twice out of a playlist left a copy on the server, that Narrator was not
  recognised, and three smaller faults. All are fixed, each with a test except the one about Narrator.

### Phase 7 results

Releases and candidates now package CPUI, through one workflow, `.github/workflows/release.yml`.

- **Release.** A tag prepares the draft, the four platforms build with `scripts/package-cpui.mjs`, every
  package is opened by `scripts/verify-cpui-packages.mjs`, and only then are the files added to the draft.
  Publishing stays a manual act.
- **Candidates.** A manual run of the same workflow builds the same packages and publishes nothing.
- **Signing.** Developer ID, notarization of the app and the DMG, and Authenticode work from the same
  secrets as before. They are covered by tests of the commands only: no certificate was available here.
- **Install tests.** `smoke-test.yml` installs each MSI, setup program, deb and DMG on a clean machine and
  over the published 0.23.0. The upgrade creates a device profile with 0.23.0, leaves the old daemon running,
  installs the new package, and requires one installation and the same profile.
- **macOS 13** is the minimum. `libmtp` and `libusb` are built for the macOS of the build machine, as in
  0.23.0, so older systems are not proven.

| Platform | Tried in this phase | Left to CI or to you |
| --- | --- | --- |
| macOS arm64 | Built and checked. The 0.23.0 app was started in an isolated profile, then replaced by the new one with its daemon running: the profile created before was kept, and the new daemon took over once the old one stopped | `/Applications`, Gatekeeper, tray, macOS 13 to 26 |
| macOS Intel | Nothing | Everything |
| Linux x64 | Built in an emulated Ubuntu 22.04 and checked: deb, AppImage, RPM. The deb passes the smoke test on a separate Ubuntu 22.04 without WebKit, and as an upgrade over a stand-in for an older version (the same package, renumbered). The programs of the unpacked AppImage and RPM start | A real desktop, the published 0.23.0 packages, Fedora |
| Windows x64 | The smoke script was read by PowerShell and its new functions tried with made-up commands | Everything else |

Before `hifimule-ui` can be deleted: move the icons, `Info.plist`, the Linux login entry and the WiX fragment
that `package-cpui.mjs` reads there, `ensureAppImageRuntime` in `run-tauri.mjs`, and the version entry that
`bump-version.mjs` keeps in `tauri.conf.json`.

## 1. Goal and scope

Replace the Tauri/WebView UI with a native Rust UI built on
[CPUI](https://github.com/DEEIX-AI/cpui), in a new crate `hifimule-cpui`, with the same screens and
behaviour, talking to the existing `hifimule-daemon`, and shipped in installers that carry the daemon.

**Same UI** means the same layout, wording, colours, features, keyboard paths and error states. It does
not mean pixel identity: text rendering, control details and blur will differ (section 6).

**Not in scope:** daemon features, RPC changes, redesign, mobile.

`hifimule-ui` stays untouched and shippable until the last phase, so there is always a way back.

### What exists today

| Part | Size | Fate |
|---|---|---|
| TypeScript UI (`hifimule-ui/src`) | about 19,000 lines plus 3,258 of CSS | Rewritten in Rust |
| Tauri shell (`src-tauri/src/lib.rs`) | about 1,600 lines | Startup, ownership and daemon launch logic ported; Tauri glue dropped |
| `hifimule-lifecycle`, `hifimule-i18n` | shared crates | Reused as is (1,064 strings in 4 languages) |
| `hifimule-daemon` | the backend | Reused; a few lines change in the debug UI launcher |
| Installers | dmg, msi, nsis, deb, rpm, AppImage | Rebuilt without Tauri |

There is no converter: every screen is rewritten by hand.

## 2. Decisions for you

My recommendation is what I will do if you validate without comment, except D1, which needs an answer.

### D1. Licence (blocks distribution)

HifiMule is declared `GPL-2.0-only`. CPUI is Apache-2.0 only. The FSF considers Apache-2.0
incompatible with GPLv2, but compatible with GPLv3. Linking CPUI into a GPLv2-only program is
therefore a problem as soon as binaries are distributed. This is not legal advice.

- **A (recommended):** relicense to `GPL-3.0-or-later`. Git history shows you as the only author, so it
  looks like your call alone. `rpodlib` and the other bundled parts need a check first.
- **B:** keep GPLv2 and add a linking exception for CPUI.
- **C:** develop on CPUI, but do not distribute until this is settled.

The vendored `cpal` fork in the daemon is Apache-2.0 too, so the question already exists today.

### D2. Accept CPUI's maturity?

First release 28 November 2026, current version 0.4.3, 12 releases in 23 days, and minor versions may
break the API. In its favour: Apache-2.0, published on crates.io, tested on macOS, Windows and Linux,
with a headless UI test harness.

**Recommended:** pin `=0.4.3` exactly, upgrade deliberately, and make phase 1 a real go/no-go gate.

### D3. macOS minimum version

The Tauri bundle declares macOS 10.15. CPUI requires **macOS 13**, which drops 10.15, 11 and 12.
There is no workaround. Windows 10 and the Linux baseline are unaffected.

### D4. Packaging tool

- **A (recommended):** `cargo-packager`, the tool CPUI documents, for app, dmg, msi, nsis, deb and
  AppImage, plus `nfpm` for **rpm**, which cargo-packager does not support.
- **B:** drop rpm and use cargo-packager alone. Fedora users would lose their package.
- **C:** keep the Tauri bundler just for packaging. Least installer change, but it keeps Node and Tauri
  in the build and packages a non-Tauri app with a tool not designed for that.

### D5. When does the old UI go?

**Recommended:** both live side by side during the work, releases keep shipping Tauri, then one switch
release ships CPUI. `hifimule-ui` is deleted only in a separate step you approve.

## 3. Architecture

```text
hifimule-cpui (one process, no WebView, no Node)
  main thread      CPUI event loop: draws screens from AppState
  worker threads   RPC calls, image download and decode, polling
        | results over a channel, then Waker::wake()
        v
  hifimule-daemon  JSON-RPC and /jellyfin/image on 127.0.0.1, bearer token
```

CPUI is immediate mode: each frame is a function of `AppState`. The UI thread never blocks on the
network. Workers send messages, the app applies them in `update`, then redraws.

```text
hifimule-cpui/
  Cargo.toml            cpui "=0.4.3" with jpeg and webp; dev-dependency cpui-test
  src/main.rs           arguments, single UI ownership, window options
  src/app.rs            AppState, routing, message handling
  src/shell/            daemon discovery and launch, activation mailbox, launchd, tray support, logs
  src/client/           typed RPC, owner validation, errors, stale-response guard
  src/images.rs         bounded download queue and memory-limited decoded cache
  src/state/            basket, basket estimate, autofill, playback, queue, sync capacity, snapshots
  src/theme.rs          DESIGN.md tokens as a CPUI theme; bundled Inter font
  src/widgets/          media card, capacity bar, play buttons, status, dialogs
  src/screens/          splash, login, library, basket, playback, device, autofill, playlists, repair
  packaging/            packager config, installer templates, icons, rpm config
  tests/                screen tests and reference images
```

### Rules carried over from the current shell

These are easy to lose and each gets a test:

- One UI at a time through the existing ownership lock. A second launch activates the first.
- Every request stays bound to the daemon instance verified at startup; never adopt a replacement.
- Loopback only, no proxy, no redirects, bearer token, 16 MiB image limit.
- Never log RPC parameters: they can carry passwords.
- Answers from a previously selected server are discarded.
- macOS: the daemon starts through `launchd`, not as a child. Otherwise it can lose Local Network
  access once the UI exits.
- `--smoke-id` acknowledgements remain, because the installer smoke tests depend on them.

### Binary name

Cargo cannot build two `hifimule-ui` executables in one workspace, so the crate builds `hifimule-cpui`.
Packaging installs it **as `hifimule-ui`**. The daemon's release launcher, the installer upgrade logic
and the smoke tests all look for that name, so they keep working. For development, the daemon's debug
launcher gains an opt-in environment variable to open the CPUI build instead of `npm run tauri dev`.

## 4. Sidecar and packaging

The daemon does not need to change to be a sidecar, but the staging scripts do.

1. **Staging.** `prepare-sidecar.mjs`, `bundle-macos-libs.mjs` and the Linux and Windows audio runtime
   scripts write to hard-coded `hifimule-ui/src-tauri/...` folders. Give them a configurable output
   folder, defaulting to today's, so both UIs can be packaged during the transition. Remove the
   `npm ci` step from the CPUI path.
2. **Contents.** `hifimule-ui`, `hifimule-daemon` and `mediacheck` go side by side, since the UI and
   the daemon find each other in their own directory. FFmpeg and libmtp libraries keep their current
   relative locations, as the daemon's library paths are compiled to them.
3. **macOS.** Keep bundle id `hifimule.github.io`, the local network usage text and ad-hoc signing when
   no certificate is configured. Sign inside out: libraries, daemon, mediacheck, then the app. Keep
   Developer ID signing and notarization.
4. **Windows.** Port the NSIS and WiX customisations: stop the daemon before upgrade, start at login,
   record the install directory, set the shortcut identity. Remove WebView2. cargo-packager has no
   documented NSIS hooks or MSI upgrade code setting, so we maintain our own templates. The MSI upgrade
   code must be read from a released MSI and pinned, or upgrades would install a second copy.
5. **Linux.** Remove the WebKitGTK and libsoup dependencies. GTK and AppIndicator **stay**, because the
   daemon's tray uses them. Add the X11, Wayland, xkbcommon and fontconfig libraries. Keep the autostart
   entry and the package name, so upgrades work.
6. **CI.** Add a CPUI job that builds and tests on all three systems, then a manually triggered
   candidate packaging run. The tag-driven release switches from `tauri-action` in phase 7 only.
   Version bump, release contract tests and smoke tests follow.

## 5. Phases

Each phase ends with something runnable and a report to you. Commits stay yours: I stage the work and
hand over the message.

**Phase 1. Foundation and go/no-go gate**
Crate skeleton, theme, Inter, startup, daemon launch, typed RPC, and one real slice: the splash screen,
then a library grid with real artwork beside a resizable basket panel.
*Continue only if:* a large library scrolls smoothly on your Mac, memory is measured and below the
Tauri UI's, text and artwork look right to you, and CI builds on Windows and Linux. If not, we stop
having spent little.

**Phase 2. Packaging proof**
A minimal installer per platform with the UI, daemon and mediacheck inside, passing the existing bundle
verification scripts. This comes early on purpose: it is the second largest risk.

**Phase 3. Connect and browse**
Login for Jellyfin, Subsonic and Audiobookshelf, re-authentication, server hub, all browse modes,
search, tracks, podcasts, details, context menus, and the startup failure and shutdown screens.

**Phase 4. Basket, devices and sync**
Basket with multi-server items, estimates, capacity bar, device setup and settings, device profiles,
music scan, sync plan, progress, cancel, results, and repair, prune and relink.

**Phase 5. Playback**
Playback bar, queue, output choice, radio and selection settings, snapshots and exports, feedback.

**Phase 6. Autofill, playlists and polish**
Autofill editor, playlist curation, all four languages, keyboard and screen reader pass, reduced motion,
compact windows, and a side-by-side review of every screen against Tauri.

**Phase 7. Switch**
Release workflow on CPUI, candidate installers, clean install and upgrade-from-0.23 tests on each
platform, documentation. Deleting `hifimule-ui` is a separate step that needs your explicit approval.

## 6. What will differ for users

- **Unsynced local state.** The Tauri UI keeps the basket, language choice and pending snapshot saves in
  the WebView's private storage. CPUI cannot reliably read that. New storage will be a file in the
  HifiMule data folder. Baskets already saved to a device come back from the device; a basket that was
  never saved to one must be rebuilt. If that matters, a last Tauri release can export this state.
- **Blur** behind the playback bar and artwork badges becomes a solid translucent fill. CPUI has no
  backdrop blur yet.
- **Icons** come from CPUI's set where there is a match. The rest of the 37 or so icon names are redrawn
  in the same style.
- **Reduced motion.** I found no documentation that CPUI follows the system setting. If it does not, we
  read it ourselves. Phase 1 confirms this.

## 7. Testing

- **Logic:** port the assertions of the existing UI tests (about 40 `.test.mjs` files in
  `hifimule-ui/tests`, plus those in `scripts/tests`) to Rust unit tests alongside each state module.
- **Screens:** `cpui-test` clicks and types by role and name, and compares reference images. A fake RPC
  client supplies fixed data, so no daemon is needed.
- **Shell:** port the existing Tauri shell tests for daemon startup, ownership and activation.
- **End to end:** the current smoke scripts against real installers.
- **Needs you:** real MTP and USB devices, your media servers, VoiceOver, and how it feels.

What I can verify myself is this Mac. Windows and Linux are covered by CI plus your manual checks.

## 8. Main risks

| Risk | Response |
|---|---|
| CPUI changes or stalls, as a month-old project | Exact pin, thin wrappers in `widgets/`, phase 1 gate. Its licence allows a fork |
| Large artwork grids are slow or memory-hungry on the CPU | Draw visible rows only, bounded cache, measured in phase 1 |
| Upgrades leave two installs on Windows | Pinned upgrade code, tested from 0.23 in phase 7 |
| Behaviour is lost in a 19,000-line rewrite | Port tests with each screen, side-by-side review in phase 6 |
| The Tauri UI keeps changing meanwhile | Fixes only on `hifimule-ui` during the migration, each one listed for porting |

## 9. Alternatives considered

- **Keep Tauri.** No rewrite and no licence question, but WebView and Node stay.
- **CPUI window hosting the existing web UI.** Not possible: CPUI has no web view.
- **Direct replacement inside `hifimule-ui`.** Leaves nothing shippable for most of the work.
- **New crate beside the old one (chosen).** Two UIs coexist for a while, but every step is reversible.
