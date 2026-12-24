/**
 * OpenCode — the user's autocompact limits as a server starts with them, against the scripted
 * mock peer of `testing/peer.ts`.
 */

import assert from "node:assert/strict";
import { test, type TestContext } from "node:test";

import { OpenCodeServerPool } from "./server.ts";
import { makePeer } from "./testing/peer.ts";

const USER_CONFIG = { theme: "x", provider: { openai: { options: { baseURL: "http://localhost" } } } };

function cliModel(slug: string, limit: Record<string, number>): string {
  const [, ...id] = slug.split("/");
  return `${slug}\n${JSON.stringify({ id: id.join("/"), name: slug, limit }, null, 2)}`;
}

/** The config content and maximums of a server started with `limits`, and what was logged. */
async function startWith(t: TestContext, limits: Record<string, number>, models: string) {
  const peer = makePeer();
  const warnings: string[] = [];
  const quiet = () => undefined;
  const controller = new AbortController();
  const pool = new OpenCodeServerPool({
    logger: { debug: quiet, info: quiet, warn: (message) => void warnings.push(message), error: quiet },
    resolveBin: async () => peer.bin,
    buildEnv: () => ({
      PATH: process.env.PATH ?? "",
      HOME: peer.dir,
      TMPDIR: peer.dir,
      OPENCODE_CONFIG_CONTENT: JSON.stringify(USER_CONFIG),
      MOCK_CLI_MODELS: models,
      MOCK_REPORT_ENV: "OPENCODE_CONFIG_CONTENT"
    }),
    autoCompactLimits: async () => limits,
    signal: controller.signal
  });
  t.after(async () => {
    await pool.stopAll();
    controller.abort();
    peer.cleanup();
  });
  const server = await pool.acquire(peer.dir);
  const env = await server.client(peer.dir).get<{ OPENCODE_CONFIG_CONTENT: string }>("/__peer/env", { timeoutMs: 5_000 });
  server.release();
  return { config: JSON.parse(env.OPENCODE_CONFIG_CONTENT) as unknown, maximums: [...server.contextMaximums], warnings };
}

test("a limit under the model's window becomes its `limit`, merged into the user's config, and the real one is kept", async (t) => {
  const models = [
    cliModel("openai/gpt", { context: 1_000_000, input: 900_000, output: 128_000 }),
    cliModel("openrouter/vendor/big", { context: 500_000, output: 64_000 }),
    cliModel("openai/small", { context: 150_000, output: 32_000 }),
    cliModel("openai/untouched", { context: 400_000, output: 32_000 })
  ].join("\n");
  const started = await startWith(
    t,
    { "openai/gpt": 300_000, "openrouter/vendor/big": 200_000, "openai/small": 200_000, "gone/model": 100_000 },
    models
  );
  assert.deepEqual(started.config, {
    ...USER_CONFIG,
    provider: {
      openai: {
        ...USER_CONFIG.provider.openai,
        models: { gpt: { limit: { context: 300_000, input: 300_000, output: 128_000 } } }
      },
      openrouter: { models: { "vendor/big": { limit: { context: 200_000, output: 64_000 } } } }
    }
  });
  assert.deepEqual(started.maximums, [["openai/gpt", 1_000_000], ["openrouter/vendor/big", 500_000]]);
});

test("without a limit the server starts with the user's config as it is", async (t) => {
  const started = await startWith(t, {}, cliModel("openai/gpt", { context: 1_000_000, output: 128_000 }));
  assert.deepEqual(started.config, USER_CONFIG);
});

test("a server still starts, without the limits, when the CLI cannot list the models", async (t) => {
  const started = await startWith(t, { "openai/gpt": 300_000 }, "fail");
  assert.deepEqual(started.config, USER_CONFIG);
  assert.equal(started.warnings.length, 1);
});
