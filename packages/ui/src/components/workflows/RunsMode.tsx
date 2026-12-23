/**
 * The editor tab's Runs mode (workflows spec §7.3, §7.4):
 *
 * - **Desktop:** the runs list (live, filterable, paged) on the left — folded
 *   to a rail that opens it over the canvas when the tab is narrow; the
 *   selected run's header (status, trigger, timing, Cancel / Retry / Retry
 *   from failed block / Delete temp project) over its FROZEN definition drawn
 *   read-only with the run overlay (click a block to select it); the selected
 *   block's run details on the right — its failed, live or last block by
 *   default.
 * - **Phone:** the run's step timeline (tap a step → its details in a sheet,
 *   with Open session), the runs list one tap away in a sheet, and the canvas
 *   overlay one tap away.
 *
 * Live runs stay current through the workflows store (`useWorkflowRun`). A
 * retry selects the run it started.
 */

import React, { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { ChevronDown, History, ListTree, Loader2, Network, PanelLeftClose, PencilRuler } from "lucide-react";

import { isRunActive } from "@orquester/api";

import { useApi } from "../../context/orquester-context";
import { useElementWidth } from "../../hooks/use-element-width";
import { cn } from "../../lib/cn";
import type { NodeSummaryContext } from "../../lib/workflows/catalog-ui";
import { formatAgo } from "../../lib/workflows/format";
import { pendingGateFocus, subscribeGateFocus, takeGateFocus } from "../../lib/workflows/gate-focus";
import { useRunGates } from "../../lib/workflows/gate-hooks";
import { useWorkflowRun } from "../../lib/workflows/hooks";
import { deriveRunOverlay } from "../../lib/workflows/overlay";
import { runStatusView, runTimeline, type RunStatusFilter } from "../../lib/workflows/run-view";
import { pickBlockId, pickRunId, type PhoneRunPane } from "../../lib/workflows/runs-mode";
import type { WorkflowRunEntry } from "../../lib/workflows/store";
import { StandaloneWorkflowCanvas } from "./canvas/WorkflowCanvas";
import { GateCanvasContext, type GateCanvasValue } from "./gates/GateNodeSlot";
import { usePhoneLayout } from "./phone/phone-context";
import { WorkflowSheet } from "./phone/WorkflowSheet";
import { BlockRunDetails } from "./runs/BlockRunDetails";
import { focusWorkflowSession, isWorkflowSessionOpen, type OpenSessionResult } from "./runs/open-run";
import { RunHeader } from "./runs/RunHeader";
import { RunsList } from "./runs/RunsList";
import { RunTimeline } from "./runs/RunTimeline";
import { StatusGlyph, useNow, type WorkflowRunsApi } from "./runs/shared";
import { useRunActions } from "./runs/use-run-actions";
import { useRunHistory } from "./runs/use-run-history";
import { useRunOnScreen } from "./runs/use-run-on-screen";

interface WorkflowRunsModeProps {
  workflowId: string;
  /** Null selects the newest live run, or the newest finished run. */
  runId: string | null;
  selectRun: (runId: string | null) => void;
  openEditor: (nodeId?: string) => void;
  show: boolean;
  summaryContext: NodeSummaryContext;
}

export const WorkflowRunsMode: React.FC<WorkflowRunsModeProps> = (context) => {
  const phone = usePhoneLayout();
  return phone ? <PhoneRuns {...context} /> : <DesktopRuns {...context} />;
};

/** Everything both layouts read: the history, the run, its timeline, the selected block. */
function useRunsView(context: WorkflowRunsModeProps) {
  const api = useApi() as unknown as WorkflowRunsApi;
  const history = useRunHistory(api, context.workflowId);
  const runId = pickRunId(context.runId, history.runs);
  const entry = useWorkflowRun(runId);
  const live = entry ? isRunActive(entry.summary.status) : history.runs.some((run) => isRunActive(run.status));
  useRunOnScreen(entry ? runId : null, context.show, entry !== null && !isRunActive(entry.summary.status));
  const now = useNow(live);
  const [picked, setPicked] = useState<string | null>(null);
  useEffect(() => setPicked(null), [runId]);

  const definition = entry?.detail?.definition ?? null;
  const status = entry?.summary.status;
  const blocks = entry?.blocks;
  const takenEdges = entry?.takenEdges;
  const deadEdges = entry?.deadEdges;
  const loopCounters = entry?.loopCounters;
  const loopLimits = entry?.loopLimits;
  const state = useMemo(
    () =>
      status && blocks
        ? {
            status,
            blocks,
            takenEdges: takenEdges ?? [],
            deadEdges: deadEdges ?? [],
            ...(loopCounters ? { loopCounters } : {}),
            ...(loopLimits ? { loopLimits } : {})
          }
        : null,
    [status, blocks, takenEdges, deadEdges, loopCounters, loopLimits]
  );
  const items = useMemo(() => (state && definition ? runTimeline(state, definition, now) : []), [state, definition, now]);
  const overlay = useMemo(() => (state && definition ? deriveRunOverlay(state, definition, now) : null), [state, definition, now]);
  const blockId = pickBlockId(items, picked);
  const actions = useRunActions(api, entry?.summary ?? null, entry?.detail?.triggerPayload, {
    onStarted: (started) => context.selectRun(started)
  });
  const [filter, setFilter] = useState<RunStatusFilter>("all");

  // A gate asked for (its notification, a "Needs you" row): select its block once the run knows it.
  const gates = useRunGates(runId);
  const focusGateId = useSyncExternalStore(subscribeGateFocus, () => pendingGateFocus(runId), () => null);
  const [focused, setFocused] = useState<{ nodeId: string; seq: number } | null>(null);
  useEffect(() => {
    if (!runId || !focusGateId || !context.show) return;
    const gate = gates[focusGateId];
    if (!gate) return;
    takeGateFocus(runId);
    setPicked(gate.nodeId);
    setFocused((current) => ({ nodeId: gate.nodeId, seq: (current?.seq ?? 0) + 1 }));
  }, [runId, focusGateId, gates, context.show]);

  const gateCanvas = useMemo<GateCanvasValue | null>(
    () => (runId ? { runId, definition, loopLimits: loopLimits ?? null, now } : null),
    [runId, definition, loopLimits, now]
  );
  return { api, history, runId, entry, now, definition, items, overlay, blockId, setPicked, actions, filter, setFilter, focused, gateCanvas };
}

// ---------------------------------------------------------------------------
// Desktop
// ---------------------------------------------------------------------------

/** How the three panes share the tab's width: all at full size, slimmer side panes, or the list folded to a rail. */
type RunsDensity = "wide" | "medium" | "narrow";
function runsDensityOf(width: number): RunsDensity {
  return width >= 1150 ? "wide" : width >= 880 ? "medium" : "narrow";
}
const LIST_WIDTH: Record<RunsDensity, string> = { wide: "w-[288px]", medium: "w-[248px]", narrow: "w-[280px]" };
const DETAILS_WIDTH: Record<RunsDensity, string> = { wide: "w-[400px]", medium: "w-[340px]", narrow: "w-[min(320px,45%)]" };

const DesktopRuns: React.FC<WorkflowRunsModeProps> = (context) => {
  const view = useRunsView(context);
  const { history, entry, runId, now, definition, overlay, blockId, actions } = view;
  const [measure, measured] = useElementWidth<HTMLDivElement, RunsDensity>(runsDensityOf);
  const density = measured ?? "wide";
  const folded = density === "narrow";
  // Folded, the list opens over the canvas; picking a run (or Escape, or a click beside it) closes it.
  const [listOpen, setListOpen] = useState(false);
  useEffect(() => {
    if (!folded || !context.show) setListOpen(false);
  }, [folded, context.show]);
  useEffect(() => {
    if (!listOpen) return;
    const onKey = (event: KeyboardEvent): void => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      event.preventDefault();
      setListOpen(false);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [listOpen]);

  const list = (
    <>
      <div className="flex h-11 shrink-0 items-center gap-2 px-3 text-[13px] font-medium text-neutral-100">
        <History size={14} aria-hidden className="text-neutral-500" />
        Runs
        <span className="text-xs font-normal tabular-nums text-neutral-500">{history.runs.length > 0 ? history.runs.length : ""}</span>
        {folded ? (
          <button
            type="button"
            aria-label="Hide the runs"
            title="Hide the runs"
            onClick={() => setListOpen(false)}
            className="ml-auto flex h-7 w-7 items-center justify-center rounded-md text-neutral-500 transition-colors hover:bg-neutral-800 hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:h-10 coarse:w-10"
          >
            <PanelLeftClose size={15} aria-hidden />
          </button>
        ) : null}
      </div>
      <RunsList
        runs={history.runs}
        selectedRunId={runId}
        onSelect={(id) => {
          context.selectRun(id);
          setListOpen(false);
        }}
        filter={view.filter}
        onFilterChange={view.setFilter}
        now={now}
        loading={history.loading}
        error={history.error}
        onRetry={history.retry}
        hasMore={history.hasMore}
        loadingMore={history.loadingMore}
        moreError={history.moreError}
        onLoadMore={history.loadMore}
        className="min-h-0 flex-1 pb-2"
      />
    </>
  );

  return (
    <div ref={measure} className="relative flex min-h-0 min-w-0 flex-1">
      {folded ? (
        <div className="flex w-11 shrink-0 flex-col items-center border-r border-neutral-800 bg-neutral-950 py-2 coarse:w-14">
          <button
            type="button"
            aria-label={`Show the runs${history.runs.length > 0 ? ` (${history.runs.length})` : ""}`}
            aria-expanded={listOpen}
            title="Runs"
            onClick={() => setListOpen((open) => !open)}
            className={cn(
              "relative flex h-8 w-8 items-center justify-center rounded-md text-neutral-400 transition-colors hover:bg-neutral-800 hover:text-neutral-100 coarse:h-10 coarse:w-10",
              "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
              listOpen && "bg-neutral-800 text-neutral-100"
            )}
          >
            <History size={16} aria-hidden />
            {history.runs.length > 0 ? (
              <span className="absolute -right-1 -top-1 min-w-4 rounded-full bg-neutral-800 px-1 text-center text-[9.5px] font-medium leading-4 tabular-nums text-neutral-300 ring-2 ring-neutral-950">
                {history.runs.length > 99 ? "99+" : history.runs.length}
              </span>
            ) : null}
          </button>
        </div>
      ) : (
        <aside aria-label="Runs" className={cn("flex shrink-0 flex-col border-r border-neutral-800 bg-neutral-950", LIST_WIDTH[density])}>
          {list}
        </aside>
      )}
      {folded && listOpen ? (
        <>
          <div aria-hidden className="absolute inset-0 z-20 bg-black/30" onClick={() => setListOpen(false)} />
          <aside
            aria-label="Runs"
            className={cn(
              "wf-panel-in absolute bottom-0 left-0 top-0 z-30 flex max-w-[calc(100%-2rem)] flex-col border-r border-neutral-800 bg-neutral-950 shadow-2xl shadow-black/50",
              LIST_WIDTH.narrow
            )}
          >
            {list}
          </aside>
        </>
      ) : null}

      <div className="flex min-w-0 flex-1 flex-col">
        {entry ? (
          <>
            <RunHeader
              run={entry.summary}
              blocks={entry.blocks}
              now={now}
              actions={actions}
              onOpenRun={(id) => context.selectRun(id)}
              className="shrink-0 border-b border-neutral-800 bg-neutral-950"
            />
            <div className="relative min-h-0 flex-1">
              {definition && overlay ? (
                <GateCanvasContext.Provider value={view.gateCanvas}>
                  <StandaloneWorkflowCanvas
                    key={runId ?? "none"}
                    workflow={definition}
                    overlay={overlay}
                    readOnly
                    selection={{ nodeIds: blockId ? [blockId] : [], edgeIds: [] }}
                    onSelectionChange={(next) => {
                      if (next.nodeIds.length > 0) view.setPicked(next.nodeIds[next.nodeIds.length - 1]!);
                    }}
                    summaryContext={context.summaryContext}
                    minimap={false}
                  />
                </GateCanvasContext.Provider>
              ) : (
                <RunLoading entry={entry} />
              )}
              <FrozenNote entry={entry} onEdit={() => context.openEditor(blockId ?? undefined)} />
            </div>
          </>
        ) : (
          <NoRun loading={history.loading} hasRuns={history.runs.length > 0} onEditor={() => context.openEditor()} />
        )}
      </div>

      {entry && blockId ? (
        <aside aria-label="Block run details" className={cn("flex shrink-0 flex-col border-l border-neutral-800 bg-neutral-950", DETAILS_WIDTH[density])}>
          <BlockRunDetails
            key={`${entry.summary.id}:${blockId}`}
            api={view.api}
            entry={entry}
            nodeId={blockId}
            now={now}
            onOpenRun={(id) => context.selectRun(id)}
            className="min-h-0 flex-1 overflow-y-auto overscroll-contain"
          />
        </aside>
      ) : null}
    </div>
  );
};

/** A small, honest note: this is the definition the run used, not the draft. */
const FrozenNote: React.FC<{ entry: WorkflowRunEntry; onEdit: () => void }> = ({ entry, onEdit }) =>
  entry.detail ? (
    <div className="pointer-events-none absolute inset-x-3 top-3 flex">
      <button
        type="button"
        onClick={onEdit}
        title="The run used the workflow as it was when it started"
        className="pointer-events-auto inline-flex h-8 min-w-0 max-w-full items-center gap-1.5 rounded-lg border border-neutral-800 bg-neutral-900/90 px-2.5 text-xs text-neutral-400 shadow-lg shadow-black/20 backdrop-blur transition-colors hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:h-10"
      >
        <PencilRuler size={13} aria-hidden className="shrink-0" />
        <span className="truncate">
          As it ran {formatAgo(entry.summary.startedAt ?? entry.summary.queuedAt, Date.now())} · Edit the workflow
        </span>
      </button>
    </div>
  ) : null;

const RunLoading: React.FC<{ entry: WorkflowRunEntry }> = ({ entry }) => (
  <div role="status" className="flex h-full items-center justify-center gap-2 px-6 text-center text-xs text-neutral-500 [overflow-wrap:anywhere]">
    {entry.error ? null : <Loader2 size={13} aria-hidden className="shrink-0 motion-safe:animate-spin" />}
    {entry.error ? `Couldn't load the run: ${entry.error}` : "Loading the run…"}
  </div>
);

const NoRun: React.FC<{ loading: boolean; hasRuns: boolean; onEditor: () => void }> = ({ loading, hasRuns, onEditor }) => (
  <div className="flex h-full flex-1 flex-col items-center justify-center gap-3 px-6 text-center">
    <span className="flex h-11 w-11 items-center justify-center rounded-2xl bg-neutral-900 text-neutral-400 ring-1 ring-neutral-800">
      <History size={20} aria-hidden />
    </span>
    <div className="text-sm font-medium text-neutral-200">
      {loading ? "Loading runs…" : hasRuns ? "Pick a run to see how it went" : "No runs yet"}
    </div>
    {!loading && !hasRuns ? (
      <p className="max-w-xs text-xs leading-5 text-neutral-500">Run now starts one; an enabled workflow's triggers start the rest.</p>
    ) : null}
    <button
      type="button"
      onClick={onEditor}
      className="mt-1 inline-flex h-9 items-center gap-1.5 rounded-lg border border-neutral-800 px-3 text-xs font-medium text-neutral-300 transition-colors hover:bg-neutral-900 active:bg-neutral-800 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:h-11 coarse:px-4 coarse:text-[13px]"
    >
      Back to the editor
    </button>
  </div>
);

// ---------------------------------------------------------------------------
// Phone
// ---------------------------------------------------------------------------

const PhoneRuns: React.FC<WorkflowRunsModeProps> = (context) => {
  const view = useRunsView(context);
  const { history, entry, runId, now, definition, overlay, actions } = view;
  const [pane, setPane] = useState<PhoneRunPane>("timeline");
  const [listOpen, setListOpen] = useState(false);
  const [detailsFor, setDetailsFor] = useState<string | null>(null);
  /** The pass a timeline pass chip opened the step on (null: the latest). */
  const [detailsPass, setDetailsPass] = useState<number | null>(null);
  const scroller = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    setDetailsFor(null);
    scroller.current?.scrollTo?.({ top: 0 });
  }, [runId]);

  // A tab that is not shown holds no sheet open (a sheet is portaled over whatever is shown).
  useEffect(() => {
    if (!context.show) {
      setDetailsFor(null);
      setListOpen(false);
    }
  }, [context.show]);

  const openStep = (nodeId: string, pass?: number): void => {
    view.setPicked(nodeId);
    setDetailsPass(pass ?? null);
    setDetailsFor(nodeId);
  };

  // A gate asked for opens its step's sheet, where its card is.
  const focusedSeq = view.focused?.seq;
  const focusedNode = view.focused?.nodeId;
  useEffect(() => {
    if (focusedNode && context.show) {
      setListOpen(false);
      setDetailsFor(focusedNode);
    }
    // Once per request (`seq`), not on every re-render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [focusedSeq]);

  /** "Open session": the sheets close first, or the step sheet would cover the chat it opens. */
  const openSession = (sessionId: string): OpenSessionResult => {
    if (!isWorkflowSessionOpen(sessionId)) return "closed";
    setDetailsFor(null);
    setListOpen(false);
    return focusWorkflowSession(sessionId);
  };
  const detailsName = detailsFor ? (entry?.blocks[detailsFor]?.name ?? definition?.nodes.find((node) => node.id === detailsFor)?.name ?? "Step") : "";
  const summary = entry?.summary ?? null;
  const status = summary ? runStatusView(summary) : null;

  return (
    <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
      <div className="flex shrink-0 items-center gap-2 border-b border-neutral-800 px-3 py-2 short:py-1">
        <button
          type="button"
          onClick={() => setListOpen(true)}
          className="flex h-11 min-w-0 flex-1 items-center gap-2 rounded-xl border border-neutral-800 bg-neutral-900 px-3 text-left transition-colors hover:border-neutral-700 active:bg-neutral-800 focus:outline-none focus-visible:ring-2 focus-visible:ring-neutral-500 short:h-10"
          aria-label="All runs"
        >
          {status ? <StatusGlyph icon={status.icon} tone={status.tone} size={15} /> : <History size={15} aria-hidden className="text-neutral-500" />}
          <span className="min-w-0 flex-1 truncate text-[13.5px] font-medium text-neutral-100">
            {summary ? `${formatAgo(summary.startedAt ?? summary.queuedAt, now) || "now"} · ${status?.label}` : history.loading ? "Loading runs…" : "No runs yet"}
          </span>
          <span className="shrink-0 text-xs tabular-nums text-neutral-500">{history.runs.length > 0 ? `${history.runs.length} runs` : ""}</span>
          <ChevronDown size={15} aria-hidden className="shrink-0 text-neutral-500" />
        </button>
        {entry ? (
          <div role="radiogroup" aria-label="Show the run as" className="flex shrink-0 rounded-xl bg-neutral-900 p-1 ring-1 ring-neutral-800">
            {(
              [
                ["timeline", "Steps", ListTree],
                ["canvas", "Canvas", Network]
              ] as const
            ).map(([id, label, Icon]) => (
              <button
                key={id}
                type="button"
                role="radio"
                aria-checked={pane === id}
                aria-label={label}
                onClick={() => setPane(id)}
                title={label}
                className={cn(
                  "flex h-9 w-10 items-center justify-center rounded-lg transition-colors short:h-8",
                  "focus:outline-none focus-visible:ring-2 focus-visible:ring-neutral-500",
                  pane === id ? "bg-neutral-800 text-neutral-50" : "text-neutral-500 hover:text-neutral-300 active:text-neutral-200"
                )}
              >
                <Icon size={17} aria-hidden />
              </button>
            ))}
          </div>
        ) : null}
      </div>

      {!entry ? (
        <NoRun loading={history.loading} hasRuns={history.runs.length > 0} onEditor={() => context.openEditor()} />
      ) : pane === "canvas" ? (
        <div className="relative min-h-0 flex-1">
          {definition && overlay ? (
            <GateCanvasContext.Provider value={view.gateCanvas}>
              <StandaloneWorkflowCanvas
                key={`${runId}:canvas`}
                workflow={definition}
                overlay={overlay}
                readOnly
                selection={{ nodeIds: view.blockId ? [view.blockId] : [], edgeIds: [] }}
                onSelectionChange={(next) => {
                  const id = next.nodeIds[next.nodeIds.length - 1];
                  if (id) openStep(id);
                }}
                summaryContext={context.summaryContext}
                minimap={false}
                phone
              />
            </GateCanvasContext.Provider>
          ) : (
            <RunLoading entry={entry} />
          )}
        </div>
      ) : (
        <div ref={scroller} className="min-h-0 flex-1 overflow-y-auto overscroll-contain pb-6">
          {/* Wider than a phone (a tablet, a phone on its side): a readable measure. */}
          <div className="mx-auto w-full max-w-2xl">
            <RunHeader
              run={entry.summary}
              blocks={entry.blocks}
              now={now}
              actions={actions}
              variant="sheet"
              onOpenInCanvas={() => setPane("canvas")}
              onOpenRun={(id) => context.selectRun(id)}
              className="border-b border-neutral-800"
            />
            <RunTimeline entry={entry} now={now} selectedNodeId={detailsFor} onSelectBlock={openStep} variant="sheet" className="pt-2" />
          </div>
        </div>
      )}

      <WorkflowSheet
        open={listOpen}
        onClose={() => setListOpen(false)}
        label="Runs"
        title="Runs"
        subtitle={history.runs.length > 0 ? `${history.runs.length}${history.hasMore ? "+" : ""} runs, newest first` : undefined}
        size="full"
        scroll={false}
      >
        <RunsList
          runs={history.runs}
          selectedRunId={runId}
          onSelect={(id) => {
            context.selectRun(id);
            setListOpen(false);
          }}
          filter={view.filter}
          onFilterChange={view.setFilter}
          now={now}
          variant="sheet"
          loading={history.loading}
          error={history.error}
          onRetry={history.retry}
          hasMore={history.hasMore}
          loadingMore={history.loadingMore}
          moreError={history.moreError}
          onLoadMore={history.loadMore}
          className="min-h-0 flex-1 pb-3"
        />
      </WorkflowSheet>

      <WorkflowSheet
        open={entry !== null && detailsFor !== null}
        onClose={() => setDetailsFor(null)}
        label={`${detailsName} — run details`}
        title={null}
        size="full"
      >
        {entry && detailsFor ? (
          <BlockRunDetails
            key={`${entry.summary.id}:${detailsFor}`}
            api={view.api}
            entry={entry}
            nodeId={detailsFor}
            now={now}
            variant="sheet"
            {...(detailsPass !== null ? { initialPass: detailsPass } : {})}
            onOpenSession={openSession}
            onOpenRun={(id) => {
              setDetailsFor(null);
              context.selectRun(id);
            }}
            className="px-4 pb-6"
          />
        ) : null}
      </WorkflowSheet>
    </div>
  );
};
