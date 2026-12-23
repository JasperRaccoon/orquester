/**
 * The agent-profile editors' form pieces: a labelled field, inputs that grow
 * to finger size (40 px, 16 px text — no zoom on focus) on a phone, a native
 * select (the phone's own picker), a segmented switch, a switch row, a fold
 * for the fields few people need, banners, pick lists, and the one input each
 * `ProfileFieldSpec` type renders as.
 *
 * Built on the app's own controls (`components/ui`), so a form here reads like
 * any other. Every control has a visible focus ring and a bound label.
 */

import React, { useId } from "react";
import { AlertTriangle, ChevronDown, ChevronRight, Info, Search, X } from "lucide-react";

import type { ProfileFieldSpec } from "@orquester/api";

import { cn } from "../../../../lib/cn";
import { Badge } from "../../../ui/badge";
import { Button } from "../../../ui/button";
import { Glide } from "../../../ui/glide";
import { IconButton } from "../../../ui/icon-button";
import { Input } from "../../../ui/input";
import { Switch } from "../../../ui/switch";
import { RailUnfold } from "../../primitives";
import { useEditorWide, useTouch } from "./env";

export const FOCUS_RING = "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent";

/** Every field's name reads the same, a bound label or a group's heading. */
const LABEL = "text-xs font-medium text-neutral-300";

// ---------------------------------------------------------------------------
// Field
// ---------------------------------------------------------------------------

/** Under a control: what is wrong with it, beside it rather than at the end of the form. */
export const FieldError: React.FC<{ id?: string; children: React.ReactNode }> = ({ id, children }) => (
  <p
    id={id}
    className="flex animate-fade-in items-start gap-1.5 text-xs leading-4 text-danger motion-reduce:animate-none"
  >
    <AlertTriangle size={12} aria-hidden className="mt-0.5 shrink-0" />
    <span className="min-w-0 [overflow-wrap:anywhere]">{children}</span>
  </p>
);

export const Field: React.FC<{
  id: string;
  label: string;
  required?: boolean;
  optional?: boolean;
  hint?: React.ReactNode;
  error?: string;
  /** Right of the label (a counter, a small action). */
  aside?: React.ReactNode;
  className?: string;
  children: React.ReactNode;
}> = ({ id, label, required, optional, hint, error, aside, className, children }) => (
  <div className={cn("min-w-0 space-y-1.5", className)}>
    <div className="flex items-baseline justify-between gap-2">
      <label htmlFor={id} className={LABEL}>
        {label}
        {required ? (
          <span className="text-neutral-500" aria-hidden>
            {" "}
            *
          </span>
        ) : null}
        {optional ? <span className="font-normal text-neutral-500"> (optional)</span> : null}
      </label>
      {aside}
    </div>
    {children}
    {error ? <FieldError id={`${id}-error`}>{error}</FieldError> : hint ? <Hint id={`${id}-hint`}>{hint}</Hint> : null}
  </div>
);

/** One quiet sentence under a control. */
export const Hint: React.FC<{ id?: string; children: React.ReactNode; className?: string }> = ({ id, children, className }) => (
  <p id={id} className={cn("text-pretty text-xs leading-4 text-neutral-500 [overflow-wrap:anywhere]", className)}>
    {children}
  </p>
);

/** `aria-describedby` for a field's input: its error, else its hint. */
export function describedBy(id: string, error?: string, hint?: React.ReactNode): string | undefined {
  if (error) return `${id}-error`;
  if (hint) return `${id}-hint`;
  return undefined;
}

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

/** What `ui/input` does not know: a mistake in the field, and a touch tablet's 16 px text (no iOS zoom on focus). */
const fieldClass = (touch: boolean, invalid: boolean, mono: boolean): string =>
  cn(
    touch ? "h-10 text-base" : "coarse:text-base",
    mono && "font-mono",
    invalid &&
      "border-danger-500/70 can-hover:enabled:hover:border-danger-500 focus-visible:border-danger-500 focus-visible:ring-danger-500/25"
  );

export const TextInput = React.forwardRef<
  HTMLInputElement,
  React.InputHTMLAttributes<HTMLInputElement> & { invalid?: boolean; mono?: boolean }
