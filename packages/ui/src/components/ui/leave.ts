/**
 * An overlay's exit. React removes a closed overlay at once, and everything
 * that depends on the close — focus return, the layer stack, Escape, tests —
 * keeps that timing. What plays the exit is the removed DOM itself, put back
 * for a moment as an inert picture nothing can focus, click or find by role.
 *
 * No exit with reduced motion, or where there is no Web Animations API (jsdom).
 */

/** Marks the picture; `globals.css` stops its CSS animations, which would replay on the way back in. */
const LEAVING = "data-leaving";

/** An element of the overlay and the state it ends in. */
export type LeavePart = [element: Element | null | undefined, to: Keyframe];

/** True for an overlay that has closed and is only playing its exit. */
export function isLeaving(node: Element | null): boolean {
  return node?.closest(`[${LEAVING}]`) != null;
}

/**
 * Plays `parts` on `node`, which is about to be removed: call it from a layout
 * effect's cleanup or a ref callback given null, while `node` is still in the
 * document. A node that turns out to stay (a StrictMode rehearsal, a ref that
 * only changed identity) is left alone.
 */
export function leave(node: HTMLElement | null, duration: number, parts: LeavePart[]): void {
  const parent = node?.parentNode;
  if (!node || !parent || typeof node.animate !== "function") return;
  if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  // Embedded documents reload when they are put back.
  if (node.querySelector("iframe, video, object, embed")) return;
  const scrolled = Array.from(node.querySelectorAll<HTMLElement>('[class*="overflow-"]'))
    .concat(node)
    .filter((element) => element.scrollTop > 0 || element.scrollLeft > 0)
    .map((element) => ({ element, top: element.scrollTop, left: element.scrollLeft }));

  queueMicrotask(() => {
    if (node.isConnected || !parent.isConnected) return;
    node.setAttribute(LEAVING, "");
    node.setAttribute("aria-hidden", "true");
    node.setAttribute("inert", "");
    for (const element of [node, ...node.querySelectorAll("[role='dialog'], [role='menu']")]) {
      element.removeAttribute("role");
    }
    parent.appendChild(node);
    for (const { element, top, left } of scrolled) element.scrollTo(left, top);
    for (const [element, to] of parts) {
      element?.animate([to], { duration, easing: "cubic-bezier(0.4, 0, 1, 1)", fill: "forwards" });
    }
    setTimeout(() => node.remove(), duration);
  });
}
