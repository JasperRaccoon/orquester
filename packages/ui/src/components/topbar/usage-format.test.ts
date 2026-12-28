import test from "node:test";
import assert from "node:assert/strict";

import type { AgentUsage, ProviderUsageWindow } from "@orquester/api";
import { usagePrefsSchema } from "@orquester/config";

import {
  mergeProviderUsageWindows,
  missingUsageAgents,
  normalizeUsageWindows,
  pickDriver,
  providerWindowsToNormalized,
  resetCell
} from "./usage-format.ts";

const win = (over: Partial<ProviderUsageWindow> & { id: string }): ProviderUsageWindow => ({
  kind: "session",
  label: "5h",
  usedPercent: 10,
  ...over
});

test("a sparse update replaces only the windows it names", () => {
  const previous = [win({ id: "5h", usedPercent: 10 }), win({ id: "week", usedPercent: 80 })];
  const merged = mergeProviderUsageWindows(previous, [win({ id: "5h", usedPercent: 55 })]);
  assert.deepEqual(
    merged.map((w) => [w.id, w.usedPercent]),
    [
      ["5h", 55],
      // Omitted means unchanged, NEVER cleared — a provider that reports only
      // its 5h pool on one turn must not erase the weekly bar.
      ["week", 80]
    ]
  );
});

test("a window the daemon's own poll already covers is dropped, not printed twice", () => {
  const rows = providerWindowsToNormalized("claude", [win({ id: "session" }), win({ id: "other" })], [
    "session",
    "weekly"
  ]);
  assert.deepEqual(
    rows.map((r) => r.id),
    ["provider:other"]
  );
});

test("resetCell reads a countdown, and says so when a stale reading is past its own reset", () => {
  const now = Date.parse("2026-08-17T00:00:00Z");
  assert.equal(resetCell("2026-08-17T02:14:00Z", "relative", now), "2h 14m");
  assert.equal(resetCell("2026-08-20T14:00:30Z", "relative", now), "3d 14h");
  assert.equal(resetCell("2026-08-16T20:00:00Z", "relative", now, true), "has reset");
  assert.equal(resetCell(undefined, "relative", now), "");
});

test("the driver is the busiest agent or the chosen one, else whichever there is", () => {
  const claude: AgentUsage = { id: "claude", available: true, stale: false, session: { percent: 10 }, weekly: { percent: 20 } };
  const codex: AgentUsage = { id: "codex", available: true, stale: false, session: { percent: 80 }, weekly: { percent: 5 } };
  assert.equal(pickDriver([claude, codex], "busiest")?.id, "codex");
  assert.equal(pickDriver([claude, codex], "claude")?.id, "claude");
  assert.equal(pickDriver([codex], "claude")?.id, "codex");
  assert.equal(pickDriver([], "busiest"), null);
});

test("the missing agents are the enabled ones without a reading", () => {
  const freshPrefs = usagePrefsSchema.parse({});
  assert.deepEqual(missingUsageAgents(freshPrefs, []).sort(), ["claude", "codex", "grok"]);
  assert.deepEqual(missingUsageAgents(freshPrefs, ["claude"]).sort(), ["codex", "grok"]);
  assert.deepEqual(missingUsageAgents(usagePrefsSchema.parse({ agents: { codex: false } }), []).sort(), ["claude", "grok"]);
  assert.deepEqual(missingUsageAgents(usagePrefsSchema.parse({ enabled: false }), []), []);
});

test("the windows shown are those reported, with the scoped ones and a credit pool's amounts", () => {
  assert.deepEqual(normalizeUsageWindows("claude", { session: null, weekly: null }), []);
  const scoped = normalizeUsageWindows("claude", {
    session: { percent: 10 },
    weekly: { percent: 96 },
    scopedWindows: [{ label: "Fable", percent: 100, resetsAt: "2026-08-17T03:00:00Z" }]
  });
  assert.deepEqual(scoped.map((window) => window.percent).sort((a, b) => a - b), [10, 96, 100]);
  assert.equal(scoped.find((window) => window.label === "Fable")?.resetsAt, "2026-08-17T03:00:00Z");
  assert.deepEqual(
    normalizeUsageWindows("claude", { session: null, weekly: null, scopedWindows: [{ label: "Fable", percent: 40 }] }).map((window) => window.percent),
    [40]
  );
  const capped = normalizeUsageWindows("grok", {
    session: null,
    weekly: { percent: 70, used: 700, limit: 1000, remaining: 300, resetsAt: "2026-07-07T10:00:00Z" }
  })[0]!;
  assert.equal(capped.unit, "credits");
  assert.equal(capped.used, 700);
  assert.equal(capped.limit, 1000);
  assert.equal(capped.remaining, 300);
  assert.equal(capped.resetsAt, "2026-07-07T10:00:00Z");
});
