/**
 * The editor tab's Runs mode:
 *
 * - **Desktop:** the runs list (live, filterable, paged) on the left — folded
 *   to a rail that opens it over the run when the tab is narrow; the selected
 *   run's header (how it stands and why, its trigger and timing, Decide /
 *   Cancel / Retry / Retry from failed block / Delete temp project) over its
 *   steps as a timeline — or, one switch away, its FROZEN definition drawn
 *   read-only with the run overlay (click a step or a block to select it); the
 *   selected block's run details on the right — its failed, live or last block
 *   by default.
 * - **Phone:** what waits for the user first, then the run's step timeline
 *   (tap a step → its details in a sheet, with Open session), the runs list
 *   one tap away in a sheet, and the canvas overlay one tap away.
 *
 * Live runs stay current through the workflows store (`useWorkflowRun`). A
 * retry selects the run it started.
 */

import React, { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { ChevronDown, History, ListTree, Network, PanelLeftClose, PencilRuler } from "lucide-react";

import { isGateWaiting, isRunActive, type WorkflowRunSummary } from "@orquester/api";

import { useApi } from "../../context/orquester-context";
import { useElementWidth } from "../../hooks/use-element-width";
import { cn } from "../../lib/cn";
import type { NodeSummaryContext } from "../../lib/workflows/catalog-ui";
import { relativeTime } from "../../lib/relative-time";
import { pendingGateFocus, subscribeGateFocus, takeGateFocus } from "../../lib/workflows/gate-focus";
import { useRunGates } from "../../lib/workflows/gate-hooks";
import { useWorkflowRun, useWorkflowRunError } from "../../lib/workflows/hooks";
import { deriveRunOverlay } from "../../lib/workflows/overlay";
import { runStatusView, runTimeline, type RunStatusFilter } from "../../lib/workflows/run-view";
import { pickBlockId, pickRunId, type PhoneRunPane } from "../../lib/workflows/runs-mode";
import { loadWorkflowRun, type WorkflowRunEntry } from "../../lib/workflows/store";
import { EmptyState } from "../main/EmptyState";
import { Button } from "../ui/button";
import { IconButton } from "../ui/icon-button";
import { Segmented, type SegmentedOption } from "../ui/segmented";
import { SkeletonRows } from "../ui/skeleton";
import { StandaloneWorkflowCanvas } from "./canvas/WorkflowCanvas";
import { GateDecision } from "./gates/GateDecision";
import { GateCanvasContext, type GateCanvasValue } from "./gates/GateNodeSlot";
import { usePhoneLayout } from "./phone/phone-context";
import { WorkflowSheet } from "./phone/WorkflowSheet";
import { BlockRunDetails } from "./runs/BlockRunDetails";
import { focusWorkflowSession, isWorkflowSessionOpen, type OpenSessionResult } from "./runs/open-run";
import { RunHeader } from "./runs/RunHeader";
import { RunsList } from "./runs/RunsList";
import { RunTimeline } from "./runs/RunTimeline";
import { FOCUS_RING, startedByText, StatusGlyph, useNow, type WorkflowRunsApi } from "./runs/shared";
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
  const client = useApi();
  const api = client as unknown as WorkflowRunsApi;
  const history = useRunHistory(api, context.workflowId);
  const runId = pickRunId(context.runId, history.runs);
  const entry = useWorkflowRun(runId);
  const runError = useWorkflowRunError(runId);
  const reloadRun = useCallback(() => {
    if (runId) void loadWorkflowRun(client, runId, { force: true });
  }, [client, runId]);
  const live = entry ? isRunActive(entry.summary.status) : history.runs.some((run) => isRunActive(run.status));
  useRunOnScreen(entry ? runId : null, context.show, entry !== null && !isRunActive(entry.summary.status));
  const now = useNow(live);
  const [picked, setPicked] = useState<string | null>(null);
  /** The pass a step's pass chip asked for (null: the latest). */
  const [pass, setPass] = useState<number | null>(null);
  /** How often a block was opened: opening the one on screen again leaves the pass picked in its details. */
  const [opened, setOpened] = useState(0);
  const pick = useCallback((nodeId: string | null, nodePass?: number): void => {
    setPicked(nodeId);
    setPass(nodePass ?? null);
    setOpened((count) => count + 1);
  }, []);
  useEffect(() => pick(null), [runId, pick]);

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
    pick(gate.nodeId);
    setFocused((current) => ({ nodeId: gate.nodeId, seq: (current?.seq ?? 0) + 1 }));
  }, [runId, focusGateId, gates, context.show, pick]);

  const gateCanvas = useMemo<GateCanvasValue | null>(
    () => (runId ? { runId, definition, loopLimits: loopLimits ?? null, now } : null),
    [runId, definition, loopLimits, now]
  );
  /** The decisions of this run that wait for the user, the oldest first. */
  const waiting = useMemo(
    () =>
      Object.values(gates)
        .filter((gate) => isGateWaiting(gate) && gate.phase === "person")
        .sort((a, b) => Date.parse(a.openedAt) - Date.parse(b.openedAt)),
    [gates]
  );
  return { api, history, runId, entry, runError, reloadRun, now, definition, items, overlay, blockId, pick, pass, opened, actions, filter, setFilter, focused, gateCanvas, waiting };
}

