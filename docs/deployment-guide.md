# HifiMule — Build and Deployment Guide

**Last Updated:** 2027-01-01 | **Workspace version:** 0.23.0

HifiMule is installed as a desktop application with a bundled daemon. It does not deploy to a hosted server. The interface (`hifimule-cpui`) and the daemon use `hifimule-lifecycle` to locate the user's private app-data profile and coordinate ownership after installation.

## Build pipeline

| Workflow | Trigger | Purpose |
| --- | --- | --- |
| `.github/workflows/build.yml` | Pull requests and pushes to `main` | Cross-platform playback evidence and build/runtime regression checks |
| `.github/workflows/release.yml` | `v*` tag or manual candidate dispatch | Four platform rows, packaged artifacts and checksums; tag path prepares a draft release |
| `.github/workflows/smoke-test.yml` | Called by release or manual dispatch | Installs each package on a clean machine and over 0.23.0, then runs the lifecycle smoke test |

The release matrix covers Windows x64, Linux x64, macOS x64, and macOS ARM64. The release guide lists the MSI/NSIS, deb/AppImage/RPM and architecture-specific DMG output, signing behavior, evidence requirements, and the `0.23.0` same-host upgrade baseline.

## Native runtime and package sequence

The daemon uses FFmpeg, CPAL, and platform audio libraries. `node scripts/package-cpui.mjs` does the whole sequence for the current platform: it provisions the audio runtime, builds the daemon, MediaCheck and the interface, stages them with their private libraries, then calls cargo-packager, and nfpm for the RPM. Packages are written to `target/cpui-package/<target>/out`. `node scripts/verify-cpui-packages.mjs` opens them and checks programs, libraries, notices and signatures; CI runs both. Platform prerequisites and local commands are in the [Development Guide](./development-guide.md).

On Linux the packaging script sets `NO_STRIP=1` for linuxdeploy: its bundled strip cannot read the RELR sections used by some newer system libraries. When invoking cargo-packager directly for an existing stage, set `NO_STRIP=1` as well; the normal packaging script also supplies the staged library path and pinned AppImage runtime.

## Upgrading from 0.23 or earlier

Version 0.23.0 is the last one with the Tauri interface. Later versions install over it: same MSI upgrade
code, same Linux package name, same macOS bundle identifier. No web view is needed any more, so WebView2,
WebKitGTK and libsoup are no longer dependencies. macOS 13 is the new minimum.

Servers, credentials, playback data, device profiles and everything stored on devices are kept, because
they belong to the daemon. Three things lived in the web view's private storage and are not carried over:

- a basket that was never saved to a device; baskets saved to a device come back when it is connected;
- a language chosen by hand; the interface follows the first preferred language of the system, or
  `HIFIMULE_LANG`;
- snapshot saves that were still waiting to be sent to a server.

Send pending saves and connect the device once with the old version before upgrading if they matter.

On Windows the installer stops the running daemon. On macOS and Linux the old daemon keeps running, and the
new interface works with it, until you choose Quit in the tray menu or log out. Quit once after the upgrade
to use the new daemon.

On Windows, upgrade with the same kind of installer as before. The MSI installs for the whole machine and
the setup program for one user, so changing from one to the other can leave two installations. Uninstall
the first one before changing.

## Release decision

Candidate dispatch builds an immutable ref without creating a tag or published release. A tag run prepares a draft and attaches package artifacts. Publishing is a separate release-manager action after all required package rows pass. Automated smoke establishes installation, launch, authenticated health, UI attachment, and basic lifecycle only. It does not establish audible physical playback, hardware media keys, real-device MTP/MSC sync, or provider-specific listening continuity. See the [Release Guide](./release-guide.md) for the exact gates and evidence contract.

## Fedora 44 x86_64 RPM

Install the built artifact with `sudo dnf install ./HifiMule-X.Y.Z-1.x86_64.rpm`
(use the actual filename under `target/cpui-package/x86_64-unknown-linux-gnu/out/`).
DNF resolves the Fedora runtime dependencies: GTK3 and libappindicator-gtk3 for the
tray, libmtp, openssl-libs, libxdo, and the X11, Wayland, xkbcommon and fontconfig
libraries of the window. The package includes a desktop launcher, UI, daemon,
private audio libraries, manifest and notices; host FFmpeg is not required.

The Fedora RPM recommends `gnome-shell-extension-appindicator` as an optional,
soft dependency; it is not required, and DNF may omit weak dependencies. On
Fedora GNOME, install it with `sudo dnf install gnome-shell-extension-appindicator`.
Log out and log back in after installation, then enable AppIndicator using the
Extensions application. On other GNOME distributions, use the
[AppIndicator extension page](https://extensions.gnome.org/extension/615/appindicator-support/).
Package installation and extension activation are separate: installing the
library or package alone does not enable a tray host. HifiMule shows dismissible
setup guidance after hydration only when GNOME's StatusNotifier host is confirmed
missing. Check again refreshes detection; temporary bus failures are inconclusive.
HifiMule does not install packages, enable extensions or execute these commands.
Desktop environments with a built-in indicator host can provide the tray directly.

For desktop qualification, launch from both the desktop entry and terminal,
open a media card, list row and track context menu, choose Add to playlist, and
check Escape, outside-click and scroll dismissal. Open the daemon tray and test
Open UI, playback settings, audio output and Quit in an isolated test profile.
Record Fedora version, GNOME version, Wayland/X11, enabled extensions, artifact
checksum and source revision. Use `HIFIMULE_APP_DATA_DIR` with an absolute
temporary directory for diagnosis without changing the normal media profile.

RPM extraction and automated interface tests do not certify installed desktop menus.
The DEB lifecycle smoke remains a separate result; Fedora clean installation,
upgrade, rendering and tray actions require their own evidence.

## Operational state

RPM and DEB installations register `/etc/xdg/autostart/hifimule-daemon.desktop`.
At the next graphical login, the desktop launches `/usr/bin/hifimule-daemon`
in the signed-in user's session, without opening the Hub. Startup occurs during
graphical-session initialization, with access to the user's session services.
Quit stops the daemon for that session; it is not automatically restarted. Opening the Hub
again can start it normally. Portable AppImage builds start on manual launch.

To disable login startup for your account, create
`~/.config/autostart/hifimule-daemon.desktop` (or use `$XDG_CONFIG_HOME/autostart`
when configured) containing:

```ini
[Desktop Entry]
Type=Application
Name=HifiMule Daemon
Hidden=true
```

This user override survives package upgrades. Remove the override to enable
startup again; uninstalling the package removes the system entry. This follows
the [XDG autostart specification](https://specifications.freedesktop.org/autostart/latest/).
To verify installed startup, log out and back in without opening the Hub, check
that `pgrep -a -u "$USER" -x hifimule-daemon` shows the daemon, then open the Hub
and confirm it attaches to the same process. Repeat with the user override and
confirm the daemon stays stopped until an explicit launch.

The app stores server metadata, credentials, playback data, and lifecycle runtime records in the user's app-data profile. The daemon binds an available loopback port and publishes it privately; installed clients must attach through the lifecycle descriptor and authenticated health check. Device manifests live on devices and remain portable across machines through deterministic server IDs. Backup and migration checks should treat machine-local vault state and device manifests separately.
