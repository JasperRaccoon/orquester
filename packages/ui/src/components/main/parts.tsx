import React from "react";
import { cn } from "../../lib/cn";

/** The column Home and the project overview share: everything in it starts on its left edge. */
export const VIEW_COLUMN =
  "mx-auto flex w-full max-w-3xl flex-col gap-7 px-4 pb-10 pt-6 sm:px-8 sm:pt-12 short:!gap-5 short:!pt-4";

/**
 * A labelled group; `className` lays its content out. `rows` is for a list of
 * `MainRow`s: their icons stand on the column's edge, their hover reaches past it.
 */
export const Section: React.FC<{
  title: string;
  action?: React.ReactNode;
  className?: string;
  rows?: boolean;
  children: React.ReactNode;
}> = ({ title, action, className, rows = false, children }) => (
  <section aria-label={title} className="min-w-0">
    <div className="mb-1 flex min-h-7 items-center justify-between gap-2">
      <h2 className="min-w-0 truncate text-xs font-medium text-neutral-400">{title}</h2>
      {action}
    </div>
    <div className={cn(rows && "-mx-2.5", className)}>{children}</div>
  </section>
);

export interface MainRowProps {
  onClick: () => void;
  icon: React.ReactNode;
  label: React.ReactNode;
  /** The line under the label. */
  detail?: React.ReactNode;
  /** The right edge: a time, a state mark. */
  aside?: React.ReactNode;
  title?: string;
  disabled?: boolean;
}

/** One thing to open: an icon, its name, a quiet second line and what is true of it now. */
export const MainRow: React.FC<MainRowProps> = ({ onClick, icon, label, detail, aside, title, disabled }) => (
  <button
    type="button"
    onClick={onClick}
    title={title}
    disabled={disabled}
    className={cn(
      "group flex w-full min-w-0 items-center gap-3 rounded-lg px-2.5 py-2 text-left transition-colors duration-150",
      "can-hover:hover:bg-neutral-900 active:bg-neutral-800",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
      "disabled:pointer-events-none disabled:opacity-50 coarse:min-h-12"
    )}
  >
    <span className="flex h-5 w-5 shrink-0 items-center justify-center text-neutral-400 transition-colors can-hover:group-hover:text-neutral-200">
      {icon}
    </span>
    <span className="min-w-0 flex-1">
      <span className="block truncate text-ui font-medium text-neutral-100">{label}</span>
      {detail ? <span className="block truncate text-xs text-neutral-400">{detail}</span> : null}
    </span>
    {aside ? (
      <span className="flex shrink-0 items-center gap-2 text-xs tabular-nums text-neutral-500">{aside}</span>
    ) : null}
  </button>
);

/** The rest of a cut list; nothing when it is whole. */
export const ShowMore: React.FC<{ count: number; onClick: () => void }> = ({ count, onClick }) =>
  count > 0 ? (
    <button
      type="button"
      onClick={onClick}
      className={cn(
        "rounded-md px-2.5 py-1.5 text-left text-xs text-neutral-400 transition-colors duration-150 can-hover:hover:text-neutral-100",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent coarse:min-h-10"
      )}
    >
      Show {count} more
    </button>
  ) : null;
