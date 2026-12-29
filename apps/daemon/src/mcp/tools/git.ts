// Catalog family module `git` (get_git_state): read-only views over the daemon's git routes, capped like
// get_turn_diff. No git write tools.
import { isAbsolute, relative, resolve, sep } from "node:path";
import { z } from "zod";
import type { GitBranchesResponse, GitDiffResponse, GitLogEntry, GitStatusResponse, GitWorkingDiffResponse } from "@orquester/api";
import { callerHostPath, namedOrOwnProject } from "../addressing.ts";
import { defineTool, READ_ONLY, type AnyOrquesterTool, type ScopeContext, type ToolCaller } from "../catalog/contract.ts";
import { expectOk, ToolError } from "../errors.ts";
import { clipText, fitJsonBytes, fittingRows, MAX_ECHO_CHARS, MAX_RESULT_BYTES, resultBytes } from "../result.ts";

/** Rows a list view keeps before it says `truncated` (each a short record). */
const MAX_GIT_FILES = 300;
const MAX_GIT_BRANCHES = 200;
const MAX_GIT_UNTRACKED = 200;
/** A commit body's most characters in `log`. */
const MAX_COMMIT_BODY_CHARS = 1_000;
const DEFAULT_GIT_LOG = 20;
const MAX_GIT_LOG = 100;

const VIEWS = ["status", "branches", "log", "diff"] as const;

/** `path` (as the caller spells it, `callerHostPath`) inside the project, as its host path and its project-relative one; refused outside it. */
function fileInProject(projectPath: string, path: string, caller: ToolCaller): { absolute: string; relative: string } {
  const absolute = resolve(callerHostPath(caller, path, projectPath));
  const rel = relative(projectPath, absolute);
  if (!rel || rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel)) {
    throw new ToolError("INVALID_ARGUMENT", `path "${clipText(path, MAX_ECHO_CHARS)}" is not a file inside the project.`);
  }
  return { absolute, relative: rel.split(sep).join("/") };
}

/** `{ [key]: rows }` in at most `budget` bytes: the first `max` rows that fit and, when some were left out, how many. */
function capped(rows: readonly unknown[], max: number, key: string, budget: number): Record<string, unknown> {
  const whole = { [key]: rows };
  if (rows.length <= max && resultBytes(whole) <= budget) return whole;
  const cut = (kept: number) => ({ [key]: rows.slice(0, kept), [`${key}Truncated`]: true, [`omitted${key[0]!.toUpperCase()}${key.slice(1)}`]: rows.length - kept });
  return cut(Math.min(max, fittingRows(rows, budget - resultBytes(cut(0)))));
}

/** A diff text cut to what the rest of the result leaves of one result (as get_turn_diff fits its diff). */
function withDiff(frame: Record<string, unknown>, diff: string, cutAlready: boolean): Record<string, unknown> {
  const fitted = fitJsonBytes(diff, MAX_RESULT_BYTES - resultBytes({ ...frame, diff: "", truncated: true }));
  return { ...frame, diff: fitted.text, truncated: cutAlready || fitted.truncated };
}

/** An argument the view would ignore is refused (before any card): `path` and `staged` belong to a one-file diff. */
function assertArgs(args: { view: (typeof VIEWS)[number]; path?: string; staged: boolean }): void {
  if (args.path !== undefined && args.view !== "diff") throw new ToolError("INVALID_ARGUMENT", "path applies to view \"diff\" only.");
  if (args.staged && args.path === undefined) throw new ToolError("INVALID_ARGUMENT", "staged applies to a one-file diff: pass path (the whole-tree diff is staged and unstaged changes together).");
}

