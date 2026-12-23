import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, Check, Copy, Loader2 } from "lucide-react";
import type { GitCommitDetail, GitCommitFile, GitFileStatus, GitLogEntry } from "@orquester/api";
import { cn } from "../../lib/cn";
import { copyText } from "../../lib/clipboard";
import { Button, ResizeHandle } from "../ui";
import { ChangeKindSplit } from "./ChangeKindSplit";
import { DiffView } from "./DiffView";
import { PathLabel } from "./FileStatusList";
import { layoutGraph, laneColor, type GraphRow, type GraphSegment } from "./graph";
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
const DOT_R = 3.5;
const ROW_UNITS = 40;
/**
 * Lane cap. The log is HEAD-only, so real repos sit at one to three lanes; the
 * cap just stops a pathological merge fan from squeezing the commit text out of
 * a narrow pane. Overflowing lanes collapse onto the last column rather than
 * vanishing, so no line is left dangling.
 */
const MAX_LANES = 6;

/** Single-letter badge for a status, matching git's porcelain letters. */
const STATUS_LETTER: Record<GitFileStatus, string> = {
  modified: "M",
  added: "A",
  deleted: "D",
  renamed: "R",
  copied: "C",
  typechange: "T",
  untracked: "?",
  conflicted: "U"
};

/**
 * Status letter colors (see the git-tab spec). Five CATEGORIES, not five
 * severities — collapsing them onto danger/warn/ok/info would make "modified"
 * and "conflicted" the same colour — so they live as their own per-mode
 * variables (`--git-*` in styles/globals.css, the `--diff-*` precedent).
 * Dark keeps the original Tailwind shades; light darkens each hue for white.
 */
const STATUS_COLOR: Record<GitFileStatus, string> = {
  modified: "text-[color:var(--git-modified)]",
  added: "text-[color:var(--git-added)]",
  deleted: "text-[color:var(--git-deleted)]",
  renamed: "text-[color:var(--git-renamed)]",
  copied: "text-[color:var(--git-renamed)]",
  typechange: "text-[color:var(--git-modified)]",
  untracked: "text-[color:var(--git-added)]",
  conflicted: "text-[color:var(--git-conflict)]"
};

/** Relative author-date label, in the same voice as GitHeader's last-fetched. */
const relativeDate = (iso: string): string => {
  const then = new Date(iso).getTime();
  if (Number.isNaN(then)) {
    return "";
  }
  const mins = Math.round((Date.now() - then) / 60_000);
  if (mins < 1) {
    return "just now";
  }
  if (mins < 60) {
    return `${mins}m ago`;
  }
  const hours = Math.round(mins / 60);
  if (hours < 24) {
    return `${hours}h ago`;
  }
  const days = Math.round(hours / 24);
  if (days < 30) {
    return `${days}d ago`;
  }
  return new Date(iso).toLocaleDateString();
};

