/**
 * Where the editor's canvas opens: the whole workflow, centred, while its
 * cards stay readable; one too long for that opens at the readable zoom on its
 * first blocks, near the left edge, so it is read from its trigger on rather
 * than from the middle. Sizes are the cards' own, so nothing waits for React
 * Flow to measure them.
 */

import { outputHandles, type Workflow } from "@orquester/api";

import { canvasFitOptions } from "../../../lib/workflows/canvas-fit";
import { noteSize } from "./note-size";

const BLOCK_WIDTH = 240;
const HEADER = 60;
const ROW = 24;
/** Left margin of a workflow longer than the screen. */
const EDGE = 48;

export function openingViewport(
  workflow: Pick<Workflow, "nodes" | "edges">,
  box: { width: number; height: number }
): { x: number; y: number; zoom: number } | null {
  if (workflow.nodes.length === 0 || box.width <= 0 || box.height <= 0) return null;
  let left = Infinity;
  let top = Infinity;
  let right = -Infinity;
  let bottom = -Infinity;
  for (const node of workflow.nodes) {
    const outputs = node.type === "note" ? 0 : outputHandles(node).length;
    const size = node.type === "note" ? noteSize(node) : { width: BLOCK_WIDTH, height: outputs > 2 ? HEADER + outputs * ROW + 8 : HEADER };
    left = Math.min(left, node.position.x);
    top = Math.min(top, node.position.y);
    right = Math.max(right, node.position.x + size.width);
    bottom = Math.max(bottom, node.position.y + size.height);
  }
  const { padding, minZoom, maxZoom } = canvasFitOptions(workflow);
  const room = 1 - padding;
  const fits = Math.min((box.width * room) / (right - left), (box.height * room) / (bottom - top));
  const zoom = Math.min(maxZoom, Math.max(minZoom, fits));
  const width = (right - left) * zoom;
  const height = (bottom - top) * zoom;
  return {
    x: Math.round(width > box.width * room ? EDGE - left * zoom : (box.width - width) / 2 - left * zoom),
    y: Math.round(height > box.height * room ? EDGE - top * zoom : (box.height - height) / 2 - top * zoom),
    zoom
  };
}
