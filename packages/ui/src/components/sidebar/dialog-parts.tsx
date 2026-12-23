import React, { useId } from "react";
import { ChevronsUpDown } from "lucide-react";
import { ModalCloseButton } from "../ui";

/** A create dialog's title row. */
export const DialogHeader: React.FC<{ title: string; onClose: () => void }> = ({ title, onClose }) => (
  <div className="flex shrink-0 items-start justify-between gap-3 px-5 pb-3 pt-4">
    <h2 className="min-w-0 text-read font-semibold text-neutral-50 [overflow-wrap:anywhere]">{title}</h2>
    <ModalCloseButton onClose={onClose} />
  </div>
);

/**
 * One labelled control: the label, the control, then what needs saying about
 * it. The control gets the id its label points at; one that takes no id (a
 * menu, a segmented control) names itself.
 */
export const Field: React.FC<{
  label: string;
  id?: string;
  hint?: React.ReactNode;
  children: React.ReactNode | ((id: string) => React.ReactNode);
}> = ({ label, id, hint, children }) => {
  const made = useId();
  const forId = id ?? made;
  return (
    <div className="space-y-1.5">
      {typeof children === "function" ? (
        <label htmlFor={forId} className="block text-xs font-medium text-neutral-300">
          {label}
        </label>
      ) : (
        <span className="block text-xs font-medium text-neutral-300">{label}</span>
      )}
      {typeof children === "function" ? children(forId) : children}
      {hint ? <div className="text-xs text-neutral-500 [overflow-wrap:anywhere]">{hint}</div> : null}
    </div>
  );
};

/** A menu trigger that sits in a form like an `Input`. */
export const SelectTrigger: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <span className="flex h-8 w-full min-w-0 items-center justify-between gap-2 rounded-md border border-neutral-700/80 bg-neutral-900/60 px-2.5 text-left text-ui text-neutral-100 transition-colors duration-150 can-hover:hover:border-neutral-600 coarse:h-10 max-sm:text-base">
    <span className="min-w-0 truncate">{children}</span>
    <ChevronsUpDown size={13} aria-hidden className="shrink-0 text-neutral-500" />
  </span>
);

/** The exact command a project will be handed, before it runs. */
export const CommandPreview: React.FC<{ children: string }> = ({ children }) => (
  <pre className="overflow-x-auto rounded-md bg-neutral-950 px-3 py-2.5 font-mono text-xs text-neutral-200 [[data-mode=light]_&]:bg-neutral-800/60">
    <code>{children}</code>
  </pre>
);
