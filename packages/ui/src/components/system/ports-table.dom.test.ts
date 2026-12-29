/** The ports table in a DOM: copying an address reports what the clipboard really did. */

import assert from "node:assert/strict";
import { afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import type { SystemPortsResponse } from "@orquester/api";
import { installDom } from "../../testing/dom";

// Loaded once the DOM globals exist: React DOM reads them when it loads.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let PortsTable: typeof import("./PortsTable").PortsTable;

let root: Root;

installDom();

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ PortsTable } = await import("./PortsTable"));
});

afterEach(async () => act(async () => root.unmount()));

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
