// The Knowledge view's bottom bar: entry, concept and collection counts, and
// the linking state (idle, queued, "Linking N entries…" with progress, paused
// with the reason, or idle with "N entries could not be linked"), and the
// automatic re-linking ("Re-linking 37/126") while entries are left to it. The bar opens a
// panel with all of it in full (what the bar truncates, and the tooltips a finger cannot hover).

import React, { useEffect, useState } from "react";
import { AlertTriangle, ChevronUp, CircleCheck, Clock, PauseCircle, RefreshCw, Settings } from "lucide-react";
import type { KnowledgeStatus } from "@orquester/api";

import { Dropdown, DropdownContext } from "../ui";
import { ActivityPulse } from "../ui/activity-pulse";
import { cn } from "../../lib/cn";
import { useAppStore } from "../../store/app";
import { conceptMergesText, knowledgeCountsText, linkingView, plural, relinkView } from "./knowledge.logic";

/** A display tick while a countdown is shown (not a wait). */
function useSecondTick(on: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!on) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [on]);
  return now;
}

export const KnowledgeStatusBar: React.FC<{ status: KnowledgeStatus }> = ({ status }) => {
  const now = useSecondTick(status.linking.state === "queued");
  const openSettings = useAppStore((s) => s.openSettings);
  const runs = status.lastRun ? [status.lastRun, ...status.recentRuns] : status.recentRuns;
  const view = linkingView(status.linking, runs, now, status.failedEntries);
  const relink = relinkView(status.relink);
  const merges = conceptMergesText(status.conceptMerges);
  const warn = view.tone === "paused" || view.tone === "failed";
  const percent = view.progress !== null ? Math.round(view.progress * 100) : null;
  const icon =
    view.tone === "running" ? (
      <ActivityPulse />
    ) : view.tone === "queued" ? (
      <Clock size={12} className="shrink-0" />
    ) : view.tone === "paused" ? (
      <PauseCircle size={12} className="shrink-0" />
    ) : view.tone === "failed" ? (
      <AlertTriangle size={12} className="shrink-0" />
    ) : (
      <CircleCheck size={12} className="shrink-0" />
    );
  return (
    <div
      role="status"
      aria-label="Knowledge status"
      className="flex h-8 shrink-0 items-stretch border-t border-neutral-800/60 text-xs text-neutral-500 coarse:h-10"
    >
      <Dropdown
        role="dialog"
        ariaLabel="Knowledge status details"
        align="right"
        width="w-[22rem]"
        // The panel is portalled to the page's end: focus goes into it, so the keyboard reaches its Settings link.
        focusOnOpen
        // The bar sets its height: the trigger fills it (a full-width target), never the 40 px minimum that would push it past the bar.
        triggerClassName="min-w-0 flex-1 items-center gap-3 rounded-none px-4 text-left coarse:min-h-0 coarse:min-w-0 transition-colors can-hover:hover:bg-neutral-900/70 can-hover:hover:text-neutral-300 focus-visible:ring-inset aria-expanded:bg-neutral-900"
        trigger={
          <>
            {/* Where narrow, the entries only (the rest is in the panel), so the linking state keeps its words. */}
            <span className="min-w-0 truncate tabular-nums [@container(width<40rem)]:hidden">{knowledgeCountsText(status)}</span>
            <span className="hidden min-w-0 truncate tabular-nums [@container(width<40rem)]:inline">{plural(status.entries, "entry", "entries")}</span>
            <span className="flex-1" />
            {relink && (
              <span data-knowledge-relink title={relink.detail} className="inline-flex min-w-0 items-center gap-1.5 tabular-nums text-neutral-400">
                <RefreshCw size={11} aria-hidden className="shrink-0" />
                <span className="min-w-0 truncate">{relink.label}</span>
              </span>
            )}
            <span
              title={view.detail ?? undefined}
              className={cn("inline-flex min-w-0 items-center gap-1.5", warn ? "text-warn" : view.tone === "running" ? "text-neutral-300" : null)}
            >
              {icon}
              <span className="truncate">{view.label}</span>
              {warn && view.detail && <span className="hidden truncate text-neutral-500 [@container(width>=40rem)]:inline">— {view.detail}</span>}
            </span>
            {percent !== null && (
              <span
                role="progressbar"
                aria-label="Linking progress"
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={percent}
                // Where narrow (~360 px) the re-linking takes its place: the label still says linking runs.
                className={cn("h-1 w-24 shrink-0 overflow-hidden rounded-full bg-neutral-800", relink && "[@container(width<40rem)]:hidden")}
              >
                <span className="block h-full rounded-full bg-accent-solid transition-[width] duration-300 ease-out motion-reduce:transition-none" style={{ width: `${percent}%` }} />
              </span>
            )}
            <ChevronUp size={12} aria-hidden className="shrink-0 text-neutral-500" />
          </>
        }
      >
        <div className="space-y-3 p-2 text-ui leading-relaxed">
          <p className="font-medium tabular-nums text-neutral-100">{knowledgeCountsText(status)}</p>
          <div className="space-y-1">
            <p className={cn("flex items-start gap-1.5", warn ? "text-warn" : "text-neutral-200")}>
              <span className="flex h-[1.6em] shrink-0 items-center">{icon}</span>
              <span className="min-w-0 [overflow-wrap:anywhere]">{view.label}</span>
            </p>
            {view.detail && <p className="pl-[18px] text-neutral-400 [overflow-wrap:anywhere]">{view.detail}</p>}
            {percent !== null && (
              <div className="flex items-center gap-2 pl-[18px]">
                <span aria-hidden className="h-1 min-w-0 flex-1 overflow-hidden rounded-full bg-neutral-800">
                  <span className="block h-full rounded-full bg-accent-solid" style={{ width: `${percent}%` }} />
                </span>
                <span className="shrink-0 tabular-nums text-neutral-400">{percent}%</span>
              </div>
            )}
          </div>
          {relink && (
            <div className="space-y-1">
              <p className="flex items-center gap-1.5 tabular-nums text-neutral-200">
                <RefreshCw size={11} aria-hidden className="shrink-0" /> {relink.label}
              </p>
              <p className="pl-[18px] text-neutral-400">{relink.detail}</p>
            </div>
          )}
          {merges !== null && (
            <p className="text-neutral-400">
              Concept merges: <span className="text-neutral-200">{merges}</span>
            </p>
          )}
          {warn && status.lastError && (
            <p className="rounded-md bg-warn-soft/30 px-2.5 py-2 text-neutral-200 [overflow-wrap:anywhere]">
              <span className="text-warn">Last error:</span> {status.lastError.message}
            </p>
          )}
          <SettingsLink onOpen={() => openSettings("plugins")} />
        </div>
      </Dropdown>
    </div>
  );
};

/** Opens Settings → Plugins, closing the panel first (it would float over the Settings dialog). */
const SettingsLink: React.FC<{ onOpen: () => void }> = ({ onOpen }) => {
  const { close } = React.useContext(DropdownContext);
  return (
    <button
      type="button"
      onClick={() => {
        close();
        onOpen();
      }}
      className="-mx-1 flex w-[calc(100%+0.5rem)] items-center gap-2 rounded-md px-2 py-1.5 text-left text-neutral-300 transition-colors can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:bg-neutral-800 coarse:py-2.5"
    >
      <Settings size={13} aria-hidden className="shrink-0" /> Knowledge Graph settings
    </button>
  );
};
