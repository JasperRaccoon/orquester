/**
 * The Activity popover's body (spec 2026-11-10 R2.4): the desktop's last 50 agent actions, newest
 * first, with time, actor and summary; failures in red; a screenshot row shows its thumbnail. It
 * mounts while the popover is open: it reloads the daemon's log and marks everything seen, and
 * live actions keep arriving through the store.
 */

import React from "react";
import { ImageOff } from "lucide-react";

import type { DesktopActionEntry } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { loadDesktopActionLog, setDesktopActionsViewing } from "../../../lib/desktops/actions-store";
import { desktopActionLogRows, type DesktopActionLogRow } from "../../../lib/desktops/handoff.logic";
import { useAppStore } from "../../../store/app";
import { SkeletonRows } from "../../ui/skeleton";

function Thumb({ desktopId, screenshotId }: { desktopId: string; screenshotId: string }) {
  const api = useAppStore((s) => s.api);
  const url = React.useMemo(() => api?.desktopScreenshotUrl(desktopId, screenshotId) ?? null, [api, desktopId, screenshotId]);
  const [failed, setFailed] = React.useState(false);
  if (!url) return null;
  if (failed) {
    return (
      <span className="mt-1 inline-flex items-center gap-1 text-micro text-neutral-500">
        <ImageOff size={11} aria-hidden />
        Screenshot no longer kept
      </span>
    );
  }
  return (
    <img
      src={url}
      alt="Screenshot the agent took"
      loading="lazy"
      decoding="async"
      onError={() => setFailed(true)}
      className="mb-1 mt-1 max-h-24 max-w-full self-start rounded-md border border-neutral-800 object-contain"
    />
  );
}

function Row({ row, desktopId }: { row: DesktopActionLogRow; desktopId: string }) {
  return (
    <li className="flex gap-3 px-2.5 py-1 text-xs leading-5" data-failed={row.failed || undefined}>
      <time dateTime={row.at} className="shrink-0 text-micro leading-5 tabular-nums text-neutral-500">
        {row.time}
      </time>
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="flex min-w-0 gap-2">
          <span className={cn("min-w-0 flex-1 truncate", row.failed ? "text-danger" : "text-neutral-200")} title={row.text}>
            {row.text}
          </span>
          <span className="max-w-[5rem] shrink-0 truncate text-neutral-500" title={row.who}>
            {row.who}
          </span>
        </span>
        {row.failed ? (
          <span className="truncate text-micro text-neutral-400" title={row.error ?? undefined}>
            {row.error}
          </span>
        ) : null}
        {row.screenshotId ? <Thumb desktopId={desktopId} screenshotId={row.screenshotId} /> : null}
      </span>
    </li>
  );
}

export function DesktopActionLogPanel({
  desktopId,
  entries,
  loaded
}: {
  desktopId: string;
  entries: readonly DesktopActionEntry[];
  loaded: boolean;
}): React.ReactElement {
  const api = useAppStore((s) => s.api);
  const [error, setError] = React.useState<string | null>(null);
  React.useEffect(() => {
    setDesktopActionsViewing(desktopId, true);
    if (api) {
      loadDesktopActionLog(api, desktopId, true).then(
        () => setError(null),
        () => setError("The desktop's activity could not be loaded.")
      );
    }
    return () => setDesktopActionsViewing(desktopId, false);
  }, [api, desktopId]);
  const rows = React.useMemo(() => desktopActionLogRows(entries), [entries]);
  return (
    <div className="flex flex-col" tabIndex={-1}>
      <div className="flex items-center justify-between gap-2 px-2.5 pb-1.5 pt-1.5 text-xs">
        <span className="font-medium text-neutral-200">Agent activity</span>
        {rows.length > 0 && <span className="tabular-nums text-neutral-500">{rows.length === 1 ? "1 action" : `${rows.length} actions`}</span>}
      </div>
      <div className="ac-scroll-thin max-h-[min(22rem,60dvh)] overflow-y-auto pb-1">
        {rows.length === 0 ? (
          error || loaded ? (
            <p className={cn("px-2.5 pb-2 text-xs", error ? "text-danger" : "text-neutral-500")}>
              {error ?? "Nothing yet. An agent's clicks, typing and screenshots on this desktop show here."}
            </p>
          ) : (
            <SkeletonRows rows={3} icon={false} label="Loading the activity" />
          )
        ) : (
          <ul aria-label="Agent actions, newest first">
            {rows.map((row) => (
              <Row key={row.id} row={row} desktopId={desktopId} />
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}
