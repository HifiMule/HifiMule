# HifiMule

Desktop app that plays music, audiobooks and podcasts from Jellyfin, Subsonic/Navidrome and Audiobookshelf,
and syncs them to portable players. Rust workspace, Node scripts for building and packaging.

## Architecture

| Part | Role |
| --- | --- |
| `hifimule-daemon` | Background program with the tray icon. Owns servers, credentials, playback, devices and sync |
| `hifimule-cpui` | The window, drawn with CPUI. Shows what the daemon says and sends what the user asks |
| `hifimule-lifecycle` | One daemon and one interface per profile: locks, discovery, activation. Used by both |
| `hifimule-i18n` | `catalog.json`: the words in English, French, Spanish and German. Used by both |
| `scripts` | Audio runtime, packaging, release, smoke tests |
| `assets` | Logo and program icons |

- The interface talks to the daemon by JSON-RPC on 127.0.0.1, with a port and token read from
  `runtime/owner.json`. Closing the window leaves the daemon running.
- Decisions about music, devices and sync belong to the daemon. Do not repeat them in the interface.
- Providers hide behind `MediaProvider` and its capabilities. Do not test for a server type in the interface.

Start reading at `docs/index.md`. For the interface: `docs/architecture-hifimule-cpui.md` and
`docs/component-inventory-hifimule-cpui.md`. For its looks: `DESIGN.md`. For what the product is: `PRODUCT.md`.

## Commands

```bash
npm run build:daemon -- build -p hifimule-daemon     # also: run, check, clippy, test
cargo build -p hifimule-cpui
cargo test -p hifimule-cpui                          # no daemon, no display
cargo clippy -p hifimule-cpui --all-targets -- -D warnings
cargo fmt -p hifimule-cpui
node --test scripts/tests/*.test.mjs
node scripts/package-cpui.mjs && node scripts/verify-cpui-packages.mjs
```

- **Never run plain `cargo` on the daemon or the whole workspace.** Use `npm run build:daemon -- …`, which
  prepares FFmpeg first.
- "larger updated load commands do not fit" on macOS: the checkout's path is too long. Set
  `HIFIMULE_FFMPEG_PREFIX` to a runtime installed by another checkout.
- Six decoder tests need `python3 experiments/playback-probe/generate-fixtures.py` once per checkout.
- The daemon crate is not formatted with rustfmt throughout. Format only the lines you change.

## Do not touch the user's own HifiMule

They probably use the app you are working on. When starting a daemon or the interface, set
`HIFIMULE_APP_DATA_DIR` to an absolute temporary folder, and stop only the processes you started. Without it
you would use their servers, database and devices. Do not run `scripts/smoke-tests` on their computer: these
scripts install and remove packages. To see the interface with data, use the example `fake_daemon`
(`docs/development-guide.md`, "With a made-up library").

## Interface: where things go

`state/` holds the rules, `screens/` draws, `app/` joins them.

- **`src/state`**: no CPUI drawing, no requests. Unit tests sit beside the code.
- **`src/screens`**: draws state and pushes `Action`s. Never calls the daemon.
- **`src/app`**: `act.rs` handles `Action`s, `receive.rs` handles `Message`s from the workers.
- **`src/widgets`**: wrappers over CPUI. Fix a shortcoming of CPUI here, once.
- **`src/theme.rs`**: every colour and size. **`src/text.rs`**: every word, from the catalog, in four languages.
- **`src/daemon.rs`**: the `Daemon` trait, the only way out. Its methods block, so call them from a worker
  thread and answer through `Mailbox`. The exceptions are `status`, `retry_needs_restart` and `close`.
- Answers can arrive late. Compare them with what is shown now, as the existing ones do, before using them.

## CPUI: what will surprise you

CPUI is immediate-mode: the code of a screen runs every frame, so do no slow work in it. It is pinned to an
exact version (`=0.4.3`, with `cpui-test`). Its API is young: read the source in `~/.cargo/registry` rather
than guessing. Upgrade only when asked.

- It draws on the processor. Keep the `opt-level = 3` lines for its crates in `Cargo.toml`. Draw only the rows
  in view; `a_large_library_draws_and_downloads_only_what_is_seen` guards this.
- It fades a control's `muted` colour in by setting its opacity. A translucent colour ends up opaque, white
  under white text. Use `theme::HOVER`.
- `Color::alpha` replaces the opacity, it does not multiply it.
- Buttons never wrap their words. In narrow panels use `widgets/long_button.rs`, and try German.
- Every window must be given its icon: `window_icon()` in `app.rs`. Otherwise Windows shows none.
- Only toasts are announced to screen readers. `app/announce.rs` does the rest.
- A clickable surface is not reachable by keyboard by itself: `widgets/press.rs`.
- `app_id("hifimule")` must stay equal to `StartupWMClass` in the Linux desktop entry.

**Tests.** `tests/` drives the real screens by role and name against the made-up daemon in `tests/support`.
Images in `tests/snapshots/macos` are compared on macOS only. After an intended change of looks, record the
ones concerned with `CPUI_UPDATE_SNAPSHOTS=1 cargo test -p hifimule-cpui --test looks -- <name>`, then look at
each. Never record them just to make a test pass.

## Names that must not change

- The packaged interface is called **`hifimule-ui`**, although the crate is `hifimule-cpui`. Shortcuts, login
  entries, the daemon and upgrades of installed versions depend on it.
- Likewise the Linux package `hifi-mule`, the identifier `hifimule.github.io`, the publisher "HifiMule Team"
  and the Windows `UpgradeCode`.
- There is no `hifimule-ui` folder any more. The former Tauri interface is in git at tag `v0.23.0`.

## When you change something

- Write a failing test first for a fault or new behaviour.
- New text needs all four languages. New RPC methods go into `docs/api-contracts-hifimule-daemon.md`.
- Update the page in `docs/` that describes what you changed. Write only figures you measured.
- To prepare a release, follow the `release` skill. Versions are changed by `scripts/bump-version.mjs` only.
