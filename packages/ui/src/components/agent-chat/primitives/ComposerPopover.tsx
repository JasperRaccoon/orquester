import React from "react";
import { createPortal } from "react-dom";
import { Check } from "lucide-react";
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
 * Keys: the arrows, Home and End walk its rows from the trigger, from nothing
 * or from a row, so opening it never has to take focus (on a phone that would
 * drop the keyboard). A text field in the panel keeps its own arrows; one marked
 * `data-menu-filter` hands Up and Down to the rows it filters.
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
/** Taller than this a menu reads as a page: it scrolls instead. */
const MAX_HEIGHT = 560;

/** What the arrow keys walk. */
const ROW = '[role^="menuitem"]:not(:disabled)';

/** Move focus among the panel's rows; false when the key is not one of ours. */
function walkRows(panel: HTMLElement, trigger: HTMLElement | null, event: KeyboardEvent): boolean {
  const at = event.composedPath()[0] as HTMLElement | undefined;
  const inPanel = at !== undefined && event.composedPath().includes(panel);
  if (!inPanel && at !== trigger && at !== at?.ownerDocument?.body) return false;
  const field = at?.matches?.("input, textarea, select") === true;
  const vertical = event.key === "ArrowDown" || event.key === "ArrowUp";
  if (field && !(vertical && at?.hasAttribute("data-menu-filter"))) return false;
  // Choices laid out side by side also answer Left and Right.
  const inline = at?.closest?.("[data-menu-inline]") != null;
  const step =
    event.key === "ArrowDown" || (inline && event.key === "ArrowRight")
      ? 1
      : event.key === "ArrowUp" || (inline && event.key === "ArrowLeft")
        ? -1
        : 0;
  if (step === 0 && event.key !== "Home" && event.key !== "End") return false;
  const rows = Array.from(panel.querySelectorAll<HTMLElement>(ROW));
  if (rows.length === 0) return false;
  const current = at ? rows.indexOf(at) : -1;
  // From outside the rows, Down starts on the chosen one.
  const chosen = rows.findIndex((row) => row.dataset.selected === "true");
  const next =
    event.key === "Home"
      ? 0
      : event.key === "End"
        ? rows.length - 1
        : current === -1
          ? field
            ? step === 1 ? 0 : rows.length - 1
            : chosen !== -1 ? chosen : step === 1 ? 0 : rows.length - 1
          : (current + step + rows.length) % rows.length;
  rows[next]?.focus({ preventScroll: true });
  rows[next]?.scrollIntoView?.({ block: "nearest" });
  return true;
}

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
      maxHeight: Math.min(MAX_HEIGHT, Math.max(140, (openUp ? spaceAbove : spaceBelow) - GAP)),
      maxWidth
    });
  }, [align]);

  React.useLayoutEffect(() => {
    if (open) updatePosition();
  }, [open, updatePosition, width]);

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
      if (event.key !== "Escape") {
        const panel = panelRef.current;
        if (
          panel !== null &&
          !event.defaultPrevented && !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey &&
          isChatTabListenerActive(undefined, triggerRef.current) &&
          walkRows(panel, triggerRef.current, event)
        ) {
          event.stopPropagation();
          event.preventDefault();
        }
        return;
      }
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
                "ac-scroll-thin z-[120] overflow-y-auto overscroll-contain rounded-xl border border-neutral-700/70",
                "bg-neutral-900 p-1.5 shadow-xl motion-reduce:animate-none",
                position.bottom === undefined ? "animate-menu-in" : "animate-menu-in-up",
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

/** One row inside a {@link ComposerPopover}; the chosen one carries a check unless it has a `trailing` of its own. */
export function ComposerMenuRow({
  icon,
  selected,
  hint,
  trailing,
  className,
  children,
  ...props
}: ComposerMenuRowProps): React.ReactElement {
  const end = trailing ?? (selected ? <Check size={14} className="text-accent" aria-hidden /> : null);
  return (
    <button
      type="button"
      role="menuitem"
      data-selected={selected ? "true" : undefined}
      aria-current={selected ? "true" : undefined}
      className={cn(
        "ac-press flex w-full gap-2.5 rounded-lg px-2 py-1.5 text-left transition-colors duration-150 coarse:min-h-11 coarse:py-2.5",
        hint ? "items-start" : "items-center",
        "focus:outline-none focus-visible:bg-neutral-800/70 focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent",
        "disabled:pointer-events-none disabled:opacity-45",
        selected
          ? "bg-neutral-800 text-neutral-50"
          : "text-neutral-200 can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-50",
        className
      )}
      {...props}
    >
      {icon ? (
        <span className="flex h-5 w-4 shrink-0 items-center justify-center text-neutral-400">
          {icon}
        </span>
      ) : null}
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate text-ui">{children}</span>
        {hint ? <span className="line-clamp-2 text-xs text-neutral-400 [overflow-wrap:anywhere]">{hint}</span> : null}
      </span>
      {end ? <span className="flex min-h-5 shrink-0 items-center">{end}</span> : null}
    </button>
  );
}

/** A section's name inside a {@link ComposerPopover}, with the chord that opens it. */
export function ComposerMenuLabel({ children, end }: { children: React.ReactNode; end?: React.ReactNode }): React.ReactElement {
  return (
    <div className="flex min-h-6 items-center justify-between gap-2 px-2 pb-0.5 text-xs font-medium text-neutral-400">
      <span className="min-w-0 truncate">{children}</span>
      {end ? <span className="flex shrink-0 items-center gap-1">{end}</span> : null}
    </div>
  );
}

/** The closing sentence of a menu: what choosing here does. */
export function ComposerMenuNote({ children, className, ...props }: React.HTMLAttributes<HTMLParagraphElement>): React.ReactElement {
  return (
    <p className={cn("px-2 pb-1 pt-1.5 text-xs text-neutral-400", className)} {...props}>
      {children}
    </p>
  );
}

export function ComposerMenuSeparator(): React.ReactElement {
  return <div role="separator" className="mx-2 my-1.5 h-px bg-neutral-800" />;
}
