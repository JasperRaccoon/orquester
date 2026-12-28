/** The ports table in a DOM: copying an address reports what the clipboard really did. */

import assert from "node:assert/strict";
import { after, afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";
import type { SystemPortsResponse } from "@orquester/api";

// Loaded once the DOM globals exist: React DOM reads them when it loads.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let PortsTable: typeof import("./PortsTable").PortsTable;

let dom: JSDOM;
let root: Root;
const globals = ["window", "document", "HTMLElement", "Element", "Node", "navigator", "MouseEvent", "Event"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

before(async () => {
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
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ PortsTable } = await import("./PortsTable"));
});

afterEach(async () => act(async () => root.unmount()));

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

const snapshot = {
  supported: true,
  ports: [{ address: "127.0.0.1", port: 5173, pid: 42, processName: "node", sessionId: null }]
} as unknown as SystemPortsResponse;

it("says Copied only when the copy went through", async () => {
  // No clipboard API (plain http): the legacy path decides.
  let copies = false;
  Object.defineProperty(document, "execCommand", { value: () => copies, configurable: true });
  const mount = document.createElement("div");
  document.body.replaceChildren(mount);
  root = createRoot(mount);
  await act(async () => root.render(createElement(PortsTable, { snapshot })));
  const copy = () => act(async () => document.querySelector<HTMLButtonElement>('button[aria-label="Copy 127.0.0.1:5173"]')!.click());
  const announced = () => document.querySelector("[aria-live]")!.textContent;

  await copy();
  assert.equal(announced(), "");
  copies = true;
  await copy();
  assert.equal(announced(), "Copied 127.0.0.1:5173");
});
