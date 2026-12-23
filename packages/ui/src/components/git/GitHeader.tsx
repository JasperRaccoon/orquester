import React from "react";
import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  Download,
  GitBranch,
  Loader2,
  RefreshCw,
  Upload
} from "lucide-react";
import type { GitBranchesResponse, GitStatusResponse } from "@orquester/api";
import { cn } from "../../lib/cn";
import { AdaptiveMenu, Button, DropdownEmpty, DropdownItem, DropdownLabel, IconButton } from "../ui";
import { useElementWidth } from "../../hooks/use-element-width";

/** Below this the bar drops the repo name, the ahead/behind summary and the sync labels (a phone held sideways, a grid cell). */
const isNarrow = (width: number) => width < 560;

export interface GitHeaderProps {
  repoName: string;
  status: GitStatusResponse | null;
  branches: GitBranchesResponse | null;
  /** e.g. "fetch" | "pull" | "push" | "checkout" while in-flight. */
  busy: string | null;
  onRefresh: () => void;
  onFetch: () => void;
  onPull: () => void;
  onPush: () => void;
  onCheckout: (branch: string) => void;
  /** Shown after the branch switcher on a short (landscape phone) screen only: GitView's Changes|History control, so it costs no row of its own there. */
  shortSlot?: React.ReactNode;
}

/** Coarse "Last fetched …" label from an ISO timestamp (no external dep). */
const lastFetchedLabel = (iso: string | null): string => {
  if (!iso) {
    return "Never fetched";
  }
  const then = new Date(iso).getTime();
  if (Number.isNaN(then)) {
    return "Never fetched";
  }
  const mins = Math.round((Date.now() - then) / 60_000);
  if (mins < 1) {
    return "Last fetched just now";
  }
  if (mins < 60) {
    return `Last fetched ${mins}m ago`;
  }
  const hours = Math.round(mins / 60);
  if (hours < 24) {
    return `Last fetched ${hours}h ago`;
  }
  return `Last fetched ${Math.round(hours / 24)}d ago`;
};

/**
 * GitHub-Desktop-style repo header: repo name + current-branch dropdown on the
 * left, and a Fetch/Pull/Push cluster (with ahead/behind and last-fetched) plus
 * a manual refresh on the right. The primary sync action shifts to Pull when
 * behind, Push when ahead, otherwise Fetch.
 */
