/**
 * The workflow canvas (workflows spec §7.2, §7.3): React Flow over a
 * definition, fully controlled — the definition, the selection and the run
 * overlay come in as props, every edit goes out as a pure recipe through
 * `onChange` (the editor store turns each into one undo step).
 *
 * Only transient state lives here: node sizes React Flow measured, the
 * positions of a drag in progress (committed once, on drop), the hovered edge,
 * and the frames of a Tidy up animation. The same component draws the run
 * view: pass a frozen definition, an `overlay` and `readOnly`.
 *
 * A connection dragged onto a block that runs before its source makes a loop
 * edge (spec 2026-11-10 §7.4), selected at once so its settings open; one the
 * rules refuse says why while it is dragged and once it is dropped.
 *
 * `WorkflowCanvas` needs a `ReactFlowProvider` above it (the editor tab has one
 * so its toolbar can zoom); `StandaloneWorkflowCanvas` brings its own.
 */

import { forwardRef, useCallback, useEffect, useId, useImperativeHandle, useMemo, useRef, useState } from "react";
import {
  Background,
  BackgroundVariant,
  ConnectionLineType,
  MiniMap,
  ReactFlow,
  ReactFlowProvider,
  SelectionMode,
  ViewportPortal,
  useReactFlow,
  useStoreApi,
  type Connection,
  type EdgeChange,
  type FinalConnectionState,
  type NodeChange,
  type OnConnectEnd
} from "@xyflow/react";
import { CircleSlash } from "lucide-react";

import { outputHandles, workflowHandleLabel, type Workflow, type WorkflowNodeType, type WorkflowProblem } from "@orquester/api";

import { loopEdgeDescription, loopEdgeLabel } from "../../../lib/workflows/loops";

import { cn } from "../../../lib/cn";
import { canvasFitOptions, phoneOpeningViewport } from "../../../lib/workflows/canvas-fit";
import { nodeSummary, type NodeSummaryContext } from "../../../lib/workflows/catalog-ui";
import type { ChangeOptions, EditorSelection } from "../../../lib/workflows/editor-store";
import type { RunOverlay } from "../../../lib/workflows/overlay";
import { BlockNode, type BlockFlowNode } from "./BlockNode";
import { CanvasControls } from "./CanvasControls";
import {
  blockAt,
  CanvasActionsContext,
  HANDLE_TOP,
  type AddMenuRequest,
  type BlockNodeData,
  type CanvasActions,
  type EdgeData
} from "./canvas-context";
import { classifyConnection, connectBlocks, connectionRefusal } from "./connection";
import { loopLevels } from "./loop-path";
import { NoteNode, type NoteFlowNode } from "./NoteNode";
import { noteSize } from "./note-size";
import { openingViewport, panIntoView, runOpeningViewport } from "./opening";
import { GRID, moveNodes, removeElements, updateNode } from "./ops";
import { useLongPress } from "../../../hooks/use-long-press";
import type { TapConnectEvent, TapConnectState } from "./tap-connect";
import { WorkflowConnectionLine, WorkflowEdgeComponent, type WorkflowFlowEdge } from "./WorkflowEdge";

/** A smaller workflow is on screen whole: a map of it says nothing. */
const MAPPED_BLOCKS = 7;

/** The drag type the palette puts on a block it drags onto the canvas. */
export const BLOCK_DRAG_TYPE = "application/x-orquester-block";

const NODE_TYPES = { block: BlockNode, note: NoteNode };
const EDGE_TYPES = { wf: WorkflowEdgeComponent };
const EMPTY_PROBLEMS: readonly WorkflowProblem[] = [];

export interface WorkflowCanvasHandle {
  /** Glide the blocks to `positions`, then commit them as one change (Tidy up). */
  animateTo(positions: Readonly<Record<string, { x: number; y: number }>>): void;
}

