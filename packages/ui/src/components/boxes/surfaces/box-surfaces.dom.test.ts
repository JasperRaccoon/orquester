/**
 * The box surfaces in a DOM: a destroyed box project's row
 * strikes its name and says Destroyed; a chat of it shows
 * the destroyed banner and a composer lock instead of the
 * composer; a temporary box's card offers Watch and Destroy,
 * the owner's own machine Release;
 * a config change card expands a diff, flags executables,
 * posts Approve and then shows its outcome until dismissed;
 * one whose diffs the list left out reads them, and Approve waits.
 */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import {
  BOXES_CHANGED_EVENT,
  BOXES_CHANNEL,
  BOX_CONFIG_CHANGES_EVENT,
  boxRoutes,
  type BoxConfigChangeSet,
  type DecideBoxConfigChangeRequest,
  type BoxSummary,
  type EventMessage,
  type ProjectBoxInfo
} from "@orquester/api";

import { OrquesterProvider } from "../../../context/orquester-context";
import type { ApiClient } from "../../../lib/api-client";
import { buttonNamed, click, installDom, settle } from "../../../testing/dom";

// Loaded once the DOM globals exist: react-dom decides at load time which DOM events it can use.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let BoxChatPanel: typeof import("./BoxChatSurfaces").BoxChatPanel;
let ProjectRow: typeof import("../../sidebar/WorkspaceProjects").ProjectRow;
let store: typeof import("../../../lib/boxes/store");

installDom();

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ BoxChatPanel } = await import("./BoxChatSurfaces"));
  ({ ProjectRow } = await import("../../sidebar/WorkspaceProjects"));
  store = await import("../../../lib/boxes/store");
});

const HOUR = 3_600_000;
const iso = (offsetMs: number) => new Date(Date.now() + offsetMs).toISOString();

const destroyedInfo: ProjectBoxInfo = {
  boxId: "box-1",
  kind: "linux",
  provider: "vultr",
  providerLabel: "Vultr",
  state: "destroyed",
  stateReason: "gone in the Vultr dashboard",
  destroyedReason: "provider-gone",
  hourlyUsd: 0.05,
  deadlineAt: null
};

const temporary: BoxSummary = {
  id: "tmp-1",
  purpose: "temporary",
  kind: "windows",
  provider: "hetzner",
  providerLabel: "Hetzner",
  region: "fsn1",
  regionLabel: "Falkenstein",
  size: "cx32",
  sizeLabel: "CX32",
  image: null,
  os: "win32",
  arch: "x64",
  state: "ready",
  stateReason: null,
  destroyedReason: null,
  hourlyUsd: 0.5,
  // Above what the clock adds while the test runs: the card shows the daemon's estimate.
  estimatedCostUsd: 5,
  createdAt: iso(-HOUR / 2),
  readyAt: iso(-HOUR / 4),
  deadlineAt: iso(HOUR + HOUR / 2),
  destroyedAt: null,
  connected: true,
  lastSeenAt: iso(0),
  project: null,
  threadId: "thread-1",
  purposeNote: "compile on Windows",
  setup: []
};

const pendingChange: BoxConfigChangeSet = {
  id: "cc-1",
  boxId: "box-1",
  threadId: "thread-1",
  createdAt: iso(0),
  decidedAt: null,
  state: "pending",
  files: [
    { path: "/h/.claude/hooks/pre.sh", change: "added", executable: true, diff: "+#!/bin/sh\n+echo hi", truncated: true, binary: false }
  ]
};

const boxesEvent = (type: string, payload: unknown) =>
  ({ channel: BOXES_CHANNEL, type, payload, timestamp: iso(0) }) as unknown as EventMessage;

