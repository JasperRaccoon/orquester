/**
 * The phone's Steps view: the workflow as a vertical
 * outline — the shared `buildStepOutline` — one card per step in the order a
 * run meets them. Branches hang indented under their output's label (on
 * failure, true, false, a case); a block several branches lead to shows once,
 * after them, with "→ joins …" where each branch meets it; blocks no trigger
 * reaches come last.
 *
 * The steps of a chain hang from one line; the "+" on it adds a block there
 * (splicing into the chain). A block that branches names its outputs in its
 * card, each with a "+" of its own. Tap a card to open its settings; ⋯, or a
 * long press, opens the step's menu, which also adds what runs on failure. A
 * whole workflow can be built from here alone.
 *
 * A loop edge is a "↺ back to Fix (max 2, same chat)"
 * row at the foot of its source's card; tapping it opens the loop's settings.
 * Its output offers no "+": an output with a loop leads nowhere else.
 */

import React, { useMemo } from "react";
import { AlertCircle, AlertTriangle, CornerDownRight, IterationCcw, MoreHorizontal, Plus, Settings2, Unplug } from "lucide-react";

import type { Workflow, WorkflowNodeType, WorkflowProblem } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { nodeSummary, type NodeSummaryContext } from "../../../lib/workflows/catalog-ui";
import type { WorkflowTemplateId } from "../../../lib/workflows/templates";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { BlockTile } from "../AddBlockMenu";
import { FirstSteps, offersStarters, Starters } from "../canvas/StartHere";
import { ProblemList } from "../inspector/Inspector";
import { useLongPress } from "../../../hooks/use-long-press";
import { deriveSteps, type OutputRef, type OutputTone, type StepRow } from "./steps-logic";

export interface StepsViewProps {
  workflow: Workflow;
  problems: readonly WorkflowProblem[];
  summaryContext: NodeSummaryContext;
  selectedNodeId: string | null;
  readOnly: boolean;
  onOpenStep: (nodeId: string) => void;
  onAddAfter: (from: OutputRef) => void;
  /** The empty workflow's "Add a trigger" / "Add the first step". */
  onAddFirst: (kind: "trigger" | "step") => void;
  /** A first step picked without the sheet. */
  onPickFirst: (type: WorkflowNodeType) => void;
  /** A starter: its whole graph in place of this one's. */
  onPickStarter: (id: WorkflowTemplateId) => void;
  onStepMenu: (row: StepRow) => void;
  /** A loop row was tapped: open that loop edge's settings. */
  onOpenLoop?: (edgeId: string) => void;
  /** Triggers whose last poll failed, by node id (`triggerErrorsOf`). */
  triggerErrors?: ReadonlyMap<string, string>;
  className?: string;
}

const INDENT = 18;
/** The line a chain hangs from: through the middle of the cards' tiles. */
const SPINE = 28;

export const TONE_CHIP: Record<OutputTone, string> = {
  ok: "text-ok",
  danger: "text-danger",
  info: "text-neutral-200",
  neutral: "text-neutral-300"
};

export const TONE_DOT: Record<OutputTone, string> = {
  ok: "bg-ok",
  danger: "bg-danger",
  info: "bg-neutral-400",
  neutral: "bg-neutral-400"
};

/** How an output's "+" chip reads: what it adds, and where the output leads now. */
export function outputChipLabel(
  output: { handle: string; label: string; connected: boolean; targets: readonly string[] },
  only: boolean
): { text: string; leadsTo: string | null } {
  const leadsTo = output.targets.length === 0 ? null : output.targets.length === 1 ? output.targets[0]! : `${output.targets.length} steps`;
  if (output.handle === "success") return { text: output.connected ? "Insert step" : only ? "Add step" : "Next step", leadsTo: null };
  return { text: output.handle === "error" ? "On failure" : output.label, leadsTo };
}

/** A branch's heading: its output, and whose it is when the row is not right under it. */
export function branchChipText(via: { handle: string; label: string; parentName: string | null }): string {
  if (via.handle === "error") return via.parentName ? `If ${via.parentName} fails` : "On failure";
  if (via.handle === "true" || via.handle === "false") return via.parentName ? `${via.parentName} · ${via.label}` : `If ${via.label}`;
  return via.parentName ? `${via.parentName} · ${via.label}` : via.label;
}

