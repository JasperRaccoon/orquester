import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, ArrowUp, Check, Cloud, Copy, GitBranch, GitCommitHorizontal, RotateCw, Tag } from "lucide-react";
import type { GitBranchesResponse, GitCommitDetail, GitCommitFile, GitLogEntry, GitStatusResponse } from "@orquester/api";
import { cn } from "../../lib/cn";
import { copyText } from "../../lib/clipboard";
import { relativeTime } from "../../lib/relative-time";
import { PANE_BAR, PANE_BAR_LINE } from "../files/pane-bar";
import { EmptyState } from "../main/EmptyState";
import { Badge, Button, IconButton, ResizeHandle, SkeletonRows } from "../ui";
import { ChangeKindSplit } from "./ChangeKindSplit";
import { DiffNote, DiffView } from "./DiffView";
import { FILE_ROW, FileLabel, PathLabel, onRowKeyDown } from "./FileStatusList";
import { layoutGraph, laneColor, type GraphRow, type GraphSegment } from "./graph";
import { LineCounts, StatusMark } from "./StatusMark";
import { commitRefs, unpushedCommits, type CommitRef } from "./sync";
import { useApi } from "../../context/orquester-context";
import { useIsDesktop } from "../../hooks";
import { useElementWidth } from "../../hooks/use-element-width";
import { useAppStore, usePaneSizes } from "../../store/app";
import { PANE_DEFAULTS, PANE_FLEX_RESERVE, clampPaneWidth } from "../../lib/panel-sizes";

const PAGE = 50;

/** Room the panel needs for the commit and file lists beside a readable diff. */
const fitsThreePanes = (width: number) => width >= 760;

/** Graph gutter geometry: lane pitch, dot radius, and the row-local SVG's Y space. */
const LANE_W = 14;
const DOT_R = 4;
const STROKE = 2;
const ROW_UNITS = 40;
/**
 * Lane cap. The log is HEAD-only, so real repos sit at one to three lanes; the
 * cap just stops a pathological merge fan from squeezing the commit text out of
 * a narrow pane. Overflowing lanes collapse onto the last column rather than
 * vanishing, so no line is left dangling.
 */
const MAX_LANES = 6;

interface HistoryPanelProps {
  projectPath: string;
  /** Names the refs on the commits, and tells which ones are not pushed yet. */
  status: GitStatusResponse | null;
  branches: GitBranchesResponse | null;
  /**
   * Bumped by GitView after anything that can change the commit graph (pull,
   * commit, checkout, fetch) and on tab activation / window focus. A change
   * reloads the commit list in place. Without it the log only ever loaded once
   * on mount, so freshly pulled commits stayed hidden until the Git tab was
   * closed and reopened (which remounts this panel).
   */
  reloadToken?: number;
}

/**
 * The History sub-tab (GitHub-Desktop style): a paginated commit list on the
 * left, the selected commit's changed files in the middle, and the selected
 * file's diff on the right. Responsive: on narrow screens it's a three-stage
 * master/detail (commits → files → diff, each with a back button).
 */
