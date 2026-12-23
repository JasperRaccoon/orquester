import React, { useMemo, useState } from "react";
import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronsUpDown,
  Cloud,
  Download,
  GitBranch,
  Loader2,
  RefreshCw,
  Search
} from "lucide-react";
import type { GitBranch as GitBranchInfo, GitBranchesResponse, GitStatusResponse } from "@orquester/api";
import { cn } from "../../lib/cn";
import { PANE_BAR } from "../files/pane-bar";
import { relativeTime } from "../../lib/relative-time";
import { AdaptiveMenu, Button, DropdownEmpty, DropdownItem, DropdownLabel, DropdownSeparator, Input } from "../ui";
import { countOf, nextSync, type SyncOp } from "./sync";

/** Branches shown before the menu offers a filter. */
const FILTER_FROM = 8;

export interface GitHeaderProps {
  status: GitStatusResponse | null;
  branches: GitBranchesResponse | null;
  /** e.g. "fetch" | "pull" | "push" | "checkout" while in-flight. */
  busy: string | null;
  /** The sync button is this view's primary action (nothing else on screen is). */
  primary: boolean;
  /** Room for the view switch and when it was last fetched. */
  wide: boolean;
  /** The Changes | History control, beside the branch when there is room. */
  views: React.ReactNode;
  onRefresh: () => void;
  onSync: (op: SyncOp) => void;
  onCheckout: (branch: string) => void;
}

const SYNC_ICON: Record<SyncOp, React.ReactNode> = {
  fetch: <Download size={14} aria-hidden />,
  pull: <ArrowDown size={14} aria-hidden />,
  push: <ArrowUp size={14} aria-hidden />
};
const SYNC_NAME: Record<SyncOp, string> = { fetch: "Fetch", pull: "Pull", push: "Push" };
const SYNC_BUSY: Record<SyncOp, string> = { fetch: "Fetching…", pull: "Pulling…", push: "Pushing…" };

const fetchedLabel = (iso: string | null): string => {
  const ago = iso ? relativeTime(iso) : "";
  return ago ? `Last fetched ${ago}` : "Never fetched";
};

/**
 * The bar over the repository: the branch you are on (which opens the others),
 * the view switch, and one sync button named after what it will do: pull what
 * the remote has, push what it hasn't, else look for news. Every sync action
 * is in the menu beside it.
 */
export const GitHeader: React.FC<GitHeaderProps> = ({
  status,
  branches,
  busy,
  primary,
  wide,
  views,
  onRefresh,
  onSync,
  onCheckout
}) => {
  const sync = nextSync(status);
  const isBusy = busy !== null;
  const syncing = busy === "fetch" || busy === "pull" || busy === "push" ? busy : null;
  const shown: SyncOp = syncing ?? sync.op;
  const fetched = fetchedLabel(status?.lastFetched ?? null);
  const variant = primary && sync.op !== "fetch" ? "default" : "secondary";

  return (
    <div className={cn(PANE_BAR, "gap-2 px-1.5")}>
      <BranchMenu status={status} branches={branches} busy={busy} onCheckout={onCheckout} />
      {wide && views}
      <div className="flex-1" />
      {wide && status?.upstream && (
        <span className="hidden truncate text-xs text-neutral-500 lg:block" title={`Tracking ${status.upstream}`}>
          {fetched}
        </span>
      )}
      <div className="flex shrink-0 items-center">
        <Button
          size="sm"
          variant={variant}
          disabled={isBusy}
          onClick={() => onSync(sync.op)}
          className="rounded-r-none pr-2 tabular-nums"
          aria-label={sync.label}
          title={SYNC_HELP(sync.op, status, fetched)}
        >
          {syncing ? <Loader2 size={14} className="animate-spin motion-reduce:animate-none" aria-hidden /> : SYNC_ICON[shown]}
          {syncing ? SYNC_BUSY[syncing] : sync.label}
        </Button>
        <AdaptiveMenu
          title="Sync"
          ariaLabel="Sync actions"
          align="right"
          width="w-72"
          focusOnOpen
          triggerClassName="rounded-l-none"
          trigger={
            <span
              title="All sync actions"
              className={cn(
                "flex h-7 w-6 items-center justify-center rounded-r-md transition-colors duration-150 coarse:h-10 coarse:w-10",
                variant === "default"
                  ? "bg-accent-solid text-accent-ink shadow-[inset_1px_0_0_rgb(255_255_255/0.22)] can-hover:hover:bg-accent-solid-hover"
                  : "bg-neutral-800 text-neutral-300 shadow-[inset_1px_0_0_rgb(var(--n-700))] can-hover:hover:bg-neutral-700"
              )}
            >
              <ChevronDown size={14} aria-hidden />
              <span className="sr-only">All sync actions</span>
            </span>
          }
        >
          {(["fetch", "pull", "push"] as const).map((op) => (
            <DropdownItem
              key={op}
              icon={SYNC_ICON[op]}
              aria-label={SYNC_NAME[op]}
              disabled={isBusy}
              onClick={() => onSync(op)}
              className="items-start [&>span:first-child]:mt-0.5"
            >
              <span className="block">{SYNC_NAME[op]}</span>
              <span className="block whitespace-normal text-xs text-neutral-400">{SYNC_HELP(op, status, fetched)}</span>
            </DropdownItem>
          ))}
          <DropdownSeparator />
          <DropdownItem icon={<RefreshCw size={14} />} aria-label="Refresh" onClick={onRefresh}>
            Read the folder again
          </DropdownItem>
          {status && !status.upstream && !status.detached && (
            <p className="px-2 pb-1.5 pt-1 text-pretty text-xs text-neutral-400">
              {status.branch ?? "This branch"} doesn't track a remote branch yet. Push it once from a terminal with{" "}
              <code className="font-mono text-neutral-300">git push -u</code> to link them.
            </p>
          )}
        </AdaptiveMenu>
      </div>
    </div>
  );
};

