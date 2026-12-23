import React, { useCallback, useContext, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Info,
  Laptop,
  Loader2,
  Server,
  XCircle
} from "lucide-react";
import { cn } from "../../lib/cn";
import { Badge as UiBadge, type BadgeTone } from "../ui/badge";
import { Glide } from "../ui/glide";
import { Skeleton } from "../ui/skeleton";
import { Switch } from "../ui/switch";

/**
 * The building blocks every Settings page is made of, so they read as one
 * surface: a page with one title, sections set apart by space, and rows on the
 * page itself — name, one line of help, control on the right — with a hairline
 * between them and no box around them.
 *
 * Rows bleed 16px past the section's title on both sides (`SettingsCard`), so
 * their text lines up with it and a highlight has room around it. Content that
 * is not a row keeps that inset with `px-4`.
 */

/**
 * False where the surrounding chrome already names the page (the mobile
 * header), so {@link SettingsPage} does not print the title twice.
 */
export const SettingsPageTitleContext = React.createContext(true);

/** A view a page opened in its own place (a plugin, a long form): what it is called and the way back. */
export interface SettingsSubview {
  title: string;
  onBack: () => void;
}

/** Where a page with `onBack` announces itself, so the modal's Back, Escape and phone header act on it. */
export const SettingsSubviewContext = React.createContext<(view: SettingsSubview | null) => void>(() => undefined);

/** Page wrapper: title, optional one-line description and actions. */
export const SettingsPage: React.FC<{
  title: string;
  description?: React.ReactNode;
  actions?: React.ReactNode;
  /** Wider reading width for dashboard-like pages (usage, host status). */
  wide?: boolean;
  /**
   * The page fills the content area's height instead of scrolling with it:
   * its last child stretches and scrolls itself (a list with pinned controls,
   * like Agent config). Pair with the section's `fill` in `SettingsModal`.
   */
  fill?: boolean;
  /** This view stands in for its page (one plugin, a form): how to go back, and what to. */
  onBack?: () => void;
  backLabel?: string;
  children: React.ReactNode;
}> = ({ title, description, actions, wide, fill, onBack, backLabel, children }) => {
  const showTitle = useContext(SettingsPageTitleContext);
  const announce = useContext(SettingsSubviewContext);
  const backRef = useRef(onBack);
  backRef.current = onBack;
  const nested = onBack !== undefined;
  useLayoutEffect(() => {
    if (!nested) return undefined;
    announce({ title, onBack: () => backRef.current?.() });
    return () => announce(null);
  }, [nested, title, announce]);
  return (
    <div
      className={cn(
        "mx-auto w-full",
        fill ? cn("flex h-full flex-col", showTitle ? "gap-5" : "gap-4") : cn("pb-8", showTitle ? "space-y-10" : "space-y-8"),
        wide ? "max-w-5xl" : "max-w-3xl",
        nested && "animate-rise motion-reduce:animate-none"
      )}
    >
      {(showTitle || description || actions) && (
        <header
          className={cn(
            "flex shrink-0 flex-wrap items-start justify-between gap-3",
            // Clear the desktop modal's floating close button.
            showTitle && "pr-10"
          )}
        >
          {/* The title keeps at least 16rem beside the actions; where the page
              is narrower than that plus the actions (a landscape phone, a
              tablet's settings column) the actions wrap under it instead. */}
          <div className="min-w-[min(100%,16rem)] flex-1">
            {showTitle && onBack && (
              <button
                type="button"
                onClick={onBack}
                className="-ml-1.5 mb-2 inline-flex h-7 items-center gap-1 rounded-md pl-1 pr-2 text-xs font-medium text-neutral-400 transition-colors duration-150 can-hover:hover:bg-neutral-800/70 can-hover:hover:text-neutral-100 active:bg-neutral-800 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-10"
              >
                <ChevronLeft size={14} aria-hidden />
                {backLabel ?? "Back"}
              </button>
            )}
            {showTitle && <h2 className="text-title font-semibold text-neutral-50 [overflow-wrap:anywhere]">{title}</h2>}
            {description && (
              <p className={cn("max-w-[65ch] text-pretty text-ui text-neutral-400", showTitle && "mt-1")}>{description}</p>
            )}
          </div>
          {actions && <div className="flex max-w-full shrink-0 flex-wrap items-center gap-2">{actions}</div>}
        </header>
      )}
      {children}
    </div>
  );
};

