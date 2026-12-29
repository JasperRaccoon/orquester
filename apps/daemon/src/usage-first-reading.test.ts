import assert from "node:assert/strict";
import test from "node:test";

import { UsageService } from "./usage.ts";

test("whenFirstReading waits for the first reading after start, and is bounded", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let release!: () => void;
  const gate = new Promise<void>((resolve) => (release = resolve));
  const service = new UsageService({
    fetchClaude: async () => {
      await gate;
      return { id: "claude", available: true, stale: false, session: { percent: 7 }, weekly: null };
    },
    readCodex: async () => null,
    getPrefs: async () => ({ enabled: true, agents: {}, chip: "busiest" })
  });
  const bounded = service.whenFirstReading(5);
  t.mock.timers.tick(5);
  await bounded;
  t.after(() => service.stop());
  service.start();
  let done = false;
  const waiting = service.whenFirstReading(60_000).then(() => (done = true));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(done, false);
  release();
  await waiting;
  assert.equal((await service.snapshot()).agents[0]?.session?.percent, 7);
});

test("a recompute asked for while one runs reads again after it, once for all who asked", async () => {
  let release!: () => void;
  const gate = new Promise<void>((resolve) => (release = resolve));
  let reads = 0;
  const service = new UsageService({
    fetchClaude: async () => {
      const percent = ++reads;
      if (percent === 1) await gate;
      return { id: "claude", available: true, stale: false, session: { percent }, weekly: null };
    },
    readCodex: async () => null,
    getPrefs: async () => ({ enabled: true, agents: {}, chip: "busiest" })
  });
  const first = service.recompute();
  const others = [service.recompute(), service.snapshot(true)];
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(reads, 1);
  release();
  await first;
  await Promise.all(others);
  assert.equal(reads, 2);
  assert.equal((await service.snapshot()).agents[0]?.session?.percent, 2);
});
