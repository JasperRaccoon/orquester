/**
 * Codex — a model's autocompact limit, from the CLI's catalogue to the thread config, against the
 * scripted mock app-server.
 */

import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { it, type TestContext } from "node:test";

import { createCodexAdapter } from "./index.ts";
import { createFakeContext, writeMockCodexServer, type MockConfig } from "./testing.ts";

async function setup(t: TestContext, mock: Omit<MockConfig, "logPath">) {
  const server = writeMockCodexServer(mock);
  const { context, abort } = createFakeContext({ resolveBin: () => Promise.resolve(server.bin) });
  const adapter = await createCodexAdapter(context);
  t.after(async () => {
    await adapter.stopAll();
    abort.abort();
    rmSync(server.dir, { recursive: true, force: true });
  });
  const start = async (autoCompactLimits?: Record<string, number>, resumeCursor?: unknown) => {
    await adapter.startSession({
      threadId: "t1",
      cwd: process.cwd(),
      home: { kind: "system", path: server.dir },
      runtimeMode: "approval-required",
      modelSelection: { model: "gpt-5.5" },
      ...(autoCompactLimits !== undefined ? { autoCompactLimits } : {}),
      ...(resumeCursor !== undefined ? { resumeCursor } : {})
    });
    const opened = server.received().filter((frame) => frame.method === "thread/start" || frame.method === "thread/resume").at(-1);
    return { method: opened?.method, config: (opened?.params as { config?: Record<string, unknown> }).config ?? {} };
  };
  return { adapter, start };
}

const GPT_5_5 = { slug: "gpt-5.5", context_window: 272_000, max_context_window: 872_000, effective_context_window_percent: 95 };

it("offers what the CLI hands out of each window, and asks for the raw window that hands out the limit", async (t) => {
  const { adapter, start } = await setup(t, { debugModels: [GPT_5_5] });
  const model = (await adapter.refreshSnapshot()).models.find((entry) => entry.slug === "gpt-5.5");
  assert.deepEqual(model?.autoCompact, { key: "gpt-5.5", maxTokens: 828_400, defaultTokens: 258_400 });

  const opened = await start({ "gpt-5.5": 828_400, "gpt-other": 200_000 });
  assert.equal(opened.method, "thread/start");
  assert.equal(opened.config.model_context_window, 872_000);
  assert.equal(opened.config.model_auto_compact_token_limit, 784_800, "a lower one in config.toml must not win");

  const resumed = await start({ "gpt-5.5": 400_000 }, { threadId: "thread-mock-1" });
  assert.equal(resumed.method, "thread/resume");
  assert.equal(resumed.config.model_context_window, 421_053);
});

it("leaves the CLI's own window alone when the model has no limit", async (t) => {
  const { start } = await setup(t, { debugModels: [GPT_5_5] });
  const { config } = await start({ "gpt-other": 200_000 });
  assert.equal("model_context_window" in config, false);
  assert.equal("model_auto_compact_token_limit" in config, false);
});

it("a CLI that prints no catalogue still probes, without offering a limit", async (t) => {
  const { adapter } = await setup(t, {});
  const snapshot = await adapter.refreshSnapshot();
  assert.equal(snapshot.status, "ready");
  assert.equal(snapshot.models[0]?.autoCompact, undefined);
});
