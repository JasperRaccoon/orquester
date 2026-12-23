/**
 * A run as a vertical timeline of its steps (spec §7.4): each step's live
 * state, its type, the agent's account and hop count, and its duration
 * (ticking while it runs). A quiet step is one line; one that works, waits or
 * failed says so under its name — a failed script with the last lines it
 * wrote. Branches are indented under their handle ("on failure", "on true"),
 * a join comes once after its branches. Where there is room, each step also
 * draws when it ran and for how long on the run's own time span, so what took
 * the time shows at a glance. Tap a step to open it; a step a loop ran again
 * lists its passes (#1, #2, …; spec 2026-11-10 §7.4), each opening the step
 * on that pass.
 */

import React, { useMemo } from "react";
import { CornerDownRight, Pin, Repeat2 } from "lucide-react";
import { isRunActive, type WorkflowBlockRun, type WorkflowNode } from "@orquester/api";

import type { WorkflowRunEntry } from "../../../lib/workflows/store";
import { cn } from "../../../lib/cn";
import { accentClass, blockAgent } from "../../../lib/workflows/catalog-ui";
import { passChips, type PassChip } from "../../../lib/workflows/passes";
import {
  blockErrorKindLabel,
  blockTypeLabel,
  formatStepDuration,
  isBlockLive,
  runTimeline,
  type TimelineItem
} from "../../../lib/workflows/run-view";
import { RailNotice } from "../../right-rail/primitives";
import { Badge } from "../../ui/badge";
import { SkeletonRows } from "../../ui/skeleton";
import { blockGlyph } from "../AddBlockMenu";
import { FOCUS_RING, StatusGlyph, type RunsVariant } from "./shared";

export interface RunTimelineProps {
  /** The run as the store holds it (`useWorkflowRun`): its frozen definition and live blocks. */
  entry: WorkflowRunEntry;
  now: number;
  selectedNodeId: string | null;
  /** Open a step — on one of its passes, when a pass chip was tapped. */
  onSelectBlock: (nodeId: string, pass?: number) => void;
  variant?: RunsVariant;
  className?: string;
}

/** The run's own span, which every step's bar is placed on. */
interface Span {
  start: number;
  length: number;
}

/** What a run view leaves out of the outline: the triggers that did not start this run, and "continues at X" right above X. */
function visibleTimeline(items: readonly TimelineItem[]): TimelineItem[] {
  const kept: TimelineItem[] = [];
  /** The depth of a dropped trigger: the joins hanging from it go with it. */
  let dropped: number | null = null;
  for (const item of items) {
    if (dropped !== null && item.kind === "join-ref" && item.depth >= dropped) continue;
    dropped = null;
    if (item.kind === "step" && item.isTrigger && item.status === "skipped" && !item.disabled) {
      dropped = item.depth;
      continue;
    }
    kept.push(item);
  }
  return kept.filter((item, index) => {
    const next = kept[index + 1];
    return !(item.kind === "join-ref" && !item.branchLabel && next?.kind === "step" && next.nodeId === item.nodeId);
  });
}

/** The last lines a failed script wrote (its errors, else its output): the cause is usually there. */
function failureTail(block: WorkflowBlockRun | undefined): string | null {
  if (!block || block.status !== "failed" || typeof block.output !== "object" || block.output === null) return null;
  const output = block.output as { stderr?: unknown; stdout?: unknown };
  for (const stream of [output.stderr, output.stdout]) {
    if (typeof stream !== "string" || stream.trim().length === 0) continue;
    return stream
      .trimEnd()
      .split("\n")
      .filter((line) => line.trim().length > 0)
      .slice(-3)
      .join("\n");
  }
  return null;
}

