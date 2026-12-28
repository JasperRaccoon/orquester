/**
 * Orquester approval cards, rendered, not mounted: every
 * section kind, `file` flags, "View all", no autofocus, sanitised plain text, the grant menu only
 * when offered, expiry, the toolset card, the phone's sheet, and the dock's order.
 */

import assert from "node:assert/strict";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

import { parseToolApprovalSummary, type ParsedToolApprovalSummary } from "@orquester/api/agent-chat";

import { ChatBannerDock } from "./ChatBannerDock";
import { ToolApprovalCard } from "./ToolApprovalCard";

const NOW = Date.parse("2026-10-15T10:00:00.000Z");
const now = (): number => NOW;

function card(overrides: Record<string, unknown> = {}): ParsedToolApprovalSummary {
  const parsed = parseToolApprovalSummary({
    approvalId: "ap-1",
    threadId: "s1",
    tool: "edit_agent_profile",
    kind: "admin",
    family: "agent-profile",
    title: "Claude wants to add the skill `release-notes` to Claude Code",
    scope: { label: "Global — every Claude Code chat" },
    reason: "To draft release notes the way the team writes them.",
    sections: [
      { kind: "code", title: "SKILL.md", language: "markdown", text: "---\nname: release-notes\n---\nWrite notes.", sha256: "abc123" },
      { kind: "fields", title: "MCP server", rows: [
        { label: "command", value: "npx server" },
        { label: "API_TOKEN", value: "set", state: "set" },
        { label: "SECRET", value: "(asked)", state: "asked" },
        { label: "PLAIN", value: "sk-live-1234", state: "flagged" }
      ] },
      { kind: "diff", title: "CLAUDE.md", unifiedDiff: "@@ -1 +1 @@\n-old\n+new" },
      { kind: "changes", title: "Plugin provides", items: [{ label: "skill a", change: "added" }, { label: "hook b", change: "removed", detail: "run.sh" }] },
      { kind: "file", path: "bin/tool", size: 2048, sha256: "deadbeef", flag: "executable" },
      { kind: "file", path: "logo.png", size: 10, sha256: "cafe", flag: "binary" },
      { kind: "text", title: "Note", text: "plain words" },
      { kind: "warning", level: "danger", text: "This server points at this Orquester's /mcp." }
    ],
    fullPreview: false,
    secretFields: [],
    grantOptions: [],
    requestedAt: "2026-10-15T09:59:00.000Z",
    expiresAt: "2026-10-15T10:29:00.000Z",
    ...overrides
  });
  assert.ok(parsed);
  return parsed;
}

const render = (props: Partial<Parameters<typeof ToolApprovalCard>[0]> = {}): string =>
  renderToStaticMarkup(
    createElement(ToolApprovalCard, {
      card: card(),
      pendingCount: 1,
      onAnswer: async () => undefined,
      onLoadFull: async () => null,
      now,
      ...props
    })
  );

