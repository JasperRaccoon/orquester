// Small pieces the Knowledge view's views and panels share.

import React, { useEffect, useState } from "react";
import { AlertTriangle, Check, Copy, RefreshCw } from "lucide-react";
import type { KnowledgeColor, KnowledgeEntryMeta } from "@orquester/api";

import { ActivityPulse } from "../ui/activity-pulse";
import { Button } from "../ui/button";
import { EmptyState } from "../main/EmptyState";
import { cn } from "../../lib/cn";
import { copyText } from "../../lib/clipboard";
import { entrySource, knowledgeColorCss } from "./knowledge.logic";

export const CollectionDot: React.FC<{ color: KnowledgeColor | null; className?: string }> = ({ color, className }) => (
  <span
    aria-hidden
    className={cn("inline-block h-2 w-2 shrink-0 rounded-full", color ? null : "bg-neutral-600", className)}
    style={color ? { backgroundColor: knowledgeColorCss(color) } : undefined}
  />
);

/** A collection's name with its colour: plain text, or (with `onClick`) a filter that lights up while on. */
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
    "inline-flex max-w-[12rem] shrink-0 items-center gap-1.5 text-xs",
    onClick
      ? [
          "h-7 rounded-md px-2 font-medium transition-colors duration-150 active:bg-neutral-700/60 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
          active ? "bg-neutral-800 text-neutral-50" : "text-neutral-400 can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-100"
        ]
      : "text-neutral-400",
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

/** A toolbar's segmented control (layer, view, sort): narrower pills under a finger, so two of them share a phone's line. */
export const TOOLBAR_SEGMENTED = "coarse:[&>button]:px-2.5 coarse:[&>button]:text-xs";

/**
 * A row of chips that scrolls sideways where the view is narrow instead of wrapping: no
 * scrollbar, the right edge faded (the end padding lets the last chip clear the fade).
 */
export const PHONE_CHIP_ROW =
  "[@container(width<40rem)]:flex-nowrap [@container(width<40rem)]:overflow-x-auto [@container(width<40rem)]:overscroll-x-contain [@container(width<40rem)]:pr-6 [@container(width<40rem)]:[scrollbar-width:none] [@container(width<40rem)]:[mask-image:linear-gradient(to_right,black_calc(100%_-_1.5rem),transparent)]";

/** The same where the view is wider but the chips share a line with other controls (a tablet, a graph with an open item beside it). */
export const MIDDLE_CHIP_ROW =
  "[@container(40rem<=width<56rem)]:flex-nowrap [@container(40rem<=width<56rem)]:overflow-x-auto [@container(40rem<=width<56rem)]:overscroll-x-contain [@container(40rem<=width<56rem)]:pr-6 [@container(40rem<=width<56rem)]:[scrollbar-width:none] [@container(40rem<=width<56rem)]:[mask-image:linear-gradient(to_right,black_calc(100%_-_1.5rem),transparent)]";

/** A clickable chip in such a row, sized for a finger. */
export const PHONE_CHIP = "coarse:min-h-8 coarse:h-9 coarse:px-3";

/** A plain control inside text ("Show results", "Back to the overview"): a link by its look, finger-sized by its hit area. */
export const TEXT_ACTION =
  "rounded font-medium text-neutral-100 underline decoration-neutral-600 underline-offset-[3px] transition-colors can-hover:hover:decoration-neutral-300 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:-my-2 coarse:px-1 coarse:py-2";

export const ErrorLine: React.FC<{ children: React.ReactNode; className?: string }> = ({ children, className }) => (
  <p role="alert" className={cn("flex items-start gap-1.5 text-xs text-danger", className)}>
    {/* As tall as a line of its text, whatever size a caller gives it. */}
    <span aria-hidden className="flex h-[1lh] shrink-0 items-center">
      <AlertTriangle size={13} />
    </span>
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

/** What could not be read, in the middle of the place it would fill, with Retry. */
export const LoadFailed: React.FC<{ message: string; onRetry: () => void }> = ({ message, onRetry }) => (
  <Centered>
    <ErrorLine className="text-ui">{message}</ErrorLine>
    <Button size="sm" variant="secondary" onClick={onRetry}>
      <RefreshCw size={13} /> Retry
    </Button>
  </Centered>
);

/** Something being read or worked out, in the middle of the place it will fill. */
export const Waiting: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <Centered>
    <div role="status" className="flex flex-col items-center gap-3 text-ui">
      <ActivityPulse size={18} />
      <span>{children}</span>
    </div>
  </Centered>
);

