import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "../../..");
const manifest = JSON.parse(readFileSync(join(root, "hifimule-daemon/audio-runtime.json"), "utf8"));

export function fakeWindowsRuntime(target = "aarch64-pc-windows-msvc") {
  const prefix = mkdtempSync(join(tmpdir(), "hifimule-windows-ffmpeg-"));
  const arch = target.startsWith("aarch64") ? "arm64" : "amd64";
  const machine = target.startsWith("aarch64") ? 0xaa64 : 0x8664;
  mkdirSync(join(prefix, "lib", arch), { recursive: true });
  mkdirSync(join(prefix, "bin"));
  writeFileSync(join(prefix, "bin", "ffmpeg.exe"), "fixture");
  const receipt = {
    schemaVersion: 1, targetTriple: target, ffmpegRelease: manifest.ffmpegRelease,
    sourceUrl: manifest.sourceUrl, signatureUrl: manifest.signatureUrl, signingKey: manifest.signingKey,
    sourceSha256: manifest.sourceSha256, configureFlags: [...manifest.configureFlags, ...manifest.windowsConfigureFlags], abiVersions: manifest.abiVersions,
    encodingDependencies: manifest.encodingDependencies,
  };
  writeFileSync(join(prefix, ".hifimule-audio-runtime.json"), JSON.stringify(receipt));
  for (const [library, version] of Object.entries(manifest.abiVersions)) {
    const [major, minor, micro] = version.split(".");
    const include = join(prefix, "include", `lib${library}`); mkdirSync(include, { recursive: true });
    const upper = library.toUpperCase();
    writeFileSync(join(include, "version.h"), `#define LIB${upper}_VERSION_MINOR ${minor}\n#define LIB${upper}_VERSION_MICRO ${micro}\n`);
    writeFileSync(join(include, "version_major.h"), `#define LIB${upper}_VERSION_MAJOR ${major}\n`);
    writeFileSync(join(prefix, "lib", arch, `${library}.lib`), "fixture");
    const pe = Buffer.alloc(128); pe.write("MZ"); pe.writeUInt32LE(64, 0x3c); pe.write("PE\0\0", 64); pe.writeUInt16LE(machine, 68);
    writeFileSync(join(prefix, "bin", `${library}-${major}.dll`), pe);
  }
  return prefix;
}