>(({ invalid = false, mono = false, className, ...props }, ref) => {
  const touch = useTouch();
  return (
    <Input
      ref={ref}
      spellCheck={false}
      autoCapitalize="off"
      autoCorrect="off"
      aria-invalid={invalid || undefined}
      className={cn(fieldClass(touch, invalid, mono), "read-only:text-neutral-400", className)}
      {...props}
    />
  );
});
TextInput.displayName = "TextInput";

/** The search over a long pick list. Escape clears it before it closes the editor. */
export const FilterInput: React.FC<{
  id?: string;
  label: string;
  placeholder: string;
  value: string;
  onChange: (value: string) => void;
}> = ({ id, label, placeholder, value, onChange }) => (
  <div className="relative">
    <Search size={14} aria-hidden className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-neutral-500" />
    <TextInput
      id={id}
      type="search"
      aria-label={label}
      placeholder={placeholder}
      value={value}
      className="pl-8"
      onChange={(event) => onChange(event.target.value)}
      onKeyDown={(event) => {
        if (event.key === "Escape" && value !== "") {
          event.preventDefault();
          onChange("");
        }
      }}
    />
  </div>
);

/** A multi-line or native field with `ui/input`'s look (it only draws an `<input>`). */
const boxClass =
  "block w-full min-w-0 rounded-md border border-neutral-700/80 bg-neutral-900/60 px-2.5 text-neutral-100 placeholder:text-neutral-500 " +
  "transition-[color,background-color,border-color,box-shadow] duration-150 can-hover:enabled:hover:border-neutral-600 " +
  "focus:outline-none focus-visible:border-accent focus-visible:ring-[3px] focus-visible:ring-accent-solid/25 " +
  "disabled:cursor-not-allowed disabled:opacity-50";

export const TextArea = React.forwardRef<
  HTMLTextAreaElement,
  React.TextareaHTMLAttributes<HTMLTextAreaElement> & { invalid?: boolean; mono?: boolean }
>(({ invalid = false, mono = false, className, ...props }, ref) => {
  const touch = useTouch();
  return (
    <textarea
      ref={ref}
      aria-invalid={invalid || undefined}
      className={cn(boxClass, "resize-y py-2 text-ui max-sm:text-base", fieldClass(touch, invalid, mono), "h-auto", className)}
      {...props}
    />
  );
});
TextArea.displayName = "TextArea";

interface SelectOption {
  value: string;
  label: string;
  disabled?: boolean;
}

export const SelectInput: React.FC<{
  id: string;
  value: string;
  options: readonly SelectOption[];
  onChange: (value: string) => void;
  invalid?: boolean;
  disabled?: boolean;
  describedBy?: string;
}> = ({ id, value, options, onChange, invalid = false, disabled, describedBy: described }) => {
  const touch = useTouch();
  return (
    <span className="relative block min-w-0">
      <select
        id={id}
        value={value}
        disabled={disabled}
        aria-invalid={invalid || undefined}
        aria-describedby={described}
        onChange={(event) => onChange(event.target.value)}
        className={cn(
          boxClass,
          "h-8 appearance-none truncate pr-8 text-ui max-sm:text-base coarse:h-10",
          fieldClass(touch, invalid, false)
        )}
      >
        {options.map((option) => (
          <option key={option.value} value={option.value} disabled={option.disabled} className="bg-neutral-900">
            {option.label}
          </option>
        ))}
      </select>
      <ChevronDown
        size={14}
        aria-hidden
        className="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 text-neutral-500"
      />
    </span>
  );
};

// ---------------------------------------------------------------------------
// Segmented, switch
// ---------------------------------------------------------------------------

export interface SegmentOption<T extends string> {
  id: T;
  label: string;
  /** Used when the editor is narrow ("Copy" for "Copy from agent"). */
  shortLabel?: string;
  disabled?: boolean;
  title?: string;
}

