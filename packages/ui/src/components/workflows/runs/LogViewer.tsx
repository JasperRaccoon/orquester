/**
 * A code or shell block's log: stdout / stderr, read window by
 * window (`GET …/nodes/:nodeId/log?stream=&offset=`) to its end and polled
 * while the block runs (only while on screen), ANSI stripped, the DOM capped
 * at `LOG_MAX_LINES` lines (the dropped count is said above the log) with the
 * whole log one "Download full log" away — which reads every window too.
 *
 * Auto-scroll sticks to the bottom until the user scrolls up; then a
 * "Jump to latest" pill brings them back. Every read resumes at the daemon's
 * own raw-file offset (`X-Log-Next-Offset`), so a dropped connection never
 * doubles or skips output; a non-2xx answer is an error, never log text.
 */

import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { ArrowDown, Download, Loader2 } from "lucide-react";

import { cn } from "../../../lib/cn";
import { errorText } from "../../../lib/error-text";
import { downloadBlob } from "../../../lib/files";
import { formatBytes } from "../../system/system-format";
import { ActivityPulse } from "../../ui/activity-pulse";
import { Glide } from "../../ui/glide";
import { IconButton } from "../../ui/icon-button";
import { Skeleton } from "../../ui/skeleton";
import {
  appendLog,
  droppedLinesText,
  EMPTY_LOG,
  logFileName,
  visibleLogLines,
  type LogBufferState
} from "./log-buffer";
import { readWholeLog, startLogFollower, type LogFollower } from "./log-follower";
import { FOCUS_RING, type RunsVariant, type WorkflowRunsApi } from "./shared";

/** Bytes per window when downloading the whole log (the daemon's maximum). */
const LOG_DOWNLOAD_WINDOW_BYTES = 4 * 1024 * 1024;

export type LogStream = "stdout" | "stderr";

interface LogViewerViewProps {
  lines: readonly string[];
  stream: LogStream;
  onStreamChange: (stream: LogStream) => void;
  /** Sizes per stream from the block's run state, when known. */
  sizes?: { stdoutBytes: number; stderrBytes: number };
  /** Following a running block. */
  following: boolean;
  /** The first bytes have not arrived yet. */
  loading: boolean;
  error: string | null;
  dropped: number;
  onDownload?: () => void;
  downloading?: boolean;
  variant?: RunsVariant;
  className?: string;
}

/** The scrollable log and stream controls; LogViewer owns the reader. */
const LogViewerView: React.FC<LogViewerViewProps> = ({
  lines,
  stream,
  onStreamChange,
  sizes,
  following,
  loading,
  error,
  dropped,
  onDownload,
  downloading,
  variant = "docked",
  className
}) => {
  const sheet = variant === "sheet";
  const scroller = useRef<HTMLDivElement>(null);
  const [pinned, setPinned] = useState(true);

  // Stick to the bottom while pinned; a new stream starts pinned.
  useLayoutEffect(() => {
    const element = scroller.current;
    if (element && pinned) element.scrollTop = element.scrollHeight;
  }, [lines, pinned]);
  useEffect(() => setPinned(true), [stream]);

  const onScroll = () => {
    const element = scroller.current;
    if (!element) return;
    const atBottom = element.scrollHeight - element.scrollTop - element.clientHeight < 24;
    setPinned(atBottom);
  };

  const droppedText = droppedLinesText(dropped);
  const size = sizes ? (stream === "stdout" ? sizes.stdoutBytes : sizes.stderrBytes) : null;

  return (
    <div
      className={cn(
        "flex min-h-0 flex-col overflow-hidden rounded-lg bg-neutral-900",
        className
      )}
    >
      <div className="flex items-center gap-2 py-1 pl-1 pr-1">
        <div role="group" aria-label="Log stream" className="relative flex min-w-0 items-center">
          <Glide active={stream} />
          {(["stdout", "stderr"] as const).map((option) => {
            const bytes = sizes ? (option === "stdout" ? sizes.stdoutBytes : sizes.stderrBytes) : null;
            return (
              <button
                key={option}
                type="button"
                aria-pressed={stream === option}
                data-glide={stream === option ? "" : undefined}
                onClick={() => onStreamChange(option)}
                className={cn(
                  "relative whitespace-nowrap rounded-md px-2 font-mono text-xs transition-colors duration-150",
                  FOCUS_RING,
                  sheet ? "h-10 px-3" : "h-7 coarse:h-10",
                  stream === option ? "text-neutral-50" : "text-neutral-400 can-hover:hover:text-neutral-200"
                )}
              >
                {option}
                {bytes !== null && bytes > 0 ? (
                  <span className="ml-1.5 font-sans tabular-nums text-neutral-500">{formatBytes(bytes)}</span>
                ) : null}
              </button>
            );
          })}
        </div>
        <span className="flex-1" />
        {following ? (
          <span className="inline-flex items-center gap-1.5 text-xs text-accent">
            <ActivityPulse size={9} />
            Live
          </span>
        ) : null}
        {onDownload ? (
          <IconButton
            label="Download full log"
            title={
              size !== null && size > 0
                ? `Download the whole ${stream} (${formatBytes(size)})`
                : `Download the whole ${stream}`
            }
            onClick={onDownload}
            disabled={downloading}
          >
            {downloading ? (
              <Loader2 size={14} aria-hidden className="motion-safe:animate-spin" />
            ) : (
              <Download size={14} aria-hidden />
            )}
          </IconButton>
        ) : null}
      </div>
      <div className="relative min-h-0 flex-1">
        <div
          ref={scroller}
          onScroll={onScroll}
          role="log"
          aria-live={following ? "polite" : "off"}
          aria-label={`${stream} log`}
          className={cn("h-full overflow-auto overscroll-contain px-3 pb-3 pt-1", sheet ? "max-h-[62dvh] min-h-[40vh]" : "min-h-40")}
        >
          {droppedText ? (
            <p className="mb-1.5 text-xs text-neutral-500">
              {droppedText}
              {onDownload ? " Download the full log to read them." : ""}
            </p>
          ) : null}
          {lines.length > 0 ? (
            <pre className="whitespace-pre-wrap break-words font-mono text-xs leading-[1.55] text-neutral-200">
              {lines.join("\n")}
            </pre>
          ) : loading ? (
            <div role="status" aria-label="Reading the log" className="animate-pulse space-y-2 py-1 motion-reduce:animate-none">
              <Skeleton className="w-3/5" />
              <Skeleton className="w-4/5" />
              <Skeleton className="w-2/5" />
            </div>
          ) : error ? null : (
            <p className="text-xs text-neutral-500">
              {following ? `Nothing on ${stream} yet.` : `Nothing was written to ${stream}.`}
            </p>
          )}
          {error ? <p className="mt-1.5 text-xs text-danger">{error}</p> : null}
        </div>
        {!pinned && lines.length > 0 ? (
          <button
            type="button"
            onClick={() => {
              const element = scroller.current;
              if (element) element.scrollTop = element.scrollHeight;
              setPinned(true);
            }}
            className={cn(
              "absolute bottom-3 left-1/2 inline-flex -translate-x-1/2 items-center gap-1.5 animate-fade-in rounded-full border border-neutral-700 bg-neutral-800 px-3 text-xs font-medium text-neutral-100 shadow-lg transition-colors duration-150 can-hover:hover:bg-neutral-700 motion-reduce:animate-none",
              FOCUS_RING,
              sheet ? "h-10" : "h-7 coarse:h-10"
            )}
          >
            <ArrowDown size={13} aria-hidden />
            Jump to latest
          </button>
        ) : null}
      </div>
    </div>
  );
};