export const RunTimeline: React.FC<RunTimelineProps> = ({
  entry,
  now,
  selectedNodeId,
  onSelectBlock,
  variant = "docked",
  className
}) => {
  const sheet = variant === "sheet";
  const definition = entry.detail?.definition ?? null;
  const items = useMemo(
    () =>
      definition
        ? visibleTimeline(
            runTimeline(
              {
                status: entry.summary.status,
                blocks: entry.blocks,
                takenEdges: entry.takenEdges,
                deadEdges: entry.deadEdges
              },
              definition,
              now
            )
          )
        : [],
    [definition, entry.summary.status, entry.blocks, entry.takenEdges, entry.deadEdges, now]
  );
  const passes = useMemo(() => {
    const map = new Map<string, PassChip[]>();
    if (!definition) return map;
    for (const node of definition.nodes) {
      const chips = passChips(entry.blocks[node.id], node, now);
      if (chips.length > 0) map.set(node.id, chips);
    }
    return map;
  }, [definition, entry.blocks, now]);
  const span = useMemo<Span | null>(() => {
    const { startedAt, endedAt, status } = entry.summary;
    const start = startedAt ? Date.parse(startedAt) : Number.NaN;
    const end = isRunActive(status) ? now : endedAt ? Date.parse(endedAt) : Number.NaN;
    return end > start ? { start, length: end - start } : null;
  }, [entry.summary, now]);

  if (!definition) {
    return (
      <div className={cn("p-3", className)}>
        {entry.error ? <RailNotice>{entry.error}</RailNotice> : <SkeletonRows rows={4} label="Loading the run" />}
      </div>
    );
  }

  return (
    <ol aria-label="Steps" className={cn("[container-type:inline-size]", sheet ? "px-2" : "px-2 pb-2", className)}>
      {items.map((item, index) => (
        <TimelineRow
          key={item.key}
          item={item}
          block={item.kind === "step" ? entry.blocks[item.nodeId] : undefined}
          node={definition.nodes.find((candidate) => candidate.id === item.nodeId)}
          span={span}
          now={now}
          last={index === items.length - 1}
          sheet={sheet}
          selected={item.kind === "step" && item.nodeId === selectedNodeId}
          onSelect={onSelectBlock}
          passes={item.kind === "step" ? (passes.get(item.nodeId) ?? null) : null}
        />
      ))}
    </ol>
  );
};

const INDENT = 18;