/** Whose setting it is: this browser or app alone, or everyone who connects to the server. */
export type SettingsScope = "device" | "server";

const SCOPE: Record<SettingsScope, { label: string; title: string; icon: React.ReactNode }> = {
  device: { label: "This device", title: "Saved on this device only", icon: <Laptop size={12} aria-hidden /> },
  server: {
    label: "Whole server",
    title: "Shared by every device connected to this server",
    icon: <Server size={12} aria-hidden />
  }
};

/**
 * A titled group of rows. `bare` skips the rows' container (for content that
 * brings its own layout — grids, tables, cards).
 */
export const SettingsSection: React.FC<{
  title?: string;
  description?: React.ReactNode;
  actions?: React.ReactNode;
  /** Says once, beside the title, where these settings are kept. */
  scope?: SettingsScope;
  bare?: boolean;
  className?: string;
  children: React.ReactNode;
}> = ({ title, description, actions, scope, bare, className, children }) => (
  <section className={cn("space-y-3", className)}>
    {(title || actions) && (
      <div className="flex flex-wrap items-end justify-between gap-x-4 gap-y-2">
        <div className="min-w-0 flex-1 basis-52">
          {title && (
            <h3 data-setting="" className="text-sm font-medium text-neutral-50 [overflow-wrap:anywhere]">
              {title}
            </h3>
          )}
          {description && (
            <p className="mt-0.5 max-w-[65ch] text-pretty text-xs leading-relaxed text-neutral-400 [overflow-wrap:anywhere]">
              {description}
            </p>
          )}
        </div>
        {scope && (
          <span title={SCOPE[scope].title} className="inline-flex shrink-0 items-center gap-1.5 text-micro text-neutral-500">
            {SCOPE[scope].icon}
            {SCOPE[scope].label}
          </span>
        )}
        {actions && <div className="flex max-w-full shrink-0 flex-wrap items-center gap-2">{actions}</div>}
      </div>
    )}
    {bare ? children : <SettingsCard>{children}</SettingsCard>}
  </section>
);

/** A hairline above each row, level with its text. */
const HAIRLINES =
  "[&>*]:relative [&>*]:before:pointer-events-none [&>*]:before:absolute [&>*]:before:inset-x-4 [&>*]:before:top-0 [&>*]:before:h-px [&>*]:before:bg-neutral-800/80 [&>*]:before:content-['']";

/** What rows sit in: no box, a hairline above each. A list inside lines its items up with the rows. */
export const SettingsCard: React.FC<{ className?: string; children: React.ReactNode }> = ({ className, children }) => (
  <div className={cn("-mx-4", HAIRLINES, "[&>ul>li]:px-0 [&>ul]:mx-4 [&>ul]:before:inset-x-0", className)}>{children}</div>
);

// ---------------------------------------------------------------------------
// Saving, said at the control
// ---------------------------------------------------------------------------

export interface SaveState {
  phase: "idle" | "saving" | "saved" | "failed";
  error?: string;
}

const SAVED_FOR_MS = 1600;

/** What the server said, or an error's own words; a request that got no answer has neither. */
const saveError = (error: unknown): string | null => {
  if (!(error instanceof Error)) return null;
  const said = "serverMessage" in error ? error.serverMessage : error.message;
  return typeof said === "string" && said ? said : null;
};

/**
 * Runs a control's change and follows it: `state` goes to the row (`save`),
 * which shows it beside the control. An action that returns nothing (a setting
 * kept on this device) needs no word: the control already moved.
 */
export function useSave(fallback = "Couldn't save. Try again."): {
  state: SaveState;
  run: (action: () => unknown) => void;
} {
  const [state, setState] = useState<SaveState>({ phase: "idle" });
  const latest = useRef(0);
  useEffect(
    () => () => {
      latest.current = -1;
    },
    []
  );
  const run = useCallback(
    (action: () => unknown) => {
      const mine = (latest.current = Math.max(0, latest.current) + 1);
      const settle = (next: SaveState) => {
        if (latest.current === mine) setState(next);
      };
      const result = action();
      if (!(result instanceof Promise)) {
        settle({ phase: "idle" });
        return;
      }
      settle({ phase: "saving" });
      result.then(
        () => {
          settle({ phase: "saved" });
          setTimeout(() => settle({ phase: "idle" }), SAVED_FOR_MS);
        },
        (error: unknown) => {
          settle({ phase: "failed", error: saveError(error) ?? fallback });
        }
      );
    },
    [fallback]
  );
  return { state, run };
}