interface LogViewerProps {
  api: WorkflowRunsApi;
  runId: string;
  nodeId: string;
  /** The block's name (the downloaded file is named after it). */
  blockName: string;
  /** Follow while the block runs; reading stops at the log's end once it does not. */
  live: boolean;
  /** The block's attempt: a retry writes a new log, read from its start. */
  attempt?: number;
  sizes?: { stdoutBytes: number; stderrBytes: number };
  /** Start on stderr (a failed block's first look), else stdout. */
  initialStream?: LogStream;
  variant?: RunsVariant;
  className?: string;
}

/** The viewer, reading: `LogViewerView` fed window by window (`startLogFollower`). */
export const LogViewer: React.FC<LogViewerProps> = ({
  api,
  runId,
  nodeId,
  blockName,
  live,
  attempt = 0,
  sizes,
  initialStream = "stdout",
  variant,
  className
}) => {
  const [stream, setStream] = useState<LogStream>(initialStream);
  const [buffer, setBuffer] = useState<LogBufferState>(EMPTY_LOG);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [following, setFollowing] = useState(live);
  const [downloading, setDownloading] = useState(false);
  const liveRef = useRef(live);
  liveRef.current = live;
  const follower = useRef<LogFollower | null>(null);

  // One follower per (run, block, attempt, stream): a retry's new attempt is a new file.
  useEffect(() => {
    setBuffer(EMPTY_LOG);
    setLoading(true);
    setError(null);
    setFollowing(liveRef.current);
    const current = startLogFollower({
      read: (offset, signal) => api.readWorkflowNodeLogWindow(runId, nodeId, { stream, offset }, signal),
      live: () => liveRef.current,
      onText: (text) => {
        setLoading(false);
        setBuffer((previous) => appendLog(previous, text));
      },
      onState: (state) => {
        setLoading(state.loading);
        setFollowing(state.following);
        setError(state.error);
      },
      errorText: (reason) => errorText(reason, "The log could not be read.")
    });
    follower.current = current;
    return () => {
      current.stop();
      if (follower.current === current) follower.current = null;
    };
  }, [api, runId, nodeId, stream, attempt]);

  // The block (re)started while its reader had finished: read on from where it stopped.
  useEffect(() => {
    if (live) {
      setFollowing(true);
      follower.current?.wake();
    }
  }, [live]);

  const download = useCallback(() => {
    if (downloading) return;
    setDownloading(true);
    readWholeLog((offset) =>
      api.readWorkflowNodeLogWindow(runId, nodeId, { stream, offset, maxBytes: LOG_DOWNLOAD_WINDOW_BYTES })
    )
      .then((parts) => downloadBlob(logFileName(blockName, stream), new Blob(parts, { type: "text/plain;charset=utf-8" })))
      .catch((failure: unknown) => setError(errorText(failure, "The log could not be downloaded.")))
      .finally(() => setDownloading(false));
  }, [api, blockName, downloading, nodeId, runId, stream]);

  return (
    <LogViewerView
      lines={visibleLogLines(buffer)}
      stream={stream}
      onStreamChange={setStream}
      sizes={sizes}
      following={following}
      loading={loading}
      error={error}
      dropped={buffer.dropped}
      onDownload={download}
      downloading={downloading}
      variant={variant}
      className={className}
    />
  );
};
