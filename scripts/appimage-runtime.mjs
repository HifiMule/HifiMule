// The runtime that linuxdeploy puts at the start of the AppImage: one fixed
// release, downloaded once and checked. Without it linuxdeploy would fetch the
// latest one.

import { spawnSync } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");
const runtimeRelease = "20251108";
const runtimes = Object.freeze({
  arm64: {
    name: "aarch64",
    sha256: "00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444",
  },
  x64: {
    name: "x86_64",
    sha256: "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d",
  },
});

function sha256(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

export function ensureAppImageRuntime(options = {}) {
  const architecture = options.arch ?? process.arch;
  const runtime = runtimes[architecture];
  if (!runtime) throw new Error(`Unsupported AppImage architecture: ${architecture}`);

  const cacheDir = options.cacheDir ?? join(root, "target", "appimage-tools");
  const runtimePath = join(cacheDir, `runtime-${runtime.name}-${runtimeRelease}`);
  const valid = () => existsSync(runtimePath) && sha256(runtimePath) === runtime.sha256;
  if (valid()) return runtimePath;

  mkdirSync(cacheDir, { recursive: true });
  rmSync(runtimePath, { force: true });
  const temporaryPath = `${runtimePath}.${process.pid}.${randomUUID()}.tmp`;
  const url = `https://github.com/AppImage/type2-runtime/releases/download/${runtimeRelease}/runtime-${runtime.name}`;
  const download = options.download ?? ((source, destination) => {
    const result = spawnSync("curl", [
      "--fail",
      "--location",
      "--retry", "3",
      "--output", destination,
      source,
    ], { stdio: "inherit" });
    if (result.error) throw result.error;
    if (result.status !== 0) throw new Error(`Failed to download AppImage runtime (curl exit ${result.status})`);
  });

  try {
    console.log(`Downloading pinned AppImage runtime for ${runtime.name}...`);
    download(url, temporaryPath);
    const actual = sha256(temporaryPath);
    if (actual !== runtime.sha256) {
      throw new Error(`AppImage runtime checksum mismatch: expected ${runtime.sha256}, got ${actual}`);
    }
    renameSync(temporaryPath, runtimePath);
  } finally {
    rmSync(temporaryPath, { force: true });
  }
  return runtimePath;
}