/** The 16px beside a control that says its change is on its way, or landed. */
export const SaveMark: React.FC<{ state: SaveState }> = ({ state }) => (
  <span role="status" className="flex h-4 w-4 shrink-0 items-center justify-center">
    {state.phase === "saving" && (
      // Held back a moment: a save that lands at once never flashes a spinner.
      <span className="animate-fade-in [animation-delay:200ms] motion-reduce:animate-none">
        <Loader2 size={13} aria-label="Saving" className="animate-spin text-neutral-500" />
      </span>
    )}
    {state.phase === "saved" && (
      <Check size={14} aria-label="Saved" className="animate-fade-in text-ok motion-reduce:animate-none" />
    )}
  </span>
);

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

/** Opens and closes by growing; what is inside stays mounted, and out of reach while closed. */
export const Unfold: React.FC<{ open: boolean; id?: string; className?: string; children: React.ReactNode }> = ({
  open,
  id,
  className,
  children
}) => (
  <div
    id={id}
    className={cn(
      "grid transition-[grid-template-rows,visibility] duration-200 ease-out-expo motion-reduce:transition-none",
      open ? "grid-rows-[1fr]" : "invisible grid-rows-[0fr]"
    )}
  >
    <div className={cn("min-h-0 overflow-hidden", className)}>{children}</div>
  </div>
);

/**
 * One setting: name and one line of help on the left, its control on the
 * right. `stacked` puts the control under the text for wide controls (inputs,
 * pickers). On narrow screens a non-stacked row still wraps its control below
 * the text — but a small control (a switch) keeps its place on the right down
 * to 320px, and a control group wider than the row wraps its own items rather
 * than running off it.
 */
export const SettingRow: React.FC<{
  label: React.ReactNode;
  description?: React.ReactNode;
  /** The fine print: what to know before choosing, one step away behind "More". */
  details?: React.ReactNode;
  icon?: React.ReactNode;
  stacked?: boolean;
  /** Id of the control, so clicking the label focuses it. */
  htmlFor?: string;
  /** The change under way (`useSave`), shown at the control; a failure reads under the help. */
  save?: SaveState;
  /** A click on the name does what its control does (a switch, which has no id to label). */
  onLabelClick?: () => void;
  className?: string;
  children?: React.ReactNode;
}> = ({ label, description, details, icon, stacked, htmlFor, save, onLabelClick, className, children }) => {
  const [more, setMore] = useState(false);
  const detailsId = useId();
  const name = "text-ui font-medium text-neutral-100 [overflow-wrap:anywhere] max-sm:text-sm";
  return (
    <div
      data-setting-row=""
      className={cn(
        "scroll-my-16 rounded-lg px-4 py-3 transition-colors duration-500 data-[found]:bg-accent-solid/15 data-[found]:duration-150 max-sm:py-3.5",
        stacked ? "space-y-2.5" : "flex flex-wrap items-center justify-between gap-x-4 gap-y-2.5 sm:gap-x-6",
        className
      )}
    >
      <div className={cn("flex min-w-0 gap-3", !stacked && "flex-1 basis-40 sm:basis-60")}>
        {icon && (
          <span aria-hidden className="flex h-5 w-5 shrink-0 items-center justify-center text-neutral-400">
            {icon}
          </span>
        )}
        <div className="min-w-0">
          {htmlFor ? (
            <label htmlFor={htmlFor} data-setting="" className={cn("block", name)}>
              {label}
            </label>
          ) : (
            <div data-setting="" onClick={onLabelClick} className={cn(name, onLabelClick && "cursor-pointer")}>
              {label}
            </div>
          )}
          {(description || details) && (
            <div className="mt-0.5 max-w-[65ch] text-pretty text-xs leading-relaxed text-neutral-400 [overflow-wrap:anywhere]">
              {description}
              {details && (
                <>
                  {" "}
                  <button
                    type="button"
                    aria-expanded={more}
                    aria-controls={detailsId}
                    onClick={() => setMore((open) => !open)}
                    className="relative rounded font-medium text-neutral-300 underline decoration-neutral-600 underline-offset-2 transition-colors duration-150 can-hover:hover:text-neutral-50 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:after:absolute coarse:after:-inset-x-3 coarse:after:-inset-y-2.5 coarse:after:content-['']"
                  >
                    {more ? "Less" : "More"}
                  </button>
                </>
              )}
            </div>
          )}
          {details && (
            <Unfold open={more} id={detailsId}>
              <div className="max-w-[65ch] space-y-1.5 pt-1.5 text-pretty text-xs leading-relaxed text-neutral-400">{details}</div>
            </Unfold>
          )}
          {save?.phase === "failed" && (
            <p role="alert" className="mt-1 flex items-start gap-1.5 text-xs text-danger">
              <XCircle size={13} aria-hidden className="mt-0.5 shrink-0" />
              <span className="min-w-0 [overflow-wrap:anywhere]">{save.error}</span>
            </p>
          )}
        </div>
      </div>
      {children !== undefined && children !== null && (
        <div className={cn(stacked ? "min-w-0" : "flex max-w-full shrink-0 flex-wrap items-center gap-2")}>
          {save && !stacked && <SaveMark state={save} />}
          {children}
        </div>
      )}
    </div>
  );
};

