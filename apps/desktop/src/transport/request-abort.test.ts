import assert from "node:assert/strict";
import { test } from "node:test";

import { withRequestAbort } from "./request-abort";

/** A request in flight that fails as the main process reports a destroyed one. */
function inFlight(signal: AbortSignal) {
  let fail!: (error: Error) => void;
  const request = withRequestAbort(
    signal,
    () => fail(new Error("socket hang up")),
    () => new Promise<never>((_resolve, reject) => (fail = reject))
  );
  return { request, fail };
}

test("a request aborted in flight rejects with the signal's reason", async () => {
  for (const reason of [undefined, new DOMException("The operation timed out.", "TimeoutError")]) {
    const controller = new AbortController();
    const { request } = inFlight(controller.signal);
    controller.abort(reason);
    await assert.rejects(request, (error) => error === controller.signal.reason);
  }
});

test("a request that fails without an abort keeps its own error", async () => {
  const { request, fail } = inFlight(new AbortController().signal);
  fail(new Error("socket hang up"));
  await assert.rejects(request, /socket hang up/);
});
