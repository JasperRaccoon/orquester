/**
 * Worker threads that run one of the daemon's `.ts` modules.
 *
 * The daemon runs as `node --import tsx …`. Node 22 and later carry that loader into a worker
 * thread; Node 20 does not, so there a worker on a `.ts` file fails at once with `Unknown file
 * extension ".ts"`. {@link startTsWorker} starts the worker on a small bootstrap that registers
 * tsx in the worker itself, then imports the module: the same on every Node the daemon runs on
 * (registering it again where the loader was inherited is harmless).
 */

import { Worker, type WorkerOptions } from "node:worker_threads";

/** tsx's ESM API, resolved from the daemon (the bootstrap is a `data:` module, which resolves nothing bare). */
const TSX_ESM_API = import.meta.resolve("tsx/esm/api");

/** A worker thread running `module` (a `.ts` file of the daemon) with tsx registered in it. */
export function startTsWorker(module: URL, options?: WorkerOptions): Worker {
  const bootstrap = `import { register } from ${JSON.stringify(TSX_ESM_API)};\nregister();\nawait import(${JSON.stringify(module.href)});\n`;
  return new Worker(new URL(`data:text/javascript,${encodeURIComponent(bootstrap)}`), options);
}
