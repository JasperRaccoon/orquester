import { copyFile, rm } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { context, build, type BuildOptions } from "esbuild";

const watch = process.argv.includes("--watch");
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const outfile = path.join(root, "dist-electron", "main.cjs");

const options: BuildOptions = {
  entryPoints: [path.join(root, "src", "main.ts")],
  outfile,
  bundle: true,
  platform: "node",
  target: "node24",
  format: "cjs",
  sourcemap: true,
  // Native modules ship as dependencies (electron-builder unpacks their `.node` binaries);
  // onnxruntime-node backs the Knowledge Graph plugin's local embeddings.
  external: ["electron", "node-pty", "better-sqlite3", "onnxruntime-node"],
  logLevel: "info",
  plugins: [
    {
      name: "copy-assets",
      setup(build) {
        build.onEnd(async () => {
          const outDir = path.join(root, "dist-electron");
          await copyFile(path.join(root, "src", "preload.cjs"), path.join(outDir, "preload.cjs"));
          // App logo assets loaded by the main process at runtime (tray + window icon).
          // dist-electron is included in electron-builder `files`, so these ship packaged too.
          for (const name of ["logo-32.png", "logo-512.png"]) {
            await copyFile(path.join(root, "assets", name), path.join(outDir, name));
          }
        });
      }
    }
  ]
};

const speechWorker: BuildOptions = {
  entryPoints: [path.join(root, "../daemon/src/speech/worker.ts")],
  outfile: path.join(root, "dist-electron", "speech-worker.mjs"),
  bundle: true,
  platform: "node",
  target: "node24",
  format: "esm",
  external: ["transcribe-cpp"]
};

if (watch) {
  await rm(outfile, { force: true });
  const ctx = await context(options);
  await ctx.watch();
  await (await context(speechWorker)).watch();
  console.log("Watching Electron main process...");
} else {
  await Promise.all([build(options), build(speechWorker)]);
}