export const HistoryPanel: React.FC<HistoryPanelProps> = ({ projectPath, status, branches, reloadToken = 0 }) => {
  const api = useApi();
  const isDesktop = useIsDesktop();
  // Commits, files and diff side by side only when the panel has room for all
  // three; narrower (a tablet, a phone held sideways, a grid cell) it is the
  // phone's commits → files → diff stack.
  const [measureRow, roomy] = useElementWidth<HTMLDivElement, boolean>(fitsThreePanes);
  const split = roomy ?? isDesktop;
  const setPaneSize = useAppStore((s) => s.setPaneSize);
  const resetPaneSize = useAppStore((s) => s.resetPaneSize);
  const paneSizes = usePaneSizes();
  const commitsWidth = paneSizes.gitHistoryCommits ?? PANE_DEFAULTS.gitHistoryCommits;
  const filesWidth = paneSizes.gitHistoryFiles ?? PANE_DEFAULTS.gitHistoryFiles;
  // The outer flex row (commit list + right area) and the nested row (files list
  // + diff). Each seam clamps against its own container's live width so both the
  // right area and the diff keep a usable floor.
  const outerRowRef = useRef<HTMLDivElement | null>(null);
  const setOuterRowRef = useCallback(
    (node: HTMLDivElement | null) => {
      outerRowRef.current = node;
      measureRow(node);
    },
    [measureRow]
  );
  const filesRowRef = useRef<HTMLDivElement>(null);
  const [commits, setCommits] = useState<GitLogEntry[]>([]);
  const [loadingLog, setLoadingLog] = useState(true);
  const [logError, setLogError] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [done, setDone] = useState(false);

  // Lane layout for the graph gutter. `parents` is what makes it a DAG rather
  // than a list; a daemon too old to send it yields no graph at all (rather
  // than a column of disconnected dots), so the list looks exactly as before.
  const graph = useMemo(() => layoutGraph(commits), [commits]);
  const showGraph = useMemo(() => commits.some((c) => (c.parents?.length ?? 0) > 0), [commits]);

  const unpushed = useMemo(() => unpushedCommits(commits, status), [commits, status]);

  const [selectedSha, setSelectedSha] = useState<string | null>(null);
  const [detail, setDetail] = useState<GitCommitDetail | null>(null);
  const [detailFailed, setDetailFailed] = useState(false);
  const [detailRetry, setDetailRetry] = useState(0);

  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  // Kept with what it belongs to, so an answer that arrives late never shows under another file.
  const [shown, setShown] = useState<{ key: string; diff: string; binary: boolean } | null>(null);

  // Commit-wide +/- totals, summed from the per-file numstat the daemon already
  // returns. Binary files report 0/0, so this equals git's own shortstat.
  const totals = useMemo(() => {
    let additions = 0;
    let deletions = 0;
    for (const f of detail?.files ?? []) {
      additions += f.additions;
      deletions += f.deletions;
    }
    return { additions, deletions };
  }, [detail]);

  // Clear the selection when the repo (project) changes — but NOT on a plain
  // reload, so a pull/commit/refresh keeps whatever commit the user was viewing.
  useEffect(() => {
    setSelectedSha(null);
    setDetail(null);
    setSelectedFile(null);
    setShown(null);
  }, [projectPath]);

  // (Re)load the first page of commits: on mount, on repo change, and whenever
  // GitView bumps `reloadToken` (after a pull/commit/fetch/checkout, or on tab
  // activation / window focus). The list is refreshed in place — existing rows
  // stay visible while reloading, so there's no flash on a routine refresh.
  useEffect(() => {
    setDone(false);
    setLoadingLog(true);
    let active = true;
    api
      .gitLog(projectPath, { limit: PAGE })
      .then((entries) => {
        if (!active) return;
        setCommits(entries);
        setLogError(false);
        setDone(entries.length < PAGE);
      })
      .catch(() => {
        if (!active) return;
        setCommits([]);
        setLogError(true);
      })
      .finally(() => active && setLoadingLog(false));
    return () => {
      active = false;
    };
  }, [api, projectPath, reloadToken]);

  const loadMore = useCallback(async () => {
    if (loadingMore || done) {
      return;
    }
    setLoadingMore(true);
    try {
      const next = await api.gitLog(projectPath, { skip: commits.length, limit: PAGE });
      setCommits((prev) => [...prev, ...next]);
      if (next.length < PAGE) {
        setDone(true);
      }
    } catch {
      /* keep what we have */
    } finally {
      setLoadingMore(false);
    }
  }, [api, projectPath, commits.length, loadingMore, done]);

  const selectCommit = useCallback((sha: string) => {
    setSelectedSha(sha);
    setSelectedFile(null);
  }, []);

  // Side by side, the newest commit opens by itself: the panes beside the list
  // exist to be read. In the one-pane stack that would skip the list. `roomy`,
  // not `split`: wait for the measured width.
  useEffect(() => {
    if (roomy === true && selectedSha === null && commits[0]) selectCommit(commits[0].sha);
  }, [roomy, selectedSha, commits, selectCommit]);

  useEffect(() => {
    setDetail(null);
    setDetailFailed(false);
    if (!selectedSha) return;
    let active = true;
    api
      .gitCommitDetail(projectPath, selectedSha)
      .then((read) => active && setDetail(read))
      .catch(() => active && setDetailFailed(true));
    return () => {
      active = false;
    };
  }, [api, projectPath, selectedSha, detailRetry]);

  // Desktop's 3-pane auto-opens the first readable file so the diff pane isn't empty. On
  // mobile that would skip the commit's file list (a master stage), so there the
  // user taps a file to see its diff.
  useEffect(() => {
    const first = detail?.files.find((entry) => !entry.binary) ?? detail?.files[0];
    if (split && first) setSelectedFile((current) => current ?? first.path);
  }, [split, detail]);

  const file = detail?.files.find((entry) => entry.path === selectedFile);
  const diffKey = detail && file ? `${detail.sha}:${file.path}` : null;
  useEffect(() => {
    if (!detail || !file || !diffKey) return;
    if (file.binary) {
      setShown({ key: diffKey, diff: "", binary: true });
      return;
    }
    let active = true;
    api
      .gitDiff(projectPath, file.path, { commit: detail.sha })
      .then((res) => active && setShown({ key: diffKey, diff: res.diff, binary: res.binary }))
      .catch(() => active && setShown({ key: diffKey, diff: "", binary: false }));
    return () => {
      active = false;
    };
  }, [api, projectPath, diffKey]);

  if (!loadingLog && !logError && commits.length === 0) {
    return (
      <div className="min-h-0 flex-1">
        <EmptyState
          icon={<GitCommitHorizontal size={28} strokeWidth={1.5} />}
          title="No commits yet"
          description="Your first commit shows up here. Tick files in Changes, write a summary and commit."
        />
      </div>
    );
  }

  const refs = commitRefs(commits.find((commit) => commit.sha === selectedSha)?.refs ?? [], branches);

  return (
    <div ref={setOuterRowRef} className="flex min-h-0 flex-1 border-t border-neutral-800/80">
      {/* Commit list (full width on mobile until a commit is picked). Keeps its
          border-box border-r; the zero-footprint ResizeHandle seam below paints
          only on hover/drag. */}
      <div
        className={cn(
          "min-h-0 flex-col",
          split ? "flex shrink-0 border-r border-neutral-800/80" : selectedSha ? "hidden" : "flex w-full"
        )}
        // Inline style beats the mobile w-full class, so gate it to desktop. The
        // maxWidth guard keeps the right area (and divider) reachable on a narrow row.
        style={
          split
            ? { width: commitsWidth, maxWidth: `calc(100% - ${PANE_FLEX_RESERVE}px)` }
            : undefined
        }
      >
        <div data-rows="" aria-busy={loadingLog} className="min-h-0 flex-1 overflow-auto py-1.5">
          {loadingLog && commits.length === 0 ? (
            <SkeletonRows rows={8} label="Loading history" className="px-2" />
          ) : logError ? (
            <p role="alert" className="px-4 py-2 text-ui text-danger">
              Could not read the commit history. It is retried when you come back to this tab.
            </p>
          ) : (
            <>
              {graph.rows.map((row) => (
                <CommitRow
                  key={row.commit.sha}
                  row={row}
                  graph={showGraph ? graph.maxLanes : 0}
                  refs={commitRefs(row.commit.refs, branches)}
                  unpushed={unpushed.has(row.commit.sha)}
                  upstream={status?.upstream ?? null}
                  active={row.commit.sha === selectedSha}
                  onSelect={() => selectCommit(row.commit.sha)}
                />
              ))}
              {!done && (
                <div className="px-2 py-2">
                  <Button
                    size="sm"
                    variant="secondary"
                    className="w-full"
                    disabled={loadingMore}
                    onClick={() => void loadMore()}
                  >
                    {loadingMore ? "Loading…" : "Load older commits"}
                  </Button>
                </div>
              )}
            </>
          )}
        </div>
      </div>

      {/* Draggable seam between the commit list and the right area (desktop only). */}
      <ResizeHandle
        orientation="vertical"
        className={split ? undefined : "hidden"}
        aria-label="Resize commit list"
        disabled={!split}
        getCurrent={() =>
          useAppStore.getState().paneSizesByProject[projectPath]?.gitHistoryCommits ??
          PANE_DEFAULTS.gitHistoryCommits
        }
        clamp={(px) => clampPaneWidth(px, outerRowRef.current)}
        onResize={(px) => setPaneSize(projectPath, "gitHistoryCommits", px, false)}
        onCommit={(px) => setPaneSize(projectPath, "gitHistoryCommits", px)}
        onReset={() => resetPaneSize(projectPath, "gitHistoryCommits")}
      />

      {/* Right area: commit-detail band above the files + diff row */}
      <div
        className={cn(
          "min-h-0 min-w-0 flex-1 flex-col",
          split || selectedSha ? "flex" : "hidden"
        )}
      >
        {/* Commit-detail band: full title, scrollable description, meta + totals.
            Hidden on the mobile diff stage so the diff gets the full screen. */}
        {detail && (
          <div
            className={cn(
              "max-h-[45%] shrink-0 space-y-1.5 overflow-y-auto border-b border-neutral-800/80 px-4 py-3 short:space-y-1 short:py-2",
              selectedFile && !split ? "hidden" : "block"
            )}
          >
            <div className="flex items-start gap-1.5">
              {!split && (
                <IconButton label="Back to history" onClick={() => setSelectedSha(null)} className="-ml-2 -mt-0.5 coarse:-mt-2">
                  <ArrowLeft size={16} />
                </IconButton>
              )}
              <p className="min-w-0 flex-1 whitespace-pre-wrap text-pretty text-read font-medium text-neutral-50 [overflow-wrap:anywhere]">
                {detail.subject}
              </p>
            </div>
            {detail.body.trim() && (
              <p className="max-h-36 max-w-[72ch] overflow-auto whitespace-pre-wrap text-ui text-neutral-300 [overflow-wrap:anywhere] short:max-h-16">
                {detail.body.trim()}
              </p>
            )}
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 pt-0.5 text-xs text-neutral-400">
              <span className="flex min-w-0 max-w-full items-center gap-1.5">
                <span
                  className="min-w-0 truncate text-neutral-300"
                  title={detail.authorEmail ? `${detail.authorName} <${detail.authorEmail}>` : detail.authorName}
                >
                  {detail.authorName}
                </span>
                <span className="shrink-0" title={new Date(detail.date).toLocaleString()}>
                  {relativeTime(detail.date)}
                </span>
              </span>
              <CopyHashButton key={detail.sha} sha={detail.sha} shortSha={detail.shortSha} />
              <LineCounts additions={totals.additions} deletions={totals.deletions} />
              <ChangeKindSplit files={detail.files} />
              {refs.map((ref) => (
                <RefBadge key={ref.name} commitRef={ref} />
              ))}
            </div>
          </div>
        )}

        {/* Files list + diff */}
        <div ref={filesRowRef} className="flex min-h-0 flex-1">
          {/* Commit's changed files (mobile: shown once a commit is picked, until
              a file is). Keeps its border-box border-r; the zero-footprint
              ResizeHandle seam below paints only on hover/drag. */}
          <div
            className={cn(
              "min-h-0 flex-col",
              split ? "flex shrink-0 border-r border-neutral-800/80" : selectedSha && !selectedFile ? "flex w-full" : "hidden"
            )}
            // Inline style beats the mobile w-full class, so gate it to desktop. The
            // maxWidth guard keeps the diff pane (and divider) reachable on a narrow row.
            style={
              split
                ? { width: filesWidth, maxWidth: `calc(100% - ${PANE_FLEX_RESERVE}px)` }
                : undefined
            }
          >
            <div className={cn(PANE_BAR, "gap-1.5 px-4", !detail && !split && "pl-1")}>
              {/* While the commit is read its own band, which carries Back, is not there yet. */}
              {!split && !detail && (
                <IconButton label="Back to history" onClick={() => setSelectedSha(null)}>
                  <ArrowLeft size={16} />
                </IconButton>
              )}
              <span className="min-w-0 truncate text-xs font-medium tabular-nums text-neutral-400">
                {detail ? `${detail.files.length} changed ${detail.files.length === 1 ? "file" : "files"}` : "Files"}
              </span>
            </div>
            <div data-rows="" className="min-h-0 flex-1 overflow-auto px-1.5 pb-2">
              {detailFailed ? (
                <div role="alert" className="space-y-2 px-2.5 py-1">
                  <p className="text-ui text-neutral-300">Could not read this commit.</p>
                  <Button size="sm" variant="secondary" onClick={() => setDetailRetry((n) => n + 1)}>
                    <RotateCw size={13} aria-hidden /> Try again
                  </Button>
                </div>
              ) : !detail ? (
                <SkeletonRows rows={3} icon={false} label="Loading commit" />
              ) : detail.files.length === 0 ? (
                <p className="px-2.5 py-1 text-ui text-neutral-400">
                  {(commits.find((commit) => commit.sha === detail.sha)?.parents?.length ?? 0) > 1
                    ? "A merge with no changes of its own."
                    : "No files changed."}
                </p>
              ) : (
                detail.files.map((entry) => (
                  <CommitFileRow
                    key={entry.path}
                    file={entry}
                    active={entry.path === selectedFile}
                    onSelect={() => setSelectedFile(entry.path)}
                  />
                ))
              )}
            </div>
          </div>

          {/* Draggable seam between the files list and the diff (desktop only). */}
          <ResizeHandle
            orientation="vertical"
            className={split ? undefined : "hidden"}
            aria-label="Resize changed-files list"
            disabled={!split}
            getCurrent={() =>
              useAppStore.getState().paneSizesByProject[projectPath]?.gitHistoryFiles ??
              PANE_DEFAULTS.gitHistoryFiles
            }
            clamp={(px) => clampPaneWidth(px, filesRowRef.current)}
            onResize={(px) => setPaneSize(projectPath, "gitHistoryFiles", px, false)}
            onCommit={(px) => setPaneSize(projectPath, "gitHistoryFiles", px)}
            onReset={() => resetPaneSize(projectPath, "gitHistoryFiles")}
          />

          {/* Diff pane (full width on mobile when a file is selected) */}
          <div className={cn("min-w-0 flex-1 flex-col", split || selectedFile ? "flex" : "hidden")}>
            {selectedFile ? (
              <>
                <div className={cn(PANE_BAR, PANE_BAR_LINE, "gap-2 pr-3", split ? "pl-3" : "pl-1")}>
                  {!split && (
                    <IconButton label="Back to files" onClick={() => setSelectedFile(null)}>
                      <ArrowLeft size={16} />
                    </IconButton>
                  )}
                  {file && <StatusMark status={file.status} />}
                  <PathLabel path={selectedFile} className="flex-1 text-ui" nameClassName="font-medium text-neutral-100" />
                  {file && <LineCounts additions={file.additions} deletions={file.deletions} />}
                </div>
                <DiffView
                  diff={shown?.diff ?? ""}
                  path={selectedFile}
                  binary={shown?.binary}
                  loading={shown?.key !== diffKey}
                  emptyLabel={file?.status === "renamed" ? "Renamed, its lines are the same" : undefined}
                />
              </>
            ) : (
              detail && detail.files.length > 0 && <DiffNote title="Pick a file to read what changed" />
            )}
          </div>
        </div>
      </div>
    </div>
  );
};

