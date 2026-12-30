# HifiMule — Development Guide

**Generated:** 2026-05-23 | **Last Updated:** 2026-12-27 | **Scan depth:** Deep

---

## Prerequisites

### All Platforms
- **Rust** 1.99.1 (stable, pinned in `rust-toolchain.toml`) — install via [rustup](https://rustup.rs/)
- **Node.js** 26.12.1 + **npm** 12.2.1 — use `nvm install && nvm use`, then `npm install --global npm@12.2.1`. CI and local builds use the committed npm lockfile.

To make installers, also install [cargo-packager](https://github.com/crabnebula-dev/cargo-packager), and
on Linux [nfpm](https://nfpm.goreleaser.com/) for the RPM. CI pins the versions in `release.yml`:

```bash
rtk cargo install cargo-packager --version 0.11.8 --locked
rtk go install github.com/goreleaser/nfpm/v2/cmd/nfpm@v2.49.2   # Linux
```

### macOS
```bash
rtk brew install pkg-config libmtp
```

### Ubuntu / Linux
```bash
rtk sudo apt-get install -y \
  libgtk-3-dev libxdo-dev libxcursor1 libxi6 libxkbcommon0 libxkbcommon-x11-0 \
  libarchive-tools rpm libappindicator3-dev librsvg2-dev libfuse2 libmtp-dev libasound2-dev \
  libpulse-dev libdbus-1-dev build-essential clang libclang-dev libc6-dev \
  curl tar xz-utils pkg-config binutils patchelf
```

The development packages provide the `pkg-config` metadata used by Rust and
`linuxdeploy`. `libfuse2` is required by the AppImage tooling/runtime on Ubuntu.

### Fedora 44 x86_64

```bash
rtk sudo dnf install gcc gcc-c++ make clang clang-devel glibc-devel \
  gtk3-devel libappindicator-gtk3-devel libXcursor libXi libxkbcommon-x11 \
  libxdo-devel libmtp-devel alsa-lib-devel pulseaudio-libs-devel dbus-devel \
  pkgconf-pkg-config curl tar xz binutils patchelf rpm cpio bsdtar \
  librsvg2-devel fuse-libs
rtk node scripts/package-cpui.mjs
```

A Linux build always makes the DEB, the AppImage and the RPM; releases make them on
Ubuntu 22.04, and making them on Fedora is not tested. Keep the compiler's Clang
resource headers available; the audio wrapper selects matching include paths.

The interface requires an X11 or Wayland session. The daemon tray uses
AppIndicator; GNOME needs an enabled AppIndicator shell extension in addition to
the runtime library. See the [Deployment Guide](./deployment-guide.md) for setup
and the distinction between tray menus and in-window right-click menus.

### Windows
- Visual Studio Build Tools (MSVC)
- LLVM, with its Clang runtime library available to Rust bindgen (`LIBCLANG_PATH`
  may be set to LLVM's `bin` directory when it is not discoverable through `PATH`)
- WPD is part of the Windows SDK; MTP support is provided by the `windows-sys` crate

Normal builds consume the pinned FFmpeg release and do not require MSYS2, NASM,
or codec source-build tools. Intentional source builds require the additional
prerequisites documented in `dependencies/ffmpeg-runtime/README.md`, including
MSYS2 UCRT64 and CMake on Windows, and NASM/GnuPG on Unix.

---

## Repository Layout

```
hifimule/
├── Cargo.toml                 Cargo workspace root
├── dependencies/ffmpeg-runtime/  Pinned native audio build recipes (submodule)
├── hifimule-daemon/       Rust backend
├── hifimule-i18n/         Shared localization crate
├── hifimule-lifecycle/    Shared daemon/UI ownership and launch contract
├── hifimule-cpui/         The packaged interface: Rust, CPUI
└── hifimule-ui/           Former interface: Tauri 2 + TypeScript, last shipped in 0.23.0
```

Daemon-related Cargo commands should be run through the root audio-runtime
wrapper. `hifimule-cpui` needs neither the wrapper nor npm.

---

## Build the Daemon

```bash
# Debug build
rtk npm run build:daemon -- build -p hifimule-daemon

# Release build
rtk npm run build:daemon -- build -p hifimule-daemon --release

# Check only (fast type-check, no binary)
rtk npm run build:daemon -- check -p hifimule-daemon

# Clippy
rtk npm run build:daemon -- clippy -p hifimule-daemon
```

Do not invoke raw `cargo build` for the daemon. FFmpeg's dependency build
scripts run before `hifimule-daemon/build.rs`, so only the wrapper can prepare
and export the controlled native runtime in time. With a validated release lock,
it downloads, verifies and caches the prebuilt runtime for the selected target,
including Windows import libraries. `FFMPEG_DIR` on Windows and
`HIFIMULE_FFMPEG_PREFIX` on Unix may select a previously verified override.

Binary output: `target/debug/hifimule-daemon` or `target/release/hifimule-daemon`.

### Windows Service Flags

```bash
# Install as Windows Service (requires admin)
hifimule-daemon.exe --install-service

# Uninstall
hifimule-daemon.exe --uninstall-service

# Run as service (called by SCM, not directly)
hifimule-daemon.exe --service
```

---

## Build the interface

```bash
rtk cargo build -p hifimule-cpui                 # development build
rtk node scripts/package-cpui.mjs                # everything, as installers
rtk node scripts/verify-cpui-packages.mjs        # open and check the installers
```

The installers are in `target/cpui-package/<target>/out`. For signed ones, see the
[Release Guide](./release-guide.md#2-prepare-the-version). `package-cpui.mjs` still reads the icons,
`Info.plist` and the Linux and Windows login entries from `hifimule-ui/src-tauri`.

On macOS, a checkout in a very deep folder fails while FFmpeg is installed ("larger updated load commands
do not fit"). Use a shorter path, or set `HIFIMULE_FFMPEG_PREFIX` to a runtime installed by another checkout.

On Windows, one check of `verify-cpui-packages.mjs` reads music from a temporary network share, which only
an administrator may create. In an ordinary terminal it is left out and reported as `NOT CHECKED`; CI always
runs it.

### The former Tauri interface

`hifimule-ui` is no longer packaged by the release workflow. It still builds, for comparison:

```bash
cd hifimule-ui

# Install dependencies
rtk npm ci

# Development mode (Vite dev server + Tauri hot reload)
rtk npm run tauri dev

# Production build
rtk npm run build                        # tsc + vite -> dist/
rtk node ../scripts/prepare-sidecar.mjs  # copies daemon binary to src-tauri/sidecars/
rtk npm run tauri build                  # bundles: .dmg / .deb / .exe
```

TypeScript 7.0.2 provides the `tsc` build command through the `@typescript/native`
npm alias. The `typescript` alias points to Microsoft’s stable TypeScript 6
compatibility package because the existing UI regression tests use its JavaScript
compiler API, which TypeScript 7 does not yet expose. Both are development-only.

Before running `npm run tauri -- build`, the daemon binary must exist in `src-tauri/sidecars/` with the correct Tauri triple name. `prepare-sidecar.mjs` handles this automatically. In CI, the daemon is built first, then `prepare-sidecar.mjs` is run.

---

## Run Tests

```bash
# All daemon tests (unit + integration)
rtk npm run build:daemon -- test -p hifimule-daemon

# Specific test module
rtk npm run build:daemon -- test -p hifimule-daemon --lib db::tests
rtk npm run build:daemon -- test -p hifimule-daemon auto_fill
rtk npm run build:daemon -- test -p hifimule-daemon providers::subsonic
rtk npm run build:daemon -- test -p hifimule-daemon providers::audiobookshelf

# Interface: no daemon and no display needed
rtk cargo test -p hifimule-cpui

# Shared native lifecycle and localization contracts
rtk cargo test -p hifimule-lifecycle
rtk cargo test -p hifimule-i18n

# With output (for debugging)
rtk npm run build:daemon -- test -p hifimule-daemon -- --nocapture
```

Tests in `api.rs` and `providers/*` use `mockito` (HTTP mock server). Tests in `db.rs` use in-memory SQLite. No external services are required for automated tests.
Audiobookshelf's offline contract fixture test is `hifimule-daemon/tests/audiobookshelf_contract.rs`; Book/Podcast browse and policy tests are in `hifimule-cpui/src/state` and `hifimule-cpui/tests/`. Controlled-server observations in `docs/audiobookshelf-integration-contract.md` are separate from automated offline tests.

---

## Running Daemon Standalone

The daemon can run standalone without the UI. Keep it inside the wrapper so
the private FFmpeg runtime remains available to the process:

```bash
# Start daemon (interactive mode with system tray)
rtk npm run build:daemon -- run -p hifimule-daemon

# The daemon binds an available loopback port. The current port and bearer
# token are in the private <app-data>/runtime/owner.json descriptor.
```

---

## Running the interface in development

```bash
# Terminal 1: the daemon
rtk npm run build:daemon -- run -p hifimule-daemon

# Terminal 2: the interface
rtk cargo run -p hifimule-cpui
```

The interface attaches to the running daemon. Without one it starts the `hifimule-daemon` that lies beside
it in `target/debug`. To leave your own data alone, set `HIFIMULE_APP_DATA_DIR` to an absolute temporary
folder in both terminals.

---

## Configuration Files

### Daemon App Data

Platform-specific app data directory (`get_app_data_dir()` in `paths.rs`):

| Platform | Path |
|----------|------|
| Windows | `%APPDATA%\HifiMule\` |
| macOS | `~/Library/Application Support/HifiMule/` |
| Linux | `$XDG_DATA_HOME/HifiMule/` or `~/.local/share/HifiMule/` |

Contents:
- `config.json` — legacy Jellyfin `{ "url": "...", "user_id": "..." }` compatibility file
- `hifimule.db` — SQLite database
- `device-profiles.json` — transcoding profiles (auto-created from embedded asset on first run)
- `daemon.log` — daemon log (release builds only)
- `ui.log` — UI log (release builds, Windows only)

### UI Vite Config

`hifimule-ui/vite.config.ts` — standard Vite config. RPC port can be overridden via `VITE_RPC_PORT` environment variable.

---

## Transcoding Profiles

`device-profiles.json` is seeded from `hifimule-daemon/assets/device-profiles.json` on first run. Later starts append new preset IDs and fill missing attributes while retaining customer values. To add a new profile:

1. Edit `hifimule-daemon/assets/device-profiles.json`
2. Or edit the live file in the app data directory

Format:
```json
[
  {
    "id": "my-profile",
    "name": "My Device Profile",
    "description": "Convert to MP3 for classic iPod",
    "jellyfinProfileId": "..."
  }
]
```

The `"passthrough"` profile (id: `"passthrough"`) means no transcoding; the original file is downloaded as-is.

M4B direct support requires an explicit `m4b` container paired with `aac` in `DirectPlayProfiles`; do not globally alias it to M4A/MP4. Audiobookshelf retains the selected validated file's `.m4b` extension during sync while its player continues using the existing AAC/MP4 representation. `MaxStreamingBitrate` bounds original direct copies; `MusicStreamingTranscodingBitrate` sets the conversion target. The four speech presets use a 320 kbps original ceiling with a 96 kbps MP3 fallback. A per-item bitrate override can lower either ceiling. Scanned reuse retains its existing 5% measured-output bitrate tolerance.

The five M4B presets are `modern-dap-lossless-m4b`, `rockbox-audiobooks-m4b`, `audiobooks-m4b-mp3`, `pocketbook-audiobooks` and `android-voice-audiobooks`. Garmin's explicit AAC/M4B addition migrates only an identified unchanged legacy device profile and description; custom names/folders survive, and custom capability arrays stay untouched. The exact legacy Jellyfin-only Original Download description is updated only for the unchanged passthrough policy. New IDs are merged idempotently. See [Audiobookshelf implementation](./audiobookshelf-implementation.md#device-sync-and-auto-fill) for device qualifications, local encoding requirements and chapter/AAC variant limitations.

M4B discovery uses the normal audio scanner. Unix/libmtp sends M4B with its M4A audio type. Windows WPD and its Shell fallback already preserve the original filename and accept generic files, so M4B uses that existing transfer path. These transport choices do not certify device indexing or playback. The focused regression command is `rtk node scripts/build-daemon.mjs test -p hifimule-daemon m4b`; the libmtp mapping test additionally requires a Unix build.

If an unchanged player reports every track as **transcoding profile changed**, open
**Device Settings** on a mass-storage device with **No transcoding** selected. If you know its existing audio
was copied without conversion, check **These files were copied without transcoding**
and choose **Keep existing files**. This corrects the profile baseline through normal
manifest persistence without copying audio or editing the manifest by hand. Recalculate
the sync preview afterwards. The action rejects active or interrupted syncs and
incomplete enumeration of the root or managed/recorded media folders. Unrelated
folders are outside the recovery scan. MTP recovery confirmation is unavailable
because its directory listings cannot establish that enumeration is complete.

Older automatic syncs could leave stale profile history, so an already pending profile
change is retained until explicitly confirmed or successfully synced. Do not use this
action for previously converted audio; retain the pending replacement instead.

## Provider Development Notes

The daemon supports Jellyfin, Subsonic, Navidrome, and OpenSubsonic through `MediaProvider`.

- Add server-specific behavior in `hifimule-daemon/src/providers/<provider>.rs`
- Keep RPC and UI contracts provider-neutral where possible
- Browse modes must come from `provider.capabilities().browse.list_modes`
- Prefer hiding unsupported modes over synthesizing inaccurate data
- Sanitize all URL and credential-bearing error messages before surfacing them
- Preserve portable server identity semantics: management APIs use local `id`, manifests/baskets/sync routing use deterministic `server_id`

## Auto-fill Pipeline Development Notes

- Config lives in `DeviceManifest.auto_fill` as a per-portable-server map.
- Runtime state lives in SQLite tables, never in the manifest.
- Keep `auto_fill/pipeline.rs` pure: no provider calls, no async, no clock/RNG reads.
- Fetching/materialization belongs in `auto_fill/fetch.rs` and should route through `MediaProvider`.
- UI preview uses `previewAutoFill()` and daemon `basket.autoFill` with explicit `serverId`.

Useful targeted tests:

```bash
rtk npm run build:daemon -- test -p hifimule-daemon providers::subsonic
rtk npm run build:daemon -- test -p hifimule-daemon providers::jellyfin
rtk npm run build:daemon -- test -p hifimule-daemon rpc::tests::browse
```

---

## Adding a New RPC Method

1. Add the method name to the dispatch `match` in `rpc.rs:handler()` 
2. Write the async handler function `async fn handle_my_method(state: &AppState, params: Option<Value>) -> Result<Value, JsonRpcError>`
3. Call the handler from the match arm: `"my_method" => handle_my_method(&state, params).await`
4. Add TypeScript typings / calls in the UI as needed

For browse or media-server capabilities, prefer adding a `MediaProvider` method and a `browse.*` RPC rather than a server-specific UI branch.

---

## MTP Development Notes

### Windows
WPD (Windows Portable Devices) requires the app to run with sufficient privileges. In development, run as Administrator or ensure the device is accessible to your user account. COM must be initialized before WPD calls — the daemon initializes COM in the relevant threads.

### Unix
libmtp must be installed (`libmtp-dev` on Debian/Ubuntu). The daemon links against it dynamically. `pkg-config --libs libmtp` must succeed at build time (enforced by `build.rs`).

MTP device paths on Unix use a `mtp://` prefix internally — `DeviceManager` handles this distinction from MSC paths.

---

## Debugging

### Enable Verbose Logging

In debug builds, all `daemon_log!` and `eprintln!` output goes to stdout/stderr. Run the daemon from a terminal to see it.

### Inspect the Manifest

From the repository root with **Node.js 24 or newer**, display either compressed
storage or a legacy JSON manifest as ordinary readable JSON:

```powershell
rtk node scripts/inspect-manifest.mjs "E:/.hifimule.json.zst"
rtk node scripts/inspect-manifest.mjs "E:/.hifimule.json"
```

On macOS/Linux, use the mounted device path, for example
`rtk node scripts/inspect-manifest.mjs "/Volumes/YourDevice/.hifimule.json.zst"`.
The inspector runs without the daemon, preserves integer precision, and never
modifies its input. Invalid/checksum-damaged/unsupported files produce a diagnostic
on stderr and a nonzero exit status. Redirect stdout to a **separate** file when
exporting JSON; never redirect onto the manifest itself:

```powershell
rtk node scripts/inspect-manifest.mjs "E:/.hifimule.json.zst" > "manifest-readable.json"
```

For MTP, copy the authoritative `<device_id>.json.zst` cache from the app-data
`manifests/` directory (Windows: `%APPDATA%/HifiMule/manifests/`) and inspect that
copy with the same command. Older caches use `<device_id>.json`. The cache can be
newer than the optional device mirror. JSON returned by RPC remains unchanged.

The daemon reads and writes lossless column-based JSON inside a checksummed Zstd
level 9 frame. If a device has only an older uncompressed manifest, use HifiMule
0.23.0 to save its device settings and publish a compressed copy before upgrading.
For MTP, the device mirror remains best effort after the authoritative cache commits.

### Inspect the Database

```bash
sqlite3 ~/Library/Application\ Support/HifiMule/hifimule.db
.tables
SELECT * FROM devices;
SELECT COUNT(*) FROM scrobble_history;
```

### RPC Direct Calls

Direct calls require the current private `owner.json` descriptor: POST JSON-RPC 2.0 to `http://127.0.0.1:<port>/` with `Authorization: Bearer <token>`. The descriptor is under the app-data `runtime/` folder returned by `hifimule_lifecycle::resolve_app_data_dir()`. Treat its token as a local secret; do not paste it into logs or issue reports. The Tauri `rpc_proxy` is the normal development path and verifies owner identity automatically. `daemon.health` also reports `protocolVersion` and `instanceId` for checking that a response came from the observed owner.

---

## Release Process

Releases are triggered by pushing a `v*` tag:

```bash
git tag v0.3.0
git push origin v0.3.0
```

CI workflows are present at `.github/workflows/build.yml`, `release.yml`, and `smoke-test.yml`. See [Release Guide](./release-guide.md) for packaging and artifact checks.

---

## Common Issues

### `libmtp not found` (build error on Unix)

Install `libmtp-dev`:
```bash
# Ubuntu/Debian
sudo apt-get install libmtp-dev

# macOS
brew install libmtp
```

### `failed to run linuxdeploy` (AppImage build error on Ubuntu)

Install the complete desktop/AppImage dependency set from the Ubuntu/Linux
prerequisites above. In particular, `linuxdeploy-plugin-gtk` needs the GTK,
xdo and librsvg development metadata, while the AppImage tooling may require the
FUSE 2 runtime.

### Legacy endpoint occupied

The current daemon selects an available loopback port. It checks `127.0.0.1:19140` at startup only to detect an older HifiMule daemon or another process occupying that historical endpoint. Close the older daemon, then retry startup. For a current daemon, inspect its private owner descriptor and `daemon.health` instead of assuming port `19140`.

### Device not detected

- **MSC**: ensure the device is mounted and accessible in Finder/Explorer
- **MTP**: on Linux, ensure `libmtp` is installed and the device is recognized (`mtp-detect`)
- **Windows MTP**: ensure WPD driver is installed (Device Manager)

### Manifest Dirty Flag

If the daemon crashed during sync, the manifest (`.hifimule.json.zst`) can have `"dirty": true`. Use the UI's Repair Modal, shown
automatically when dirty is detected, or the supported manifest repair RPC methods
documented in [API Contracts](./api-contracts-hifimule-daemon.md). Preserve pending
identities until repair completes. Do not manually edit compressed storage or clear
recovery evidence in a JSON export.

### Building local sync encoders

Initialize the recipe submodule after cloning/updating HifiMule:

```bash
rtk git submodule update --init --recursive
```

FFmpeg source builds now run from `dependencies/ffmpeg-runtime`. Once
`hifimule-daemon/audio-runtime-lock.json` pins a validated dependency release,
normal builds download its checksum-verified SDK/runtime instead of compiling
FFmpeg. Local prefixes are cached by dependency release and target. Existing
`FFMPEG_DIR` (Windows) and `HIFIMULE_FFMPEG_PREFIX` (Unix) overrides still validate.

Normal builds use the published `ffmpeg-9.1-r1` prebuilt runtime for all four
shipping targets. The committed lock pins the producer commit, build identity
and archive checksums. See the
[release guide](release-guide.md#updating-the-ffmpeg-dependency) for future updates.

For an intentional native source rebuild:

```bash
rtk node dependencies/ffmpeg-runtime/scripts/build-runtime.mjs aarch64-apple-darwin
```

Or set `HIFIMULE_FFMPEG_SOURCE_BUILD=1` for the build wrapper. Source builds need
the producer's documented prerequisites, including GnuPG. Before the first release
is pinned, wrappers retain source provisioning. In prebuilt mode, download,
checksum/configuration errors fail without falling back to compilation.
`HIFIMULE_FFMPEG_PREBUILT=1` explicitly requires a validated lock during bootstrap.

The controlled runtime also builds pinned LAME 3.100, Ogg 1.3.6, Vorbis 1.3.7 and
Opus 1.6.1 from hash-verified upstream archives. Unix uses their release configure
scripts; Windows additionally requires **CMake** on PATH and uses MSVC static
libraries. They are private static dependencies of the shared FFmpeg libraries,
so installers retain the existing shared-library closure. The runtime manifest
and per-target receipts include dependency pins and encoder/muxer switches.
`THIRD_PARTY_AUDIO_NOTICES.md` includes their full license texts and source URLs.

Run native encoder tests through the controlled wrapper:

```bash
rtk npm run build:daemon -- test -p hifimule-daemon transcoding::local
rtk npm run build:daemon -- test -p hifimule-daemon local_encoding_pipeline
rtk node --test dependencies/ffmpeg-runtime/tests/encoding-audio-runtime.test.mjs
rtk node --test hifimule-ui/tests/serverTranscoding.test.mjs
```

The build wrapper verifies required encoder/muxer capabilities as well as ABI
versions. Local conversion uses linked libraries directly; users do not need an
external FFmpeg installation. See [sync performance](./sync-performance.md) for
configuration, pipeline bounds and benchmark guidance.

### Building and testing mediacheck

The packaged `mediacheck` console tool audits local sources through the same source
decoder, recovery policy, duration checks and controlled runtime as sync. It does
not require a target profile. See [the mediacheck guide](./mediacheck.md) for
installed locations, Windows shares, log semantics and exit codes.

```bash
rtk npm run build:daemon -- build -p hifimule-daemon --bin mediacheck
rtk npm run build:daemon -- test -p hifimule-daemon --lib
rtk npm run build:daemon -- test -p hifimule-daemon --test mediacheck_cli
```
