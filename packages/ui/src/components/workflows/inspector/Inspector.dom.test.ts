/**
 * The inspector over a real editor: what a block's name field, a gate's
 * reviewer prompt and a single-line template field do to the workflow, and what
 * "Test block" runs.
 */

import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import type { GateBlockConfig, HttpBlockConfig, SavedPrompt, Workflow, WorkflowNode } from "@orquester/api";

import { OrquesterProvider } from "../../../context/orquester-context";
import type { ApiClient } from "../../../lib/api-client";
import { resetSavedPrompts, savedPromptsStore } from "../../../lib/saved-prompts/store";
import { WorkflowEditor, type WorkflowEditorApi } from "../../../lib/workflows/editor-store";
import { node, T0, workflow } from "../../../lib/workflows/testing";

let act: typeof import("react").act;
let createRoot: typeof import("react-dom/client").createRoot;
let Inspector: typeof import("./Inspector").Inspector;

let dom: JSDOM;
const globals = [
  "window", "document", "HTMLElement", "Element", "Node", "navigator", "Event", "MouseEvent", "KeyboardEvent", "localStorage",
  "MutationObserver", "getComputedStyle", "requestAnimationFrame", "cancelAnimationFrame", "DocumentFragment", "Range", "Window", "ResizeObserver"
] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

let root: Root;
let editor: WorkflowEditor;
let unsubscribe: () => void;

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/", pretendToBeVisual: true });
  // jsdom has no layout: CodeMirror measures its cursor with these.
  Object.assign(dom.window.Range.prototype, { getClientRects: () => [], getBoundingClientRect: () => new dom.window.DOMRect() });
  Object.assign(dom.window, { ResizeObserver: class { observe() {} unobserve() {} disconnect() {} } });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    const value = (dom.window as unknown as Record<string, unknown>)[name];
    Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ act } = await import("react"));
  ({ createRoot } = await import("react-dom/client"));
  ({ Inspector } = await import("./Inspector"));
});

