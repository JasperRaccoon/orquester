/**
 * The small pieces the right rail's panels are built from, so Saved prompts,
 * History, Secrets, workflows and Agent Profiles read as one surface: the
 * search field, the scope switch, the section label, the chip, the switch,
 * the row chrome, the notice, the loading shape and the empty state.
 */

import React from "react";
import { AlertTriangle, Check, Search, X } from "lucide-react";

import { cn } from "../../lib/cn";
import { Glide } from "../ui/glide";
import { Input } from "../ui/input";
import { Skeleton } from "../ui/skeleton";

/** The one way to empty a search field: at its end, finger-sized under a finger. */
export const SearchClearButton: React.FC<{ onClick: () => void }> = ({ onClick }) => (
  <button
    type="button"
    aria-label="Clear search"
    title="Clear search"
    onClick={onClick}
    className="absolute right-1 top-1/2 inline-flex h-6 w-6 -translate-y-1/2 items-center justify-center rounded text-neutral-500 transition-colors can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:right-0.5 coarse:h-9 coarse:w-9"
  >
    <X size={13} aria-hidden />
  </button>
);

/** The search field at the top of a panel. Escape clears it first (and says so by preventing default). */
export const RailSearchInput: React.FC<{
  value: string;
  onChange: (value: string) => void;
  placeholder: string;
  /** Accessible name; defaults to the placeholder. */
  label?: string;
  autoFocus?: boolean;
  id?: string;
}> = ({ value, onChange, placeholder, label, autoFocus, id }) => (
  <div className="relative min-w-0 flex-1">
    <Search
      size={14}
      aria-hidden
      className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-neutral-500"
    />
    <Input
      id={id}
      type="search"
      value={value}
      autoFocus={autoFocus}
      aria-label={label ?? placeholder}
      placeholder={placeholder}
      spellCheck={false}
      onChange={(event) => onChange(event.target.value)}
      onKeyDown={(event) => {
        if (event.key === "Escape" && value.length > 0) {
          event.preventDefault();
          event.stopPropagation();
          onChange("");
        }
      }}
      className={cn(
        // 16px on touch screens: iOS zooms the page into any smaller field.
        "text-ellipsis border-neutral-800 pl-8 pr-8 coarse:pr-10 coarse:text-base",
        // The native clear button duplicates ours and ignores the theme.
        "[&::-webkit-search-cancel-button]:appearance-none"
      )}
    />
    {value.length > 0 ? (
      <SearchClearButton onClick={() => onChange("")} />
    ) : null}
  </div>
);

export interface RailSegmentOption<T extends string> {
  id: T;
  label: string;
  /** Shown as the button's tooltip. */
  title?: string;
  disabled?: boolean;
}

/** A full-width two-or-more-way switch ("All | Project", "Prompts | Checkpoints"); the chosen one glides. */
export function RailSegmented<T extends string>({
  options,
  value,
  onChange,
  label
}: {
  options: readonly RailSegmentOption<T>[];
  value: T;
  onChange: (value: T) => void;
  /** The group's accessible name. */
  label: string;
}): React.ReactElement {
  return (
    <div
      role="group"
      aria-label={label}
      className="relative flex items-center gap-0.5 rounded-lg bg-neutral-800/50 p-0.5"
    >
      <Glide active={value} className="bg-neutral-700/80 shadow-sm [[data-mode=light]_&]:bg-neutral-950" />
      {options.map((option) => {
        const active = option.id === value;
        return (
          <button
            key={option.id}
            type="button"
            aria-pressed={active}
            data-glide={active ? "" : undefined}
            disabled={option.disabled}
            title={option.title}
            onClick={() => onChange(option.id)}
            className={cn(
              // Equal shares, yet never narrower than the label: in a narrow
              // panel the longest one ("This project") takes what it needs
              // and the others share the rest, instead of it being cut.
              "relative h-7 min-w-fit flex-1 whitespace-nowrap rounded-md px-2 text-xs font-medium transition-colors duration-150 coarse:h-9 coarse:text-ui",
              "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
              // Hoverable while disabled, so its tooltip can say why ("Open a
              // project to list its prompts"); the browser ignores the click.
              "disabled:cursor-not-allowed disabled:opacity-40",
              active
                ? "text-neutral-50"
                : "text-neutral-400 can-hover:hover:text-neutral-200 disabled:hover:text-neutral-400"
            )}
          >
            {option.label}
          </button>
        );
      })}
    </div>
  );
}