const TimelineRow: React.FC<{
  item: TimelineItem;
  block: WorkflowBlockRun | undefined;
  node: WorkflowNode | undefined;
  span: Span | null;
  now: number;
  last: boolean;
  sheet: boolean;
  selected: boolean;
  onSelect: (nodeId: string, pass?: number) => void;
  passes: PassChip[] | null;
}> = ({ item, block, node, span, now, last, sheet, selected, onSelect, passes }) => {
  const indent = item.depth * INDENT;
  if (item.kind === "join-ref") {
    return (
      <li style={{ paddingLeft: indent }}>
        {item.branchLabel ? <BranchLabel label={item.branchLabel} /> : null}
        <button
          type="button"
          onClick={() => onSelect(item.nodeId)}
          className={cn(
            "flex w-full items-center gap-2.5 rounded-md px-2 text-left text-xs text-neutral-500 transition-colors duration-150 can-hover:hover:bg-neutral-800/50 can-hover:hover:text-neutral-300",
            FOCUS_RING,
            sheet ? "min-h-10" : "min-h-7 coarse:min-h-10"
          )}
        >
          <CornerDownRight size={14} aria-hidden className="shrink-0" />
          <span className="truncate">Continues at {item.name}</span>
        </button>
      </li>
    );
  }

  const muted = item.status === "skipped" || item.status === "pending" || (item.status === "cancelled" && item.attempt === 0);
  const asks = item.status === "waiting" && (item.type === "gate" || block?.gateId !== undefined);
  const duration = formatStepDuration(item.durationMs);
  const latestPass = passes?.find((chip) => chip.latest);
  const facts = [
    ...(item.account ? [item.account] : []),
    ...(latestPass ? [`pass ${latestPass.pass}`] : []),
    ...(item.attempt > 1 ? [`attempt ${item.attempt}`] : []),
    ...(item.finishedOn && item.status !== "failed" ? [`went to ${item.finishedOn}`] : [])
  ];
  const tail = failureTail(block);
  // "Not reached" on every step after a failure says nothing the grey does not.
  const skippedReason = item.status === "skipped" && !item.notReached ? item.skippedReason : undefined;

  return (
    <li className="relative" style={{ paddingLeft: indent }}>
      {item.branchLabel ? <BranchLabel label={item.branchLabel} /> : null}
      <div className="relative">
        {/* The rail: from this step's glyph down to the next one's. */}
        {!last ? (
          <span
            aria-hidden
            className={cn(
              "absolute left-[15px] w-px",
              sheet ? "-bottom-2.5 top-8" : "-bottom-1.5 top-[1.625rem] coarse:-bottom-2.5 coarse:top-8",
              muted ? "bg-neutral-800" : "bg-neutral-700"
            )}
          />
        ) : null}
        <button
          type="button"
          aria-current={selected ? "step" : undefined}
          onClick={() => onSelect(item.nodeId)}
          title={item.view.label}
          className={cn(
            "flex w-full min-w-0 items-start gap-2.5 rounded-md px-2 text-left transition-colors duration-150",
            FOCUS_RING,
            "focus-visible:ring-inset",
            sheet ? "min-h-11 py-3" : "py-1.5 coarse:min-h-11 coarse:py-3",
            selected ? "bg-neutral-800" : "can-hover:hover:bg-neutral-800/50 active:bg-neutral-800/70"
          )}
        >
          <span className="flex h-5 w-4 shrink-0 items-center justify-center">
            <StatusGlyph icon={item.view.icon} size={15} asks={asks} className={cn(muted && "opacity-60")} />
          </span>
          <span className="min-w-0 flex-1">
            <span className="flex min-w-0 items-center gap-2">
              {/* The block as it looks on the canvas: its glyph in its colour. */}
              <span title={blockTypeLabel(item.type)} className={cn("shrink-0 text-[rgb(var(--wf-accent))]", accentClass(item.type), muted && "opacity-50")}>
                {blockGlyph(item.type, node ? blockAgent(node) : undefined, 14)}
                <span className="sr-only">{blockTypeLabel(item.type)}</span>
              </span>
              <span className="flex min-w-0 flex-1 items-baseline gap-2">
                <span
                  className={cn(
                    "min-w-0 truncate text-ui font-medium",
                    muted ? "text-neutral-500" : "text-neutral-100",
                    item.disabled && "line-through decoration-neutral-600"
                  )}
                >
                  {item.name}
                </span>
                {/* Gives way first: the name is what tells steps apart. */}
                <span className={cn("min-w-0 shrink-[99] truncate text-xs", muted ? "text-neutral-600" : "text-neutral-500")}>
                  {facts.join(" · ")}
                </span>
              </span>
              {item.hopCount > 0 ? (
                <Badge title={item.hopsSummary} icon={<Repeat2 size={10} aria-hidden />}>
                  {item.hopCount === 1 ? "1 hop" : `${item.hopCount} hops`}
                </Badge>
              ) : null}
              {item.pinned ? (
                <span title="Pinned output (test run)" className="shrink-0 text-neutral-500">
                  <Pin size={11} aria-hidden />
                  <span className="sr-only">Pinned output</span>
                </span>
              ) : null}
              {span ? <StepBar block={block} span={span} now={now} asks={asks} /> : null}
              <span
                className={cn(
                  "min-w-10 shrink-0 text-right text-xs tabular-nums [@container(min-width:26rem)]:w-14",
                  item.view.live ? "text-neutral-200" : "text-neutral-500"
                )}
              >
                {duration || (item.view.live ? item.view.label : "")}
              </span>
            </span>
            {item.liveLine ? (
              <span className={cn("block truncate text-xs", asks ? "text-warn" : "text-neutral-300")}>{item.liveLine}</span>
            ) : null}
            {item.reportSummary ? (
              <span className="block truncate text-xs text-neutral-400" title={item.reportSummary}>
                {item.reportSummary}
              </span>
            ) : null}
            {/* A script's own last lines say more than "exited with code 3". */}
            {item.error && !(tail && item.errorKind === "exit_code") ? (
              <span className="line-clamp-2 text-xs text-danger [overflow-wrap:anywhere]">
                {item.errorKind && item.errorKind !== "exit_code" ? `${blockErrorKindLabel(item.errorKind)}: ` : null}
                {item.error}
              </span>
            ) : null}
            {tail ? (
              <span className="mt-1.5 line-clamp-4 whitespace-pre-wrap rounded-md bg-neutral-900 px-2.5 py-1.5 font-mono text-xs text-neutral-300 [overflow-wrap:anywhere]">
                {tail}
              </span>
            ) : null}
            {skippedReason ? <span className="block truncate text-xs text-neutral-500">{skippedReason}</span> : null}
          </span>
        </button>
        {passes ? <TimelinePasses name={item.name} nodeId={item.nodeId} passes={passes} sheet={sheet} onSelect={onSelect} /> : null}
      </div>
    </li>
  );
};

