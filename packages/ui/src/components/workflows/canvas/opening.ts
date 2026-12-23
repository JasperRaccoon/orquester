/**
 * Where a canvas opens. The editor's: the whole workflow, centred, while its
 * cards stay readable; one too long for that opens at a readable zoom on its
 * first blocks, near the left edge, so it is read from its trigger on rather
 * than from the middle. A run's: the part it reached, or, when that is too
 * long, the block that matters now (it asks, works or failed) with what led to
 * it. Sizes are the cards' own, so nothing waits for React Flow to measure
 * them.
 */

import { outputHandles, type Workflow, type WorkflowNode } from "@orquester/api";

import { canvasFitOptions } from "../../../lib/workflows/canvas-fit";
import type { RunOverlay } from "../../../lib/workflows/overlay";
import { noteSize } from "./note-size";

const BLOCK_WIDTH = 240;
const HEADER = 60;
const ROW = 24;
/** What a run writes under a card's outputs. */
const RUN_LINE = 28;
/** Left margin of a workflow longer than the screen. */
const EDGE = 48;
/** Under this a big workflow is not read at a glance either: it opens on its first blocks. */
const OVERVIEW = 0.5;
const READABLE = 0.75;
/** A run opens on a few blocks only, one of which may hold a decision to read. */
const CLOSE = 0.9;

interface Viewport {
  x: number;
  y: number;
  zoom: number;
}
interface Box {
  width: number;
  height: number;
}

function blockHeight(node: WorkflowNode): number {
  const outputs = outputHandles(node).length;
  return outputs > 2 ? HEADER + outputs * ROW + 8 : HEADER;
}

function bounds(items: readonly { node: WorkflowNode; size: Box }[]): { left: number; top: number; right: number; bottom: number } {
  return {
    left: Math.min(...items.map(({ node }) => node.position.x)),
    top: Math.min(...items.map(({ node }) => node.position.y)),
    right: Math.max(...items.map(({ node, size }) => node.position.x + size.width)),
    bottom: Math.max(...items.map(({ node, size }) => node.position.y + size.height))
  };
}

export function openingViewport(workflow: Pick<Workflow, "nodes" | "edges">, box: Box): Viewport | null {
  if (workflow.nodes.length === 0 || box.width <= 0 || box.height <= 0) return null;
  const { left, top, right, bottom } = bounds(
    workflow.nodes.map((node) => ({ node, size: node.type === "note" ? noteSize(node) : { width: BLOCK_WIDTH, height: blockHeight(node) } }))
  );
  const { padding, minZoom, maxZoom } = canvasFitOptions(workflow);
  const room = 1 - padding;
  const fits = Math.min((box.width * room) / (right - left), (box.height * room) / (bottom - top));
  const zoom = fits < Math.max(minZoom, OVERVIEW) ? Math.max(minZoom, READABLE) : Math.min(maxZoom, fits);
  const width = (right - left) * zoom;
  const height = (bottom - top) * zoom;
  return {
    x: Math.round(width > box.width * room ? EDGE - left * zoom : (box.width - width) / 2 - left * zoom),
    y: Math.round(height > box.height * room ? EDGE - top * zoom : (box.height - height) / 2 - top * zoom),
    zoom
  };
}

/** What a run is about right now, the most pressing first. */
const PRESSING = ["waiting", "running", "failed", "queued"] as const;

export function runOpeningViewport(
  workflow: Pick<Workflow, "nodes" | "edges">,
  overlay: Pick<RunOverlay, "nodes">,
  box: Box,
  options: { phone?: boolean; /** The step already open beside it. */ selected?: string } = {}
): Viewport | null {
  const { phone = false, selected } = options;
  if (box.width <= 0 || box.height <= 0) return null;
  const reached = workflow.nodes.flatMap((node) => {
    const status = overlay.nodes[node.id]?.status;
    if (node.type === "note" || !status || status === "skipped" || status === "pending") return [];
    // A waiting gate holds its decision too: the question, and its choices in rows (on a phone, one row).
    const decision =
      status === "waiting" && node.type === "gate"
        ? 32 + (phone ? 40 : 20 * Math.ceil(node.config.question.length / 32) + 38 * node.config.choices.length)
        : 0;
    return [{ node, status, size: { width: BLOCK_WIDTH, height: blockHeight(node) + RUN_LINE + decision } }];
  });
  if (reached.length === 0) return openingViewport(workflow, box);

  const all = bounds(reached);
  const fits = Math.min((box.width * 0.88) / (all.right - all.left), (box.height * 0.8) / (all.bottom - all.top));
  if (fits >= 0.62) {
    const zoom = Math.min(1, fits);
    return {
      x: Math.round((box.width - (all.left + all.right) * zoom) / 2),
      y: Math.round((box.height - (all.top + all.bottom) * zoom) / 2),
      zoom
    };
  }
  const zoom = phone ? 0.85 : CLOSE;
  const pressing = reached.find((entry) => entry.node.id === selected) ?? PRESSING.map((status) => reached.find((entry) => entry.status === status)).find((entry) => entry !== undefined);
  const { node, size } = pressing ?? reached.reduce((last, entry) => (entry.node.position.x > last.node.position.x ? entry : last));
  const { x, y } = node.position;
  return {
    // Near the right edge, so what led to it shows; never past the workflow's own start.
    x: Math.round(Math.min(EDGE - all.left * zoom, box.width - (phone ? 28 : 72) - (x + size.width) * zoom)),
    y: Math.round(Math.max(EDGE + 16, (box.height - size.height * zoom) / 2) - y * zoom),
    zoom
  };
}

type Edges = Pick<DOMRect, "left" | "right" | "top" | "bottom">;

/** The shortest pan (screen px) that brings `card` whole into `zone`; `right` is what hangs from its right side. */
export function panIntoView(card: Edges, zone: Edges, right = 24): { dx: number; dy: number } {
  const over = (from: number, to: number, min: number, max: number): number =>
    to - from > max - min || from < min ? min - from : to > max ? max - to : 0;
  return {
    dx: over(card.left, card.right, zone.left + 24, zone.right - right),
    dy: over(card.top, card.bottom, zone.top + 24, zone.bottom - 24)
  };
}
