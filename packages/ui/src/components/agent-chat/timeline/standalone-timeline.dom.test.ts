/**
 * The timeline with no app around it: a thread
 * folded from its events and projected the way the app projects it (fold →
 * entries → rows) renders in `ChatTimeline` with no provider of any kind — no
 * `OrquesterProvider`, no chat host, no thread store — and shows its messages.
 * Given the app's callbacks, its rows offer what they open and read.
 */

import assert from "node:assert/strict";
import { after, afterEach, before, it, mock } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import { foldThread, type DomainEvent } from "@orquester/api/agent-chat";

import { activity, ev, message, resetBuilders } from "../../../lib/agent-chat/test-helpers";

let act: typeof import("react").act;
let createRoot: typeof import("react-dom/client").createRoot;
let ChatTimeline: typeof import("./ChatTimeline").ChatTimeline;
let deriveTimelineEntriesFromItems: typeof import("../../../lib/agent-chat/entries.logic").deriveTimelineEntriesFromItems;
let deriveTimelineRowsWithState: typeof import("../../../lib/agent-chat/rows.logic").deriveTimelineRowsWithState;

let dom: JSDOM;
const globals = [
  "window", "document", "HTMLElement", "Element", "Node", "Text", "navigator", "KeyboardEvent",
  "MouseEvent", "FocusEvent", "Event", "getComputedStyle", "requestAnimationFrame", "cancelAnimationFrame",
  "ResizeObserver", "IntersectionObserver", "MutationObserver", "CSS"
] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

class InertObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/", pretendToBeVisual: true });
  // What jsdom lacks and a browser has: layout observers, media queries, scrolling.
  const window = dom.window as unknown as Record<string, unknown>;
  window.matchMedia = (query: string) => ({
    matches: false,
    media: query,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {}
  });
  window.ResizeObserver = InertObserver;
  window.IntersectionObserver = InertObserver;
  window.CSS = { escape: (value: string) => value.replace(/["\\]/g, "\\$&") };
  (dom.window.HTMLElement.prototype as unknown as { scrollTo: () => void }).scrollTo = () => {};
  (dom.window.HTMLElement.prototype as unknown as { scrollIntoView: () => void }).scrollIntoView = () => {};
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    const value = window[name];
    Object.defineProperty(globalThis, name, {
      value:
        typeof value === "function" && (name === "getComputedStyle" || name.endsWith("AnimationFrame"))
          ? (value as (...args: unknown[]) => unknown).bind(dom.window)
          : value,
      configurable: true,
      writable: true
    });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ act } = await import("react"));
  ({ createRoot } = await import("react-dom/client"));
  ({ ChatTimeline } = await import("./ChatTimeline"));
  ({ deriveTimelineEntriesFromItems } = await import("../../../lib/agent-chat/entries.logic"));
  ({ deriveTimelineRowsWithState } = await import("../../../lib/agent-chat/rows.logic"));
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

let root: Root | null = null;
afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  document.body.replaceChildren();
});

/** A settled one-turn thread, as its host's log holds it. */
function threadLog(): DomainEvent[] {
  resetBuilders();
  return [
    ev("thread.created", {
      projectPath: "/w/p",
      cwd: "/w/p",
      title: "Fix the build",
      adapter: "claude",
      refId: "claude",
      accountId: "acc-1",
      home: "account",
      modelSelection: { model: "sonnet" },
      runtimeMode: "approval-required"
    }),
    ev("thread.message-sent", { messageId: "u1", role: "user", text: "Why does the build fail?", streaming: false, turnId: null }),
    ev("thread.session-set", { session: { status: "running", activeTurnId: "t1" } }),
    ev("thread.message-sent", {
      messageId: "a1",
      role: "assistant",
      text: "The **lockfile** is stale; see [Lockfiles](orquester-knowledge:entry/ke_aaaaaaaaaaaa).",
      streaming: false,
      turnId: "t1"
    }),
    ev("thread.session-set", { session: { status: "ready", activeTurnId: null } })
  ] as DomainEvent[];
}

