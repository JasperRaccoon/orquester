/**
 * An edge on the canvas: a smooth step with rounded corners from the dot of
 * an output to the dot of an input (handles have a 28 px hit area, so the
 * path is pulled in to their centres). Failure edges are red and dashed;
 * branch edges are named in their block (and by a chip while in focus).
 * Hovered, an edge offers "+" (insert a block here) and "×" (delete).
 *
 * In a run view the way the run went is laid over the graph: an edge fills
 * from its source as the run takes it, work travels along the one into a
 * running block, an edge not reached yet is quiet and a closed one fades.
 *
 * A loop edge (spec 2026-11-10 §7.4) is dashed and routed back above the
 * blocks it runs again (`loop-path`), and always labelled: "↺ changes · max
 * 2" in the editor — a button that opens its settings — and "↺ changes · 1/2"
 * in a run, faded once the loop is used up. An edge the validator flags
 * carries a marker with the problem. While a connection is dragged, the line
 * says what dropping it makes: a loop back, or why it cannot connect.
 */

import React, { memo, useMemo, useRef } from "react";
import {
  BaseEdge,
  EdgeLabelRenderer,
  getSmoothStepPath,
  Position,
  useStore,
  type ConnectionLineComponentProps,
  type Edge,
  type EdgeProps,
  type Node,
  type ReactFlowState
} from "@xyflow/react";
import { AlertCircle, AlertTriangle, Plus, X } from "lucide-react";

import { cn } from "../../../lib/cn";
import { blockAt, HANDLE_HIT, HANDLE_TOP, useCanvasActions, type EdgeData } from "./canvas-context";
import { loopEdgePath, loopLane, type Box } from "./loop-path";

export type WorkflowFlowEdge = Edge<EdgeData, "wf">;

const INSET = HANDLE_HIT / 2;

function pathClass(data: EdgeData | undefined): string {
  const overlay = data?.overlay ?? null;
  // Loop edges paint their own path; a forward edge gets a `RunProgress` over it.
  if (overlay === "active") return data?.parked ? "wf-edge-taken" : "wf-edge-active";
  if (overlay === "taken") return "wf-edge-taken";
  if (overlay === "dead") return "wf-edge-dead";
  if (data?.runView) return "wf-edge-idle";
  if (data?.problem) return data.problem.severity === "error" ? "wf-edge-problem" : "wf-edge-warning";
  if (data?.handle === "error") return "wf-edge-error";
  return "";
}

/** What a run did to a forward edge, drawn over it: filled as it is taken, travelling while its block works. */
const RunProgress: React.FC<{ path: string; overlay: "taken" | "active"; parked: boolean; arrived: boolean }> = ({ path, overlay, parked, arrived }) => {
  const working = overlay === "active" && !parked;
  return (
    <g aria-hidden>
      <path d={path} pathLength={1} className={cn("wf-edge-progress", working && "is-active", arrived && "is-arriving")} />
      {working ? <path d={path} pathLength={1} className="wf-edge-comet" /> : null}
    </g>
  );
};

// A touch screen reaches past the 24 px button: `after:` widens the hit area, not the drawing.
const TOOL_BUTTON =
  "relative flex h-6 w-6 items-center justify-center rounded-md text-neutral-300 transition-colors active:bg-neutral-700 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:after:absolute coarse:after:-inset-2 coarse:after:content-['']";

/** "+" (insert a block on the edge) and "×" (delete it), while it is hovered or selected. */
const EdgeTools: React.FC<{ id: string; loop: boolean }> = ({ id, loop }) => {
  const actions = useCanvasActions();
  return (
    <span className="flex animate-fade-in items-center rounded-lg border border-neutral-700 bg-neutral-900 p-px shadow-md motion-reduce:animate-none">
      <button
        type="button"
        aria-label={loop ? "Insert a block before the loop goes back" : "Insert a block on this connection"}
        title="Insert a block"
        onClick={(event) => {
          event.stopPropagation();
          const rect = (event.currentTarget as HTMLElement).getBoundingClientRect();
          actions.openAddMenu({ clientPoint: { x: rect.left, y: rect.bottom + 4 }, intoEdgeId: id });
        }}
        className={cn(TOOL_BUTTON, "hover:bg-neutral-800 hover:text-neutral-50")}
      >
        <Plus size={13} />
      </button>
      <button
        type="button"
        aria-label={loop ? "Delete this loop" : "Delete this connection"}
        title={loop ? "Delete loop" : "Delete connection"}
        onClick={(event) => {
          event.stopPropagation();
          actions.deleteEdge(id);
        }}
        className={cn(TOOL_BUTTON, "hover:bg-danger-soft/50 hover:text-danger")}
      >
        <X size={13} />
      </button>
    </span>
  );
};

