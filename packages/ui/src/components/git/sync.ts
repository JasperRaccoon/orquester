/**
 * What the working copy and its remote need next, and what history says about
 * it (no React): the one step the Git tab offers, the names on a commit, and
 * which commits the remote does not have yet.
 */

import type { GitBranchesResponse, GitLogEntry, GitStatusResponse } from "@orquester/api";

export type SyncOp = "fetch" | "pull" | "push";

export const countOf = (count: number, noun: string): string => `${count.toLocaleString()} ${noun}${count === 1 ? "" : "s"}`;

/** The next step with the remote. Pull comes first: git refuses a push while the remote is ahead. */
export function nextSync(status: GitStatusResponse | null): { op: SyncOp; label: string } {
  if (status && status.behind > 0) return { op: "pull", label: `Pull ${countOf(status.behind, "commit")}` };
  if (status && status.ahead > 0) return { op: "push", label: `Push ${countOf(status.ahead, "commit")}` };
  return { op: "fetch", label: "Fetch" };
}

export interface CommitRef {
  name: string;
  kind: "current" | "branch" | "remote" | "tag";
}

/** Git's log names what points at a commit without saying what each name is; the branch lists do. */
export function commitRefs(refs: readonly string[], branches: GitBranchesResponse | null): CommitRef[] {
  const local = new Set(branches?.local.map((branch) => branch.name));
  const remote = new Set(branches?.remote);
  return refs
    .filter((name) => !name.endsWith("/HEAD"))
    .map((name): CommitRef => {
      if (name === "HEAD" || name === branches?.current) return { name, kind: "current" };
      if (local.has(name)) return { name, kind: "branch" };
      if (remote.has(name)) return { name, kind: "remote" };
      // Until the branch lists arrive a name could be anything: a branch is the safe reading.
      return { name, kind: branches ? "tag" : "branch" };
    })
    .sort((a, b) => ORDER[a.kind] - ORDER[b.kind]);
}
const ORDER: Record<CommitRef["kind"], number> = { current: 0, branch: 1, remote: 2, tag: 3 };

/** The commits the upstream does not have. Empty when there is none, or when the loaded page cannot tell. */
export function unpushedCommits(commits: readonly GitLogEntry[], status: GitStatusResponse | null): Set<string> {
  if (!status?.upstream || status.ahead === 0) return new Set();
  const bySha = new Map(commits.map((commit) => [commit.sha, commit]));
  const tip = commits.find((commit) => commit.refs.includes(status.upstream!));
  if (!tip) {
    // The upstream points outside this page or off this branch: only a straight line can be counted.
    const first = commits.slice(0, status.ahead);
    return first.every((commit) => (commit.parents?.length ?? 0) <= 1) ? new Set(first.map((commit) => commit.sha)) : new Set();
  }
  const pushed = new Set<string>();
  const queue = [tip.sha];
  for (let sha = queue.pop(); sha !== undefined; sha = queue.pop()) {
    if (pushed.has(sha)) continue;
    pushed.add(sha);
    queue.push(...(bySha.get(sha)?.parents ?? []));
  }
  return new Set(commits.filter((commit) => !pushed.has(commit.sha)).map((commit) => commit.sha));
}