/** The app's segmented switch (the choice glides), finger-sized on a phone and never wider than the editor. */
export function Segmented<T extends string>({
  label,
  options,
  value,
  onChange
}: {
  label: string;
  options: readonly SegmentOption<T>[];
  value: T;
  onChange: (value: T) => void;
}): React.ReactElement {
  const touch = useTouch();
  const wide = useEditorWide();
  return (
    <div
      role="group"
      aria-label={label}
      className="relative flex min-w-0 items-center gap-0.5 rounded-lg bg-neutral-800/50 p-0.5"
    >
      <Glide active={value} className="bg-neutral-700/80 shadow-sm [[data-mode=light]_&]:bg-neutral-950" />
      {options.map((option) => {
        const active = option.id === value;
        const text = !wide && option.shortLabel ? option.shortLabel : option.label;
        return (
          <button
            key={option.id}
            type="button"
            aria-pressed={active}
            aria-label={text === option.label ? undefined : option.label}
            data-glide={active ? "" : undefined}
            disabled={option.disabled}
            title={option.title ?? (text === option.label ? undefined : option.label)}
            onClick={() => onChange(option.id)}
            className={cn(
              "relative min-w-0 flex-1 truncate rounded-md px-1.5 font-medium transition-colors duration-150",
              FOCUS_RING,
              touch ? "h-10 text-sm" : "h-7 text-ui coarse:h-10",
              "disabled:cursor-not-allowed disabled:opacity-40",
              active ? "text-neutral-50" : "text-neutral-400 can-hover:hover:text-neutral-200"
            )}
          >
            {text}
          </button>
        );
      })}
    </div>
  );
}

/** A switch with its label and help; the whole row turns it, finger-sized on a phone. */
export const SwitchRow: React.FC<{
  id: string;
  label: string;
  help?: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
}> = ({ id, label, help, checked, onChange, disabled }) => {
  const touch = useTouch();
  return (
    <label
      id={id}
      className={cn(
        "flex items-center justify-between gap-4",
        disabled ? "cursor-not-allowed" : "cursor-pointer",
        touch ? "min-h-10" : "coarse:min-h-10"
      )}
    >
      <span className="min-w-0">
        <span className="block text-ui font-medium text-neutral-200">{label}</span>
        {help ? <span className="mt-0.5 block text-pretty text-xs leading-4 text-neutral-500">{help}</span> : null}
      </span>
      <Switch checked={checked} disabled={disabled} label={label} onChange={onChange} />
    </label>
  );
};

// ---------------------------------------------------------------------------
// Fold
// ---------------------------------------------------------------------------

/** The fields few people need, one step away: the names of what is inside beside its label, then the fields unfold. */
export const Disclosure: React.FC<{
  label: string;
  /** What is inside, while it is closed. */
  summary?: string;
  open: boolean;
  onToggle: () => void;
  children: React.ReactNode;
}> = ({ label, summary, open, onToggle, children }) => {
  const id = useId();
  const touch = useTouch();
  // Open from the start (it holds values): nothing to unfold.
  const [openedHere] = React.useState(!open);
  return (
    <div className="min-w-0">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={id}
        onClick={onToggle}
        className={cn(
          "-mx-2 flex w-[calc(100%+1rem)] min-w-0 items-center gap-1.5 rounded-md px-2 text-left text-xs font-medium text-neutral-300 transition-colors",
          "can-hover:hover:bg-neutral-800/50 can-hover:hover:text-neutral-100",
          FOCUS_RING,
          touch ? "h-11" : "h-8 coarse:h-10"
        )}
      >
        <ChevronRight
          size={14}
          aria-hidden
          className={cn(
            "shrink-0 text-neutral-500 transition-transform duration-200 ease-out-expo motion-reduce:transition-none",
            open && "rotate-90"
          )}
        />
        {/* Never wraps: a long list of field names beside it gives way instead. */}
        <span className="shrink-0 whitespace-nowrap">{label}</span>
        {summary && !open ? <span className="min-w-0 truncate pl-1 font-normal text-neutral-500">{summary}</span> : null}
      </button>
      {open ? (
        <RailUnfold animate={openedHere}>
          <div id={id} className="pb-1 pt-3">
            {children}
          </div>
        </RailUnfold>
      ) : null}
    </div>
  );
};

// ---------------------------------------------------------------------------
// Buttons
// ---------------------------------------------------------------------------

export const SmallButton: React.FC<
  React.ButtonHTMLAttributes<HTMLButtonElement> & { tone?: "default" | "danger" | "primary" | "ghost" }