/**
 * A setting that is on or off. `onChange` may return the save's promise: the
 * row then shows it landing, or why it did not.
 */
export const ToggleRow: React.FC<{
  label: React.ReactNode;
  /** The switch's name, where the label is not plain text or needs its context. */
  name?: string;
  description?: React.ReactNode;
  details?: React.ReactNode;
  icon?: React.ReactNode;
  checked: boolean;
  disabled?: boolean;
  onChange: (checked: boolean) => unknown;
  className?: string;
  /** More beside the switch (a "Use default" button). */
  children?: React.ReactNode;
}> = ({ label, name, checked, disabled, onChange, children, ...row }) => {
  const save = useSave();
  const change = (next: boolean) => save.run(() => onChange(next));
  return (
    <SettingRow {...row} label={label} save={save.state} onLabelClick={disabled ? undefined : () => change(!checked)}>
      {children}
      <Switch label={name ?? (typeof label === "string" ? label : undefined)} checked={checked} disabled={disabled} onChange={change} />
    </SettingRow>
  );
};

/** Rows most people never need, one step away. Search opens it to show what it found inside. */
export const SettingsFold: React.FC<{
  label: React.ReactNode;
  description?: React.ReactNode;
  defaultOpen?: boolean;
  children: React.ReactNode;
}> = ({ label, description, defaultOpen = false, children }) => {
  const [open, setOpen] = useState(defaultOpen);
  const id = useId();
  return (
    <div data-fold={open ? "open" : "closed"}>
      <button
        type="button"
        aria-expanded={open}
        aria-controls={id}
        onClick={() => setOpen((value) => !value)}
        className={cn(
          "flex w-full items-center gap-3 rounded-lg px-4 py-3 text-left transition-colors duration-150 max-sm:py-3.5",
          "can-hover:hover:bg-neutral-800/40 active:bg-neutral-800/60",
          "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent"
        )}
      >
        <span className="min-w-0 flex-1">
          <span data-setting="" className="block text-ui font-medium text-neutral-100 max-sm:text-sm">
            {label}
          </span>
          {description && <span className="mt-0.5 block text-pretty text-xs leading-relaxed text-neutral-400">{description}</span>}
        </span>
        <ChevronDown
          size={16}
          aria-hidden
          className={cn(
            "shrink-0 text-neutral-500 transition-transform duration-200 ease-out-expo motion-reduce:transition-none",
            open && "rotate-180"
          )}
        />
      </button>
      <Unfold open={open} id={id} className={HAIRLINES}>
        {children}
      </Unfold>
    </div>
  );
};