export interface WorkflowCanvasProps {
  workflow: Pick<Workflow, "nodes" | "edges"> & { pinned?: Workflow["pinned"] };
  problems?: readonly WorkflowProblem[];
  /** A run view's overlay. */
  overlay?: RunOverlay | null;
  readOnly?: boolean;
  selection: EditorSelection;
  onSelectionChange?: (selection: EditorSelection) => void;
  /** Edits as pure recipes; ignored while `readOnly`. */
  onChange?: (recipe: (workflow: Workflow) => Workflow, options?: ChangeOptions) => void;
  mintId?: () => string;
  summaryContext?: NodeSummaryContext;
  onOpenAddMenu?: (request: AddMenuRequest) => void;
  /** A block dropped from the palette at a flow position. */
  onDropBlock?: (type: WorkflowNodeType, flowPoint: { x: number; y: number }) => void;
  onNodeDoubleClick?: (nodeId: string) => void;
  minimap?: boolean;
  onToggleMinimap?: () => void;
  /** The pulsing "+" on a lone trigger. */
  hint?: boolean;
  /** The last pointer position over the canvas (Tab opens the add menu there). */
  onPointerMove?: (client: { x: number; y: number }) => void;
  /** Laid out for a phone: it opens on the first blocks at a readable zoom. */
  phone?: boolean;
  /** A plain tap / click on a block (a phone opens its settings). */
  onNodeTap?: (nodeId: string) => void;
  /** A long press (or right click) on a block: its menu. */
  onLongPressNode?: (nodeId: string, client: { x: number; y: number }) => void;
  /** A long press (or right click) on empty canvas: the add menu there. */
  onLongPressPane?: (request: AddMenuRequest) => void;
  /** Tap-to-connect's state, and where its taps go (the parent reduces them). */
  tapConnect?: TapConnectState;
  onTapConnect?: (event: TapConnectEvent) => void;
  /** Triggers whose last poll failed, by node id (`triggerErrorsOf`). */
  triggerErrors?: ReadonlyMap<string, string>;
  /** A loop's label (or an edge's problem marker) was clicked: open its settings. Default: select the edge. */
  onOpenEdge?: (edgeId: string) => void;
  className?: string;
}

interface CachedNode {
  inputs: unknown[];
  node: BlockFlowNode | NoteFlowNode;
}

const sameInputs = (a: unknown[], b: unknown[]): boolean => a.length === b.length && a.every((value, i) => value === b[i]);

function problemsByNode(problems: readonly WorkflowProblem[]): Map<string, WorkflowProblem[]> {
  const map = new Map<string, WorkflowProblem[]>();
  for (const problem of problems) {
    if (!problem.nodeId || problem.severity === "info") continue;
    const list = map.get(problem.nodeId) ?? [];
    list.push(problem);
    map.set(problem.nodeId, list);
  }
  for (const list of map.values()) list.sort((a, b) => (a.severity === b.severity ? 0 : a.severity === "error" ? -1 : 1));
  return map;
}

/** Each edge's worst problem (errors first). */
function problemsByEdge(problems: readonly WorkflowProblem[]): Map<string, { severity: "error" | "warning"; message: string }> {
  const map = new Map<string, { severity: "error" | "warning"; message: string }>();
  for (const problem of problems) {
    if (!problem.edgeId || problem.severity === "info") continue;
    const held = map.get(problem.edgeId);
    if (held && (held.severity === "error" || problem.severity !== "error")) continue;
    map.set(problem.edgeId, { severity: problem.severity === "error" ? "error" : "warning", message: problem.message });
  }
  return map;
}

interface Guide {
  axis: "x" | "y";
  /** Where the shared line runs. */
  at: number;
  from: number;
  to: number;
}

/** The lines the dragged blocks now share with ones that stay: a row (their ports level) or a column. */
function alignmentGuides(
  nodes: Workflow["nodes"],
  dragged: Readonly<Record<string, { x: number; y: number }>>,
  measured: Readonly<Record<string, { width: number; height: number }>>
): Guide[] {
  const guides = new Map<string, Guide>();
  const still = nodes.filter((node) => node.type !== "note" && !dragged[node.id]);
  for (const node of nodes) {
    const at = dragged[node.id];
    if (!at || node.type === "note") continue;
    for (const other of still) {
      const size = measured[other.id] ?? { width: 240, height: 60 };
      const own = measured[node.id] ?? { width: 240, height: 60 };
      const add = (guide: Guide): void => {
        const key = `${guide.axis}${guide.at}`;
        const held = guides.get(key);
        guides.set(key, held ? { ...held, from: Math.min(held.from, guide.from), to: Math.max(held.to, guide.to) } : guide);
      };
      if (other.position.y === at.y) {
        add({ axis: "y", at: at.y + HANDLE_TOP, from: Math.min(at.x, other.position.x), to: Math.max(at.x + own.width, other.position.x + size.width) });
      }
      if (other.position.x === at.x) {
        add({ axis: "x", at: at.x, from: Math.min(at.y, other.position.y), to: Math.max(at.y + own.height, other.position.y + size.height) });
      }
    }
  }
  return [...guides.values()];
}

const isCoarsePointer = (): boolean =>
  typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(pointer: coarse)").matches;

const prefersReducedMotion = (): boolean =>
  typeof window !== "undefined" &&
  typeof window.matchMedia === "function" &&
  window.matchMedia("(prefers-reduced-motion: reduce)").matches;