> = ({ tone = "default", className, children, ...props }) => {
  const touch = useTouch();
  return (
    <Button
      type="button"
      size="sm"
      variant={tone === "primary" ? "default" : tone === "danger" ? "danger" : tone === "ghost" ? "ghost" : "outline"}
      className={cn("shrink-0", touch && "h-10 text-ui", className)}
      {...props}
    >
      {children}
    </Button>
  );
};

/** A square icon-only button ("Remove"): 40 px on a phone. */
export const IconAction: React.FC<{
  label: string;
  onClick: () => void;
  children: React.ReactNode;
  tone?: "default" | "danger";
}> = ({ label, onClick, children, tone = "default" }) => {
  const touch = useTouch();
  return (
    <IconButton
      type="button"
      label={label}
      onClick={onClick}
      className={cn(
        touch ? "h-10 w-10" : "h-8 w-8",
        tone === "danger" && "can-hover:enabled:hover:bg-danger-500/10 can-hover:enabled:hover:text-danger"
      )}
    >
      {children}
    </IconButton>
  );
};

export const RemoveIcon: React.FC = () => <X size={15} aria-hidden />;

// ---------------------------------------------------------------------------
// Banners
// ---------------------------------------------------------------------------

export const Banner: React.FC<{
  tone: "error" | "warn" | "info";
  title?: string;
  children?: React.ReactNode;
  actions?: React.ReactNode;
}> = ({ tone, title, children, actions }) => {
  const Icon = tone === "info" ? Info : AlertTriangle;
  return (
    <div
      role={tone === "error" ? "alert" : "status"}
      className={cn(
        "flex min-w-0 animate-fade-in gap-2.5 rounded-lg px-3 py-2.5 text-xs leading-5 motion-reduce:animate-none",
        tone === "error" && "bg-danger-soft/40 text-danger-300",
        tone === "warn" && "bg-warn-soft/40 text-warn-300",
        tone === "info" && "bg-neutral-800/50 text-neutral-300"
      )}
    >
      <Icon
        size={14}
        aria-hidden
        className={cn("mt-[3px] shrink-0", tone === "error" ? "text-danger" : tone === "warn" ? "text-warn" : "text-neutral-500")}
      />
      <div className="min-w-0 flex-1">
        {title ? <p className="break-words font-medium text-neutral-100">{title}</p> : null}
        {children ? <div className="break-words">{children}</div> : null}
        {actions ? <div className="mt-2.5 flex flex-wrap gap-2">{actions}</div> : null}
      </div>
    </div>
  );
};

/** The heading of a group inside a form ("Environment"), weighted like a field's label. */
export const SectionHeading: React.FC<{ children: React.ReactNode; aside?: React.ReactNode }> = ({ children, aside }) => (
  <div className="flex min-h-7 items-center justify-between gap-2">
    <h3 className={LABEL}>{children}</h3>
    {aside}
  </div>
);

// ---------------------------------------------------------------------------
// Pick lists: what an import, a copy or an install chooses from
// ---------------------------------------------------------------------------

/** The rows of a pick list. It scrolls with the dialog, never inside it: one scroll to follow. */
export const ChoiceList: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <ul className="-mx-2 min-w-0 space-y-px">{children}</ul>
);

/**
 * One row to tick (`checkbox`) or choose (`radio`): the control, the name,
 * what it is, and what stands in the way. A chosen row stays lit, so the
 * whole choice reads at a glance.
 */
