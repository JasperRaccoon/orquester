import React from "react";
import { Circle } from "lucide-react";
import { cn } from "../../lib/cn";
import { DropdownContext } from "../ui";

/** The launcher's cursor: the entry the keyboard or the pointer is on. */
export const LaunchCursor = React.createContext<{ id: string | null; point: (id: string) => void }>({
  id: null,
  point: () => undefined
});

/** An entry's DOM id: Enter in the filter clicks it. */
export const launchDomId = (id: string): string => `new-tab-${id}`;

/**
 * One thing the launcher starts. The whole row is under the cursor (`Glide`
 * draws it); `aside` holds the row's own buttons, beside the launch button and
 * never inside it.
 */
export const LaunchRow: React.FC<{
  id: string;
  icon: React.ReactNode;
  label: string;
  /** A second, muted line. */
  detail?: string;
  title?: string;
  aside?: React.ReactNode;
  onLaunch: () => void;
}> = ({ id, icon, label, detail, title, aside, onLaunch }) => {
  const cursor = React.useContext(LaunchCursor);
  const { close } = React.useContext(DropdownContext);
  const at = cursor.id === id;
  return (
    <div
      data-glide={at ? "" : undefined}
      // A move, not an enter: rows scrolling under a resting pointer keep the keyboard's place.
      onPointerMove={(event) => {
        if (event.pointerType === "mouse" && !at) cursor.point(id);
      }}
      className="relative flex min-w-0 items-center rounded-md pr-1 active:bg-neutral-800"
    >
      <button
        id={launchDomId(id)}
        type="button"
        role="menuitem"
        title={title}
        onFocus={() => cursor.point(id)}
        onClick={() => {
          onLaunch();
          close();
        }}
        className={cn(
          "flex min-w-0 flex-1 items-center rounded-md px-2 text-left transition-colors duration-150",
          "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
          detail === undefined ? "h-8 gap-2.5 max-md:gap-3 coarse:h-11" : "min-h-11 gap-3 py-1.5 coarse:min-h-[3.25rem]",
          at ? "text-neutral-50" : "text-neutral-200"
        )}
      >
        <span className={cn("flex shrink-0 items-center justify-center", detail === undefined ? "w-4 text-neutral-400 max-md:w-5" : "w-5")}>{icon}</span>
        <span className="min-w-0 flex-1">
          <span className={cn("block truncate text-ui max-md:text-read", detail !== undefined && "font-medium")}>{label}</span>
          {detail !== undefined && <span className="block truncate text-xs text-neutral-400">{detail}</span>}
        </span>
      </button>
      {aside}
    </div>
  );
};

export type ChoiceTone = "accent" | "danger";

/** One of an agent's launch choices: a small pill, tinted when chosen. */
export const Choice: React.FC<{
  selected: boolean;
  tone?: ChoiceTone;
  title?: string;
  onSelect: () => void;
  children: React.ReactNode;
}> = ({ selected, tone = "accent", title, onSelect, children }) => (
  <button
    type="button"
    aria-pressed={selected}
    title={title}
    onClick={onSelect}
    className={cn(
      "h-6 max-w-full truncate rounded px-2 text-xs transition-colors duration-150 coarse:h-9 coarse:px-3 coarse:text-ui",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
      selected
        ? tone === "danger"
          ? "bg-danger-soft/60 font-medium text-danger-300"
          : "bg-accent-solid/20 font-medium text-accent"
        : "bg-neutral-800 text-neutral-300 can-hover:hover:bg-neutral-700 can-hover:hover:text-neutral-50 active:bg-neutral-700"
    )}
  >
    {children}
  </button>
);

/** A labelled set of {@link Choice}s, with one line about the chosen one. */
export const ChoiceGroup: React.FC<{ label: string; hint?: React.ReactNode; children: React.ReactNode }> = ({ label, hint, children }) => (
  <div role="group" aria-label={label} className="flex min-w-0 flex-col gap-1.5">
    <p className="text-xs font-medium text-neutral-400">{label}</p>
    <div className="flex flex-wrap gap-1">{children}</div>
    {hint && <p className="text-pretty text-xs text-neutral-500">{hint}</p>}
  </div>
);

/** Something the launcher cannot start here, and why. */
export const Unavailable: React.FC<{ label: string; reason: string; children?: React.ReactNode }> = ({ label, reason, children }) => (
  <div className="flex min-w-0 gap-2.5 px-2 py-1.5">
    <span className="flex h-5 w-4 shrink-0 items-center justify-center text-neutral-600">
      <Circle size={8} aria-hidden />
    </span>
    <div className="min-w-0 flex-1">
      <p className="text-ui text-neutral-500">{label}</p>
      <p className="text-pretty text-xs text-neutral-500 [overflow-wrap:anywhere]">{reason}</p>
      {children}
    </div>
  </div>
);