it("renders a folded thread's messages with no app, host or store around it", async () => {
  const fold = foldThread(threadLog());
  const { entries } = deriveTimelineEntriesFromItems(fold.items);
  const { rows } = deriveTimelineRowsWithState({
    timelineEntries: entries,
    turns: fold.turns,
    isWorking: false,
    activeTurnStartedAt: null,
    supportsConversationRollback: false
  });
  const noop = (): void => {};
  const mount = document.createElement("div");
  document.body.appendChild(mount);
  root = createRoot(mount);
  await act(async () => {
    root!.render(
      createElement(ChatTimeline, {
        sessionId: "s1",
        rows,
        follow: true,
        onFollowChange: noop,
        disclosures: { expandedTurnIds: [], expandedGroupIds: [], expandedAgentIds: [], expandedReasoningIds: [], toolOutputOffsets: {} },
        onDisclosureChange: noop,
        bottomInset: 0,
        canRevert: false,
        onRevert: noop,
        onOpenTurnDiff: noop,
        onOpenFile: noop,
        onLoadFullOutput: noop,
        onOpenAgent: noop,
        onSendQueuedNow: noop,
        onReturnQueuedToComposer: noop,
        errorBanner: null,
        onDismissErrorBanner: noop,
        threadReady: true
      })
    );
  });

  const text = mount.textContent ?? "";
  assert.match(text, /Why does the build fail\?/);
  assert.match(text, /The lockfile is stale; see Lockfiles\./);
  assert.equal(mount.querySelector("strong")?.textContent, "lockfile", "the reply renders as markdown");
  // No host to open knowledge entries: the citation is its link's plain text.
  assert.equal(mount.querySelector("[data-knowledge-citation]"), null);
  assert.ok(mount.querySelector('[data-knowledge-citation-text="ke_aaaaaaaaaaaa"]'));
});

it("with the app's callbacks, opens files and the turn diff and reads full output", async () => {
  resetBuilders();
  const at = (second: number): string => `2026-11-13T10:00:0${second}.000Z`;
  const items = [
    message("user", "Fix the port", { id: "u1", turnId: "t1", createdAt: at(0) }),
    activity(
      "tool.completed",
      { itemType: "command_execution", toolUseId: "call-ls", command: "ls -la /etc", status: "completed", truncated: true, data: { output: "a" } },
      { id: "cmd-1", turnId: "t1", createdAt: at(1), status: "completed" }
    ),
    message("assistant", "Edited [the server](src/server.ts).", { id: "a1", turnId: "t1", createdAt: at(2) })
  ];
  const { entries } = deriveTimelineEntriesFromItems(items);
  const { rows } = deriveTimelineRowsWithState({
    timelineEntries: entries,
    turns: [
      { turnId: "t1", state: "completed", turnCount: 1, requestedAt: at(0), startedAt: at(0), completedAt: at(5), assistantMessageId: "a1", userMessageId: "u1" }
    ],
    checkpoints: [
      {
        turnId: "t1",
        checkpointTurnCount: 1,
        checkpointRef: "refs/orquester/checkpoints/x/turn/1",
        status: "ready",
        files: [{ path: "src/server.ts", additions: 3, deletions: 1 }],
        assistantMessageId: "a1",
        completedAt: at(5)
      }
    ],
    expandedTurnIds: new Set(["t1"]),
    isWorking: false,
    activeTurnStartedAt: null,
    supportsConversationRollback: false
  });
  const calls: string[] = [];
  const noop = (): void => {};
  const mount = document.createElement("div");
  document.body.appendChild(mount);
  root = createRoot(mount);
  await act(async () => {
    root!.render(
      createElement(ChatTimeline, {
        sessionId: "s1",
        rows,
        follow: true,
        onFollowChange: noop,
        disclosures: { expandedTurnIds: ["t1"], expandedGroupIds: ["cmd-1"], expandedAgentIds: [], expandedReasoningIds: [], toolOutputOffsets: {} },
        onDisclosureChange: noop,
        bottomInset: 0,
        canRevert: false,
        onRevert: noop,
        onOpenTurnDiff: (turnCount) => void calls.push(`diff:${turnCount}`),
        onOpenFile: (path) => void calls.push(`file:${path}`),
        onLoadFullOutput: (itemId) => void calls.push(`output:${itemId}`),
        onOpenAgent: noop,
        onSendQueuedNow: noop,
        onReturnQueuedToComposer: noop,
        errorBanner: null,
        onDismissErrorBanner: noop,
        threadReady: true
      })
    );
  });

  const buttons = (): HTMLButtonElement[] => Array.from(mount.querySelectorAll("button"));
  const press = async (find: (button: HTMLButtonElement) => boolean, what: string): Promise<void> => {
    const button = buttons().find(find);
    assert.ok(button, what);
    await act(async () => button.click());
  };
  await press((button) => button.getAttribute("aria-label") === "Open the full diff for this turn", "the turn diff");
  await press((button) => button.textContent === "the server", "the workspace link");
  // The changed-files card opens as its summary line alone; pressing it lists
  // the files with their folders collapsed.
  assert.equal(buttons().some((button) => button.textContent?.includes("src") === true), false);
  await press((button) => button.textContent?.includes("1 changed file") === true, "the changed-files summary");
  assert.equal(buttons().some((button) => button.textContent?.includes("server.ts") === true), false);
  await press((button) => button.textContent?.startsWith("src") === true, "the src folder");
  await press((button) => button.textContent?.includes("server.ts") === true, "the changed file");
  await press((button) => button.textContent === "Load full output", "the full output");
  assert.deepEqual(calls, ["diff:1", "file:src/server.ts", "file:src/server.ts", "output:cmd-1"]);
});

