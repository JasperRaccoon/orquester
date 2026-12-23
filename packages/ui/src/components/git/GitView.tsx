import React, { useCallback, useEffect, useRef, useState } from "react";
import { AlertCircle, GitBranch, Info, X } from "lucide-react";
import type { GitBranchesResponse, GitStatusResponse } from "@orquester/api";
import { ApiError } from "../../lib/api-client";
import { EmptyState } from "../main/EmptyState";
import { IconButton, Segmented } from "../ui";
import { ChangesPanel } from "./ChangesPanel";
import { GitHeader } from "./GitHeader";
import { HistoryPanel } from "./HistoryPanel";
import type { SyncOp } from "./sync";
import { subscribeProjectGit, subscribeProjectGitNudge, type GitWatchState } from "./git-watch";
import { useApi } from "../../context/orquester-context";
import { usePollWhileActive } from "../../hooks";
import { useElementWidth } from "../../hooks/use-element-width";
import { useAppStore } from "../../store/app";

type SubTab = "changes" | "history";

/** Room for the branch, the view switch and the sync button in one bar. */
const fitsOneBar = (width: number) => width >= 600;

/**
 * How often to run a background `git fetch` while the Git tab is open. The 3s
 * status poll only re-reads LOCAL state; the "behind" count is measured against
 * the remote-tracking ref, which ONLY `git fetch` advances — so this interval is
 * what keeps ahead/behind from silently going stale until a manual Fetch. Kept
 * well above the status poll because it's a real network op, not a local read;
 * the focus/activate triggers cover the "just opened the tab" case, so this is
 * mostly the backstop for sitting on the tab watching.
 */
const AUTO_FETCH_INTERVAL_MS = 60_000;

/**
 * Status poll cadence. Once the daemon has actually pushed a
 * `project.git.changed` for this project there is nothing left for a fast poll
 * to discover, so it drops to a slow backstop (which still covers the window
 * between a dropped subscription and its reconnect). Note the trigger is a
 * RECEIVED push, not an open stream: a daemon too old to know `?project=`
 * accepts the stream and silently never pushes, and downgrading the poll on
 * that would leave the Git tab frozen for 30s at a time.
 */
const STATUS_POLL_MS = 3000;
const WATCHED_POLL_MS = 30_000;

/** Best human-readable message for a failed git op: daemon's message, else generic. */
const opErrorMessage = (error: unknown): string => {
  if (error instanceof ApiError && error.serverMessage) {
    return error.serverMessage;
  }
  return error instanceof Error && error.message ? error.message : "Git operation failed.";
};

/**
 * Root of the Git tab (GitHub-Desktop style). Owns the repo's status + branches
 * and a `historyVersion` ticket that drives the History panel's reloads. It
 * reconciles on mount, on window focus, on tab (re)activation, and after any
 * mutation, plus a 3s status/branches poll AND a slower background `git fetch`
 * while active so ahead/behind never goes stale without a manual Fetch (history
 * stays event-driven). Non-git directories render a plain "not a repository"
 * message; repos get the header (branch, Changes|History, sync), an error
 * banner for failed ops, and the active panel.
 */
