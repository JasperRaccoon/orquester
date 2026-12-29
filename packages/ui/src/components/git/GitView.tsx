import React, { useCallback, useEffect, useRef, useState } from "react";
import { GitBranch, Info } from "lucide-react";
import type { GitBranchesResponse, GitStatusResponse } from "@orquester/api";
import { errorText } from "../../lib/error-text";
import { EmptyState } from "../main/EmptyState";
import { Segmented } from "../ui";
import { ChangesPanel } from "./ChangesPanel";
import { GitHeader } from "./GitHeader";
import { GitProblemBanner } from "./GitProblemBanner";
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
 * How often to `git fetch` in the background while the tab is open: only a fetch
 * moves the remote-tracking ref that `behind` is counted against. Slower than
 * the status poll because it is a network call.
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

/**
 * A request unanswered for this long is taken for lost (a connection that died without an
 * error), so the next poll asks again. Longer than the 60 s the daemon gives a `git fetch`.
 */
const LOST_AFTER_MS = 90_000;
const isLost = (startedAt: number) => Date.now() - startedAt >= LOST_AFTER_MS;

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
  // Bumped by the poll that stands in for the daemon's push: `status` does not
  // tell that a listed file was written again, so Changes re-reads what it shows.
  const [polledVersion, setPolledVersion] = useState(0);

  const [measure, wideBar] = useElementWidth<HTMLDivElement, boolean>(fitsOneBar);
  const wide = wideBar ?? true;

  // Monotonic generation so overlapping polls apply in issue order: a slow tick's
  // response is ignored once a newer refresh has started (last-issued-wins).
  const pollGen = useRef(0);
  // The last generation that was answered: behind `pollGen` while a read is in flight.
  const answeredGen = useRef(0);
  const refreshedAt = useRef(0);
  const refresh = useCallback(() => {
    const gen = ++pollGen.current;
    refreshedAt.current = Date.now();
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
      })
      .finally(() => {
        answeredGen.current = Math.max(answeredGen.current, gen);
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

  // Background `git fetch`. Not through runOp: being offline or signed out is
  // normal here, so no error banner, and `busy` would flash the Fetch button and
  // disable the bar every interval. The interval also throttles retries while offline.
  const autoFetching = useRef<{ startedAt: number } | null>(null);
  const lastAutoFetchAt = useRef(0);
  const autoFetch = useCallback(
    async (opts?: { force?: boolean }) => {
      if (busy !== null || !status?.upstream) return;
      if (autoFetching.current && !isLost(autoFetching.current.startedAt)) return;
      // `force` skips only the interval throttle (entering the tab should always
      // fetch); the in-flight / busy / no-upstream guards above still apply.
      if (!opts?.force && Date.now() - lastAutoFetchAt.current < AUTO_FETCH_INTERVAL_MS) return;
      const fetching = { startedAt: Date.now() };
      autoFetching.current = fetching;
      lastAutoFetchAt.current = fetching.startedAt;
      try {
        await api.gitFetch(projectPath);
        refresh(); // surface the new ahead/behind + last-fetched right away
      } catch {
        /* offline / no remote / auth prompt — keep the last good snapshot, stay quiet */
      } finally {
        if (autoFetching.current === fetching) autoFetching.current = null;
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

  // Server-pushed status. While this tab is active we hold a subscription to
  // one `/events?project=<path>` stream: that subscription is what makes the
  // daemon poll this project at all, and it only pushes when the status or a
  // listed file's content changed — so an external commit / file save shows up in
  // ~2s without this client polling every 3s. The stream itself is SHARED (and
  // its reconnect backoff / give-up owned) by `subscribeProjectGit`, so a grid
  // full of cells costs one connection, not one per cell.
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

  // An open chat relays that its agent finished writing files, sooner than the
  // daemon's watcher sees it.
  useEffect(() => {
    if (!active) return;
    return subscribeProjectGitNudge(projectPath, () => reconcileRef.current());
  }, [projectPath, active]);

  // Entering the tab always fetches: on first load once there is an upstream,
  // and on every re-activation (the tab stays mounted).
  useEffect(() => {
    if (active && status?.upstream) void autoFetchRef.current({ force: true });
  }, [active, status?.upstream]);

  // The reads of the Changes panel in flight.
  const panelReads = useRef(new Set<{ startedAt: number }>());
  const startRead = useCallback(() => {
    const read = { startedAt: Date.now() };
    panelReads.current.add(read);
    return () => void panelReads.current.delete(read);
  }, []);

  // Live-poll status + branches while the tab is open so the Changes list and
  // LOCAL ahead/behind (e.g. a commit made in a terminal) stay fresh without a
  // manual refresh. Polls `refresh` (not `reconcile`) on purpose: history stays
  // event-driven via the focus/activate/mutation reconcile calls, so we don't
  // re-run git log every 3s.
  // A read slower than the interval is waited for: superseded on every tick, it
  // would never be shown.
  const poll = () => {
    if (answeredGen.current === pollGen.current || isLost(refreshedAt.current)) refresh();
    const reading = [...panelReads.current].some((read) => !isLost(read.startedAt));
    if (watch.notice && !reading) setPolledVersion((version) => version + 1);
  };
  usePollWhileActive(active, poll, watch.pushed ? WATCHED_POLL_MS : STATUS_POLL_MS);

  // And the remote side, see AUTO_FETCH_INTERVAL_MS.
  usePollWhileActive(active, autoFetch, AUTO_FETCH_INTERVAL_MS);

  // Run a remote or branch op behind the busy flag, show a failure in the banner,
  // then reconcile.
  const runOp = useCallback(
    async (name: string, op: () => Promise<unknown>) => {
      setBusy(name);
      setError(null);
      try {
        await op();
      } catch (err) {
        setError(errorText(err, "Git operation failed."));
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
  const onPanelError = useCallback((err: unknown) => setError(errorText(err, "Git operation failed.")), []);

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
        <GitProblemBanner key={error} message={error} busy={busy !== null} onSync={sync} onDismiss={() => setError(null)} />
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
          reloadToken={historyVersion + polledVersion}
          startRead={startRead}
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