/**
 * A live turn followed at its end, whose folded work the user opens or closes
 * while text streams in under it. jsdom has no layout, so the geometry is
 * scripted: `grow` is what the pressed row gained, `streamed` what arrived below.
 */
async function toggleWhileStreaming(change: { open: boolean; grow: number; streamed: number }): Promise<{ follows: boolean[]; scrolledToEnd: number }> {
  resetBuilders();
  const items = [
    message("user", "List it", { id: "u1", turnId: "t1", createdAt: "2026-11-13T10:00:00.000Z" }),
    activity(
      "tool.completed",
      { itemType: "command_execution", toolUseId: "call-ls", command: "ls -la /etc", status: "completed", data: { output: "a" } },
      { id: "cmd-1", turnId: "t1", createdAt: "2026-11-13T10:00:01.000Z", status: "completed" }
    ),
    message("assistant", "So far", { id: "a1", turnId: "t1", createdAt: "2026-11-13T10:00:02.000Z", streaming: true })
  ];
  const rowsWith = (expandedTurnIds: string[]) =>
    deriveTimelineRowsWithState({
      timelineEntries: deriveTimelineEntriesFromItems(items).entries,
      turns: [
        { turnId: "t1", state: "running", turnCount: 1, requestedAt: "2026-11-13T10:00:00.000Z", startedAt: "2026-11-13T10:00:00.000Z", completedAt: null, assistantMessageId: "a1", userMessageId: "u1" }
      ],
      expandedTurnIds: new Set(expandedTurnIds),
      isWorking: true,
      activeTurnStartedAt: "2026-11-13T10:00:00.000Z",
      supportsConversationRollback: false
    }).rows;
  const follows: boolean[] = [];
  const noop = (): void => {};
  const mount = document.createElement("div");
  document.body.appendChild(mount);
  root = createRoot(mount);
  const render = (expandedTurnIds: string[]): void =>
    root!.render(
      createElement(ChatTimeline, {
        sessionId: "s1",
        rows: rowsWith(expandedTurnIds),
        follow: true,
        onFollowChange: (follow) => void follows.push(follow),
        disclosures: { expandedTurnIds, expandedGroupIds: [], expandedAgentIds: [], expandedReasoningIds: [], toolOutputOffsets: {} },
        onDisclosureChange: (patch) => render(patch.expandedTurnIds ?? []),
        bottomInset: 0,
        canRevert: false,
        onRevert: noop,
        onOpenTurnDiff: noop,
        onOpenFile: noop,
        onLoadFullOutput: noop,
        onOpenAgent: noop,
        onSendQueuedNow: noop,
        onReturnQueuedToComposer: noop,
        errorBanner: null,
        onDismissErrorBanner: noop,
        threadReady: true
      })
    );
  await act(async () => render([]));

  const list = mount.querySelector<HTMLElement>("[data-agent-chat-timeline]")!;
  const toggle = Array.from(mount.querySelectorAll("button")).find((button) => button.getAttribute("aria-expanded") === "false");
  const under = toggle?.closest("[data-timeline-row-id]")?.nextElementSibling as HTMLElement | null | undefined;
  assert.ok(toggle && under, "the fold's toggle, and the streaming reply under it");
  const geometry = { height: 1000, underTop: 700 };
  Object.defineProperty(list, "clientHeight", { value: 400 });
  Object.defineProperty(list, "scrollHeight", { get: () => geometry.height });
  Object.defineProperty(under, "offsetTop", { get: () => geometry.underTop });
  list.scrollTop = 600;

  mock.timers.enable({ apis: ["setTimeout"] });
  let scrolledToEnd = 0;
  try {
    if (!change.open) {
      await act(async () => toggle.click());
      await act(async () => mock.timers.runAll());
      assert.equal(toggle.getAttribute("aria-expanded"), "true");
    }
    list.scrollTo = (() => void (scrolledToEnd += 1)) as typeof list.scrollTo;
    await act(async () => toggle.click());
    geometry.underTop += change.grow;
    geometry.height += change.grow + change.streamed;
    await act(async () => mock.timers.runAll());
  } finally {
    mock.timers.reset();
  }
  return { follows, scrolledToEnd };
}

