/**
 * Run now (workflows spec §6.3, §7.2): an optional JSON input — prefilled with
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
import { WorkflowSheet } from "./phone/WorkflowSheet";
import { Popover } from "./ui/Popover";
import { SmallButton } from "./ui/controls";

export type RunNowResult =
  | { ok: true; runId: string | null; skipped?: "overlap" | "missed"; /** Why, in the daemon's words (a previous run waits on a gate). */ skipDetail?: string }
  /** `inputErrors`: the daemon refused the input against the declared inputs (the typed form shows them beside their fields). */
  | { ok: false; error: string; inputErrors?: WorkflowInputError[] };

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
    <SmallButton
      variant="solid"
      icon={busy ? <Loader2 size={12} aria-hidden className="motion-safe:animate-spin" /> : <Play size={12} aria-hidden />}
      onClick={() => void run(false)}
      disabled={busy}
      className={cn(phone ? "h-11 flex-1 text-[14px]" : "coarse:h-10 coarse:px-3.5")}
    >
      {busy ? "Starting…" : "Run"}
    </SmallButton>
  );

  const fields = (
    <>
      <textarea
        value={text}
        onChange={(event) => {
          setText(event.target.value);
          setError(null);
        }}
        onKeyDown={(event) => {
          if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
            event.preventDefault();
            void run(false);
          }
        }}
        rows={6}
        spellCheck={false}
        autoCapitalize="off"
        autoCorrect="off"
        autoFocus={!phone}
        aria-label="Run input as JSON"
        aria-invalid={error ? true : undefined}
        placeholder={'{ "ticket": "PROJ-123" }'}
        className={cn(
          "w-full resize-y rounded-md border bg-neutral-950/60 px-2.5 py-2 font-mono leading-5 text-neutral-100 placeholder:text-neutral-600 focus:outline-none",
          phone ? "min-h-32 text-[16px]" : "text-[12px] coarse:text-[16px]",
          error ? "border-danger/60" : "border-neutral-800 focus:border-neutral-600"
        )}
      />
      {error ? (
        <p role="alert" className="text-[11px] leading-4 text-danger [overflow-wrap:anywhere]">
          {error}
        </p>
      ) : null}
      {blockingErrors > 0 ? (
        <p className="flex items-start gap-1.5 text-[11px] leading-4 text-warn">
          <AlertTriangle size={12} aria-hidden className="mt-0.5 shrink-0" />
          <span className="min-w-0">
            {blockingErrors === 1 ? "1 problem" : `${blockingErrors} problems`} may stop the run — see the red badges.
          </span>
        </p>
      ) : null}
      {skipped ? (
        <div role="status" className="rounded-lg border border-warn/40 bg-warn-soft/20 px-2.5 py-2 text-[11.5px] leading-4 text-warn [overflow-wrap:anywhere]">
          {skipped.detail ? `This run was skipped: ${skipped.detail}.` : "It is already running, so this run was skipped (overlap: skip)."}
          <div className="mt-2">
            <SmallButton onClick={() => void run(true)} disabled={busy} className={cn(phone ? "h-10 px-3 text-[13px]" : "coarse:h-10")}>
              Run anyway
            </SmallButton>
          </div>
        </div>
      ) : null}
    </>
  );

  const intro = (
    <p className={cn("text-neutral-500", phone ? "text-[13px] leading-5" : "text-[11.5px] leading-4")}>
      Optional input, read as <code className="text-neutral-400">{"{{ trigger.input }}"}</code>. Runs even while the workflow is disabled.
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
          <div className="text-[13px] font-medium text-neutral-100">Run now</div>
          {intro}
        </div>
        {fields}
        <div className="flex items-center justify-between gap-2">
          <span className="text-[10.5px] text-neutral-600 coarse:invisible">⌘/Ctrl Enter</span>
          {runButton}
        </div>
      </div>
    </Popover>
  );
};
