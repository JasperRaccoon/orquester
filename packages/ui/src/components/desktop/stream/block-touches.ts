/**
 * Keep touches in `container` from its descendants (a client's own touch handling, its canvas focus)
 * and from making compatibility mouse events. Returns the function that lets them through again.
 */
export function blockTouches(container: HTMLElement): () => void {
  const block = (e: TouchEvent) => {
    e.stopPropagation();
    if (e.cancelable) e.preventDefault();
  };
  const types = ["touchstart", "touchmove", "touchend", "touchcancel"] as const;
  for (const type of types) container.addEventListener(type, block, { capture: true, passive: false });
  return () => {
    for (const type of types) container.removeEventListener(type, block, { capture: true });
  };
}
