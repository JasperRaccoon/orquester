/**
 * Settings → General in a DOM: the Updates row stops following an update once another server is active.
 */

import assert from "node:assert/strict";
import { afterEach, before, it, mock } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import type { SelfUpdateStatusResponse } from "@orquester/api";
import { installDom } from "../../testing/dom";

// Loaded once the DOM globals exist: React DOM reads them when it loads.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let GeneralSettings: typeof import("./GeneralSettings").GeneralSettings;
let OrquesterProvider: typeof import("../../context/orquester-context").OrquesterProvider;
let useAppStore: typeof import("../../store/app").useAppStore;

let root: Root | null = null;

installDom({ pretendToBeVisual: true });

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ GeneralSettings } = await import("./GeneralSettings"));
  ({ OrquesterProvider } = await import("../../context/orquester-context"));
  ({ useAppStore } = await import("../../store/app"));
});

afterEach(async () => {
  await act(async () => root?.unmount());
  root = null;
  document.body.replaceChildren();
});

const button = (label: string) => [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === label);

const click = async (label: string) => {
  const target = button(label);
  assert.ok(target, `"${label}" is shown`);
  await act(async () => target.click());
};

const COMMIT = "a".repeat(40);
const behind: SelfUpdateStatusResponse = {
  current: COMMIT,
  branch: "main",
  repo: "acme/orquester",
  latest: "b".repeat(40),
  behindBy: 1,
  checkedAt: "2026-12-01T10:00:00.000Z",
  error: null,
  canUpdate: true,
  run: null,
  requestStalled: false
};

it("switching server while an update poll is in flight ends the follow: coming back shows what the server reports", async () => {
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    let answerPoll!: (status: SelfUpdateStatusResponse) => void;
    const polled = new Promise<SelfUpdateStatusResponse>((resolve) => (answerPoll = resolve));
    let status: () => Promise<SelfUpdateStatusResponse> = async () => behind;
    const api = {
      info: async () => ({}),
      selfUpdateStatus: () => status(),
      startSelfUpdate: async () => ({ started: true, requestedAt: "2026-12-01T11:00:00.000Z" })
    };
    const connections = ["a", "b"].map((id) => ({ id, name: id, kind: "http", endpoint: `https://${id}.example` }));
    const activate = (id: string) => useAppStore.setState({ activeConnectionId: id } as never);
    useAppStore.setState({ api, connections, activeConnectionId: "a", connectionStatus: "connected" } as never);
    root = createRoot(document.body.appendChild(document.createElement("div")));
    await act(async () =>
      root!.render(
        createElement(OrquesterProvider, { runtime: "web", api: api as never, useTitlebar: false, children: createElement(GeneralSettings) })
      )
    );
    await click("Update");
    assert.equal(button("Check now"), undefined, "the update is followed");

    status = () => polled;
    await act(async () => mock.timers.tick(3_000));
    status = async () => ({
      ...behind,
      run: { state: "failed", from: COMMIT, startedAt: "2026-12-01T11:00:01.000Z", finishedAt: "2026-12-01T11:05:00.000Z" }
    });
    await act(async () => activate("b"));
    await act(async () => answerPoll(behind));
    await act(async () => activate("a"));

    assert.ok(button("Check now"));
    assert.ok(button("Update"));
  } finally {
    mock.timers.reset();
  }
});