/** The commit's hash, which copies itself in full. */
const CopyHashButton: React.FC<{ sha: string; shortSha: string }> = ({ sha, shortSha }) => {
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      aria-label="Copy commit hash"
      title="Copy commit hash"
      onClick={() => {
        void copyText(sha).then((ok) => {
          if (!ok) return;
          setCopied(true);
          window.setTimeout(() => setCopied(false), 1200);
        });
      }}
      className={cn(
        "-mx-1 flex h-5 shrink-0 items-center gap-1 rounded px-1 font-mono text-neutral-400 transition-colors duration-150 coarse:-my-2.5 coarse:h-10",
        "can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
      )}
    >
      {shortSha}
      {copied ? <Check size={12} className="text-ok" aria-hidden /> : <Copy size={12} aria-hidden />}
      <span className="sr-only" aria-live="polite">
        {copied ? "Copied" : ""}
      </span>
    </button>
  );
};

const REF: Record<CommitRef["kind"], { icon: React.ReactNode; label: string; className?: string }> = {
  current: { icon: <GitBranch size={11} aria-hidden />, label: "The branch you are on", className: "bg-neutral-700 text-neutral-50" },
  branch: { icon: <GitBranch size={11} aria-hidden />, label: "Branch" },
  remote: { icon: <Cloud size={11} aria-hidden />, label: "Where the remote is" },
  tag: { icon: <Tag size={10} aria-hidden />, label: "Tag" }
};

