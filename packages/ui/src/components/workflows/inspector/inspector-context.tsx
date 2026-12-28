/**
 * What every inspector form reads: the block, the workflow around it, how to
 * change either (one undo step per field burst), the completion scope of its
 * templates, and its validation problems by field — plus the inspector-aware
 * form pieces: a section that counts its problems and opens itself when a
 * problem in it is picked (`InspectorSection`), and a Field that anchors and
 * shows its own messages (`ConfigField`).
 */

import React, { createContext, useContext, useState } from "react";

import type { Workflow, WorkflowNode, WorkflowProblem } from "@orquester/api";

import type { WorkflowEditor } from "../../../lib/workflows/editor-store";
import type { CompletionScope } from "../../../lib/workflows/inspector-autocomplete";
import { updateNode } from "../canvas/ops";
import { Field, type ProblemCounts } from "../ui/controls";
import { FormSection, Messages } from "./form";

/** A request to bring a field into view: sections whose anchors cover `field` open. `nonce` makes a repeat pick a new request. */
export interface InspectorReveal {
  field: string;
  nonce: number;
}

export interface InspectorContextValue {
  editor: WorkflowEditor;
  workflow: Workflow;
  node: WorkflowNode;
  readOnly: boolean;
  /** The project the workflow runs in ("" for a temporary one). */
  projectPath: string;
  secretNames: readonly string[];
  scope: CompletionScope;
  promptScope: CompletionScope;
  problems: readonly WorkflowProblem[];
  openSecrets: () => void;
  /** The field last asked to be revealed (a picked problem), until it has been focused. */
  reveal?: InspectorReveal | null;
  /** Open the sections that hold `field`, switch to Settings, then focus it on the next frame. */
  revealField?: (field: string) => void;
}

export const InspectorContext = createContext<InspectorContextValue | null>(null);

const NO_PROBLEMS: readonly WorkflowProblem[] = [];

export function useInspector(): InspectorContextValue {
  const value = useContext(InspectorContext);
  if (value === null) throw new Error("useInspector outside an inspector");
  return value;
}

/** Whether `field` is one of `prefixes` or under one (`config.chain.0` covers `config.chain.0.model`). */
export function fieldCovered(field: string, prefixes: readonly string[]): boolean {
  return prefixes.some((prefix) => field === prefix || field.startsWith(`${prefix}.`));
}

/** Errors and warnings on any of `prefixes` or under them, each problem counted once. */
export function countProblems(problems: readonly WorkflowProblem[], prefixes: readonly string[]): ProblemCounts {
  let errors = 0;
  let warnings = 0;
  for (const problem of problems) {
    if (problem.field === undefined || !fieldCovered(problem.field, prefixes)) continue;
    if (problem.severity === "error") errors += 1;
    else if (problem.severity === "warning") warnings += 1;
  }
  return { errors, warnings };
}

/** A problem as a sentence for the block's own form: without the "BlockName: " in front, starting with a capital. */
export function problemText(problem: Pick<WorkflowProblem, "message">): string {
  return problem.message.replace(/^[A-Za-z][A-Za-z0-9_]*: /, "").replace(/^[a-z](?=[a-z\s-])/, (first) => first.toUpperCase());
}

/** The problems on `field` and everything under it (`config.chain.0` covers `config.chain.0.model`). */
export function problemsAt(problems: readonly WorkflowProblem[], field: string): WorkflowProblem[] {
  return problems.filter(
    (problem) => problem.field !== undefined && (problem.field === field || problem.field.startsWith(`${field}.`))
  );
}

/** Each problem as an error or a warning line. */
export const ProblemMessages: React.FC<{ problems: readonly WorkflowProblem[] }> = ({ problems }) => (
  <>
    {problems.map((problem, index) => {
      const text = problemText(problem);
      return <Messages key={index} {...(problem.severity === "error" ? { error: text } : { warning: text })} />;
    })}
  </>
);

/** The first error (else warning) message on `field`, split for a `Field`'s error / warning slots. */
export function fieldMessages(problems: readonly WorkflowProblem[], field: string): { error: string | null; warning: string | null } {
  const at = problemsAt(problems, field);
  const error = at.find((problem) => problem.severity === "error");
  const warning = at.find((problem) => problem.severity === "warning");
  return { error: error ? problemText(error) : null, warning: warning ? problemText(warning) : null };
}

/** `fieldMessages` for the inspected block: the first error and the first warning on `field` or under it. */
export function useFieldMessages(field: string): { error: string | null; warning: string | null } {
  return fieldMessages(useInspector().problems, field);
}

/** Error / warning counts for the inspected block on field paths under any of `prefixes` ("config.chain.0", "retry", "timeoutMinutes"). */
export function useSectionProblems(prefixes: readonly string[]): ProblemCounts {
  return countProblems(useInspector().problems, prefixes);
}