const getGitState = defineTool({
  name: "get_git_state",
  title: "Get git state",
  description: "A project's git state. status: branch, upstream, ahead/behind, changed files (paths from the project, as `path` takes them; ../ is outside it). branches. log: newest commits. diff: uncommitted changes vs HEAD plus untracked files, or one file's (`path`, `staged`). Cut to fit (truncated flags).",
  input: {
    project: z.string().min(1).optional().describe("Path or workspace/project."),
    view: z.enum(VIEWS),
    path: z.string().min(1).max(4096).optional().describe("diff: one file in the project."),
    staged: z.boolean().default(false),
    limit: z.number().int().min(1).max(MAX_GIT_LOG).default(DEFAULT_GIT_LOG).describe("log: commits.")
  },
  audiences: ["external", "chat"],
  toolset: "files-git",
  tier: "read",
  async scope(args, ctx) {
    assertArgs(args);
    const project = await namedOrOwnProject(args.project, ctx);
    const file = args.path !== undefined ? fileInProject(project.path, args.path, ctx.caller) : null;
    return { projects: [project.path], sessions: [], reads: "content", writes: false, causesTurnIn: [], ...(file ? { paths: [file.absolute] } : {}) };
  },
  annotations: READ_ONLY,
  async run(args, ctx) {
    const { api } = ctx;
    const project = await namedOrOwnProject(args.project, ctx);
    const where = { path: project.path };
    assertArgs(args);
    const label = `${project.workspace}/${project.name}`;
    switch (args.view) {
      case "status": {
        const status = expectOk<GitStatusResponse>(await api.request("GET", "/api/git/status", { query: { ...where, relativeTo: "project" } }));
        const { files, ...rest } = status;
        const frame = { project: label, ...rest };
        return { ...frame, ...capped(files, MAX_GIT_FILES, "files", MAX_RESULT_BYTES - resultBytes(frame)) };
      }
      case "branches": {
        const branches = expectOk<GitBranchesResponse>(await api.request("GET", "/api/git/branches", { query: where }));
        const frame = { project: label, current: branches.current };
        const budget = MAX_RESULT_BYTES - resultBytes(frame);
        // The local branches leave room for what the remote list takes at least: that it was cut, and by how many.
        const local = capped(branches.local, MAX_GIT_BRANCHES, "local", budget - resultBytes(capped(branches.remote, 0, "remote", 0)));
        return { ...frame, ...local, ...capped(branches.remote, MAX_GIT_BRANCHES, "remote", budget - resultBytes(local)) };
      }
      case "log": {
        const log = expectOk<GitLogEntry[]>(await api.request("GET", "/api/git/log", { query: { ...where, limit: String(args.limit) } }));
        const commits = log.slice(0, args.limit).map((c) => ({ ...c, body: clipText(c.body, MAX_COMMIT_BODY_CHARS) }));
        // Oldest commits go first when the page would not fit one result.
        let kept = commits.length;
        while (kept > 0 && resultBytes({ project: label, commits: commits.slice(0, kept), truncated: true }) > MAX_RESULT_BYTES) kept -= 1;
        return { project: label, commits: commits.slice(0, kept), ...(kept < commits.length ? { truncated: true } : {}) };
      }
      case "diff": {
        if (args.path !== undefined) {
          const file = fileInProject(project.path, args.path, ctx.caller);
          const res = expectOk<GitDiffResponse>(await api.request("GET", "/api/git/diff", { query: { ...where, file: file.relative, relativeTo: "project", staged: String(args.staged) } }));
          return withDiff({ project: label, file: file.relative, staged: args.staged, binary: res.binary }, res.diff, false);
        }
        const res = expectOk<GitWorkingDiffResponse>(await api.request("GET", "/api/git/working-diff", { query: { ...where, relativeTo: "project", maxBytes: String(MAX_RESULT_BYTES) } }));
        // The untracked files take at most half of the result: the rest is the diff's.
        const frame = { project: label, isRepo: res.isRepo, ...capped(res.untracked, MAX_GIT_UNTRACKED, "untracked", MAX_RESULT_BYTES / 2) };
        return withDiff(frame, res.diff, res.truncated);
      }
    }
  }
});

/** This family in the catalog (`../catalog/index.ts`). */
export const gitFamily: readonly AnyOrquesterTool[] = [getGitState];
