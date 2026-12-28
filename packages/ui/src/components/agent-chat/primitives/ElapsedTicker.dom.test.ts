/** `ElapsedTicker` writes its live value past React; what it shows once settled is React's again. */

import assert from "node:assert/strict";
import { after, before, it, mock } from "node:test";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { JSDOM } from "jsdom";

import { ElapsedTicker } from "./ElapsedTicker";

const globals = ["window", "document"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();
let dom: JSDOM;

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
  dom.window.close();
});

it("a run that settles at the last value React rendered drops what the interval wrote since", async () => {
  mock.timers.enable({ apis: ["setInterval", "Date"], now: 12_300 });
  const container = document.createElement("div");
  const root = createRoot(container);
  try {
    await act(async () => root.render(createElement(ElapsedTicker, { startedAt: 0, live: true })));
    assert.equal(container.textContent, "12s");

    mock.timers.tick(593_000);
    assert.equal(container.textContent, "10m 05s");

    await act(async () => root.render(createElement(ElapsedTicker, { startedAt: 0, endedAt: 12_900, live: false })));
    assert.equal(container.textContent, "12s");
  } finally {
    await act(async () => root.unmount());
    mock.timers.reset();
  }
});
