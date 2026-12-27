import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";

const root = resolve(import.meta.dirname, "../..");
const read = (path) => readFileSync(resolve(root, path), "utf8");
const manifest = JSON.parse(read("hifimule-daemon/audio-runtime.json"));
const appleSigningVariables = ["APPLE_CERTIFICATE", "APPLE_CERTIFICATE_PASSWORD", "APPLE_SIGNING_IDENTITY", "APPLE_ID", "APPLE_PASSWORD", "APPLE_TEAM_ID"];

function namedWorkflowStep(workflow, name) {
  workflow = workflow.replace(/\r\n?/g, "\n");
  const marker = `      - name: ${name}\n`;
  const start = workflow.indexOf(marker);
  assert.notEqual(start, -1, `workflow step must exist: ${name}`);
  const next = workflow.indexOf("\n      - name:", start + marker.length);
  return workflow.slice(start, next === -1 ? workflow.length : next);
}

test("named workflow steps are extracted with LF, CRLF, and CR line endings", () => {
  const fixture = [
    "jobs:",
    "  release:",
    "    steps:",
    "      - name: First step",
    "        run: echo first",
    "      - name: Second step",
    "        run: echo second",
  ].join("\n");
  const expected = "      - name: First step\n        run: echo first";
  for (const newline of ["\n", "\r\n", "\r"]) {
    assert.equal(namedWorkflowStep(fixture.replaceAll("\n", newline), "First step"), expected);
  }
});

test("controlled runtime is the signed FFmpeg 9.1 source on shipping targets only", () => {
  assert.equal(manifest.ffmpegRelease, "9.1");
  assert.equal(manifest.sourceSha256, "1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433");
  assert.deepEqual(manifest.abiVersions, {
    avcodec: "63.24.100",
    avformat: "63.16.100",
    avutil: "61.19.100",
    swresample: "7.6.100",
  });
  assert.deepEqual(Object.keys(manifest.verification).sort(), ["linuxX64", "macosArm64", "macosX64", "windowsX64"]);
  assert.ok(Object.values(manifest.verification).every((value) => value === "candidate-required"));
});

test("audio notices match the locked bindings and official source offer", () => {
  const notices = read("hifimule-daemon/THIRD_PARTY_AUDIO_NOTICES.md");
  for (const phrase of ["FFmpeg 9.1", "CPAL 0.18.2", "ffmpeg-next` 9.1.0", manifest.sourceSha256]) {
    assert.ok(notices.includes(phrase), `notice must include ${phrase}`);
  }
  assert.doesNotMatch(notices, /CPAL 0\.16\.0|Homebrew-derived FFmpeg/);
});

