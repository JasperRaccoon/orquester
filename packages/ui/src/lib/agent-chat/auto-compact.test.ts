import assert from "node:assert/strict";
import { test } from "node:test";
import type { ProviderSnapshot } from "@orquester/api/agent-chat";
import { autoCompactAgents, autoCompactText, parseAutoCompactText, withAutoCompactLimit } from "./auto-compact";

const provider = (id: string, models: unknown[]) => ({ id, models }) as unknown as ProviderSnapshot;

test("one row per limit, named after the model rather than its alias; a broken or tiny one offers nothing", () => {
  const agents = autoCompactAgents(
    [
      provider("claude", [
        { slug: "default", name: "Default (Opus)", autoCompact: { key: "opus-id", maxTokens: 1_000_000 } },
        { slug: "opus", name: "Opus", subProvider: "opus-id", autoCompact: { key: "opus-id", maxTokens: 1_000_000 } },
        { slug: "sonnet", name: "Sonnet", autoCompact: { key: 4 } },
        { slug: "small", name: "Small", autoCompact: { key: "small", maxTokens: 64_000 } },
        { slug: "plain", name: "Plain" }
      ]),
      provider("codex", [{ slug: "gpt", name: "GPT", autoCompact: { key: "gpt", maxTokens: "lots", defaultTokens: 258_400 } }]),
      provider("grok", [{ slug: "grok", name: "Grok" }])
    ],
    { claude: { "opus-id": 800_000, gone: 200_000 } }
  );
  assert.deepEqual(agents, [
    {
      adapter: "claude",
      label: "Claude",
      models: [
        { key: "opus-id", maxTokens: 1_000_000, name: "Opus", detail: "opus-id" },
        { key: "gone", name: "gone" }
      ]
    },
    { adapter: "codex", label: "Codex", models: [{ key: "gpt", defaultTokens: 258_400, name: "GPT" }] }
  ]);
});

test("the field reads thousands, whole counts and millions, held to what the model takes", () => {
  assert.equal(parseAutoCompactText("800", 1_000_000), 800_000);
  assert.equal(parseAutoCompactText(" 800K ", 1_000_000), 800_000);
  assert.equal(parseAutoCompactText("1m", undefined), 1_000_000);
  assert.equal(parseAutoCompactText("800,000", 1_000_000), 800_000);
  assert.equal(parseAutoCompactText("1000", 828_400), 828_400);
  assert.equal(parseAutoCompactText("5", 1_000_000), 100_000);
  assert.equal(parseAutoCompactText("", 1_000_000), null);
  assert.equal(parseAutoCompactText("lots", 1_000_000), undefined);
  for (const value of [828_400, 100_000, 1_000_000]) {
    assert.equal(parseAutoCompactText(autoCompactText(value), undefined), value, "what it shows reads back the same");
  }
});

test("setting and taking away one limit leaves the others", () => {
  const limits = { claude: { a: 200_000 }, codex: { b: 300_000 } };
  assert.deepEqual(withAutoCompactLimit(limits, "claude", "c", 400_000), { claude: { a: 200_000, c: 400_000 }, codex: { b: 300_000 } });
  assert.deepEqual(withAutoCompactLimit(limits, "claude", "a", null), { codex: { b: 300_000 } });
});