export const StepsView: React.FC<StepsViewProps> = ({
  workflow,
  problems,
  summaryContext,
  selectedNodeId,
  readOnly,
  onOpenStep,
  onAddAfter,
  onAddFirst,
  onPickFirst,
  onPickStarter,
  onStepMenu,
  onOpenLoop,
  triggerErrors,
  className
}) => {
  const model = useMemo(
    () => deriveSteps(workflow, problems, (node) => nodeSummary(node, summaryContext)),
    [workflow, problems, summaryContext]
  );
  // What no step card carries (the workflow's own problems, a connection's): listed above the steps,
  // as the desktop's problems list does — a connection's opens its settings. A loop's problem is
  // already written on its "↺ back to …" row, so it is not repeated here.
  const general = useMemo(() => {
    const onLoopRows = new Set(model.rows.flatMap((row) => row.loops.map((loop) => loop.edgeId)));
    return problems.filter(
      (problem) => !problem.nodeId && problem.severity !== "info" && !(problem.edgeId !== undefined && onLoopRows.has(problem.edgeId))
    );
  }, [problems, model]);
  const generalCard =
    general.length > 0 ? (
      <div role="group" aria-label="Workflow problems" className="mb-3 space-y-1 rounded-xl border border-neutral-800 bg-neutral-900 p-2">
        <div className="px-1.5 pt-0.5 text-xs font-medium text-neutral-400">
          {general.some((problem) => problem.severity === "error") ? "To fix before enabling" : "Worth a look"}
        </div>
        <ProblemList
          problems={general}
          strip={false}
          pickable={(problem) => onOpenLoop !== undefined && workflow.edges.some((edge) => edge.id === problem.edgeId)}
          onPick={(problem) => {
            if (problem.edgeId) onOpenLoop?.(problem.edgeId);
          }}
        />
      </div>
    ) : null;
  const triggerOnly =
    model.hasTrigger &&
    model.rows.filter((row) => row.kind === "node" && !row.unreachable).length === 1 &&
    workflow.edges.length === 0;

  if (model.blockCount === 0) {
    return (
      <div className={cn("mx-auto w-full max-w-2xl px-4 pb-32 pt-6 short:pb-24 short:pt-3", className)}>
        {generalCard}
        <h2 className="text-title font-semibold text-neutral-50">What starts it?</h2>
        <p className="mt-1 text-sm text-pretty text-neutral-400">A trigger starts the workflow: a schedule, a git event, or you, with Run now.</p>
        <Button type="button" disabled={readOnly} onClick={() => onAddFirst("trigger")} className="mt-4 h-11 w-full text-sm coarse:h-11">
          Choose a trigger
        </Button>
        <Button type="button" variant="ghost" disabled={readOnly} onClick={() => onAddFirst("step")} className="mt-1 h-11 w-full text-sm coarse:h-11">
          Start with a step (Run now only)
        </Button>
        {readOnly ? null : <StarterList onPick={onPickStarter} />}
      </div>
    );
  }

  return (
    // Wider than a phone (a tablet, a phone on its side), the outline keeps a readable measure.
    <ol aria-label="Steps" className={cn("mx-auto w-full max-w-2xl px-3 pb-32 pt-3 short:pb-24", className)}>
      {generalCard ? <li>{generalCard}</li> : null}
      {model.rows.map((row, index) => (
        <React.Fragment key={row.key}>
          {row.firstUnreachable ? (
            <li className="px-1 pb-3 pt-3">
              <div className="flex items-center gap-2 text-ui font-medium text-neutral-200">
                <Unplug size={14} aria-hidden className="text-warn" />
                Not connected to a trigger
              </div>
              <p className="mt-0.5 text-xs text-pretty text-neutral-400">
                These never run until a step leads to them. On the step before, use ⋯, then Connect to…
              </p>
            </li>
          ) : null}
          {row.kind === "join-ref" ? (
            <JoinRef row={row} onOpen={onOpenStep} />
          ) : (
            <StepCard
              row={row}
              continued={index + 1 < model.rows.length && continuesAbove(model.rows, index + 1)}
              selected={row.nodeId === selectedNodeId}
              readOnly={readOnly}
              onOpen={onOpenStep}
              // The lone trigger's next step is offered whole, right under it.
              onAddAfter={triggerOnly ? null : onAddAfter}
              onMenu={onStepMenu}
              onOpenLoop={onOpenLoop}
              triggerError={triggerErrors?.get(row.nodeId) ?? null}
            />
          )}
        </React.Fragment>
      ))}
      {triggerOnly && !readOnly ? (
        <li className="animate-rise px-1 pt-2 motion-reduce:animate-none">
          <h2 className="pb-2.5 text-read font-medium text-neutral-50">What happens next?</h2>
          <FirstSteps onPick={onPickFirst} />
          <Button type="button" variant="secondary" onClick={() => onAddFirst("step")} className="mt-2 h-11 w-full text-sm coarse:h-11">
            See every block
          </Button>
          {offersStarters(workflow) ? <StarterList onPick={onPickStarter} /> : null}
        </li>
      ) : null}
    </ol>
  );
};

