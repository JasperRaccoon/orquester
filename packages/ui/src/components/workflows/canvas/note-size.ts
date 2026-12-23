import type { WorkflowNode } from "@orquester/api";

export const NOTE_DEFAULT_SIZE = { width: 240, height: 160 };

/** A note's size from its record (anything unreadable is the default). */
export function noteSize(node: WorkflowNode): { width: number; height: number } {
  const size = (node as { size?: unknown }).size;
  if (size && typeof size === "object") {
    const { width, height } = size as { width?: unknown; height?: unknown };
    if (typeof width === "number" && typeof height === "number" && width >= 120 && height >= 60) {
      return { width: Math.min(2000, width), height: Math.min(2000, height) };
    }
  }
  return NOTE_DEFAULT_SIZE;
}
