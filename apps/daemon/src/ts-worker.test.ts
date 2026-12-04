import assert from "node:assert/strict";
import { test } from "node:test";
import { Worker } from "node:worker_threads";

import { startTsWorker } from "./ts-worker.ts";

const fixture = new URL("./ts-worker.test-fixture.ts", import.meta.url);

/** The worker's first message, or its error's message. */
function first(worker: Worker): Promise<string> {
  return new Promise((resolve) => {
    worker.once("message", (message: string) => resolve(message));
    worker.once("error", (error) => resolve(`error: ${error.message}`));
  }).finally(() => void worker.terminate()) as Promise<string>;
}

test("a worker on a .ts module loads it with no tsx loader carried over from the daemon (as on Node 20)", async () => {
  // No inherited `--import tsx`: what a worker gets on Node 20.
  assert.match(await first(new Worker(fixture, { execArgv: [] })), /^error: /, "a plain worker cannot load it");
  assert.equal(await first(startTsWorker(fixture, { execArgv: [] })), "loaded 42");
  // With the loader inherited (Node 22 and later) it loads all the same.
  assert.equal(await first(startTsWorker(fixture)), "loaded 42");
});
