/**
 * The Git tab's panels in a DOM: what stays on screen while the repository is read again, page by
 * page or after a failure.
 */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it, mock } from "node:test";
import { createElement, type ReactElement } from "react";
import type { Root } from "react-dom/client";
import type { GitCommitDetail, GitLogEntry, GitStashEntry, GitStatusResponse } from "@orquester/api";

import type { ApiClient } from "../../lib/api-client";
import { installDom } from "../../testing/dom";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let OrquesterProvider: typeof import("../../context/orquester-context").OrquesterProvider;
let ChangesPanel: typeof import("./ChangesPanel").ChangesPanel;
let GitView: typeof import("./GitView").GitView;
let HistoryPanel: typeof import("./HistoryPanel").HistoryPanel;
let StashSection: typeof import("./StashSection").StashSection;

installDom({ pretendToBeVisual: true });

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ OrquesterProvider } = await import("../../context/orquester-context"));
  ({ ChangesPanel } = await import("./ChangesPanel"));
  ({ GitView } = await import("./GitView"));
  ({ HistoryPanel } = await import("./HistoryPanel"));
  ({ StashSection } = await import("./StashSection"));
});

let root: Root;
beforeEach(() => {
  const mount = document.createElement("div");
  document.body.replaceChildren(mount);
  root = createRoot(mount);
});
afterEach(() => act(() => root.unmount()));

const render = (api: object, children: ReactElement) =>
  act(async () => root.render(createElement(OrquesterProvider, { runtime: "web", api: api as ApiClient, useTitlebar: false, children })));
const startRead = () => () => {};
const click = (text: string) =>
  act(async () => {
    const found = [...document.querySelectorAll<HTMLElement>("button, [data-row]")].find((node) => node.textContent?.includes(text));
    assert.ok(found, `nothing to press says ${text}`);
    found.click();
  });