/**
 * Open state for anything collapsible that holds fields under `anchors` (a
 * section, a chain card, a Disclosure): starts open when `defaultOpen`, when
 * it has errors or when a pending reveal covers it; opens again when a new
 * reveal covers it or when errors appear in it (none → some). Set during
 * render, so the field is in the DOM by the frame the reveal focuses it.
 */
export function useRevealOpen(anchors: readonly string[], defaultOpen = false): [boolean, (open: boolean) => void] {
  // Outside an inspector (the account policy editor in Settings) nothing is revealed and there are no problems.
  const inspector = useContext(InspectorContext);
  const reveal = inspector?.reveal;
  const problems = inspector?.problems ?? NO_PROBLEMS;
  const errors = countProblems(problems, anchors).errors;
  const covers = reveal != null && fieldCovered(reveal.field, anchors);
  const [open, setOpen] = useState(() => defaultOpen || errors > 0 || covers);
  const [seen, setSeen] = useState({ nonce: reveal?.nonce ?? 0, errors });
  const nonce = reveal?.nonce ?? seen.nonce;
  if (nonce !== seen.nonce || errors !== seen.errors) {
    setSeen({ nonce, errors });
    if (!open && ((nonce !== seen.nonce && covers) || (seen.errors === 0 && errors > 0))) setOpen(true);
  }
  return [open, setOpen];
}

/** Change the block's `config` (merged one level), coalescing bursts under `key`. */
export function useConfigSetter<C>(): (patch: Partial<C> | ((config: C) => C), key: string) => void {
  const { editor, node, readOnly } = useInspector();
  return (patch, key) => {
    if (readOnly) return;
    editor.change(
      (draft) =>
        updateNode(draft, node.id, (current) => {
          const config = current.config as unknown as C;
          const next = typeof patch === "function" ? patch(config) : { ...config, ...patch };
          return { ...current, config: next } as WorkflowNode;
        }),
      { coalesce: `config:${node.id}:${key}` }
    );
  };
}

/** Change top-level block fields (`notes`, `disabled`, `retry`…); `undefined` removes one. */
export function useNodeSetter(): (patch: Record<string, unknown>, key: string) => void {
  const { editor, node, readOnly } = useInspector();
  return (patch, key) => {
    if (readOnly) return;
    editor.change(
      (draft) =>
        updateNode(draft, node.id, (current) => {
          const next: Record<string, unknown> = { ...current };
          for (const [name, value] of Object.entries(patch)) {
            if (value === undefined) delete next[name];
            else next[name] = value;
          }
          return next as unknown as WorkflowNode;
        }),
      { coalesce: `node:${node.id}:${key}` }
    );
  };
}

/** Marks a region of a form as the home of a validation field, so a problem can focus it. */
export const FieldAnchor: React.FC<{
  field: string;
  /** The item's stable key when this is one row of a list (`useMoveFocus`). */
  item?: number;
  children: React.ReactNode;
  className?: string;
}> = ({ field, item, children, className }) => (
  <div data-wf-field={field} data-item={item} className={className}>
    {children}
  </div>
);

/**
 * A `FormSection` that knows which fields it holds: `anchors` are field-path
 * prefixes ("config.chain", "retry"); their problems show as count pills, and
 * it opens itself when errors appear in it or a picked problem's field is
 * under one of them. `collapsible={false}` makes a plain group, for the one
 * section of a block that has nothing to fold away.
 */
export const InspectorSection: React.FC<{
  title?: React.ReactNode;
  anchors: readonly string[];
  summary?: React.ReactNode;
  description?: React.ReactNode;
  help?: React.ReactNode;
  aside?: React.ReactNode;
  defaultOpen?: boolean;
  collapsible?: boolean;
  sticky?: boolean;
  className?: string;
  children: React.ReactNode;
}> = ({ anchors, defaultOpen = false, collapsible = true, ...section }) => {
  const problems = useSectionProblems(anchors);
  const [open, setOpen] = useRevealOpen(anchors, defaultOpen);
  return <FormSection {...section} collapsible={collapsible} open={!collapsible || open} onOpenChange={setOpen} problems={problems} />;
};

/**
 * A `Field` for one config path: a `FieldAnchor` on `path` (so a problem there
 * can focus it) with that path's first error and first warning shown under the
 * control. The other props are `Field`'s.
 */
export const ConfigField: React.FC<{
  path: string;
  label: React.ReactNode;
  help?: React.ReactNode;
  hint?: React.ReactNode;
  optional?: boolean;
  defaultNote?: React.ReactNode;
  aside?: React.ReactNode;
  children: React.ReactNode;
}> = ({ path, label, help, hint, optional, defaultNote, aside, children }) => {
  const { error, warning } = useFieldMessages(path);
  return (
    <FieldAnchor field={path}>
      <Field
        label={label}
        help={help}
        hint={hint}
        optional={optional}
        defaultNote={defaultNote}
        aside={aside}
        error={error}
        warning={warning}
      >
        {children}
      </Field>
    </FieldAnchor>
  );
};
