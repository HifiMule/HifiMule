import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, isAbsolute, join, resolve } from "node:path";
import test from "node:test";
import { nfpmConfig, notarizationCommands, packagerConfig, packagerTargets, publishedName, packagerEnv, signingFrom, uiBuildEnv } from "../package-cpui.mjs";
import { extractRpm, findInstallers, requirePrograms, sharesFolder } from "../verify-cpui-packages.mjs";

const root = resolve(import.meta.dirname, "../..");
// Windows checks text files out with CRLF.
const read = (path) => readFileSync(join(root, path), "utf8").replaceAll("\r\n", "\n");
const linux = "x86_64-unknown-linux-gnu";
const windows = "x86_64-pc-windows-msvc";
const mac = "aarch64-apple-darwin";
const privateFiles = ["audio-runtime.json", "THIRD_PARTY_AUDIO_NOTICES.md"];

function stageFor(t, target, libraries) {
  const stage = mkdtempSync(join(tmpdir(), "hifimule-cpui-stage-"));
  t.after(() => rmSync(stage, { recursive: true, force: true }));
  const ext = target.includes("windows") ? ".exe" : "";
  for (const folder of ["bin", "sidecars", "bundled-libs"]) mkdirSync(join(stage, folder));
  writeFileSync(join(stage, "bin", `hifimule-ui${ext}`), "ui");
  for (const name of ["hifimule-daemon", "mediacheck"]) writeFileSync(join(stage, "sidecars", `${name}-${target}${ext}`), name);
  for (const name of [...libraries, ".gitkeep"]) writeFileSync(join(stage, "bundled-libs", name), name);
  return { target, version: "1.2.3", stage, out: join(stage, "out") };
}

test("every platform keeps the installed identity of version 0.23.0", (t) => {
  for (const target of [linux, windows, mac]) {
    const config = packagerConfig(stageFor(t, target, []));
    assert.equal(config.productName, "HifiMule");
    assert.equal(config.identifier, "hifimule.github.io");
    assert.equal(config.publisher, "HifiMule Team");
    assert.equal(config.version, "1.2.3");
    assert.deepEqual(config.binaries.map(({ path, main }) => [basename(path), main]), [["hifimule-ui", true]]);
    assert.deepEqual(config.externalBinaries.map((path) => basename(path)), ["hifimule-daemon", "mediacheck"]);
  }
});

test("every file the packager reads is an absolute path that exists", (t) => {
  for (const target of [linux, windows, mac]) {
    const input = stageFor(t, target, ["library"]);
    const config = packagerConfig(input);
    const sources = [
      ...config.icons,
      ...(config.resources ?? []).map(({ src }) => src),
      ...Object.keys(config.deb?.files ?? {}),
      ...Object.keys(config.appimage?.files ?? {}),
      ...(config.wix ? [config.wix.template, ...config.wix.fragmentPaths, config.nsis.template, config.nsis.installerIcon] : []),
      ...(config.macos ? [config.macos.infoPlistPath] : []),
    ];
    for (const path of sources) {
      assert.ok(isAbsolute(path), path);
      assert.ok(existsSync(path), path);
    }
  }
});

