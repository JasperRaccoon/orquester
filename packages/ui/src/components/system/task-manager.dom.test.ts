/** The process table in a DOM: rows hold still under the mouse, and Copy reports what the clipboard really did. */

import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";
import type { SystemProcessInfo, SystemProcessesResponse } from "@orquester/api";
import type { ApiClient } from "../../lib/api-client";

// Loaded once the DOM globals exist: React DOM reads them when it loads.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let OrquesterProvider: typeof import("../../context/orquester-context").OrquesterProvider;
let TaskManager: typeof import("./TaskManager").TaskManager;

let dom: JSDOM;
let root: Root;
const globals = ["window", "document", "HTMLElement", "Element", "Node", "navigator", "localStorage", "MouseEvent", "Event"] as const;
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
  dom.window.matchMedia = ((query: string) => ({
    matches: false,
    media: query,
    addEventListener: () => undefined,
    removeEventListener: () => undefined
  })) as unknown as typeof dom.window.matchMedia;
  dom.window.HTMLElement.prototype.scrollIntoView = () => undefined;
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ OrquesterProvider } = await import("../../context/orquester-context"));
  ({ TaskManager } = await import("./TaskManager"));
});

beforeEach(() => {
  const mount = document.createElement("div");
  document.body.replaceChildren(mount);
  root = createRoot(mount);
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

const api = { systemProcessDetails: () => new Promise(() => undefined) } as unknown as ApiClient;

const proc = (pid: number, ppid: number, cpuPercent: number): SystemProcessInfo => ({
  pid,
  ppid,
  name: `p${pid}`,
  cmdline: `p${pid} --run`,
  rssBytes: 1,
  cpuPercent
});

const show = (processes: SystemProcessInfo[], selectedPid: number | null = null) =>
  act(async () =>
    root.render(
      createElement(OrquesterProvider, {
        runtime: "web",
        api,
        useTitlebar: false,
        children: createElement(TaskManager, {
          snapshot: { supported: true, daemonPid: 1, processes } as unknown as SystemProcessesResponse,
          ports: null,
          memoryTotal: 100,
          selectedPid,
          onSelect: () => undefined,
          onChanged: () => undefined
        })
      })
    )
  );

const pids = () => [...document.querySelectorAll("tr[data-pid]")].map((row) => Number(row.getAttribute("data-pid")));
const click = (target: Element | null | undefined) => act(async () => (target as HTMLElement).click());

it("rows revealed under the mouse keep their places while their figures change", async () => {
  await show([proc(1, 0, 50), proc(2, 1, 30), proc(3, 1, 10)]);
  await click([...document.querySelectorAll("button")].find((item) => item.textContent?.trim() === "View"));
  await click([...document.querySelectorAll('[role="menuitemradio"]')].find((item) => item.textContent === "Parent and child tree"));
  const fold = () => document.querySelector('tr[data-pid="1"] button[aria-label$=" p1"]');
  await click(fold());
  assert.deepEqual(pids(), [1], "folded");

  const over = new dom.window.MouseEvent("pointerover", { bubbles: true });
  Object.defineProperty(over, "pointerType", { value: "mouse" });
  await act(async () => void document.querySelector('tr[data-pid="1"]')!.dispatchEvent(over));
  await click(fold());
  assert.deepEqual(pids(), [1, 2, 3]);

  await show([proc(1, 0, 50), proc(2, 1, 5), proc(3, 1, 90)]);
  assert.deepEqual(pids(), [1, 2, 3]);
});

it("Copy in the process details shows the check only when the copy went through", async () => {
  // No clipboard API (plain http): the legacy path decides.
  let copies = false;
  Object.defineProperty(document, "execCommand", { value: () => copies, configurable: true });
  await show([proc(1, 0, 50)], 1);
  const button = () => document.querySelector('button[aria-label="Copy command line"]')!;
  const idle = button().innerHTML;

  await click(button());
  assert.equal(button().innerHTML, idle);
  copies = true;
  await click(button());
  assert.notEqual(button().innerHTML, idle);
});
