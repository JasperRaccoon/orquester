import { useLayoutEffect, useRef } from "react";
import { prefersReducedMotion } from "./unfold";

const EASE = "cubic-bezier(0.16, 1, 0.3, 1)";

/**
 * A list whose items travel to their new place when the order changes, instead
 * of jumping there. Give the container the returned ref and `relative`, and
 * each direct child a `data-flip` key. A change in the middle of a move starts
 * from where the item is on screen; a new item fades in; with reduced motion
 * nothing moves.
 */
export function useFlipList<T extends HTMLElement>(): React.RefObject<T> {
  const host = useRef<T>(null);
  const places = useRef(new Map<string, number>());
  const moves = useRef(new Map<string, Animation>());

  useLayoutEffect(() => {
    const list = host.current;
    if (!list) return;
    const items = Array.from(list.children).filter((el): el is HTMLElement => el instanceof HTMLElement && el.dataset.flip !== undefined);
    const before = places.current;
    const now = new Map(items.map((el) => [el.dataset.flip!, el.offsetTop]));
    places.current = now;
    // Nothing to compare with, or nobody looking (a closed drawer still renders).
    if (before.size === 0 || list.getClientRects().length === 0 || typeof list.animate !== "function" || prefersReducedMotion()) return;

    const started = items.map((el) => {
      const key = el.dataset.flip!;
      const from = before.get(key);
      if (from === undefined) return { el, key, by: null };
      const inFlight = moves.current.has(key) ? new DOMMatrixReadOnly(getComputedStyle(el).transform).m42 : 0;
      return { el, key, by: from === now.get(key) ? 0 : from + inFlight - now.get(key)! };
    });
    const furthest = Math.max(0, ...started.map(({ by }) => Math.abs(by ?? 0)));
    for (const { el, key, by } of started) {
      if (by === 0) continue;
      moves.current.get(key)?.cancel();
      const move =
        by === null
          ? el.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 220, easing: "ease-out" })
          : el.animate(
              [{ transform: `translateY(${by}px)`, zIndex: Math.abs(by) === furthest ? 1 : 0 }, { transform: "none", zIndex: Math.abs(by) === furthest ? 1 : 0 }],
              { duration: 320, easing: EASE }
            );
      moves.current.set(key, move);
      move.onfinish = () => {
        if (moves.current.get(key) === move) moves.current.delete(key);
      };
    }
  });

  return host;
}