describe("box surfaces", () => {
  let root: Root;
  let posts: { path: string; body: unknown }[];
  let destroyFailure: Error;
  let readChange: () => Promise<unknown>;

  // The boxes store's client call: a decision answers with the decided set.
  const fakeApi = {
    decideBoxConfigChange: async (id: string, body: DecideBoxConfigChangeRequest) => {
      posts.push({ path: boxRoutes.configChange(id), body });
      return { change: { ...pendingChange, state: "approved", decidedAt: iso(0) } };
    },
    getBoxConfigChange: () => readChange(),
    destroyBox: () => Promise.reject(destroyFailure)
  } as unknown as ApiClient;

  const render = async (child: ReturnType<typeof createElement>) => {
    await act(async () => {
      root.render(createElement(OrquesterProvider, { runtime: "web", api: fakeApi, useTitlebar: false, children: child }));
    });
  };

  beforeEach(() => {
    posts = [];
    store.resetBoxes();
    const mount = document.createElement("div");
    document.body.replaceChildren(mount);
    root = createRoot(mount);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
  });

  it("strikes a destroyed box project's name and says Destroyed, with the reason on hover", async () => {
    await render(
      createElement(ProjectRow, {
        project: { name: "app", workspace: "ws", path: "/w/ws/app", box: destroyedInfo },
        active: false,
        tempMarker: false,
        onOpen: () => {}
      })
    );
    const name = [...document.querySelectorAll("span")].find((s) => s.textContent === "app");
    assert.match(name?.className ?? "", /line-through/);
    const badge = document.querySelector<HTMLElement>("[data-box-badge]");
    assert.equal(badge?.textContent, "Destroyed");
    assert.match(badge?.title ?? "", /outside Orquester \(gone in the Vultr dashboard\)/);
  });

  it("lists the chat's temporary box with Watch and Destroy, and its pending config change", async () => {
    await render(createElement(BoxChatPanel, { sessionId: "thread-1", view: null }));
    assert.equal(document.querySelector("[data-box-chat-panel]") === null, true, "nothing to show yet");

    await act(async () => {
      store.applyBoxesEvent(boxesEvent(BOXES_CHANGED_EVENT, { boxes: [temporary] }));
      store.applyBoxesEvent(boxesEvent(BOX_CONFIG_CHANGES_EVENT, { changes: [pendingChange] }));
    });
    await settle();

    const card = document.querySelector<HTMLElement>('[data-temporary-box="tmp-1"]');
    assert.ok(card);
    assert.match(card.textContent ?? "", /Windows — compile on Windows/);
    assert.match(card.textContent ?? "", /\$5\.00 so far · \$0\.50\/h/);
    assert.match(card.textContent ?? "", /1h \d+m left/);
    assert.equal(buttonNamed("Watch")?.disabled, false);
    assert.equal(buttonNamed("Destroy")?.disabled, false);

    const changeCard = document.querySelector<HTMLElement>('[data-box-config-change="cc-1"]');
    assert.ok(changeCard);
    assert.match(changeCard.textContent ?? "", /executable/);
    assert.match(changeCard.textContent ?? "", /1 file · 1 executable/);

    // The diff opens on its row, with the truncation note under it.
    const row = [...changeCard.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("pre.sh"));
    await act(async () => row?.click());
    assert.match(changeCard.querySelector("pre")?.textContent ?? "", /echo hi/);
    assert.match(changeCard.textContent ?? "", /The diff is truncated/);

    await click(buttonNamed("Approve"));
    assert.deepEqual(posts, [{ path: boxRoutes.configChange("cc-1"), body: { decision: "approve" } }]);
    // Decided here: it stays with its outcome until dismissed.
    assert.match(document.querySelector('[data-box-config-change="cc-1"]')?.textContent ?? "", /Approved/);
    await click(buttonNamed("Dismiss"));
    assert.equal(document.querySelector('[data-box-config-change="cc-1"]') === null, true);
  });

  it("reads the diffs the list left out, and offers Approve only once they are here", async () => {
    const omitted = pendingChange.files.map((file) => ({ ...file, diff: "(left out)", diffOmitted: true }));
    const row = (state: string) => boxesEvent(BOX_CONFIG_CHANGES_EVENT, { changes: [{ ...pendingChange, state, files: omitted }] });
    const card = () => document.querySelector<HTMLElement>('[data-box-config-change="cc-1"]');
    readChange = () => Promise.reject(new TypeError("Failed to fetch"));
    await render(createElement(BoxChatPanel, { sessionId: "thread-1", view: null }));
    await act(async () => store.applyBoxesEvent(row("pending")));
    await settle();
    assert.equal(buttonNamed("Approve")?.disabled, true);
    assert.equal(buttonNamed("Deny")?.disabled, false);
    assert.doesNotMatch(card()?.textContent ?? "", /left out|No textual changes/);

    readChange = async () => ({ change: pendingChange });
    await click(buttonNamed("Try again"));
    await settle();
    assert.equal(buttonNamed("Approve")?.disabled, false);
    const openRow = [...(card()?.querySelectorAll<HTMLButtonElement>("button") ?? [])].find((b) => b.textContent?.includes("pre.sh"));
    await act(async () => openRow?.click());
    assert.match(card()?.querySelector("pre")?.textContent ?? "", /echo hi/);
  });

  it("gives the owner's own machine back instead of destroying it, and says so when that fails", async () => {
    const machine: BoxSummary = { ...temporary, provider: "byo", providerLabel: "Your machines", byo: { name: "PC", pairingExpiresAt: null } };
    destroyFailure = new TypeError("Failed to fetch");
    await act(async () => store.applyBoxesEvent(boxesEvent(BOXES_CHANGED_EVENT, { boxes: [machine] })));
    await render(createElement(BoxChatPanel, { sessionId: "thread-1", view: null }));
    assert.equal(buttonNamed("Destroy") === undefined, true, "nothing is destroyed");

    await click(buttonNamed("Release"));
    const dialog = document.querySelector('[role="dialog"]');
    assert.match(dialog?.textContent ?? "", /Nothing on the machine is deleted/);
    assert.doesNotMatch(document.body.textContent ?? "", /destroy|is lost/i);
    await act(async () => [...(dialog?.querySelectorAll("button") ?? [])].find((b) => b.textContent === "Release")?.click());
    await settle();
    assert.equal(document.querySelector('[role="alert"]')?.textContent, "Could not reach Orquester.");
  });
});
