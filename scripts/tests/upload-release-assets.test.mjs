import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import uploadReleaseAssets from "../upload-release-assets.cjs";

function fixture(t, { files = ["HifiMule_1.2.3_amd64.deb"], assets = [], release = {}, fail } = {}) {
  const directory = mkdtempSync(join(tmpdir(), "hifimule-upload-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  for (const name of files) writeFileSync(join(directory, name), `content of ${name}`);
  const calls = [];
  const repos = {
    listReleaseAssets() {},
    async getRelease(args) { calls.push(["getRelease", args.release_id]); return { data: { id: 42, tag_name: "v1.2.3", draft: true, ...release } }; },
    async deleteReleaseAsset(args) { calls.push(["delete", args.asset_id]); },
    async uploadReleaseAsset(args) {
      if (fail) throw fail;
      calls.push(["upload", args.release_id, args.name, String(args.data), args.headers["content-length"]]);
    },
  };
  const logs = [];
  const input = {
    github: { rest: { repos }, async paginate(method, args) { assert.equal(method, repos.listReleaseAssets); assert.equal(args.release_id, 42); return assets; } },
    context: { eventName: "push", ref: "refs/tags/v1.2.3", repo: { owner: "HifiMule", repo: "HifiMule" } },
    core: { info: (line) => logs.push(line) },
    releaseId: "42",
    directory,
  };
  return { input, calls, logs };
}

test("every verified installer is added to the prepared draft", async (t) => {
  const { input, calls } = fixture(t, { files: ["HifiMule_1.2.3_x64_en-US.msi", "HifiMule_1.2.3_x64-setup.exe", "notes.txt"] });
  await uploadReleaseAssets(input);
  assert.deepEqual(calls, [
    ["getRelease", 42],
    ["upload", 42, "HifiMule_1.2.3_x64-setup.exe", "content of HifiMule_1.2.3_x64-setup.exe", 39],
    ["upload", 42, "HifiMule_1.2.3_x64_en-US.msi", "content of HifiMule_1.2.3_x64_en-US.msi", 39],
  ]);
});

test("a rerun replaces its own installers and leaves the others alone", async (t) => {
  const { input, calls } = fixture(t, { assets: [{ id: 7, name: "HifiMule_1.2.3_amd64.deb" }, { id: 8, name: "HifiMule_1.2.3_aarch64.dmg" }] });
  await uploadReleaseAssets(input);
  assert.deepEqual(calls.map(([name, id]) => [name, id]), [["getRelease", 42], ["delete", 7], ["upload", 42]]);
});

test("a published or different release is never modified", async (t) => {
  for (const release of [{ draft: false }, { tag_name: "v9.9.9" }, { id: 43 }]) {
    const { input, calls } = fixture(t, { release });
    await assert.rejects(uploadReleaseAssets(input), /not the prepared draft/);
    assert.deepEqual(calls, [["getRelease", 42]]);
  }
});

test("a manual candidate, a missing release or an empty folder uploads nothing", async (t) => {
  const manual = fixture(t);
  manual.input.context.eventName = "workflow_dispatch";
  await assert.rejects(uploadReleaseAssets(manual.input), /tag push/);
  const missing = fixture(t);
  missing.input.releaseId = "";
  await assert.rejects(uploadReleaseAssets(missing.input), /release ID/);
  const empty = fixture(t, { files: ["notes.txt"] });
  await assert.rejects(uploadReleaseAssets(empty.input), /No installer/);
  for (const { calls } of [manual, missing, empty]) assert.deepEqual(calls, []);
});

test("a refused upload names the file and hides the request, which holds the token", async (t) => {
  const fail = Object.assign(new Error("Authorization: secret-token"), { status: 403 });
  const { input } = fixture(t, { fail });
  await assert.rejects(uploadReleaseAssets(input), (error) => {
    assert.match(error.message, /HifiMule_1\.2\.3_amd64\.deb.*HTTP 403/);
    assert.doesNotMatch(error.message, /secret-token/);
    return true;
  });
});