/** A name that points at a commit: a branch, the remote's copy of one, or a tag. */
const RefBadge: React.FC<{ commitRef: CommitRef }> = ({ commitRef: { name, kind } }) => (
  <Badge icon={REF[kind].icon} title={`${REF[kind].label}: ${name}`} className={cn("min-w-0 max-w-full shrink", REF[kind].className)}>
    <span className="truncate">{name}</span>
  </Badge>
);

/**
 * One row's graph gutter: the lanes passing through it, this commit's in/out
 * edges, and its dot.
 *
 * Rows here are text-sized (a commit with ref badges is taller than one
 * without), so the lane art is authored in a fixed {@link ROW_UNITS}-tall space
 * and stretched vertically to whatever the row turned out to be — the viewBox
 * keeps X at 1:1, and `vector-effect` keeps the stroke weight even. Dots ride a
 * second, unstretched overlay so that scaling can't turn them into ellipses.
 */
const GraphCell: React.FC<{ row: GraphRow<GitLogEntry>; lanes: number; head: boolean }> = ({ row, lanes, head }) => {
  const laneCount = Math.min(Math.max(1, lanes), MAX_LANES);
  const width = laneCount * LANE_W;
  const cx = (col: number) => Math.min(col, laneCount - 1) * LANE_W + LANE_W / 2;
  const mid = ROW_UNITS / 2;
  const dots = row.segments.filter(
    (segment): segment is Extract<GraphSegment, { kind: "dot" }> => segment.kind === "dot"
  );

  return (
    <span className="relative shrink-0 self-stretch" style={{ width }} aria-hidden="true">
      <svg
        width={width}
        height="100%"
        viewBox={`0 0 ${width} ${ROW_UNITS}`}
        preserveAspectRatio="none"
        className="absolute inset-0"
      >
        {row.segments.map((segment, index) => {
          if (segment.kind === "line") {
            const y1 = segment.half === "bottom" ? mid : 0;
            const y2 = segment.half === "top" ? mid : ROW_UNITS;
            const x = cx(segment.col);
            return (
              <line
                key={index}
                x1={x}
                y1={y1}
                x2={x}
                y2={y2}
                style={{ stroke: laneColor(segment.colorIndex) }}
                strokeWidth={STROKE}
                vectorEffect="non-scaling-stroke"
              />
            );
          }
          if (segment.kind === "curve") {
            const x1 = cx(segment.fromCol);
            const x2 = cx(segment.toCol);
            return (
              <path
                key={index}
                d={`M ${x1} ${mid} C ${x1} ${mid + mid * 0.65}, ${x2} ${ROW_UNITS - mid * 0.65}, ${x2} ${ROW_UNITS}`}
                fill="none"
                style={{ stroke: laneColor(segment.colorIndex) }}
                strokeWidth={STROKE}
                vectorEffect="non-scaling-stroke"
              />
            );
          }
          return null;
        })}
      </svg>
      <svg width={width} height="100%" className="absolute inset-0">
        {dots.map((dot, index) => {
          const color = laneColor(dot.colorIndex);
          // Colours go in `style`: var() in an SVG presentation attribute is not
          // safe on older WebKit. The gap round a dot is the page's own surface.
          return (
            <React.Fragment key={index}>
              {/* Where you are: the dot with a ring around it. */}
              {head && <circle cx={cx(dot.col)} cy="50%" r={DOT_R + 2.5} style={{ fill: "rgb(var(--n-950))", stroke: color }} strokeWidth={1.5} />}
              <circle
                cx={cx(dot.col)}
                cy="50%"
                r={head ? DOT_R - 0.5 : DOT_R}
                // A merge is hollow, so it reads differently from a plain commit.
                style={{ fill: dot.isMerge ? "rgb(var(--n-950))" : color, stroke: dot.isMerge ? color : "rgb(var(--n-950))" }}
                strokeWidth={2}
              />
            </React.Fragment>
          );
        })}
      </svg>
    </span>
  );
};

