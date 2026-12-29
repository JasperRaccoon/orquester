import assert from "node:assert/strict";
import { describe, it } from "node:test";

import type { GitStatusResponse, GitWorkingDiffResponse } from "./index.ts";
import {
  resolvePromptVariables,
  type PromptVariableSource
} from "./prompt-variables.ts";

const PROJECT = "/w/acme/app";
// 2026-03-07 23:30 UTC: already the 8th in Tokyo, still the 7th in New York.
const NOW = new Date("2026-03-07T23:30:00Z");

function status(overrides: Partial<GitStatusResponse> = {}): GitStatusResponse {
  return { isRepo: true, branch: "main", detached: false, upstream: null, ahead: 0, behind: 0, lastFetched: null, files: [], ...overrides };
}
function workingDiff(overrides: Partial<GitWorkingDiffResponse> = {}): GitWorkingDiffResponse {
  return { isRepo: true, diff: "", truncated: false, untracked: [], ...overrides };
}

function source(overrides: Partial<PromptVariableSource> = {}): PromptVariableSource {
  return {
    projectPath: PROJECT,
    gitStatus: () => Promise.resolve(status()),
    gitWorkingDiff: () => Promise.resolve(workingDiff({ diff: "+x\n" })),
    now: () => NOW,
    timeZone: "UTC",
    ...overrides
  };
}

async function render(body: string, overrides: Partial<PromptVariableSource> = {}): Promise<string> {
  const result = await resolvePromptVariables(body, source(overrides));
  assert.equal(result.ok, true, result.ok ? "" : result.reason);
  return result.ok ? result.text : "";
}

describe("resolvePromptVariables", () => {
  it("renders every variable", async () => {
    assert.equal(
      await render("{project}|{workspace}|{projectPath}|{branch}|{changedFiles}|{diff}|{date}|{time}|{agent}|{model}", {
        agentLabel: "Claude Code",
        modelLabel: "Opus"
      }),
      "app|acme|/w/acme/app|main|(no uncommitted changes)|+x|2026-03-07|23:30|Claude Code|Opus"
    );
  });

  it("dates and times follow the given zone", async () => {
    assert.equal(await render("{date} {time}", { timeZone: "Asia/Tokyo" }), "2026-03-08 08:30");
    assert.equal(await render("{date} {time}", { timeZone: "America/New_York" }), "2026-03-07 18:30");
    assert.equal(await render("{date} {time}", { timeZone: "Europe/Madrid" }), "2026-03-08 00:30");
  });

  it("without a zone, the runtime's local clock (the browser's)", async () => {
    const local = new Date(2026, 2, 7, 9, 5, 30);
    assert.equal(await render("{date} {time}", { timeZone: undefined, now: () => local }), "2026-03-07 09:05");
    assert.equal(await render("{date} {time}", { timeZone: "Nowhere/Land", now: () => local }), "2026-03-07 09:05");
  });

  it("names the failed read and the variables that needed it", async () => {
    const failing = source({ gitStatus: () => Promise.reject(new Error("status failed")) });
    const statusResult = await resolvePromptVariables("{changedFiles} {diff} {branch}", failing);
    assert.equal(statusResult.ok, false);
    if (!statusResult.ok) {
      assert.equal(statusResult.failure, "git-status");
      assert.deepEqual(statusResult.variables, ["changedFiles", "branch"]);
    }
    const diffFails = source({ gitWorkingDiff: () => Promise.reject(new Error("diff failed")) });
    const diffResult = await resolvePromptVariables("{diff}", diffFails);
    assert.equal(diffResult.ok, false);
    if (!diffResult.ok) {
      assert.equal(diffResult.failure, "git-diff");
      assert.deepEqual(diffResult.variables, ["diff"]);
    }
  });

  it("an aborted resolve is cancelled", async () => {
    const controller = new AbortController();
    const aborting = source({
      signal: controller.signal,
      gitStatus: () => {
        controller.abort();
        return Promise.resolve(status());
      }
    });
    const result = await resolvePromptVariables("{branch}", aborting);
    assert.equal(result.ok, false);
    assert.equal(!result.ok && result.failure, "cancelled");
  });

  it("no project reads as no repository", async () => {
    assert.equal(await render("{branch}|{diff}", { projectPath: "" }), "(no git repository)|(no git repository)");
  });
});

describe("git variables", () => {
  function git(
    gitStatus: PromptVariableSource["gitStatus"] = async () => status(),
    gitWorkingDiff: PromptVariableSource["gitWorkingDiff"] = async () => workingDiff()
  ): Partial<PromptVariableSource> {
    return { gitStatus, gitWorkingDiff };
  }

  it("{branch}: detached or no repository", async () => {
    const detached = git(() => Promise.resolve(status({ branch: null, detached: true })));
    assert.equal(await render("{branch}", detached), "(detached HEAD)");
    const noRepo = git(() => Promise.resolve(status({ isRepo: false, branch: null })));
    assert.equal(await render("{branch}", noRepo), "(no git repository)");
  });

  it("{changedFiles}: one line per file, renames with both paths", async () => {
    const source = git(() =>
      Promise.resolve(
        status({
          files: [
            { path: "src/a.ts", status: "modified", staged: false, unstaged: true },
            { path: "src/new.ts", status: "renamed", staged: true, unstaged: false, oldPath: "src/old.ts" },
            { path: "notes.md", status: "untracked", staged: false, unstaged: true }
          ]
        })
      )
    );
    assert.equal(
      await render("{changedFiles}", source),
      "modified src/a.ts\nrenamed src/old.ts -> src/new.ts\nuntracked notes.md"
    );
  });

  it("{changedFiles}: not a repo, and capped", async () => {
    const noRepo = git(() => Promise.resolve(status({ isRepo: false })));
    assert.equal(await render("{changedFiles}", noRepo), "(no git repository)");
    const many = Array.from({ length: 503 }, (_, index) => ({
      path: `f${index}`,
      status: "modified" as const,
      staged: false,
      unstaged: true
    }));
    const lines = (await render("{changedFiles}", git(() => Promise.resolve(status({ files: many }))))).split("\n");
    assert.equal(lines.length, 501);
    assert.equal(lines.at(-1), "… 3 more files");
  });

  it("{diff}: the patch, then the cut, then the untracked files", async () => {
    const source = git(undefined, () =>
      Promise.resolve(
        workingDiff({
          diff: "diff --git a/x b/x\n+added\n",
          truncated: true,
          untracked: ["new.txt", "docs/todo.md"]
        })
      )
    );
    assert.equal(
      await render("{diff}", source),
      "diff --git a/x b/x\n+added\n… diff truncated at 64 KB\n\nUntracked files:\n- new.txt\n- docs/todo.md"
    );
  });

  it("{diff}: untracked alone, clean, and not a repo", async () => {
    const untrackedOnly = git(undefined, () => Promise.resolve(workingDiff({ untracked: ["a"] })));
    assert.equal(await render("{diff}", untrackedOnly), "Untracked files:\n- a");
    assert.equal(await render("{diff}", git()), "(no uncommitted changes)");
    const noRepo = git(undefined, () => Promise.resolve(workingDiff({ isRepo: false })));
    assert.equal(await render("{diff}", noRepo), "(no git repository)");
  });
});
