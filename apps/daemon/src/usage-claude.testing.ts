import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { TestContext } from "node:test";
import { createClaudeSource } from "./usage-sources.ts";

/** A signed-in Claude home whose token expires 90 minutes after `now`, an endpoint that always answers `body`, and a clock starting at `now`. */
export async function claudeUsageFixture(t: TestContext, now: number, body: unknown) {
  const claudeHome = await mkdtemp(join(tmpdir(), "orq-usage-claude-"));
  const userhome = await mkdtemp(join(tmpdir(), "orq-usage-claude-home-"));
  t.after(async () => {
    await rm(claudeHome, { recursive: true, force: true });
    await rm(userhome, { recursive: true, force: true });
  });
  await writeFile(
    join(claudeHome, ".credentials.json"),
    JSON.stringify({ claudeAiOauth: { accessToken: "tok", expiresAt: now + 90 * 60_000, subscriptionType: "max" } })
  );
  const state = { clock: now, fetches: 0 };
  t.mock.method(globalThis, "fetch", (async () => {
    state.fetches++;
    return { ok: true, status: 200, headers: { get: () => null }, json: async () => body } as unknown as Response;
  }) as unknown as typeof fetch);
  return { source: createClaudeSource({ userhome, claudeHome, now: () => state.clock }), state };
}
