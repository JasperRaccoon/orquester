import { useEffect, useState } from "react";

import { onViewportChange } from "./on-viewport-change";

function measure(): number {
  // Rounded: the visual viewport reports fractional px on a zoomed/pinched
  // page, and a sub-pixel delta would re-render the whole shell (and re-fit
  // every terminal) for no visible change.
  return Math.round(window.visualViewport?.height ?? window.innerHeight);
}

/**
 * The visual viewport height in px (falls back to innerHeight). Used to size
 * the app shell so it always fits *above* the on-screen keyboard — the layout
 * (and the in-flow terminal + key bar) deterministically resizes instead of
 * being overlaid, avoiding scroll jumps and element flashes.
 */
export function useViewportHeight(): number {
  const [height, setHeight] = useState(() => (typeof window === "undefined" ? 0 : measure()));

  useEffect(() => onViewportChange(() => setHeight(measure())), []);

  return height;
}
