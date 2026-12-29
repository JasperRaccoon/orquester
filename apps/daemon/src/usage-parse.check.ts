import assert from "node:assert/strict";
import { parseClaudeUsage, parseCodexUsage, parseGrokBilling, findLastCodexTokenCount } from "./usage-parse";

const NOW = Date.parse("2026-07-07T08:00:00Z");
const future = "2026-07-07T10:00:00Z";
const futureSec = Math.floor(Date.parse(future) / 1000);
const pastSec = Math.floor(Date.parse("2026-07-01T00:00:00Z") / 1000);

// Claude legacy top-level shape (the shape verified live on-host: 45 / 69).
const claudeLegacy = parseClaudeUsage(
  { five_hour: { utilization: 45, resets_at: future }, seven_day: { utilization: 69, resets_at: future } },
  { subscriptionType: "max", rateLimitTier: "max_20x" },
  NOW
);
assert.equal(claudeLegacy.available, true);
assert.equal(claudeLegacy.session?.percent, 45);
assert.equal(claudeLegacy.weekly?.percent, 69);
assert.equal(claudeLegacy.plan, "Max 20x");
assert.deepEqual([claudeLegacy.session?.windowMinutes, claudeLegacy.weekly?.windowMinutes], [300, 10080]);
assert.equal(claudeLegacy.stale, false);

// Claude newer limits[] shape → same numbers.
const claudeLimits = parseClaudeUsage(
  { limits: [
    { kind: "session", percent: 45, resets_at: future },
    { kind: "weekly_all", percent: 69, resets_at: future }
  ] },
  { subscriptionType: "max", rateLimitTier: "max_20x" },
  NOW
);
assert.equal(claudeLimits.session?.percent, 45);
assert.equal(claudeLimits.weekly?.percent, 69);
assert.deepEqual([claudeLimits.session?.windowMinutes, claudeLimits.weekly?.windowMinutes], [300, 10080]);

// Leak bug #52326: a reset epoch bled into utilization → drop the window.
const leak = parseClaudeUsage({ five_hour: { utilization: 1783000000 }, seven_day: { utilization: 69 } }, {}, NOW);
assert.equal(leak.session, null);
assert.equal(leak.weekly?.percent, 69);

// Codex object with primary(5h)/secondary(weekly).
const codex = parseCodexUsage(
  { limit_id: "codex", plan_type: "pro",
    primary: { used_percent: 3, window_minutes: 300, resets_at: futureSec },
    secondary: { used_percent: 37, window_minutes: 10080, resets_at: futureSec } },
  NOW
);
assert.equal(codex.session?.percent, 3);
assert.equal(codex.weekly?.percent, 37);
assert.equal(codex.plan, "Pro");
assert.deepEqual([codex.session?.windowMinutes, codex.weekly?.windowMinutes], [300, 10080]);

// Week-only plan: sole pool lives under primary with a 7d limit → weekly slot,
// not the 5h session bar (the bug in the usage panel for current Pro/Plus).
const weekOnly = parseCodexUsage(
  {
    plan_type: "pro",
    primary: { used_percent: 33, window_minutes: 10080, resets_at: Math.floor(Date.parse("2026-07-08T18:00:00Z") / 1000) }
  },
  NOW
);
assert.equal(weekOnly.session, null);
assert.equal(weekOnly.weekly?.percent, 33);

// No duration metadata but reset is >6h away → treat as weekly (can't be a 5h window).
const weekByReset = parseCodexUsage(
  { primary: { used_percent: 40, resets_at: Math.floor(Date.parse("2026-07-08T18:00:00Z") / 1000) } },
  NOW
);
assert.equal(weekByReset.session, null);
assert.equal(weekByReset.weekly?.percent, 40);
assert.equal(weekByReset.weekly?.windowMinutes, undefined);

// Two windows without a stated length, both near their reset: the secondary is the weekly one.
// A length stated on one of them decides instead.
const lastHours = (primaryMinutes?: number, secondaryMinutes?: number) => {
  const { session, weekly } = parseCodexUsage(
    {
      primary: { used_percent: 20, window_minutes: primaryMinutes, resets_at: futureSec },
      secondary: { used_percent: 95, window_minutes: secondaryMinutes, resets_at: futureSec + 3 * 3600 }
    },
    NOW
  );
  return [session?.percent, weekly?.percent];
};
assert.deepEqual(lastHours(), [20, 95]);
assert.deepEqual(lastHours(300), [20, 95]);
assert.deepEqual(lastHours(undefined, 300), [95, 20]);

// Codex stale window (resets_at already past) → nulled.
const codexStale = parseCodexUsage(
  { primary: { used_percent: 3, resets_at: futureSec }, secondary: { used_percent: 37, resets_at: pastSec } },
  NOW
);
assert.equal(codexStale.session?.percent, 3);
assert.equal(codexStale.weekly, null);

// findLastCodexTokenCount returns the LAST token_count's rate_limits.
const lines = [
  JSON.stringify({ type: "event_msg", payload: { type: "token_count", rate_limits: { primary: { used_percent: 1 } } } }),
  JSON.stringify({ type: "event_msg", payload: { type: "agent_message", text: "hi" } }),
  JSON.stringify({ type: "event_msg", payload: { type: "token_count", rate_limits: { primary: { used_percent: 9 } } } }),
  ""
];
const rl = findLastCodexTokenCount(lines) as any;
assert.equal(rl.rateLimits.primary.used_percent, 9);
assert.equal(findLastCodexTokenCount(["", "not json"]), null);

// Grok billing: one weekly credit-pool window; session always null.
const grok = parseGrokBilling(
  {
    config: { creditUsagePercent: 22.4, currentPeriod: { type: "USAGE_PERIOD_TYPE_WEEKLY", start: "2026-07-01T00:00:00Z", end: future } },
    subscriptionTier: "SuperGrok Heavy"
  },
  NOW
);
assert.equal(grok.id, "grok");
assert.equal(grok.available, true);
assert.equal(grok.session, null);
assert.equal(grok.weekly?.percent, 22.4);
assert.equal(grok.weekly?.resetsAt, future);
assert.equal(grok.plan, "SuperGrok Heavy");
assert.equal(grok.weekly?.windowMinutes, (Date.parse(future) - Date.parse("2026-07-01T00:00:00Z")) / 60_000);

// Proto3: omitted creditUsagePercent on a live period means 0%, not unavailable.
const grokZero = parseGrokBilling({ config: { currentPeriod: { end: future } } }, NOW);
assert.equal(grokZero.available, true);
assert.equal(grokZero.weekly?.percent, 0);
assert.equal(grokZero.weekly?.windowMinutes, undefined, "no period start: length unknown");

// A period that already ended is not current usage; garbage bodies are unavailable.
assert.equal(parseGrokBilling({ config: { creditUsagePercent: 80, currentPeriod: { end: "2026-07-01T00:00:00Z" } } }, NOW).available, false);
assert.equal(parseGrokBilling({ nope: true }, NOW).available, false);
assert.equal(parseGrokBilling(null, NOW).available, false);

console.log("usage-parse.check OK");