/**
 * The validator's problem on an edge, as a marker that opens the edge (when it can be edited).
 * On a touch screen the 20 px dot sits in a 40 px target.
 */
export const ProblemMarker: React.FC<{ id: string; problem: NonNullable<EdgeData["problem"]> }> = ({ id, problem }) => {
  const actions = useCanvasActions();
  const error = problem.severity === "error";
  const Icon = error ? AlertCircle : AlertTriangle;
  const dot = cn(
    "flex h-5 w-5 items-center justify-center rounded-full shadow-md",
    error ? "bg-danger-600 text-white" : "bg-warn-500 text-neutral-950"
  );
  const label = `${error ? "Problem" : "Warning"}: ${problem.message}`;
  if (actions.readOnly || !actions.openEdge) {
    return (
      <span role="img" aria-label={label} title={problem.message} className={dot}>
        <Icon size={11} aria-hidden />
      </span>
    );
  }
  return (
    <button
      type="button"
      aria-label={`${label} — open this connection`}
      title={problem.message}
      onClick={(event) => {
        event.stopPropagation();
        actions.openEdge?.(id);
      }}
      className={cn(
        "flex shrink-0 items-center justify-center rounded-full focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
        actions.touch ? "h-10 w-10" : "h-5 w-5"
      )}
    >
      <span aria-hidden className={dot}>
        <Icon size={11} />
      </span>
    </button>
  );
};

function WorkflowEdgeView(props: EdgeProps<WorkflowFlowEdge>): React.ReactElement {
  return props.data?.loop ? <LoopEdgeView {...props} /> : <ForwardEdgeView {...props} />;
}

function ForwardEdgeView({
  id,
  sourceX,
  sourceY,
  targetX,
  targetY,
  sourcePosition,
  targetPosition,
  data,
  selected
}: EdgeProps<WorkflowFlowEdge>): React.ReactElement {
  const actions = useCanvasActions();
  const leaveTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const fromX = sourceX - (sourcePosition === Position.Right ? INSET : 0);
  const toX = targetX + (targetPosition === Position.Left ? INSET : 0);
  // A failure edge to a block further right on another row turns right away,
  // in the gap beside its own block, and runs along the target's row — never
  // through the cards between (the success path it would otherwise cross).
  const turnsEarly = data?.handle === "error" && toX - fromX > 120 && Math.abs(targetY - sourceY) > 30;
  const [path, labelX, labelY] = getSmoothStepPath({
    sourceX: fromX,
    sourceY,
    sourcePosition,
    targetX: toX,
    targetY,
    targetPosition,
    borderRadius: 14,
    offset: 22,
    ...(turnsEarly ? { centerX: fromX + 26 } : {})
  });
  const hovered = actions.hoveredEdgeId === id;
  const showTools = !actions.readOnly && (hovered || selected);
  // The handle names its branch where the edge leaves; the chip repeats it only while the edge is in focus.
  const label = hovered || selected ? (data?.label ?? null) : null;
  const problem = data?.problem ?? null;
  const overlay = data?.overlay === "taken" || data?.overlay === "active" ? data.overlay : null;
  // Watched, an edge the run takes fills; opened on a run already past it, it is simply there.
  const openedOn = useRef(overlay);
  const arrived = openedOn.current === null && overlay !== null;

  const hold = (): void => {
    if (leaveTimer.current) clearTimeout(leaveTimer.current);
    actions.setHoveredEdgeId(id);
  };
  const release = (): void => {
    if (leaveTimer.current) clearTimeout(leaveTimer.current);
    leaveTimer.current = setTimeout(() => actions.clearHoveredEdge(id), 160);
  };

  return (
    <>
      <BaseEdge id={id} path={path} className={cn("wf-edge-path", pathClass(data))} interactionWidth={24} />
      {overlay ? <RunProgress path={path} overlay={overlay} parked={data?.parked === true} arrived={arrived} /> : null}
      {label !== null || showTools || problem ? (
        <EdgeLabelRenderer>
          <div
            className="nodrag nopan pointer-events-auto absolute flex items-center gap-1"
            style={{ transform: `translate(-50%, -50%) translate(${labelX}px, ${labelY}px)` }}
            onMouseEnter={hold}
            onMouseLeave={release}
          >
            {problem ? <ProblemMarker id={id} problem={problem} /> : null}
            {label !== null ? (
              <span
                className={cn(
                  "select-none rounded-md border border-neutral-700 bg-neutral-900 px-1.5 py-px text-xs font-medium shadow-sm",
                  data?.handle === "error" ? "text-danger" : "text-neutral-200"
                )}
              >
                {label}
              </span>
            ) : null}
            {showTools ? <EdgeTools id={id} loop={false} /> : null}
          </div>
        </EdgeLabelRenderer>
      ) : null}
    </>
  );
}