export const GitHeader: React.FC<GitHeaderProps> = ({
  repoName,
  status,
  branches,
  busy,
  onRefresh,
  onFetch,
  onPull,
  onPush,
  onCheckout,
  shortSlot
}) => {
  const ahead = status?.ahead ?? 0;
  const behind = status?.behind ?? 0;
  const branchLabel = status?.detached
    ? "detached HEAD"
    : status?.branch ?? branches?.current ?? (status === null && branches === null ? "Loading…" : "no branch");
  const locals = branches?.local ?? [];
  const isBusy = busy !== null;
  // Narrow by the bar's own width, not the viewport's: md+ panes can be narrow too.
  const [measure, narrowBar] = useElementWidth<HTMLDivElement, boolean>(isNarrow);
  const narrow = narrowBar ?? false;

  // Which sync action to emphasise (matches GitHub Desktop's single primary CTA).
  const primary = behind > 0 ? "pull" : ahead > 0 ? "push" : "fetch";
  const lastFetched = lastFetchedLabel(status?.lastFetched ?? null);
  // A spinning icon in place of the action's own while it runs: the label is
  // hidden on phones, so the icon is the only feedback there.
  const opIcon = (name: string, icon: React.ReactNode) =>
    busy === name ? <Loader2 size={13} className="animate-spin motion-reduce:animate-none" aria-hidden /> : icon;

  return (
    <div
      ref={measure}
      className="flex h-9 shrink-0 items-center gap-2 border-b border-neutral-800 px-2 coarse:h-12 coarse:gap-1.5 coarse:px-1.5"
    >
      {/* Repo name */}
      {!narrow && (
        <>
          <span
            className="hidden min-w-0 max-w-[12rem] shrink truncate text-xs font-medium text-neutral-300 sm:block"
            title={repoName}
          >
            {repoName}
          </span>
          <span className="hidden h-4 w-px shrink-0 bg-neutral-800 sm:block" />
        </>
      )}

      {/* Current-branch dropdown */}
      <AdaptiveMenu
        title="Switch branch"
        align="left"
        width="w-64"
        triggerClassName="min-w-0"
        trigger={
          <span
            className={cn(
              "flex h-7 min-w-0 max-w-[14rem] items-center gap-1.5 rounded-md px-2 text-sm text-neutral-200 coarse:h-10",
              "transition-colors hover:bg-neutral-800 hover:text-neutral-100",
              isBusy && "pointer-events-none opacity-50"
            )}
          >
            <GitBranch size={14} className="shrink-0 text-neutral-500" />
            <span className="truncate" title={branchLabel}>
              {branchLabel}
            </span>
            <ChevronDown size={13} className="shrink-0 text-neutral-500" />
          </span>
        }
      >
        <DropdownLabel>Branches</DropdownLabel>
        {locals.length === 0 && <DropdownEmpty>No branches</DropdownEmpty>}
        {locals.map((branch) => (
          <DropdownItem
            key={branch.name}
            icon={branch.current ? <Check size={14} /> : <GitBranch size={14} />}
            onClick={() => onCheckout(branch.name)}
            disabled={branch.current || isBusy}
          >
            {/* Per-branch divergence from its own upstream (%(upstream:track)),
                so you can see which branch needs a push before switching. */}
            <span className="flex items-center gap-1.5">
              <span className="min-w-0 flex-1 truncate" title={branch.name}>
                {branch.name}
              </span>
              {(branch.ahead > 0 || branch.behind > 0) && (
                <span
                  className="flex shrink-0 items-center gap-1 font-mono text-[10px] text-neutral-500"
                  title={`${branch.ahead} ahead, ${branch.behind} behind ${branch.upstream ?? "upstream"}`}
                >
                  {branch.ahead > 0 && (
                    <span className="flex items-center">
                      <ArrowUp size={10} />
                      {branch.ahead}
                    </span>
                  )}
                  {branch.behind > 0 && (
                    <span className="flex items-center">
                      <ArrowDown size={10} />
                      {branch.behind}
                    </span>
                  )}
                </span>
              )}
            </span>
          </DropdownItem>
        ))}
        {/* The Fetch button's tooltip, for screens that have no hover. */}
        {status?.upstream && (
          <p className="px-2 pb-1 pt-2 text-[11px] text-neutral-500 [overflow-wrap:anywhere]">
            Tracking {status.upstream}
            {ahead > 0 || behind > 0 ? ` · ${ahead} ahead, ${behind} behind` : ""} · {lastFetched}
          </p>
        )}
      </AdaptiveMenu>

      {shortSlot && <div className="hidden shrink-0 short:flex">{shortSlot}</div>}

      <div className="flex-1" />

      {/* Ahead/behind */}
      {!narrow && (ahead > 0 || behind > 0) && (
        <span className="hidden items-center gap-2 text-xs text-neutral-400 sm:flex" title={`${ahead} ahead, ${behind} behind`}>
          {ahead > 0 && (
            <span className="flex items-center gap-0.5">
              <ArrowUp size={12} />
              {ahead}
            </span>
          )}
          {behind > 0 && (
            <span className="flex items-center gap-0.5">
              <ArrowDown size={12} />
              {behind}
            </span>
          )}
        </span>
      )}

      {/* Fetch / Pull / Push cluster */}
      <div className="flex shrink-0 items-center">
        <Button
          size="sm"
          variant={primary === "fetch" ? "default" : "ghost"}
          disabled={isBusy}
          onClick={onFetch}
          className="rounded-r-none"
          aria-label="Fetch"
          title={lastFetched}
        >
          {opIcon("fetch", <Download size={13} />)}
          {!narrow && <span className="hidden sm:inline">{busy === "fetch" ? "Fetching…" : "Fetch"}</span>}
        </Button>
        <Button
          size="sm"
          variant={primary === "pull" ? "default" : "ghost"}
          disabled={isBusy}
          onClick={onPull}
          className="rounded-none border-x border-neutral-800"
          aria-label="Pull"
          title={behind > 0 ? `Pull ${behind} commit${behind === 1 ? "" : "s"}` : "Pull"}
        >
          {opIcon("pull", <ArrowDown size={13} />)}
          {!narrow && <span className="hidden sm:inline">{busy === "pull" ? "Pulling…" : "Pull"}</span>}
          {behind > 0 && <span className="text-neutral-500">{behind}</span>}
        </Button>
        <Button
          size="sm"
          variant={primary === "push" ? "default" : "ghost"}
          disabled={isBusy}
          onClick={onPush}
          className="rounded-l-none"
          aria-label="Push"
          title={ahead > 0 ? `Push ${ahead} commit${ahead === 1 ? "" : "s"}` : "Push"}
        >
          {opIcon("push", <Upload size={13} />)}
          {!narrow && <span className="hidden sm:inline">{busy === "push" ? "Pushing…" : "Push"}</span>}
          {ahead > 0 && <span className="text-neutral-500">{ahead}</span>}
        </Button>
      </div>

      <IconButton label="Refresh" onClick={onRefresh} disabled={isBusy}>
        <RefreshCw size={13} className={cn(busy === "checkout" && "animate-spin motion-reduce:animate-none")} />
      </IconButton>
    </div>
  );
};
