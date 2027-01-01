import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";

const root = resolve(import.meta.dirname, "../..");
const read = (path) => readFileSync(resolve(root, path), "utf8");
const json = (path) => JSON.parse(read(path));
const normalizeWorkflow = (workflow) => workflow.replace(/\r\n?/g, "\n");
const jobBlock = (workflow, jobName) => {
  const normalizedWorkflow = normalizeWorkflow(workflow);
  const match = normalizedWorkflow.match(new RegExp(`^  ${jobName}:\\n([\\s\\S]*?)(?=^  [a-zA-Z0-9_-]+:|$(?![\\s\\S]))`, "m"));
  assert.ok(match, `workflow must define the ${jobName} job`);
  return match[0];
};
const permissionMap = (workflow, indent) => {
  const normalizedWorkflow = normalizeWorkflow(workflow);
  const padding = " ".repeat(indent);
  const entryPadding = `${padding}  `;
  const header = `${padding}permissions:\n`;
  const start = normalizedWorkflow.indexOf(header);
  assert.notEqual(start, -1, "workflow block must define permissions");

  const permissions = {};
  for (const line of normalizedWorkflow.slice(start + header.length).split("\n")) {
    const match = line.match(new RegExp(`^${entryPadding}([a-z-]+): (read|write|none)$`));
    if (match) {
      assert.ok(!(match[1] in permissions), `workflow permissions contain duplicate entry: ${match[1]}`);
      permissions[match[1]] = match[2];
      continue;
    }
    if (line.trim() === "" || line.trimStart().startsWith("#")) continue;
    if (/^\s*\t/.test(line)) assert.fail(`workflow permissions contain tab-indented entry: ${line.trim()}`);
    if (line.match(/^ */)[0].length <= indent) break;
    assert.fail(`workflow permissions contain malformed entry: ${line.trim()}`);
  }
  assert.ok(Object.keys(permissions).length > 0, "workflow permissions must define read, write, or none entries");
  return permissions;
};

test("0.15.0 release contract fixes the four shipping rows and package formats", () => {
  const contract = json("docs/playback-evidence/release-contract-0.15.0.json");
  assert.equal(contract.schemaVersion, 1);
  assert.equal(contract.releaseVersion, "0.15.0");
  assert.equal(contract.upgradeBaseline, "0.14.0");
  assert.deepEqual(
    contract.rows.map(({ id, os, architecture, packages, minimumOs }) => ({ id, os, architecture, packages, minimumOs })),
    [
      { id: "windows-x64", os: "windows", architecture: "x86_64", packages: ["msi", "nsis"], minimumOs: "Windows 10" },
      { id: "linux-x64", os: "linux", architecture: "x86_64", packages: ["deb", "appimage"], minimumOs: "Ubuntu 22.04" },
      { id: "macos-x64", os: "macos", architecture: "x86_64", packages: ["app", "dmg"], minimumOs: "macOS 10.15" },
      { id: "macos-arm64", os: "macos", architecture: "aarch64", packages: ["app", "dmg"], minimumOs: "macOS 11" },
    ],
  );
  assert.deepEqual(contract.decisionVocabulary, ["pass", "blocker", "unsupported"]);
  for (const row of contract.rows) {
    assert.ok(row.cleanInstallFixture);
    assert.ok(row.upgradeFixture);
    assert.ok(row.evidenceOwner);
    assert.ok(row.outputExpectation);
  }
  assert.ok(contract.providers.some(({ kind }) => kind === "jellyfin"));
  assert.ok(contract.providers.some(({ kind }) => kind === "subsonic"));
});

test("Cargo and Tauri versions agree with the platform bundle targets", () => {
  const workspacePackage = read("Cargo.toml").replace(/\r\n?/g, "\n").split("[workspace.package]")[1]?.split(/\n\[/)[0];
  assert.ok(workspacePackage, "Cargo must define [workspace.package]");
  const cargoVersion = workspacePackage.match(/^version = "([^"]+)"$/m)?.[1];
  assert.ok(cargoVersion, "Cargo workspace package must define a version");
  assert.equal(json("hifimule-ui/src-tauri/tauri.conf.json").version, cargoVersion);
  assert.deepEqual(json("hifimule-ui/src-tauri/tauri.windows.conf.json").bundle.targets, ["msi", "nsis"]);
  assert.deepEqual(json("hifimule-ui/src-tauri/tauri.linux.conf.json").bundle.targets, ["deb", "appimage", "rpm"]);
  assert.deepEqual(json("hifimule-ui/src-tauri/tauri.macos.conf.json").bundle.targets, ["app", "dmg"]);
});

