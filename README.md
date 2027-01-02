<p align="center">
  <img src="assets/hifimule-logo.png" alt="HifiMule" width="128" />
</p>

<h1 align="center">HifiMule</h1>

<p align="center">
  Play music, audiobooks, and podcasts from your media servers and sync them to portable devices — DAPs, iPods, USB players, and more.
</p>

---

HifiMule is a desktop application that bridges self-hosted media servers and portable players — from legacy mass-storage MP3 players to modern DAPs, MTP phones, and Garmin smartwatches. It supports [Jellyfin](https://jellyfin.org/), Subsonic-compatible servers such as [Navidrome](https://www.navidrome.org/), and [Audiobookshelf](https://audiobookshelf.org/) Books and Podcasts libraries. Browse, listen directly on your computer, manage a playback queue, then sync selected media to a device with delta transfers and resume support. Runs on Windows, macOS, and Linux.

## Features

- **Multi-server hub** — Connect Jellyfin, Subsonic/Navidrome, and individual Audiobookshelf Books or Podcasts libraries; name them, give them icons, and switch with a click. Basket items retain their source server.
- **Rich library browsing** — Provider-specific modes include music Artists, Albums, Playlists, Tracks, Genres, history and Favorites; Audiobookshelf Books and Authors, Series and Collections; and Podcast Shows and Recent Episodes.
- **Built-in audio playback** — Play albums directly from your media server on your computer, with pause/resume, previous/next, seeking, and audio output selection.
- **Audiobooks and podcasts** — Play ordered book parts, podcast episodes, and playlists; sync Books and Podcasts with separate device folders and role-aware auto-fill policies.
- **Track previews** — Preview a track while browsing, then return to your listening session.
- **Playback queue** — Add tracks to the queue, view listening history and upcoming tracks, and reorder or remove upcoming tracks.
- **Multi-select** — Tick checkboxes (or Ctrl/Cmd-click and Shift-click for ranges) to add many items to your basket or a playlist in one action.
- **Playlist editing** — Create, rename, delete, and reorder playlists; add or remove tracks; or turn your basket into a new playlist. Works on Jellyfin and Subsonic/Navidrome.
- **Auto-fill** — Automatically fill a device to a size or duration budget from your library, favorites, history, or playlists — with ordering rules, genre filters, quality/version preferences, and discovery mechanics (rarity, pity, context windows).
- **Selective & delta sync** — Add items to a sync basket and transfer only what you choose; HifiMule compares local and remote state and downloads only what's changed.
- **Quality-aware** — Tracks the bitrate of every file written and re-downloads when a higher-quality version appears; a Force Sync option wipes and re-downloads everything.
- **Resumable & cancellable transfers** — Interrupted syncs pick up where they left off, and a running sync can be cancelled cleanly. The sync preview explains *why* each file is added or removed.
- **Auto-sync** — Devices can sync automatically the moment they're connected.
- **Broad device support** — Built-in profiles for Rockbox players, Garmin smartwatches, modern DAPs, Sony Walkman, generic MP3 players, car USB sticks, and audiobook/podcast devices, plus MTP phones. Transcoding profiles convert audio to a device-compatible format only when needed.
- **Fast Rockbox database sync** — Build and update the Rockbox tagcache on your computer as part of media sync, much faster than building it on the player. Incremental updates reuse existing metadata and skip unchanged database files while preserving playback history and ratings. When used with Navidrome, it synchronize ratings both ways.
- **iPods with Apple's software (alpha)** — Sync music, playlists, podcasts, audiobooks and covers straight into the iPod's own library, without iTunes, and send its plays back to your server. [Read this first](#ipods-with-apples-software-alpha).
- **Device management** — Initialize and edit devices, inspect storage, and configure name, icon, transcoding profile, music folder, and a separate playlist folder.
- **Manifest tracking** — A lossless `.hifimule.json.zst` manifest tracks synced files with repair, prune, and relink tools. Legacy JSON migrates on successful writes. [Display manifest contents](docs/development-guide.md#inspect-the-manifest) with the read-only Node.js inspector.
- **Scrobble bridge** — Reads Rockbox playback logs and reports listening history back to your media server.
- **System tray daemon** — Runs in the background with status indicators (idle, scanning, syncing, error).
- **Hardware-aware** — Validates path lengths and filename character sets for legacy devices.
- **Light on memory** — The native interface takes about 54 MB with the first page of a large library open, against 265–273 MB for the former web-based one, and 47–58 MB against more than 1 GB with 5,000 albums loaded ([how it was measured](docs/architecture-hifimule-cpui.md#memory-compared-with-the-tauri-interface), on macOS, without the daemon).
- **Multilanguage** — English, French, Spanish, and German.
- **Secure credentials** — Stores server credentials in a local, machine-bound encrypted vault, never in plain text.

## Screenshots

The library, artists and covers shown here are invented.

### Connect to your media server

![Jellyfin server detected on the login screen](docs/images/login-jellyfin-detected.png)

![OpenSubsonic server detected on the login screen](docs/images/login-opensubsonic-detected.png)

### Browse, configure, and sync

![Artist library with an empty sync basket](docs/images/library-artists-and-basket.png)

![Genre list with a filled basket and device controls](docs/images/library-genres-view.png)

![Device settings modal](docs/images/device-settings-modal.png)


![Sync under way](docs/images/sync-running-state.png)

### Play albums, preview tracks, and manage upcoming tracks

![Albums, with a track playing](docs/images/start-playing-album.png)

![Track preview](docs/images/preview-while-playing.png)

![Upcoming tracks](docs/images/upcoming-plays.png)

## Disclaimer

This software was developed with the assistance of AI and the BMAD Method. As an experienced software developer, I have thoroughly validated the code to ensure its quality and reliability.


## Architecture

```text
Native interface (Rust, CPUI)
    │ JSON-RPC 2.0 via authenticated loopback
    ▼
Rust daemon (playback, sync, providers, system tray)
    ├── HTTP/HTTPS → Jellyfin, Subsonic/OpenSubsonic, Audiobookshelf
    └── MSC/MTP    → portable devices
```

Two-process design: the daemon handles audio playback alongside sync, provider, and device operations while the interface is a detachable native window. A pluggable provider layer abstracts Jellyfin, Subsonic-compatible servers, and Audiobookshelf. The shared lifecycle library coordinates one daemon and one UI per profile and publishes the daemon's available loopback port in a private owner descriptor. Portable server identities travel with your devices.

For configurable USB copy buffers, staging limits and manifest checkpoint frequency, see [synchronization performance](docs/sync-performance.md).

For code and feature maps, start with the [project documentation index](docs/index.md). The [Audiobookshelf implementation map](docs/audiobookshelf-implementation.md) covers Books and Podcasts behavior and boundaries.

## Tech Stack

| Layer | Technology |
|-------|-----------|
| Daemon | Rust, Tokio, Axum, Reqwest, SQLite (rusqlite), tray-icon |
| Audio playback | FFmpeg decoding, CPAL audio output, Souvlaki media controls |
| Devices | Mass-storage (USB), MTP via libmtp |
| Interface | Rust, [CPUI](https://github.com/DEEIX-AI/cpui) |
| i18n | Shared `hifimule-i18n` catalog crate (en, fr, es, de) |
| Lifecycle | Shared `hifimule-lifecycle` crate for daemon/UI ownership and authenticated local discovery |
| Communication | JSON-RPC 2.0 over HTTP |
| Credentials | Machine-bound encrypted vault (ChaCha20-Poly1305) |
| Build | Cargo workspaces, Node scripts, cargo-packager, nfpm |

## Prerequisites

- **Rust** 1.99.1 (pinned in `rust-toolchain.toml`) ([rustup](https://rustup.rs/))
- **Node.js** 26.12.1 + **npm** 12.2.1 (Node pinned in `.nvmrc`) ([nodejs.org](https://nodejs.org/))
- Platform packages — see the [development guide](docs/development-guide.md#prerequisites)

HifiMule runs on Windows 10 or later, macOS 13 or later, and Linux x64 (Ubuntu 22.04 or later).

## Getting Started

```bash
# Clone
git clone --recurse-submodules <repository-url>
cd HifiMule

# Development (two terminals)
# Terminal 1 — daemon
npm run build:daemon -- run -p hifimule-daemon

# Terminal 2 — interface
cargo run -p hifimule-cpui
```

### Build for release

```bash
npm run build                           # Installers for this platform
node scripts/verify-cpui-packages.mjs   # Open and check them
npm run build:ui                        # Interface only
npm run build:daemon                    # Daemon only, with the controlled audio runtime
```

### Run tests

```bash
npm run build:daemon -- test --workspace   # All workspace tests
cargo test -p hifimule-cpui                # Interface only, without the audio runtime
node --test scripts/tests/*.test.mjs       # Build and packaging scripts
```

Use `npm run build:daemon -- <cargo arguments>` for daemon-related Cargo
commands. The wrapper provisions the pinned FFmpeg runtime and exports the
native build environment before Cargo starts. A raw `cargo build` cannot do
that early enough for dependency build scripts on Linux or Windows.

After updating an existing checkout, run `git submodule update --init --recursive`
to initialize the FFmpeg recipes. Normal builds download the checksum-pinned
FFmpeg 9.1-r1 prebuilt runtime; see
[the development guide](docs/development-guide.md#building-local-sync-encoders)
for intentional source builds.

## Project Structure

```
HifiMule/
├── hifimule-daemon/       # Rust background service
│   ├── src/
│   │   ├── main.rs            # Bootstrap, tray icon, event loop
│   │   ├── rpc.rs             # JSON-RPC 2.0 router
│   │   ├── providers/         # Jellyfin & Subsonic media clients
│   │   ├── server_manager.rs  # Multi-server configuration & identity
│   │   ├── playback/          # Audio decoding, output, sessions, and queue
│   │   ├── sync.rs            # Sync engine with delta + resume
│   │   ├── auto_fill/         # Auto-fill selection pipeline
│   │   ├── device/            # Device handling, incl. MTP (libmtp)
│   │   ├── device_io.rs       # Device file I/O
│   │   ├── transcoding.rs     # Audio transcoding
│   │   ├── scrobbler.rs       # Playback history tracking
│   │   ├── paths.rs           # Path validation for legacy devices
│   │   ├── vault.rs           # Encrypted credential vault
│   │   ├── db.rs              # SQLite persistence
│   │   ├── domain/            # Shared data models
│   │   └── tests.rs           # Integration tests
│   └── assets/                # Tray icons (idle, syncing, error)
│
├── hifimule-cpui/         # Desktop interface
│   ├── src/
│   │   ├── shell/             # Daemon start and discovery, single window
│   │   ├── client/            # JSON-RPC and artwork requests
│   │   ├── state/             # Basket, playback, auto-fill, sync logic
│   │   ├── screens/           # Library, basket, player, dialogs
│   │   └── widgets/           # Wrappers over CPUI
│   ├── packaging/             # Windows, macOS and Linux package files
│   └── tests/                 # Screens driven without a display
│
├── hifimule-i18n/         # Shared translation catalog (en, fr, es, de)
├── hifimule-lifecycle/    # One daemon and one interface per profile
├── assets/                # Logo and program icons
├── scripts/               # Build, packaging and release
│
└── docs/                      # Generated documentation
```

## How It Works

1. **Connect** — Add one or more media servers (Jellyfin, Navidrome, or any Subsonic-compatible server) in the Server Hub and log in
2. **Browse** — Navigate your library across nine browse modes, switching servers as you go
3. **Play** — Start an album or preview a track directly in HifiMule; use the playback controls and queue to manage your listening session
4. **Select** — Add items to the sync basket — one at a time, in bulk, or automatically with auto-fill
5. **Plug in** — Connect your portable device, initialize it, and configure its folders and transcoding profile
6. **Sync** — HifiMule calculates deltas and transfers only what's needed; syncs can resume or be cancelled
7. **Listen on the go** — Play music on your device; scrobble logs sync back to your media server

### Rockbox database sync

Skip the long database build on your player: HifiMule creates or updates the Rockbox tagcache on your computer after a successful media sync. It reads newly transferred audio's metadata locally and reuses existing metadata for unchanged tracks, making subsequent updates faster too. Existing indexed tracks outside HifiMule's management, playback history, resume positions, and ratings are preserved.

1. Connect your Rockbox player as a mounted USB mass-storage device.
2. Open device settings and choose **Rockbox** as the **Device mode**.
3. For a new database, select your Rockbox version (**4.0** or **3.15**) and the storage volume's path prefix.
4. Sync normally. HifiMule maintains the database even when no audio transfers are needed; check the sync result before ejecting.

Optionally enable **Sync ratings when supported** to exchange ratings with Navidrome. Rockbox must already be installed in the standard `.rockbox` location; MTP connections and custom database paths are unsupported. A first build still needs to scan existing audio that has no reusable metadata.

See the [Rockbox database and ratings guide](docs/rockbox-database.md) for storage prefixes, rating behavior, and recovery details.

### iPods with Apple's software (alpha)

HifiMule can sync to an iPod that still runs Apple's own software, without iTunes. Music, playlists, podcasts, audiobooks and covers go into the iPod's own library, and songs played on the iPod are reported to your server.

> **This is alpha software that writes to your iPod's music library.** So far it has been used on one real iPod, a 60 GB iPod video (model A147) on macOS. Other models, Windows and Linux have not been tried. Use an iPod whose content you can put back, and be ready to restore it with Apple's software.

| | |
|---|---|
| **May work** | iPods that appear as a drive on your computer. Recent models need a signed library, which has not been tried on a real one. |
| **Does not work** | iPhone, iPod touch, and iPods that do not appear as a drive |

1. Close iTunes or the Apple Devices app, and connect the iPod. It has to appear as a drive.
2. In HifiMule, initialize the iPod and choose **Apple (alpha)** as the **Device mode**. It is offered only when HifiMule recognizes the iPod.
3. Choose a profile: **Apple iPod** (AAC 256 kbps), **AAC 128 kbps** for small iPods, or **Apple Lossless**.
4. Start with one album. Eject the iPod before unplugging it, then check that it plays.

Music put there by other programs stays. Before its first change, HifiMule keeps a copy of the library on the iPod, as `iPod_Control/iTunes/iTunesDB.before-hifimule`.

**Please tell us how it went**, also when it works: [open an issue](https://github.com/HifiMule/HifiMule/issues) with the details of your iPod, which HifiMule writes to its log each time the iPod is connected. They start with `[iPod] Details for bug reports:`. To print the latest ones, connect the iPod with HifiMule running, then:

macOS, in Terminal:

```bash
grep -A 15 "Details for bug reports" ~/Library/Application\ Support/HifiMule/daemon.log | tail -16
```

Linux:

```bash
grep -A 15 "Details for bug reports" ~/.local/share/HifiMule/daemon.log | tail -16
```

Windows, in PowerShell:

```powershell
Select-String "Details for bug reports" "$env:APPDATA\HifiMule\daemon.log" -Context 0,15 | Select-Object -Last 1
```

They hold the model, firmware and library format, not the serial number. If nothing is printed, or a sync failed, see [reporting a problem with an iPod](docs/reporting-issues.md#ipods-with-apples-software).

### Listening in HifiMule

- Use an album’s play button to start listening on your computer. Control playback with pause/resume, previous/next, stop, and the seek bar.
- Use a track’s preview button to try it while browsing. **Return to session** takes you back to your main listening session.
- Use **Add to queue** on tracks to build your listening queue. Open the playback view to see listening history and **Upcoming** tracks, then move upcoming tracks up or down or remove them.
- Choose an **Audio output** from the playback controls to listen through your preferred device.

## Contributing

Contributions are welcome! Please open an issue to discuss changes before submitting a PR.
As I'm mostly using Windows and Mac OS for the development of HifiMule, I'm looking for feedback from Linux users.
I'm also looking for feedback from owners of various devices, as my collection is quite limited.

Before reporting a bug, see [how to collect logs and remove personal information](docs/reporting-issues.md) to help us diagnose the problem.

Have a device profile that works well with your player? [Share your profile](docs/sharing-device-profiles.md) in **🙌 Show and Tell** to help other users and contribute a candidate for a future built-in system profile.

## Acknowledgements

- [Jellyfin](https://jellyfin.org/) — Free software media server
- [Navidrome](https://www.navidrome.org/) — Open source music server, Subsonic-compatible
- [Audiobookshelf](https://audiobookshelf.org/) - Self-hosted audiobook and podcast server
- [CPUI](https://github.com/DEEIX-AI/cpui) — Native interface toolkit for Rust
- [Tauri](https://tauri.app/) and [Shoelace](https://shoelace.style/) — Basis of the interface up to 0.23
- [BMAD Method](https://github.com/bmad-code-org/BMAD-METHOD) - Breakthrough Method for Agile Ai Driven Development
