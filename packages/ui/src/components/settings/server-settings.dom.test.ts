/**
 * Settings → Server in a DOM: what a failed save says.
 */

import assert from "node:assert/strict";
import { after, afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";
import type { DaemonConfig } from "@orquester/config";

// Loaded once the DOM globals exist: React DOM reads them when it loads.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let ServerSettings: typeof import("./ServerSettings").ServerSettings;
let OrquesterProvider: typeof import("../../context/orquester-context").OrquesterProvider;
let useAppStore: typeof import("../../store/app").useAppStore;

let dom: JSDOM;
let root: Root | null = null;
const globals = ["window", "document", "HTMLElement", "HTMLInputElement", "Element", "Node", "navigator", "MouseEvent", "Event"] as const;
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
  ({ ServerSettings } = await import("./ServerSettings"));
  ({ OrquesterProvider } = await import("../../context/orquester-context"));
  ({ useAppStore } = await import("../../store/app"));
});

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  document.body.replaceChildren();
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

const button = (label: string) => [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === label);

it("a save that never reached the server says so", async () => {
  const config = {
    workspacesDir: "/w",
    transports: { http: { enabled: false, host: "127.0.0.1", port: 47831 } }
  } as DaemonConfig;
  const api = {
    getDaemonConfig: async () => config,
    updateDaemonConfig: async () => {
      throw new Error("connect ECONNREFUSED /run/daemon.sock");
    }
  };
  useAppStore.setState({ connections: [{ id: "local", name: "Local", kind: "local" }], activeConnectionId: "local" } as never);
  root = createRoot(document.body.appendChild(document.createElement("div")));
  await act(async () =>
    root!.render(
      createElement(OrquesterProvider, { runtime: "desktop", api: api as never, useTitlebar: false, children: createElement(ServerSettings) })
    )
  );
  const dir = [...document.querySelectorAll("input")].find((input) => input.value === "/w");
  assert.ok(dir, "the workspaces directory is editable");
  await act(async () => {
    Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!.call(dir, "/w2");
    dir.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => button("Save changes")!.click());
  assert.match(document.querySelector('[role="alert"]')?.textContent ?? "", /connect ECONNREFUSED/);
  assert.ok(button("Save changes"), "the edit is kept to save again");
});
