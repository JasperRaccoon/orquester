/**
 * The form pieces the library's editors share (saved prompts, secrets, Agent
 * Profiles and their items, knowledge graphs, collections and entries): a
 * labelled field, the counter and the mistake that belong to it, a quiet hint,
 * and a switch row. The controls themselves are the app's (`components/ui`).
 */

import React from "react";
import { AlertTriangle } from "lucide-react";

import { cn } from "../../lib/cn";
import { Switch } from "../ui/switch";

/** Every field's name reads the same, a bound label or a group's heading. */
export const FIELD_LABEL = "text-xs font-medium text-neutral-300";

/** A field on a touch screen: finger-tall, and 16px so iOS does not zoom into it. */
export const TOUCH_FIELD = "coarse:h-10 coarse:text-base";

/** What is wrong, beside its control (or over the buttons, when it is about the whole form). */
export const FieldError: React.FC<{
  id?: string;
  /** Read out as it appears: a refusal, not a mistake the field already announces. */
  announce?: boolean;
  className?: string;
  children: React.ReactNode;
}> = ({ id, announce = false, className, children }) => (
  <p
    id={id}
    role={announce ? "alert" : undefined}
    className={cn("flex animate-fade-in items-start gap-1.5 text-xs leading-4 text-danger motion-reduce:animate-none", className)}
  >
    <AlertTriangle size={12} aria-hidden className="mt-0.5 shrink-0" />
    <span className="min-w-0 [overflow-wrap:anywhere]">{children}</span>
  </p>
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

/** A counter only matters near its limit. */
const COUNT_FROM = 0.8;

/** "1,950/2,000", once the limit is in sight; red past it. */
export const FieldCount: React.FC<{ length: number; max: number }> = ({ length, max }) =>
  length < max * COUNT_FROM ? null : (
    <span className={cn("shrink-0 text-micro font-normal tabular-nums", length > max ? "text-danger" : "text-neutral-500")}>
      {length.toLocaleString("en-US")}/{max.toLocaleString("en-US")}
    </span>
  );

/** What a field's name says after it: "(optional)", or a few words of its own. */
const LabelNote: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <span className="font-normal text-neutral-500"> {children}</span>
);

export const Field: React.FC<{
  /** The control's id. */
  id: string;
  label: string;
  required?: boolean;
  optional?: boolean;
  /** After the name, quieter ("hidden once saved"). */
  note?: string;
  hint?: React.ReactNode;
  error?: string;
  /** Right of the label (a counter, a small action). */
  aside?: React.ReactNode;
  className?: string;
  children: React.ReactNode;
}> = ({ id, label, required, optional, note, hint, error, aside, className, children }) => (
  <div className={cn("min-w-0 space-y-1.5", className)}>
    <div className="flex items-baseline justify-between gap-2">
      <label htmlFor={id} className={FIELD_LABEL}>
        {label}
        {required ? (
          <span className="text-neutral-500" aria-hidden>
            {" "}
            *
          </span>
        ) : null}
        {optional ? <LabelNote>(optional)</LabelNote> : null}
        {note ? <LabelNote>{note}</LabelNote> : null}
      </label>
      {aside}
    </div>
    {children}
    {error ? <FieldError id={`${id}-error`}>{error}</FieldError> : hint ? <Hint id={`${id}-hint`}>{hint}</Hint> : null}
  </div>
);

/** A switch with its label and help; the whole row turns it, finger-sized on a phone. */
export const SwitchRow: React.FC<{
  id?: string;
  label: string;
  help?: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
  disabled?: boolean;
}> = ({ id, label, help, checked, onChange, disabled }) => (
  <label
    id={id}
    className={cn(
      "flex items-center justify-between gap-4 coarse:min-h-10",
      disabled ? "cursor-not-allowed" : "cursor-pointer"
    )}
  >
    <span className="min-w-0">
      <span className="block text-ui font-medium text-neutral-200">{label}</span>
      {help ? <span className="mt-0.5 block text-pretty text-xs leading-4 text-neutral-500">{help}</span> : null}
    </span>
    <Switch checked={checked} disabled={disabled} label={label} onChange={onChange} />
  </label>
);