interface HistoryPanelProps {
  projectPath: string;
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
export const HistoryPanel: React.FC<HistoryPanelProps> = ({ projectPath, reloadToken = 0 }) => {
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

  const [selectedSha, setSelectedSha] = useState<string | null>(null);
  const [detail, setDetail] = useState<GitCommitDetail | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(false);

  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [diff, setDiff] = useState("");
  const [diffBinary, setDiffBinary] = useState(false);
  const [loadingDiff, setLoadingDiff] = useState(false);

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
    setDiff("");
    setDiffBinary(false);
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

  const selectFile = useCallback(
    (sha: string, file: GitCommitFile) => {
      setSelectedFile(file.path);
      if (file.binary) {
        setDiff("");
        setDiffBinary(true);
        return;
      }
      setLoadingDiff(true);
      setDiffBinary(false);
      api
        .gitDiff(projectPath, file.path, { commit: sha })
        .then((res) => {
          setDiff(res.diff);
          setDiffBinary(res.binary);
        })
        .catch(() => {
          setDiff("");
          setDiffBinary(false);
        })
        .finally(() => setLoadingDiff(false));
    },
    [api, projectPath]
  );

  const selectCommit = useCallback(
    (sha: string) => {
      setSelectedSha(sha);
      setSelectedFile(null);
      setDiff("");
      setDiffBinary(false);
      setDetail(null);
      setLoadingDetail(true);
      let active = true;
      api
        .gitCommitDetail(projectPath, sha)
        .then((d) => {
          if (!active) return;
          setDetail(d);
          // Desktop's 3-pane auto-opens the first file so the diff pane isn't
          // empty. On mobile that would skip the commit's file list (a master
          // stage), so we stop here and let the user tap a file to see its diff.
          if (split && d.files[0]) {
            selectFile(sha, d.files[0]);
          }
        })
        .catch(() => active && setDetail(null))
        .finally(() => active && setLoadingDetail(false));
      return () => {
        active = false;
      };
    },
    [api, projectPath, selectFile, split]
  );

  return (
    <div ref={setOuterRowRef} className="flex h-full min-h-0 bg-neutral-950">
      {/* Commit list (full width on mobile until a commit is picked). Keeps its
          border-box border-r; the zero-footprint ResizeHandle seam below paints
          only on hover/drag. */}
      <div
        className={cn(
          "min-h-0 flex-col border-r border-neutral-800",
          split ? "flex shrink-0" : selectedSha ? "hidden" : "flex w-full"
        )}
        // Inline style beats the mobile w-full class, so gate it to desktop. The
        // maxWidth guard keeps the right area (and divider) reachable on a narrow row.
        style={
          split
            ? { width: commitsWidth, maxWidth: `calc(100% - ${PANE_FLEX_RESERVE}px)` }
            : undefined
        }
      >
        <div className="flex h-9 shrink-0 items-center gap-2 border-b border-neutral-800 px-2.5 coarse:h-11">
          <span className="text-xs text-neutral-500">History</span>
          {loadingLog && commits.length > 0 && (
            <Loader2 size={12} className="animate-spin text-neutral-600 motion-reduce:animate-none" aria-label="Refreshing" />
          )}
        </div>
        <div className="min-h-0 flex-1 overflow-auto py-1">
          {loadingLog && commits.length === 0 ? (
            <LoadingLine />
          ) : logError ? (
            <p role="alert" className="px-3 py-2 text-xs text-danger">
              Could not read the commit history. It is retried when you come back to this tab.
            </p>
          ) : commits.length === 0 ? (
            <p className="px-3 py-2 text-xs text-neutral-600">No commits yet. Your first commit will show up here.</p>
          ) : (
            <>
              {graph.rows.map((row) => (
                <CommitRow
                  key={row.commit.sha}
                  row={row}
                  graph={showGraph ? graph.maxLanes : 0}
                  active={row.commit.sha === selectedSha}
                  onSelect={() => selectCommit(row.commit.sha)}
                />
              ))}
              {!done && (
                <div className="px-2.5 py-2">
                  <Button
                    size="sm"
                    variant="outline"
                    className="w-full"
                    disabled={loadingMore}
                    onClick={() => void loadMore()}
                  >
                    {loadingMore ? "Loading…" : "Load more"}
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
              "max-h-[45%] shrink-0 space-y-2 overflow-y-auto border-b border-neutral-800 px-3 py-3 sm:px-4 short:space-y-1.5 short:py-2",
              selectedFile && !split ? "hidden" : "block"
            )}
          >
            <p className="whitespace-pre-wrap text-sm font-semibold text-neutral-100 [overflow-wrap:anywhere]">
              {detail.subject}
            </p>
            {detail.body.trim() && (
              <div className="max-h-32 overflow-auto whitespace-pre-wrap rounded bg-neutral-900/40 p-2 text-xs leading-relaxed text-neutral-400 [overflow-wrap:anywhere] short:max-h-16">
                {detail.body.trim()}
              </div>
            )}
            <div className="flex flex-wrap items-center gap-x-1.5 gap-y-1 text-xs text-neutral-500">
              <span className="min-w-0 max-w-full truncate" title={detail.authorEmail ? `${detail.authorName} <${detail.authorEmail}>` : detail.authorName}>
                {detail.authorName}
              </span>
              <span className="shrink-0">·</span>
              <span className="shrink-0" title={new Date(detail.date).toLocaleString()}>
                {relativeDate(detail.date)}
              </span>
              <span className="shrink-0 font-mono text-neutral-600">{detail.shortSha}</span>
              <CopyHashButton key={detail.sha} sha={detail.sha} />
              <span className="shrink-0 font-mono tabular-nums">
                <span className="text-[color:var(--git-added)]">+{totals.additions}</span>{" "}
                <span className="text-[color:var(--git-deleted)]">-{totals.deletions}</span>
              </span>
            </div>
            <ChangeKindSplit files={detail.files} />
          </div>
        )}

        {/* Files list + diff */}
        <div ref={filesRowRef} className="flex min-h-0 flex-1">
          {/* Commit's changed files (mobile: shown once a commit is picked, until
              a file is). Keeps its border-box border-r; the zero-footprint
              ResizeHandle seam below paints only on hover/drag. */}
          <div
            className={cn(
              "min-h-0 flex-col border-r border-neutral-800",
              split ? "flex shrink-0" : selectedSha && !selectedFile ? "flex w-full" : "hidden"
            )}
            // Inline style beats the mobile w-full class, so gate it to desktop. The
            // maxWidth guard keeps the diff pane (and divider) reachable on a narrow row.
            style={
              split
                ? { width: filesWidth, maxWidth: `calc(100% - ${PANE_FLEX_RESERVE}px)` }
                : undefined
            }
          >
            <div className="flex h-9 shrink-0 items-center gap-1.5 border-b border-neutral-800 px-2 coarse:h-11 coarse:px-1">
              <button
                type="button"
                aria-label="Back to history"
                title="Back to history"
                onClick={() => setSelectedSha(null)}
                className={cn(
                  "flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-neutral-400 transition-colors",
                  split && "hidden",
                  "hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-700 coarse:h-10 coarse:w-10",
                  "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
                )}
              >
                <ArrowLeft size={16} />
              </button>
              <span className="min-w-0 truncate text-xs text-neutral-500">
                {detail ? `${detail.files.length} changed ${detail.files.length === 1 ? "file" : "files"}` : "Files"}
              </span>
            </div>
            <div className="min-h-0 flex-1 overflow-auto py-1">
              {loadingDetail ? (
                <LoadingLine />
              ) : !selectedSha ? (
                <p className="px-3 py-2 text-xs text-neutral-600">Select a commit.</p>
              ) : !detail ? (
                <p role="alert" className="px-3 py-2 text-xs text-danger">
                  Could not read this commit. Pick it again to retry.
                </p>
              ) : (
                detail?.files.map((file) => (
                  <CommitFileRow
                    key={file.path}
                    file={file}
                    active={file.path === selectedFile}
                    onSelect={() => selectedSha && selectFile(selectedSha, file)}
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
            <div className="flex h-9 shrink-0 items-center gap-1.5 border-b border-neutral-800 px-2 coarse:h-11 coarse:px-1">
              <button
                type="button"
                aria-label="Back to files"
                title="Back to files"
                onClick={() => setSelectedFile(null)}
                className={cn(
                  "flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-neutral-400 transition-colors",
                  split && "hidden",
                  "hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-700 coarse:h-10 coarse:w-10",
                  "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
                )}
              >
                <ArrowLeft size={16} />
              </button>
              {selectedFile && (
                <PathLabel path={selectedFile} className="flex-1 text-xs coarse:text-sm" nameClassName="text-neutral-300" />
              )}
            </div>
            {selectedFile ? (
              <DiffView diff={diff} binary={diffBinary} loading={loadingDiff} />
            ) : (
              <div className="flex flex-1 items-center justify-center px-6 text-center text-sm text-neutral-600">
                Select a commit to view its changes
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};

/** Small icon button that copies a commit's full SHA to the clipboard. */
const CopyHashButton: React.FC<{ sha: string }> = ({ sha }) => {
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      aria-label="Copy commit hash"
      title="Copy commit hash"
      onClick={() => {
        void copyText(sha);
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1200);
      }}
      className={cn(
        "flex h-5 w-5 shrink-0 items-center justify-center rounded text-neutral-500 transition-colors coarse:-my-2.5 coarse:h-10 coarse:w-10",
        "hover:bg-neutral-800 hover:text-neutral-200",
        "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
      )}
    >
      {copied ? <Check size={12} className="text-ok-500" /> : <Copy size={12} />}
      <span className="sr-only" aria-live="polite">
        {copied ? "Copied" : ""}
      </span>
    </button>
  );
};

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
const GraphCell: React.FC<{ row: GraphRow<GitLogEntry>; lanes: number }> = ({ row, lanes }) => {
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
                strokeWidth={1.5}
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
                strokeWidth={1.5}
                vectorEffect="non-scaling-stroke"
              />
            );
          }
          return null;
        })}
      </svg>
      <svg width={width} height="100%" className="absolute inset-0">
        {dots.map((dot, index) => (
          <circle
            key={index}
            cx={cx(dot.col)}
            cy="50%"
            r={dot.isMerge ? DOT_R + 1 : DOT_R}
            // A merge is drawn hollow so it reads differently from a plain
            // commit: it is filled with the page surface, which follows the
            // theme (a literal #0a0a0a was a black blob in light mode). Set via
            // `style`, not the `fill`/`stroke` attributes — the lane colours are
            // var()-based too now, and var() in an SVG presentation attribute is
            // SVG2-era and not safe on older WebKit.
            style={{
              fill: dot.isMerge ? "rgb(var(--n-950))" : laneColor(dot.colorIndex),
              stroke: laneColor(dot.colorIndex)
            }}
            strokeWidth={1.5}
          />
        ))}
      </svg>
    </span>
  );
};