it("closing a row while a reply streams keeps the end followed", async () => {
  const { follows, scrolledToEnd } = await toggleWhileStreaming({ open: false, grow: -20, streamed: 200 });
  assert.equal(follows.includes(false), false);
  assert.ok(scrolledToEnd > 0, "and goes back to it");
});

it("opening a row stops following only for the row's own height, not for text streamed meanwhile", async () => {
  const small = await toggleWhileStreaming({ open: true, grow: 20, streamed: 200 });
  assert.equal(small.follows.includes(false), false);
  assert.ok(small.scrolledToEnd > 0);
  await act(async () => root?.unmount());
  const tall = await toggleWhileStreaming({ open: true, grow: 300, streamed: 0 });
  assert.equal(tall.follows.at(-1), false, "a tall row leaves the user reading it");
});

/** One command's open row and what it printed, in a timeline whose disclosures the test holds. */
async function mountCommand(
  detail: string,
  options: { backgroundShell?: boolean; toolOutputOffsets?: Record<string, number>; onOffsets?: (offsets: Record<string, number>) => void } = {}
): Promise<HTMLElement> {
  const createdAt = "2026-11-13T10:00:01.000Z";
  const noop = (): void => {};
  const mount = document.createElement("div");
  document.body.appendChild(mount);
  root = createRoot(mount);
  await act(async () => {
    root!.render(
      createElement(ChatTimeline, {
        sessionId: "s1",
        rows: [
          {
            kind: "work",
            isExpandedToolGroup: false,
            id: "row-1",
            createdAt,
            groupedEntries: [
              { id: "cmd-1", createdAt, turnId: null, label: "Command", tone: "tool", command: "git show", itemType: "command_execution", detail }
            ]
          }
        ],
        follow: true,
        onFollowChange: noop,
        disclosures: {
          expandedTurnIds: [],
          expandedGroupIds: ["cmd-1"],
          expandedAgentIds: [],
          expandedReasoningIds: [],
          toolOutputOffsets: options.toolOutputOffsets ?? {}
        },
        onDisclosureChange: (patch) => options.onOffsets?.(patch.toolOutputOffsets ?? {}),
        bottomInset: 0,
        canRevert: false,
        onRevert: noop,
        onOpenTurnDiff: noop,
        onOpenFile: noop,
        onLoadFullOutput: noop,
        onOpenAgent: noop,
        onSendQueuedNow: noop,
        onReturnQueuedToComposer: noop,
        errorBanner: null,
        onDismissErrorBanner: noop,
        threadReady: true,
        backgroundShell: options.backgroundShell ?? false
      })
    );
  });
  return mount;
}

const PATCH = "diff --git a/src/a.ts b/src/a.ts\n--- a/src/a.ts\n+++ b/src/a.ts\n@@ -1 +1 @@\n-old\n+new\n";

it("a command's output shows the text around a diff as well as the diff", async () => {
  const shown = await mountCommand(`commit 1234abc\n\n    Rename it\n\n${PATCH}`);
  assert.match(shown.textContent ?? "", /commit 1234abc\s+Rename it/);
  assert.ok(shown.querySelector('[title="src/a.ts"]'), "the diff keeps its own view");
  assert.ok(shown.querySelector('[aria-label="Copy output"]'));
  await act(async () => root?.unmount());

  const followed = await mountCommand(`${PATCH}commit 5678def\n`);
  assert.match(followed.textContent ?? "", /\+new\s+commit 5678def/);
});

it("a command's output keeps the leading spaces of its first line", async () => {
  const shown = await mountCommand("\n M src/a.ts\nM  src/b.ts\n");
  const panes = Array.from(shown.querySelectorAll("pre")).map((pane) => pane.textContent);
  assert.ok(panes.includes(" M src/a.ts\nM  src/b.ts"), JSON.stringify(panes));
});

