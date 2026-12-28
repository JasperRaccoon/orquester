/** An open History card in a DOM: what "Save as prompt" hands to the editor, and how a rewind's answer shows. */

import assert from "node:assert/strict";
import { after, afterEach, before, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import { buildThreadMessage } from "@orquester/api/agent-chat";

import type { RewindOutcome } from "../../../lib/prompt-history/rewind.logic";
import { subscribeSavedPromptEditor, type SavedPromptEditorRequest } from "../saved-prompts/editor-bridge";
import type { PromptCardProps } from "./PromptCard";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let PromptCard: typeof import("./PromptCard").PromptCard;
let PromptIndexCache: typeof import("../../../lib/prompt-history/index-cache").PromptIndexCache;

let dom: JSDOM;
const globals = [
  "window", "document", "HTMLElement", "Element", "Node", "navigator", "localStorage",
  "getComputedStyle", "requestAnimationFrame", "cancelAnimationFrame"
] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/", pretendToBeVisual: true });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, {
      value: (dom.window as unknown as Record<string, unknown>)[name],
      configurable: true,
      writable: true
    });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ PromptCard } = await import("./PromptCard"));
  ({ PromptIndexCache } = await import("../../../lib/prompt-history/index-cache"));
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

afterEach(() => {
  act(() => root?.unmount());
  root = null;
  document.body.replaceChildren();
});

function open(text: string, extra: Partial<PromptCardProps> = {}): void {
  const host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
  const unused = async (): Promise<never> => {
    throw new Error("not asked for");
  };
  const props: PromptCardProps = {
    prompt: {
      messageId: "m1",
      text,
      truncated: false,
      turnId: "t1",
      turnOrdinal: 1,
      createdAt: "2026-10-23T00:00:00.000Z",
      source: "loaded",
      indexRewindable: null
    },
    variant: "docked",
    expanded: true,
    onToggle: () => {},
    sessionId: "s1",
    projectPath: "/work/app",
    cache: new PromptIndexCache({ page: unused, text: unused }),
    checkpoint: null,
    rewindTarget: null,
    rewindBusyReason: null,
    startedTurnCount: 1,
    onOpenDiff: () => {},
    jumpTo: unused,
    rewind: unused,
    onRewound: () => {},
    ...extra
  };
  act(() => root!.render(createElement(PromptCard, props)));
}

function button(label: string): HTMLButtonElement {
  const found = [...document.querySelectorAll("button")].find((candidate) => candidate.textContent?.startsWith(label));
  assert.ok(found, `the ${label} button`);
  return found;
}

describe("an open prompt card", () => {
  it("saves another chat's message as a prompt without Orquester's header, its braces escaped", () => {
    const requests: SavedPromptEditorRequest[] = [];
    const unsubscribe = subscribeSavedPromptEditor((request) => requests.push(request));
    try {
      open(buildThreadMessage({ origin: "sent", fromTitle: "Main", fromSessionId: "abc", text: "Audit {date}." }));
      act(() => button("Save as prompt").click());
    } finally {
      unsubscribe();
    }
    assert.deepEqual(requests, [{ mode: "create", projectPath: "/work/app", initial: { body: "Audit {{date}}." } }]);
  });

  it("shows why a rewind was refused, and reports one that landed", async () => {
    const outcomes: RewindOutcome[] = [{ ok: false, reason: "A turn is running." }, { ok: true }];
    const heard: string[] = [];
    open("Audit the auth module.", {
      rewindTarget: 0,
      rewind: async (prompt) => {
        heard.push(`rewind ${prompt.messageId}`);
        return outcomes.shift()!;
      },
      onRewound: (messageId) => heard.push(`rewound ${messageId}`),
      onLeave: () => heard.push("left")
    });
    const rewind = async (): Promise<void> => {
      act(() => button("Rewind to here").click());
      await act(async () => button("Rewind").click());
    };
    await rewind();
    assert.equal(document.querySelector('[role="alert"]')?.textContent, "A turn is running.");
    assert.equal(document.activeElement, button("Rewind to here"), "the keyboard returns to the action");
    await rewind();
    assert.equal(document.querySelector('[role="alert"]'), null);
    assert.deepEqual(heard, ["rewind m1", "rewind m1", "rewound m1", "left"]);
  });
});
