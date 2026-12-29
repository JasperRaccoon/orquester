/**
 * The OpenCode column of the decision table and the permission-mode
 * table — every row, asserted against the rules the adapter actually sends.
 */

import assert from "node:assert/strict";
import test from "node:test";

import type { ApprovalDecision } from "@orquester/api/agent-chat";

import {
  buildSnapshot,
  unusableSnapshot
} from "./snapshot.ts";
import {
  approvalOptionsFor,
  buildOpenCodePermissionRules,
  mapPermissionToRequestType,
  toOpenCodePermissionReply,
  type OpenCodePermissionRuleset
} from "./ruleset.ts";

/** What OpenCode does with `permission` asked for `target`: the last rule matching both decides. */
function decisionFor(
  rules: OpenCodePermissionRuleset,
  permission: string,
  target = "anything"
): string | undefined {
  const matches = (pattern: string, text: string): boolean =>
    new RegExp(`^${pattern.replaceAll(".", "\\.").replaceAll("*", ".*")}$`).test(text);
  return rules
    .filter((rule) => matches(rule.permission, permission) && matches(rule.pattern, target))
    .at(-1)?.action;
}

// ---------------------------------------------------------------------------
// the decision mapping table, OpenCode column
// ---------------------------------------------------------------------------

test("every decision maps to the reply the OpenCode column names", () => {
  const table: [ApprovalDecision, "once" | "always" | "reject"][] = [
    ["accept", "once"],
    ["acceptForSession", "always"],
    ["acceptAlways", "always"],
    ["decline", "reject"],
    ["cancel", "reject"]
  ];
  for (const [decision, expected] of table) {
    assert.equal(toOpenCodePermissionReply(decision), expected, `decision ${decision}`);
  }
});

test("the card falls back to the default four when the ask names no patterns", () => {
  const options = approvalOptionsFor({
    id: "per_1",
    sessionID: "ses_1",
    permission: "webfetch",
    patterns: []
  });
  assert.deepEqual(
    options.map((option) => option.decision),
    ["accept", "acceptForSession", "decline", "cancel"]
  );
  const workspace = options.find((option) => option.decision === "acceptForSession");
  assert.match(String(workspace?.warning), /other OpenCode sessions in this workspace/);
});

test("a permission maps to a canonical request type", () => {
  assert.equal(mapPermissionToRequestType("read"), "file_read_approval");
  assert.equal(mapPermissionToRequestType("edit"), "file_change_approval");
  assert.equal(mapPermissionToRequestType("bash"), "command_execution_approval");
  // Every other OpenCode permission still needs an actionable card.
  assert.equal(mapPermissionToRequestType("doom_loop"), "command_execution_approval");
  assert.equal(mapPermissionToRequestType("external_directory"), "command_execution_approval");
});

// ---------------------------------------------------------------------------
// the permission-mode table, OpenCode column
// ---------------------------------------------------------------------------

test("full access: `*`→allow plus an explicit external_directory allow", () => {
  const rules = buildOpenCodePermissionRules("full-access");
  assert.deepEqual(rules, [
    { permission: "*", pattern: "*", action: "allow" },
    { permission: "external_directory", pattern: "*", action: "allow" }
  ]);
});

test("supervised: `*`→ask, reads allow except `.env`", () => {
  const rules = buildOpenCodePermissionRules("approval-required");
  assert.equal(decisionFor(rules, "a_tool_no_rule_names"), "ask");
  assert.equal(decisionFor(rules, "read", "/repo/a.ts"), "allow");
  assert.equal(decisionFor(rules, "read", "/repo/.env"), "ask");
  assert.equal(decisionFor(rules, "read", "/repo/.env.local"), "ask");
  assert.equal(decisionFor(rules, "read", "/repo/.env.example"), "allow");
  assert.equal(decisionFor(rules, "edit"), "ask");
});

test("accept edits permits edits while shell and sensitive reads still ask", () => {
  const rules = buildOpenCodePermissionRules("auto-accept-edits");
  assert.equal(decisionFor(rules, "edit"), "allow");
  assert.equal(decisionFor(rules, "bash"), "ask");
  assert.equal(decisionFor(rules, "read", "/repo/.env"), "ask");
  assert.equal(decisionFor(rules, "read", "/repo/.env.local"), "ask");
});

test("auto keeps supervised approval for edits, shell and sensitive reads", () => {
  const rules = buildOpenCodePermissionRules("auto");
  assert.equal(decisionFor(rules, "a_tool_no_rule_names"), "ask");
  assert.equal(decisionFor(rules, "edit"), "ask");
  assert.equal(decisionFor(rules, "bash"), "ask");
  assert.equal(decisionFor(rules, "read", "/repo/.env"), "ask");
  assert.equal(decisionFor(rules, "read", "/repo/.env.local"), "ask");
});

test("the read-only and always-allowed tools are exactly the documented set", () => {
  const rules = buildOpenCodePermissionRules("approval-required");
  for (const permission of ["glob", "grep", "lsp", "skill", "todowrite", "question"]) {
    assert.equal(decisionFor(rules, permission), "allow", `${permission} must be allowed`);
  }
  for (const permission of [
    "bash",
    "webfetch",
    "websearch",
    "codesearch",
    "external_directory",
    "doom_loop"
  ]) {
    assert.equal(decisionFor(rules, permission), "ask", `${permission} must ask`);
  }
});

// ---------------------------------------------------------------------------
// what the adapter synthesises
// ---------------------------------------------------------------------------

test("a real command list keeps `/compact` first and drops skill-sourced rows", () => {
  const commands = buildSnapshot({
    version: "1.18.32",
    checkedAt: "2026-09-21T00:00:00.000Z",
    inventory: {
      providers: { all: [], connected: [], default: {} }, agents: [], skills: [],
      commands: [
        { name: "fixture", description: "a fixture command", hints: ["arg"] },
        { name: "a-skill", source: "skill" },
        { name: "compact", description: "the provider's own" }
      ]
    }
  }).slashCommands;
  assert.deepEqual(
    commands.map((command) => command.name),
    ["compact", "fixture"],
    "skill rows reappear as skills; a provider `compact` never shadows the host one"
  );
  assert.equal(commands[1]?.input?.hint, "arg");
});

test("a not-installed snapshot advertises no `/effort` either", () => {
  // It carries `models: []`, so no reasoning descriptor exists at all.
  const snapshot = unusableSnapshot({
    installed: false,
    version: null,
    checkedAt: "2026-09-21T00:00:00.000Z"
  });
  assert.deepEqual(
    snapshot.slashCommands.map((command) => command.name),
    ["compact"]
  );
  assert.deepEqual(snapshot.models, []);
});