it("a background shell's output left at its end reopens at its end; one left above it reopens there", async () => {
  let height = 1000;
  const pane = dom.window.HTMLPreElement.prototype;
  Object.defineProperty(pane, "clientHeight", { value: 200, configurable: true });
  Object.defineProperty(pane, "scrollHeight", { get: () => height, configurable: true });
  const leaveAt = async (scrollTop: number): Promise<number> => {
    height = 1000;
    let toolOutputOffsets: Record<string, number> = {};
    const open = async (): Promise<HTMLElement> =>
      (
        await mountCommand("listening", {
          backgroundShell: true,
          toolOutputOffsets,
          onOffsets: (next) => void (toolOutputOffsets = next)
        })
      ).querySelector<HTMLElement>("[data-shell-output]")!;
    const output = await open();
    await act(async () => {
      output.scrollTop = scrollTop;
      output.dispatchEvent(new dom.window.Event("scroll"));
    });
    await act(async () => root?.unmount());
    height = 1500;
    const reopened = (await open()).scrollTop;
    await act(async () => root?.unmount());
    return reopened;
  };
  try {
    assert.equal(await leaveAt(800), 1500);
    assert.equal(await leaveAt(300), 300);
  } finally {
    delete (pane as { clientHeight?: number }).clientHeight;
    delete (pane as { scrollHeight?: number }).scrollHeight;
  }
});

it("dragging the scrollbar while a reply streams stops following, and a bar released at the end follows on", async () => {
  resetBuilders();
  const follows: boolean[] = [];
  const noop = (): void => {};
  const mount = document.createElement("div");
  document.body.appendChild(mount);
  root = createRoot(mount);
  let follow = true;
  const stream = async (text: string): Promise<void> => {
    const items = [message("assistant", text, { id: "a1", turnId: "t1", createdAt: "2026-11-13T10:00:00.000Z", streaming: true })];
    const { rows } = deriveTimelineRowsWithState({
      timelineEntries: deriveTimelineEntriesFromItems(items).entries,
      isWorking: true,
      activeTurnStartedAt: "2026-11-13T10:00:00.000Z",
      supportsConversationRollback: false
    });
    await act(async () =>
      root!.render(
        createElement(ChatTimeline, {
          sessionId: "s1",
          rows,
          follow,
          onFollowChange: (next) => {
            follow = next;
            follows.push(next);
          },
          disclosures: { expandedTurnIds: [], expandedGroupIds: [], expandedAgentIds: [], expandedReasoningIds: [], toolOutputOffsets: {} },
          onDisclosureChange: noop,
          bottomInset: 0,
          canRevert: false,
          onRevert: noop,
          onOpenTurnDiff: noop,
          onOpenFile: noop,
          onLoadFullOutput: noop,
          onOpenAgent: noop,
          onSendQueuedNow: noop,
          onReturnQueuedToComposer: noop,
          errorBanner: null,
          onDismissErrorBanner: noop,
          threadReady: true
        })
      )
    );
  };
  await stream("So");
  const list = mount.querySelector<HTMLElement>("[data-agent-chat-timeline]")!;
  let height = 1000;
  Object.defineProperty(list, "clientHeight", { value: 400 });
  Object.defineProperty(list, "scrollHeight", { get: () => height });
  list.scrollTop = 600;
  let scrolledToEnd = 0;
  list.scrollTo = (() => void (scrolledToEnd += 1)) as typeof list.scrollTo;
  const scrollAt = (top: number): Promise<void> =>
    act(async () => {
      list.scrollTop = top;
      list.dispatchEvent(new Event("scroll"));
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
  // On the bar the scroller itself is the target, never a child of it.
  const pointer = (type: string): Promise<void> =>
    act(async () => void list.dispatchEvent(new MouseEvent(type, { bubbles: true, buttons: type === "pointerup" ? 0 : 1 })));

  await pointer("pointerdown");
  height += 24;
  await stream("So far");
  assert.equal(scrolledToEnd, 0, "a held bar is not pulled back to the end");
  await pointer("pointerup");
  assert.ok(scrolledToEnd > 0, "released without a drag, the end is followed again");

  await pointer("pointerdown");
  await stream("So far so");
  await scrollAt(200);
  assert.deepEqual(follows, [false]);
  scrolledToEnd = 0;
  await stream("So far so good");
  await pointer("pointerup");
  assert.equal(scrolledToEnd, 0);

  await scrollAt(height - 400);
  assert.deepEqual(follows, [false, true], "a scroll that reaches the end after the release is not ignored");
});