/** A row that opens a view of its own. */
export const LinkRow: React.FC<{
  label: React.ReactNode;
  description?: React.ReactNode;
  icon?: React.ReactNode;
  ariaLabel?: string;
  onOpen: () => void;
  children?: React.ReactNode;
}> = ({ label, description, icon, ariaLabel, onOpen, children }) => (
  <button
    type="button"
    aria-label={ariaLabel}
    onClick={onOpen}
    className={cn(
      "flex w-full items-center gap-3 rounded-lg px-4 py-3 text-left transition-colors duration-150 max-sm:py-3.5",
      "can-hover:hover:bg-neutral-800/40 active:bg-neutral-800/60",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent"
    )}
  >
    {icon && (
      <span aria-hidden className="flex h-5 w-5 shrink-0 items-center justify-center text-neutral-400">
        {icon}
      </span>
    )}
    <span className="min-w-0 flex-1">
      <span data-setting="" className="block text-ui font-medium text-neutral-100 [overflow-wrap:anywhere] max-sm:text-sm">
        {label}
      </span>
      {description && (
        <span className="mt-0.5 block text-pretty text-xs leading-relaxed text-neutral-400 [overflow-wrap:anywhere]">{description}</span>
      )}
    </span>
    {children}
    <ChevronRight size={16} aria-hidden className="shrink-0 text-neutral-500" />
  </button>
);

/**
 * Read-only key/value row (runtime, versions, paths). A long value truncates
 * on wide screens (full text in its tooltip) and wraps on phones, where there
 * is no hover to reveal it.
 */
export const InfoRow: React.FC<{ label: React.ReactNode; value: React.ReactNode; mono?: boolean }> = ({
  label,
  value,
  mono
}) => (
  <div data-setting-row="" className="flex items-baseline justify-between gap-4 rounded-lg px-4 py-2.5 transition-colors duration-500 data-[found]:bg-accent-solid/15">
    <span data-setting="" className="shrink-0 text-ui text-neutral-400 max-sm:text-sm">
      {label}
    </span>
    <span
      title={typeof value === "string" ? value : undefined}
      className={cn(
        "min-w-0 select-text text-right text-ui text-neutral-100 [overflow-wrap:anywhere] max-sm:text-sm sm:truncate",
        mono && "font-mono text-xs max-sm:text-xs"
      )}
    >
      {value}
    </span>
  </div>
);

/** Rows on their way: the shape of a setting, not a spinner. */
export const RowsSkeleton: React.FC<{ rows?: number; icon?: boolean; label?: string }> = ({
  rows = 3,
  icon = false,
  label = "Loading"
}) => (
  <div role="status" aria-label={label} className="animate-pulse motion-reduce:animate-none">
    {Array.from({ length: rows }, (_, index) => (
      <div key={index} className="flex items-center gap-3 px-4 py-3.5">
        {icon && <Skeleton className="h-5 w-5 shrink-0" />}
        <span className="min-w-0 flex-1 space-y-2">
          <Skeleton className={["w-1/3", "w-1/4", "w-2/5"][index % 3]} />
          <Skeleton className={cn("h-2.5", ["w-3/5", "w-1/2", "w-2/3"][index % 3])} />
        </span>
        <Skeleton className="h-5 w-9 shrink-0 rounded-full" />
      </div>
    ))}
  </div>
);

// ---------------------------------------------------------------------------
// Controls
// ---------------------------------------------------------------------------

/** True in a group whose arrow keys only move: each choice is then a tab stop of its own. */
const ManualChoice = React.createContext(false);

/**
 * One choice among several, as the arrow keys expect: they move through it,
 * and choose as they go unless `manual` (a choice that starts a download).
 * Children are `role="radio"` buttons.
 */
export const RadioGroup: React.FC<{
  label: string;
  manual?: boolean;
  className?: string;
  children: React.ReactNode;
}> = ({ label, manual, className, children }) => (
  <div
    role="radiogroup"
    aria-label={label}
    className={className}
    onKeyDown={(event) => {
      const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
      if (!step) return;
      const radios = [...event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="radio"]:not(:disabled)')];
      const at = radios.indexOf(event.target as HTMLButtonElement);
      if (at < 0) return;
      event.preventDefault();
      const next = radios[(at + step + radios.length) % radios.length]!;
      next.focus();
      if (!manual) next.click();
    }}
  >
    <ManualChoice.Provider value={manual === true}>{children}</ManualChoice.Provider>
  </div>
);

