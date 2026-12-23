import assert from "node:assert/strict";
import { describe, it } from "node:test";

import type { AgentUsage } from "@orquester/api";

import { limitRows } from "./usage-limits.logic";

const NOW = Date.parse("2026-12-23T12:00:00.000Z");
const inHours = (hours: number) => new Date(NOW + hours * 3_600_000).toISOString();
const agent = (over: Partial<AgentUsage>): AgentUsage => ({ id: "claude", available: true, stale: false, session: null, weekly: null, ...over });

describe("limitRows", () => {
  it("says when a window fills up at this pace, and only if that is before it resets", () => {
    // Half of the 5h session gone: 80% used fills in 37.5 min; 52% is on pace, not a warning.
    const [session] = limitRows([agent({ session: { percent: 80, resetsAt: inHours(2.5) } })], NOW);
    assert.equal(session!.outlook, "running-out");
    assert.equal(Math.round(session!.fullInMins! * 10) / 10, 37.5);
    const [calm] = limitRows([agent({ session: { percent: 52, resetsAt: inHours(2.5) } })], NOW);
    assert.equal(calm!.outlook, "fine");
  });

  it("projects nothing from a stale reading or the first minutes of a window", () => {
    const session = { percent: 80, resetsAt: inHours(2.5) };
    assert.equal(limitRows([agent({ stale: true, session })], NOW)[0]!.outlook, "fine");
    assert.equal(limitRows([agent({ session: { percent: 12, resetsAt: inHours(4.9) } })], NOW)[0]!.outlook, "fine");
  });

  it("puts a reached limit first, then what is running out, then the fullest", () => {
    const rows = limitRows(
      [
        agent({ session: { percent: 80, resetsAt: inHours(2.5) }, weekly: { percent: 90, resetsAt: inHours(2) } }),
        agent({ id: "codex", session: { percent: 100, resetsAt: inHours(1) } }),
        agent({ id: "grok", available: false, session: { percent: 100 } })
      ],
      NOW
    );
    assert.deepEqual(rows.map((r) => r.key), ["codex:session", "claude:session", "claude:weekly"]);
  });
});