const StarterList: React.FC<{ onPick: (id: WorkflowTemplateId) => void }> = ({ onPick }) => (
  <>
    <p className="pb-1 pt-6 text-xs font-medium text-neutral-400">Or begin with a whole workflow</p>
    <div className="-mx-2">
      <Starters onPick={onPick} />
    </div>
  </>
);

/** "A, B or C". */
export function listWords(names: readonly string[], conjunction: "and" | "or"): string {
  if (names.length <= 1) return names[0] ?? "";
  return `${names.slice(0, -1).join(", ")} ${conjunction} ${names[names.length - 1]}`;
}

const Guides: React.FC<{ depth: number }> = ({ depth }) => (
  <>
    {Array.from({ length: depth }, (_, index) => (
      <span key={index} aria-hidden className="absolute inset-y-0 w-px bg-neutral-800" style={{ left: index * INDENT + 6 }} />
    ))}
  </>
);

const BranchChip: React.FC<{ via: NonNullable<StepRow["via"]> }> = ({ via }) => (
  <div className="flex items-center gap-2 pb-2 pl-1">
    <span aria-hidden className={cn("h-1.5 w-1.5 shrink-0 rounded-full", TONE_DOT[via.tone])} />
    <span className={cn("min-w-0 truncate text-ui font-medium", TONE_CHIP[via.tone])} title={branchChipText(via)}>
      {branchChipText(via)}
    </span>
  </div>
);

/** The row right above is its parent, on the same level: a chain, joined by the line. */
function continuesAbove(rows: readonly StepRow[], index: number): boolean {
  const row = rows[index]!;
  const above = rows[index - 1];
  return row.via === null && above !== undefined && above.kind === "node" && above.depth === row.depth && row.parentId === above.nodeId;
}

/** Under a plain step: the line to the next one, with the "+" that puts a block between them (or at the end). */
const Connector: React.FC<{ row: StepRow; continued: boolean; output: StepRow["outputs"][number] | undefined; onAdd: ((from: OutputRef) => void) | null }> = ({
  row,
  continued,
  output,
  onAdd
}) => {
  if (!continued && (!output || !onAdd)) return <div className="h-3" />;
  const { text } = output ? outputChipLabel(output, row.outputs.length === 1) : { text: "" };
  return (
    <div className="relative flex h-10 items-center">
      <span aria-hidden className={cn("absolute top-0 w-px bg-neutral-700", continued ? "bottom-0" : "bottom-1/2")} style={{ left: SPINE }} />
      {output && onAdd ? (
        <button
          type="button"
          aria-label={`Add a block after ${row.name}`}
          title={text}
          onClick={() => onAdd({ nodeId: row.nodeId, handle: output.handle })}
          className="group/add relative flex h-10 items-center gap-2 rounded-md pr-3 text-ui font-medium text-neutral-300 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
          style={{ marginLeft: SPINE - 13 }}
        >
          <span
            aria-hidden
            className="flex h-[26px] w-[26px] shrink-0 items-center justify-center rounded-full border border-neutral-700 bg-neutral-950 text-neutral-300 transition-[background-color,border-color,color,transform] duration-150 group-active/add:scale-90 group-active/add:border-accent group-active/add:bg-accent-solid group-active/add:text-accent-ink can-hover:group-hover/add:border-accent can-hover:group-hover/add:bg-accent-solid can-hover:group-hover/add:text-accent-ink motion-reduce:transition-none"
          >
            <Plus size={14} />
          </span>
          {continued ? null : text}
        </button>
      ) : null}
    </div>
  );
};

