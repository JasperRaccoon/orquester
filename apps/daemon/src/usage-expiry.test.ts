import { type TestContext, test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { parseClaudeUsage } from "./usage-parse.ts";
import { createClaudeSource } from "./usage-sources.ts";

const NOW = Date.parse("2026-07-21T08:00:00Z");
const PAST = "2026-07-21T07:59:00Z";
const FUTURE = "2026-07-21T12:00:00Z";

test("parseClaudeUsage drops a window whose reset time has already passed", () => {
  const usage = parseClaudeUsage(
    {
      five_hour: { utilization: 50, resets_at: PAST },
      seven_day: { utilization: 100, resets_at: FUTURE }
    },
    {},
    NOW
  );
  assert.equal(usage.session, null); // already reset → not a current reading
  assert.equal(usage.weekly?.percent, 100);
});

/** A signed-in Claude home whose token expires 90 minutes in, an endpoint that always answers `body`, and a clock. */
async function fixture(t: TestContext, body: unknown) {
  const claudeHome = await mkdtemp(join(tmpdir(), "orq-usage-expiry-"));
  const userhome = await mkdtemp(join(tmpdir(), "orq-usage-expiry-home-"));
  t.after(async () => {
    await rm(claudeHome, { recursive: true, force: true });
    await rm(userhome, { recursive: true, force: true });
  });
  await writeFile(
    join(claudeHome, ".credentials.json"),
    JSON.stringify({ claudeAiOauth: { accessToken: "tok", expiresAt: NOW + 90 * 60_000, subscriptionType: "max" } })
  );
  const state = { clock: NOW, fetches: 0 };
  t.mock.method(globalThis, "fetch", (async () => {
    state.fetches++;
    return { ok: true, status: 200, headers: { get: () => null }, json: async () => body } as unknown as Response;
  }) as unknown as typeof fetch);
  return { source: createClaudeSource({ userhome, claudeHome, now: () => state.clock }), state };
}

test("expired-token lastGood serves only windows that have not reset yet", async (t) => {
  // Weekly window resets 1h after the fetch; session window 4h after.
  const { source, state } = await fixture(t, {
    five_hour: { utilization: 50, resets_at: new Date(NOW + 4 * 3_600_000).toISOString() },
    seven_day: { utilization: 100, resets_at: new Date(NOW + 3_600_000).toISOString() }
  });

  const fresh = await source();
  assert.equal(state.fetches, 1);
  assert.equal(fresh?.weekly?.percent, 100); // valid while the window is current

  // 2h later the token is expired (no refetch possible) and the weekly window has
  // reset: the served last-known reading must not keep claiming 100%.
  state.clock = NOW + 2 * 3_600_000;
  const served = await source();
  assert.equal(state.fetches, 1, "expired token must not refetch");
  assert.equal(served?.stale, true);
  assert.equal(served?.weekly, null); // window reset an hour ago → dead reading
  assert.equal(served?.session?.percent, 50); // still inside its window → kept
});

test("expired-token lastGood serves a refilled 5h window as 0% instead of dropping it", async (t) => {
  // Session window resets 1h after the fetch; the burnt weekly one 3 days after.
  const { source, state } = await fixture(t, {
    five_hour: { utilization: 31, resets_at: new Date(NOW + 3_600_000).toISOString() },
    seven_day: { utilization: 100, resets_at: new Date(NOW + 72 * 3_600_000).toISOString() }
  });

  assert.equal((await source())?.session?.percent, 31);

  // A day later the account sat idle on its burnt week and the token is expired:
  // the 5h window refilled, so it reads 0% (no reset running), not a missing bar.
  state.clock = NOW + 24 * 3_600_000;
  const served = await source();
  assert.equal(served?.stale, true);
  assert.deepEqual(served?.session, { percent: 0, windowMinutes: 300 });
  assert.equal(served?.weekly?.percent, 100);
});

test("a source that never read a 5h window still serves none", async (t) => {
  const { source, state } = await fixture(t, { seven_day: { utilization: 40, resets_at: new Date(NOW + 72 * 3_600_000).toISOString() } });

  await source();
  state.clock = NOW + 24 * 3_600_000;
  const served = await source();
  assert.equal(served?.session, null);
  assert.equal(served?.weekly?.percent, 40);
});