/** When the step ran on the run's span, one bar per pass. Only where the list is wide enough; the duration beside it says it in words. */
const StepBar: React.FC<{ block: WorkflowBlockRun | undefined; span: Span; now: number; asks: boolean }> = ({
  block,
  span,
  now,
  asks
}) => {
  const bars: { key: number; left: number; width: number; tone: string }[] = [];
  for (const pass of block ? [...(block.passes ?? []), block] : []) {
    const start = pass.startedAt ? Date.parse(pass.startedAt) : Number.NaN;
    const live = isBlockLive(pass.status);
    const end = live ? now : pass.endedAt ? Date.parse(pass.endedAt) : Number.NaN;
    if (!(end >= start)) continue;
    const left = Math.min(100, Math.max(0, ((start - span.start) / span.length) * 100));
    bars.push({
      key: start,
      left,
      width: Math.min(100 - left, ((end - start) / span.length) * 100),
      tone:
        pass.status === "running"
          ? "bg-accent-solid"
          : pass.status === "failed"
            ? "bg-danger-500"
            : asks && live
              ? "bg-warn"
              : "bg-neutral-500"
    });
  }
  return (
    <span
      aria-hidden
      className="relative hidden h-1 w-1/3 max-w-72 shrink-0 rounded-full bg-neutral-800/70 [@container(min-width:26rem)]:block"
    >
      {bars.map((bar) => (
        <span
          key={bar.key}
          className={cn(
            "absolute inset-y-0 min-w-1 rounded-full transition-[left,width] duration-300 ease-out motion-reduce:transition-none",
            bar.tone
          )}
          // A step at the very end keeps its (minimum) width inside the track.
          style={{ left: `min(${bar.left}%, calc(100% - 0.25rem))`, width: `${bar.width}%` }}
        />
      ))}
    </span>
  );
};

/** A step's passes, oldest first: each opens the step on that pass. */
const TimelinePasses: React.FC<{
  name: string;
  nodeId: string;
  passes: PassChip[];
  sheet: boolean;
  onSelect: (nodeId: string, pass?: number) => void;
}> = ({ name, nodeId, passes, sheet, onSelect }) => (
  <div role="group" aria-label={`${name} — passes`} className="flex flex-wrap gap-1 pb-1.5 pl-[2.125rem] pr-2">
    {passes.map((chip) => (
      <button
        key={chip.pass}
        type="button"
        aria-label={`Open ${name} on ${chip.description}${chip.latest ? ", the latest pass" : ""}`}
        title={chip.description}
        onClick={() => onSelect(nodeId, chip.pass)}
        className={cn(
          "inline-flex items-center gap-1.5 rounded-md bg-neutral-800/50 px-2 text-xs tabular-nums text-neutral-300 transition-colors duration-150 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100",
          FOCUS_RING,
          sheet ? "h-10 min-w-12 px-3" : "h-6 coarse:h-10 coarse:px-3"
        )}
      >
        <StatusGlyph icon={chip.view.icon} size={12} />
        {chip.label}
      </button>
    ))}
  </div>
);

const BranchLabel: React.FC<{ label: string }> = ({ label }) => (
  <div className="px-2 pb-0.5 pt-2 text-xs text-neutral-500">
    On <span className="text-neutral-300">{label}</span>
  </div>
);
