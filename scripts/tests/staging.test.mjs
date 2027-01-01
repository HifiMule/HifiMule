import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { stagingDirectories } from "../staging.mjs";
import { stageWindowsAudioRuntime } from "../windows-audio-runtime.mjs";
import { fakeWindowsRuntime } from "./support/windows-runtime.mjs";

const root = resolve(import.meta.dirname, "../..");

test("staging stays in the build folder unless a folder is requested", () => {
  for (const env of [{}, { HIFIMULE_STAGING_DIR: "" }]) {
    assert.deepEqual(stagingDirectories(env), {
      sidecars: join(root, "target/staging/sidecars"), bundledLibs: join(root, "target/staging/bundled-libs"),
    });
  }
});

test("a requested staging folder is resolved from the project root", () => {
  assert.deepEqual(stagingDirectories({ HIFIMULE_STAGING_DIR: "target/cpui" }), {
    sidecars: join(root, "target/cpui/sidecars"), bundledLibs: join(root, "target/cpui/bundled-libs"),
  });
  assert.equal(stagingDirectories({ HIFIMULE_STAGING_DIR: resolve("/elsewhere") }).sidecars, resolve("/elsewhere/sidecars"));
});

test("Windows FFmpeg libraries go to the requested folder", (t) => {
  const prefix = fakeWindowsRuntime("x86_64-pc-windows-msvc");
  const staging = mkdtempSync(join(tmpdir(), "hifimule-staging-"));
  const previous = process.env.HIFIMULE_STAGING_DIR;
  process.env.HIFIMULE_STAGING_DIR = staging;
  t.after(() => {
    if (previous === undefined) delete process.env.HIFIMULE_STAGING_DIR; else process.env.HIFIMULE_STAGING_DIR = previous;
    for (const path of [prefix, staging]) rmSync(path, { recursive: true, force: true });
  });
  stageWindowsAudioRuntime(prefix, "x86_64-pc-windows-msvc");
  assert.ok(readdirSync(join(staging, "bundled-libs")).includes("avcodec-63.dll"));
});

test("every staging script asks for its folder", () => {
  for (const name of ["prepare-sidecar", "bundle-macos-libs", "linux-audio-runtime", "windows-audio-runtime"]) {
    const source = readFileSync(join(root, `scripts/${name}.mjs`), "utf8");
    assert.match(source, /stagingDirectories\(/, name);
    assert.doesNotMatch(source, /["'/]bundled-libs["'],?\s*\)/, name);
  }
});
