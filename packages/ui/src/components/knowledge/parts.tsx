// Small pieces the Knowledge view's views and panels share.

import React from "react";
import { AlertTriangle } from "lucide-react";
import type { KnowledgeColor } from "@orquester/api";

import { cn } from "../../lib/cn";
import { knowledgeColorCss } from "./knowledge.logic";

export const CollectionDot: React.FC<{ color: KnowledgeColor | null; className?: string }> = ({ color, className }) => (
  <span
    aria-hidden
    className={cn("inline-block h-2 w-2 shrink-0 rounded-full", color ? null : "bg-neutral-600", className)}
    style={color ? { backgroundColor: knowledgeColorCss(color) } : undefined}
  />
);

/** A collection label: its colour dot and name. */
export const CollectionChip: React.FC<{
  name: string;
  color: KnowledgeColor | null;
  active?: boolean;
  onClick?: () => void;
  title?: string;
  /** Without the colour dot ("All"). */
  dot?: boolean;
  className?: string;
}> = ({ name, color, active, onClick, title, dot = true, className }) => {
  const classes = cn(
    "inline-flex max-w-[12rem] shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-[11px]",
    active ? "border-neutral-500 bg-neutral-800 text-neutral-100" : "border-neutral-800 text-neutral-400",
    onClick
      ? "transition-colors duration-150 hover:border-neutral-600 hover:text-neutral-200 active:bg-neutral-800/70 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
      : null,
    className
  );
  const inner = (
    <>
      {dot && <CollectionDot color={color} />}
      <span className="truncate">{name}</span>
    </>
  );
  return onClick ? (
    // The full name as the tooltip when no description is given: a long name truncates.
    <button type="button" aria-pressed={active} title={title ?? name} className={classes} onClick={onClick}>
      {inner}
    </button>
  ) : (
    <span title={title ?? name} className={classes}>
      {inner}
    </span>
  );
};

/**
 * The Knowledge view lays out by its OWN width, not the viewport's: beside the app's sidebar a
 * tablet, or a phone held sideways, leaves it a phone's width. Its root is a size container
 * (`KNOWLEDGE_CONTAINER`), and these variants follow it — written out in full at each use, as
 * Tailwind only sees literal class names:
 *
 * - `[@container(width<40rem)]:` — narrow (a phone's layout: chips scroll sideways, the List
 *   view's collections become a chip row, toggles show icons only);
 * - `[@container(width<40rem)]:short:` — narrow on a short screen (a landscape phone): the
 *   toolbars fold into fewer lines so the canvas keeps its height;
 * - `[@container(width<50rem)]:` — too narrow for the side panel beside the content: it covers it.
 *
 * Two of them on one property win by stylesheet order, not by width: keep such ranges exclusive
 * (`[@container(40rem<=width<50rem)]:`), or stack the narrower case (`…:short:` comes after).
 */
export const KNOWLEDGE_CONTAINER = "[container-type:inline-size]";

/** A toolbar's segmented control (layer, view, sort): one line that never wraps its options or shrinks below them. */
export const TOOLBAR_SEGMENTED = "shrink-0 flex-nowrap";

/**
 * A row of chips that scrolls sideways where the view is narrow instead of wrapping: no
 * scrollbar, the right edge faded (the end padding lets the last chip clear the fade).
 */
export const PHONE_CHIP_ROW =
  "[@container(width<40rem)]:flex-nowrap [@container(width<40rem)]:overflow-x-auto [@container(width<40rem)]:overscroll-x-contain [@container(width<40rem)]:pr-6 [@container(width<40rem)]:[scrollbar-width:none] [@container(width<40rem)]:[mask-image:linear-gradient(to_right,black_calc(100%_-_1.5rem),transparent)]";

/** A clickable chip in such a row: ~32 px tall for a finger. */
export const PHONE_CHIP = "coarse:min-h-8 coarse:px-3";

export const ErrorLine: React.FC<{ children: React.ReactNode; className?: string }> = ({ children, className }) => (
  <p role="alert" className={cn("flex items-start gap-1.5 text-xs text-danger", className)}>
    <AlertTriangle size={13} className="mt-px shrink-0" />
    <span className="min-w-0 [overflow-wrap:anywhere]">{children}</span>
  </p>
);

/** Centred in what room there is; scrolls rather than clipping where that room is short (a landscape phone). */
export const Centered: React.FC<{ children: React.ReactNode; className?: string }> = ({ children, className }) => (
  <div className="flex h-full w-full overflow-y-auto overscroll-contain">
    <div className={cn("m-auto flex w-full flex-col items-center justify-center gap-3 px-6 py-6 text-center text-sm text-neutral-400 short:gap-2 short:py-3", className)}>
      {children}
    </div>
  </div>
);

/** The small uppercase line above a title ("Thread · Pending"). */
export const Eyebrow: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <p className="text-[10.5px] font-medium uppercase tracking-wide text-neutral-500">{children}</p>
);

export const SectionLabel: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <h3 className="mb-1.5 text-[11px] font-medium uppercase tracking-wide text-neutral-500">{children}</h3>
);
