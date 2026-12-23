import React from "react";
import { MoreHorizontal } from "lucide-react";
import { cn } from "../../lib/cn";

/**
 * The sidebar's rows share one grid: a 16px icon column, then the text. A
 * heading, an agent, a workspace and the server footer all start their text on
 * the same line.
 */
export const ROW = cn(
  "group relative flex min-w-0 items-center rounded-md transition-colors duration-150",
  "has-[>button:focus-visible]:ring-2 has-[>button:focus-visible]:ring-accent"
);
/** The part of a row that acts: it fills the row and draws no box of its own. */
export const ROW_BUTTON = "flex min-w-0 flex-1 items-center gap-2.5 rounded-md px-2 text-left text-ui focus:outline-none";
export const ROW_IDLE = "text-neutral-300 can-hover:hover:bg-neutral-800/50 can-hover:hover:text-neutral-100 active:bg-neutral-800/70";
export const ROW_SELECTED = "bg-neutral-800 text-neutral-50";
export const ROW_ICON = "flex h-5 w-4 shrink-0 items-center justify-center";

/** A quiet number beside a name. It steps aside when a mouse brings the row's actions out. */
export const Count: React.FC<{ children: React.ReactNode; title?: string; className?: string }> = ({ children, title, className }) => (
  <span title={title} className={cn("shrink-0 text-xs font-normal tabular-nums text-neutral-500", className)}>
    {children}
  </span>
);

/** Room at the end of a row's name for its one action, while a mouse has it out. */
export const ROW_ROOM = "can-hover:group-hover:pr-8";
/** The same on a row that ends in a `Count`: the faded number already leaves most of it. */
export const ROW_ROOM_COUNTED = "can-hover:group-hover:pr-3";

/** What a row's actions cover on hover (`RowActions`): fades out as they fade in. */
export const ROW_TRAILING = cn(
  "transition-opacity duration-150 can-hover:group-hover:opacity-0",
  "can-hover:group-has-[[data-row-actions]_:focus-visible]:opacity-0"
);

/** A sidebar section's title row: the title, its count, and actions on the right. */
export const SectionHeader: React.FC<{
  title: string;
  count?: React.ReactNode;
  children?: React.ReactNode;
}> = ({ title, count, children }) => (
  <div className="flex h-7 items-center gap-2 pl-2 pr-1 coarse:h-9 coarse:pr-0">
    <h3 className="min-w-0 truncate text-xs font-medium text-neutral-400">{title}</h3>
    {count}
    <div className="flex-1" />
    {children}
  </div>
);

/**
 * Where a row's own buttons sit. With a mouse they lie over the row's end and
 * show only while it is pointed at or one of them has the keyboard's focus, so
 * a resting list is just names; a touch screen always shows them, faint, after
 * the name.
 */
export const RowActions: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <span
    data-row-actions=""
    className={cn(
      "flex shrink-0 items-center transition-opacity duration-150",
      "can-hover:absolute can-hover:inset-y-0 can-hover:right-1 can-hover:opacity-0",
      "can-hover:group-hover:opacity-100 can-hover:has-[:focus-visible]:opacity-100"
    )}
  >
    {children}
  </span>
);

export const RowAction: React.FC<{ label: string; onClick: (event: React.MouseEvent<HTMLButtonElement>) => void; children: React.ReactNode }> = ({
  label,
  onClick,
  children
}) => (
  <button
    type="button"
    aria-label={label}
    title={label}
    onClick={(event) => {
      event.stopPropagation();
      onClick(event);
    }}
    className={cn(
      "flex h-6 w-6 shrink-0 items-center justify-center rounded text-neutral-400 no-hover:text-neutral-500 coarse:h-10 coarse:w-9",
      "transition-colors duration-150 can-hover:hover:bg-neutral-700 can-hover:hover:text-neutral-100 active:bg-neutral-700",
      "focus:outline-none focus-visible:bg-neutral-700 focus-visible:text-neutral-100"
    )}
  >
    {children}
  </button>
);

/**
 * A row's "…" button: the same menu as its right-click, anchored under the
 * button — touch has no right-click.
 */
export const RowActionsButton: React.FC<{
  label: string;
  onOpen: (at: { x: number; y: number }) => void;
}> = ({ label, onOpen }) => (
  <RowAction
    label={label}
    onClick={(event) => {
      const r = event.currentTarget.getBoundingClientRect();
      onOpen({ x: r.right, y: r.bottom + 4 });
    }}
  >
    <MoreHorizontal size={15} aria-hidden />
  </RowAction>
);