test("Tauri runtime, JavaScript API and CLI share a stable minor release", () => {
  const runtime = read("Cargo.lock").match(/\[\[package\]\]\s*name = "tauri"\s*version = "([^"]+)"/)?.[1];
  assert.ok(runtime, "Cargo lockfile must resolve Tauri");
  const family = (version) => {
    const match = version.match(/^[~^]?(\d+\.\d+)(?:\.\d+)?$/);
    assert.ok(match, `expected a stable Tauri version: ${version}`);
    return match[1];
  };
  const manifest = json("hifimule-ui/package.json");
  const lock = json("hifimule-ui/package-lock.json");
  for (const [name, section] of [["@tauri-apps/api", "dependencies"], ["@tauri-apps/cli", "devDependencies"]]) {
    assert.equal(family(manifest[section][name]), family(runtime), `${name} manifest must match Rust runtime`);
    assert.equal(lock.packages[""][section][name], manifest[section][name], `${name} lock declaration must match manifest`);
    assert.equal(family(lock.packages[`node_modules/${name}`].version), family(runtime), `${name} resolved version must match Rust runtime`);
  }
});

test("Tauri opener versions are pinned together across Rust and JavaScript", () => {
  const cargoManifestVersion = read("hifimule-ui/src-tauri/Cargo.toml").match(/^tauri-plugin-opener = "=([^"]+)"$/m)?.[1];
  const cargoLockVersion = read("Cargo.lock").match(/\[\[package\]\]\s*name = "tauri-plugin-opener"\s*version = "([^"]+)"/)?.[1];
  const packageJsonVersion = json("hifimule-ui/package.json").dependencies["@tauri-apps/plugin-opener"];
  const packageLock = json("hifimule-ui/package-lock.json");
  assert.ok(cargoManifestVersion, "Rust opener version must be exact");
  assert.equal(cargoLockVersion, cargoManifestVersion);
  assert.equal(packageJsonVersion, cargoManifestVersion);
  assert.equal(packageLock.packages[""].dependencies["@tauri-apps/plugin-opener"], cargoManifestVersion);
  assert.equal(packageLock.packages["node_modules/@tauri-apps/plugin-opener"].version, cargoManifestVersion);
});

const releaseSteps = () => jobBlock(read(".github/workflows/release.yml"), "release").split(/(?=^      - )/m).slice(1);
const releaseStep = (name) => {
  const step = releaseSteps().find((entry) => entry.includes(`- name: ${name}\n`));
  assert.ok(step, `workflow must define ${name}`);
  return step;
};

test("the release packages the CPUI interface and nothing of Tauri", () => {
  const workflow = normalizeWorkflow(read(".github/workflows/release.yml"));
  assert.doesNotMatch(workflow, /tauri|webkit2gtk|npm ci/i);
  assert.match(releaseStep("Build packages"), /run: node scripts\/package-cpui\.mjs$/m);
  assert.match(workflow, /cargo install cargo-packager --version "\$CARGO_PACKAGER_VERSION" --locked/);
  assert.match(workflow, /CARGO_PACKAGER_VERSION: "\d+\.\d+\.\d+"/);
  assert.match(workflow, /nfpm\/v2\/cmd\/nfpm@v\$NFPM_VERSION/);
  assert.match(workflow, /NFPM_VERSION: "\d+\.\d+\.\d+"/);
});

