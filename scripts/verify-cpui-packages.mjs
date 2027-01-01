#!/usr/bin/env node
// Opens every installer written by package-cpui.mjs without installing it, and
// checks that the interface, the daemon and mediacheck are inside together with
// the private libraries they need:
//
//   node scripts/verify-cpui-packages.mjs [folder]

import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { macosMinimumVersion, packagerTargets } from "./package-cpui.mjs";

const root = resolve(import.meta.dirname, "..");

export function expectedInstallers(target) {
  if (target.includes("apple")) return [".dmg"];
  if (target.includes("windows")) return [".msi", "-setup.exe"];
  return [".deb", ".AppImage", ".rpm"];
}

export function findInstallers(folder, target) {
  const names = readdirSync(folder);
  return Object.fromEntries(expectedInstallers(target).map((suffix) => {
    const found = names.filter((name) => name.endsWith(suffix));
    if (found.length !== 1) throw new Error(`Expected exactly one *${suffix} in ${folder}, found ${found.length}`);
    return [suffix, join(folder, found[0])];
  }));
}

export function requirePrograms(folder, ext = "") {
  for (const name of ["hifimule-ui", "hifimule-daemon", "mediacheck"]) {
    if (!existsSync(join(folder, `${name}${ext}`))) throw new Error(`Missing ${name}${ext} in ${folder}`);
  }
}

function run(command, args, options = {}) {
  console.log(`> ${command} ${args.join(" ")}`);
  return execFileSync(command, args, { cwd: root, stdio: "inherit", ...options });
}
const verifyAudio = (platform, target, folder) => run("node", [`scripts/${platform}-audio-runtime.mjs`, "verify-bundle", target, folder]);

// bsdtar: rpm2cpio on Ubuntu 22.04 rejects some valid packages.
export const extractRpm = (rpm, folder, extractor = "bsdtar") => run(extractor, ["-xf", rpm, "-C", folder]);

function verifyMacos(target, dmg, work) {
  const volume = join(work, "volume");
  mkdirSync(volume);
  run("hdiutil", ["attach", dmg, "-readonly", "-nobrowse", "-noautoopen", "-mountpoint", volume], { stdio: "ignore" });
  try {
    const app = join(volume, "HifiMule.app");
    requirePrograms(join(app, "Contents/MacOS"));
    verifyAudio("macos", target, app);
    const minimum = execFileSync("plutil", ["-extract", "LSMinimumSystemVersion", "raw", "-o", "-", join(app, "Contents/Info.plist")], { encoding: "utf8" }).trim();
    if (minimum !== macosMinimumVersion) throw new Error(`The application asks for macOS ${minimum} instead of ${macosMinimumVersion}`);
    run("codesign", ["--verify", "--deep", "--strict", app]);
    // codesign writes its description to the error stream.
    if (!spawnSync("codesign", ["-dv", "--verbose=2", app], { encoding: "utf8" }).stderr.includes("Sealed Resources")) throw new Error("The application signature does not seal its resources");
    for (const name of ["hifimule-daemon", "mediacheck"]) run("codesign", ["--verify", "--strict", join(app, "Contents/MacOS", name)]);
    // --deep treats the libraries in Resources as data.
    const libraries = join(app, "Contents/Resources/bundled-libs");
    for (const name of readdirSync(libraries)) if (name.endsWith(".dylib")) run("codesign", ["--verify", "--strict", join(libraries, name)]);
  } finally {
    run("hdiutil", ["detach", volume], { stdio: "ignore" });
  }
}

function verifyLinux(target, installers, work) {
  const folder = (name) => { const path = join(work, name); mkdirSync(path); return path; };
  const deb = folder("deb"), rpm = folder("rpm"), appimage = folder("appimage");
  run("dpkg-deb", ["-x", installers[".deb"], deb]);
  run("rpm", ["-qp", "--requires", installers[".rpm"]]);
  extractRpm(installers[".rpm"], rpm);
  run(installers[".AppImage"], ["--appimage-extract"], { cwd: appimage, stdio: "ignore" });
  for (const path of [deb, rpm, join(appimage, "squashfs-root")]) {
    requirePrograms(join(path, "usr/bin"));
    verifyAudio("linux", target, path);
  }
}

/** What was not checked, for the closing message. */
const skipped = [];

const askElevated = () => execFileSync("pwsh", ["-NoProfile", "-Command",
  "([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)",
], { encoding: "utf8" });

// Windows lets only an administrator share a folder. CI always is one, and never leaves the check out.
export function sharesFolder(env, ask = askElevated) {
  if (env.CI) return true;
  const answer = ask().trim();
  if (!["True", "False"].includes(answer)) throw new Error(`Cannot tell whether this is an administrator: "${answer}"`);
  return answer === "True";
}

function verifyWindows(target, msi, work) {
  const folder = join(work, "msi");
  mkdirSync(folder);
  // msiexec wants the quotes around the value only, which Node does not produce.
  run("msiexec.exe", ["/a", `"${msi}"`, "/qn", `TARGETDIR="${folder}"`], { windowsVerbatimArguments: true });
  const daemon = readdirSync(folder, { recursive: true, withFileTypes: true }).find((entry) => entry.name === "hifimule-daemon.exe");
  if (!daemon) throw new Error("The MSI does not contain hifimule-daemon.exe");
  requirePrograms(daemon.parentPath, ".exe");
  verifyAudio("windows", target, folder);
  if (!sharesFolder(process.env)) {
    skipped.push("mediacheck on a network share, which needs a terminal opened as administrator");
    return;
  }
  run("pwsh", ["-File", "scripts/smoke-tests/check-mediacheck-windows-shares.ps1", "-MediaCheck", join(daemon.parentPath, "mediacheck.exe")]);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  const target = execFileSync("rustc", ["-vV"], { encoding: "utf8" }).match(/^host: (\S+)$/m)?.[1];
  if (!packagerTargets.includes(target)) throw new Error(`HifiMule is not packaged for ${target}`);
  const installers = findInstallers(resolve(process.argv[2] ?? join(root, "target/cpui-package", target, "out")), target);
  const work = mkdtempSync(join(tmpdir(), "hifimule-cpui-verify-"));
  try {
    if (target.includes("apple")) verifyMacos(target, installers[".dmg"], work);
    else if (target.includes("windows")) verifyWindows(target, installers[".msi"], work);
    else verifyLinux(target, installers, work);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
  console.log(`Verified: ${Object.values(installers).join(", ")}`);
  for (const check of skipped) console.warn(`NOT CHECKED: ${check}`);
}
