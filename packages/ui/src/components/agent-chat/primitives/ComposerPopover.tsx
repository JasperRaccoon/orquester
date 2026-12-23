import React from "react";
import { createPortal } from "react-dom";
import { useOpenLayer } from "../../../hooks/use-open-layer";
import { cn } from "../../../lib/cn";
import { dismissWhenChatTabLeaves, isChatTabListenerActive, ownChatSessionOf } from "../../../lib/agent-chat-active-tab";
import { usePortalContainer } from "../../../lib/portal-container";

/**
 * The composer's own anchored popover — also the timeline's and the banners',
 * so it lives with the chat's primitives rather than in `composer/`.
 *
 * It exists rather than reusing `components/ui/Dropdown` for one structural
 * reason: §7.4's `data-composer-shortcut` convention needs the attribute on
 * the real `<button>`, and `Dropdown` renders its trigger button itself with
 * no way to pass props through. Here the caller renders the button, so a chip
 * that moves into an overflow menu keeps its token — and a menu absorbing two
 * controls can carry both.
 *
 * It opens **upwards** by default, because every one of its callers lives in a
 * bar pinned to the bottom of the view, and flips down only when there is no
 * room above.
 *
 * Focus: closing returns focus where the caller says, which for every composer
 * control is the composer itself — a floating layer must never leave focus
 * stranded on a button that has just disappeared.
 * *T3: `composerEventScope.ts:12-28`.*
 *
 * Escape: an open layer while it is up (`useOpenLayer`). The chat's `window`
 * Escape handlers — the shell's and the composer's arm — run in the capture
 * phase before the listener below, so they stand down for it. They used to act
 * under it: with focus in the panel the key stopped the turn (or left the
 * drill-in) and never reached the popover, and with focus on the trigger one
 * Escape did both.
 */

export interface ComposerPopoverTriggerProps {
  ref: React.Ref<HTMLButtonElement>;
  onClick: () => void;
  "aria-expanded": boolean;
  "aria-haspopup": "menu";
}

export interface ComposerPopoverProps {
  renderTrigger: (props: ComposerPopoverTriggerProps) => React.ReactNode;
  /** `close` is passed in so an item can act and dismiss in one handler. */
  children: (close: () => void) => React.ReactNode;
  /** Accessible name of the panel. */
  label: string;
  align?: "start" | "end";
  /** Tailwind width class for the panel. */
  width?: string;
  /** Where focus lands on close. Defaults to the trigger. */
  returnFocusTo?: () => HTMLElement | null;
  onOpenChange?: (open: boolean) => void;
}

interface PanelPosition {
  left: number;
  top?: number;
  bottom?: number;
  maxHeight: number;
  maxWidth: number;
}

const GAP = 6;
const MARGIN = 8;