/** The cards a loop's lane must clear: every block but notes, as React Flow measured them. */
function laneSelector(source: { x: number; y: number }, target: { x: number; y: number }, level: number) {
  return (state: ReactFlowState): number => {
    const boxes: Box[] = [];
    for (const node of state.nodeLookup.values()) {
      if (node.type === "note" || node.hidden) continue;
      const at = node.internals.positionAbsolute;
      boxes.push({ x: at.x, y: at.y, width: node.measured?.width ?? node.width ?? 240, height: node.measured?.height ?? node.height ?? 80 });
    }
    return loopLane(source, target, boxes, level);
  };
}

function LoopEdgeView({
  id,
  sourceX,
  sourceY,
  targetX,
  targetY,
  sourcePosition,
  targetPosition,
  data,
  selected
}: EdgeProps<WorkflowFlowEdge>): React.ReactElement {
  const actions = useCanvasActions();
  const leaveTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const loop = data!.loop!;
  const from = { x: sourceX - (sourcePosition === Position.Right ? INSET : 0), y: sourceY };
  const to = { x: targetX + (targetPosition === Position.Left ? INSET : 0), y: targetY };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const selectLane = useMemo(() => laneSelector(from, to, loop.level), [from.x, from.y, to.x, to.y, loop.level]);
  const lane = useStore(selectLane);
  const { path, labelX, labelY } = loopEdgePath(from, to, lane);
  const hovered = actions.hoveredEdgeId === id;
  const showTools = !actions.readOnly && (hovered || selected);
  const counter = loop.counter;
  const overlay = data?.overlay ?? null;
  const problem = data?.problem ?? null;
  const editable = !actions.readOnly && actions.openEdge !== null;
  const tone = problem
    ? problem.severity === "error"
      ? "border-danger/50 text-danger"
      : "border-warn/50 text-warn"
    : overlay === "dead"
      ? "border-neutral-800 text-neutral-500"
      : overlay === "active" && !data?.parked
        ? "border-accent/50 text-accent"
        : overlay === "taken" || overlay === "active"
          ? "border-ok/40 text-ok"
          : "border-neutral-700 text-neutral-200";
  const text = (
    <>
      <span className="tabular-nums">{loop.label}</span>
      {loop.newChat && !counter ? <span className="font-normal text-neutral-400"> · new chat</span> : null}
    </>
  );
  const chipClass = cn(
    "select-none whitespace-nowrap rounded-md border bg-neutral-900 px-1.5 py-px text-xs font-medium shadow-sm",
    "transition-opacity duration-150 motion-reduce:transition-none",
    tone,
    actions.touch && "px-2 py-1",
    counter?.exhausted && "opacity-55",
    selected && "border-accent ring-1 ring-accent"
  );
  const describe = problem ? `${loop.description}. ${problem.message}` : loop.description;

  const hold = (): void => {
    if (leaveTimer.current) clearTimeout(leaveTimer.current);
    actions.setHoveredEdgeId(id);
  };
  const release = (): void => {
    if (leaveTimer.current) clearTimeout(leaveTimer.current);
    leaveTimer.current = setTimeout(() => actions.clearHoveredEdge(id), 160);
  };

  return (
    <>
      <BaseEdge
        id={id}
        path={path}
        className={cn("wf-edge-path wf-edge-loop", pathClass(data), counter?.exhausted && "wf-edge-loop-exhausted")}
        interactionWidth={24}
      />
      <EdgeLabelRenderer>
        <div
          className="nodrag nopan pointer-events-auto absolute flex items-center gap-1"
          style={{ transform: `translate(-50%, -50%) translate(${labelX}px, ${labelY}px)` }}
          onMouseEnter={hold}
          onMouseLeave={release}
        >
          {problem ? <ProblemMarker id={id} problem={problem} /> : null}
          {editable ? (
            <button
              type="button"
              aria-label={`${describe}. Edit the loop`}
              title={describe}
              onClick={(event) => {
                event.stopPropagation();
                actions.openEdge?.(id);
              }}
              className={cn(chipClass, "hover:border-neutral-500 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent")}
            >
              {text}
            </button>
          ) : (
            <span role="img" aria-label={describe} title={describe} className={chipClass}>
              {text}
            </span>
          )}
          {showTools ? <EdgeTools id={id} loop /> : null}
        </div>
      </EdgeLabelRenderer>
    </>
  );
}

