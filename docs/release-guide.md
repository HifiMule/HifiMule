# HifiMule — Release Guide

This guide covers candidate verification and draft release creation. Publishing is a separate, explicit release-manager action.

Releases package the CPUI interface, `hifimule-cpui`. Version 0.23.0 is the last one with the Tauri interface. `X.Y.Z` stands for the version being released.

## Updating the FFmpeg dependency

FFmpeg has an independent release lifecycle in `dependencies/ffmpeg-runtime`.
Initialize recipes with `rtk git submodule update --init --recursive`; its README
documents native builds and dependency releases.

For a dependency bump, publish a new `ffmpeg-<version>-r<revision>` release. Wait
for all four relocated archives to pass ABI/capability and encode/decode checks.
Update the submodule pointer to that producer commit, align build requirements in
`hifimule-daemon/audio-runtime.json`, download `release-manifest.json`, and run:

```bash
rtk node scripts/pin-audio-runtime.mjs /path/to/release-manifest.json
```

The generated `hifimule-daemon/audio-runtime-lock.json` pins release, producer
commit, build identity and each archive's SHA-256. Review/commit it with the
submodule pointer. Its presence activates prebuilt provisioning; never invent
checksums or activate before the producer assets validate. Verify immutable
HifiMule candidate packages on all four platforms before shipping. Keep the
existing installed-runtime, sidecar and license checks. Application playback
policy changes do not require an FFmpeg release.

## 1. Shipping contract

The release matrix has four independent rows. [`playback-evidence/release-contract-0.15.0.json`](playback-evidence/release-contract-0.15.0.json) keeps the machine-readable contract and evidence of `0.15.0` as history.

| Row | Supported floor | Packages | Certification boundary |
| --- | --- | --- | --- |
| Windows x64 | Windows 10 and Windows 11 x64 desktop | MSI and NSIS | No Windows ARM claim. Native API injection does not certify physical media keys. |
| Linux x64 | Ubuntu 22.04 x64 desktop; Fedora 44 for the RPM | deb, AppImage and RPM | Xvfb verifies lifecycle only; it does not certify physical output or media keys. |
| macOS x64 | macOS 13+ x64 | x64 app and DMG | Does not certify macOS ARM64. Ad-hoc signing is not notarization. |
| macOS ARM64 | macOS 13+ ARM64 | ARM64 app and DMG | Does not certify macOS x64. |

Every package is its own installation row. Architecture, VM, native-control injection, callback counters and virtual-output observations do not certify another architecture, physical media keys, or audible physical continuity.

CPUI needs macOS 13. The package check requires that minimum in `Info.plist`; it does not prove that every bundled library runs there. `libmtp` and `libusb` come from the build machine and are built for its macOS version, as in 0.23.0. Start a candidate on the oldest macOS you announce before you announce it.

The required same-host upgrade baseline is `0.23.0`, which the smoke tests download from its published release. Older direct upgrades are unsupported unless separately tested. Machine-bound credentials copied to another host are not upgrade evidence.

## 2. Prepare the version

