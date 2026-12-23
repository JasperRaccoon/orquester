import type React from "react";
import { useEffect, useMemo, useState } from "react";

/**
 * Auto-dismiss for a toast that only *tells* the user something.
 *
 * The toast column floats over the main area, so a toast that never leaves
 * covers the top of whatever is behind it — an end-to-end pass
 * found launch-failure and sign-in toasts still sitting over the timeline and
 * the tab strip after twenty-five minutes.
 *
 * A toast carrying an action (a refused resume offering "Start fresh", an auth
 * failure offering "Open Settings") gets the longer {@link ACTION_TOAST_AUTO_DISMISS_MS}
 * rather than no timer at all: the affordance survives the toast — the thread
 * keeps its own auth banner and the usage overview its auth state, and a fresh
 * launch is one "+" away — while a card that never leaves covers the tab strip
 * and the top of every timeline (T3's notices are transient, `sonner` defaults).
 * The remembered auth dismissal still applies, so a timed-out auth toast does
 * not come back for the same failure.
 *
 * The timer restarts whenever `key` changes, so a second notice arriving while
 * the first is up gets its own full reading time rather than inheriting the
 * remains of the previous one. It also stops while the toast is pointed at or
 * holds focus (the returned handlers go on the card) and starts over after:
 * nothing leaves while it is being read.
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