const CommitRow: React.FC<{
  row: GraphRow<GitLogEntry>;
  /** Lane count for the gutter; 0 renders the plain, graph-less list. */
  graph: number;
  active: boolean;
  onSelect: () => void;
}> = ({ row, graph, active, onSelect }) => {
  const commit = row.commit;
  return (
    <div
      role="button"
      tabIndex={0}
      onClick={onSelect}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          onSelect();
        }
      }}
      aria-current={active || undefined}
      className={cn(
        // Vertical padding lives on the text column, not here: the graph gutter
        // is `self-stretch`, which only fills the content box, so row padding
        // would leave a gap between consecutive rows' lane lines.
        "flex w-full cursor-pointer items-stretch pr-3 text-left",
        "focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500",
        graph > 0 ? "pl-1" : "pl-3",
        active ? "bg-neutral-800" : "can-hover:hover:bg-neutral-900"
      )}
    >
      {graph > 0 && <GraphCell row={row} lanes={graph} />}
      <span className={cn("flex min-w-0 flex-1 flex-col gap-0.5 py-1.5 coarse:py-2.5", graph > 0 && "pl-1.5")}>
        <span className={cn("truncate text-sm", active ? "text-neutral-100" : "text-neutral-300")} title={commit.subject}>
          {commit.subject}
        </span>
        <span className="flex items-center gap-1.5 text-xs text-neutral-500">
          <span className="min-w-0 truncate">{commit.authorName}</span>
          <span className="shrink-0" aria-hidden>·</span>
          <span className="shrink-0" title={new Date(commit.date).toLocaleString()}>
            {relativeDate(commit.date)}
          </span>
          <span className="ml-auto shrink-0 font-mono text-neutral-600">{commit.shortSha}</span>
        </span>
        {commit.refs.length > 0 && (
          <span className="flex flex-wrap gap-1 pt-0.5">
            {commit.refs.map((ref) => (
              <span
                key={ref}
                className="min-w-0 rounded border border-neutral-700 bg-neutral-900 px-1 text-[10px] text-neutral-400 [overflow-wrap:anywhere]"
              >
                {ref}
              </span>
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
}) => {
  return (
    <div
      role="button"
      tabIndex={0}
      onClick={onSelect}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          onSelect();
        }
      }}
      aria-current={active || undefined}
      className={cn(
        "flex w-full cursor-pointer items-center gap-2 py-1 pl-2.5 pr-2 text-left text-sm coarse:py-2.5",
        "focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500",
        active ? "bg-neutral-800 text-neutral-100" : "text-neutral-300 can-hover:hover:bg-neutral-900"
      )}
    >
      <span className={cn("w-3 shrink-0 text-center font-mono text-xs", STATUS_COLOR[file.status])} title={file.status}>
        <span aria-hidden>{STATUS_LETTER[file.status]}</span>
        <span className="sr-only">{file.status}</span>
      </span>
      <PathLabel path={file.path} className="flex-1" />
      {file.binary ? (
        <span className="shrink-0 font-mono text-xs text-neutral-600">bin</span>
      ) : (
        <span className="shrink-0 font-mono text-xs tabular-nums">
          <span className="text-[color:var(--git-added)]">+{file.additions}</span>{" "}
          <span className="text-[color:var(--git-deleted)]">-{file.deletions}</span>
        </span>
      )}
    </div>
  );
};

/** In-place loading line for a list still being read. */
const LoadingLine: React.FC = () => (
  <p role="status" className="flex items-center gap-2 px-3 py-2 text-xs text-neutral-500">
    <Loader2 size={12} className="animate-spin motion-reduce:animate-none" aria-hidden />
    Loading…
  </p>
);
