/** The overlay sidebar (a touch screen or narrow window with the desktop layout) in a DOM: what closes it. */

import assert from "node:assert/strict";
import { it } from "node:test";
import { createElement } from "react";

import type { ApiClient } from "../../lib/api-client";
import { installDom } from "../../testing/dom";

const dom = installDom();

it("the overlay sidebar closes on Escape, not on the Escape that dismisses an input-method candidate", async (t) => {
  dom.window.matchMedia = ((query: string) => ({
    matches: true,
    media: query,
    addEventListener: () => undefined,
    removeEventListener: () => undefined
  })) as unknown as typeof window.matchMedia;
  // Loaded once the DOM globals exist: react-dom decides at load time which DOM events it can use.
  const { act } = await import("react-dom/test-utils");
  const { createRoot } = await import("react-dom/client");
  const { OrquesterProvider } = await import("../../context/orquester-context");
  const { Sidebar } = await import("./Sidebar");
  const { setSidebarOverlayOpen } = await import("./sidebar-view");

  // No request of the panels is ever answered.
  const api = new Proxy({}, { get: () => () => new Promise(() => undefined) }) as ApiClient;
  const root = createRoot(document.body.appendChild(document.createElement("div")));
  t.after(() => act(async () => root.unmount()));
  await act(async () =>
    root.render(createElement(OrquesterProvider, { runtime: "web", api, useTitlebar: false, children: createElement(Sidebar) }))
  );
  await act(async () => setSidebarOverlayOpen(true));
  const closed = () => document.querySelector("[inert]") !== null;
  const escape = (init: KeyboardEventInit) =>
    act(async () => void document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, ...init })));
  assert.equal(closed(), false);
  await escape({ isComposing: true });
  await escape({ keyCode: 229 });
  assert.equal(closed(), false);
  await escape({});
  assert.equal(closed(), true);
});
