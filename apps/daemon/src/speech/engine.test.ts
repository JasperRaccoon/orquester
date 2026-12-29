import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { SpeechEngine } from "./engine.ts";

test("a load goes on while anybody waits for it, and stops when the last one leaves", async t => {
  const dir = await mkdtemp(join(tmpdir(), "voice-"));
  t.after(() => rm(dir, { force: true, recursive: true }));
  let asked!: (signal: AbortSignal) => void;
  const fetching = new Promise<AbortSignal>(resolve => asked = resolve);
  t.mock.method(globalThis, "fetch", (_url: string, { signal }: { signal: AbortSignal }) => {
    asked(signal);
    return new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason), { once: true }));
  });
  const engine = new SpeechEngine(dir);
  const [first, second, dictation] = [new AbortController(), new AbortController(), new AbortController()];
  const waiting = [
    engine.prepare("small", true, true, first.signal, () => {}),
    engine.prepare("small", true, false, second.signal, () => {}),
    engine.start({ model: "small", cpuOnly: true, language: "auto", filterSilence: true }, dictation.signal)
  ].map(wait => assert.rejects(wait));
  const load = await fetching;
  first.abort();
  assert.equal(load.aborted, false);
  dictation.abort();
  assert.equal(load.aborted, false);
  second.abort();
  assert.equal(load.aborted, true);
  await Promise.all(waiting);
});
