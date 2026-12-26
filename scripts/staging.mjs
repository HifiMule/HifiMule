import { join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");

// Where the packaged daemon, mediacheck and private libraries are prepared.
// HIFIMULE_STAGING_DIR gives the CPUI packages their own folder; without it the
// files go where the Tauri bundler expects them.
export function stagingDirectories(env = process.env) {
  const requested = env.HIFIMULE_STAGING_DIR;
  const base = requested ? resolve(root, requested) : join(root, "hifimule-ui/src-tauri");
  return { sidecars: join(base, "sidecars"), bundledLibs: join(base, "bundled-libs"), forTauri: !requested };
}
