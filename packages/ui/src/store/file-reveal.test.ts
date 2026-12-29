/**
 * `revealInFileBrowser`: a chat's changed-file click lands in the project's
 * Files tab with the file to open, reusing the tab rather than stacking more.
 */

import assert from "node:assert/strict";
import { beforeEach, describe, it } from "node:test";

import type { ProjectSummary } from "@orquester/api";

import { useAppStore } from "./app.ts";

const P = "/w/acme/app";
const store = () => useAppStore.getState();

beforeEach(() => {
  useAppStore.setState({
    currentProject: { path: P, name: "app" } as ProjectSummary,
    fileTabsByProject: {},
    activeTabByProject: {}
  });
});

/** A plain-http page has no `crypto.randomUUID`. */
function withoutRandomUUID(run: () => void): void {
  Object.defineProperty(globalThis.crypto, "randomUUID", { value: undefined, configurable: true });
  try {
    run();
  } finally {
    delete (globalThis.crypto as { randomUUID?: unknown }).randomUUID;
  }
}

it("opens Files and Git tabs on a plain-http page", () => {
  useAppStore.setState({ gitTabsByProject: {} });
  withoutRandomUUID(() => {
    store().openFileBrowser();
    store().openFileBrowser();
    store().openGit();
  });
  const ids = [...store().fileTabsByProject[P], ...store().gitTabsByProject[P]].map((tab) => tab.id);
  assert.equal(new Set(ids).size, 3);
});

describe("revealInFileBrowser", () => {
  it("opens a Files tab on the file when the project has none", () => {
    store().revealInFileBrowser(`${P}/src/a.ts`);
    const tabs = store().fileTabsByProject[P];
    assert.equal(tabs.length, 1);
    assert.equal(tabs[0].reveal?.path, `${P}/src/a.ts`);
    assert.equal(store().activeTabByProject[P], tabs[0].id);
  });

  it("reuses the first Files tab and bumps the nonce, even for the same file", () => {
    store().openFileBrowser();
    store().openFileBrowser();
    const [first, second] = store().fileTabsByProject[P];
    useAppStore.setState({ activeTabByProject: { [P]: second.id } });

    store().revealInFileBrowser(`${P}/src/a.ts`);
    const previous = store().fileTabsByProject[P][0].reveal?.nonce;
    store().revealInFileBrowser(`${P}/src/a.ts`);

    const tabs = store().fileTabsByProject[P];
    assert.deepEqual(tabs.map((t) => t.id), [first.id, second.id]);
    assert.equal(tabs[0].reveal?.path, `${P}/src/a.ts`);
    assert.notEqual(tabs[0].reveal?.nonce, previous);
    assert.equal(tabs[1].reveal, undefined);
    assert.equal(store().activeTabByProject[P], first.id);
  });

  it("carries a line and column to jump to (a terminal's file:line:col link)", () => {
    store().revealInFileBrowser(`${P}/src/a.ts`, { line: 12, column: 7 });
    assert.deepEqual(
      { ...store().fileTabsByProject[P][0].reveal, nonce: 0 },
      { path: `${P}/src/a.ts`, nonce: 0, line: 12, column: 7 }
    );
    store().revealInFileBrowser(`${P}/src/a.ts`);
    const reveal = store().fileTabsByProject[P][0].reveal;
    assert.equal(reveal?.line, undefined);
    assert.equal(reveal?.column, undefined);
  });

  it("does nothing without a current project", () => {
    useAppStore.setState({ currentProject: null });
    store().revealInFileBrowser(`${P}/src/a.ts`);
    assert.deepEqual(store().fileTabsByProject, {});
  });
});
