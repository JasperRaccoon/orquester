import assert from "node:assert/strict";
import test from "node:test";

import { agentPrefsSchema, applyAppConfigUpdate, autoCompactLimitsFor, parseAppConfig } from "./index.ts";

test("an unreadable autocompact limit is dropped alone, never the rest of the file", () => {
  const { agents } = parseAppConfig({
    agents: {
      claudeTimeoutMinutes: 12,
      autoCompactLimits: {
        claude: { "claude-opus-5-6": 800_000, low: 99_999, half: 200_000.5, text: "300000" },
        codex: { none: 5 },
        grok: "nope"
      }
    }
  });
  assert.equal(agents.claudeTimeoutMinutes, 12);
  assert.deepEqual(agents.autoCompactLimits, { claude: { "claude-opus-5-6": 800_000 } });
  assert.deepEqual(parseAppConfig({ agents: { autoCompactLimits: [1] } }).agents.autoCompactLimits, {});
  // Never an inherited key.
  assert.deepEqual(autoCompactLimitsFor(agents, "toString"), {});
});

test("a write takes a limit away, and a client that knows no limits keeps them", () => {
  const stored = { version: 1, agents: { ...agentPrefsSchema.parse({}), autoCompactLimits: { claude: { a: 200_000, b: 300_000 } } } };
  const cleared = applyAppConfigUpdate(stored, { agents: { ...stored.agents, autoCompactLimits: { claude: { b: 300_000 } } } });
  assert.deepEqual(cleared.config.agents.autoCompactLimits, { claude: { b: 300_000 } });
  const { autoCompactLimits: _unknown, ...older } = stored.agents;
  assert.deepEqual(applyAppConfigUpdate(stored, { agents: older }).config.agents.autoCompactLimits, stored.agents.autoCompactLimits);
});