test("every package is opened and checked before anything is uploaded", () => {
  const names = releaseSteps().map((step) => step.match(/- name: (.+)/)?.[1]);
  const at = (name) => { assert.ok(names.includes(name), name); return names.indexOf(name); };
  const verify = at("Verify packaged programs and private libraries");
  assert.match(releaseStep("Verify packaged programs and private libraries"), /run: node scripts\/verify-cpui-packages\.mjs$/m);
  assert.doesNotMatch(releaseStep("Verify packaged programs and private libraries"), /^        if:/m);
  for (const build of ["Build packages", "Build signed macOS packages"]) assert.ok(at(build) < verify);
  for (const trust of ["Verify macOS Developer ID and notarization", "Verify Windows Authenticode signatures"]) assert.ok(verify < at(trust));
  assert.ok(at("Verify Windows Authenticode signatures") < at("Collect installers and checksums"));
  for (const upload of ["Upload immutable candidate", "Upload installers to the draft release"]) assert.ok(at("Collect installers and checksums") < at(upload));
  assert.match(read(".github/workflows/release.yml"), /libarchive-tools rpm/);
  const build = normalizeWorkflow(read(".github/workflows/build.yml"));
  const install = build.indexOf("name: Install Linux RPM regression extractor");
  assert.ok(install >= 0 && install < build.indexOf("name: Run packaging and runtime script regressions"));
  assert.match(build.slice(install, build.indexOf("name: Run packaging and runtime script regressions")), /if: runner.os == 'Linux'[\s\S]*apt-get install -y libarchive-tools/);
});

const collect = (t, files) => {
  const cwd = mkdtempSync(join(tmpdir(), "hifimule release "));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  for (const [path, content] of Object.entries(files)) {
    mkdirSync(dirname(join(cwd, path)), { recursive: true });
    writeFileSync(join(cwd, path), content);
  }
  const bin = join(cwd, "bin");
  mkdirSync(bin);
  writeFileSync(join(bin, "git"), "#!/bin/sh\necho 0123abcd\n");
  chmodSync(join(bin, "git"), 0o755);
  const script = releaseStep("Collect installers and checksums").match(/^        run: \|\n([\s\S]*)/m)[1].replace(/^          /gm, "");
  const result = spawnSync("bash", ["-c", script], { cwd, encoding: "utf8", env: { ...process.env, PATH: `${bin}:${process.env.PATH}` } });
  return { cwd, result };
};

test("a candidate holds the installers, their checksums and the source revision", { skip: process.platform === "win32" }, (t) => {
  const out = "target/cpui-package/x86_64-unknown-linux-gnu/out";
  const names = ["HifiMule-1.2.3-1.x86_64.rpm", "HifiMule_1.2.3_amd64.AppImage", "HifiMule_1.2.3_amd64.deb"];
  const { cwd, result } = collect(t, {
    ...Object.fromEntries(names.map((name) => [`${out}/${name}`, `package ${name}`])),
    [`${out}/.cargo-packager/work.deb`]: "intermediate", [`${out}/HifiMule.app/Contents/Info.plist`]: "app", "target/release/other.deb": "other",
  });
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.deepEqual(readdirSync(join(cwd, "candidate")).sort(), [...names, "SHA256SUMS", "source-revision"].sort());
  // The order depends on the language of the machine.
  assert.deepEqual(readFileSync(join(cwd, "candidate/SHA256SUMS"), "utf8").trim().split("\n").sort(),
    names.map((name) => `${createHash("sha256").update(`package ${name}`).digest("hex")}  ${name}`).sort());
  assert.equal(readFileSync(join(cwd, "candidate/source-revision"), "utf8"), "0123abcd\n");
});