const FIRST_PROMPT = "Add this to the knowledge: <paste a post, a link or a note>";

/** An empty graph: what goes here, and the words that put it there. */
export const FirstEntry: React.FC = () => {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 2000);
    return () => clearTimeout(timer);
  }, [copied]);
  return (
    <EmptyState
      mascot="idle"
      title="No entries yet"
      description="Paste a post into any chat and ask the agent to add it to the knowledge. It appears here, linked to what it relates to."
      action={
        <Button variant="secondary" onClick={() => void copyText(FIRST_PROMPT).then(setCopied)}>
          {copied ? <Check size={14} /> : <Copy size={14} />} {copied ? "Copied" : "Copy a prompt to start"}
        </Button>
      }
    />
  );
};

export const SectionLabel: React.FC<{ children: React.ReactNode; count?: number; className?: string }> = ({ children, count, className }) => (
  <h3 className={cn("mb-2 text-xs font-medium text-neutral-400", className)}>
    {children}
    {count !== undefined && <span className="ml-1.5 font-normal tabular-nums text-neutral-500">{count.toLocaleString("en-US")}</span>}
  </h3>
);

/** A row that opens something, in a list pulled out by `-mx-2` so its text lines up with the section's. */
export const QUIET_ROW =
  "block w-full rounded-md px-2 py-1.5 text-left transition-colors duration-150 active:bg-neutral-800/60 can-hover:hover:bg-neutral-900 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent coarse:py-2.5";

/** A concept as a small button that opens it. */
export const ConceptTag: React.FC<
  { name: string; type?: string; current?: boolean; onClick: () => void; className?: string } & Record<`data-${string}`, string | undefined>
> = ({ name, type, current = false, onClick, className, ...data }) => (
  <button
    type="button"
    title={type ? `${type}: ${name}` : name}
    aria-current={current || undefined}
    onClick={onClick}
    className={cn(
      "inline-flex h-6 max-w-full items-center rounded-md px-2 text-xs transition-colors duration-150 coarse:h-9 coarse:px-3",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
      current ? "bg-neutral-700 text-neutral-50" : "bg-neutral-800/70 text-neutral-300 active:bg-neutral-700 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-50",
      className
    )}
    {...data}
  >
    <span className="truncate">{name}</span>
  </button>
);

/** Who wrote an entry and where it is from: "Om Patel @om_patel5 · x.com · thread". The name leads; the rest gives way first. */
export const EntrySource: React.FC<{
  entry: Pick<KnowledgeEntryMeta, "author" | "handle"> & Partial<Pick<KnowledgeEntryMeta, "url" | "kind">>;
  /** After the rest (a date, where it has no place of its own). */
  children?: React.ReactNode;
  className?: string;
}> = ({ entry, children, className }) => {
  const source = entrySource(entry.url ?? null);
  const parts: React.ReactNode[] = [];
  if (entry.author || entry.handle) {
    parts.push(
      <span key="who" className="min-w-0 truncate">
        {entry.author && <span className="text-neutral-300">{entry.author}</span>}
        {entry.author && entry.handle ? " " : null}
        {entry.handle && <span>@{entry.handle}</span>}
      </span>
    );
  }
  if (source) parts.push(<span key="source" className="shrink-0">{source}</span>);
  if (entry.kind) parts.push(<span key="kind" className="shrink-0">{entry.kind}</span>);
  if (children) parts.push(<span key="more" className="shrink-0 tabular-nums">{children}</span>);
  if (parts.length === 0) return null;
  return (
    <span className={cn("flex min-w-0 items-baseline gap-1.5 text-xs text-neutral-500", className)}>
      {parts.map((part, i) => (
        <React.Fragment key={i}>
          {i > 0 && <span aria-hidden>·</span>}
          {part}
        </React.Fragment>
      ))}
    </span>
  );
};