test("renders the proposed content and flags from every preview section", () => {
  const html = render();
  for (const text of ["Write notes.", "npx server", "-old", "+new", "skill a", "hook b",
    "bin/tool", "deadbeef", "logo.png", "plain words", "This server points at this Orquester"]) {
    assert.ok(html.includes(text), `missing proposed content: ${text}`);
  }
  assert.match(html, /data-file-flag="executable"/);
  assert.match(html, />Executable</);
  assert.match(html, /data-file-flag="binary"/);
  assert.match(html, /data-field-state="flagged"/);
  assert.match(html, /looks like a secret/);
  assert.match(html, /data-warning="danger"/);
  assert.match(html, /role="alert"/);
  assert.match(html, /SKILL\.md/);
  assert.match(html, /Global — every Claude Code chat/);
  assert.match(html, /The agent&#x27;s reason/);
  // The "what will change" sentence is the client's own words, not the agent's.
  assert.match(html, /data-change-sentence="">Approving changes the agent CLI/);
  // Plain text: the backticks are text, never markup.
  assert.match(html, /`release-notes`/);
});

test("agent text is sanitised: bidi overrides stripped from titles, escaped in code", () => {
  const html = render({
    card: card({
      title: "Add ‮evil‬ skill\nsecond line",
      reason: "why​ not",
      sections: [{ kind: "code", title: "run.sh", text: "rm -rf /‮txt.exe" }]
    })
  });
  assert.doesNotMatch(html, /[‪-‮⁦-⁩​]/);
  assert.match(html, /Add evil skill second line/);
  assert.match(html, /&lt;U\+202E&gt;/);
});

test("the footer counts down to expiry; an expired card cannot be approved", () => {
  assert.match(render(), /Expires in 29 min/);
  const expired = render({ card: card({ expiresAt: "2026-10-15T09:59:59.000Z" }) });
  assert.match(expired, />Expired</);
  assert.match(expired, /<button\b[^>]*disabled=""[^>]*data-approve=""/);
});

test("an older daemon's toolset card still renders: Enable for this chat / Deny", () => {
  const html = render({
    card: card({
      tool: "request_toolset",
      kind: "toolset",
      family: "toolset",
      title: "Claude asks to enable Workflow authoring for this chat",
      scope: { label: "This chat" },
      sections: [{ kind: "changes", title: "Tools", items: [{ label: "create_workflow · admin", change: "added" }] }]
    })
  });
  assert.match(html, />Enable for this chat</);
  assert.match(html, />Deny</);
  assert.match(html, /data-approval-kind="toolset"/);
  assert.match(html, /Enabling adds these tools to this chat only/);
});

test("a newer daemon's card can only be denied here", () => {
  const html = render({ card: card({ kind: "brand-new", family: "brand-new" }) });
  assert.match(html, /newer Orquester/);
  assert.match(html, /<button\b[^>]*disabled=""[^>]*data-approve=""/);
});

test("on a phone the preview goes behind a sheet; the flags stay on the card", () => {
  const html = render({ isMobile: true });
  assert.match(html, /Review what will run \(8 parts, 3 flags\)/);
  assert.match(html, /data-file-flag="executable"/);
  // The card's copy of the flags is for the eye: screen readers get them once, in the sheet.
  assert.match(html, /<div aria-hidden="true" data-flags-duplicate="">/);
  assert.match(html, /data-warning="danger"/);
  assert.doesNotMatch(html, /data-preview-section="code"/);
});

const dockProps = {
  sessionId: "s1",
  approvals: [],
  userInputs: [],
  respondingRequestIds: [],
  backgroundLiveness: null,
  liveAgentCount: 0,
  stopping: false,
  actionableProposedPlan: false,
  onApprove: () => undefined,
  onAnswer: () => undefined,
  onDismiss: () => undefined,
  onStopBackgroundWork: () => undefined,
  onCarryTextToDraft: () => undefined
};

test("the dock shows the oldest card with its counter, after a provider approval and before a question", () => {
  const first = card();
  const second = card({ approvalId: "ap-2", requestedAt: "2026-10-15T09:59:30.000Z" });
  const dock = renderToStaticMarkup(createElement(ChatBannerDock, { ...dockProps, toolApprovals: [first, second] }));
  assert.match(dock, /data-tool-approval="ap-1"/);
  assert.match(dock, />1\/2</);
  const question = {
    requestId: "q1",
    createdAt: "2026-10-15T09:00:00.000Z",
    dismissible: false,
    questions: [{ id: "a", header: "A", question: "Which?", options: [{ label: "x", description: "" }] }]
  };
  const withQuestion = renderToStaticMarkup(createElement(ChatBannerDock, { ...dockProps, userInputs: [question], toolApprovals: [first] }));
  assert.match(withQuestion, /data-tool-approval="ap-1"/);
  const providerApproval = { requestId: "p1", requestKind: "command" as const, createdAt: "2026-10-15T09:00:00.000Z", detail: "make" };
  const behind = renderToStaticMarkup(createElement(ChatBannerDock, { ...dockProps, approvals: [providerApproval], toolApprovals: [first] }));
  assert.doesNotMatch(behind, /data-tool-approval=/);
});

test("Shift+Tab from the composer never lands on a control that grants access", () => {
  // The dock sits just before the composer, so that is the card's last enabled button.
  const lastButton = (html: string): string =>
    (html.match(/<button\b[^>]*>.*?<\/button>/gs) ?? []).filter((button) => !/^<button\b[^>]*\bdisabled=""/.test(button)).at(-1) ?? "";
  const grants = /approve|allow|remember|always|data-approve/i;
  const provider = { requestId: "p1", requestKind: "command" as const, createdAt: "2026-10-15T09:00:00.000Z", detail: "make" };
  const command = lastButton(renderToStaticMarkup(createElement(ChatBannerDock, { ...dockProps, approvals: [provider] })));
  assert.ok(command);
  assert.doesNotMatch(command, grants);
  const toolCard = render({ card: card({ grantOptions: ["chat"], rememberOption: { label: "Always allow", hint: "Kept for this chat" } }) });
  assert.match(toolCard, /data-grant-menu=/);
  assert.match(toolCard, /data-remember=/);
  const tool = lastButton(toolCard);
  assert.ok(tool);
  assert.doesNotMatch(tool, grants);
});
