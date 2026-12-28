/**
 * The desktop agent overlay's geometry and marks, pure: which action entries
 * draw a mark over the desktop (a click ripple, a drag trail, scroll chevrons, a typed-text bubble,
 * a key chip), and where in the view a display point lands.
 *
 * Entry points are display pixels. The stream client maps them to on-screen client points, zoom and
 * pan included; {@link clientToBox} places those in the overlay's own box.
 */

import type { DesktopActionEntry, DesktopMouseButton, DesktopScrollDirection } from "@orquester/api";

import { DESKTOP_TYPED_TEXT_MAX, formatDesktopKeys } from "../../../lib/desktops/handoff.logic";

/** How long a mark stays (each fades in ~1.2 s). */
export const DESKTOP_MARK_MS = 1200;

export interface ViewPoint {
  x: number;
  y: number;
}

/** A display point → overlay pixels, or null where it cannot be placed (not on screen, unknown geometry). */
export type MapDisplayPoint = (x: number, y: number) => ViewPoint | null;

export interface Rect {
  left: number;
  top: number;
  width: number;
  height: number;
}

/**
 * A point in client (CSS) pixels → pixels from the top-left of `container` (the overlay box), or null
 * outside it (scrolled, panned or zoomed out of view). The stream's `displayToClient` measures its
 * surface's on-screen rectangle, so its points already include the view's local zoom.
 */
export function clientToBox(point: ViewPoint, container: Rect): ViewPoint | null {
  if (!Number.isFinite(point.x) || !Number.isFinite(point.y)) return null;
  const x = point.x - container.left;
  const y = point.y - container.top;
  const slack = 1;
  if (x < -slack || y < -slack || x > container.width + slack || y > container.height + slack) return null;
  return { x, y };
}

// ---------------------------------------------------------------------------
// Marks
// ---------------------------------------------------------------------------

export type DesktopOverlayMark =
  | { kind: "click"; id: string; at: ViewPoint; button: DesktopMouseButton; count: number; label: string; failed: boolean }
  | { kind: "press"; id: string; at: ViewPoint; down: boolean; label: string; failed: boolean }
  | { kind: "move"; id: string; at: ViewPoint; failed: boolean }
  | { kind: "drag"; id: string; from: ViewPoint; to: ViewPoint; failed: boolean }
  | { kind: "scroll"; id: string; at: ViewPoint | null; direction: DesktopScrollDirection; failed: boolean }
  | { kind: "text"; id: string; at: ViewPoint | null; text: string; failed: boolean }
  | { kind: "key"; id: string; label: string; failed: boolean }
  /** A pointer action whose point cannot be placed: its summary alone, at the top. */
  | { kind: "label"; id: string; label: string; failed: boolean };

const BUTTON_WORDS: Record<DesktopMouseButton, string> = { left: "Click", middle: "Middle click", right: "Right click" };

function clickLabel(button: DesktopMouseButton, count: number): string {
  const word = BUTTON_WORDS[button];
  if (count === 2) return button === "left" ? "Double click" : `${word} ×2`;
  if (count === 3) return button === "left" ? "Triple click" : `${word} ×3`;
  return word;
}

/** Typed text as its bubble shows it: one line, at most 60 characters. */
export function typedBubbleText(text: string): string {
  const line = text.replace(/\r?\n/g, " ⏎ ").replace(/\t/g, " ");
  return line.length > DESKTOP_TYPED_TEXT_MAX ? `${line.slice(0, DESKTOP_TYPED_TEXT_MAX - 1)}…` : line;
}

/**
 * The mark an entry draws, with its points mapped into the view; null for reads (screenshots,
 * waits, the clipboard) and anything with nothing to show.
 */
export function desktopOverlayMark(entry: DesktopActionEntry, map: MapDisplayPoint): DesktopOverlayMark | null {
  const failed = !entry.ok;
  const at = entry.point ? map(entry.point.x, entry.point.y) : null;
  const unplaced = (): DesktopOverlayMark => ({ kind: "label", id: entry.id, label: entry.summary, failed });
  switch (entry.kind) {
    case "click": {
      if (!at) return unplaced();
      const button = entry.button ?? "left";
      const count = Math.min(3, Math.max(1, entry.count ?? 1));
      return { kind: "click", id: entry.id, at, button, count, label: clickLabel(button, count), failed };
    }
    case "mouse_down":
    case "mouse_up": {
      if (!at) return unplaced();
      const down = entry.kind === "mouse_down";
      return { kind: "press", id: entry.id, at, down, label: down ? "Button down" : "Button up", failed };
    }
    case "move":
      return at ? { kind: "move", id: entry.id, at, failed } : null;
    case "drag": {
      const to = entry.to ? map(entry.to.x, entry.to.y) : null;
      return at && to ? { kind: "drag", id: entry.id, from: at, to, failed } : unplaced();
    }
    case "scroll":
      return entry.direction ? { kind: "scroll", id: entry.id, at, direction: entry.direction, failed } : unplaced();
    case "type":
      return entry.text ? { kind: "text", id: entry.id, at, text: typedBubbleText(entry.text), failed } : null;
    case "key":
      return { kind: "key", id: entry.id, label: entry.keys ? formatDesktopKeys(entry.keys) : entry.summary, failed };
    default:
      return null;
  }
}