/** What each action does right now, in one line. */
function SYNC_HELP(op: SyncOp, status: GitStatusResponse | null, fetched: string): string {
  const upstream = status?.upstream ?? "the remote";
  if (op === "fetch") return `Look for new commits without touching your files. ${fetched}.`;
  if (op === "pull") {
    return status && status.behind > 0
      ? `Merge ${countOf(status.behind, "commit")} from ${upstream} into your branch.`
      : `Fetch, then merge what is new in ${upstream}.`;
  }
  return status && status.ahead > 0
    ? `Send ${countOf(status.ahead, "commit")} to ${upstream}.${status.behind > 0 ? " Pull first: it has commits you don't." : ""}`
    : `Send your commits to ${upstream}. Nothing is waiting.`;
}

/** Commits a branch has to push and to pull. */
const Divergence: React.FC<{ ahead: number; behind: number; upstream?: string | null }> = ({ ahead, behind, upstream }) =>
  ahead > 0 || behind > 0 ? (
    <span
      className="flex shrink-0 items-center gap-1.5 text-micro font-medium tabular-nums text-neutral-400"
      title={`${ahead} ahead, ${behind} behind ${upstream ?? "upstream"}`}
    >
      {ahead > 0 && (
        <span className="flex items-center">
          <ArrowUp size={11} aria-hidden />
          {ahead}
        </span>
      )}
      {behind > 0 && (
        <span className="flex items-center">
          <ArrowDown size={11} aria-hidden />
          {behind}
        </span>
      )}
    </span>
  ) : null;

const BranchMenu: React.FC<Pick<GitHeaderProps, "status" | "branches" | "busy" | "onCheckout">> = ({
  status,
  branches,
  busy,
  onCheckout
}) => {
  const [target, setTarget] = useState("");
  const switching = busy === "checkout";
  const label = status?.detached
    ? "detached HEAD"
    : status?.branch ?? branches?.current ?? (status === null && branches === null ? "Loading…" : "no branch");
  return (
    <AdaptiveMenu
      title="Switch branch"
      ariaLabel="Switch branch"
      align="left"
      width="w-80"
      role="dialog"
      triggerClassName="min-w-0"
      trigger={
        <span
          className={cn(
            "flex h-8 min-w-0 max-w-[18rem] items-center gap-2 rounded-lg px-2 text-ui font-medium text-neutral-100 coarse:h-10",
            "transition-colors duration-150 can-hover:hover:bg-neutral-800",
            busy !== null && "pointer-events-none",
            busy !== null && !switching && "opacity-60"
          )}
        >
          {switching ? (
            <Loader2 size={15} className="shrink-0 animate-spin text-neutral-400 motion-reduce:animate-none" aria-hidden />
          ) : (
            <GitBranch size={15} className="shrink-0 text-neutral-400" aria-hidden />
          )}
          <span className="truncate" title={label}>
            {switching ? `Switching to ${target}…` : label}
          </span>
          <ChevronsUpDown size={13} className="shrink-0 text-neutral-500" aria-hidden />
        </span>
      }
    >
      <BranchList
        status={status}
        branches={branches}
        busy={busy !== null}
        onCheckout={(name) => {
          setTarget(name);
          onCheckout(name);
        }}
      />
    </AdaptiveMenu>
  );
};

