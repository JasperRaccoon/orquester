import assert from "node:assert/strict";
import { describe, it } from "node:test";

import type { AdapterCapabilities, ProviderSession } from "@orquester/api/agent-chat";

import {
  autoCompactKeyOf,
  decideSessionRestart,
  profileKeyOf,
  type BoundSessionShape,
  type DesiredSessionShape
} from "./session-policy.ts";

const session: ProviderSession = {
  threadId: "t1",
  status: "ready",
  runtimeMode: "approval-required",
  createdAt: "1970-01-01T00:00:00.000Z",
  updatedAt: "1970-01-01T00:00:00.000Z"
};

const capabilities: AdapterCapabilities = {
  sessionModelSwitch: "in-session",
  showPlanModeToggle: true,
  reportsContextWindow: true,
  compaction: { type: "native" }
};

const shape = (overrides: Partial<DesiredSessionShape> = {}): DesiredSessionShape => ({
  adapter: "codex",
  runtimeMode: "approval-required",
  cwd: "/work/p",
  accountKey: "account:acc1",
  modelSelection: { model: "m1" },
  profileKey: "",
  autoCompactKey: "",
  ...overrides
});

const bound = (overrides: Partial<BoundSessionShape> = {}): BoundSessionShape => ({
  ...shape(),
  session,
  ...overrides
});

describe("session restart policy (§3.4)", () => {
  it("a profile change restarts as a PROFILE change, carrying the cursor — never an account switch", () => {
    const profile = { profileId: "p1", revision: "3", preparedDir: "/prepared/p1/codex/acc1" };
    for (const [from, to] of [
      [undefined, profile],
      [profile, undefined],
      [profile, { ...profile, revision: "4" }]
    ] as const) {
      const decision = decideSessionRestart({
        desired: shape({ profileKey: profileKeyOf(to) }),
        bound: bound({ profileKey: profileKeyOf(from) }),
        capabilities
      });
      assert.equal(decision.restart, true);
      assert.deepEqual(decision.reasons, ["profile"]);
      assert.equal(decision.carryResumeCursor, true);
    }
    assert.equal(profileKeyOf(undefined), "", "Global");
  });

  it("a changed autocompact limit restarts with the cursor, but only for the models the session's CLI was told about", () => {
    const restarts = (adapter: "codex" | "claude" | "opencode", from: Record<string, number>, to: Record<string, number>, model = "m1") => {
      const decision = decideSessionRestart({
        desired: shape({ adapter, modelSelection: { model }, autoCompactKey: autoCompactKeyOf(adapter, model, to) }),
        bound: bound({ adapter, modelSelection: { model }, autoCompactKey: autoCompactKeyOf(adapter, "m1", from) }),
        capabilities
      });
      assert.equal(decision.carryResumeCursor, true, "never at the conversation's cost");
      return decision.restart;
    };
    assert.equal(restarts("codex", {}, { m1: 500_000 }), true);
    assert.equal(restarts("codex", { m1: 500_000 }, {}), true, "back to automatic");
    assert.equal(restarts("codex", {}, { m2: 500_000 }), false, "another model's limit");
    assert.equal(restarts("codex", { m2: 500_000 }, { m2: 500_000 }, "m2"), true, "a switch to a model with its own limit");
    assert.equal(restarts("claude", {}, { m2: 500_000 }), true, "Claude's subagents may run any model");
    assert.equal(restarts("claude", { m1: 1, m2: 2 }, { m2: 2, m1: 1 }), false, "the order means nothing");
    assert.equal(restarts("opencode", {}, { m1: 500_000 }), false, "its shared server is recycled instead");
  });

  it("a cwd change restarts with the resume cursor", () => {
    const decision = decideSessionRestart({
      desired: shape({ cwd: "/work/other" }),
      bound: bound(),
      capabilities
    });
    assert.equal(decision.restart, true);
    assert.equal(decision.carryResumeCursor, true);
  });

  it("applies a model change live where the adapter can switch in session", () => {
    const decision = decideSessionRestart({
      desired: shape({ modelSelection: { model: "m2" } }),
      bound: bound(),
      capabilities
    });
    assert.equal(decision.restart, false);
  });

  it("restarts and DROPS the cursor when the adapter cannot switch model in session", () => {
    const decision = decideSessionRestart({
      desired: shape({ modelSelection: { model: "m2" } }),
      bound: bound(),
      capabilities: { ...capabilities, sessionModelSwitch: "unsupported" }
    });
    assert.equal(decision.restart, true);
    assert.equal(decision.carryResumeCursor, false);
  });

  it("Claude compares the whole selection object, options included", () => {
    const desired = shape({
      adapter: "claude",
      modelSelection: { model: "m1", options: [{ id: "thinking", value: true }] }
    });
    const decision = decideSessionRestart({
      desired,
      bound: bound({ adapter: "claude" }),
      capabilities
    });
    assert.equal(decision.restart, true);
    assert.equal(decision.carryResumeCursor, true);
  });

  it("other adapters ignore an options-only change", () => {
    const desired = shape({
      modelSelection: { model: "m1", options: [{ id: "effort", value: "high" }] }
    });
    const decision = decideSessionRestart({ desired, bound: bound(), capabilities });
    assert.equal(decision.restart, false);
  });
});
