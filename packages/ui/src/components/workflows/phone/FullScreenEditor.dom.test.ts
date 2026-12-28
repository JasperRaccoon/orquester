/** The full-screen editor, mounted: which Escape closes it. */

import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

let act: typeof import("react").act;
let createRoot: typeof import("react-dom/client").createRoot;
let FullScreenEditor: typeof import("./FullScreenEditor").FullScreenEditor;

let dom: JSDOM;
const globals = ["window", "document", "HTMLElement", "Element", "Node", "navigator", "KeyboardEvent", "MouseEvent", "Event", "requestAnimationFrame", "cancelAnimationFrame", "getComputedStyle"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();
let root: Root;

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/", pretendToBeVisual: true });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    const value = (dom.window as unknown as Record<string, unknown>)[name];
    Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ act } = await import("react"));
  ({ createRoot } = await import("react-dom/client"));
  ({ FullScreenEditor } = await import("./FullScreenEditor"));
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
  const mount = document.createElement("div");
  document.body.replaceChildren(mount);
  root = createRoot(mount);
});

afterEach(() => {
  act(() => root.unmount());
});

describe("Escape in the full-screen editor", () => {
  let closed: number;
  const field = (): HTMLTextAreaElement => document.querySelector("textarea")!;
  const escape = (): void => {
    act(() => void field().dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true })));
  };

  beforeEach(() => {
    closed = 0;
    // Like the template editor, the field keeps its keys to itself.
    const editor = createElement("textarea", { onKeyDown: (event: React.KeyboardEvent) => event.stopPropagation() });
    act(() => root.render(createElement(FullScreenEditor, { open: true, onClose: () => (closed += 1), title: "Prompt", children: () => editor })));
  });

  it("closes it while the editor has the focus", () => {
    escape();
    assert.equal(closed, 1);
  });

  it("is the editor's own when the editor takes it", () => {
    field().addEventListener("keydown", (event) => event.preventDefault());
    escape();
    assert.equal(closed, 0);
  });
});