test("macOS builds provision controlled source and every platform verifies installed bundles", () => {
  const release = read(".github/workflows/release.yml");
  const build = read(".github/workflows/build.yml");
  assert.doesNotMatch(release, /brew install[^\n]*ffmpeg/);
  assert.doesNotMatch(build, /brew install[^\n]*ffmpeg/);
  assert.match(build, /macos-audio-runtime\.mjs env/);
  assert.match(release, /node scripts\/verify-cpui-packages\.mjs/);
  const verify = read("scripts/verify-cpui-packages.mjs");
  for (const platform of ["macos", "linux", "windows"]) assert.ok(verify.includes(`verifyAudio("${platform}"`), platform);
  assert.match(verify, /\$\{platform\}-audio-runtime\.mjs`, "verify-bundle"/);
  assert.match(read("scripts/prepare-sidecar.mjs"), /runDaemonBuild\(\)/);
  assert.match(read("scripts/build-daemon.mjs"), /ensureMacosAudioRuntime/);
});

test("shipping workflow makes platform signing optional but strict when configured", () => {
  const release = read(".github/workflows/release.yml");
  assert.match(release, /Configure optional Windows Authenticode signing/);
  assert.match(release, /Windows Authenticode credentials are not configured; building unsigned MSI and NSIS artifacts/);
  assert.match(release, /Authenticode verification will be skipped/);
  assert.match(release, /Windows Authenticode credentials are partially configured/);
  assert.match(release, /"thumbprint=\$\(\$Certificate\.Thumbprint\)" >> \$env:GITHUB_OUTPUT/);
  assert.match(release, /HIFIMULE_WINDOWS_CERTIFICATE_THUMBPRINT: \$\{\{ steps\.windows_signing\.outputs\.thumbprint \}\}/);
  assert.match(release, /steps\.windows_signing\.outputs\.enabled == 'true'/);
  assert.match(release, /Verify Windows Authenticode signatures/);
  assert.match(release, /Configure optional macOS Developer ID signing and notarization/);
  assert.match(release, /Apple signing and notarization credentials are not configured; building ad-hoc signed app and DMG artifacts/);
  assert.match(release, /Developer ID and notarization verification will be skipped/);
  assert.match(release, /Apple signing and notarization credentials are partially configured; missing:/);
  assert.match(release, /steps\.macos_signing\.outputs\.enabled == 'true'/);
  assert.match(release, /Verify macOS Developer ID and notarization/);
  assert.match(release, /'enabled=false' >> \$env:GITHUB_OUTPUT/);
  assert.match(release, /'enabled=true' >> \$env:GITHUB_OUTPUT/);
  assert.match(release, /echo 'enabled=false' >> "\$GITHUB_OUTPUT"/);
  assert.match(release, /echo 'enabled=true' >> "\$GITHUB_OUTPUT"/);
  assert.match(release, /value="\$\{!name:-\}"/);
  assert.match(release, /value\/\/\[\[:space:\]\]\//);
});

test("Linux packages use host GUI libraries and allow the lifecycle startup budget", () => {
  const config = JSON.parse(read("hifimule-ui/src-tauri/tauri.conf.json"));
  assert.deepEqual(config.bundle.linux.deb.depends, [
    "libmtp9",
    "libayatana-appindicator3-1 | libappindicator3-1",
    "libssl3 | libssl3t64",
    "libxdo3",
  ]);
  const runtime = read("scripts/linux-audio-runtime.mjs");
  assert.match(runtime, /The daemon's GUI and tray dependencies must resolve from the host/);
  assert.doesNotMatch(runtime, /for \(const name of inspectElf\(sidecar, target\)\.needed\)/);
  assert.match(read("hifimule-lifecycle/src/lib.rs"), /STARTUP_DEADLINE: Duration = Duration::from_secs\(30\)/);
  assert.match(read("hifimule-ui/src/main.ts"), /performance\.now\(\) \+ 30_000/);
});

test("only the signed macOS build receives the Apple credentials", () => {
  const release = read(".github/workflows/release.yml");
  const unsigned = namedWorkflowStep(release, "Build packages");
  const signed = namedWorkflowStep(release, "Build signed macOS packages");
  assert.match(signed, /if: steps\.macos_signing\.outputs\.enabled == 'true'$/m);
  assert.match(unsigned, /if: steps\.macos_signing\.outputs\.enabled != 'true'$/m);
  for (const step of [signed, unsigned]) assert.match(step, /run: node scripts\/package-cpui\.mjs$/m);
  for (const variable of appleSigningVariables) {
    const entry = new RegExp(`^\\s+${variable}:`, "gm");
    assert.doesNotMatch(unsigned, entry);
    assert.match(signed, entry);
    assert.equal([...release.matchAll(entry)].length, 2, `${variable} must appear only in the signing preflight and the signed build`);
  }
});

test("macOS bundles and nested programs are checked before the conditional trust checks", () => {
  const release = read(".github/workflows/release.yml").replace(/\r\n?/g, "\n");
  const verify = read("scripts/verify-cpui-packages.mjs");
  assert.match(verify, /"--verify", "--deep", "--strict", app/);
  assert.match(verify, /Sealed Resources/);
  assert.match(verify, /\["hifimule-daemon", "mediacheck"\]\) run\("codesign", \["--verify", "--strict"/);
  assert.match(verify, /\.dylib"\)\) run\("codesign", \["--verify", "--strict"/);
  const trust = namedWorkflowStep(release, "Verify macOS Developer ID and notarization");
  assert.match(trust, /^        if: startsWith\(matrix.platform, 'macos'\) && steps\.macos_signing\.outputs\.enabled == 'true'$/m);
  assert.match(trust, /set -euo pipefail/);
  assert.match(trust, /Authority=Developer ID Application:/);
  assert.match(trust, /spctl --assess --type execute/);
  assert.match(trust, /xcrun stapler validate "\$APP"/);
  assert.match(trust, /xcrun stapler validate "\$DMG"/);
  assert.ok(release.indexOf("node scripts/verify-cpui-packages.mjs") < release.indexOf(trust));
});
