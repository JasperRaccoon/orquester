import test from "node:test";
import assert from "node:assert/strict";

import type { ProviderUsageWindow } from "@orquester/api";

import { compactCount, mergeProviderUsageWindows, providerWindowsToNormalized, resetCell } from "./usage-format.ts";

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

test("a count that rounds to 1000 of its unit reads in the next one", () => {
  assert.equal(compactCount(999_600), "1M");
  assert.equal(compactCount(999_600_000), "1B");
});