const StepCard: React.FC<{
  row: StepRow;
  /** The next row is the chain's next step. */
  continued: boolean;
  selected: boolean;
  readOnly: boolean;
  onOpen: (nodeId: string) => void;
  onAddAfter: ((from: OutputRef) => void) | null;
  onMenu: (row: StepRow) => void;
  onOpenLoop?: (edgeId: string) => void;
  triggerError?: string | null;
}> = ({ row, continued, selected, readOnly, onOpen, onAddAfter, onMenu, onOpenLoop, triggerError = null }) => {
  const press = useLongPress(() => onMenu(row));
  // An output with a loop carries nothing else: no "+" for it.
  const addable = row.outputs.filter((output) => !output.loop);
  const branching = row.outputs.some((output) => output.handle !== "success" && output.handle !== "error");
  const chipTitle = (output: StepRow["outputs"][number]): string => {
    const { text, leadsTo } = outputChipLabel(output, false);
    return leadsTo ? `${text} → ${leadsTo}` : text;
  };
  return (
    <li className="relative" style={{ paddingLeft: row.depth * INDENT }} data-step-id={row.nodeId}>
      <Guides depth={row.depth} />
      {row.via ? <BranchChip via={row.via} /> : null}
      <div
        role="button"
        tabIndex={0}
        aria-label={`${row.name} — open its settings`}
        aria-current={selected ? "true" : undefined}
        onClick={() => onOpen(row.nodeId)}
        onKeyDown={(event) => {
          // A button inside the card answers its own keys.
          if (event.target !== event.currentTarget) return;
          if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            onOpen(row.nodeId);
          }
        }}
        {...press}
        className={cn(
          "wf-step group relative select-none overflow-hidden rounded-xl border bg-neutral-900 transition-[border-color,background-color,opacity] duration-150",
          "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent [-webkit-touch-callout:none]",
          selected ? "border-accent" : row.errors > 0 ? "border-danger/50" : "border-neutral-800 active:bg-neutral-800/70 can-hover:hover:border-neutral-700",
          row.disabled && "wf-block-disabled",
          (row.disabled || row.unreachable) && "opacity-60"
        )}
      >
        <div className="flex items-start gap-3 py-2.5 pl-3 pr-1.5">
          <div className="pt-1">
            <BlockTile type={row.type} agent={row.agent} />
          </div>
          <div className="min-w-0 flex-1">
            <div className="flex min-w-0 items-center gap-1.5">
              <span className="min-w-0 truncate text-read font-medium text-neutral-50" title={row.name}>
                {row.name}
              </span>
              {row.disabled ? <Badge>Off</Badge> : null}
              {row.errors > 0 || row.warnings > 0 ? (
                <Badge
                  tone={row.errors > 0 ? "danger" : "warn"}
                  role="img"
                  aria-label={`${row.errors > 0 ? row.errors : row.warnings} ${row.errors > 0 ? "problems" : "warnings"}`}
                  icon={row.errors > 0 ? <AlertCircle size={11} aria-hidden /> : <AlertTriangle size={11} aria-hidden />}
                >
                  {row.errors > 0 ? row.errors : row.warnings}
                </Badge>
              ) : null}
            </div>
            <div className="truncate text-ui text-neutral-400" title={row.summary || undefined}>
              {row.summary || " "}
            </div>
            {triggerError ? (
              <div className="mt-1 line-clamp-2 text-xs text-warn" title={triggerError}>
                Last check failed: {triggerError}
              </div>
            ) : null}
            {row.firstProblem ? (
              <div className={cn("mt-1 line-clamp-2 text-xs [overflow-wrap:anywhere]", row.errors > 0 ? "text-danger" : "text-warn")}>
                {row.firstProblem}
              </div>
            ) : null}
            {row.joinOf.length > 1 ? (
              <div className="mt-1 line-clamp-2 text-xs text-neutral-400">
                {row.failureJoin
                  ? `When ${listWords(row.joinOf, "or")} fails`
                  : `${row.type === "merge" ? "Waits for" : "After"} ${listWords(row.joinOf, row.type === "merge" ? "and" : "or")}`}
              </div>
            ) : null}
          </div>
          <button
            type="button"
            aria-label={`More actions for ${row.name}`}
            onClick={(event) => {
              event.stopPropagation();
              onMenu(row);
            }}
            className="flex h-10 w-10 shrink-0 items-center justify-center rounded-md text-neutral-400 transition-colors active:bg-neutral-800 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
          >
            <MoreHorizontal size={18} aria-hidden />
          </button>
        </div>
        {branching && !readOnly && onAddAfter && addable.length > 0 ? (
          <div className="flex flex-wrap gap-1.5 px-3 pb-3">
            {addable.map((output) => {
              const { text, leadsTo } = outputChipLabel(output, false);
              return (
                <button
                  key={output.handle}
                  type="button"
                  aria-label={`Add a block after ${row.name} · ${output.label}`}
                  title={chipTitle(output)}
                  onClick={(event) => {
                    event.stopPropagation();
                    onAddAfter({ nodeId: row.nodeId, handle: output.handle });
                  }}
                  className="inline-flex h-10 min-w-0 max-w-full items-center gap-1.5 rounded-md bg-neutral-800/70 pl-2.5 pr-3 text-ui font-medium transition-colors active:bg-neutral-700 can-hover:hover:bg-neutral-800 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
                >
                  <Plus size={14} aria-hidden className="shrink-0 text-neutral-400" />
                  {/* A long case label or step name truncates inside its chip; the chip never runs off the card. */}
                  <span className={cn("min-w-0 truncate", TONE_CHIP[output.tone])}>
                    {text}
                    {leadsTo ? <span className="font-normal text-neutral-400"> → {leadsTo}</span> : null}
                  </span>
                </button>
              );
            })}
          </div>
        ) : null}
        {row.loops.length > 0 ? <LoopRows loops={row.loops} onOpen={onOpenLoop} readOnly={readOnly} /> : null}
      </div>
      {branching ? (
        <div className="h-3" />
      ) : (
        <Connector row={row} continued={continued} output={addable.find((output) => output.handle === "success")} onAdd={readOnly ? null : onAddAfter} />
      )}
    </li>
  );
};

