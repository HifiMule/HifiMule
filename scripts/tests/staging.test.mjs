import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { stagingDirectories } from "../staging.mjs";
import { stageWindowsAudioRuntime } from "../windows-audio-runtime.mjs";
import { fakeWindowsRuntime } from "./support/windows-runtime.mjs";

const root = resolve(import.meta.dirname, "../..");

test("staging keeps today's Tauri folders unless a folder is requested", () => {
  const tauri = join(root, "hifimule-ui/src-tauri");
  for (const env of [{}, { HIFIMULE_STAGING_DIR: "" }]) {
    assert.deepEqual(stagingDirectories(env), {
      sidecars: join(tauri, "sidecars"), bundledLibs: join(tauri, "bundled-libs"), forTauri: true,
    });
  }
});

test("a requested staging folder is resolved from the project root", () => {
  assert.deepEqual(stagingDirectories({ HIFIMULE_STAGING_DIR: "target/cpui" }), {
    sidecars: join(root, "target/cpui/sidecars"), bundledLibs: join(root, "target/cpui/bundled-libs"), forTauri: false,
  });
  assert.equal(stagingDirectories({ HIFIMULE_STAGING_DIR: resolve("/elsewhere") }).sidecars, resolve("/elsewhere/sidecars"));
});

test("Windows FFmpeg libraries go to the requested folder and leave the Tauri folder alone", (t) => {
  const prefix = fakeWindowsRuntime("x86_64-pc-windows-msvc");
  const staging = mkdtempSync(join(tmpdir(), "hifimule-staging-"));
  const previous = process.env.HIFIMULE_STAGING_DIR;
  process.env.HIFIMULE_STAGING_DIR = staging;
  t.after(() => {
    if (previous === undefined) delete process.env.HIFIMULE_STAGING_DIR; else process.env.HIFIMULE_STAGING_DIR = previous;
    for (const path of [prefix, staging]) rmSync(path, { recursive: true, force: true });
  });
  const tauri = join(root, "hifimule-ui/src-tauri/bundled-libs");
  const before = existsSync(tauri) ? readdirSync(tauri) : [];
  stageWindowsAudioRuntime(prefix, "x86_64-pc-windows-msvc");
  assert.ok(readdirSync(join(staging, "bundled-libs")).includes("avcodec-63.dll"));
  assert.deepEqual(existsSync(tauri) ? readdirSync(tauri) : [], before);
});

test("no staging script names the Tauri folder itself", () => {
  for (const name of ["prepare-sidecar", "bundle-macos-libs", "linux-audio-runtime", "windows-audio-runtime"]) {
    const source = readFileSync(join(root, `scripts/${name}.mjs`), "utf8");
    assert.match(source, /stagingDirectories\(/, name);
    assert.doesNotMatch(source, /["'/]bundled-libs["'],?\s*\)|src-tauri/, name);
  }
});
