/** `ElapsedTicker` writes its live value past React; what it shows once settled is React's again. */

import assert from "node:assert/strict";
import { it, mock } from "node:test";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";

import { installDom } from "../../../testing/dom";
import { ElapsedTicker } from "./ElapsedTicker";

installDom();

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
