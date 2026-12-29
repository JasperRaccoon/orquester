import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { sessionProfileRoutes, sessionProfileScopeProblem } from "./session-profiles.ts";

describe("Agent Profiles routes", () => {
  it("encodes ids into their paths", () => {
    assert.equal(sessionProfileRoutes.item("p 1", "a/b"), "/api/session-profiles/p%201/items/a%2Fb");
  });

  it("validates scopes: non-empty, known agents, one agent for plugins and hooks, no OpenCode hooks", () => {
    assert.equal(sessionProfileScopeProblem("skill", "all"), null);
    assert.equal(sessionProfileScopeProblem("mcp", ["claude", "grok"]), null);
    assert.match(sessionProfileScopeProblem("skill", [])!, /non-empty/);
    assert.match(sessionProfileScopeProblem("skill", ["cursor"])!, /unknown agent/);
    assert.match(sessionProfileScopeProblem("skill", ["claude", "claude"])!, /twice/);
    assert.match(sessionProfileScopeProblem("plugin", "all")!, /exactly one agent/);
    assert.match(sessionProfileScopeProblem("hook", ["claude", "codex"])!, /exactly one agent/);
    assert.equal(sessionProfileScopeProblem("plugin", ["opencode"]), null);
    assert.match(sessionProfileScopeProblem("hook", ["opencode"])!, /no hooks/);
  });
});