describe("ChangesPanel", () => {
  it("says that the rest of a conflicted file is missing when the size limit cut its diff", async () => {
    const status: GitStatusResponse = {
      isRepo: true,
      branch: "main",
      detached: false,
      upstream: null,
      ahead: 0,
      behind: 0,
      lastFetched: null,
      files: [{ path: "b.ts", status: "conflicted", staged: false, unstaged: true }]
    };
    const diff = "diff --git a/b.ts b/b.ts\n--- a/b.ts\n+++ b/b.ts\n@@ -1 +1,5 @@\n+<<<<<<< HEAD\n mine\n";
    const api = {
      gitStashes: async () => [],
      gitWorkingDiff: async () => ({ isRepo: true, diff, truncated: true, untracked: [] })
    };
    const ignore = () => {};
    await render(
      api,
      createElement(ChangesPanel, { projectPath: "/repo", status, reloadToken: 0, startRead, syncing: null, onChanged: ignore, onError: ignore, onSync: ignore })
    );
    await click("b.ts");
    assert.match(document.body.textContent ?? "", /The rest of this diff is too long to show/);
  });

  it("leaves the Enter that only confirms an input-method candidate to the summary", async () => {
    const status: GitStatusResponse = {
      isRepo: true,
      branch: "main",
      detached: false,
      upstream: null,
      ahead: 0,
      behind: 0,
      lastFetched: null,
      files: [{ path: "a.ts", status: "modified", staged: true, unstaged: false }]
    };
    const api = {
      gitStashes: async () => [],
      gitWorkingDiff: async () => ({ isRepo: true, diff: "", truncated: false, untracked: [] })
    };
    const ignore = () => {};
    await render(
      api,
      createElement(ChangesPanel, { projectPath: "/repo", status, reloadToken: 0, startRead, syncing: null, onChanged: ignore, onError: ignore, onSync: ignore })
    );
    const field = (label: string) => document.querySelector<HTMLTextAreaElement>(`[aria-label="${label}"]`)!;
    const enter = (keyCode: number) =>
      act(async () => void field("Commit summary").dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", keyCode, bubbles: true, cancelable: true })));
    field("Commit summary").focus();
    await enter(229);
    assert.equal(document.activeElement?.getAttribute("aria-label"), "Commit summary");
    await enter(13);
    assert.equal(document.activeElement?.getAttribute("aria-label"), "Commit description");
  });
});

describe("GitView", () => {
  it("re-reads the open diff on each poll while live updates are off", async () => {
    const { ApiError } = await import("../../lib/api-client");
    const { useAppStore } = await import("../../store/app");
    useAppStore.setState({ connectionStatus: "connected" });
    let refused = false;
    let line = "first";
    const api = {
      gitStatus: async (): Promise<GitStatusResponse> => {
        // The watch asks for the status when its stream ends, to learn whether it was refused.
        if (refused) {
          refused = false;
          throw new ApiError(403, "GET", "/api/git/status");
        }
        return {
          isRepo: true, branch: "main", detached: false, upstream: null, ahead: 0, behind: 0, lastFetched: null,
          files: [{ path: "a.ts", status: "modified", staged: false, unstaged: true }]
        };
      },
      gitBranches: async () => ({ current: "main", branches: [] }),
      gitStashes: async () => [],
      gitWorkingDiff: async () => ({ isRepo: true, diff: "", truncated: false, untracked: [] }),
      gitDiff: async () => ({ diff: `diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n-old\n+${line}\n`, binary: false }),
      openEvents: (_onEvent: unknown, onEnd: () => void) => {
        refused = true;
        onEnd();
        return () => {};
      }
    };
    mock.timers.enable({ apis: ["setInterval"] });
    try {
      await render(api, createElement(GitView, { projectPath: "/repo" }));
      await click("a.ts");
      assert.match(document.body.textContent ?? "", /first/);
      line = "second";
      await act(async () => mock.timers.tick(3000));
      assert.match(document.body.textContent ?? "", /second/);
    } finally {
      mock.timers.reset();
    }
  });

  it("shows reads that take longer than the poll interval, and asks again for one that is never answered", async () => {
    const { ApiError } = await import("../../lib/api-client");
    const { useAppStore } = await import("../../store/app");
    useAppStore.setState({ connectionStatus: "connected" });
    let status: GitStatusResponse = {
      isRepo: true, branch: "main", detached: false, upstream: null, ahead: 0, behind: 0, lastFetched: null,
      files: [{ path: "a.ts", status: "modified", staged: false, unstaged: true }]
    };
    let diff = "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n-old\n+slow line\n";
    let waiting: (() => void)[] = [];
    const slow = <T>(value: T) => new Promise<T>((resolve) => waiting.push(() => resolve(value)));
    let probed = true;
    const api = {
      // The watch's own probe is refused, which turns live updates off.
      gitStatus: () => {
        if (probed) return slow(status);
        probed = true;
        return Promise.reject(new ApiError(403, "GET", "/api/git/status"));
      },
      gitBranches: async () => ({ current: "main", branches: [] }),
      gitStashes: () => slow([{ index: 0, sha: "abc", branch: "main", message: "wip", date: "2026-08-16T10:00:00.000Z" }]),
      gitWorkingDiff: () => slow({ isRepo: true, diff, truncated: false, untracked: [] }),
      gitDiff: () => slow({ diff, binary: false }),
      openEvents: (_onEvent: unknown, onEnd: () => void) => {
        probed = false;
        onEnd();
        return () => {};
      }
    };
    /** Two polls pass before what was asked is answered. */
    const answerLate = async () => {
      const asked = waiting;
      waiting = [];
      for (let polls = 0; polls < 2; polls += 1) await act(async () => mock.timers.tick(3000));
      await act(async () => asked.forEach((answer) => answer()));
    };
    mock.timers.enable({ apis: ["setInterval", "Date"] });
    try {
      await render(api, createElement(GitView, { projectPath: "/repo" }));
      await answerLate();
      await click("a.ts");
      await answerLate();
      const text = document.body.textContent ?? "";
      assert.match(text, /slow line/);
      assert.match(text, /Stashes1/);
      assert.ok(document.querySelector('[data-path="a.ts"]')?.textContent?.match(/\+1/), "the line counts");

      await act(async () => mock.timers.tick(3000));
      assert.ok(waiting.length > 0, "a poll asked");
      waiting = [];
      status = { ...status, files: [...status.files, { path: "b.ts", status: "modified", staged: false, unstaged: true }] };
      diff = diff.replace("slow line", "later line");
      await act(async () => mock.timers.tick(90_000));
      await act(async () => waiting.splice(0).forEach((answer) => answer()));
      assert.ok(document.querySelector('[data-path="b.ts"]'), "the status is current again");
      assert.match(document.body.textContent ?? "", /later line/);
    } finally {
      mock.timers.reset();
    }
  });

  it("fetches in the background again after a fetch that is never answered", async () => {
    const { useAppStore } = await import("../../store/app");
    useAppStore.setState({ connectionStatus: "connected" });
    const gitFetch = mock.fn(() => new Promise<never>(() => undefined));
    const api = {
      gitStatus: async (): Promise<GitStatusResponse> => ({
        isRepo: true, branch: "main", detached: false, upstream: "origin/main", ahead: 0, behind: 0, lastFetched: null, files: []
      }),
      gitBranches: async () => ({ current: "main", branches: [] }),
      gitStashes: async () => [],
      gitWorkingDiff: async () => ({ isRepo: true, diff: "", truncated: false, untracked: [] }),
      gitFetch,
      openEvents: () => () => {}
    };
    mock.timers.enable({ apis: ["setInterval", "Date"] });
    try {
      await render(api, createElement(GitView, { projectPath: "/repo" }));
      await act(async () => mock.timers.tick(60_000));
      assert.equal(gitFetch.mock.callCount(), 1, "a slow fetch is waited for");
      await act(async () => mock.timers.tick(60_000));
      assert.equal(gitFetch.mock.callCount(), 2);
    } finally {
      mock.timers.reset();
    }
  });
});

describe("HistoryPanel", () => {
  const log = Array.from({ length: 170 }, (_, index): GitLogEntry => ({
    sha: `sha-${index}`,
    shortSha: `s${index}`,
    parents: index < 169 ? [`sha-${index + 1}`] : [],
    subject: `commit #${index}.`,
    body: "",
    authorName: "Ada",
    authorEmail: "ada@example.com",
    date: "2026-08-16T10:00:00.000Z",
    refs: []
  }));
  const page = (opts: { limit: number }) => log.slice(0, opts.limit);
  const panel = (reloadToken: number) => createElement(HistoryPanel, { projectPath: "/repo", status: null, branches: null, reloadToken });
  const listed = () => [...document.querySelectorAll('[title^="commit #"]')].map((node) => node.getAttribute("title"));
  const newest = (count: number) => log.slice(0, count).map((commit) => commit.subject);

  it("keeps the older commits the reader loaded through a reload, also one that overtakes the next page", async () => {
    const answers: (() => void)[] = [];
    let held = false;
    const api = {
      gitLog: (_path: string, opts: { limit: number }) =>
        held
          ? new Promise<GitLogEntry[]>((resolve) => answers.push(() => resolve(page(opts))))
          : Promise.resolve(page(opts))
    };
    await render(api, panel(0));
    assert.deepEqual(listed(), newest(50));
    await click("Load older commits");
    assert.deepEqual(listed(), newest(100));
    await render(api, panel(1));
    assert.deepEqual(listed(), newest(100));

    held = true;
    await click("Load older commits");
    await render(api, panel(2));
    for (const answer of answers.reverse()) await act(async () => answer());
    assert.deepEqual(listed(), newest(150));

    held = false;
    await click("Load older commits");
    assert.deepEqual(listed(), newest(170));
    assert.doesNotMatch(document.body.textContent ?? "", /Load older commits/);
  });

  it("says that a diff could not be read instead of showing no changes", async () => {
    const detail: GitCommitDetail = {
      ...log[0]!,
      files: [{ path: "a.txt", status: "modified", additions: 1, deletions: 0, binary: false }]
    };
    const api = {
      gitLog: async (_path: string, opts: { limit: number }) => page(opts),
      gitCommitDetail: async () => detail,
      gitDiff: async () => {
        throw new Error("offline");
      }
    };
    await render(api, panel(0));
    await click("commit #0.");
    await click("a.txt");
    assert.match(document.body.textContent ?? "", /Could not read this diff/);
  });
});

describe("StashSection", () => {
  it("keeps the stashes when a later read of them fails", async () => {
    const stash: GitStashEntry = { index: 0, sha: "abc", branch: "main", message: "wip", date: "2026-08-16T10:00:00.000Z" };
    let offline = false;
    const api = {
      gitStashes: async () => {
        if (offline) throw new Error("offline");
        return [stash];
      }
    };
    const strip = (reloadToken: number) =>
      createElement(StashSection, { projectPath: "/repo", hasChanges: false, reloadToken, startRead, onChanged: () => {}, onError: () => {} });
    await render(api, strip(0));
    offline = true;
    await render(api, strip(1));
    assert.match(document.body.textContent ?? "", /Stashes1/);
  });
});
