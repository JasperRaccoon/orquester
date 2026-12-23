/**
 * One block on the canvas (workflows spec §7.2), one anatomy for all of them:
 *
 *     [glyph]  Name                 [state]
 *              what it does
 *              (a run: how it went)
 *                      a branch's name  o   one row per output, when it branches
 *
 * The state slot holds one thing: the run's status, else the validator's
 * count, else "Off", else a pin. The border repeats that state; the outline
 * outside it is the selection. In a run the second line says what the block is
 * doing now, or why it failed. Zoomed out, the name grows into the card, so a
 * graph is still read rather than guessed.
 *
 * The input port sits on the left, on the header's centre line, and so does a
 * plain block's output: a straight chain draws straight lines. An output with
 * nothing wired to it carries the "+" that adds and connects a block at once.
 */

import React, { memo, useMemo } from "react";
import { Handle, Position, useConnection, useStore, useStoreApi, type NodeProps, type Node } from "@xyflow/react";
import { AlertTriangle, Ban, Check, Clock, Hourglass, Pin, Plus, SkipForward, X, type LucideIcon } from "lucide-react";

import { acceptsInput, isTriggerType, outputHandles, workflowHandleLabel, type WorkflowGateChoiceColor, type WorkflowNode } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { accentClass, blockAgent } from "../../../lib/workflows/catalog-ui";
import { formatDuration } from "../../../lib/workflows/format";
import type { OverlayNodeState } from "../../../lib/workflows/overlay";
import { ActivityPulse } from "../../ui/activity-pulse";
import { Badge } from "../../ui/badge";
import { blockGlyph } from "../AddBlockMenu";
import { GateNodeSlot } from "../gates/GateNodeSlot";
import { blockAt, HANDLE_HIT, HANDLE_TOP, useCanvasActions, type BlockNodeData } from "./canvas-context";

export type BlockFlowNode = Node<BlockNodeData, "block">;

/** A gate choice's colour as a handle's paint (spec 2026-11-10 §6.1). */
const CHOICE_TONE: Partial<Record<WorkflowGateChoiceColor, { dot: string; text: string }>> = {
  primary: { dot: "var(--sem-info-400)", text: "text-info" },
  success: { dot: "var(--sem-ok-400)", text: "text-ok" },
  warning: { dot: "var(--sem-warn-400)", text: "text-warn" },
  danger: { dot: "var(--sem-danger-400)", text: "text-danger" }
};

/** The paint of an output handle's dot and label; a gate's choice takes its own colour. */
export function handleTone(handle: string, color?: WorkflowGateChoiceColor): { dot: string; text: string } {
  if (color && handle.startsWith("choice:")) return CHOICE_TONE[color] ?? { dot: "var(--n-400)", text: "text-neutral-300" };
  if (handle === "true") return { dot: "var(--sem-ok-400)", text: "text-ok" };
  if (handle === "error") return { dot: "var(--sem-danger-400)", text: "text-danger" };
  return { dot: "var(--n-400)", text: "text-neutral-300" };
}

const STATUS_VIEW: Record<
  OverlayNodeState["status"],
  { label: string; /** Null: the activity pulse, the app's one sign for "running now". */ icon: LucideIcon | null; tone: string; mark: string; card: string }
> = {
  pending: { label: "Pending", icon: Clock, tone: "text-neutral-400", mark: "text-neutral-500", card: "border-neutral-800" },
  queued: { label: "Queued", icon: Clock, tone: "text-neutral-300", mark: "bg-neutral-800 text-neutral-300", card: "border-neutral-600" },
  running: { label: "Running", icon: null, tone: "text-accent", mark: "", card: "wf-ring-running border-accent/80" },
  waiting: { label: "Waiting", icon: Hourglass, tone: "text-warn", mark: "bg-warn-soft/50 text-warn", card: "border-warn/70" },
  succeeded: { label: "Succeeded", icon: Check, tone: "text-ok", mark: "bg-ok-soft/50 text-ok", card: "border-ok/35" },
  failed: { label: "Failed", icon: X, tone: "text-danger", mark: "bg-danger-600 text-white", card: "border-danger/80" },
  skipped: { label: "Skipped", icon: SkipForward, tone: "text-neutral-500", mark: "text-neutral-500", card: "border-neutral-800" },
  cancelled: { label: "Cancelled", icon: Ban, tone: "text-neutral-400", mark: "bg-neutral-800 text-neutral-400", card: "border-neutral-700" }
};