export function ComposerPopover({
  renderTrigger,
  children,
  label,
  align = "start",
  width = "w-64",
  returnFocusTo,
  onOpenChange
}: ComposerPopoverProps): React.ReactElement {
  const [open, setOpen] = React.useState(false);
  const [position, setPosition] = React.useState<PanelPosition | null>(null);
  const triggerRef = React.useRef<HTMLButtonElement>(null);
  const panelRef = React.useRef<HTMLDivElement | null>(null);
  const portalContainer = usePortalContainer();
  useOpenLayer(open);

  const setOpenState = React.useCallback(
    (next: boolean) => {
      setOpen(next);
      onOpenChange?.(next);
    },
    [onOpenChange]
  );

  const close = React.useCallback(() => {
    setOpenState(false);
    const target = returnFocusTo?.() ?? triggerRef.current;
    target?.focus({ preventScroll: true });
  }, [returnFocusTo, setOpenState]);

  const updatePosition = React.useCallback(() => {
    const element = triggerRef.current;
    if (!element) return;
    const rect = element.getBoundingClientRect();
    // The room that is actually visible: with a phone's keyboard up only the
    // visual viewport shrinks, so the layout viewport overstates it and a
    // panel sized from it would sit under the keyboard. The panel's own
    // `bottom` stays in layout-viewport terms, like the trigger's rect.
    const visual = window.visualViewport;
    const visibleTop = visual?.offsetTop ?? 0;
    const visibleBottom = visual ? visual.offsetTop + visual.height : window.innerHeight;
    const spaceAbove = rect.top - visibleTop - MARGIN;
    const spaceBelow = visibleBottom - rect.bottom - MARGIN;
    // Upwards by default: every caller sits in a bottom-pinned bar.
    const openUp = spaceAbove >= 200 || spaceAbove >= spaceBelow;
    const maxWidth = Math.max(180, window.innerWidth - MARGIN * 2);
    // Measure the panel when it exists so an `end` alignment is exact rather
    // than a guess from the trigger's own width.
    const panelWidth = panelRef.current?.getBoundingClientRect().width ?? 256;
    const rawLeft = align === "end" ? rect.right - panelWidth : rect.left;
    const left = Math.min(
      Math.max(MARGIN, rawLeft),
      Math.max(MARGIN, window.innerWidth - MARGIN - Math.min(panelWidth, maxWidth))
    );
    setPosition({
      left,
      ...(openUp ? { bottom: window.innerHeight - rect.top + GAP } : { top: rect.bottom + GAP }),
      maxHeight: Math.max(140, (openUp ? spaceAbove : spaceBelow) - GAP),
      maxWidth
    });
  }, [align]);

  React.useLayoutEffect(() => {
    if (open) updatePosition();
  }, [open, updatePosition]);

  // The first pass has no panel to measure, so an `end` alignment is a guess
  // from a default width. Re-measure the moment the panel exists, before the
  // browser paints it, so the menu never visibly jumps into place.
  const attachPanel = React.useCallback(
    (node: HTMLDivElement | null) => {
      panelRef.current = node;
      if (node) updatePosition();
    },
    [updatePosition]
  );

  // Leaving its thread's tab closes it.
  //
  // The Escape gate below keeps a hidden tab's popover from stealing the key,
  // but it cannot un-strand the panel: this portals out of the tab (to
  // `document.body` in the app), so a
  // menu left open in one thread floats over the next one, outside the CSS
  // class that hides its tab. Closing when the visible chat tab moves AWAY
  // from its own thread settles that — and only then: in the grid view the
  // click that opens it also activates its cell, and `MainView` publishes
  // that activation after this subscription, in the same commit, so closing
  // on any change shut the menu the moment it opened (micro-fix). Its own
  // thread is read from where the trigger sits (`ownChatSessionOf`): this
  // popover serves the composer, the timeline and the banners alike.
  //
  // `setOpenState`, not `close`: returning focus would pull it to a trigger in
  // the tab the user just left.
  React.useEffect(() => {
    if (!open) return;
    return dismissWhenChatTabLeaves(ownChatSessionOf(triggerRef.current))(() => setOpenState(false));
  }, [open, setOpenState]);

  React.useEffect(() => {
    if (!open) return;
    // The event's path, not its target: from the document, a press inside a
    // shadow root (the embeddable chat) targets the shadow host, so a
    // `contains(target)` check read every press on the panel or the trigger
    // as outside.
    const onPointerDown = (event: MouseEvent) => {
      const path = event.composedPath();
      const trigger = triggerRef.current;
      const panel = panelRef.current;
      if (!(trigger !== null && path.includes(trigger)) && !(panel !== null && path.includes(panel))) {
        setOpenState(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      /*
       * V1 §7: tab-gated like every other keyboard listener in agent-chat.
       * A hidden tab keeps its subtree mounted, so an open popover there would
       * swallow Escape (`stopPropagation` + `preventDefault` below) and the
       * VISIBLE tab's turn would never be interrupted. The trigger lives in
       * the composer shell, so a hidden tab's trigger has no layout box.
       */
      if (!isChatTabListenerActive(undefined, triggerRef.current)) return;
      // The composer's own Escape interrupts a turn; a menu takes it first.
      event.stopPropagation();
      event.preventDefault();
      close();
    };
    const onReflow = () => updatePosition();
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("resize", onReflow);
    window.addEventListener("scroll", onReflow, true);
    // The keyboard opening or closing resizes only the visual viewport.
    window.visualViewport?.addEventListener("resize", onReflow);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("resize", onReflow);
      window.removeEventListener("scroll", onReflow, true);
      window.visualViewport?.removeEventListener("resize", onReflow);
    };
  }, [close, open, setOpenState, updatePosition]);

  return (
    <>
      {renderTrigger({
        ref: triggerRef,
        onClick: () => (open ? close() : setOpenState(true)),
        "aria-expanded": open,
        "aria-haspopup": "menu"
      })}
      {open && position
        ? createPortal(
            <div
              ref={attachPanel}
              role="menu"
              aria-label={label}
              data-chat-composer-floating-layer="true"
              style={{
                position: "fixed",
                left: position.left,
                top: position.top,
                bottom: position.bottom,
                maxHeight: position.maxHeight,
                maxWidth: position.maxWidth
              }}
              className={cn(
                // Above the app's Modal (z-100) and BottomSheet (z-110), like
                // every other portaled panel in this codebase.
                "ac-scroll-thin z-[120] overflow-y-auto rounded-lg border border-neutral-800",
                "bg-neutral-900 p-1 shadow-xl shadow-black/40",
                width
              )}
            >
              {children(close)}
            </div>,
            portalContainer
          )
        : null}
    </>
  );
}

export interface ComposerMenuRowProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  icon?: React.ReactNode;
  selected?: boolean;
  /** The muted second line: a description, a scope, an argument hint. */
  hint?: React.ReactNode;
  /** Right-aligned trailing slot — a check, a digit, a badge. */
  trailing?: React.ReactNode;
}

/** One row inside a {@link ComposerPopover}. */
export function ComposerMenuRow({
  icon,
  selected,
  hint,
  trailing,
  className,
  children,
  ...props
}: ComposerMenuRowProps): React.ReactElement {
  return (
    <button
      type="button"
      role="menuitem"
      data-selected={selected ? "true" : undefined}
      className={cn(
        "ac-press flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left coarse:py-2.5",
        "focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500",
        "disabled:pointer-events-none disabled:opacity-40",
        selected
          ? "bg-neutral-800/60 text-neutral-100"
          : "text-neutral-300 hover:bg-neutral-800/50 hover:text-neutral-100",
        className
      )}
      {...props}
    >
      {icon ? (
        <span className="flex h-4 w-4 shrink-0 items-center justify-center text-neutral-500">
          {icon}
        </span>
      ) : null}
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="truncate text-sm">{children}</span>
        {hint ? <span className="truncate text-[11px] text-neutral-500">{hint}</span> : null}
      </span>
      {trailing ? <span className="shrink-0">{trailing}</span> : null}
    </button>
  );
}
