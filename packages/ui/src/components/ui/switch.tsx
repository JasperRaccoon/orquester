import React from "react";
import { cn } from "../../lib/cn";

export interface SwitchProps {
  /** For a `<label htmlFor>` beside it. */
  id?: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  label?: string;
  /** Its tooltip. */
  title?: string;
  /** A change is in flight: it refuses clicks, yet keeps its focus. */
  busy?: boolean;
  className?: string;
}

/**
 * An on/off toggle. The pill stays 36×20 everywhere; under a finger
 * (`coarse:`) an invisible pad around it makes the target 44×40 without
 * moving anything in the row it sits in.
 */
export const Switch: React.FC<SwitchProps> = ({ id, checked, onChange, disabled, label, title, busy = false, className }) => (
  <button
    id={id}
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
      "group relative inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors duration-150 ease-out",
      "focus:outline-none focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent",
      "disabled:cursor-not-allowed disabled:opacity-40 aria-disabled:cursor-progress aria-disabled:opacity-60",
      "coarse:after:absolute coarse:after:-inset-x-1 coarse:after:-inset-y-2.5 coarse:after:content-['']",
      checked
        ? "bg-accent-solid can-hover:enabled:hover:bg-accent-solid-hover"
        : // On light the off track needs a deeper grey to be seen at all (3:1).
          "bg-neutral-700 can-hover:enabled:hover:bg-neutral-600 [[data-mode=light]_&]:bg-neutral-500 can-hover:enabled:hover:[[data-mode=light]_&]:bg-neutral-400",
      className
    )}
  >
    <span
      className={cn(
        "absolute top-[3px] h-3.5 w-3.5 rounded-full bg-white shadow-sm transition-[left,right] duration-200 ease-out-expo motion-reduce:transition-none",
        // It stretches toward the other side while pressed, before it goes there.
        checked ? "left-[19px] right-[3px]" : "left-[3px] right-[19px]",
        !busy && (checked ? "group-enabled:group-active:left-[15px]" : "group-enabled:group-active:right-[15px]"),
        "w-auto"
      )}
    />
  </button>
);