export const ChoiceRow: React.FC<{
  type: "checkbox" | "radio";
  id: string;
  /** The radio group. */
  group?: string;
  name: string;
  checked: boolean;
  onPick: () => void;
  /** Why it cannot be picked; shown on the row. */
  disabled?: string;
  /** After the name: a version, "Exists". */
  badge?: React.ReactNode;
  description?: string;
  /** A quieter last line: where it comes from, its scope. */
  detail?: string;
  /** Extra attributes of the input (test hooks). */
  inputProps?: Record<`data-${string}`, string>;
}> = ({ type, id, group, name, checked, onPick, disabled, badge, description, detail, inputProps }) => {
  const touch = useTouch();
  const off = disabled !== undefined;
  return (
    <li>
      <label
        htmlFor={id}
        className={cn(
          "flex min-w-0 items-start gap-3 rounded-lg px-2 transition-colors duration-150",
          touch ? "min-h-12 py-2.5" : "py-2",
          off ? "cursor-default opacity-60" : "cursor-pointer",
          checked ? "bg-accent-solid/10" : !off && "can-hover:hover:bg-neutral-800/50"
        )}
      >
        <input
          id={id}
          type={type}
          name={group}
          checked={checked}
          disabled={off}
          onChange={onPick}
          className={cn("shrink-0 accent-accent-solid", touch ? "h-5 w-5" : "mt-0.5 h-4 w-4", FOCUS_RING)}
          {...inputProps}
        />
        <span className="min-w-0 flex-1">
          <span className="flex min-w-0 items-start gap-2">
            <span className="min-w-0 text-ui font-medium text-neutral-100 [overflow-wrap:anywhere]" title={name}>
              {name}
            </span>
            {badge ? <span className="flex shrink-0 items-center gap-1.5 pt-px">{badge}</span> : null}
          </span>
          {description ? (
            <span title={description} className="mt-0.5 line-clamp-2 text-xs leading-4 text-neutral-400 [overflow-wrap:anywhere]">
              {description}
            </span>
          ) : null}
          {detail ? (
            <span title={detail} className="mt-0.5 block truncate text-micro text-neutral-500">
              {detail}
            </span>
          ) : null}
          {off && disabled !== "" ? (
            <span className="mt-0.5 block text-micro text-neutral-400 [overflow-wrap:anywhere]">{disabled}</span>
          ) : null}
        </span>
      </label>
    </li>
  );
};

/** Facts about something that is read, not edited: name on the left, value on the right. */
export const DetailList: React.FC<{ rows: readonly (readonly [string, string])[] }> = ({ rows }) => (
  <dl className="grid grid-cols-[minmax(0,auto)_minmax(0,1fr)] gap-x-6 gap-y-3 text-ui">
    {rows.map(([label, value]) => (
      <React.Fragment key={label}>
        <dt className="text-neutral-500">{label}</dt>
        <dd className="min-w-0 text-neutral-200 [overflow-wrap:anywhere]">{value}</dd>
      </React.Fragment>
    ))}
  </dl>
);

/** On a row whose name is taken where it would go. */
export const ExistsBadge: React.FC = () => <Badge tone="warn">Already there</Badge>;

// ---------------------------------------------------------------------------
// ProfileFieldSpec → input
// ---------------------------------------------------------------------------

export const SpecInput: React.FC<{
  id: string;
  spec: ProfileFieldSpec;
  value: string | boolean;
  onChange: (value: string | boolean) => void;
  error?: string;
  autoFocus?: boolean;
}> = ({ id, spec, value, onChange, error, autoFocus }) => {
  if (spec.type === "boolean") {
    return <SwitchRow id={id} label={spec.label} help={spec.help} checked={value === true} onChange={onChange} />;
  }
  const text = typeof value === "string" ? value : "";
  const hint =
    spec.type === "string-list" ? spec.help ?? "One per line" : spec.help;
  const described = describedBy(id, error, hint);
  return (
    <Field id={id} label={spec.label} required={spec.required} hint={hint} error={error}>
      {spec.type === "text" || spec.type === "string-list" ? (
        <TextArea
          id={id}
          rows={spec.type === "text" ? 2 : 3}
          value={text}
          placeholder={spec.placeholder}
          invalid={Boolean(error)}
          mono={spec.type === "string-list"}
          aria-describedby={described}
          aria-required={spec.required || undefined}
          autoFocus={autoFocus}
          onChange={(event) => onChange(event.target.value)}
        />
      ) : (
        <TextInput
          id={id}
          value={text}
          inputMode={spec.type === "number" ? "decimal" : undefined}
          placeholder={spec.placeholder}
          invalid={Boolean(error)}
          aria-describedby={described}
          aria-required={spec.required || undefined}
          autoFocus={autoFocus}
          onChange={(event) => onChange(event.target.value)}
        />
      )}
    </Field>
  );
};
