import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { ensureAppImageRuntime } from "../appimage-runtime.mjs";

test("an AppImage runtime that is not the pinned one is refused and removed", (t) => {
  const cacheDir = mkdtempSync(join(tmpdir(), "hifimule-appimage-runtime-"));
  t.after(() => rmSync(cacheDir, { recursive: true, force: true }));
  let source;
  assert.throws(() => ensureAppImageRuntime({
    arch: "x64",
    cacheDir,
    download: (url, destination) => { source = url; writeFileSync(destination, "not the pinned runtime"); },
  }), /checksum mismatch/);
  assert.match(source, /^https:\/\/github\.com\/AppImage\/type2-runtime\/releases\/download\/\d+\/runtime-x86_64$/);
  assert.ok(existsSync(cacheDir));
  assert.deepEqual(readdirSync(cacheDir), []);
});

test("an architecture without a pinned AppImage runtime is refused", () => {
  assert.throws(() => ensureAppImageRuntime({ arch: "ia32" }), /Unsupported AppImage architecture: ia32/);
});