const CommitRow: React.FC<{
  row: GraphRow<GitLogEntry>;
  /** Lane count for the gutter; 0 renders the plain, graph-less list. */
  graph: number;
  refs: CommitRef[];
  unpushed: boolean;
  upstream: string | null;
  active: boolean;
  onSelect: () => void;
}> = ({ row, graph, refs, unpushed, upstream, active, onSelect }) => {
  const commit = row.commit;
  return (
    <div
      role="button"
      data-row=""
      tabIndex={0}
      onClick={onSelect}
      onKeyDown={(e) => onRowKeyDown(e, onSelect)}
      aria-current={active || undefined}
      className="group flex w-full cursor-pointer items-stretch px-1.5 text-left focus:outline-none"
    >
      {/* The gutter fills the row's full height, outside the row's own shape,
          so the lanes run unbroken from commit to commit. */}
      {graph > 0 && <GraphCell row={row} lanes={graph} head={refs[0]?.kind === "current"} />}
      <span
        className={cn(
          "my-px flex min-w-0 flex-1 flex-col gap-0.5 rounded-md px-2 py-1.5 transition-colors duration-100 coarse:py-2.5",
          "group-focus-visible:ring-2 group-focus-visible:ring-inset group-focus-visible:ring-accent",
          active ? "bg-neutral-800" : "can-hover:group-hover:bg-neutral-900"
        )}
      >
        <span className={cn("truncate text-ui", active ? "text-neutral-50" : "text-neutral-200")} title={commit.subject}>
          {commit.subject}
        </span>
        <span className="flex items-center gap-1.5 text-xs text-neutral-400">
          <span className="min-w-0 truncate">{commit.authorName}</span>
          <span className="shrink-0 text-neutral-500" title={new Date(commit.date).toLocaleString()}>
            {relativeTime(commit.date)}
          </span>
          <span className="ml-auto flex shrink-0 items-center gap-1">
            {unpushed && (
              <span role="img" aria-label="Not pushed yet" title={`Not pushed to ${upstream ?? "the remote"} yet`} className="text-neutral-300">
                <ArrowUp size={12} aria-hidden />
              </span>
            )}
            <span className="font-mono text-micro text-neutral-500">{commit.shortSha}</span>
          </span>
        </span>
        {refs.length > 0 && (
          <span className="flex min-w-0 flex-wrap gap-1 pt-0.5">
            {refs.map((ref) => (
              <RefBadge key={ref.name} commitRef={ref} />
            ))}
          </span>
        )}
      </span>
    </div>
  );
};

const CommitFileRow: React.FC<{ file: GitCommitFile; active: boolean; onSelect: () => void }> = ({
  file,
  active,
  onSelect
}) => (
  <div
    role="button"
    data-row=""
    data-path={file.path}
    tabIndex={0}
    onClick={onSelect}
    onKeyDown={(e) => onRowKeyDown(e, onSelect)}
    aria-current={active || undefined}
    className={cn(FILE_ROW(active), "px-2.5")}
  >
    <FileLabel path={file.path} oldPath={file.oldPath} struck={file.status === "deleted"} />
    {file.binary ? (
      <span className="shrink-0 text-micro text-neutral-500">Binary</span>
    ) : (
      <LineCounts additions={file.additions} deletions={file.deletions} />
    )}
    <StatusMark status={file.status} />
  </div>
);
