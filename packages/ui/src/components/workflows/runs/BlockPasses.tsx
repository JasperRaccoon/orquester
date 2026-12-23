/**
 * A block's passes in the run view (spec 2026-11-10 §7.4): a loop ran it
 * again, so the details pane offers one chip per pass (#1, #2, …) — each
 * showing how that pass ended — and picking one shows that pass's status,
 * output, error, report, sessions and decision, and opens its chat. A pass
 * that started from a loop says what the loop brought back (its feedback)
 * and, when it could not continue the previous chat, why it is in a new one.
 */

import React from "react";
import { IterationCcw, MessageSquareWarning } from "lucide-react";

import type { WorkflowBlockRun } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { passChips, passNotes, type PassChip } from "../../../lib/workflows/passes";
import { formatStepDuration } from "../../../lib/workflows/run-view";
import { FOCUS_RING, RunSectionLabel, StatusGlyph } from "./shared";

type ChipNode = Parameters<typeof passChips>[1];

/** One chip per pass; [] (nothing drawn) for a block that ran once. */
export const PassChips: React.FC<{
  /** The block as the run holds it (its latest pass). */
  block: WorkflowBlockRun | undefined;
  node: ChipNode;
  now: number;
  /** The pass shown. */
  selected: number;
  onSelect: (pass: number) => void;
  sheet?: boolean;
  className?: string;
}> = ({ block, node, now, selected, onSelect, sheet = false, className }) => {
  const chips = passChips(block, node, now);
  if (chips.length === 0) return null;
  return (
    <div className={cn("space-y-1.5", className)}>
      <RunSectionLabel>
        Passes <span className="font-normal tabular-nums text-neutral-500">{chips.length}</span>
      </RunSectionLabel>
      <div role="group" aria-label="Passes" className="flex flex-wrap gap-1">
        {chips.map((chip) => (
          <PassChipButton key={chip.pass} chip={chip} selected={chip.pass === selected} onSelect={onSelect} sheet={sheet} />
        ))}
      </div>
    </div>
  );
};

const PassChipButton: React.FC<{ chip: PassChip; selected: boolean; onSelect: (pass: number) => void; sheet: boolean }> = ({
  chip,
  selected,
  onSelect,
  sheet
}) => {
  const duration = formatStepDuration(chip.durationMs);
  return (
    <button
      type="button"
      aria-pressed={selected}
      aria-label={`${chip.description}${duration ? ` · ${duration}` : ""}${chip.latest ? " · the latest pass" : ""}`}
      title={chip.description}
      onClick={() => onSelect(chip.pass)}
      className={cn(
        "inline-flex items-center gap-1.5 rounded-md px-2.5 text-xs font-medium tabular-nums transition-colors duration-150",
        FOCUS_RING,
        sheet ? "h-10 min-w-12 px-3" : "h-7 coarse:h-10",
        selected
          ? "bg-neutral-800 text-neutral-50"
          : "text-neutral-400 can-hover:hover:bg-neutral-800/50 can-hover:hover:text-neutral-200"
      )}
    >
      <StatusGlyph icon={chip.view.icon} size={sheet ? 14 : 12} />
      {chip.label}
      {chip.latest ? <span className="font-normal text-neutral-500">latest</span> : null}
    </button>
  );
};

/** The loop's feedback this pass started with, and why it is in a new chat. Nothing when neither applies. */
export const PassNotes: React.FC<{ block: WorkflowBlockRun | undefined; className?: string }> = ({ block, className }) => {
  const notes = passNotes(block);
  if (!notes.feedback && !notes.sessionNote) return null;
  return (
    <div className={cn("space-y-2", className)}>
      {notes.sessionNote ? (
        <p className="flex items-start gap-2 text-xs leading-5 text-neutral-300">
          <MessageSquareWarning size={13} aria-hidden className="mt-[3px] shrink-0 text-warn" />
          <span className="min-w-0 break-words">{capitalised(notes.sessionNote)}</span>
        </p>
      ) : null}
      {notes.feedback ? (
        <figure className="space-y-1.5">
          <figcaption className="flex items-center gap-1.5 text-xs font-medium text-neutral-400">
            <IterationCcw size={12} aria-hidden />
            Feedback from the loop
          </figcaption>
          <blockquote className="max-h-48 overflow-y-auto whitespace-pre-wrap rounded-lg bg-neutral-900 px-3 py-2 text-ui text-neutral-200 [overflow-wrap:anywhere]">
            {notes.feedback}
          </blockquote>
        </figure>
      ) : null}
    </div>
  );
};

function capitalised(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}