/** A choice with something to show or explain: a card the accent marks when chosen. */
export const ChoiceCard: React.FC<{
  selected: boolean;
  onSelect: () => void;
  disabled?: boolean;
  title?: string;
  className?: string;
  children: React.ReactNode;
}> = ({ selected, onSelect, disabled, title, className, children }) => {
  const manual = useContext(ManualChoice);
  return (
    <button
      type="button"
      role="radio"
      aria-checked={selected}
      tabIndex={selected || manual ? 0 : -1}
      disabled={disabled}
      title={title}
      onClick={onSelect}
      className={cn(
        "min-w-0 rounded-lg border text-left transition-[color,background-color,border-color,transform] duration-150",
        "active:scale-[0.99] motion-reduce:active:scale-100",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent focus-visible:ring-offset-2 focus-visible:ring-offset-neutral-950",
        selected
          ? "border-accent bg-accent-solid/10"
          : "border-neutral-800 can-hover:enabled:hover:border-neutral-600 can-hover:enabled:hover:bg-neutral-800/30",
        disabled && !selected && "cursor-not-allowed opacity-60",
        className
      )}
    >
      {children}
    </button>
  );
};

export interface SegmentedOption<T extends string> {
  value: T;
  label: React.ReactNode;
  icon?: React.ReactNode;
  title?: string;
}

/** Picking one of a few values, all visible; the chosen one glides. */
export function SegmentedControl<T extends string>({
  value,
  options,
  onChange,
  size = "sm",
  ariaLabel,
  className
}: {
  value: T;
  options: readonly SegmentedOption<T>[];
  onChange: (value: T) => void;
  size?: "xs" | "sm";
  ariaLabel?: string;
  className?: string;
}) {
  return (
    <div
      role="radiogroup"
      aria-label={ariaLabel}
      className={cn("relative inline-flex max-w-full flex-wrap gap-0.5 rounded-lg bg-neutral-800/50 p-0.5", className)}
    >
      <Glide active={value} className="bg-neutral-700/80 shadow-sm [[data-mode=light]_&]:bg-neutral-950" />
      {options.map((o) => {
        const selected = o.value === value;
        return (
          <button
            key={o.value}
            type="button"
            role="radio"
            aria-checked={selected}
            title={o.title}
            data-glide={selected ? "" : undefined}
            onClick={() => onChange(o.value)}
            className={cn(
              // `flex-auto`: when a narrow row wraps the group, each line fills
              // the width instead of leaving ragged pills.
              "relative inline-flex flex-auto items-center justify-center gap-1.5 whitespace-nowrap rounded-md font-medium transition-colors duration-150",
              "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
              // Finger-sized on touch: the pill grows, the group's look stays.
              size === "xs" ? "h-6 px-2 text-xs coarse:h-9 coarse:px-2.5" : "h-7 px-2.5 text-xs coarse:h-9 coarse:px-3",
              selected ? "text-neutral-50" : "text-neutral-400 can-hover:hover:text-neutral-200 active:text-neutral-100"
            )}
          >
            {o.icon}
            {o.label}
          </button>
        );
      })}
    </div>
  );
}

/** A native select (the platform's own list on a phone) in the look of the other fields. */
export const SelectField = React.forwardRef<
  HTMLSelectElement,
  React.SelectHTMLAttributes<HTMLSelectElement> & { wrapClassName?: string }
>(({ className, wrapClassName, ...props }, ref) => (
  <span className={cn("relative inline-flex min-w-0 max-w-full", wrapClassName)}>
    <select
      ref={ref}
      className={cn(
        "h-8 w-full min-w-0 appearance-none truncate rounded-md border border-neutral-700/80 bg-neutral-900/60 pl-2.5 pr-8 text-ui text-neutral-100",
        "transition-[border-color,box-shadow] duration-150 can-hover:enabled:hover:border-neutral-600 [&>option]:bg-neutral-900",
        "focus:outline-none focus-visible:border-accent focus-visible:ring-[3px] focus-visible:ring-accent-solid/25",
        "disabled:cursor-not-allowed disabled:opacity-50",
        className
      )}
      {...props}
    />
    <ChevronDown size={14} aria-hidden className="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 text-neutral-500" />
  </span>
));
SelectField.displayName = "SelectField";

