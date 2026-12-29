import { useEffect, useState } from "react";

import { onViewportChange } from "../../../hooks/on-viewport-change";
import { isSoftKeyboardOpen } from "../../../hooks/use-soft-keyboard-open";

export interface VisualViewportBox {
  /** The visual viewport's top in layout-viewport px (iOS scrolls it under the keyboard). */
  top: number;
  height: number;
  /** An on-screen keyboard is up (the visual viewport lost ≥ 150 px). */
  keyboard: boolean;
}

function measure(): VisualViewportBox {
  const viewport = typeof window !== "undefined" ? window.visualViewport : null;
  if (!viewport) {
    const height = typeof window !== "undefined" ? window.innerHeight : 0;
    return { top: 0, height, keyboard: false };
  }
  return {
    top: Math.round(viewport.offsetTop),
    height: Math.round(viewport.height),
    keyboard: isSoftKeyboardOpen()
  };
}

/**
 * The visible part of the screen, for a fixed overlay that must stay above the
 * soft keyboard (a sheet, a full-screen editor): position it at `top` with
 * `height` and the focused field is never behind the keyboard. One
 * measurement per frame, like `useViewportHeight`.
 */
export function useVisualViewportBox(active = true): VisualViewportBox {
  const [box, setBox] = useState(measure);
  useEffect(() => {
    if (!active) return;
    return onViewportChange(() =>
      setBox((current) => {
        const next = measure();
        return next.top === current.top && next.height === current.height && next.keyboard === current.keyboard ? current : next;
      })
    );
  }, [active]);
  return box;
}