export const GitView: React.FC<{ projectPath: string; active?: boolean }> = ({
  projectPath,
  active = true
}) => {
  const api = useApi();
  const [status, setStatus] = useState<GitStatusResponse | null>(null);
  const [branches, setBranches] = useState<GitBranchesResponse | null>(null);
  const [tab, setTab] = useState<SubTab>("changes");
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Bumped to make HistoryPanel reload its commit list — the log isn't part of
  // `status`, so a pull/commit would otherwise leave History stale (see reconcile).
  const [historyVersion, setHistoryVersion] = useState(0);

  const [measure, wideBar] = useElementWidth<HTMLDivElement, boolean>(fitsOneBar);
  const wide = wideBar ?? true;

  // Monotonic generation so overlapping polls apply in issue order: a slow tick's
  // response is ignored once a newer refresh has started (last-issued-wins).
  const pollGen = useRef(0);
  const refresh = useCallback(() => {
    const gen = ++pollGen.current;
    let cancelled = false;
    Promise.all([api.gitStatus(projectPath), api.gitBranches(projectPath)])
      .then(([s, b]) => {
        if (cancelled || gen !== pollGen.current) return;
        setStatus(s);
        setBranches(b);
      })
      .catch((error: unknown) => {
        // Leave the last good snapshot in place; a refused sign-in asks for a new one (and stops the poll).
        useAppStore.getState().credentialRefused(api, error);
      });
    return () => {
      cancelled = true;
    };
  }, [api, projectPath]);

  // One "everything changed" signal: re-read status/branches AND reload the
  // History commit list. Used after every mutation and on focus/activation.
  const reconcile = useCallback(() => {
    refresh();
    setHistoryVersion((v) => v + 1);
  }, [refresh]);

  // Background `git fetch` that advances the remote-tracking ref so ahead/behind
  // stays current without a manual Fetch. Deliberately NOT routed through runOp:
  // a periodic background fetch must stay silent (offline / no-auth is normal, so
  // no error banner) and must not flip the `busy` flag — that would flash the
  // Fetch button to "Fetching…" and disable the whole cluster every interval.
  // Guarded: skip when there's no upstream (nothing to be behind), while a manual
  // remote op (fetch/pull/push/checkout) is in flight (don't run a second git
  // remote process behind the user's back), when a background fetch is already
  // running, or — unless `force`d — when we fetched within the last interval,
  // which paces the periodic tick + focus trigger and throttles retries while
  // offline. Entering the tab passes `force` so it always refetches.
  const autoFetching = useRef(false);
  const lastAutoFetchAt = useRef(0);
  const autoFetch = useCallback(
    async (opts?: { force?: boolean }) => {
      if (autoFetching.current || busy !== null || !status?.upstream) return;
      // `force` skips only the interval throttle (entering the tab should always
      // fetch); the in-flight / busy / no-upstream guards above still apply.
      if (!opts?.force && Date.now() - lastAutoFetchAt.current < AUTO_FETCH_INTERVAL_MS) return;
      autoFetching.current = true;
      lastAutoFetchAt.current = Date.now();
      try {
        await api.gitFetch(projectPath);
        refresh(); // surface the new ahead/behind + last-fetched right away
      } catch {
        /* offline / no remote / auth prompt — keep the last good snapshot, stay quiet */
      } finally {
        autoFetching.current = false;
      }
    },
    [api, projectPath, busy, status?.upstream, refresh]
  );
  // Stable handle to the latest autoFetch so the entry/focus triggers below can
  // call it without listing it as a dep — otherwise its identity churn (it closes
  // over `busy`, which flips on every manual op) would re-fire those effects and,
  // for the forced entry fetch, fetch spuriously after each fetch/pull/push.
  const autoFetchRef = useRef(autoFetch);
  autoFetchRef.current = autoFetch;

  // Refresh on mount/project change and whenever the OS window regains focus.
  useEffect(() => {
    const cancel = refresh();
    const onFocus = () => {
      reconcile();
      void autoFetchRef.current();
    };
    window.addEventListener("focus", onFocus);
    return () => {
      cancel();
      window.removeEventListener("focus", onFocus);
    };
  }, [refresh, reconcile]);

  // Refresh when this tab becomes active again. An in-app tab switch doesn't
  // fire window focus, so fetching/committing elsewhere (e.g. a terminal) and
  // returning here would otherwise show stale ahead/behind + history. Skips the
  // initial mount (the effect above already loaded it).
  const wasActive = useRef(active);
  useEffect(() => {
    if (active && !wasActive.current) {
      reconcile();
    }
    wasActive.current = active;
  }, [active, reconcile]);

  // Drop a stale error when switching repos.
  useEffect(() => {
    setError(null);
  }, [projectPath]);

  // Server-pushed status. While this tab is active we hold a subscription to
  // one `/events?project=<path>` stream: that subscription is what makes the
  // daemon poll this project at all, and it only pushes when the status actually
  // changed — so an external commit / file save shows up in ~2s without this
  // client polling every 3s. The stream itself is SHARED (and its reconnect
  // backoff / give-up owned) by `subscribeProjectGit`, so a grid full of cells
  // costs one connection, not one per cell.
  //
  // A push means "something changed on disk", which includes the stash list and
  // the commit log, so it drives `reconcile` (not `refresh`) — otherwise a stash
  // taken in another client or a terminal never reaches this one's stash strip.
  const [watch, setWatch] = useState<GitWatchState>({ pushed: false, notice: null });
  const reconcileRef = useRef(reconcile);
  reconcileRef.current = reconcile;
  useEffect(() => {
    if (!active) return;
    setWatch({ pushed: false, notice: null });
    return subscribeProjectGit(api, projectPath, {
      onChange: () => reconcileRef.current(),
      onState: setWatch
    });
  }, [api, projectPath, active]);

  // An open chat tab's `thread.turn-diff-completed` means the agent just
  // finished writing files in this project (agent chat spec §7.7). The daemon's
  // own watcher will see it too, but only on its poll cadence and only while a
  // `/events?project=` stream is open — the chat stream already knows, so it
  // relays in-process rather than adding a bus event (§6.4).
  useEffect(() => {
    if (!active) return;
    return subscribeProjectGitNudge(projectPath, () => reconcileRef.current());
  }, [projectPath, active]);

  // Fetch whenever the user ENTERS the Git tab: on first load once we know the
  // branch has an upstream, and on every re-activation — the tab stays mounted
  // and just toggles `active`, so active going true IS the "opened the tab"
  // signal. Forced past the interval throttle so entering always pulls the latest
  // remote state, even if you were just here a moment ago. Called via the ref so
  // `busy` churn during a manual op can't trigger a spurious forced fetch.
  useEffect(() => {
    if (active && status?.upstream) void autoFetchRef.current({ force: true });
  }, [active, status?.upstream]);

  // Live-poll status + branches while the tab is open so the Changes list and
  // LOCAL ahead/behind (e.g. a commit made in a terminal) stay fresh without a
  // manual refresh. Polls `refresh` (not `reconcile`) on purpose: history stays
  // event-driven via the focus/activate/mutation reconcile calls, so we don't
  // re-run git log every 3s.
  usePollWhileActive(active, refresh, watch.pushed ? WATCHED_POLL_MS : STATUS_POLL_MS);

  // …and a slower background `git fetch` on its own cadence so the REMOTE side of
  // ahead/behind stays current too. This is the actual fix for "the Git tab goes
  // stale until I click Fetch": the status poll above only reads local state, so
  // without this nothing ever advances the remote-tracking ref while you sit on
  // the tab.
  usePollWhileActive(active, autoFetch, AUTO_FETCH_INTERVAL_MS);

  // Run a remote/branch op behind a busy flag, then reconcile. A failure is
  // shown in a dismissible banner rather than swallowed (a failed fetch/push
  // used to look like a silent no-op).
  const runOp = useCallback(
    async (name: string, op: () => Promise<unknown>) => {
      setBusy(name);
      setError(null);
      try {
        await op();
      } catch (err) {
        setError(opErrorMessage(err));
      } finally {
        setBusy(null);
        // A manual fetch/pull just hit the remote, so reset the auto-fetch clock
        // (simply true — we just fetched) to keep the periodic poll from
        // re-fetching seconds later. Push/checkout don't fetch, so they leave it.
        if (name === "fetch" || name === "pull") {
          lastAutoFetchAt.current = Date.now();
        }
        reconcile();
      }
    },
    [reconcile]
  );

  const sync = useCallback(
    (op: SyncOp) => {
      const run = { fetch: () => api.gitFetch(projectPath), pull: () => api.gitPull(projectPath), push: () => api.gitPush(projectPath) };
      void runOp(op, run[op]);
    },
    [api, projectPath, runOp]
  );
  const onPanelError = useCallback((err: unknown) => setError(opErrorMessage(err)), []);

  if (status && !status.isRepo) {
    return (
      <EmptyState
        icon={<GitBranch size={28} strokeWidth={1.5} />}
        title="Not a git repository"
        description="This project's folder has no git history. Run git init in a terminal here and its changes show up."
      />
    );
  }

  const changed = status?.files.length ?? 0;
  const views = (
    <Segmented<SubTab>
      label="Git view"
      size="sm"
      fill={!wide}
      value={tab}
      onChange={setTab}
      options={[
        { value: "changes", label: changed > 0 ? `Changes ${changed.toLocaleString()}` : "Changes" },
        { value: "history", label: "History" }
      ]}
    />
  );

  return (
    <div ref={measure} data-git-view="" className="flex h-full min-h-0 flex-col">
      <GitHeader
        status={status}
        branches={branches}
        busy={busy}
        // On Changes the commit box (or the clean tree's own button) is the next step.
        primary={tab === "history"}
        wide={wide}
        views={views}
        onRefresh={reconcile}
        onSync={sync}
        onCheckout={(branch) => void runOp("checkout", () => api.gitCheckout(projectPath, branch))}
      />
      {!wide && <div className="shrink-0 px-2 pb-2">{views}</div>}

      {error && (
        <div
          role="alert"
          className="mx-2 mb-2 flex max-h-40 shrink-0 animate-rise items-start gap-2 overflow-y-auto rounded-lg bg-danger-soft/40 py-1.5 pl-3 pr-1.5 text-xs text-danger-300 motion-reduce:animate-none"
        >
          <AlertCircle size={14} className="mt-[5px] shrink-0 coarse:mt-3" aria-hidden />
          <span className="min-w-0 flex-1 self-center whitespace-pre-wrap font-mono leading-relaxed [overflow-wrap:anywhere]">
            {error}
          </span>
          <IconButton
            label="Dismiss error"
            title="Dismiss"
            onClick={() => setError(null)}
            className="text-danger-300 can-hover:enabled:hover:bg-danger-500/15 can-hover:enabled:hover:text-danger-200"
          >
            <X size={14} />
          </IconButton>
        </div>
      )}

      {/* Live-update notice: the push subscription gave up (a 4xx, or repeated
          failures). Muted on purpose — the periodic refresh still works, so this
          is information, not an error. */}
      {watch.notice && (
        <p className="flex shrink-0 items-center gap-1.5 px-4 pb-2 text-xs text-neutral-400">
          <Info size={13} className="shrink-0" aria-hidden />
          {watch.notice}
        </p>
      )}

      {tab === "changes" ? (
        <ChangesPanel
          projectPath={projectPath}
          status={status}
          onChanged={reconcile}
          reloadToken={historyVersion}
          onError={onPanelError}
          syncing={busy}
          onSync={sync}
        />
      ) : (
        <HistoryPanel projectPath={projectPath} status={status} branches={branches} reloadToken={historyVersion} />
      )}
    </div>
  );
};