/** The look of `Input`, for a multi-line field. */
export const TEXTAREA_CLASS = cn(
  "block w-full min-w-0 resize-y rounded-md border border-neutral-700/80 bg-neutral-900/60 px-2.5 py-2 font-mono text-xs leading-relaxed text-neutral-100 placeholder:text-neutral-500",
  "transition-[border-color,box-shadow] duration-150 can-hover:hover:border-neutral-600",
  "focus:outline-none focus-visible:border-accent focus-visible:ring-[3px] focus-visible:ring-accent-solid/25"
);

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

export type Tone = "neutral" | "ok" | "warn" | "danger" | "info";

/** Small status label: "Default", "Needs re-auth", "Expires in 3d". A long one (a host:port) truncates. */
export const Badge: React.FC<{
  tone?: BadgeTone;
  icon?: React.ReactNode;
  title?: string;
  className?: string;
  children: React.ReactNode;
}> = ({ tone = "neutral", icon, title, className, children }) => (
  <UiBadge tone={tone} title={title} className={cn("max-w-full whitespace-nowrap [&>svg]:shrink-0", className)}>
    {icon}
    <span className="min-w-0 truncate">{children}</span>
  </UiBadge>
);

const NOTICE_TONE: Record<Exclude<Tone, "neutral">, { box: string; icon: React.ReactNode }> = {
  info: { box: "bg-neutral-800/50", icon: <Info size={15} className="text-neutral-400" /> },
  ok: { box: "bg-ok-soft/25", icon: <CheckCircle2 size={15} className="text-ok" /> },
  warn: { box: "bg-warn-soft/35", icon: <AlertTriangle size={15} className="text-warn" /> },
  danger: { box: "bg-danger-soft/40", icon: <XCircle size={15} className="text-danger" /> }
};

/** Inline callout for context the user should read before acting. */
export const Notice: React.FC<{
  tone?: Exclude<Tone, "neutral">;
  title?: React.ReactNode;
  action?: React.ReactNode;
  className?: string;
  children?: React.ReactNode;
}> = ({ tone = "info", title, action, className, children }) => (
  <div
    role={tone === "danger" ? "alert" : undefined}
    className={cn(
      "flex flex-wrap items-start gap-x-2.5 gap-y-2 rounded-lg px-3 py-2.5 text-xs text-neutral-300",
      NOTICE_TONE[tone].box,
      className
    )}
  >
    <span aria-hidden className="mt-0.5 shrink-0">
      {NOTICE_TONE[tone].icon}
    </span>
    <div className="min-w-0 flex-1 space-y-0.5 text-pretty leading-relaxed [overflow-wrap:anywhere]">
      {title && <p className="font-medium text-neutral-100">{title}</p>}
      {children}
    </div>
    {/* Phones: the action drops under the text instead of squeezing it. */}
    {action && <div className="shrink-0 self-center max-sm:basis-full max-sm:pl-6">{action}</div>}
  </div>
);

/** An empty list: what goes here, and the way to put something in it. */
export const EmptyState: React.FC<{
  icon?: React.ReactNode;
  title: React.ReactNode;
  description?: React.ReactNode;
  action?: React.ReactNode;
  className?: string;
}> = ({ icon, title, description, action, className }) => (
  <div className={cn("flex flex-col items-center gap-1 px-4 py-8 text-center", className)}>
    {icon && (
      <span aria-hidden className="mb-1.5 text-neutral-500">
        {icon}
      </span>
    )}
    <p className="text-ui font-medium text-neutral-200">{title}</p>
    {description && <p className="max-w-sm text-pretty text-xs leading-relaxed text-neutral-400">{description}</p>}
    {action && <div className="pt-3">{action}</div>}
  </div>
);

/** Label + control stack for forms inside settings (connect account, etc.). */
export const FormField: React.FC<{
  label: React.ReactNode;
  hint?: React.ReactNode;
  htmlFor?: string;
  className?: string;
  children: React.ReactNode;
}> = ({ label, hint, htmlFor, className, children }) => (
  <div className={cn("space-y-1.5", className)}>
    <label htmlFor={htmlFor} className="block text-xs font-medium text-neutral-200">
      {label}
    </label>
    {children}
    {hint && <div className="text-pretty text-xs leading-relaxed text-neutral-400">{hint}</div>}
  </div>
);
