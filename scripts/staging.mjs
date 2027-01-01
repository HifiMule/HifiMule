import { join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");

// Where the packaged daemon, mediacheck and private libraries are prepared.
// package-cpui.mjs sets HIFIMULE_STAGING_DIR to a folder of its own.
export function stagingDirectories(env = process.env) {
  const base = resolve(root, env.HIFIMULE_STAGING_DIR || "target/staging");
  return { sidecars: join(base, "sidecars"), bundledLibs: join(base, "bundled-libs") };
}
