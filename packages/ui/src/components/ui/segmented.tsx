import React from "react";
import { cn } from "../../lib/cn";
import { Glide } from "./glide";
import { useTooltip } from "./tooltip";

export interface SegmentedOption<T extends string> {
  value: T;
  label: React.ReactNode;
  /** The full name of an abbreviated label: its accessible name and tooltip. */
  name?: string;
  icon?: React.ReactNode;
  /** Show only the icon; the label, a plain string here, becomes the name and the tooltip. */
  iconOnly?: boolean;
  /** What a tooltip adds to the label. */
  title?: string;
  disabled?: boolean;
}

export interface SegmentedProps<T extends string> {
  value: T;
  options: ReadonlyArray<SegmentedOption<T>>;
  onChange: (value: T) => void;
  /** The group's accessible name. */
  label: string;
  size?: "sm" | "default";
  /** Options share the width evenly. */
  fill?: boolean;
  /** Options flow onto more lines, each filled, instead of truncating where it is narrow. */
  wrap?: boolean;
  className?: string;
}

/** Two to five exclusive choices, all visible; the chosen one glides. More than that is a select. */
export function Segmented<T extends string>({
  value,
  options,
  onChange,
  label,
  size = "default",
  fill = false,
  wrap = false,
  className
}: SegmentedProps<T>): React.ReactElement {
  return (
    <div
      role="radiogroup"
      aria-label={label}
      className={cn(
        "relative inline-flex max-w-full items-center gap-0.5 rounded-lg bg-neutral-800/50 p-0.5",
        wrap ? "flex-wrap" : "min-w-0 shrink-0",
        fill && "flex w-full",
        className
      )}
    >
      <Glide active={value} className="bg-neutral-700/80 shadow-sm [[data-mode=light]_&]:bg-neutral-950" />
      {options.map((option) => (
        <SegmentedButton
          key={option.value}
          option={option}
          active={option.value === value}
          size={size}
          grow={fill ? "flex-1" : wrap ? "flex-auto" : undefined}
          onSelect={() => onChange(option.value)}
        />
      ))}
    </div>
  );
}

const SegmentedButton: React.FC<{
  option: SegmentedOption<string>;
  active: boolean;
  size: "sm" | "default";
  grow: string | undefined;
  onSelect: () => void;
}> = ({ option, active, size, grow, onSelect }) => {
  const name = option.name ?? (option.iconOnly && typeof option.label === "string" ? option.label : "");
  const help = option.title ?? name;
  const { hovered, handlers, tip } = useTooltip<HTMLButtonElement>({ label: help });
  return (
    <>
      <button
        type="button"
        role="radio"
        aria-checked={active}
        aria-label={name || undefined}
        title={hovered ? undefined : help || undefined}
        disabled={option.disabled}
        data-glide={active ? "" : undefined}
        onClick={onSelect}
        {...handlers}
        className={cn(
          "relative inline-flex min-w-0 items-center justify-center gap-1.5 rounded-md font-medium transition-colors duration-150",
          "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent disabled:pointer-events-none disabled:opacity-40",
          size === "sm" ? "h-6 text-xs coarse:h-9 coarse:text-ui" : "h-7 text-ui coarse:h-9",
          option.iconOnly ? "aspect-square coarse:w-10" : size === "sm" ? "px-2 coarse:px-3" : "px-3",
          grow,
          active ? "text-neutral-50" : "text-neutral-400 can-hover:hover:text-neutral-200"
        )}
      >
        {option.icon}
        {option.iconOnly ? null : <span className="truncate">{option.label}</span>}
      </button>
      {tip}
    </>
  );
};
