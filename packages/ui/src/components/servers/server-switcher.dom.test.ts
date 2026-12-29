/** The Servers menu in a DOM: which connections it offers to remove. */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";

import { OrquesterProvider } from "../../context/orquester-context";
import type { ApiClient } from "../../lib/api-client";
import { installDom } from "../../testing/dom";
import type { UiConnection } from "../../types";

// Loaded once the DOM globals exist: react-dom decides at load time which DOM events it can use.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let ServerSwitcher: typeof import("./ServerSwitcher").ServerSwitcher;
let useAppStore: typeof import("../../store/app").useAppStore;

installDom();

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ ServerSwitcher } = await import("./ServerSwitcher"));
  ({ useAppStore } = await import("../../store/app"));
});

describe("the Servers menu", () => {
  let root: Root;
  let initial: ReturnType<typeof useAppStore.getState>;

  beforeEach(() => {
    initial = useAppStore.getState();
    const mount = document.createElement("div");
    document.body.replaceChildren(mount);
    root = createRoot(mount);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    useAppStore.setState(initial, true);
  });

  it("offers to remove an added server, never the home connection", async () => {
    const remote = (id: string): UiConnection => ({ id, name: id, kind: "remote", endpoint: `https://${id}.example`, status: "disconnected" });
    useAppStore.setState({ connections: [remote("home"), remote("other")], homeConnectionId: "home", activeConnectionId: "home" });
    // Not connected, so nothing asks the daemon for its system status.
    const api = {} as ApiClient;
    await act(async () =>
      root.render(createElement(OrquesterProvider, { runtime: "web", api, useTitlebar: false, children: createElement(ServerSwitcher) }))
    );
    await act(async () => document.querySelector("button")!.click());
    const removable = [...document.querySelectorAll('[aria-label="Remove server"]')].map((button) => button.parentElement!.textContent);
    assert.deepEqual(removable, ["other"]);
  });
});
