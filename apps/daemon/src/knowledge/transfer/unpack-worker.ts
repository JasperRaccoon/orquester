/**
 * The graph file importer's worker (`graph-file.ts` `inWorker` starts one per job): the jobs that
 * touch every one of a graph file's tens of thousands of files, off the daemon's event loop.
 * Unpacked one by one there, each file needs a dozen turns of it, so a busy daemon took minutes for
 * what takes seconds here.
 *
 * - `extract`: `agent-profile/import/zip.ts` `extractZip`, with its rules and limits, as is;
 * - `private`: every directory under `root` to 0700 and every file to 0600 (symlinks untouched).
 *
 * It runs with tsx registered (`ts-worker.ts`) and imports only `extractZip`'s module and Node built-ins.
 */

import { chmod, lstat, readdir } from "node:fs/promises";
import { join } from "node:path";
import { parentPort } from "node:worker_threads";

import { extractZip } from "../../agent-profile/import/zip.ts";
import { AgentProfileError } from "../../agent-profile/errors.ts";

/** Main thread -> worker. */
export type UnpackJob = { kind: "extract"; file: string; dir: string; limits: Parameters<typeof extractZip>[2] } | { kind: "private"; root: string };

/** Worker -> main thread: done, or the error as thrown (an `AgentProfileError` keeps its status and code). */
export type UnpackReply =
  | { ok: true }
  | { ok: false; message: string; errno?: string; profile?: { status: number; code: AgentProfileError["code"] } };

const port = parentPort;
if (!port) throw new Error("unpack-worker.ts runs only as a worker thread");

async function makePrivate(path: string): Promise<void> {
  const found = await lstat(path);
  if (found.isDirectory()) {
    await chmod(path, 0o700);
    for (const name of await readdir(path)) await makePrivate(join(path, name));
  } else if (found.isFile()) {
    await chmod(path, 0o600);
  }
}

port.once("message", (job: UnpackJob) => {
  (job.kind === "extract" ? extractZip(job.file, job.dir, job.limits) : makePrivate(job.root)).then(
    () => port.postMessage({ ok: true } satisfies UnpackReply),
    (error: unknown) => {
      const errno = (error as NodeJS.ErrnoException | null)?.code;
      port.postMessage({
        ok: false,
        message: error instanceof Error ? error.message : String(error),
        ...(typeof errno === "string" ? { errno } : {}),
        ...(error instanceof AgentProfileError ? { profile: { status: error.status, code: error.code } } : {})
      } satisfies UnpackReply);
    }
  );
});
