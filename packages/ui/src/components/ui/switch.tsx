import React from "react";
import { cn } from "../../lib/cn";

export interface SwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
  label?: string;
}

/**
 * An on/off toggle. The pill stays 36×20 everywhere; under a finger
 * (`coarse:`) an invisible pad around it makes the target 44×40 without
 * moving anything in the row it sits in.
 */
export const Switch: React.FC<SwitchProps> = ({ checked, onChange, disabled, label }) => (
  <button
    type="button"
    role="switch"
    aria-checked={checked}
    aria-label={label}
    disabled={disabled}
    onClick={() => onChange(!checked)}
    className={cn(
      "relative inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors duration-150 ease-out",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent focus-visible:ring-offset-2 focus-visible:ring-offset-neutral-900",
      "disabled:cursor-not-allowed disabled:opacity-40",
      "coarse:after:absolute coarse:after:-inset-x-1 coarse:after:-inset-y-2.5 coarse:after:content-['']",
      checked ? "bg-accent-solid can-hover:hover:bg-accent-solid-hover" : "bg-neutral-700 can-hover:hover:bg-neutral-600"
    )}
  >
    <span
      className={cn(
        "inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow-sm transition-transform duration-200 ease-out-expo motion-reduce:transition-none",
        checked ? "translate-x-[18px]" : "translate-x-[3px]"
      )}
    />
  </button>
);