/** The header's height: the glyph and two lines of text. Every port hangs from it. */
const HEADER = 60;
/** One output row. */
export const HANDLE_STEP = 24;

/** Where each output sits, from the card's top: rows under the header when it branches, else on the header. */
function handleTop(index: number, branching: boolean): number {
  return branching ? HEADER + HANDLE_STEP / 2 + index * HANDLE_STEP : HANDLE_TOP + index * 20;
}

/** How far out the canvas is: its text grows a step first, then gives way to the name alone. */
type Reading = "close" | "back" | "far" | "farthest";
const readingOf = (state: { transform: [number, number, number] }): Reading =>
  state.transform[2] < 0.4 ? "farthest" : state.transform[2] < 0.6 ? "far" : state.transform[2] < 0.88 ? "back" : "close";

/** Zoomed out a name fills the card: as large as fits on one line, else on two. Sizes in the canvas's own scale. */
function farName(name: string, room: number): React.CSSProperties {
  const oneLine = Math.floor(room / (Math.max(1, name.length) * 0.58));
  return oneLine >= 22 ? { fontSize: Math.min(26, oneLine), lineHeight: 1.1, whiteSpace: "nowrap" } : { fontSize: 22, lineHeight: 1.1 };
}

/** A block's name, broken at its underscores when it needs a second line. */
function breakable(name: string): React.ReactNode {
  return name.split("_").map((part, index) => (
    <React.Fragment key={index}>
      {index > 0 ? (
        <>
          _<wbr />
        </>
      ) : null}
      {part}
    </React.Fragment>
  ));
}

const OutputHandle: React.FC<{
  nodeId: string;
  handle: string;
  label: string;
  top: number;
  connected: boolean;
  hint: boolean;
  /** Its name is written in the card (a branching block). */
  row: boolean;
  /** A plain block's failure output: port and "+" wait for the pointer or the selection. */
  quiet: boolean;
  /** Zoomed out: the port alone. */
  bare: boolean;
  /** The run left by it (true), or by another output (false). */
  taken: boolean | null;
  /** The agent's outcome, in words, when this is the output it left by. */
  outcome: string | null;
  /** A gate choice's colour. */
  color?: WorkflowGateChoiceColor;
}> = ({ nodeId, handle, label, top, connected, hint, row, quiet, bare, taken, outcome, color }) => {
  const actions = useCanvasActions();
  const tone = handleTone(handle, color);
  const showPlus = !actions.readOnly && !connected;
  // Shown while the block is under the pointer, focused or selected. For a finger the port stays (a tap starts a
  // connection from it) and only its "+" waits for the selection.
  const reveal =
    "opacity-0 transition-opacity duration-150 focus-within:opacity-100 group-hover/block:opacity-100 group-[.is-selected]/block:opacity-100 motion-reduce:transition-none";
  const waits = quiet && !connected;
  return (
    // A zero-size anchor on the right edge at the handle's height.
    <div className={cn("absolute right-0 h-0 w-0", waits && !actions.touch && reveal)} style={{ top }}>
      <Handle
        type="source"
        position={Position.Right}
        id={handle}
        className={cn("wf-handle", connected && "is-wired")}
        style={{ ["--wf-handle-color" as string]: tone.dot }}
        aria-label={`${label} output`}
        onClick={
          actions.touch && actions.startTapConnect
            ? (event) => {
                event.stopPropagation();
                actions.startTapConnect?.({ nodeId, handle });
              }
            : undefined
        }
      />
      {row && !bare ? (
        <span
          className={cn(
            "pointer-events-none absolute right-3.5 max-w-[196px] -translate-y-1/2 select-none truncate text-xs font-medium",
            tone.text,
            taken === false && "opacity-45"
          )}
          title={outcome ?? undefined}
          aria-label={outcome ?? undefined}
        >
          {label}
        </span>
      ) : null}
      {showPlus && !bare ? (
        <div
          className={cn("nodrag nopan absolute top-0 flex -translate-y-1/2 items-center", waits && actions.touch && "hidden group-[.is-selected]/block:flex")}
          style={{ left: HANDLE_HIT / 2 - 7 }}
        >
          <span aria-hidden className="h-px w-5 bg-neutral-700" />
          {quiet ? <span className="select-none whitespace-nowrap pl-1 pr-1.5 text-xs font-medium text-danger">On failure</span> : null}
          <button
            type="button"
            aria-label={`Add a block after ${row || quiet ? label : "this block"}`}
            title={row || quiet ? `Add a block here (${label})` : "Add a block here"}
            onClick={(event) => {
              event.stopPropagation();
              const rect = (event.currentTarget as HTMLElement).getBoundingClientRect();
              actions.openAddMenu({
                clientPoint: { x: rect.right + 6, y: rect.top },
                from: { nodeId, handle }
              });
            }}
            className={cn(
              // A touch screen reaches past the 20 px button (`after:` widens the hit area, not the drawing).
              "relative flex h-5 w-5 items-center justify-center rounded-full border border-neutral-700 bg-neutral-900 text-neutral-400",
              "after:absolute after:-inset-1 after:content-[''] coarse:after:-inset-2",
              "transition-[color,background-color,border-color,transform] duration-150 hover:border-accent hover:bg-accent-solid hover:text-accent-ink active:scale-90 motion-reduce:transition-none",
              "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
              hint && "wf-add-hint border-accent text-accent"
            )}
          >
            <Plus size={12} strokeWidth={2.25} aria-hidden />
          </button>
        </div>
      ) : null}
    </div>
  );
};

