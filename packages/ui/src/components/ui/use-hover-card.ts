import React from "react";

const OPEN_DELAY_MS = 350;
const CLOSE_DELAY_MS = 150;
const CARD_GAP = 6;
const CARD_MARGIN = 8;
/** `w-80`, for a card that is not measured yet. */
const CARD_WIDTH = 320;

interface CardPosition {
  left: number;
  top?: number;
  bottom?: number;
  maxWidth: number;
}

/** Below the anchor when there is room (else above), kept inside the window. */
function placeCard(anchor: HTMLElement, cardWidth: number, minBelow: number): CardPosition {
  // An anchor that wraps has several boxes; the card hangs off the first.
  const rect = anchor.getClientRects()[0] ?? anchor.getBoundingClientRect();
  const maxWidth = Math.max(200, window.innerWidth - CARD_MARGIN * 2);
  const width = Math.min(cardWidth, maxWidth);
  const left = Math.min(Math.max(CARD_MARGIN, rect.left), Math.max(CARD_MARGIN, window.innerWidth - CARD_MARGIN - width));
  const spaceBelow = window.innerHeight - rect.bottom;
  const below = spaceBelow >= minBelow || spaceBelow >= rect.top;
  return below
    ? { left, top: rect.bottom + CARD_GAP, maxWidth }
    : { left, bottom: window.innerHeight - rect.top + CARD_GAP, maxWidth };
}

function isFocusVisible(element: HTMLElement): boolean {
  try {
    return element.matches(":focus-visible");
  } catch {
    return true;
  }
}

/**
 * A card with details about an inline control, opened by hover or keyboard focus and closed by
 * leaving or Escape. The caller spreads `anchorProps` on the control and, while `open`, `cardProps`
 * on the portalled card. `minBelow` is the room under the anchor, in px, that is always enough.
 */
export function useHoverCard<A extends HTMLElement>(minBelow: number) {
  const anchorRef = React.useRef<A>(null);
  const cardRef = React.useRef<HTMLDivElement>(null);
  const [open, setOpen] = React.useState(false);
  const [position, setPosition] = React.useState<CardPosition | null>(null);
  const timer = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const cardId = React.useId();

  const clearTimer = React.useCallback(() => {
    if (timer.current !== null) clearTimeout(timer.current);
    timer.current = null;
  }, []);
  React.useEffect(() => clearTimer, [clearTimer]);
  const change = React.useCallback(
    (next: boolean, delay: number) => {
      clearTimer();
      if (delay === 0) setOpen(next);
      else timer.current = setTimeout(() => setOpen(next), delay);
    },
    [clearTimer]
  );
  const close = React.useCallback(() => change(false, 0), [change]);
  const reposition = React.useCallback(() => {
    if (!anchorRef.current) return;
    setPosition(placeCard(anchorRef.current, cardRef.current?.getBoundingClientRect().width ?? CARD_WIDTH, minBelow));
  }, [minBelow]);

  // A passive effect (the static renderer warns on a layout one): the card stays hidden until placed.
  React.useEffect(() => {
    if (open) reposition();
    else setPosition(null);
  }, [open, reposition]);

  React.useEffect(() => {
    if (!open) return;
    // Escape closes the card without taking the key from the chat (it still stops a turn); window
    // capture, so no other Escape handler can hide it from us.
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") close();
    };
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("resize", reposition);
    window.addEventListener("scroll", reposition, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("resize", reposition);
      window.removeEventListener("scroll", reposition, true);
    };
  }, [open, close, reposition]);

  const anchorProps = {
    ref: anchorRef,
    "aria-describedby": open ? cardId : undefined,
    onPointerEnter: (event: React.PointerEvent) => {
      // A tap follows the control; a card would only stand in its way.
      if (event.pointerType !== "touch") change(true, OPEN_DELAY_MS);
    },
    onPointerLeave: (event: React.PointerEvent) => {
      if (event.pointerType !== "touch") change(false, CLOSE_DELAY_MS);
    },
    onFocus: (event: React.FocusEvent<A>) => {
      if (isFocusVisible(event.currentTarget)) change(true, 0);
    },
    onBlur: close
  };
  const style: React.CSSProperties = {
    position: "fixed",
    left: position?.left ?? -9999,
    top: position?.top,
    bottom: position?.bottom,
    maxWidth: position?.maxWidth,
    visibility: position ? "visible" : "hidden"
  };
  const cardProps = {
    ref: cardRef,
    id: cardId,
    role: "tooltip",
    onPointerEnter: clearTimer,
    onPointerLeave: () => change(false, CLOSE_DELAY_MS),
    style
  };
  return { open, close, anchorRef, anchorProps, cardProps };
}