/** Mounted with the menu, so each opening starts unfiltered. */
const BranchList: React.FC<{
  status: GitStatusResponse | null;
  branches: GitBranchesResponse | null;
  busy: boolean;
  onCheckout: (branch: string) => void;
}> = ({ status, branches, busy, onCheckout }) => {
  const [filter, setFilter] = useState("");
  const needle = filter.trim().toLowerCase();
  const { locals, remotes } = useMemo(() => {
    const local = branches?.local ?? [];
    const names = new Set(local.map((branch) => branch.name));
    return {
      // Where you are first, the rest in git's order.
      locals: [...local].sort((a, b) => Number(b.current) - Number(a.current)),
      // What only the remote has: git makes a local branch of the same name from it.
      remotes: [...new Set((branches?.remote ?? []).map((name) => name.slice(name.indexOf("/") + 1)))].filter(
        (name) => name !== "HEAD" && !names.has(name)
      )
    };
  }, [branches]);
  const matches = (name: string) => name.toLowerCase().includes(needle);
  const shownLocals = locals.filter((branch) => matches(branch.name));
  const shownRemotes = remotes.filter(matches);
  const changes = status?.files.length ?? 0;

  return (
    <>
      {locals.length + remotes.length > FILTER_FROM && (
        <div className="relative mb-1">
          <Search size={13} aria-hidden className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-neutral-500" />
          <Input
            autoFocus
            aria-label="Find a branch"
            placeholder="Find a branch"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            className="pl-8"
          />
        </div>
      )}
      <div className="max-h-[min(20rem,50vh)] overflow-y-auto overscroll-contain">
        <DropdownLabel>Switch to</DropdownLabel>
        {shownLocals.length === 0 && shownRemotes.length === 0 && (
          <DropdownEmpty>{needle ? `No branch matches “${filter.trim()}”` : "No branches"}</DropdownEmpty>
        )}
        {shownLocals.map((branch: GitBranchInfo) => (
          <DropdownItem
            key={branch.name}
            icon={branch.current ? <Check size={14} className="text-accent" /> : <GitBranch size={14} />}
            onClick={() => onCheckout(branch.name)}
            disabled={branch.current || busy}
            aria-current={branch.current || undefined}
            className={cn(branch.current && "font-medium text-neutral-100 disabled:opacity-100")}
          >
            <span className="flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate" title={branch.name}>
                {branch.name}
              </span>
              <Divergence ahead={branch.ahead} behind={branch.behind} upstream={branch.upstream} />
            </span>
          </DropdownItem>
        ))}
        {shownRemotes.length > 0 && <DropdownLabel>Only on the remote</DropdownLabel>}
        {shownRemotes.map((name) => (
          <DropdownItem
            key={`remote:${name}`}
            icon={<Cloud size={14} />}
            title={`Make a local ${name} from the remote's and switch to it`}
            onClick={() => onCheckout(name)}
            disabled={busy}
          >
            {name}
          </DropdownItem>
        ))}
      </div>
      <div className="mt-1 space-y-1 border-t border-neutral-800 px-2 pb-1.5 pt-2 text-pretty text-xs text-neutral-400">
        <p>
          {changes > 0
            ? `Your ${countOf(changes, "uncommitted change")} come${changes === 1 ? "s" : ""} along. Git stops the switch if it would overwrite one.`
            : "The files on disk change to that branch's version."}
        </p>
        {status?.upstream && (
          <p className="text-neutral-500 [overflow-wrap:anywhere]">
            Tracking {status.upstream} · {fetchedLabel(status.lastFetched)}
          </p>
        )}
      </div>
    </>
  );
};