/** A gate's `choice:<id>` handle's colour, as configured. */
function choiceColor(node: WorkflowNode, handle: string): WorkflowGateChoiceColor | undefined {
  if (node.type !== "gate" || !handle.startsWith("choice:")) return undefined;
  return node.config.choices.find((choice) => `choice:${choice.id}` === handle)?.color;
}

/** What a run adds under the summary: the state in a word, then its numbers. */
function RunLine({ overlay }: { overlay: OverlayNodeState }): React.ReactElement {
  const view = STATUS_VIEW[overlay.status];
  const bits: string[] = [];
  if (overlay.durationMs !== undefined) bits.push(formatDuration(overlay.durationMs) || "0s");
  // A loop ran it again (spec 2026-11-10 §7.4): which pass this is.
  if (overlay.pass !== undefined && (overlay.passCount ?? 1) > 1) bits.push(`pass ${overlay.pass}`);
  if (overlay.attempt > 1) bits.push(`try ${overlay.attempt}`);
  if (overlay.accountLabel) bits.push(overlay.accountLabel);
  if (overlay.hopCount && overlay.hopCount > 1) bits.push(`${overlay.hopCount} hops`);
  return (
    <div className="flex min-w-0 items-center gap-1.5 pb-2.5 pl-[60px] pr-3 text-xs tabular-nums">
      <span className={cn("shrink-0 font-medium", view.tone)}>{view.label}</span>
      {bits.length > 0 ? <span className="min-w-0 truncate text-neutral-400">{bits.join(" · ")}</span> : null}
      {overlay.outcome && !overlay.outcome.final ? <ReportedOutcome label={overlay.outcome.label} /> : null}
      {overlay.pinned ? <Pin size={11} className="ml-auto shrink-0 text-neutral-500" aria-label="Pinned output" /> : null}
    </div>
  );
}

/** What a running agent has reported so far (spec 2026-11-10 §5); once it finishes, its output row says it. */
function ReportedOutcome({ label }: { label: string }): React.ReactElement {
  const text = `Reported so far: ${label}`;
  return (
    <span className="ml-auto max-w-[45%] shrink-0 truncate rounded border border-dashed border-neutral-600 px-1 leading-4 text-neutral-300" title={text} aria-label={text}>
      {label}
    </span>
  );
}

