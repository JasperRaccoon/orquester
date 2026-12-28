/**
 * What the working copy and its remote need next, and what history says about
 * it (no React): the one step the Git tab offers, the names on a commit, and
 * which commits the remote does not have yet.
 */

import type { GitBranchesResponse, GitLogEntry, GitStatusResponse } from "@orquester/api";

export type SyncOp = "fetch" | "pull" | "push";

/** What the button of each step says. */
export const SYNC_NAME: Record<SyncOp, string> = { fetch: "Fetch", pull: "Pull", push: "Push" };

export const countOf = (count: number, noun: string): string => `${count.toLocaleString()} ${noun}${count === 1 ? "" : "s"}`;

/** The next step with the remote. Pull comes first: git refuses a push while the remote is ahead. */
export function nextSync(status: GitStatusResponse | null): { op: SyncOp; label: string } {
  if (status && status.behind > 0) return { op: "pull", label: `Pull ${countOf(status.behind, "commit")}` };
  if (status && status.ahead > 0) return { op: "push", label: `Push ${countOf(status.ahead, "commit")}` };
  return { op: "fetch", label: "Fetch" };
}

export interface GitProblem {
  title: string;
  /** What to do about it. */
  hint?: string;
  /** The step that fixes it, offered as a button. */
  next?: SyncOp;
}

const PROBLEMS: ReadonlyArray<{ when: RegExp; problem: GitProblem }> = [
  {
    when: /non-fast-forward|\(fetch first\)/i,
    problem: { title: "The remote has commits you don't have yet", hint: "Pull them, then push again.", next: "pull" }
  },
  {
    when: /divergent branches|not possible to fast-forward/i,
    problem: {
      title: "Your branch and the remote have both moved on",
      hint: "Join them in a terminal: git pull --rebase puts your commits on top, git pull --no-rebase merges."
    }
  },
  {
    when: /would be overwritten by|commit your changes or stash them/i,
    problem: { title: "Some of your changes are in the way", hint: "Commit or stash them, then try again." }
  },
  {
    when: /automatic merge failed|fix conflicts/i,
    problem: { title: "Both sides changed the same lines", hint: "Resolve the files with conflicts below, then commit." }
  },
  {
    when: /authentication failed|permission denied|could not read username|invalid username or/i,
    problem: { title: "The remote refused this account", hint: "Check the account this workspace uses in Settings, Git hosting." }
  },
  {
    when: /could not resolve host|connection (refused|timed out|reset)|failed to connect|does not appear to be a git repository|could not read from remote/i,
    problem: { title: "Can't reach the remote", hint: "Check its address and your connection, then try again." }
  }
];

/** Git's failure in words that say what to do. What it does not know keeps git's own first line. */
export function gitProblem(message: string): GitProblem {
  const known = PROBLEMS.find(({ when }) => when.test(message));
  if (known) return known.problem;
  const lines = message.split("\n").map((line) => line.trim()).filter(Boolean);
  const line = lines.find((text) => /^(fatal|error):/i.test(text)) ?? lines[0] ?? "Git could not finish";
  return { title: line.replace(/^(fatal|error):\s*/i, "") };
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