const hasPwsh = spawnSync("pwsh", ["-NoProfile", "-Command", "exit 0"]).status === 0;
test("the Authenticode check reads both installers and the three programs", { skip: !hasPwsh }, (t) => {
  const script = releaseStep("Verify Windows Authenticode signatures").match(/^        run: \|\n([\s\S]*)/m)[1].replace(/^          /gm, "");
  const check = (missing, unsigned) => {
    const cwd = mkdtempSync(join(tmpdir(), "hifimule-authenticode-"));
    t.after(() => rmSync(cwd, { recursive: true, force: true }));
    const base = "target/cpui-package/x86_64-pc-windows-msvc";
    for (const path of ["out/HifiMule_1.2.3_x64_en-US.msi", "out/HifiMule_1.2.3_x64-setup.exe", "stage/bin/hifimule-ui.exe",
      "stage/sidecars/hifimule-daemon-x86_64-pc-windows-msvc.exe", "stage/sidecars/mediacheck-x86_64-pc-windows-msvc.exe"]) {
      mkdirSync(dirname(join(cwd, base, path)), { recursive: true });
      if (!missing || !path.includes(missing)) writeFileSync(join(cwd, base, path), "");
    }
    writeFileSync(join(cwd, "check.ps1"), `$ErrorActionPreference = 'Stop'
function Get-AuthenticodeSignature($Path) {
  $Bad = '${unsigned ?? ""}' -and $Path -like '*${unsigned ?? ""}*'
  [pscustomobject]@{ Status = $(if ($Bad) { 'NotSigned' } else { 'Valid' }); SignerCertificate = 'test' }
}
${script}`);
    return spawnSync("pwsh", ["-NoProfile", "-File", "check.ps1"], { cwd, encoding: "utf8" });
  };
  const signed = check();
  assert.equal(signed.status, 0, signed.stdout + signed.stderr);
  for (const file of [".msi", "-setup.exe", "hifimule-ui", "hifimule-daemon", "mediacheck"]) {
    assert.notEqual(check(undefined, file).status, 0, `${file} unsigned`);
    assert.notEqual(check(file).status, 0, `${file} missing`);
  }
});

test("collecting fails when no installer was built", { skip: process.platform === "win32" }, (t) => {
  for (const files of [{}, { "target/cpui-package/x86_64-unknown-linux-gnu/out/.cargo-packager/work.deb": "intermediate" }]) {
    assert.notEqual(collect(t, files).result.status, 0);
  }
});

