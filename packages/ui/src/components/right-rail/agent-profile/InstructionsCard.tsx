/**
 * The agent's global instruction file as one row at the top of the list —
 * "CLAUDE.md · 42 lines · edited 2h ago" — opening the instructions editor.
 * Its warnings (a Codex override file that shadows it, a dead Grok `GROK.md`)
 * are amber lines under it. In a narrow panel (`compact`) the file icon
 * gives its room to the text.
 */

import React from "react";
import { AlertTriangle, ChevronRight, FileText } from "lucide-react";

import type { ProfileInstructionsInfo } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { railCardClass } from "../primitives";
import { instructionsLine } from "./list.logic";

/**
 * An amber warning line. It wraps rather than truncates: a phone has no tooltip
 * to read the rest in, and the message is the whole point.
 */
export const WarningLine: React.FC<{ message: string; className?: string }> = ({ message, className }) => (
  <span
    className={cn(
      "inline-flex min-w-0 max-w-full items-start gap-1.5 text-xs leading-4 text-warn",
      className
    )}
  >
    <AlertTriangle size={12} aria-hidden className="mt-0.5 shrink-0" />
    <span className="min-w-0 [overflow-wrap:anywhere]">{message}</span>
  </span>
);

export const InstructionsCard: React.FC<{
  info: ProfileInstructionsInfo;
  now: number;
  sheet: boolean;
  /** A narrow panel: no file icon. */
  compact?: boolean;
  onOpen: () => void;
}> = ({ info, now, sheet, compact = false, onOpen }) => {
  const { fileName, detail } = instructionsLine(info, now);
  return (
    <button
      type="button"
      data-instructions-card=""
      title={info.path ? `Edit ${info.path}` : "Edit the instructions"}
      onClick={onOpen}
      className={cn(
        railCardClass(false),
        "group -mx-1 flex w-[calc(100%+0.5rem)] items-center gap-2.5 px-2 text-left active:bg-neutral-800/60",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
        sheet ? "min-h-14 py-2" : "min-h-12 py-1.5"
      )}
    >
      {compact ? null : (
        <span
          aria-hidden
          className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md bg-neutral-800 text-neutral-300"
        >
          <FileText size={15} />
        </span>
      )}
      <span className="min-w-0 flex-1">
        <span title={fileName} className="block truncate text-ui font-medium text-neutral-100">
          {fileName}
          <span className="sr-only">, the agent's instructions</span>
        </span>
        <span title={detail} className="block truncate text-xs text-neutral-400">
          {detail}
        </span>
        {info.warnings.length > 0 ? (
          <span className="mt-1 flex flex-col gap-1">
            {info.warnings.map((warning, index) => (
              <WarningLine key={`${index}:${warning.code}`} message={warning.message} />
            ))}
          </span>
        ) : null}
      </span>
      <ChevronRight
        size={15}
        aria-hidden
        className="shrink-0 text-neutral-600 transition-[color,transform] duration-150 can-hover:group-hover:translate-x-0.5 can-hover:group-hover:text-neutral-300 motion-reduce:transition-none motion-reduce:group-hover:translate-x-0"
      />
    </button>
  );
};
