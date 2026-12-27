import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { access, chmod, copyFile, cp, mkdir, readdir, readFile, realpath, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

/**
 * Gathers what the packaged app ships as its daemon into `daemon-dist/` (electron-builder copies it to
 * `<resources>/daemon`; src/daemon-command.ts runs it):
 *
 *   orquester-daemon   apps/daemon-rs, built here for this machine (needs Rust), or `ORQUESTER_DAEMON_BIN`
 *   assets/            the files it hands to other programs
 *   node               runs the app's own Electron as Node, for the daemon's JavaScript helpers
 *   node_modules/      only the native libraries it loads (embeddings, dictation)
 *   build-id           a hash of all of it
 */
const desktop = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const daemonRs = path.resolve(desktop, "../daemon-rs");
const daemonModules = path.resolve(desktop, "../daemon/node_modules");
const out = path.join(desktop, "daemon-dist");

if (process.platform !== "linux" && process.platform !== "darwin") {
  throw new Error(`The desktop app is packaged on Linux and macOS only, not on ${process.platform}.`);
}

let binary = process.env.ORQUESTER_DAEMON_BIN;
if (!binary) {
  console.log("Building the daemon (apps/daemon-rs); the first build takes several minutes...");
  execFileSync("cargo", ["build", "--release", "--locked", "-p", "orq-root-8", "--bin", "orquester-daemon"], {
    cwd: daemonRs,
    stdio: "inherit"
  });
  binary = path.join(process.env.CARGO_TARGET_DIR ?? path.join(daemonRs, "target"), "release", "orquester-daemon");
}

await rm(out, { recursive: true, force: true });
await mkdir(out, { recursive: true });
await copyFile(binary, path.join(out, "orquester-daemon"));
await chmod(path.join(out, "orquester-daemon"), 0o755);
await cp(path.join(daemonRs, "assets"), path.join(out, "assets"), { recursive: true });

const electron = process.platform === "darwin" ? "../../MacOS/orquester" : "../../orquester";
await writeFile(
  path.join(out, "node"),
  `#!/bin/sh\nELECTRON_RUN_AS_NODE=1 exec "$(cd "$(dirname "$0")" && pwd)/${electron}" "$@"\n`,
  { mode: 0o755 }
);

// onnxruntime-node ships every platform's library, and none for Intel Macs (semantic search is off there).
const onnx = await realpath(path.join(daemonModules, "onnxruntime-node"));
const libDir = path.join("bin", "napi-v6", process.platform, process.arch);
const library = process.platform === "darwin" ? "libonnxruntime.1.dylib" : "libonnxruntime.so.1";
if (await exists(path.join(onnx, libDir, library))) {
  const to = path.join(out, "node_modules", "onnxruntime-node");
  await mkdir(path.join(to, libDir), { recursive: true });
  await copyFile(path.join(onnx, "package.json"), path.join(to, "package.json"));
  await copyFile(path.join(onnx, libDir, library), path.join(to, libDir, library));
}
// The package manager installs this platform's transcribe-cpp library beside the package.
const providers = path.join(await realpath(path.join(daemonModules, "transcribe-cpp")), "..", "@transcribe-cpp");
for (const name of (await exists(providers)) ? await readdir(providers) : []) {
  await cp(await realpath(path.join(providers, name)), path.join(out, "node_modules", "@transcribe-cpp", name), { recursive: true });
}

const checked = execFileSync(path.join(out, "orquester-daemon"), ["self-check"], {
  encoding: "utf8",
  env: { PATH: process.env.PATH, ORQUESTER_NODE: process.execPath }
});
if (!checked.includes(path.join(out, "assets"))) throw new Error(`The daemon does not find its files: ${checked}`);

const hash = createHash("sha256");
for (const file of (await readdir(out, { recursive: true, withFileTypes: true })).filter((entry) => entry.isFile()).map((entry) => path.join(entry.parentPath, entry.name)).sort()) {
  hash.update(path.relative(out, file)).update("\0").update(await readFile(file));
}
await writeFile(path.join(out, "build-id"), `${hash.digest("hex").slice(0, 16)}\n`);
console.log(checked.trim());

async function exists(file: string): Promise<boolean> {
  return access(file).then(() => true, () => false);
}