export const WorkflowEdgeComponent = memo(WorkflowEdgeView);

/** The line drawn while a connection is being dragged, from the dot's centre. */
export function WorkflowConnectionLine<N extends Node = Node>({
  fromX,
  fromY,
  toX,
  toY,
  fromPosition,
  toPosition,
  connectionStatus,
  fromNode,
  fromHandle,
  toNode
}: ConnectionLineComponentProps<N>): React.ReactElement {
  const actions = useCanvasActions();
  // Over a block: what dropping here makes (a loop back, or why it cannot connect).
  const nodes = useStore((state) => state.nodeLookup);
  const over = toNode?.id ?? blockAt(nodes, { x: toX, y: toY });
  const verdict =
    over && fromNode && over !== fromNode.id
      ? actions.classifyConnection({ source: fromNode.id, sourceHandle: fromHandle?.id ?? null, target: over })
      : null;
  const refused = verdict?.kind === "refused" || (verdict === null && connectionStatus === "invalid");
  const lands = verdict !== null && !refused;
  // Anywhere over a block that takes it, the line goes to that block's port.
  const card = lands && connectionStatus !== "valid" && over ? nodes.get(over)?.internals.positionAbsolute : undefined;
  const end = card ? { x: card.x, y: card.y + HANDLE_TOP } : { x: toX, y: toY };
  const loop = verdict?.kind === "loop";
  const hint = verdict?.kind === "loop" ? `↺ Loop back to ${verdict.targetName}` : verdict?.kind === "refused" ? verdict.reason : null;
  const [path] = getSmoothStepPath({
    sourceX: fromX - (fromPosition === Position.Right ? INSET : 0),
    sourceY: fromY,
    sourcePosition: fromPosition,
    targetX: end.x,
    targetY: end.y,
    targetPosition: lands ? Position.Left : toPosition,
    borderRadius: 14,
    offset: 22
  });
  return (
    <g>
      <path
        d={path}
        fill="none"
        strokeWidth={2}
        strokeLinecap="round"
        strokeDasharray={refused ? "5 5" : loop ? "7 5" : undefined}
        style={{
          stroke:
            refused
              ? "rgb(var(--sem-danger-400))"
              : lands || connectionStatus === "valid"
                ? "rgb(var(--accent))"
                : "rgb(var(--n-400))"
        }}
      />
      {/* Where it would land: a dot under the pointer until a port takes it. */}
      {connectionStatus === null && !verdict ? <circle cx={toX} cy={toY} r={4} style={{ fill: "rgb(var(--n-400))" }} /> : null}
      {hint ? (
        <foreignObject x={toX + 14} y={toY - 40} width={280} height={36} style={{ overflow: "visible", pointerEvents: "none" }}>
          <div
            role="status"
            className={cn(
              "inline-block max-w-[280px] rounded-md border border-neutral-700 bg-neutral-900 px-2 py-1 text-xs font-medium shadow-lg",
              loop ? "text-neutral-100" : "text-danger"
            )}
          >
            {hint}
          </div>
        </foreignObject>
      ) : null}
    </g>
  );
}