/** "Pinned", "Today", "This project" — the heading over a group of rows, with how many it holds. */
export const RailSectionLabel: React.FC<{ children: React.ReactNode; count?: number; className?: string }> = ({
  children,
  count,
  className
}) => (
  <div className={cn("flex min-w-0 items-baseline gap-1.5 px-0.5 text-xs font-medium text-neutral-400", className)}>
    <span className="min-w-0 truncate">{children}</span>
    {count !== undefined ? <span className="shrink-0 font-normal tabular-nums text-neutral-500">{count}</span> : null}
  </div>
);

/** A small label on a card: a tag, the scope, a turn number, a file count. */
export const RailChip: React.FC<{
  children: React.ReactNode;
  title?: string;
  className?: string;
}> = ({ children, title, className }) => (
  <span
    title={title}
    className={cn(
      "inline-flex h-[1.125rem] max-w-full items-center gap-1 truncate rounded bg-neutral-800 px-1.5 text-micro font-medium text-neutral-300 [&>svg]:shrink-0",
      className
    )}
  >
    {children}
  </span>
);

/** What a panel shows with nothing to list: what goes here, and the way to fill it. */
export const RailEmptyState: React.FC<{
  title: string;
  hint?: React.ReactNode;
  action?: React.ReactNode;
  icon?: React.ReactNode;
}> = ({ title, hint, action, icon }) => (
  <div className="flex animate-fade-in flex-col items-center px-5 py-10 text-center motion-reduce:animate-none short:py-5">
    {icon ? <div className="mb-3 text-neutral-600">{icon}</div> : null}
    <div className="max-w-full text-pretty text-ui font-medium text-neutral-200 [overflow-wrap:anywhere]">{title}</div>
    {hint ? (
      <div className="mt-1 max-w-[17rem] text-pretty text-xs leading-5 text-neutral-400 [overflow-wrap:anywhere]">{hint}</div>
    ) : null}
    {action ? <div className="mt-4">{action}</div> : null}
  </div>
);

const LOADING_WIDTHS: ReadonlyArray<readonly [string, string]> = [
  ["w-3/5", "w-4/5"],
  ["w-2/5", "w-3/5"],
  ["w-1/2", "w-2/3"],
  ["w-2/3", "w-1/2"]
];

/** A panel's rows on their way: two lines each, the shape they arrive in. */
export const RailLoading: React.FC<{ label: string; rows?: number; className?: string }> = ({
  label,
  rows = 4,
  className
}) => (
  <div
    role="status"
    aria-label={label}
    className={cn("animate-pulse space-y-1.5 motion-reduce:animate-none", className)}
  >
    {Array.from({ length: rows }, (_, index) => {
      const [first, second] = LOADING_WIDTHS[index % LOADING_WIDTHS.length];
      return (
        <div key={index} className="space-y-2 px-2.5 py-2.5">
          <Skeleton className={first} />
          <Skeleton className={cn("h-2.5 opacity-60", second)} />
        </div>
      );
    })}
  </div>
);

/** A whole panel on its way (its code is still loading): the search field, then rows. */
export const RailPanelLoading: React.FC = () => (
  <div className="flex min-h-0 flex-1 flex-col px-3 pt-1">
    <Skeleton className="mb-3 h-8 rounded-md coarse:h-10" />
    <RailLoading label="Loading" />
  </div>
);

/**
 * One line over a list about what just happened to it: a change refused, a
 * refresh that failed (Retry), or what a change did. Dismiss clears it.
 */
export const RailNotice: React.FC<{
  children: React.ReactNode;
  tone?: "danger" | "neutral" | "ok";
  onRetry?: () => void;
  onDismiss?: () => void;
  /** Read it out (the default). A panel with live regions of its own passes `false`. */
  announce?: boolean;
}> = ({ children, tone = "danger", onRetry, onDismiss, announce = true }) => (
  <div
    role={announce ? (tone === "danger" ? "alert" : "status") : undefined}
    className={cn(
      "flex animate-fade-in items-start gap-2 rounded-lg px-2.5 py-2 text-xs leading-5 motion-reduce:animate-none",
      tone === "danger" ? "bg-danger-soft/40 text-danger-300" : "bg-neutral-800/50 text-neutral-300"
    )}
  >
    {tone === "danger" ? <AlertTriangle size={13} aria-hidden className="mt-[3px] shrink-0 text-danger" /> : null}
    {tone === "ok" ? <Check size={13} aria-hidden className="mt-[3px] shrink-0 text-ok" /> : null}
    <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">{children}</span>
    {onRetry ? (
      <button
        type="button"
        onClick={onRetry}
        className="-my-0.5 shrink-0 rounded px-1.5 py-0.5 font-medium text-neutral-100 transition-colors can-hover:hover:bg-neutral-50/10 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:-my-2 coarse:min-h-9 coarse:px-2.5"
      >
        Retry
      </button>
    ) : null}
    {onDismiss ? (
      <button
        type="button"
        title="Dismiss"
        onClick={onDismiss}
        className="-my-0.5 -mr-1 inline-flex h-6 w-6 shrink-0 items-center justify-center rounded text-neutral-400 transition-colors can-hover:hover:bg-neutral-50/10 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:-my-2.5 coarse:h-10 coarse:w-10"
      >
        <X size={13} aria-hidden />
        <span className="sr-only">Dismiss</span>
      </button>
    ) : null}
  </div>
);

