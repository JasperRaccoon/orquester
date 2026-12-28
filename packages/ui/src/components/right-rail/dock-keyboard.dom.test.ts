/** `useFocusInside` in a DOM: focus that falls out of the dock comes back to it, focus the user takes away releases it. */

import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, it } from "node:test";
import { act, createElement, useState, type ReactElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import { useFocusInside } from "./dock-keyboard";

let dom: JSDOM;
const globals = ["window", "document", "HTMLElement", "Element", "Node", "MutationObserver", "navigator"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();
let root: Root;

before(() => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/" });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, {
      value: (dom.window as unknown as Record<string, unknown>)[name],
      configurable: true,
      writable: true
    });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

function Dock({ card }: { card: boolean }): ReactElement {
  const [node, setNode] = useState<HTMLElement | null>(null);
  const inside = useFocusInside(node);
  return createElement(
    "aside",
    { ref: setNode, tabIndex: -1, "data-inside": String(inside) },
    card ? createElement("button", { autoFocus: true }, "Card") : null
  );
}

const render = (card: boolean): Promise<void> => act(async () => root.render(createElement(Dock, { card })));
const dock = (): HTMLElement => document.querySelector("aside")!;

beforeEach(async () => {
  document.body.innerHTML = "<div></div><a href='#'>Outside</a>";
  root = createRoot(document.querySelector("div")!);
  await render(true);
});

afterEach(() => act(() => root.unmount()));

it("a control focused as the panel mounts counts, and its removal hands focus to the dock", async () => {
  assert.equal(document.activeElement, document.querySelector("aside button"));
  assert.equal(dock().dataset.inside, "true");
  await render(false);
  assert.equal(document.activeElement, dock());
  assert.equal(dock().dataset.inside, "true");
});

it("focus the user takes to another element releases the dock", async () => {
  await act(async () => document.querySelector("a")!.focus());
  assert.equal(dock().dataset.inside, "false");
  await render(false);
  assert.equal(document.activeElement, document.querySelector("a"));
});
