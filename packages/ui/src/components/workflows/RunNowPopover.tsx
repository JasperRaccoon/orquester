/**
 * Run now: an optional JSON input — prefilled with
 * the manual trigger's example — checked as JSON before it goes, then the run.
 * An overlap skip is not a failure: it says so and offers "Run anyway".
 *
 * On a phone it is a sheet (finger-sized, 16 px text so iOS does not zoom),
 * not a popover pinned to the floating toolbar.
 */

import React, { useEffect, useState } from "react";
import { AlertTriangle, Loader2, Play } from "lucide-react";

import type { WorkflowInputError } from "@orquester/api";

import { cn } from "../../lib/cn";
import type { runWorkflowNow } from "../../lib/workflows/store";
import { Button } from "../ui/button";
import { Kbd } from "../ui/kbd";
import { WorkflowSheet } from "./phone/WorkflowSheet";
import { Popover } from "./ui/Popover";
import { Callout, SmallButton, TextArea } from "./ui/controls";

export type RunNowResult =
  | { ok: true; runId: string | null; skipped?: "overlap" | "missed"; /** Why, in the daemon's words (a previous run waits on a gate). */ skipDetail?: string }
  /** `inputErrors`: the daemon refused the input against the declared inputs (the typed form shows them beside their fields). */
  | { ok: false; error: string; inputErrors?: WorkflowInputError[] };

/** `runWorkflowNow`'s answer, as the Run now forms take it. */
export function toRunNowResult(result: Awaited<ReturnType<typeof runWorkflowNow>>): RunNowResult {
  if (!result.ok) return { ok: false, error: result.error, ...(result.inputErrors ? { inputErrors: result.inputErrors } : {}) };
  const { runId, skipped, skipDetail } = result.value;
  const detail = typeof skipDetail === "string" ? skipDetail.trim() : "";
  return { ok: true, runId, ...(skipped ? { skipped } : {}), ...(detail ? { skipDetail: detail } : {}) };
}

/** What both Run now forms say of a run: problems that may stop it, and an overlap skip with "Run anyway". */
export const RunNotices: React.FC<{
  blockingErrors: number;
  skipped: { detail?: string } | null;
  busy: boolean;
  phone: boolean;
  onRunAnyway: () => void;
}> = ({ blockingErrors, skipped, busy, phone, onRunAnyway }) => (
  <>
    {blockingErrors > 0 ? (
      <p className="flex items-start gap-1.5 text-xs text-warn">
        <AlertTriangle size={13} aria-hidden className="mt-0.5 shrink-0" />
        <span className="min-w-0">
          {blockingErrors === 1 ? "1 problem" : `${blockingErrors} problems`} may stop the run: see the red badges.
        </span>
      </p>
    ) : null}
    {skipped ? (
      <div role="status">
        <Callout
          tone="warn"
          action={
            <SmallButton onClick={onRunAnyway} disabled={busy} className={cn(phone ? "h-10 px-3" : "coarse:h-10")}>
              Run anyway
            </SmallButton>
          }
        >
          {skipped.detail ? `This run was skipped: ${skipped.detail}.` : "It is already running, so this run was skipped (overlap: skip)."}
        </Callout>
      </div>
    ) : null}
  </>
);

export interface RunNowPopoverProps {
  open: boolean;
  anchor: HTMLElement | null;
  onClose: () => void;
  /** The manual trigger's example input, if any. */
  example: string;
  /** Errors the daemon will refuse the run for (validation). */
  blockingErrors: number;
  onRun: (input: unknown, options: { force: boolean }) => Promise<RunNowResult>;
  /** A phone's sheet instead of the anchored popover. */
  phone?: boolean;
}

export const RunNowPopover: React.FC<RunNowPopoverProps> = ({ open, anchor, onClose, example, blockingErrors, onRun, phone = false }) => {
  const [text, setText] = useState(example);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [skipped, setSkipped] = useState<{ detail?: string } | null>(null);

  useEffect(() => {
    if (!open) return;
    setText(example);
    setError(null);
    setSkipped(null);
  }, [open, example]);

  const parse = (): { ok: true; value: unknown } | { ok: false } => {
    if (text.trim() === "") return { ok: true, value: undefined };
    try {
      return { ok: true, value: JSON.parse(text) };
    } catch (reason) {
      setError(`Not valid JSON: ${reason instanceof Error ? reason.message : String(reason)}`);
      return { ok: false };
    }
  };

  const run = async (force: boolean): Promise<void> => {
    const parsed = parse();
    if (!parsed.ok) return;
    setBusy(true);
    setError(null);
    const result = await onRun(parsed.value, { force });
    setBusy(false);
    if (!result.ok) setError(result.error);
    else if (result.skipped === "overlap") setSkipped(result.skipDetail ? { detail: result.skipDetail } : {});
    else onClose();
  };

  const runButton = (
    <Button type="button" onClick={() => void run(false)} disabled={busy} className={cn(phone && "h-11 flex-1 text-sm coarse:h-11")}>
      {busy ? <Loader2 size={13} aria-hidden className="motion-safe:animate-spin" /> : <Play size={13} aria-hidden className="fill-current" />}
      {busy ? "Starting…" : "Run"}
    </Button>
  );

  const fields = (
    <>
      <TextArea
        value={text}
        onValue={(next) => {
          setText(next);
          setError(null);
        }}
        mono
        invalid={error !== null}
        onKeyDown={(event) => {
          if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
            event.preventDefault();
            void run(false);
          }
        }}
        rows={6}
        autoCapitalize="off"
        autoCorrect="off"
        autoFocus={!phone}
        aria-label="Run input as JSON"
        aria-invalid={error ? true : undefined}
        placeholder={'{ "ticket": "PROJ-123" }'}
        className={cn(phone && "min-h-32 text-base")}
      />
      {error ? (
        <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">
          {error}
        </p>
      ) : null}
      <RunNotices blockingErrors={blockingErrors} skipped={skipped} busy={busy} phone={phone} onRunAnyway={() => void run(true)} />
    </>
  );

  const intro = (
    <p className={cn("text-neutral-400", phone ? "text-ui" : "text-xs")}>
      Optional input, read as <code className="font-mono text-neutral-200">{"{{ trigger.input }}"}</code>. It runs even while the workflow is off.
    </p>
  );

  if (phone) {
    return (
      <WorkflowSheet open={open} onClose={onClose} label="Run now" title="Run now" footer={<div className="flex gap-2">{runButton}</div>}>
        <div className="space-y-3 px-4 pb-4 pt-1">
          {intro}
          {fields}
        </div>
      </WorkflowSheet>
    );
  }

  return (
    <Popover
      open={open}
      anchor={{ element: anchor }}
      onClose={onClose}
      align="end"
      ariaLabel="Run now"
      className="w-[340px] max-w-[calc(100vw-16px)]"
    >
      <div className="min-h-0 space-y-3 overflow-y-auto p-3">
        <div>
          <div className="pb-0.5 text-sm font-medium text-neutral-50">Run now</div>
          {intro}
        </div>
        {fields}
        <div className="flex items-center justify-end gap-2.5">
          <Kbd>⌘/Ctrl Enter</Kbd>
          {runButton}
        </div>
      </div>
    </Popover>
  );
};