test("macOS keeps its private libraries in Resources/bundled-libs", (t) => {
  const config = packagerConfig(stageFor(t, mac, ["libavcodec.63.dylib"]));
  assert.deepEqual(config.resources.map(({ target }) => target).sort(), [...privateFiles, "bundled-libs/libavcodec.63.dylib"].sort());
  assert.deepEqual(config.formats, ["app", "dmg"]);
  assert.equal(config.macos.minimumSystemVersion, "13.0");
  // cargo-packager would force the hardened runtime, which rejects ad-hoc signed private libraries.
  assert.equal(config.macos.signingIdentity, undefined);
  assert.match(config.beforeEachPackageCommand, /package-cpui\.mjs" sign-app /);
});

test("macOS bundle metadata carries the network notice and the release version", (t) => {
  const plist = readFileSync(packagerConfig(stageFor(t, mac, [])).macos.infoPlistPath, "utf8");
  assert.match(plist, /<key>NSLocalNetworkUsageDescription<\/key>/);
  assert.match(plist, /<key>CFBundleVersion<\/key>\s*<string>1\.2\.3<\/string>/);
});

test("Windows installs the private DLLs beside the programs", (t) => {
  const config = packagerConfig(stageFor(t, windows, ["avcodec-63.dll", "avutil-61.dll"]));
  assert.deepEqual(config.resources.map(({ target }) => target).sort(), [...privateFiles, "avcodec-63.dll", "avutil-61.dll"].sort());
  assert.deepEqual(config.formats, ["wix", "nsis"]);
  assert.equal(config.nsis.installMode, "currentUser");
  assert.equal(config.windows.allowDowngrades, true);
  assert.deepEqual(config.wix.componentGroupRefs, ["StartupRegistryGroup"]);
});

test("Linux packages keep the daemon's private folder, login entry and launcher", (t) => {
  const input = stageFor(t, linux, ["libavcodec.so.63"]);
  const { deb, appimage, resources, linux: desktop } = packagerConfig(input);
  assert.equal(resources, undefined, "cargo-packager's resource folder is outside the daemon RUNPATH");
  assert.equal(desktop.generateDesktopEntry, false);
  const installed = (files) => Object.values(files).map((path) => path.replace(/^\//, "")).sort();
  const shared = [...privateFiles.map((name) => `usr/lib/HifiMule/${name}`), "usr/lib/HifiMule/bundled-libs/libavcodec.so.63"];
  assert.deepEqual(installed(deb.files), [...shared, "etc/xdg/autostart/hifimule-daemon.desktop", "usr/share/applications/HifiMule.desktop"].sort());
  // linuxdeploy looks the launcher up by the main program's name.
  // It also points every program at usr/lib, so the private libraries must be there, not in bundled-libs.
  assert.deepEqual(installed(appimage.files), [
    ...privateFiles.map((name) => `usr/lib/HifiMule/${name}`), "usr/lib/libavcodec.so.63", "usr/share/applications/hifimule-ui.desktop",
  ].sort());

  const rpm = nfpmConfig(input);
  assert.deepEqual(rpm.contents.map(({ dst }) => dst.replace(/^\//, "")).sort(), [
    ...installed(deb.files),
    ...["hifimule-ui", "hifimule-daemon", "mediacheck"].map((name) => `usr/bin/${name}`),
    ...["32x32", "128x128", "256x256@2"].map((size) => `usr/share/icons/hicolor/${size}/apps/hifimule-ui.png`),
  ].sort());
  for (const entry of rpm.contents) assert.equal(entry.file_info.mode, entry.dst.startsWith("/usr/bin/") ? 0o755 : 0o644, entry.dst);
});

test("Linux packages upgrade the published ones and no longer need a web view", (t) => {
  const input = stageFor(t, linux, []);
  const { deb } = packagerConfig(input);
  const rpm = nfpmConfig(input);
  // Names read from the published 0.23.0 deb and rpm.
  assert.equal(deb.packageName, "hifi-mule");
  assert.equal(rpm.name, "hifi-mule");
  assert.equal(rpm.version, "1.2.3");
  assert.equal(rpm.release, "1");
  assert.equal(rpm.license, "GPL-3.0-or-later");
  for (const depends of [deb.depends, rpm.depends]) {
    assert.doesNotMatch(depends.join(" "), /webkit|soup/);
    assert.match(depends.join(" "), /mtp/);
    assert.match(depends.join(" "), /gtk/);
    assert.match(depends.join(" "), /appindicator/);
  }
});

test("Linux packages declare the display libraries the interface loads by itself", (t) => {
  // Opened with dlopen, so neither the packaging tools nor ldd report them.
  const input = { ...stageFor(t, linux, []), appimageLibraries: ["/usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0"] };
  const { deb, appimage } = packagerConfig(input);
  for (const name of [
    "libx11-6", "libx11-xcb1", "libxcb1", "libxcursor1", "libxi6", "libxkbcommon0", "libxkbcommon-x11-0", "libwayland-client0", "libfontconfig1",
  ]) assert.ok(deb.depends.includes(name), name);
  const rpm = nfpmConfig(input);
  for (const name of [
    "libX11", "libX11-xcb", "libxcb", "libXcursor", "libXi", "libxkbcommon", "libxkbcommon-x11", "libwayland-client", "fontconfig",
  ]) assert.ok(rpm.depends.includes(name), name);
  assert.equal(appimage.files["/usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0"], "/usr/lib/libxkbcommon-x11.so.0");
});

test("the desktop launcher matches the window the interface opens", () => {
  const appId = read("hifimule-cpui/src/app.rs").match(/\.app_id\("([^"]+)"\)/)[1];
  assert.match(read("hifimule-cpui/packaging/linux/HifiMule.desktop"), new RegExp(`^StartupWMClass=${appId}$`, "m"));
});

test("installers are published under the file names users already know", () => {
  assert.deepEqual([
    "hifimule-ui_1.2.3_amd64.deb", "hifimule-ui_1.2.3_x86_64.AppImage", "hifimule-ui_1.2.3_x64_en-US.msi",
    "hifimule-ui_1.2.3_x64-setup.exe", "HifiMule_1.2.3_aarch64.dmg",
  ].map(publishedName), [
    "HifiMule_1.2.3_amd64.deb", "HifiMule_1.2.3_amd64.AppImage", "HifiMule_1.2.3_x64_en-US.msi",
    "HifiMule_1.2.3_x64-setup.exe", "HifiMule_1.2.3_aarch64.dmg",
  ]);
});

test("only the released targets are packaged", () => {
  assert.deepEqual([...packagerTargets].sort(), [mac, "x86_64-apple-darwin", windows, linux].sort());
});

test("the Windows interface does not need the Visual C++ runtime installed", () => {
  assert.match(uiBuildEnv(windows, {}).CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS, /target-feature=\+crt-static/);
  assert.equal(uiBuildEnv(linux, {}).CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS, undefined);
});

test("the MSI upgrades the published 0.23.0 MSI", () => {
  const template = read("hifimule-cpui/packaging/windows/main.wxs");
  // UpgradeCode read from the published HifiMule_0.23.0_x64_en-US.msi.
  assert.match(template, /UpgradeCode="43045E78-2850-5CF5-80B2-554E4CB0AB78"/);
  assert.doesNotMatch(template, /TauriLanguage|TauriCodepage|main_binary_path|webview|EdgeUpdate/i);
  assert.doesNotMatch(template, /<ShortcutProperty/, "Warning 1946: the daemon sets the shortcut identity");
});

test("the setup program stops, registers and removes the daemon", () => {
  const script = read("hifimule-cpui/packaging/windows/installer.nsi");
  const section = (name) => script.slice(script.indexOf(`Section ${name}`), script.indexOf("SectionEnd", script.indexOf(`Section ${name}`)));
  const install = section("Install"), uninstall = section("Uninstall");
  assert.ok(install.indexOf('CheckIfAppIsRunning "hifimule-daemon.exe"') >= 0);
  assert.ok(install.indexOf('CheckIfAppIsRunning "hifimule-daemon.exe"') < install.indexOf("File "));
  assert.match(install, /WriteRegStr HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "\$\{PRODUCTNAME\}" "\$INSTDIR\\hifimule-daemon\.exe"/);
  assert.match(install, /WriteRegStr HKCU "Software\\HifiMule" "InstallDir" "\$INSTDIR"/);
  assert.ok(uninstall.indexOf('hifimule-daemon.exe" --quit') >= 0);
  assert.ok(uninstall.indexOf('hifimule-daemon.exe" --quit') < uninstall.indexOf("Delete "));
  assert.match(uninstall, /DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "\$\{PRODUCTNAME\}"/);
  assert.match(uninstall, /DeleteRegValue HKCU "Software\\HifiMule" "InstallDir"/);
  // The shortcut of 0.23.0 sits directly in the Start menu; a second one must not appear beside it.
  assert.doesNotMatch(script, /AppStartMenuFolder/);
  assert.match(script, /CreateShortcut "\$SMPROGRAMS\\\$\{PRODUCTNAME\}\.lnk"/);
  assert.match(script, /ApplicationID::Set "\$SMPROGRAMS\\\$\{PRODUCTNAME\}\.lnk" "\$\{IDENTIFIER\}"/);
});

test("the MSI starts the daemon at login and waits for it to stop before removing it", () => {
  const fragment = read("hifimule-cpui/packaging/windows/startup-fragment.wxs");
  assert.match(fragment, /<RegistryValue[\s\S]*?Name="HifiMule"[\s\S]*?Value="\[INSTALLDIR\]hifimule-daemon\.exe"/);
  assert.match(fragment, /Id="StopHifiMuleDaemon"[\s\S]*?--quit[\s\S]*?Return="check"/);
  assert.match(fragment, /Action="StopHifiMuleDaemon" Before="InstallValidate">Installed</);
  assert.match(fragment, /Id="RegisterHifiMuleShortcutIdentity"[\s\S]*?--set-shortcut-appid[\s\S]*?Return="check"/);
  assert.match(fragment, /Action="RegisterHifiMuleShortcutIdentity" After="CreateShortcuts">NOT REMOVE</);
});

test("installed Linux packages start only the daemon at desktop login", () => {
  const [header, ...lines] = read("hifimule-cpui/packaging/linux/hifimule-daemon.desktop").trim().split("\n");
  const fields = Object.fromEntries(lines.map((line) => [line.slice(0, line.indexOf("=")), line.slice(line.indexOf("=") + 1)]));
  assert.equal(header, "[Desktop Entry]");
  assert.equal(fields.Type, "Application");
  assert.equal(fields.Exec, "/usr/bin/hifimule-daemon");
  assert.equal(fields.TryExec, fields.Exec);
  assert.equal(fields.Terminal, "false");
  assert.notEqual(fields.Hidden, "true");
  for (const name of ["OnlyShowIn", "NotShowIn", "DBusActivatable"]) assert.equal(fields[name], undefined, name);
});

const appleCredentials = { APPLE_SIGNING_IDENTITY: "Developer ID Application: Example (TEAM)", APPLE_ID: "id@example.test", APPLE_PASSWORD: "app-password", APPLE_TEAM_ID: "TEAM" };

test("packages are signed for distribution only when the credentials are complete", () => {
  assert.equal(signingFrom(mac, {}), undefined);
  // GitHub passes an empty value for a secret that does not exist.
  assert.equal(signingFrom(mac, { APPLE_SIGNING_IDENTITY: "", APPLE_ID: " " }), undefined);
  assert.deepEqual(signingFrom(mac, appleCredentials), { appleIdentity: appleCredentials.APPLE_SIGNING_IDENTITY });
  assert.throws(() => signingFrom(mac, { ...appleCredentials, APPLE_PASSWORD: "" }), /missing: APPLE_PASSWORD$/);
  assert.throws(() => signingFrom(mac, { APPLE_ID: "id@example.test" }), /missing: APPLE_SIGNING_IDENTITY, APPLE_PASSWORD, APPLE_TEAM_ID$/);
  assert.equal(signingFrom(windows, {}), undefined);
  assert.equal(signingFrom(windows, appleCredentials), undefined);
  assert.deepEqual(signingFrom(windows, { HIFIMULE_WINDOWS_CERTIFICATE_THUMBPRINT: "ab12" }), { windowsThumbprint: "ab12" });
  assert.throws(() => signingFrom(windows, { HIFIMULE_WINDOWS_CERTIFICATE_THUMBPRINT: "ab'; rm" }), /not a certificate thumbprint/);
  assert.equal(signingFrom(linux, { ...appleCredentials, HIFIMULE_WINDOWS_CERTIFICATE_THUMBPRINT: "ab12" }), undefined);
});

test("a Developer ID signs every program and is not replaced by the ad-hoc signature", (t) => {
  const config = packagerConfig({ ...stageFor(t, mac, []), signing: { appleIdentity: "Developer ID Application: Example (TEAM)" } });
  assert.equal(config.macos.signingIdentity, "Developer ID Application: Example (TEAM)");
  assert.equal(config.beforeEachPackageCommand, undefined);
  assert.equal(config.macos.minimumSystemVersion, "13.0");
});

test("an unsigned macOS build hides the Apple credentials from the packager", () => {
  const env = packagerEnv(mac, "/stage", { ...appleCredentials, APPLE_CERTIFICATE: "x", APPLE_CERTIFICATE_PASSWORD: "y", PATH: "/bin" });
  assert.deepEqual(Object.keys(env).filter((name) => name.startsWith("APPLE_")), []);
  assert.equal(env.PATH, "/bin");
  const signed = packagerEnv(mac, "/stage", appleCredentials, { appleIdentity: "id" });
  assert.equal(signed.APPLE_PASSWORD, "app-password");
});

test("the disk image is notarized and carries its own ticket", () => {
  assert.deepEqual(notarizationCommands("/out/HifiMule.dmg", appleCredentials), [
    ["notarytool", "submit", "/out/HifiMule.dmg", "--wait", "--apple-id", "id@example.test", "--password", "app-password", "--team-id", "TEAM"],
    ["stapler", "staple", "/out/HifiMule.dmg"],
    ["stapler", "validate", "/out/HifiMule.dmg"],
  ]);
});

test("Windows installers are signed with the imported certificate", (t) => {
  const input = stageFor(t, windows, []);
  assert.equal(packagerConfig(input).windows.certificateThumbprint, undefined);
  assert.deepEqual(packagerConfig({ ...input, signing: { windowsThumbprint: "ab12" } }).windows, {
    allowDowngrades: true, certificateThumbprint: "ab12", digestAlgorithm: "sha256", timestampUrl: "http://timestamp.digicert.com",
  });
});

test("RPM verification reads a real package and refuses a damaged one", { skip: process.platform === "win32" }, (t) => {
  // macOS tar is libarchive's bsdtar; Ubuntu installs the bsdtar executable explicitly.
  const extractor = process.platform === "darwin" ? "/usr/bin/tar" : "bsdtar";
  const available = spawnSync(extractor, ["--version"], { encoding: "utf8" });
  if (available.error?.code === "ENOENT" && !process.env.CI) return t.skip("libarchive-tools is not installed");
  assert.equal(available.status, 0);
  const folder = mkdtempSync(join(tmpdir(), "hifimule rpm "));
  t.after(() => rmSync(folder, { recursive: true, force: true }));
  const fixture = join(root, "scripts/tests/fixtures/rpm/rpm-rs-0.16.0.rpm");
  assert.equal(createHash("sha256").update(readFileSync(fixture)).digest("hex"), "57886c7ed2136f563e42a1c9386bf5cd5263e02e3aad97ae07fd2ab274adc154");
  extractRpm(fixture, folder, extractor);
  assert.equal(readFileSync(join(folder, "usr/share/hifimule-fixture/payload.txt"), "utf8"), "RPM extraction regression\n");
  const damaged = join(folder, "damaged.rpm");
  writeFileSync(damaged, "invalid RPM archive");
  assert.throws(() => extractRpm(damaged, folder, extractor));
});

test("verification refuses missing, duplicate or incomplete installers", (t) => {
  const folder = mkdtempSync(join(tmpdir(), "hifimule-cpui-out-"));
  t.after(() => rmSync(folder, { recursive: true, force: true }));
  const add = (name) => writeFileSync(join(folder, name), "");
  add("HifiMule_1.2.3_amd64.deb"); add("HifiMule_1.2.3_amd64.AppImage");
  assert.throws(() => findInstallers(folder, linux), /exactly one \*\.rpm .* found 0/);
  add("HifiMule-1.2.3-1.x86_64.rpm");
  assert.equal(basename(findInstallers(folder, linux)[".deb"]), "HifiMule_1.2.3_amd64.deb");
  add("old.deb");
  assert.throws(() => findInstallers(folder, linux), /exactly one \*\.deb .* found 2/);

  add("hifimule-ui"); add("hifimule-daemon");
  assert.throws(() => requirePrograms(folder), /Missing mediacheck/);
  add("mediacheck");
  requirePrograms(folder);
});

// linuxdeploy resolves the daemon with ldd before the libraries are in place.
test("the Linux packager finds the private libraries of the daemon", () => {
  const env = packagerEnv("x86_64-unknown-linux-gnu", "/stage", { LD_LIBRARY_PATH: "/prior" });
  assert.equal(env.LD_LIBRARY_PATH, "/stage/bundled-libs:/prior");
  assert.equal(packagerEnv("x86_64-unknown-linux-gnu", "/stage", {}).LD_LIBRARY_PATH, "/stage/bundled-libs");
  assert.equal(packagerEnv("aarch64-apple-darwin", "/stage", {}).LD_LIBRARY_PATH, undefined);
});

test("Linux AppImage packaging avoids linuxdeploy's outdated strip", () => {
  assert.equal(packagerEnv(linux, "/stage", {}).NO_STRIP, "1");
  assert.equal(packagerEnv(mac, "/stage", {}).NO_STRIP, undefined);
});

test("the network share check is left out only for a local user without administrator rights", () => {
  assert.equal(sharesFolder({}, () => "False\r\n"), false);
  assert.equal(sharesFolder({}, () => "True\r\n"), true);
  // In CI it always runs, and fails if it cannot.
  assert.equal(sharesFolder({ CI: "true" }, () => "False\r\n"), true);
  // An answer that is neither is no reason to leave a check out.
  assert.throws(() => sharesFolder({}, () => ""), /administrator/);
});