/** The loops leaving a step: one row each, opening its settings. */
const LoopRows: React.FC<{ loops: StepRow["loops"]; onOpen?: (edgeId: string) => void; readOnly: boolean }> = ({ loops, onOpen, readOnly }) => (
  <ul aria-label="Loops" className="space-y-1.5 px-3 pb-3">
    {loops.map((loop) => {
      const problem = loop.problem;
      const words = `${loop.handleLabel ? `On ${loop.handleLabel}: ` : ""}${loop.text.replace(/^↺ /, "loops ")}`;
      return (
        <li key={loop.edgeId}>
          <button
            type="button"
            disabled={!onOpen}
            aria-label={`${words}${problem ? `. ${problem.message}` : ""} — ${readOnly ? "show" : "edit"} the loop`}
            onClick={(event) => {
              event.stopPropagation();
              onOpen?.(loop.edgeId);
            }}
            onPointerDown={(event) => event.stopPropagation()}
            className={cn(
              "flex min-h-10 w-full items-center gap-2 rounded-md border border-dashed px-2.5 py-2 text-left text-ui transition-colors",
              "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent active:bg-neutral-800 disabled:pointer-events-none",
              problem?.severity === "error"
                ? "border-danger/50 text-danger"
                : problem
                  ? "border-warn/50 text-warn"
                  : "border-neutral-700 text-neutral-200 can-hover:hover:border-neutral-500"
            )}
          >
            <IterationCcw size={15} aria-hidden className="shrink-0" />
            <span className="min-w-0 flex-1">
              {loop.handleLabel ? <span className="mr-1.5 text-neutral-400">{loop.handleLabel}</span> : null}
              <span className="font-medium [overflow-wrap:anywhere]">{loop.text.replace(/^↺ /, "")}</span>
              {problem ? <span className="mt-0.5 block text-xs [overflow-wrap:anywhere]">{problem.message}</span> : null}
            </span>
            {problem ? (
              problem.severity === "error" ? (
                <AlertCircle size={15} aria-hidden className="shrink-0" />
              ) : (
                <AlertTriangle size={15} aria-hidden className="shrink-0" />
              )
            ) : (
              <Settings2 size={15} aria-hidden className="shrink-0 text-neutral-400" />
            )}
          </button>
        </li>
      );
    })}
  </ul>
);

const JoinRef: React.FC<{ row: StepRow; onOpen: (nodeId: string) => void }> = ({ row, onOpen }) => (
  <li className="relative pb-3" style={{ paddingLeft: row.depth * INDENT }}>
    <Guides depth={row.depth} />
    {row.via ? <BranchChip via={row.via} /> : null}
    <button
      type="button"
      onClick={() => onOpen(row.nodeId)}
      title={`Joins ${row.name}`}
      className="flex min-h-11 w-full items-center gap-2.5 rounded-xl border border-dashed border-neutral-700 px-3.5 text-left text-ui text-neutral-400 transition-colors active:bg-neutral-900 can-hover:hover:border-neutral-600 can-hover:hover:text-neutral-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
    >
      <CornerDownRight size={15} aria-hidden className="shrink-0 text-neutral-500" />
      <span className="min-w-0 truncate">
        Joins <span className="font-medium text-neutral-200">{row.name}</span>
      </span>
    </button>
  </li>
);