const RUN_PANES: ReadonlyArray<SegmentedOption<PhoneRunPane>> = [
  { value: "timeline", label: "Steps", icon: <ListTree size={14} aria-hidden /> },
  { value: "canvas", label: "Canvas", icon: <Network size={14} aria-hidden /> }
];
const PHONE_RUN_PANES = RUN_PANES.map((option) => ({ ...option, iconOnly: true }));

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

/** Steps or canvas, kept while the user goes from run to run and tab to tab. Memory only. */
let rememberedPane: PhoneRunPane = "timeline";

const DesktopRuns: React.FC<WorkflowRunsModeProps> = (context) => {
  const view = useRunsView(context);
  const { history, entry, runId, now, definition, overlay, blockId, actions, waiting } = view;
  const [pane, setPaneState] = useState<PhoneRunPane>(rememberedPane);
  const setPane = (next: PhoneRunPane): void => {
    rememberedPane = next;
    setPaneState(next);
  };
  const [measure, measured] = useElementWidth<HTMLDivElement, RunsDensity>(runsDensityOf);
  const density = measured ?? "wide";
  const folded = density === "narrow";
  // Nothing to list, and nothing wrong with the list: one empty screen, not two.
  const empty = !entry && !history.loading && !history.error && history.runs.length === 0;
  // Folded, the list opens over the run; picking a run (or Escape, or a click beside it) closes it.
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
      <div className="flex h-11 shrink-0 items-center gap-2 pl-4 pr-2 text-ui font-medium text-neutral-100">
        Runs
        <span className="text-xs font-normal tabular-nums text-neutral-500">
          {history.runs.length > 0 ? `${history.runs.length}${history.hasMore ? "+" : ""}` : ""}
        </span>
        {folded ? (
          <IconButton label="Hide the runs" className="ml-auto" onClick={() => setListOpen(false)}>
            <PanelLeftClose size={15} aria-hidden />
          </IconButton>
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

  // The decision is already on screen when its step is the one shown.
  const gateNode = waiting[0]?.nodeId ?? null;
  const decide = gateNode && gateNode !== blockId ? () => view.pick(gateNode) : undefined;

  return (
    <div ref={measure} className="relative flex min-h-0 min-w-0 flex-1">
      {empty ? null : folded ? (
        <div className="flex w-11 shrink-0 flex-col items-center border-r border-neutral-800 bg-neutral-950 py-2 coarse:w-14">
          <IconButton
            label={`Show the runs${history.runs.length > 0 ? ` (${history.runs.length})` : ""}`}
            title="Runs"
            tooltipSide="right"
            aria-expanded={listOpen}
            onClick={() => setListOpen((open) => !open)}
            className={cn("relative h-8 w-8", listOpen && "bg-neutral-800 text-neutral-50")}
          >
            <History size={16} aria-hidden />
            {history.runs.some((run) => (run.pendingPersonGates ?? 0) > 0) ? (
              <span aria-hidden className="absolute right-1 top-1 h-1.5 w-1.5 rounded-full bg-warn" />
            ) : null}
          </IconButton>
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
              "wf-panel-in absolute bottom-0 left-0 top-0 z-30 flex max-w-[calc(100%-2rem)] flex-col border-r border-neutral-800 bg-neutral-950 shadow-2xl",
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
              onDecide={decide}
              aside={<Segmented size="sm" label="Show the run as" options={RUN_PANES} value={pane} onChange={setPane} />}
              className="shrink-0 border-b border-neutral-800 bg-neutral-950"
            />
            <div className="relative min-h-0 flex-1">
              {pane === "timeline" ? (
                <div
                  key={`${runId ?? "none"}:steps`}
                  className="h-full animate-rise overflow-y-auto overscroll-contain motion-reduce:animate-none"
                >
                  <RunTimeline
                    entry={entry}
                    now={now}
                    selectedNodeId={blockId}
                    onSelectBlock={view.pick}
                    className="mx-auto max-w-3xl pt-2"
                  />
                </div>
              ) : definition && overlay ? (
                <GateCanvasContext.Provider value={view.gateCanvas}>
                  <StandaloneWorkflowCanvas
                    key={runId ?? "none"}
                    workflow={definition}
                    overlay={overlay}
                    readOnly
                    selection={{ nodeIds: blockId ? [blockId] : [], edgeIds: [] }}
                    onSelectionChange={(next) => {
                      // A click on a connection reports the block already on screen: that opens nothing.
                      const nodeId = next.nodeIds[next.nodeIds.length - 1];
                      if (nodeId && nodeId !== blockId) view.pick(nodeId);
                    }}
                    summaryContext={context.summaryContext}
                    minimap={false}
                  />
                </GateCanvasContext.Provider>
              ) : (
                <RunLoading error={entry.error} onRetry={view.reloadRun} />
              )}
              {pane === "canvas" ? <FrozenNote entry={entry} onEdit={() => context.openEditor(blockId ?? undefined)} /> : null}
            </div>
          </>
        ) : runId ? (
          <RunLoading error={view.runError} onRetry={view.reloadRun} />
        ) : (
          <NoRun loading={history.loading} failed={history.error !== null} onEditor={() => context.openEditor()} />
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
            {...(view.pass !== null ? { initialPass: view.pass } : {})}
            opened={view.opened}
            onEdit={() => context.openEditor(blockId)}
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
        className={cn(
          "pointer-events-auto inline-flex h-7 min-w-0 max-w-full items-center gap-1.5 rounded-md bg-neutral-900/90 px-2 text-xs text-neutral-400 transition-colors duration-150 can-hover:hover:text-neutral-100 coarse:h-10",
          FOCUS_RING
        )}
      >
        <PencilRuler size={13} aria-hidden className="shrink-0" />
        <span className="truncate">
          As it ran {relativeTime(entry.summary.startedAt ?? entry.summary.queuedAt)} · Edit the workflow
        </span>
      </button>
    </div>
  ) : null;

const RunLoading: React.FC<{ error: string | null; onRetry: () => void }> = ({ error, onRetry }) =>
  error ? (
    <EmptyState
      title="Couldn't load the run"
      description={error}
      action={
        <Button type="button" variant="secondary" onClick={onRetry}>
          Try again
        </Button>
      }
    />
  ) : (
    <div className="p-4">
      <SkeletonRows rows={4} label="Loading the run" />
    </div>
  );

const NoRun: React.FC<{ loading: boolean; failed: boolean; onEditor: () => void }> = ({ loading, failed, onEditor }) => {
  if (loading) {
    return (
      <div className="flex-1 p-4">
        <SkeletonRows rows={5} label="Loading the runs" />
      </div>
    );
  }
  const back = (
    <Button type="button" variant="secondary" onClick={onEditor}>
      Back to the editor
    </Button>
  );
  if (failed) return <EmptyState title="Couldn't load the runs" action={back} />;
  return (
    <EmptyState
      mascot="asleep"
      title="No runs yet"
      description="Run now starts one. Once the workflow is on, its triggers start the rest."
      action={back}
    />
  );
};

// ---------------------------------------------------------------------------
// Phone
// ---------------------------------------------------------------------------

const PhoneRuns: React.FC<WorkflowRunsModeProps> = (context) => {
  const view = useRunsView(context);
  const { history, entry, runId, now, definition, overlay, actions, waiting } = view;
  const [pane, setPane] = useState<PhoneRunPane>("timeline");
  const [listOpen, setListOpen] = useState(false);
  const [detailsFor, setDetailsFor] = useState<string | null>(null);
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
    view.pick(nodeId, pass);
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
  }, [focusedSeq]);

  /** "Open session": the sheets close first, or the step sheet would cover the chat it opens. */
  const openSession = (sessionId: string): OpenSessionResult => {
    if (!isWorkflowSessionOpen(sessionId)) return "closed";
    setDetailsFor(null);
    setListOpen(false);
    return focusWorkflowSession(sessionId);
  };
  const detailsName = detailsFor ? (entry?.blocks[detailsFor]?.name ?? definition?.nodes.find((node) => node.id === detailsFor)?.name ?? "Step") : "";
  const summary = entry?.summary ?? history.runs.find((run) => run.id === runId) ?? null;

  return (
    <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
      <div className="flex shrink-0 items-center gap-2 border-b border-neutral-800 px-3 py-2 short:py-1">
        <RunPicker run={summary} loading={history.loading} count={history.runs.length} more={history.hasMore} now={now} onOpen={() => setListOpen(true)} />
        {entry ? <Segmented label="Show the run as" options={PHONE_RUN_PANES} value={pane} onChange={setPane} /> : null}
      </div>

      {!entry && runId ? (
        <RunLoading error={view.runError} onRetry={view.reloadRun} />
      ) : !entry ? (
        <NoRun loading={history.loading} failed={history.error !== null} onEditor={() => context.openEditor()} />
      ) : pane === "canvas" ? (
        <div className="relative min-h-0 flex-1">
          {definition && overlay ? (
            <GateCanvasContext.Provider value={view.gateCanvas}>
              <StandaloneWorkflowCanvas
                key={`${runId}:canvas`}
                workflow={definition}
                overlay={overlay}
                readOnly
                // Only the block whose sheet is open: a tap on a connection reports the selected
                // block again, and a tap on a selected block reports nothing.
                selection={{ nodeIds: detailsFor ? [detailsFor] : [], edgeIds: [] }}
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
            <RunLoading error={entry.error} onRetry={view.reloadRun} />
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
              decision={waiting.map((gate) => (
                <GateDecision
                  key={gate.gateId}
                  gate={gate}
                  definition={definition}
                  loopLimits={entry.loopLimits}
                  variant="sheet"
                  now={now}
                  context={gate.nodeName}
                />
              ))}
              onOpenRun={(id) => context.selectRun(id)}
            />
            <RunTimeline entry={entry} now={now} selectedNodeId={detailsFor} onSelectBlock={openStep} variant="sheet" className="border-t border-neutral-800 pt-2" />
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
            {...(view.pass !== null ? { initialPass: view.pass } : {})}
            opened={view.opened}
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

/** The run on screen, as the button that opens the list of them all. How it went is the header's, right below. */
const RunPicker: React.FC<{
  run: WorkflowRunSummary | null;
  loading: boolean;
  count: number;
  more: boolean;
  now: number;
  onOpen: () => void;
}> = ({ run, loading, count, more, now, onOpen }) => (
  <button
    type="button"
    aria-label="All runs"
    onClick={onOpen}
    className={cn(
      "flex h-10 min-w-0 flex-1 items-center gap-2 rounded-lg bg-neutral-800/50 px-3 text-left transition-colors duration-150 active:bg-neutral-800",
      FOCUS_RING
    )}
  >
    {run ? (
      <StatusGlyph icon={runStatusView(run).icon} size={15} asks={(run.pendingPersonGates ?? 0) > 0} />
    ) : (
      <History size={15} aria-hidden className="text-neutral-500" />
    )}
    <span className="min-w-0 flex-1 truncate text-ui font-medium text-neutral-100">
      {run ? `${startedByText(run)} · ${relativeTime(run.startedAt ?? run.queuedAt, now) || "now"}` : loading ? "Loading the runs" : "No runs yet"}
    </span>
    {count > 1 ? (
      <span className="shrink-0 text-xs tabular-nums text-neutral-400">
        {count}
        {more ? "+" : ""}
      </span>
    ) : null}
    <ChevronDown size={15} aria-hidden className="shrink-0 text-neutral-500" />
  </button>
);