/** The run's status as one mark, always in the same corner. */
const StatusMark: React.FC<{ status: OverlayNodeState["status"]; large: boolean }> = ({ status, large }) => {
  const view = STATUS_VIEW[status];
  const Icon = view.icon;
  return (
    <span
      key={status}
      aria-hidden
      className={cn("flex shrink-0 animate-pop-in items-center justify-center rounded-full motion-reduce:animate-none", large ? "h-8 w-8" : "h-5 w-5", view.mark)}
    >
      {Icon ? <Icon size={large ? 20 : 12} strokeWidth={2.5} /> : <ActivityPulse size={large ? 20 : 12} />}
    </span>
  );
};

/** While a connection is dragged: the block it leaves, one it may enter (or is over), one it may not. */
type ConnectState = "from" | "valid" | "over" | "refused";

function useConnectState(nodeId: string): ConnectState | null {
  const actions = useCanvasActions();
  // Primitives, so a card renders again only when its own part in the connection changes.
  const origin = useConnection((c) => (c.inProgress && c.fromHandle?.type === "source" ? `${c.fromNode.id}\u0000${c.fromHandle.id ?? ""}` : null));
  const store = useStoreApi();
  const over = useConnection((c) => c.inProgress && (c.toNode?.id ?? blockAt(store.getState().nodeLookup, c.to)) === nodeId);
  return useMemo(() => {
    if (origin === null) return null;
    const [source = "", sourceHandle = ""] = origin.split("\u0000");
    if (source === nodeId) return "from";
    const verdict = actions.classifyConnection({ source, sourceHandle: sourceHandle || null, target: nodeId });
    if (!verdict) return null;
    return verdict.kind === "refused" ? "refused" : over ? "over" : "valid";
    // The rules read the graph, which does not change while a connection is dragged.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [origin, over, nodeId]);
}

function BlockNodeView({ id, data, selected }: NodeProps<BlockFlowNode>): React.ReactElement {
  const { node, summary, problems, overlay, runView, connected, fed, pinned, hint, connectRole = null, triggerError = null } = data;
  const reading = useStore(readingOf);
  const connect = useConnectState(id);
  const trigger = isTriggerType(node.type);
  const handles = outputHandles(node);
  // success/failure blocks: a port each on the header; a branching block names every output on a row of its own.
  const branching = handles.some((handle) => handle !== "success" && handle !== "error");
  const errors = problems.filter((problem) => problem.severity === "error");
  const first = errors[0] ?? problems.find((problem) => problem.severity === "warning");
  const count = errors.length > 0 ? errors.length : problems.filter((problem) => problem.severity === "warning").length;
  const status = overlay ? STATUS_VIEW[overlay.status] : null;
  const unreached = runView && !overlay;
  const close = reading === "close" || reading === "back";
  const back = reading === "back";
  // In a run the line under the name is the block's latest word: why it failed, what it is doing.
  const failure = overlay?.status === "failed" ? overlay.errorMessage : undefined;
  const said = failure ?? overlay?.activity;
  const line = said ?? (triggerError && !overlay ? "Last check failed" : summary);
  const lineTitle = said ?? (triggerError && !overlay ? `Last check failed: ${triggerError}` : summary);

  const state = overlay ? (
    <StatusMark status={overlay.status} large={!close} />
  ) : first ? (
    <Badge
      tone={errors.length > 0 ? "danger" : "warn"}
      className={cn("gap-0.5 px-1", !close && "h-8 min-w-8 text-title")}
      title={first.message}
      role="img"
      aria-label={`${count} ${errors.length > 0 ? "problems" : "warnings"}: ${first.message}`}
    >
      {close ? <AlertTriangle size={11} aria-hidden /> : null}
      {count}
    </Badge>
  ) : node.disabled ? (
    <Badge>Off</Badge>
  ) : pinned ? (
    <Pin size={12} className="mt-1 shrink-0 text-neutral-500" aria-label="Pinned output" />
  ) : null;

  return (
    <div
      data-connect={connect ?? undefined}
      className={cn(
        "wf-block group/block relative w-[240px] rounded-xl border bg-neutral-900 shadow-md",
        accentClass(node.type),
        selected && "is-selected",
        status ? status.card : errors.length > 0 ? "border-danger/50" : "border-neutral-700/80 hover:border-neutral-600",
        node.disabled && "wf-block-disabled opacity-60",
        (unreached || overlay?.status === "skipped") && "opacity-45",
        connect === "refused" && "opacity-35",
        connectRole === "source" && "border-accent",
        connectRole === "valid" && "wf-connect-target border-accent",
        connectRole === "invalid" && "opacity-35"
      )}
      style={trigger ? { borderTopLeftRadius: HEADER / 2, borderBottomLeftRadius: HEADER / 2 } : undefined}
    >
      {acceptsInput(node) ? (
        <Handle type="target" position={Position.Left} className={cn("wf-handle", fed && "is-wired")} style={{ top: HANDLE_TOP }} aria-label="Input" />
      ) : null}

      <div className={cn("flex h-[58px] items-center gap-3 pl-3 pr-2.5", !close && "invisible")}>
        <span
          aria-hidden
          className={cn(
            "flex h-9 w-9 shrink-0 items-center justify-center bg-neutral-800/80 text-[rgb(var(--wf-accent))]",
            trigger ? "rounded-full" : "rounded-lg"
          )}
        >
          {blockGlyph(node.type, blockAgent(node), 17)}
        </span>
        <div className="min-w-0 flex-1">
          <div className={cn("truncate font-medium leading-5 text-neutral-50", back ? "text-base" : "text-sm")} title={node.name}>
            {node.name}
          </div>
          <div
            className={cn(
              "truncate leading-[1.125rem]",
              back ? "text-ui" : "text-xs",
              failure ? "text-danger" : overlay?.activity ? "text-neutral-300" : triggerError && !overlay ? "text-warn" : "text-neutral-400"
            )}
            title={lineTitle}
          >
            {line || "\u00a0"}
          </div>
        </div>
        {state ? <span className="flex h-9 shrink-0 items-start">{state}</span> : null}
      </div>
      {!close ? (
        // Zoomed out: the glyph, the name and the state, at a size that survives the scale.
        <div className={cn("pointer-events-none absolute inset-x-0 top-0 flex items-center gap-2 px-3", branching || node.type === "gate" ? "h-[58px]" : "h-full")}>
          {reading === "far" ? (
            <span aria-hidden className="shrink-0 text-[rgb(var(--wf-accent))]">
              {blockGlyph(node.type, blockAgent(node), 26)}
            </span>
          ) : null}
          <span
            className="line-clamp-2 min-w-0 flex-1 font-medium text-neutral-50 [overflow-wrap:anywhere]"
            style={farName(node.name, 214 - (reading === "far" ? 34 : 0) - (state ? 40 : 0))}
          >
            {breakable(node.name)}
          </span>
          {state}
        </div>
      ) : null}

      {branching ? <div aria-hidden style={{ height: handles.length * HANDLE_STEP + (overlay ? 2 : 8) }} /> : null}
      {overlay ? <div className={cn(!close && "invisible", branching && "pt-0.5")}><RunLine overlay={overlay} /></div> : null}
      {runView ? (
        <div className="px-3 empty:hidden [&>*]:mb-3">
          <GateNodeSlot nodeId={id} gateBlock={node.type === "gate"} />
        </div>
      ) : null}

      {handles.map((handle, index) => {
        const label = workflowHandleLabel(node, handle);
        const wired = connected.includes(handle);
        const left = overlay?.handle ? overlay.handle === handle : null;
        return (
          <OutputHandle
            key={handle}
            nodeId={id}
            handle={handle}
            label={label}
            top={handleTop(index, branching)}
            connected={wired}
            hint={hint && index === 0}
            row={branching}
            quiet={!branching && handle === "error"}
            bare={!close}
            taken={left}
            outcome={left && overlay?.outcome?.final ? `Outcome: ${overlay.outcome.label}` : null}
            color={choiceColor(node, handle)}
          />
        );
      })}
    </div>
  );
}

export const BlockNode = memo(BlockNodeView);
