/**
 * The pieces the workflows panel's two dialogs (New workflow, Secrets) are
 * built from: a header with a close button, a labelled field, and a themed
 * native select, so a phone opens its own picker.
 */

import React from "react";

import { cn } from "../../../lib/cn";
import { Select } from "../../ui/input";
import { ModalCloseButton } from "../../ui/modal";

export const DialogHeader: React.FC<{ title: string; subtitle?: string; onClose: () => void }> = ({
  title,
  subtitle,
  onClose
}) => (
  <div className="flex shrink-0 items-start justify-between gap-3 px-5 pb-3 pt-4">
    <div className="min-w-0">
      <h2 className="text-read font-semibold text-neutral-50 [overflow-wrap:anywhere]">{title}</h2>
      {/* Wraps rather than cuts: on a phone it is the only place the dialog says what it does. */}
      {subtitle ? <p className="mt-0.5 text-xs text-pretty text-neutral-400">{subtitle}</p> : null}
    </div>
    <ModalCloseButton onClose={onClose} />
  </div>
);

export const Field: React.FC<{
  id?: string;
  label: string;
  hint?: React.ReactNode;
  error?: string | null;
  children: React.ReactNode;
}> = ({ id, label, hint, error, children }) => (
  <div className="space-y-1.5">
    <label htmlFor={id} className="block text-xs font-medium text-neutral-300">
      {label}
    </label>
    {children}
    {error ? (
      <p className="text-xs text-danger">{error}</p>
    ) : hint ? (
      <p className="text-xs text-neutral-500">{hint}</p>
    ) : null}
  </div>
);

export const SelectField: React.FC<
  React.SelectHTMLAttributes<HTMLSelectElement> & { touch?: boolean }
> = ({ className, touch, children, ...props }) => (
  <Select {...props} className={cn(touch && "h-10 text-base", className)}>
    {children}
  </Select>
);
