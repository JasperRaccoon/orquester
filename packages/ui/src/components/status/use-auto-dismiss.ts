import type React from "react";
import { useEffect, useMemo, useState } from "react";

/**
 * Auto-dismiss: the toast column floats over the tabs and the timeline, so no toast stays forever.
 * One with an action gets longer; what its action does can be reached elsewhere too. A timed-out
 * auth toast counts as dismissed: it does not come back for the same failure.
 *
 * A new `key` restarts the timer. Pointing at or focusing the card (the returned handlers go on it)
 * pauses the timer, which then starts over.
 */
export const TOAST_AUTO_DISMISS_MS = 12_000;
export const ACTION_TOAST_AUTO_DISMISS_MS = 20_000;

/** Handlers for the toast's card: what is being read or operated does not time out. */
export interface AutoDismissHold {
  onPointerEnter: (event: React.PointerEvent) => void;
  onPointerLeave: () => void;
  onFocus: () => void;
  onBlur: () => void;
}

export function useAutoDismiss(
  key: string | null,
  dismiss: () => void,
  ms = TOAST_AUTO_DISMISS_MS
): AutoDismissHold {
  const [pointed, setPointed] = useState(false);
  const [focused, setFocused] = useState(false);
  const held = pointed || focused;
  // The card that was held is gone: the next one starts free.
  useEffect(() => {
    if (key !== null) return;
    setPointed(false);
    setFocused(false);
  }, [key]);
  useEffect(() => {
    if (key === null || held) {
      return;
    }
    const timer = setTimeout(dismiss, ms);
    return () => clearTimeout(timer);
  }, [key, dismiss, ms, held]);
  return useMemo(
    () => ({
      // A finger never "leaves" reliably: touch keeps the plain timer.
      onPointerEnter: (event) => event.pointerType === "mouse" && setPointed(true),
      onPointerLeave: () => setPointed(false),
      onFocus: () => setFocused(true),
      onBlur: () => setFocused(false)
    }),
    []
  );
}
