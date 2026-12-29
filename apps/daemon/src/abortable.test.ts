import assert from "node:assert/strict";
import test from "node:test";

import { abortable } from "./abortable.ts";

test("a wait cancelled before it began ends at once, and the later failure of its promise stays handled", async () => {
  let fail!: (error: Error) => void;
  const work = new Promise<string>((_, reject) => (fail = reject));
  const wait = abortable(work, AbortSignal.abort(), () => new Error("cancelled"));
  await assert.rejects(wait, /^Error: cancelled$/);
  fail(new Error("the shared work failed"));
  // An unhandled rejection is reported before the next immediate, and fails this test.
  await new Promise((resolve) => setImmediate(resolve));
});