export const WorkflowCanvas = forwardRef<WorkflowCanvasHandle, WorkflowCanvasProps>(function WorkflowCanvas(
  {
    workflow,
    problems = EMPTY_PROBLEMS,
    overlay = null,
    readOnly = false,
    selection,
    onSelectionChange,
    onChange,
    mintId,
    summaryContext,
    onOpenAddMenu,
    onDropBlock,
    onNodeDoubleClick,
    minimap = true,
    onToggleMinimap,
    hint = false,
    onPointerMove,
    phone = false,
    onNodeTap,
    onLongPressNode,
    onLongPressPane,
    tapConnect,
    onTapConnect,
    triggerErrors,
    onOpenEdge,
    className
  },
  ref
) {
  const flow = useReactFlow();
  const store = useStoreApi();
  // Every open canvas draws its own dots: with a shared id, a hidden tab's pattern answers for all of them.
  const gridId = useId();
  const editable = !readOnly && onChange !== undefined;
  const [measured, setMeasured] = useState<Record<string, { width: number; height: number }>>({});
  const [dragPositions, setDragPositions] = useState<Record<string, { x: number; y: number }> | null>(null);
  const dragRef = useRef<Record<string, { x: number; y: number }> | null>(null);
  const [hoveredEdgeId, setHoveredEdgeId] = useState<string | null>(null);
  /** A note being resized: its live size and position until the resize ends. */
  const [resizing, setResizing] = useState<Record<string, { width?: number; height?: number; x?: number; y?: number }>>({});
  const cache = useRef(new Map<string, CachedNode>());
  const selectionRef = useRef(selection);
  selectionRef.current = selection;
  const workflowRef = useRef(workflow);
  workflowRef.current = workflow;
  const animation = useRef<number | null>(null);
  const [coarse] = useState(isCoarsePointer);

  const change = useCallback(
    (recipe: (draft: Workflow) => Workflow, options?: ChangeOptions) => {
      if (editable) onChange!(recipe, options);
    },
    [editable, onChange]
  );

  // -------------------------------------------------------------------------
  // Nodes and edges for React Flow
  // -------------------------------------------------------------------------

  const byNode = useMemo(() => problemsByNode(problems), [problems]);
  const byEdge = useMemo(() => problemsByEdge(problems), [problems]);
  /** Why the last dropped connection was refused (shown for a moment). */
  const [refusal, setRefusal] = useState<string | null>(null);
  useEffect(() => {
    if (!refusal) return;
    const timer = setTimeout(() => setRefusal(null), 3200);
    return () => clearTimeout(timer);
  }, [refusal]);
  const connected = useMemo(() => {
    const map = new Map<string, string[]>();
    for (const edge of workflow.edges) {
      const list = map.get(edge.source) ?? [];
      list.push(edge.sourceHandle);
      map.set(edge.source, list);
    }
    return map;
  }, [workflow.edges]);
  const fed = useMemo(() => new Set(workflow.edges.map((edge) => edge.target)), [workflow.edges]);
  const selectedNodes = useMemo(() => new Set(selection.nodeIds), [selection.nodeIds]);
  const selectedEdges = useMemo(() => new Set(selection.edgeIds), [selection.edgeIds]);
  const runView = overlay !== null;
  const mapped = workflow.nodes.length >= MAPPED_BLOCKS;
  const lonelyTrigger = hint && !readOnly && workflow.nodes.filter((node) => node.type !== "note").length === 1;
  const picking = tapConnect?.mode === "picking" ? tapConnect.from : null;
  const connectRoles = useMemo(() => {
    if (!picking) return null;
    const roles = new Map<string, "source" | "valid" | "invalid">();
    for (const node of workflow.nodes) {
      if (node.id === picking.nodeId) roles.set(node.id, "source");
      else roles.set(node.id, connectionRefusal(workflow, { source: picking.nodeId, sourceHandle: picking.handle, target: node.id }) === null ? "valid" : "invalid");
    }
    return roles;
  }, [picking?.nodeId, picking?.handle, workflow]); // eslint-disable-line react-hooks/exhaustive-deps

  const nodes = useMemo(() => {
    const next: (BlockFlowNode | NoteFlowNode)[] = [];
    const seen = new Set<string>();
    for (const node of workflow.nodes) {
      seen.add(node.id);
      const nodeProblems = byNode.get(node.id) ?? (EMPTY_PROBLEMS as WorkflowProblem[]);
      const nodeOverlay = overlay?.nodes[node.id] ?? null;
      const live = resizing[node.id];
      const position =
        dragPositions?.[node.id] ??
        (live?.x !== undefined && live.y !== undefined ? { x: live.x, y: live.y } : node.position);
      const size = measured[node.id];
      const handlesConnected = connected.get(node.id) ?? [];
      const connectedKey = handlesConnected.join("|");
      const selected = selectedNodes.has(node.id);
      const pinned = workflow.pinned !== undefined && node.id in workflow.pinned;
      const connectRole = connectRoles?.get(node.id) ?? null;
      const triggerError = triggerErrors?.get(node.id) ?? null;
      const inputs = [
        triggerError,
        connectRole,
        node,
        nodeProblems,
        nodeOverlay,
        position,
        size,
        connectedKey,
        fed.has(node.id),
        selected,
        pinned,
        runView,
        lonelyTrigger,
        summaryContext,
        editable,
        live
      ];
      const cached = cache.current.get(node.id);
      if (cached && sameInputs(cached.inputs, inputs)) {
        next.push(cached.node);
        continue;
      }
      const data: BlockNodeData = {
        node,
        summary: node.type === "note" ? "" : nodeSummary(node, summaryContext),
        problems: nodeProblems,
        overlay: nodeOverlay,
        runView,
        connected: handlesConnected,
        fed: fed.has(node.id),
        pinned,
        hint: lonelyTrigger,
        connectRole,
        triggerError
      };
      const common = {
        id: node.id,
        position,
        data,
        selected,
        draggable: editable,
        connectable: editable,
        deletable: false,
        ...(size ? { measured: size } : {})
      };
      const flowNode =
        node.type === "note"
          ? ({
              ...common,
              type: "note",
              zIndex: -1,
              width: live?.width ?? noteSize(node).width,
              height: live?.height ?? noteSize(node).height
            } as NoteFlowNode)
          : ({ ...common, type: "block" } as BlockFlowNode);
      cache.current.set(node.id, { inputs, node: flowNode });
      next.push(flowNode);
    }
    for (const id of cache.current.keys()) if (!seen.has(id)) cache.current.delete(id);
    return next;
  }, [workflow.nodes, workflow.pinned, byNode, overlay, dragPositions, resizing, measured, connected, fed, selectedNodes, runView, lonelyTrigger, summaryContext, editable, connectRoles, triggerErrors]);

  const edges = useMemo(() => {
    const byId = new Map(workflow.nodes.map((node) => [node.id, node]));
    const at = (id: string): { x: number; y: number } => dragPositions?.[id] ?? byId.get(id)?.position ?? { x: 0, y: 0 };
    // Nested loops: an outer one's lane runs above the loops it wraps.
    const levels = loopLevels(
      workflow.edges.filter((edge) => edge.loop).map((edge) => ({ id: edge.id, from: at(edge.source).x + 240, to: at(edge.target).x }))
    );
    return workflow.edges.map((edge): WorkflowFlowEdge => {
      const source = byId.get(edge.source);
      // Branch edges carry their label (a failure edge is red and dashed instead).
      const branch =
        source !== undefined && outputHandles(source).length > 1 && edge.sourceHandle !== "success" && edge.sourceHandle !== "error";
      const handleLabel = source ? workflowHandleLabel(source, edge.sourceHandle) : edge.sourceHandle;
      const counter = overlay?.loops?.[edge.id] ?? null;
      const data: EdgeData = {
        handle: edge.sourceHandle,
        label: branch && source ? workflowHandleLabel(source, edge.sourceHandle) : null,
        overlay: overlay?.edges[edge.id] ?? null,
        runView,
        parked: overlay?.nodes[edge.target]?.status === "waiting",
        problem: byEdge.get(edge.id) ?? null,
        loop: edge.loop
          ? {
              label: loopEdgeLabel(branch ? handleLabel : null, edge.loop, counter),
              description: loopEdgeDescription(
                source?.name ?? edge.source,
                branch ? handleLabel : null,
                byId.get(edge.target)?.name ?? edge.target,
                edge.loop,
                counter
              ),
              counter,
              level: levels[edge.id] ?? 0,
              newChat: edge.loop.session === "new"
            }
          : null
      };
      return {
        id: edge.id,
        source: edge.source,
        target: edge.target,
        sourceHandle: edge.sourceHandle,
        type: "wf",
        data,
        selected: selectedEdges.has(edge.id),
        deletable: false,
        focusable: true,
        zIndex: overlay?.edges[edge.id] === "active" ? 1 : 0
      };
    });
  }, [workflow.nodes, workflow.edges, overlay, runView, selectedEdges, byEdge, dragPositions]);

  // -------------------------------------------------------------------------
  // Changes from React Flow
  // -------------------------------------------------------------------------

  const onNodesChange = useCallback(
    (changes: NodeChange<BlockFlowNode | NoteFlowNode>[]) => {
      let sizes: Record<string, { width: number; height: number }> | null = null;
      let selectionChanged = false;
      const nodeIds = new Set(selectionRef.current.nodeIds);
      let dragging: Record<string, { x: number; y: number }> | null = null;
      let dropped: Record<string, { x: number; y: number }> | null = null;
      let live: Record<string, { width?: number; height?: number; x?: number; y?: number }> | null = null;
      for (const c of changes) {
        if (c.type === "dimensions" && c.dimensions && c.resizing !== undefined) {
          // A note's resizer: shown live, committed by its onResizeEnd.
          live ??= {};
          live[c.id] = { ...live[c.id], width: c.dimensions.width, height: c.dimensions.height };
        } else if (c.type === "dimensions" && c.dimensions) {
          sizes ??= {};
          sizes[c.id] = { width: c.dimensions.width, height: c.dimensions.height };
        } else if (c.type === "position" && c.position && c.dragging === undefined && editable) {
          live ??= {};
          live[c.id] = { ...live[c.id], x: c.position.x, y: c.position.y };
        } else if (c.type === "select") {
          selectionChanged = true;
          if (c.selected) nodeIds.add(c.id);
          else nodeIds.delete(c.id);
        } else if (c.type === "position" && c.position && editable) {
          if (c.dragging) {
            dragging ??= { ...(dragRef.current ?? {}) };
            dragging[c.id] = c.position;
          } else {
            dropped ??= { ...(dragRef.current ?? {}) };
            dropped[c.id] = c.position;
          }
        }
      }
      if (sizes) {
        const add = sizes;
        setMeasured((current) => {
          let differs = false;
          for (const [id, size] of Object.entries(add)) {
            const old = current[id];
            if (!old || old.width !== size.width || old.height !== size.height) differs = true;
          }
          return differs ? { ...current, ...add } : current;
        });
      }
      if (live) {
        const add = live;
        setResizing((current) => {
          const next = { ...current };
          for (const [id, patch] of Object.entries(add)) next[id] = { ...current[id], ...patch };
          return next;
        });
      }
      if (dragging) {
        dragRef.current = dragging;
        setDragPositions(dragging);
      }
      if (dropped) {
        const positions = dropped;
        dragRef.current = null;
        setDragPositions(null);
        change((draft) => moveNodes(draft, positions));
      }
      if (selectionChanged && onSelectionChange) {
        onSelectionChange({ nodeIds: [...nodeIds], edgeIds: selectionRef.current.edgeIds as string[] });
      }
    },
    [change, editable, onSelectionChange]
  );

  const onEdgesChange = useCallback(
    (changes: EdgeChange<WorkflowFlowEdge>[]) => {
      const edgeIds = new Set(selectionRef.current.edgeIds);
      let changed = false;
      for (const c of changes) {
        if (c.type !== "select") continue;
        changed = true;
        if (c.selected) edgeIds.add(c.id);
        else edgeIds.delete(c.id);
      }
      if (changed && onSelectionChange) {
        onSelectionChange({ nodeIds: selectionRef.current.nodeIds as string[], edgeIds: [...edgeIds] });
      }
    },
    [onSelectionChange]
  );

  const isValidConnection = useCallback(
    (connection: Connection | WorkflowFlowEdge) =>
      editable &&
      connectionRefusal(workflowRef.current, {
        source: connection.source,
        sourceHandle: connection.sourceHandle,
        target: connection.target
      }) === null,
    [editable]
  );

  const onConnect = useCallback(
    (connection: Connection) => {
      if (!mintId) return;
      // A loop edge is selected at once: its settings (limit, chat) open beside it.
      if (classifyConnection(workflowRef.current, connection).kind === "loop") {
        const id = mintId();
        change((draft) => connectBlocks(draft, connection, () => id), { select: { nodeIds: [], edgeIds: [id] } });
        return;
      }
      change((draft) => connectBlocks(draft, connection, mintId));
    },
    [change, mintId]
  );

  const onConnectEnd: OnConnectEnd = useCallback(
    (event: MouseEvent | TouchEvent, state: FinalConnectionState) => {
      if (!editable || state.isValid || !state.fromNode || !state.fromHandle || state.fromHandle.type !== "source") return;
      const point = "changedTouches" in event ? event.changedTouches[0] : (event as MouseEvent);
      const at = point ? flow.screenToFlowPosition({ x: point.clientX, y: point.clientY }, { snapToGrid: false }) : null;
      const over = state.toNode?.id ?? (at ? blockAt(store.getState().nodeLookup, at) : null);
      // Dropped anywhere on a block: connected, or told why it may not feed it.
      if (over) {
        if (over === state.fromNode.id) return;
        const connection = { source: state.fromNode.id, sourceHandle: state.fromHandle.id ?? null, target: over, targetHandle: null };
        const verdict = classifyConnection(workflowRef.current, connection);
        if (verdict.kind === "refused") setRefusal(verdict.reason);
        else onConnect(connection);
        return;
      }
      const target = event.target as Element | null;
      if (!point || !target?.classList?.contains("react-flow__pane")) return;
      const clientPoint = { x: point.clientX, y: point.clientY };
      onOpenAddMenu?.({
        clientPoint,
        flowPoint: flow.screenToFlowPosition(clientPoint),
        from: { nodeId: state.fromNode.id, handle: state.fromHandle.id ?? "success" }
      });
    },
    [editable, flow, onConnect, onOpenAddMenu, store]
  );

  // -------------------------------------------------------------------------
  // Tidy up: glide, then commit once
  // -------------------------------------------------------------------------

  useImperativeHandle(
    ref,
    () => ({
      animateTo(positions) {
        if (animation.current !== null) cancelAnimationFrame(animation.current);
        const from: Record<string, { x: number; y: number }> = {};
        for (const node of workflowRef.current.nodes) if (positions[node.id]) from[node.id] = node.position;
        const commit = (): void => {
          animation.current = null;
          dragRef.current = null;
          setDragPositions(null);
          change((draft) => moveNodes(draft, positions));
        };
        if (prefersReducedMotion()) {
          commit();
          return;
        }
        const start = performance.now();
        const duration = 320;
        const ease = (t: number): number => 1 - Math.pow(1 - t, 3);
        const step = (now: number): void => {
          const t = Math.min(1, (now - start) / duration);
          const k = ease(t);
          const frame: Record<string, { x: number; y: number }> = {};
          for (const [id, target] of Object.entries(positions)) {
            const origin = from[id] ?? target;
            frame[id] = { x: origin.x + (target.x - origin.x) * k, y: origin.y + (target.y - origin.y) * k };
          }
          setDragPositions(frame);
          if (t < 1) animation.current = requestAnimationFrame(step);
          else commit();
        };
        animation.current = requestAnimationFrame(step);
      }
    }),
    [change]
  );

  useEffect(
    () => () => {
      if (animation.current !== null) cancelAnimationFrame(animation.current);
    },
    []
  );

  // -------------------------------------------------------------------------
  // What nodes and edges may ask for
  // -------------------------------------------------------------------------

  const actions = useMemo<CanvasActions>(
    () => ({
      readOnly: !editable,
      openAddMenu: (request) => onOpenAddMenu?.(request),
      deleteEdge: (edgeId) => change((draft) => removeElements(draft, [], [edgeId])),
      updateNote: (nodeId, patch) => {
        setResizing((current) => {
          if (!(nodeId in current)) return current;
          const next = { ...current };
          delete next[nodeId];
          return next;
        });
        change((draft) =>
          updateNode(draft, nodeId, (node) => {
            if (node.type !== "note") return node;
            let next = node;
            if (patch.text !== undefined && patch.text !== node.config.text) next = { ...next, config: { ...next.config, text: patch.text } };
            if (patch.size) next = { ...next, size: patch.size } as typeof next;
            if (patch.position) {
              next = { ...next, position: { x: Math.round(patch.position.x / GRID) * GRID, y: Math.round(patch.position.y / GRID) * GRID } };
            }
            return next;
          })
        );
      },
      hoveredEdgeId,
      setHoveredEdgeId,
      clearHoveredEdge: (edgeId) => setHoveredEdgeId((current) => (current === edgeId ? null : current)),
      touch: coarse || phone,
      startTapConnect: editable && onTapConnect ? (from) => onTapConnect({ type: "start", from }) : null,
      openEdge: editable
        ? (edgeId) => {
            if (onOpenEdge) onOpenEdge(edgeId);
            else onSelectionChange?.({ nodeIds: [], edgeIds: [edgeId] });
          }
        : null,
      classifyConnection: (request) => (editable ? classifyConnection(workflowRef.current, request) : null)
    }),
    [editable, onOpenAddMenu, change, hoveredEdgeId, coarse, phone, onTapConnect, onOpenEdge, onSelectionChange]
  );

  const leaveTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const wrapperRef = useRef<HTMLDivElement | null>(null);
  // Tap-to-connect on a phone: frame the block it starts from and every block it may feed.
  const pickingKey = picking ? `${picking.nodeId}:${picking.handle}` : null;
  useEffect(() => {
    if (!phone || !pickingKey || !connectRoles) return;
    // The source and the (up to three) nearest blocks it may feed, at a size a finger can hit.
    const at = new Map(workflowRef.current.nodes.map((node) => [node.id, node.position]));
    const from = at.get(picking!.nodeId) ?? { x: 0, y: 0 };
    const near = [...connectRoles]
      .filter(([, role]) => role === "valid")
      .map(([id]) => ({ id, d: Math.hypot((at.get(id)?.x ?? 0) - from.x, (at.get(id)?.y ?? 0) - from.y) }))
      .sort((a, b) => a.d - b.d)
      .slice(0, 3)
      .map(({ id }) => ({ id }));
    const ids = [{ id: picking!.nodeId }, ...near];
    const frame = requestAnimationFrame(() => void flow.fitView({ nodes: ids, padding: 0.25, maxZoom: 0.9, minZoom: 0.45, duration: 260 }));
    return () => cancelAnimationFrame(frame);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [phone, pickingKey]);
  const longPress = useLongPress((point, target) => {
    const element = target as Element | null;
    if (!element || typeof element.closest !== "function") return;
    const nodeElement = element.closest(".react-flow__node");
    const nodeId = nodeElement?.getAttribute("data-id");
    if (nodeId) {
      onLongPressNode?.(nodeId, point);
      return;
    }
    if (element.closest(".react-flow__pane") && editable) {
      onLongPressPane?.({ clientPoint: point, flowPoint: flow.screenToFlowPosition(point) });
    }
  });

  // A run's canvas follows the step shown beside it as the run goes on, unless the user has panned away from it.
  const shown = runView && selection.nodeIds.length === 1 ? selection.nodeIds[0]! : null;
  const followed = useRef(shown);
  useEffect(() => {
    const previous = followed.current;
    followed.current = shown;
    if (!shown || !previous || shown === previous) return;
    const zone = wrapperRef.current?.getBoundingClientRect();
    const cardOf = (id: string): DOMRect | undefined =>
      wrapperRef.current?.querySelector(`.react-flow__node[data-id="${CSS.escape(id)}"]`)?.getBoundingClientRect();
    const last = cardOf(previous);
    const card = cardOf(shown);
    if (!zone || !last || !card) return;
    if (last.right < zone.left || last.left > zone.right || last.bottom < zone.top || last.top > zone.bottom) return;
    const { dx, dy } = panIntoView(card, zone, 72);
    if (dx === 0 && dy === 0) return;
    const at = flow.getViewport();
    void flow.setViewport({ x: at.x + dx, y: at.y + dy, zoom: at.zoom }, { duration: prefersReducedMotion() ? 0 : 260 });
  }, [shown, flow]);

  // `dragRef` holds a drag by hand; a Tidy up moves blocks too, without it.
  const dragging = dragPositions !== null && dragRef.current !== null;
  const guides = useMemo(
    () => (dragging && dragPositions ? alignmentGuides(workflow.nodes, dragPositions, measured) : []),
    [dragging, dragPositions, workflow.nodes, measured]
  );

  return (
    <CanvasActionsContext.Provider value={actions}>
      <div
        ref={wrapperRef}
        className={cn("wf-canvas relative h-full w-full", picking && "wf-connecting", className)}
        onMouseMove={(event) => onPointerMove?.({ x: event.clientX, y: event.clientY })}
        {...(onLongPressNode || onLongPressPane ? longPress : {})}
        onDoubleClick={(event) => {
          if (!editable) return;
          const target = event.target as Element;
          if (!target.classList?.contains("react-flow__pane")) return;
          const clientPoint = { x: event.clientX, y: event.clientY };
          onOpenAddMenu?.({ clientPoint, flowPoint: flow.screenToFlowPosition(clientPoint) });
        }}
        onDragOver={(event) => {
          if (!editable || !event.dataTransfer.types.includes(BLOCK_DRAG_TYPE)) return;
          event.preventDefault();
          event.dataTransfer.dropEffect = "copy";
        }}
        onDrop={(event) => {
          if (!editable) return;
          const type = event.dataTransfer.getData(BLOCK_DRAG_TYPE) as WorkflowNodeType;
          if (!type) return;
          event.preventDefault();
          const flowPoint = flow.screenToFlowPosition({ x: event.clientX, y: event.clientY });
          onDropBlock?.(type, { x: flowPoint.x - 120, y: flowPoint.y - 40 });
        }}
      >
        <ReactFlow<BlockFlowNode | NoteFlowNode, WorkflowFlowEdge>
          nodes={nodes}
          edges={edges}
          nodeTypes={NODE_TYPES}
          edgeTypes={EDGE_TYPES}
          onNodesChange={onNodesChange}
          onEdgesChange={onEdgesChange}
          onConnect={onConnect}
          onConnectEnd={onConnectEnd}
          isValidConnection={isValidConnection}
          connectionLineComponent={WorkflowConnectionLine}
          connectionLineType={ConnectionLineType.SmoothStep}
          connectionRadius={28}
          onNodeDoubleClick={(_event, node) => onNodeDoubleClick?.(node.id)}
          onNodeClick={(_event, node) => {
            if (picking) onTapConnect?.({ type: "tap-node", nodeId: node.id });
            else onNodeTap?.(node.id);
          }}
          onPaneClick={() => {
            if (picking) onTapConnect?.({ type: "cancel" });
          }}
          onEdgeMouseEnter={(_event, edge) => {
            if (leaveTimer.current) clearTimeout(leaveTimer.current);
            setHoveredEdgeId(edge.id);
          }}
          onEdgeMouseLeave={(_event, edge) => {
            if (leaveTimer.current) clearTimeout(leaveTimer.current);
            leaveTimer.current = setTimeout(
              () => setHoveredEdgeId((current) => (current === edge.id ? null : current)),
              220
            );
          }}
          snapToGrid
          snapGrid={[GRID, GRID]}
          onInit={(instance) => {
            const rect = wrapperRef.current?.getBoundingClientRect();
            const box = { width: rect?.width ?? 0, height: rect?.height ?? 0 };
            const opening = overlay
              ? runOpeningViewport(workflowRef.current, overlay, box, { phone, selected: selectionRef.current.nodeIds[0] })
              : (phone ? phoneOpeningViewport : openingViewport)(workflowRef.current, box);
            if (opening) void instance.setViewport(opening);
            else void instance.fitView(canvasFitOptions(workflowRef.current, { phone, run: overlay !== null }));
          }}
          minZoom={0.15}
          maxZoom={2}
          deleteKeyCode={null}
          selectionKeyCode="Shift"
          multiSelectionKeyCode={["Meta", "Control", "Shift"]}
          disableKeyboardA11y
          zoomOnDoubleClick={false}
          selectionOnDrag={!coarse}
          selectionMode={SelectionMode.Partial}
          panOnDrag={coarse ? true : [1, 2]}
          panOnScroll={!coarse}
          zoomOnScroll={false}
          zoomOnPinch
          nodesDraggable={editable}
          nodesConnectable={editable}
          elementsSelectable={!picking}
          connectOnClick={!(coarse || phone)}
          elevateEdgesOnSelect
          attributionPosition="bottom-center"
        >
          {/* Quiet at rest; while a block is dragged, the grid it snaps to. */}
          <Background id={gridId} variant={BackgroundVariant.Dots} gap={dragging ? GRID : GRID * 2} size={1.4} />
          {guides.length > 0 ? (
            <ViewportPortal>
              {guides.map((guide) => (
                <div
                  key={`${guide.axis}${guide.at}`}
                  aria-hidden
                  className="wf-guide"
                  style={
                    guide.axis === "y"
                      ? { left: guide.from - 24, top: guide.at, width: guide.to - guide.from + 48, height: 1 }
                      : { left: guide.at, top: guide.from - 24, height: guide.to - guide.from + 48, width: 1 }
                  }
                />
              ))}
            </ViewportPortal>
          ) : null}
          {phone ? null : <CanvasControls editable={editable} minimap={minimap} onToggleMinimap={mapped ? onToggleMinimap : undefined} />}
          {minimap && mapped ? (
            <MiniMap
              position="bottom-right"
              pannable
              zoomable
              nodeBorderRadius={14}
              nodeColor={(node) => {
                const data = node.data as BlockNodeData;
                const state = overlay?.nodes[node.id]?.status;
                if (state === "failed") return "rgb(var(--sem-danger-400))";
                if (state === "succeeded") return "rgb(var(--sem-ok-400) / 0.75)";
                if (state === "running") return "rgb(var(--accent))";
                if (state === "waiting") return "rgb(var(--sem-warn-400))";
                if (data.node.type === "note") return "rgb(var(--n-800))";
                return node.selected ? "rgb(var(--accent))" : "rgb(var(--n-600))";
              }}
              maskColor="rgb(var(--n-950) / 0.6)"
              // A short window has no room for it above the zoom controls.
              className="short:!hidden"
              style={{ width: 148, height: 92 }}
            />
          ) : null}
        </ReactFlow>
        {refusal ? (
          <div className="pointer-events-none absolute inset-x-0 bottom-16 z-20 flex justify-center px-4">
            <div
              role="status"
              className="wf-toast flex max-w-md items-center gap-2 rounded-lg border border-neutral-700 bg-neutral-900 px-3 py-2 text-ui text-neutral-100 shadow-lg [overflow-wrap:anywhere]"
            >
              <CircleSlash size={14} aria-hidden className="shrink-0 text-danger" />
              {refusal}
            </div>
          </div>
        ) : null}
      </div>
    </CanvasActionsContext.Provider>
  );
});

/** The canvas with a React Flow provider of its own (a run view that has no toolbar of its own). */
export const StandaloneWorkflowCanvas = forwardRef<WorkflowCanvasHandle, WorkflowCanvasProps>(
  function StandaloneWorkflowCanvas(props, ref) {
    return (
      <ReactFlowProvider>
        <WorkflowCanvas ref={ref} {...props} />
      </ReactFlowProvider>
    );
  }
);
