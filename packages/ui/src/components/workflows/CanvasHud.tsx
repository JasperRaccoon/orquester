/**
 * What floats over the canvas's top-left corner: the workflow's problems, only
 * while it has some. A count that opens the list; each one selects its block,
 * or its connection when it is about one (a loop edge).
 */

import React, { useRef, useState } from "react";
import { AlertCircle, AlertTriangle, ChevronDown, Info } from "lucide-react";

import type { WorkflowProblem } from "@orquester/api";

import { cn } from "../../lib/cn";
import { ProblemList } from "./inspector/Inspector";
import { FOCUS_RING } from "./ui/controls";
import { Popover } from "./ui/Popover";

const count = (value: number, one: string): string => `${value} ${one}${value === 1 ? "" : "s"}`;

export const CanvasHud: React.FC<{
  problems: readonly WorkflowProblem[];
  nodeName: (nodeId: string) => string | undefined;
  onSelectNode: (nodeId: string) => void;
  /** A problem about a connection (a loop edge) selects it, its settings beside the canvas. */
  onSelectEdge?: (edgeId: string) => void;
}> = ({ problems, nodeName, onSelectNode, onSelectEdge }) => {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLButtonElement | null>(null);
  const shown = problems.filter((problem) => problem.severity !== "info" || !problem.nodeId);
  if (shown.length === 0) return null;
  const errors = shown.filter((problem) => problem.severity === "error").length;
  const warnings = shown.filter((problem) => problem.severity === "warning").length;
  const labelled = shown.map((problem) => {
    const name = problem.nodeId ? nodeName(problem.nodeId) : undefined;
    return name && !problem.message.startsWith(`${name}:`) ? { ...problem, message: `${name}: ${problem.message}` } : problem;
  });
  const Icon = errors > 0 ? AlertCircle : warnings > 0 ? AlertTriangle : Info;

  return (
    <div className="pointer-events-none absolute left-3 top-3 z-10 flex animate-fade-in motion-reduce:animate-none">
      <button
        ref={ref}
        type="button"
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
        title={errors > 0 ? "Problems block enabling the workflow" : undefined}
        className={cn(
          "pointer-events-auto inline-flex h-8 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-lg border border-neutral-800 bg-neutral-900 pl-2.5 pr-2 text-xs font-medium text-neutral-100 shadow-md",
          "transition-colors hover:border-neutral-700 hover:bg-neutral-800 coarse:h-10 coarse:pl-3",
          FOCUS_RING
        )}
      >
        <Icon size={14} aria-hidden className={errors > 0 ? "text-danger" : warnings > 0 ? "text-warn" : "text-info"} />
        <span className="tabular-nums">
          {errors > 0 ? count(errors, "problem") : warnings > 0 ? count(warnings, "warning") : count(shown.length, "note")}
        </span>
        <ChevronDown
          size={13}
          aria-hidden
          className={cn("text-neutral-500 transition-transform duration-150 motion-reduce:transition-none", open && "rotate-180")}
        />
      </button>
      <Popover
        open={open}
        anchor={{ element: ref.current }}
        onClose={() => setOpen(false)}
        ignoreOutside={(target) => ref.current?.contains(target) ?? false}
        ariaLabel="Problems"
        className="w-[360px] max-w-[calc(100vw-16px)]"
      >
        <div className="px-3 pt-2.5">
          <div className="text-ui font-medium text-neutral-100">{errors > 0 ? "Fix these to enable it" : "Worth a look"}</div>
          <p className="text-xs text-neutral-400">
            {errors > 0 ? "Pick one to go to it. Your work is saved either way." : "Nothing here stops it from being enabled."}
          </p>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto p-2">
          <ProblemList
            problems={labelled}
            strip={false}
            onPick={(problem) => {
              if (problem.edgeId && onSelectEdge) onSelectEdge(problem.edgeId);
              else if (problem.nodeId) onSelectNode(problem.nodeId);
              setOpen(false);
            }}
          />
        </div>
      </Popover>
    </div>
  );
};
