import { useLayoutEffect, useRef } from "react";

const MOVE = { duration: 200, easing: "cubic-bezier(0.16, 1, 0.3, 1)" };

const still = (): boolean =>
  typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;

/**
 * Tabs that travel to their new place when one opens, closes or is dragged,
 * instead of jumping there, and a new one that rises into its own. `nodes`
 * holds each tab's element by id; `ids` is their order. It runs in step with
 * `Glide` (same time, same curve), so the selection stays under its tab.
 */
export function useTabMotion(ids: readonly string[], nodes: React.MutableRefObject<Map<string, HTMLElement>>): void {
  const key = ids.join(" ");
  const seen = useRef(key);
  const before = useRef<Map<string, number> | null>(null);
  // Read while the old tabs are still in the page: after the commit their
  // places are gone, and measuring on every render would cost a layout each.
  if (seen.current !== key && before.current === null) {
    before.current = new Map(Array.from(nodes.current, ([id, node]) => [id, node.offsetLeft]));
  }

  useLayoutEffect(() => {
    const from = before.current;
    before.current = null;
    seen.current = key;
    if (from === null || still()) return;
    for (const id of key.split(" ")) {
      const node = nodes.current.get(id);
      if (!node || typeof node.animate !== "function") continue;
      const at = from.get(id);
      if (at === undefined) {
        node.animate([{ opacity: 0, transform: "translateY(8px)" }, { opacity: 1, transform: "none" }], MOVE);
      } else if (at !== node.offsetLeft) {
        node.animate([{ transform: `translateX(${at - node.offsetLeft}px)` }, { transform: "none" }], MOVE);
      }
    }
  }, [key, nodes]);
}