after(() => {
  dom.window.close();
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

beforeEach(() => {
  document.body.innerHTML = "<div id='root'></div>";
  root = createRoot(document.getElementById("root")!);
});

afterEach(async () => {
  unsubscribe();
  await act(async () => root.unmount());
  editor.dispose();
  resetSavedPrompts();
});

const draft = (): Workflow => editor.store.getState().draft!;
const block = (): WorkflowNode => draft().nodes[0]!;

/** The inspector on the only block of a workflow, drawn again after each change. */
async function show(only: WorkflowNode, daemon: Partial<WorkflowEditorApi & ApiClient> = {}): Promise<void> {
  const record = workflow([only]);
  const api = {
    getWorkflow: async () => ({ workflow: structuredClone(record), problems: [] }),
    replaceWorkflow: async () => ({ workflow: draft(), problems: [] }),
    ...daemon
  };
  editor = new WorkflowEditor(api as unknown as WorkflowEditorApi, record.id);
  await editor.load();
  const ignore = (): void => undefined;
  const render = (): void =>
    root.render(
      createElement(OrquesterProvider, {
        runtime: "web",
        api: { agentChat: { providers: async () => ({ providers: [], hostInstanceId: "h" }) }, ...daemon } as unknown as ApiClient,
        useTitlebar: false,
        children: createElement(Inspector, {
          editor,
          workflow: draft(),
          selectedIds: [only.id],
          problems: [],
          readOnly: false,
          projectPath: "/w/ws/app",
          secretNames: [],
          onOpenSecrets: ignore,
          onOpenRun: ignore,
          onClose: ignore,
          onDeleteSelection: ignore,
          onDuplicateSelection: ignore,
          onToggleDisabled: ignore,
          onSelectNode: ignore
        })
      })
    );
  unsubscribe = editor.store.subscribe(render);
  await act(async () => render());
}

const nameField = (): HTMLInputElement => document.querySelector<HTMLInputElement>('input[aria-label="Block name"]')!;

async function typeName(name: string): Promise<void> {
  await act(async () => {
    nameField().focus();
    Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!.call(nameField(), name);
    nameField().dispatchEvent(new dom.window.Event("input", { bubbles: true }));
  });
}

/** Press a key in the name field, and let the frame it may have asked for pass. */
async function press(key: string): Promise<void> {
  await act(async () => {
    nameField().dispatchEvent(new dom.window.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
  });
  await act(async () => void (await new Promise((resolve) => requestAnimationFrame(resolve))));
}

describe("the block name field", () => {
  beforeEach(() => show(node("a", "merge", {}, { name: "Build" })));

  it("Escape gives the old name back, and leaves no error of the name that was typed", async () => {
    for (const typed of ["Deploy", "not a name"]) {
      await typeName(typed);
      await press("Escape");
      assert.equal(block().name, "Build");
      assert.equal(nameField().value, "Build");
      assert.notEqual(document.activeElement, nameField());
      assert.equal(document.querySelector('[role="alert"]'), null);
    }
    assert.equal(editor.store.getState().canUndo, false);
  });

  it("renaming with Enter is one undo step", async () => {
    await typeName("Deploy");
    await press("Enter");
    assert.equal(block().name, "Deploy");
    await act(async () => editor.undo());
    assert.equal(block().name, "Build");
  });
});

it("a reviewer's saved prompt switched to written text keeps the text added to it", async () => {
  const prompt: SavedPrompt = {
    id: "p1", title: "Review", description: "", body: "Review the change.", tags: [], projectPath: null,
    pinned: false, createdAt: T0, updatedAt: T0, lastUsedAt: null, useCount: 0
  };
  savedPromptsStore.setState({ prompts: new Map([[prompt.id, prompt]]) });
  const chain = (node("agent", "agent").config as { chain: unknown }).chain;
  await show(
    node("g", "gate", { decider: { kind: "agent", prompt: { kind: "saved", promptId: "p1", append: "Check the docs too." }, chain, maxMinutes: 30 } })
  );
  const written = [...document.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find((button) => button.textContent === "Write it here")!;
  await act(async () => written.click());
  const { decider } = block().config as GateBlockConfig;
  assert.deepEqual(decider.kind === "agent" && decider.prompt, { kind: "text", text: "Review the change.\n\nCheck the docs too." });
});

it("a line pasted into a single-line template field goes in without its line break", async () => {
  await show(node("h", "http", { url: "https://" }));
  const { EditorView } = await import("@uiw/react-codemirror");
  const view = EditorView.findFromDOM(document.querySelector<HTMLElement>(".cm-editor")!)!;
  await act(async () => {
    view.dispatch({ selection: { anchor: view.state.doc.length } });
    const paste = Object.assign(new dom.window.Event("paste", { bubbles: true, cancelable: true }), {
      clipboardData: { getData: (type: string) => (type === "text/plain" ? "api.test/items\r\n" : "") }
    });
    view.contentDOM.dispatchEvent(paste);
  });
  assert.equal((block().config as HttpBlockConfig).url, "https://api.test/items");
});

it("a block is not tested as the daemon's older version when the draft could not be saved", async () => {
  let tests = 0;
  await show(node("h", "http", { url: "https://" }), {
    replaceWorkflow: async () => {
      throw new Error("Network down");
    },
    testWorkflowNode: async () => {
      tests += 1;
      return { runId: null };
    }
  });
  await typeName("Deploy");
  await press("Enter");
  const button = (label: string): HTMLButtonElement =>
    [...document.querySelectorAll<HTMLButtonElement>("button")].find((candidate) => candidate.textContent === label)!;
  await act(async () => button("Data").click());
  await act(async () => button("Test block").click());
  assert.equal(tests, 0);
  assert.match(document.body.textContent ?? "", /Your changes aren't saved: Network down/);
});
