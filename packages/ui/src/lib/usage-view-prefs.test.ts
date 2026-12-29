import assert from "node:assert/strict";
import { afterEach, describe, it } from "node:test";

import { mapStorage } from "./agent-chat/test-helpers.ts";
import { readUsageViewPrefs, writeUsageViewPrefs } from "./usage-view-prefs.ts";

const g = globalThis as Record<string, unknown>;

function install(): Storage {
  const stored = new Map<string, string>();
  const storage = mapStorage(() => stored);
  g.localStorage = storage;
  return storage;
}

afterEach(() => {
  delete g.localStorage;
});

const DEFAULTS = { tab: "cost", range: "30d", hiddenAgents: [], breakdown: "model" };

describe("usage view prefs", () => {
  it("defaults to cost over 30 days, every agent shown, by model", () => {
    install();
    assert.deepEqual(readUsageViewPrefs(), DEFAULTS);
    delete g.localStorage;
    assert.deepEqual(readUsageViewPrefs(), DEFAULTS, "no storage at all");
  });

  it("round-trips a saved choice", () => {
    install();
    const prefs = { tab: "limits" as const, range: "24h" as const, hiddenAgents: ["grok", "opencode"], breakdown: "project" as const };
    writeUsageViewPrefs(prefs);
    assert.deepEqual(readUsageViewPrefs(), prefs);
  });

  it("drops only the invalid fields of a stored record", () => {
    const storage = install();
    storage.setItem("orquester:usage-view", JSON.stringify({ tab: "tokens", range: "365d", hiddenAgents: ["codex", 7, "", "codex"], breakdown: null, extra: 1 }));
    assert.deepEqual(readUsageViewPrefs(), { tab: "tokens", range: "30d", hiddenAgents: ["codex"], breakdown: "model" });
  });

  it("reads corrupt JSON or a non-object as the defaults", () => {
    const storage = install();
    storage.setItem("orquester:usage-view", "{not json");
    assert.deepEqual(readUsageViewPrefs(), DEFAULTS);
    storage.setItem("orquester:usage-view", JSON.stringify(["cost"]));
    assert.deepEqual(readUsageViewPrefs(), DEFAULTS);
  });

  it("a failing write does not throw", () => {
    const storage = install();
    storage.setItem = () => {
      throw new Error("QuotaExceededError");
    };
    assert.doesNotThrow(() => writeUsageViewPrefs({ ...DEFAULTS, tab: "tokens" } as never));
  });
});