/**
 * An on/off switch on a card (a workflow's Enabled, an agent-profile item's
 * on/off): a 20 px track in a fixed-size target — 40 px tall on a phone
 * (`sheet`) — so a row never shifts around it. `label` is its accessible name,
 * `title` its tooltip. Disabled, it keeps its size. The track is `ui/switch`'s.
 */
export const RailSwitch: React.FC<{
  checked: boolean;
  label: string;
  title?: string;
  sheet: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  /** A change is in flight: it refuses clicks, yet keeps its focus. */
  busy?: boolean;
  className?: string;
}> = ({ checked, label, title, sheet, onChange, disabled = false, busy = false, className }) => (
  <button
    type="button"
    role="switch"
    aria-checked={checked}
    aria-label={label}
    aria-busy={busy ? true : undefined}
    aria-disabled={busy ? true : undefined}
    title={title}
    disabled={disabled}
    onClick={() => {
      if (!busy) onChange(!checked);
    }}
    className={cn(
      "group inline-flex shrink-0 items-center justify-center rounded-md",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
      "disabled:cursor-not-allowed aria-disabled:cursor-progress",
      sheet ? "h-10 w-12" : "h-7 w-10 coarse:h-10 coarse:w-12",
      className
    )}
  >
    <span
      aria-hidden
      className={cn(
        "relative inline-flex h-5 w-9 items-center rounded-full transition-colors duration-150",
        "group-disabled:opacity-40 group-aria-disabled:opacity-60",
        checked
          ? "bg-accent-solid can-hover:group-enabled:group-hover:bg-accent-solid-hover"
          : "bg-neutral-700 can-hover:group-enabled:group-hover:bg-neutral-600"
      )}
    >
      <span
        className={cn(
          "inline-block h-3.5 w-3.5 rounded-full bg-white shadow-sm transition-transform duration-200 ease-out-expo motion-reduce:transition-none",
          checked ? "translate-x-[18px]" : "translate-x-[3px]"
        )}
      />
    </span>
  </button>
);

/**
 * The chrome of a list row that opens in place: at rest the row alone (space
 * separates it from the next), a wash under the pointer, and a raised card
 * while it is open. Its line is drawn inside the box, so a row's text sits
 * exactly under the label of its section.
 */
export function railCardClass(expanded: boolean): string {
  return cn(
    "rounded-lg transition-colors duration-150",
    expanded ? "bg-neutral-800/30 ring-1 ring-inset ring-neutral-800" : "can-hover:hover:bg-neutral-800/40"
  );
}

const UNFOLD: KeyframeAnimationOptions = { duration: 220, easing: "cubic-bezier(0.16, 1, 0.3, 1)" };

/**
 * What an opened row shows: it unfolds as it mounts, pushing the rows under
 * it instead of jumping them, and brings its card into view once open.
 * `animate={false}` for a row that was already open when the list appeared.
 */
export const RailUnfold: React.FC<{ children: React.ReactNode; animate?: boolean; className?: string }> = ({
  children,
  animate = true,
  className
}) => {
  const ref = React.useRef<HTMLDivElement>(null);
  const animated = React.useRef(animate);
  React.useLayoutEffect(() => {
    const node = ref.current;
    if (!animated.current || !node || typeof node.animate !== "function") return undefined;
    if (window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) return undefined;
    const height = node.offsetHeight;
    if (height === 0) return undefined;
    node.style.overflow = "hidden";
    const animation = node.animate(
      [
        { height: "0px", opacity: 0 },
        { height: `${height}px`, opacity: 1 }
      ],
      UNFOLD
    );
    animation.onfinish = () => {
      node.style.overflow = "";
      (node.parentElement ?? node).scrollIntoView({ block: "nearest", behavior: "smooth" });
    };
    return () => {
      animation.onfinish = null;
      animation.cancel();
      node.style.overflow = "";
    };
  }, []);
  return (
    <div ref={ref} className={className}>
      {children}
    </div>
  );
};
