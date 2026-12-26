#!/usr/bin/env node
// Builds the CPUI interface, the daemon and mediacheck, and packages them for
// the current platform:
//
//   node scripts/package-cpui.mjs            build, stage and package
//   node scripts/package-cpui.mjs sign-app   internal: called by cargo-packager
//
// Needs cargo-packager, and nfpm for the rpm, on PATH (or CARGO_PACKAGER and
// NFPM). Installers are written to target/cpui-package/<target>/out.

import { execFileSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { basename, join, posix, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(import.meta.dirname, "..");
const packaging = join(root, "hifimule-cpui/packaging");
// Shared with the Tauri application for as long as both interfaces ship.
const shared = join(root, "hifimule-ui/src-tauri");
const homepage = "https://github.com/HifiMule/HifiMule";
const description = "HifiMule UI";
const programs = ["hifimule-daemon", "mediacheck"];
const linuxPackageName = "hifi-mule";

export const packagerTargets = Object.freeze([
  "aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu",
]);

// The interface opens these itself with dlopen: ldd and the packaging tools do
// not see them, and without them no window appears. `bundled` marks the ones an
// AppImage must carry; the others belong to every desktop system, and AppImages
// must use the system's copy.
const linuxDisplayLibraries = [
  { file: "libX11.so.6", deb: "libx11-6", rpm: "libX11" },
  { file: "libX11-xcb.so.1", deb: "libx11-xcb1", rpm: "libX11-xcb" },
  { file: "libxcb.so.1", deb: "libxcb1", rpm: "libxcb" },
  { file: "libXcursor.so.1", deb: "libxcursor1", rpm: "libXcursor", bundled: true },
  { file: "libXi.so.6", deb: "libxi6", rpm: "libXi", bundled: true },
  { file: "libxkbcommon.so.0", deb: "libxkbcommon0", rpm: "libxkbcommon", bundled: true },
  { file: "libxkbcommon-x11.so.0", deb: "libxkbcommon-x11-0", rpm: "libxkbcommon-x11", bundled: true },
  { file: "libwayland-client.so.0", deb: "libwayland-client0", rpm: "libwayland-client" },
  { file: "libfontconfig.so.1", deb: "libfontconfig1", rpm: "fontconfig" },
];

const icon = (name) => join(shared, "icons", name);
const notices = [
  [join(root, "hifimule-daemon/audio-runtime.json"), "audio-runtime.json"],
  [join(root, "hifimule-daemon/THIRD_PARTY_AUDIO_NOTICES.md"), "THIRD_PARTY_AUDIO_NOTICES.md"],
];

function libraries(stage) {
  return readdirSync(join(stage, "bundled-libs"))
    .filter((name) => !name.startsWith("."))
    .sort()
    .map((name) => [join(stage, "bundled-libs", name), name]);
}

// The daemon looks for its private libraries in /usr/lib/HifiMule/bundled-libs.
// In an AppImage, linuxdeploy redirects every program to usr/lib instead.
function linuxPrivateFiles(stage, folder = "/usr/lib/HifiMule/bundled-libs") {
  return [
    ...notices.map(([src, name]) => [src, `/usr/lib/HifiMule/${name}`]),
    ...libraries(stage).map(([src, name]) => [src, `${folder}/${name}`]),
  ];
}

// deb and rpm only: an AppImage installs nothing outside itself.
function linuxSystemFiles() {
  return [
    [join(packaging, "linux/HifiMule.desktop"), "/usr/share/applications/HifiMule.desktop"],
    [join(shared, "linux/hifimule-daemon.desktop"), "/etc/xdg/autostart/hifimule-daemon.desktop"],
  ];
}

function infoPlist(version, stage) {
  const source = readFileSync(join(shared, "Info.plist"), "utf8");
  // cargo-packager would otherwise use the build time as the bundle version.
  const entry = `    <key>CFBundleVersion</key>\n    <string>${version}</string>\n</dict>`;
  const path = join(stage, "Info.plist");
  writeFileSync(path, source.replace(/<\/dict>(?=\s*<\/plist>)/, entry));
  return path;
}

export function packagerConfig({ target, version, stage, out, appimageLibraries = [] }) {
  const config = {
    name: "hifimule-ui",
    productName: "HifiMule",
    version,
    identifier: "hifimule.github.io",
    publisher: "HifiMule Team",
    authors: ["HifiMule"],
    description,
    homepage,
    targetTriple: target,
    binariesDir: join(stage, "bin"),
    outDir: out,
    binaries: [{ path: "hifimule-ui", main: true }],
    externalBinaries: programs.map((name) => join(stage, "sidecars", name)),
    icons: ["32x32.png", "128x128.png", "128x128@2x.png"].map(icon),
  };
  const resources = (folder) => [
    ...notices.map(([src, name]) => ({ src, target: name })),
    ...libraries(stage).map(([src, name]) => ({ src, target: `${folder}${name}` })),
  ];
  if (target.includes("apple-darwin")) {
    const app = join(out, "HifiMule.app");
    return {
      ...config,
      formats: ["app", "dmg"],
      icons: [icon("icon.icns")],
      resources: resources("bundled-libs/"),
      // No signingIdentity: cargo-packager then always enables the hardened
      // runtime, and an ad-hoc signed daemon could not load its libraries.
      beforeEachPackageCommand: `"${process.execPath}" "${fileURLToPath(import.meta.url)}" sign-app "${app}"`,
      macos: { minimumSystemVersion: "13.0", infoPlistPath: infoPlist(version, stage) },
    };
  }
  if (target.includes("windows")) {
    return {
      ...config,
      formats: ["wix", "nsis"],
      icons: [icon("icon.ico")],
      resources: resources(""),
      windows: { allowDowngrades: true },
      wix: {
        template: join(packaging, "windows/main.wxs"),
        fragmentPaths: [join(shared, "wix/startup-fragment.wxs")],
        componentGroupRefs: ["StartupRegistryGroup"],
      },
      nsis: {
        template: join(packaging, "windows/installer.nsi"),
        installerIcon: icon("icon.ico"),
        installMode: "currentUser",
      },
    };
  }
  return {
    ...config,
    formats: ["deb", "appimage"],
    linux: { generateDesktopEntry: false },
    deb: {
      packageName: linuxPackageName,
      depends: [
        "libmtp9", "libayatana-appindicator3-1 | libappindicator3-1", "libssl3 | libssl3t64", "libxdo3", "libgtk-3-0 | libgtk-3-0t64",
        ...linuxDisplayLibraries.map(({ deb }) => deb),
      ],
      files: Object.fromEntries([...linuxPrivateFiles(stage), ...linuxSystemFiles()]),
    },
    appimage: {
      files: Object.fromEntries([
        ...linuxPrivateFiles(stage, "/usr/lib"),
        [join(packaging, "linux/HifiMule.desktop"), "/usr/share/applications/hifimule-ui.desktop"],
        ...appimageLibraries.map((path) => [path, `/usr/lib/${basename(path)}`]),
      ]),
    },
  };
}

// cargo-packager has no rpm format.
export function nfpmConfig({ target, version, stage }) {
  const file = (mode) => ([src, dst]) => ({ src, dst, file_info: { mode } });
  const icons = [["32x32.png", "32x32"], ["128x128.png", "128x128"], ["128x128@2x.png", "256x256@2"]]
    .map(([name, size]) => [icon(name), `/usr/share/icons/hicolor/${size}/apps/hifimule-ui.png`]);
  return {
    name: linuxPackageName,
    arch: "amd64",
    platform: "linux",
    version,
    release: "1",
    maintainer: "HifiMule",
    vendor: "HifiMule Team",
    description,
    homepage,
    license: "GPL-3.0-or-later",
    depends: ["gtk3", "libappindicator-gtk3", "libmtp", "openssl-libs", "libxdo", ...linuxDisplayLibraries.map(({ rpm }) => rpm)],
    recommends: ["gnome-shell-extension-appindicator"],
    contents: [
      ...[[join(stage, "bin/hifimule-ui"), "/usr/bin/hifimule-ui"],
        ...programs.map((name) => [join(stage, "sidecars", `${name}-${target}`), `/usr/bin/${name}`])].map(file(0o755)),
      ...[...linuxPrivateFiles(stage), ...linuxSystemFiles(), ...icons].map(file(0o644)),
    ],
  };
}

export function publishedName(name) {
  return name.replace(/^hifimule-ui_/, "HifiMule_").replace(/_x86_64\.AppImage$/, "_amd64.AppImage");
}

export function uiBuildEnv(target, env = process.env) {
  if (target !== "x86_64-pc-windows-msvc") return { ...env };
  const key = "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS";
  return { ...env, [key]: [env[key], "-C target-feature=+crt-static"].filter(Boolean).join(" ") };
}

export function packagerEnv(target, stage, env = process.env) {
  // Without a desktop session, the disk image must not be arranged through Finder.
  if (target.includes("apple")) return { ...env, CI: env.CI ?? "true" };
  if (!target.includes("linux")) return { ...env };
  // linuxdeploy looks up the libraries of the daemon before they are in place.
  return { ...env, LD_LIBRARY_PATH: [posix.join(stage, "bundled-libs"), env.LD_LIBRARY_PATH].filter(Boolean).join(":") };
}

function run(command, args, options = {}) {
  console.log(`> ${command} ${args.join(" ")}`);
  return execFileSync(command, args, { cwd: root, stdio: "inherit", ...options });
}

function hostTarget() {
  const host = execFileSync("rustc", ["-vV"], { encoding: "utf8" }).match(/^host: (\S+)$/m)?.[1];
  if (!packagerTargets.includes(host)) throw new Error(`HifiMule is not packaged for ${host}`);
  return host;
}

function workspaceVersion() {
  const version = readFileSync(join(root, "Cargo.toml"), "utf8").match(/^version = "([^"]+)"/m)?.[1];
  if (!version) throw new Error("Cannot read the workspace version from Cargo.toml");
  return version;
}

function findAppimageLibraries() {
  const cache = execFileSync("ldconfig", ["-p"], { encoding: "utf8" });
  return linuxDisplayLibraries.filter(({ bundled }) => bundled).map(({ file, deb }) => {
    const line = cache.split("\n").find((entry) => entry.trim().startsWith(`${file} (`) && entry.includes("x86-64"));
    if (!line) throw new Error(`${file} is needed for the AppImage; install ${deb}`);
    return line.slice(line.indexOf("=>") + 2).trim();
  });
}

// The libraries and the two programs were signed when they were staged. Signing
// the application last seals them.
function signApp(app) {
  if (process.env.CARGO_PACKAGER_FORMAT !== "dmg") return;
  run("codesign", ["--force", "--sign", "-", app]);
  run("codesign", ["--verify", "--deep", "--strict", app]);
}

async function buildPackages() {
  const target = hostTarget();
  const version = workspaceVersion();
  // Before the long build, so that a missing library is reported at once.
  const appimageLibraries = target.includes("linux") ? findAppimageLibraries() : [];
  const base = join(root, "target/cpui-package", target);
  const stage = join(base, "stage"), out = join(base, "out");
  for (const folder of [stage, out]) {
    rmSync(folder, { recursive: true, force: true });
    mkdirSync(folder, { recursive: true });
  }

  const env = { ...process.env, HIFIMULE_STAGING_DIR: stage };
  delete env.HIFIMULE_SKIP_SIDECAR_PREP;
  run("node", ["scripts/prepare-sidecar.mjs"], { env });

  run("cargo", ["build", "--release", "--locked", "--package", "hifimule-cpui", "--target", target], { env: uiBuildEnv(target) });
  const ext = target.includes("windows") ? ".exe" : "";
  mkdirSync(join(stage, "bin"));
  // The installed program keeps the name that shortcuts, launchers and the daemon use.
  const ui = join(stage, "bin", `hifimule-ui${ext}`);
  copyFileSync(join(root, "target", target, "release", `hifimule-cpui${ext}`), ui);
  chmodSync(ui, 0o755);

  const input = { target, version, stage, out, appimageLibraries };
  const configPath = join(stage, "packager.json");
  writeFileSync(configPath, `${JSON.stringify(packagerConfig(input), null, 2)}\n`);
  const toolEnv = packagerEnv(target, stage);
  if (target.includes("linux")) {
    const { ensureAppImageRuntime } = await import("./run-tauri.mjs");
    toolEnv.LDAI_RUNTIME_FILE = ensureAppImageRuntime();
  }
  run(process.env.CARGO_PACKAGER ?? "cargo-packager", ["--config", configPath], { env: toolEnv });

  if (target.includes("linux")) {
    const rpmPath = join(stage, "nfpm.json");
    writeFileSync(rpmPath, `${JSON.stringify(nfpmConfig(input), null, 2)}\n`);
    run(process.env.NFPM ?? "nfpm", ["package", "--config", rpmPath, "--packager", "rpm", "--target", join(out, `HifiMule-${version}-1.x86_64.rpm`)]);
  }

  for (const name of readdirSync(out)) if (publishedName(name) !== name) renameSync(join(out, name), join(out, publishedName(name)));
  console.log(`Packages in ${out}:`);
  for (const name of readdirSync(out)) if (!name.startsWith(".")) console.log(`  ${name}`);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  if (process.argv[2] === "sign-app") signApp(process.argv[3]);
  else await buildPackages();
}
