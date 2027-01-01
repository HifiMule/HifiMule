import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

const script = resolve(import.meta.dirname, "../bump-version.mjs");

test("a version bump changes the workspace and its crates, and nothing else", (t) => {
  const folder = mkdtempSync(join(tmpdir(), "hifimule-bump-"));
  t.after(() => rmSync(folder, { recursive: true, force: true }));
  writeFileSync(join(folder, "Cargo.toml"), '[workspace]\n\n[workspace.package]\nversion = "1.2.3"\n\n[workspace.dependencies]\nother = { version = "1.2.3" }\n');
  writeFileSync(join(folder, "Cargo.lock"), 'name = "hifimule-cpui"\nversion = "1.2.3"\n\nname = "other"\nversion = "1.2.3"\n');
  const bump = (version) => spawnSync(process.execPath, [script, version], { cwd: folder, encoding: "utf8" });
  const result = bump("1.3.0");
  assert.equal(result.status, 0, result.stderr);
  assert.match(readFileSync(join(folder, "Cargo.toml"), "utf8"), /\nversion = "1\.3\.0"\n[\s\S]*other = \{ version = "1\.2\.3" \}/);
  assert.equal(readFileSync(join(folder, "Cargo.lock"), "utf8"), 'name = "hifimule-cpui"\nversion = "1.3.0"\n\nname = "other"\nversion = "1.2.3"\n');
  assert.notEqual(bump("1.2.9").status, 0);
});