- [ ] All intended changes are merged and the source commit is recorded.
- [ ] `Cargo.toml`, `Cargo.lock` and `hifimule-ui/src-tauri/tauri.conf.json` agree on `X.Y.Z` (`scripts/bump-version.mjs` changes all three for as long as `hifimule-ui` exists).
- [ ] The controlled audio-runtime manifest, source receipt and notices are present.
- [ ] The complete automated suite and platform bundle verifiers pass.
- [ ] If Windows signing is enabled, both Authenticode certificate secrets are available for MSI and NSIS.
- [ ] If macOS Developer ID signing is enabled, all Developer ID signing and notarization secrets are available for both macOS rows.
- [ ] The release notes of the first CPUI version repeat [what an upgrade does not carry over](deployment-guide.md#upgrading-from-023-or-earlier) and the new macOS minimum.
- [ ] Clean-install, `0.23.0` upgrade, provider, physical-output, accessibility and real-sync fixtures have named owners.

Distribution signing is optional. With no platform signing secrets, the workflow produces unsigned Windows artifacts and ad-hoc signed macOS apps and DMGs, and skips only the corresponding trust verification. Every macOS build must pass strict bundle signature verification, sealed-resource checks, and individual daemon and dylib signature verification. `scripts/package-cpui.mjs` signs from the inside out: libraries, daemon and MediaCheck, then the app, before the DMG is made. The same ad-hoc default applies to local builds. When configured, `APPLE_SIGNING_IDENTITY` replaces the ad-hoc signature and turns the hardened runtime on; the app and the DMG are then notarized and stapled. On Windows the interface, the daemon, MediaCheck, the MSI and the setup program are signed; the private FFmpeg DLLs are not. Ad-hoc builds leave the hardened runtime disabled because its library validation rejects the bundled libraries without a shared Team ID. A partial credential set is a configuration error and fails before packaging. Unsigned Windows builds can trigger SmartScreen warnings, and ad-hoc signed macOS builds are not notarized or Developer ID trusted and can trigger Gatekeeper warnings or require an explicit user override. Missing target hardware, provider fixtures or other required results remain blockers.

For a local signed build, set these variables and run `rtk node scripts/package-cpui.mjs`:

| Platform | Variables |
| --- | --- |
| macOS | `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID`; also `APPLE_CERTIFICATE` and `APPLE_CERTIFICATE_PASSWORD` when the certificate is not in a keychain |
| Windows | `HIFIMULE_WINDOWS_CERTIFICATE_THUMBPRINT`, for a certificate in the current user's store |

When signing a macOS build fails, cargo-packager may print the Apple or certificate password with the failed
command. GitHub Actions masks its secrets; do not share the log of a local signed build.

## 3. Build a non-publishing candidate

Run **Actions → Release → Run workflow** and supply:

- `candidate_ref`: an exact commit SHA or immutable ref.
- `candidate_version`: the version in `Cargo.toml`, `X.Y.Z`.

To try a branch before it is merged, also choose that branch under **Use workflow from**: the workflow file itself comes from there.

The workflow checks out that ref, verifies the version, builds all four rows with `scripts/package-cpui.mjs`, opens every package with `scripts/verify-cpui-packages.mjs`, records SHA-256 sums and the source revision, and uploads one immutable artifact per row, `hifimule-candidate-X.Y.Z-<row>`. It does not create a tag or release. The release path uses the same steps, and uploads to the draft only after those checks pass.

The smoke jobs then install each candidate twice:

| Package | On a clean machine | Over 0.23.0 |
| --- | --- | --- |
| MSI, setup program (NSIS) | yes | yes, one entry must remain in the installed apps |
| deb | yes, without any web view library | yes, one package must remain |
| DMG, x64 and ARM64 | yes | yes, the app is replaced |
| AppImage, RPM | opened and checked only | not tried |

The upgrade jobs start 0.23.0, create a device profile, close the window and leave the old daemon running. They then install the candidate and require that profile in the new version. AppImage launch, RPM installation, and changing from the MSI to the setup program or back stay manual evidence, and no row inherits another package's result.

Candidate artifacts expire from CI storage, so material physical-continuity captures and final evidence must be copied to the approved immutable release-evidence store with URI, SHA-256, capture metadata and retention policy.

## 4. Required gates

Automated smoke proves installation, launch, authenticated daemon health, UI attachment and basic lifecycle behavior. It does not prove decoding, audible playback, physical media keys, output continuity, accessibility, upgrades, migration recovery, or physical-device sync.

Before a release decision, each package row must link:

- artifact filename, SHA-256, exact source revision and lockfile/runtime identity;
- OS/architecture and clean-install or same-host upgrade environment;
- loaded native versions and paths, explicit signed or `not-configured` distribution status, and packaged-license results;
- supported Jellyfin and OpenSubsonic/Subsonic playback outcomes;
- lifecycle, physical output, physical media keys, accessibility, migration, real-sync coexistence and bounded-resource outcomes;
- every limitation/blocker, owner, rationale and final row decision.

A missing or failed required row makes the mechanically derived aggregate decision a blocker. A passing row never hides another row's failure.

## 5. Create the draft release

Only after candidate gates are complete, create and push the matching tag from the verified commit:

```bash
git tag vX.Y.Z <verified-commit-sha>
git push origin vX.Y.Z
```

The tag path first prepares a **draft** release in one job. It verifies that the remote tag still resolves to the triggering commit, reuses the matching draft or creates it, and passes its release ID to all four platform builds. Existing draft notes are preserved. A matching published release is rejected. The builds check out the triggering commit rather than following a tag that could move during the run. Manual candidate builds bypass these release operations.

Runs for the same tag are serialized without canceling the active run. GitHub concurrency retains only one pending run; it is not an unlimited queue. Rerunning failed jobs reuses the prepared release ID and revalidates the live draft and tag before packaging; rerunning the entire workflow finds the existing draft again. Do not move the tag or publish the draft while builds are running: these API checks cannot lock out external changes. If a tag was moved, start a new run from the intended tag event instead of rerunning an older event, and require every platform to succeed before accepting its artifacts.

If preparation fails, packaging does not begin. Review the reported operation, HTTP status, request ID and tag/revision context. A `403 Resource not accessible by integration` is an authorization failure, not evidence of a platform-specific build problem. Centralizing creation removes independent creation attempts from the matrix but cannot guarantee resolution of GitHub authorization failures. Confirm the job has `contents: write` and the tag exists at the expected commit; do not publish the draft or introduce a broader credential as a workaround. After a creation error, preparation checks once for a matching draft in case another actor created it, then fails if no usable draft exists.

The release workflow must remain draft-only. Confirm that the MSI, NSIS, deb, AppImage, RPM, x64 DMG and ARM64 DMG are present; a partial matrix is a blocker. Rerunning a platform replaces its files in the draft. The `.app.tar.gz` archives of earlier releases are no longer produced.

The called smoke workflow installs the release packages. Review its logs as lifecycle evidence only, then link the separately recorded manual and installed-playback evidence.

Draft-release smoke tests require `contents: write` on both the release workflow's reusable-workflow caller and `smoke-test.yml`. GitHub hides draft releases from tokens without push access, so reducing either side to `contents: read` makes an existing draft appear missing. The smoke tests only download and test assets; they do not publish the draft. Candidate calls grant the same permission ceiling because they invoke the same reusable workflow.

## Fedora RPM verification for current builds

Linux builds include an x86_64 RPM intended for Fedora 44. It does not inherit
DEB or AppImage desktop qualification.
The Ubuntu release build provisions `libarchive-tools` and `rpm`, extracts the RPM with `bsdtar`
and runs the same installed private-native-closure verifier before candidate
upload. Candidate checksums and artifact uploads include the RPM automatically.

For a local Fedora build, follow the Development Guide, then inspect and extract
the actual artifact (replace the filename):

```bash
rtk rpm -qp --requires target/cpui-package/x86_64-unknown-linux-gnu/out/HifiMule-X.Y.Z-1.x86_64.rpm
rtk rpm -qpl target/cpui-package/x86_64-unknown-linux-gnu/out/HifiMule-X.Y.Z-1.x86_64.rpm
rtk mkdir -p /tmp/hifimule-rpm-root
rtk rpm2cpio target/cpui-package/x86_64-unknown-linux-gnu/out/HifiMule-X.Y.Z-1.x86_64.rpm > /tmp/hifimule-rpm.cpio
cd /tmp/hifimule-rpm-root
rtk cpio -idm --no-absolute-filenames < /tmp/hifimule-rpm.cpio
cd <repository>
rtk node scripts/linux-audio-runtime.mjs verify-bundle x86_64-unknown-linux-gnu /tmp/hifimule-rpm-root
```

Use a fresh extraction directory. The verifier checks the daemon RUNPATH,
private FFmpeg ABI, transitive native closure, manifest and notices. Record RPM
metadata, architecture, launcher and resources separately. Before describing
Fedora desktop support as qualified, record clean installation and both menu
surfaces using the Deployment Guide checklist; GNOME requires enabled
AppIndicator shell integration. A shell without that integration cannot qualify
tray visibility or actions. Native results remain distinct from configuration
and regression-test results.

## 6. Publish or reject

The release manager derives the aggregate decision from the per-package records. Publish only when every required row passes. A signed row must include a verified signing identity and pass the Windows Authenticode or macOS Developer ID/notarization checks; a row without distribution credentials (including ad-hoc signed macOS) must record signing status `not-configured` without an identity and must not be described as trusted by SmartScreen or Gatekeeper. Otherwise keep the draft unpublished and record `blocker` or a narrowly scoped `unsupported` disposition with owner and rationale.

Downgrade is not automatically rollback-safe. Preserve a backup before migration testing and document the exact supported recovery procedure without claiming erased device state as success.

### GNOME tray setup verification

The Fedora RPM carries a soft recommendation for
`gnome-shell-extension-appindicator`. Query the built artifact with
`rpm -qp --recommends <artifact.rpm>` and confirm the package is recommended,
not added to the required dependencies. Installation does not activate the
extension: log out and back in, then enable AppIndicator in Extensions.

Verify hydrated onboarding and the normal app with no active GNOME tray host:
setup guidance should offer the extension page, Check again and session dismissal.
Enable the extension and check again to confirm the notice disappears. A failed
or inconclusive D-Bus check must not initially claim missing support. UI/native
mock tests qualify these transitions only; real tray visibility and menu actions
require an AppIndicator-enabled desktop and separate recorded evidence.