test("release workflow supports explicit immutable candidates without publishing", () => {
  const workflow = normalizeWorkflow(read(".github/workflows/release.yml"));
  assert.match(workflow, /workflow_dispatch:/);
  assert.match(workflow, /candidate_ref:/);
  assert.match(workflow, /candidate_version:/);
<<<<<<< HEAD
  assert.match(jobBlock(workflow, "release"), /actions\/checkout@[\s\S]*?ref: \$\{\{ inputs\.candidate_ref/);
  assert.match(workflow, /toolchain: 1\.99\.1/);
  const candidate = releaseStep("Upload immutable candidate");
  assert.match(candidate, /if: github\.event_name == 'workflow_dispatch'/);
  assert.match(candidate, /name: hifimule-candidate-\$\{\{ inputs\.candidate_version \}\}-\$\{\{ matrix\.row \}\}/);
  assert.match(candidate, /if-no-files-found: error/);
  assert.match(releaseStep("Verify candidate identity"), /Cargo\.toml/);
=======
  const steps = jobBlock(workflow, "release").split(/(?=^      - )/m);
  const checkout = steps.find((step) => step.includes("uses: actions/checkout@"));
  assert.ok(checkout, "the release job must check out the candidate");
  assert.match(checkout, /^      - uses: actions\/checkout@[0-9a-f]{40}(?: +#.*)?$/m);
  assert.match(checkout, /^          ref: \$\{\{ inputs\.candidate_ref \|\| github\.sha \}\}$/m);

  const rust = steps.find((step) => step.includes("uses: dtolnay/rust-toolchain@"));
  assert.ok(rust, "the release job must install the Rust toolchain");
  assert.match(rust, /^        uses: dtolnay\/rust-toolchain@[0-9a-f]{40}(?: +#.*)?$/m);
  assert.match(rust, /^          toolchain: 1\.99\.1$/m);
  assert.match(workflow, /Build immutable candidate/);
  assert.match(workflow, /Upload immutable candidate/);
  assert.match(workflow, /if: github\.event_name == 'push'/);
  assert.match(workflow, /releaseDraft: true/);
>>>>>>> main
});

test("release actions are pinned and candidate refs need no node pin file", () => {
  const nodePin = read(".nvmrc").trim();
  for (const name of ["release", "smoke-test"]) {
    for (const [, reference] of read(`.github/workflows/${name}.yml`).matchAll(/uses: (\S+)/g)) {
      if (!reference.startsWith("./")) assert.match(reference, /@[0-9a-f]{40}$/);
    }
  }
  const workflow = read(".github/workflows/release.yml");
  assert.ok(workflow.includes(`node-version: "${nodePin}"`));
  assert.doesNotMatch(workflow, /node-version-file:/);
});

test("smoke callers and callee retain draft-release visibility without publishing", () => {
  const releaseWorkflow = read(".github/workflows/release.yml");
  const smokeWorkflow = read(".github/workflows/smoke-test.yml");
  const draftPermissions = { contents: "write", actions: "read" };

  assert.deepEqual(permissionMap(smokeWorkflow, 0), draftPermissions);
  assert.deepEqual(permissionMap(jobBlock(releaseWorkflow, "smoke-release"), 4), draftPermissions);
  assert.deepEqual(permissionMap(jobBlock(releaseWorkflow, "smoke-candidate"), 4), draftPermissions);
  assert.deepEqual(permissionMap(jobBlock(releaseWorkflow, "release"), 4), { contents: "write" });
  assert.deepEqual(permissionMap(jobBlock(releaseWorkflow, "prepare-release"), 4), { contents: "write" });
  assert.equal(releaseWorkflow.match(/contents: write/g)?.length, 4);
  assert.doesNotMatch(releaseWorkflow, /gh release|draft: false/);
  assert.doesNotMatch(smokeWorkflow, /gh release (?:edit|create)|--draft=false/);
  assert.match(smokeWorkflow, /GH_TOKEN: \$\{\{ secrets\.GITHUB_TOKEN \}\}/);
});

test("releases are installed on clean machines and over the last Tauri version", () => {
  const smoke = normalizeWorkflow(read(".github/workflows/smoke-test.yml"));
  assert.match(smoke, /^  UPGRADE_FROM: v0\.23\.0$/m);
  const expected = { "smoke-windows": ["*.msi", "*-setup.exe"], "smoke-linux": ["*.deb"], "smoke-macos": ["*x64*.dmg", "*aarch64*.dmg"] };
  for (const [name, patterns] of Object.entries(expected)) {
    const job = jobBlock(smoke, name);
    assert.match(job, /scenario: \[clean, upgrade\]/, name);
    for (const pattern of patterns) assert.ok(job.includes(`pattern: '${pattern}'`), `${name}: ${pattern}`);
    const baseline = job.split(/(?=^      - )/m).find((step) => step.includes("name: Download the version to upgrade"));
    assert.ok(baseline, name);
    assert.match(baseline, /if: matrix\.scenario == 'upgrade'/);
    assert.match(baseline, /-Tag \$env:UPGRADE_FROM -Pattern '\$\{\{ matrix\.pattern \}\}' -Directory '\.\/baseline'/);
    assert.match(job, /HIFIMULE_SMOKE_UPGRADE_FROM: \$\{\{ matrix\.scenario == 'upgrade' && '\.\.\/baseline' \|\| '' \}\}/);
  }
  // A clean machine proves that the new package needs no web view.
  const linux = jobBlock(smoke, "smoke-linux").split(/(?=^      - )/m);
  const webview = linux.filter((step) => step.includes("webkit2gtk"));
  assert.equal(webview.length, 1);
  assert.match(webview[0], /if: matrix\.scenario == 'upgrade'/);
});

test("tag builds use one prepared draft and an immutable source revision", () => {
  const workflow = normalizeWorkflow(read(".github/workflows/release.yml"));
  const prepare = jobBlock(workflow, "prepare-release");
  const release = jobBlock(workflow, "release");

  assert.match(prepare, /release-id: \$\{\{ steps\.draft\.outputs\.release-id \}\}/);
  assert.match(prepare, /contents: write/);
  assert.match(prepare, /prepare-draft-release\.cjs/);
  assert.match(prepare, /ref: \$\{\{ github\.sha \}\}/);
  assert.match(release, /needs: prepare-release/);
  assert.match(release, /ref: \$\{\{ inputs\.candidate_ref \|\| github\.sha \}\}/);
  const revalidate = release.split(/(?=^      - )/m).find((step) => step.includes('name: Revalidate prepared draft before packaging'));
  assert.ok(revalidate, 'failed platform reruns must revalidate saved preparation output');
  assert.match(revalidate, /if: github\.event_name == 'push'/);
  assert.match(revalidate, /PREPARED_RELEASE_ID: \$\{\{ needs\.prepare-release\.outputs\.release-id \}\}/);
  assert.match(revalidate, /releaseId: process\.env\.PREPARED_RELEASE_ID/);
  assert.ok(release.indexOf(revalidate) < release.indexOf("name: Build packages"));

  const upload = releaseStep("Upload installers to the draft release");
  assert.match(upload, /if: github\.event_name == 'push'/);
  assert.match(upload, /PREPARED_RELEASE_ID: \$\{\{ needs\.prepare-release\.outputs\.release-id \}\}/);
  assert.match(upload, /upload-release-assets\.cjs[\s\S]*releaseId: process\.env\.PREPARED_RELEASE_ID, directory: 'candidate'/);
  assert.match(workflow, /concurrency:\n  group: .*github\.ref/);
  assert.match(workflow, /cancel-in-progress: false/);
  assert.match(workflow, /group: .*github\.run_id/, "candidate runs must not compete with tag builds");
});

test("candidate preparation is a successful no-op, not a skipped dependency", () => {
  const workflow = normalizeWorkflow(read(".github/workflows/release.yml"));
  const prepare = jobBlock(workflow, "prepare-release");
  assert.doesNotMatch(prepare, /^    if:/m, "skipping the preparation job would skip its candidate dependents");
  const steps = prepare.split(/(?=^      - )/m).slice(1);
  assert.ok(steps.length > 0);
  for (const step of steps) {
    assert.match(step, /if: github\.event_name == 'push'/, "candidates must perform no release preparation operations");
  }
  const candidateSmoke = jobBlock(workflow, "smoke-candidate");
  assert.match(candidateSmoke, /if: github\.event_name == 'workflow_dispatch'/);
  assert.match(candidateSmoke, /needs: release/);
});

test("workflow permission parsing is independent of line endings", () => {
  const releaseWorkflow = normalizeWorkflow(read(".github/workflows/release.yml"));
  const smokeWorkflow = normalizeWorkflow(read(".github/workflows/smoke-test.yml"));
  const expectedPermissions = {
    smoke: { contents: "write", actions: "read" },
    release: { contents: "write" },
  };

  for (const [name, newline] of [["LF", "\n"], ["CRLF", "\r\n"], ["CR", "\r"]]) {
    const releaseVariant = releaseWorkflow.replaceAll("\n", newline);
    const smokeVariant = smokeWorkflow.replaceAll("\n", newline);
    const malformedVariant = ["permissions:", "  contents: read", "", "  actions: invalid", "jobs:"].join(newline);

    assert.deepEqual(permissionMap(smokeVariant, 0), expectedPermissions.smoke, `${name} callee permissions`);
    assert.deepEqual(permissionMap(jobBlock(releaseVariant, "smoke-release"), 4), expectedPermissions.smoke, `${name} smoke-release permissions`);
    assert.deepEqual(permissionMap(jobBlock(releaseVariant, "smoke-candidate"), 4), expectedPermissions.smoke, `${name} smoke-candidate permissions`);
    assert.deepEqual(permissionMap(jobBlock(releaseVariant, "release"), 4), expectedPermissions.release, `${name} release permissions`);
    assert.throws(() => permissionMap(malformedVariant, 0), /malformed entry: actions: invalid/, `${name} malformed permission entry`);
  }
});

test("workflow permission parsing still rejects missing and malformed-first blocks", () => {
  assert.throws(() => permissionMap("name: Missing permissions\n", 0), /workflow block must define permissions/);
  assert.throws(() => permissionMap("permissions:\r\n  contents: invalid\r\n", 0), /malformed entry: contents: invalid/);
  assert.throws(() => permissionMap("permissions:\n  contents: read\n\tactions: write\n", 0), /tab-indented entry: actions: write/);
  assert.throws(() => permissionMap("permissions:\n  contents: read\n  contents: write\n", 0), /duplicate entry: contents/);
});

test("release guide states certification boundaries and the four-row workflow", () => {
  const guide = read("docs/release-guide.md");
  for (const phrase of [
    "Windows x64",
    "Linux x64",
    "macOS x64",
    "macOS ARM64",
    "Windows 10",
    "Ubuntu 22.04",
    "macOS 13",
    "draft",
    "physical media keys",
    "does not certify",
  ]) assert.ok(guide.includes(phrase), `release guide must include ${phrase}`);
});
