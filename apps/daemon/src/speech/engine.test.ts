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

test("a load asked for while the last one is still ending starts afresh", async t => {
  const dir = await mkdtemp(join(tmpdir(), "voice-"));
  t.after(() => rm(dir, { force: true, recursive: true }));
  const loads: AbortSignal[] = [];
  let asked!: () => void;
  t.mock.method(globalThis, "fetch", (_url: string, { signal }: { signal: AbortSignal }) => {
    loads.push(signal);
    asked();
    return new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason), { once: true }));
  });
  const engine = new SpeechEngine(dir);
  const prepare = (signal: AbortSignal) => {
    const fetching = new Promise<void>(resolve => asked = resolve);
    return { fetching, ended: assert.rejects(engine.prepare("small", true, true, signal, () => {}), { name: "AbortError" }) };
  };
  const [left, next] = [new AbortController(), new AbortController()];
  const first = prepare(left.signal);
  await first.fetching;
  left.abort();
  const second = prepare(next.signal);
  await Promise.race([second.fetching, second.ended]);
  assert.deepEqual(loads.map(load => load.aborted), [true, false]);
  next.abort();
  await Promise.all([first.ended, second.ended]);
});
