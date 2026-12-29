/**
 * One block of a run, in detail (the inspector in Runs mode, a
 * step's sheet on a phone): its state, timing and attempts; why it failed,
 * before anything else; for an agent the
 * account decision (the pick and every skip with its reason), the hops
 * ("claude/a → usage limit (resets 22:40) → claude/b → finished"), "Working ·
 * 12m" with the latest activity line and **Open session**; a Wait block's
 * "waiting until …"; a sub-workflow's child run; then the raw data, one tab
 * at a time — **Input | Output | Logs**: a JSON tree each ("Load full output"
 * when the run carries only a preview), the live log for code and shell
 * blocks.
 *
 * A block a loop ran again shows its passes as chips;
 * everything below them is the picked pass (`BlockPasses`).
 */

import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowUpRight, Loader2, MessageSquare, PencilRuler, TriangleAlert } from "lucide-react";

import type { AgentHop, WorkflowBlockRun, WorkflowNode } from "@orquester/api";

import { getRegistryIcon } from "../../../icons";
import { cn } from "../../../lib/cn";
import { errorText } from "../../../lib/error-text";
import { blockAgent } from "../../../lib/workflows/catalog-ui";
import {
  accountText,
  agentLiveLine,
  blockElapsedMs,
  blockErrorKindHint,
  blockErrorKindLabel,
  blockInput,
  blockReportView,
  blockSkipReason,
  blockStatusView,
  blockTypeLabel,
  formatClock,
  finishedHandleText,
  formatStepDuration,
  hopReasonText,
  hopsText,
  hopViaText,
  selectionText,
  skipText,
  waitLine
} from "../../../lib/workflows/run-view";
import { blockAtPass, latestPassOf, shownPass } from "../../../lib/workflows/passes";
import type { WorkflowRunEntry } from "../../../lib/workflows/store";
import { DisclosureChevron, DisclosurePanel } from "../../agent-chat/primitives";
import { ActivityPulse } from "../../ui/activity-pulse";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { Glide } from "../../ui/glide";
import { IconButton } from "../../ui/icon-button";
import { SkeletonRows } from "../../ui/skeleton";
import { BlockTile } from "../AddBlockMenu";
import { PassChips, PassNotes } from "./BlockPasses";
import { GateRunSection } from "../gates/GateDecision";
import { JsonTree } from "./JsonTree";
import { LogViewer } from "./LogViewer";
import { focusWorkflowSession, type OpenSessionResult } from "./open-run";
import {
  FOCUS_RING,
  RunSectionLabel,
  StatusGlyph,
  statusText,
  type RunsVariant,
  type WorkflowRunsApi
} from "./shared";

export type BlockDetailsTab = "input" | "output" | "logs";

const TAB_LABEL: Record<BlockDetailsTab, string> = { input: "Input", output: "Output", logs: "Logs" };

interface BlockRunDetailsProps {
  api: WorkflowRunsApi;
  /** The run as the store holds it (`useWorkflowRun`). */
  entry: WorkflowRunEntry;
  nodeId: string;
  now: number;
  variant?: RunsVariant;
  /** Focus an agent block's chat tab; says whether it was still open. Default: `focusWorkflowSession`. */
  onOpenSession?: (sessionId: string) => OpenSessionResult;
  /** Open a sub-workflow block's child run. */
  onOpenRun?: (runId: string) => void;
  /** Open this block in the editor (the workflow as it is now, not as it ran). */
  onEdit?: () => void;
  /** The tab to start on (else chosen by the block's state). */
  initialTab?: BlockDetailsTab;
  /** The pass to show first (a loop ran the block again); else the latest, following new passes. */
  initialPass?: number;
  /** Changes each time the user opens the block, which shows `initialPass` (or the latest) again. */
  opened?: number;
  className?: string;
}

type FullOutput =
  | { status: "idle" }
  | { status: "loading" }
  | { status: "loaded"; value: unknown }
  | { status: "error"; error: string };

/** The tab a block opens on: its log while it writes one (or when that says why it failed), else its output. */
function defaultBlockTab(
  block: WorkflowBlockRun | undefined,
  type: WorkflowNode["type"] | undefined
): BlockDetailsTab {
  const logs = type === "code" || type === "shell";
  if (!block) return "input";
  if (block.status === "failed" && logs) return "logs";
  if (logs && (block.status === "running" || block.status === "queued")) return "logs";
  if (block.status === "pending" || block.status === "queued" || block.status === "skipped") return "input";
  return "output";
}

export const BlockRunDetails: React.FC<BlockRunDetailsProps> = ({
  api,
  entry,
  nodeId,
  now,
  variant = "docked",
  onOpenSession = focusWorkflowSession,
  onOpenRun,
  onEdit,
  initialTab,
  initialPass,
  opened,
  className
}) => {
  const sheet = variant === "sheet";
  const runId = entry.summary.id;
  const definition = entry.detail?.definition ?? null;
  const node = definition?.nodes.find((candidate) => candidate.id === nodeId);
  // The latest pass, as the run holds it; `block` below is the pass shown (null: follow the latest).
  const latest = entry.blocks[nodeId];
  const [pickedPass, setPickedPass] = useState<number | null>(initialPass ?? null);
  useEffect(() => setPickedPass(initialPass ?? null), [runId, nodeId, initialPass, opened]);
  const passShown = shownPass(latest, pickedPass);
  const block = blockAtPass(latest, pickedPass === null ? null : passShown);
  const earlierPass = block !== latest;
  const type = node?.type ?? block?.type;
  const name = block?.name || node?.name || nodeId;
  const logs = type === "code" || type === "shell";
  const runOver = entry.summary.status !== "queued" && entry.summary.status !== "running";

  const [tab, setTab] = useState<BlockDetailsTab>(() => initialTab ?? defaultBlockTab(latest, type));
  const [full, setFull] = useState<FullOutput>({ status: "idle" });
  const [sessionNote, setSessionNote] = useState<string | null>(null);

  // A retried block's new attempt (or another pass) has another output: a whole one loaded or on its way is stale.
  const attempt = block?.attempt ?? 0;
  const fullRequest = useRef(0);
  useEffect(() => {
    fullRequest.current += 1;
    setFull({ status: "idle" });
  }, [api, runId, nodeId, attempt, passShown]);

  const loadFull = useCallback(() => {
    const request = ++fullRequest.current;
    const settle = (next: FullOutput): void => {
      if (request === fullRequest.current) setFull(next);
    };
    settle({ status: "loading" });
    api
      .getWorkflowNodeOutput(runId, nodeId)
      .then((response) => settle({ status: "loaded", value: (response as { output?: unknown })?.output }))
      .catch((error: unknown) =>
        settle({ status: "error", error: errorText(error, "The whole output could not be read.") })
      );
  }, [api, runId, nodeId]);

  const input = useMemo(
    () =>
      definition
        ? blockInput(
            {
              status: entry.summary.status,
              blocks: entry.blocks,
              takenEdges: entry.takenEdges,
              triggerPayload: entry.detail?.triggerPayload ?? null
            },
            definition,
            nodeId
          )
        : null,
    [
      definition,
      entry.summary.status,
      entry.blocks,
      entry.takenEdges,
      entry.detail?.triggerPayload,
      nodeId
    ]
  );

  const status = block?.status ?? (runOver ? "skipped" : "pending");
  const view = blockStatusView(status);
  const elapsed = blockElapsedMs(block, now);
  const maxTries = node?.retry?.maxTries;
  const tabs: BlockDetailsTab[] = [
    "input",
    "output",
    ...(logs ? (["logs"] as const) : [])
  ];
  const activeTab = tabs.includes(tab) ? tab : "output";

  // A gate waits for the user (its own, or a loop at its limit); a Wait block only for a time.
  const asks = status === "waiting" && (type === "gate" || block?.gateId !== undefined);
  const meta: string[] = [];
  if (elapsed !== null) meta.push(formatStepDuration(elapsed));
  if (block?.startedAt) meta.push(`started ${formatClock(block.startedAt, now)}`);
  if (latestPassOf(latest) > 1) meta.push(`pass ${passShown} of ${latestPassOf(latest)}`);
  if (block && block.attempt > 0 && (block.attempt > 1 || (maxTries ?? 1) > 1)) {
    meta.push(maxTries ? `attempt ${block.attempt} of ${maxTries}` : `attempt ${block.attempt}`);
  }
  const finishedOn =
    block && (block.status === "succeeded" || block.status === "failed")
      ? finishedHandleText(node, block.handle)
      : null;
  if (finishedOn && block?.status !== "failed") meta.push(`went to ${finishedOn}`);
  if (block?.pinned) meta.push("pinned output");
  const skipReason =
    status === "skipped" && definition
      ? block
        ? blockSkipReason(definition, entry.blocks, nodeId)
        : "not reached before the run ended"
      : null;

  return (
    <section aria-label={`${name} — run details`} className={cn("flex min-h-0 flex-col gap-4 p-4", className)}>
      <div className="flex min-w-0 items-start gap-2.5">
        <span className="mt-0.5 shrink-0">
          {type ? <BlockTile type={type} agent={node ? blockAgent(node) : undefined} /> : null}
        </span>
        <div className="min-w-0 flex-1">
          <h3 className="text-read font-medium text-neutral-50 [overflow-wrap:anywhere]">{name}</h3>
          <p className="flex flex-wrap items-center gap-x-3 text-xs leading-5 tabular-nums text-neutral-400">
            <span className={cn("inline-flex items-center gap-1.5", asks ? "text-warn" : statusText(view))}>
              <StatusGlyph icon={view.icon} size={13} asks={asks} />
              {view.label}
            </span>
            <span>{type ? blockTypeLabel(type) : "Block"}</span>
            {meta.map((fact) => (
              <span key={fact} className="[overflow-wrap:anywhere]">
                {fact}
              </span>
            ))}
          </p>
        </div>
        {onEdit ? (
          <IconButton label="Edit this block" title="Edit this block in the workflow as it is now" onClick={onEdit}>
            <PencilRuler size={15} aria-hidden />
          </IconButton>
        ) : null}
      </div>

      {block?.error ? <BlockFailure error={block.error} name={name} variant={variant} /> : null}

      <PassChips
        block={latest}
        node={node}
        now={now}
        selected={passShown}
        onSelect={(pass) => setPickedPass(pass === latestPassOf(latest) ? null : pass)}
        sheet={sheet}
      />
      <PassNotes block={block} />

      {skipReason ? <p className="text-ui text-neutral-400">Did not run: {skipReason}.</p> : null}

      {/* Agent. */}
      {type === "agent" && block ? (
        <AgentSection
          block={block}
          now={now}
          sheet={sheet}
          sessionNote={sessionNote}
          onOpenSession={(sessionId) => {
            const result = onOpenSession(sessionId);
            setSessionNote(
              result === "closed" ? "This session's tab is closed — its transcript is gone from this client." : null
            );
          }}
        />
      ) : null}

      {/* An agent block's report (outcomes / outputs). */}
      {type === "agent" ? <ReportPanel node={node} block={block} name={name} variant={variant} /> : null}

      {/* Wait. */}
      {type === "wait" && block?.status === "waiting" ? (
        <p className="text-ui tabular-nums text-neutral-200">{waitLine(block, now)}</p>
      ) : null}

      {/* A gate's decision — also a loop-limit gate on any block. */}
      <GateRunSection runId={runId} nodeId={nodeId} definition={definition} loopLimits={entry.loopLimits} now={now} variant={variant} />

      {/* Sub-workflow. */}
      {type === "workflow" && block?.childRunId ? (
        <Button
          type="button"
          size="sm"
          variant="secondary"
          onClick={() => onOpenRun?.(block.childRunId!)}
          disabled={!onOpenRun}
          className={cn("w-fit", sheet && "h-10")}
        >
          <ArrowUpRight size={13} aria-hidden />
          Open child run <span className="font-mono font-normal text-neutral-400">#{block.childRunId.slice(0, 8)}</span>
        </Button>
      ) : null}

      {block?.warnings && block.warnings.length > 0 ? (
        <ul className="space-y-1">
          {block.warnings.map((warning, index) => (
            <li key={index} className="flex items-start gap-2 text-xs leading-5 text-neutral-300">
              <TriangleAlert size={13} aria-hidden className="mt-[3px] shrink-0 text-warn" />
              <span className="min-w-0 break-words">{warning}</span>
            </li>
          ))}
        </ul>
      ) : null}

      {/* Data. */}
      <div className="flex min-h-0 flex-1 flex-col gap-2">
        <div role="tablist" aria-label="Block data" className="relative flex shrink-0 items-center gap-0.5">
          <Glide active={activeTab} />
          {tabs.map((id) => (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={activeTab === id}
              data-glide={activeTab === id ? "" : undefined}
              onClick={() => setTab(id)}
              className={cn(
                "relative shrink-0 rounded-md px-2.5 text-xs font-medium transition-colors duration-150",
                FOCUS_RING,
                sheet ? "h-10 px-3.5 text-ui" : "h-7 coarse:h-10 coarse:px-3.5",
                activeTab === id ? "text-neutral-50" : "text-neutral-400 can-hover:hover:text-neutral-200"
              )}
            >
              {TAB_LABEL[id]}
            </button>
          ))}
        </div>

        <div role="tabpanel" className="flex min-h-0 flex-1 flex-col">
          {activeTab === "input" ? (
            input === null ? (
              <SkeletonRows rows={3} icon={false} label="Loading the run" />
            ) : input.kind === "none" ? (
              <Muted>{runOver ? "No input reached this block." : "Nothing has reached this block yet."}</Muted>
            ) : (
              <>
                {earlierPass ? (
                  <p className="pb-1.5 text-xs text-neutral-500">What the latest pass read; an earlier pass's input is not kept.</p>
                ) : null}
                {input.from.length > 0 ? (
                  <p className="pb-1.5 text-xs text-neutral-500">
                    {input.kind === "merge" ? "Merged from " : "From "}
                    {input.from.map((source) => source.name).join(", ")}
                    {input.truncated ? " · a preview (an upstream output is large)" : ""}
                  </p>
                ) : null}
                <JsonTree
                  value={input.value}
                  rootLabel={input.kind === "trigger" ? "trigger" : "input"}
                  rootPath={input.kind === "trigger" ? "trigger" : "input"}
                  variant={variant}
                />
              </>
            )
          ) : null}

          {activeTab === "output" ? (
            <OutputPanel block={block} name={name} full={full} onLoadFull={earlierPass ? null : loadFull} sheet={sheet} variant={variant} />
          ) : null}

          {activeTab === "logs" && logs ? (
            // The daemon keeps the latest pass's log only:
            // an earlier pass's attempt number would read the latest pass's log.
            earlierPass ? (
              <Muted>Only the latest pass's log is kept.</Muted>
            ) : block && block.attempt > 0 ? (
              <LogViewer
                // Attempts restart with each pass, and every one writes a new log file.
                key={`${passShown}:${block.attempt}`}
                api={api}
                runId={runId}
                nodeId={nodeId}
                blockName={name}
                attempt={block.attempt}
                live={block.status === "running"}
                sizes={block.logs}
                initialStream={block.status === "failed" && (block.logs?.stderrBytes ?? 0) > 0 ? "stderr" : "stdout"}
                variant={variant}
                className="min-h-0 flex-1"
              />
            ) : (
              <Muted>
                {runOver ? "This block never ran, so it wrote no log." : "The log starts when the block runs."}
              </Muted>
            )
          ) : null}
        </div>
      </div>
    </section>
  );
};

/** Why the block failed: its message first, what that kind of failure means, and the raw detail on demand. */
const BlockFailure: React.FC<{ error: NonNullable<WorkflowBlockRun["error"]>; name: string; variant: RunsVariant }> = ({
  error,
  name,
  variant
}) => {
  const [open, setOpen] = useState(false);
  const hint = blockErrorKindHint(error.kind);
  return (
    <div role="group" aria-label="Error" className="space-y-1 rounded-lg bg-danger-soft/25 px-3 py-2.5">
      <p className="text-xs font-medium text-danger">{blockErrorKindLabel(error.kind)}</p>
      <p className="whitespace-pre-wrap text-ui text-neutral-100 [overflow-wrap:anywhere]">{error.message}</p>
      {hint ? <p className="text-xs leading-5 text-neutral-400">{hint}</p> : null}
      {error.detail !== undefined ? (
        <>
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen(!open)}
            className={cn(
              "-ml-1 inline-flex items-center gap-1 rounded-md pr-1.5 text-xs font-medium text-neutral-300 transition-colors duration-150 can-hover:hover:text-neutral-50",
              FOCUS_RING,
              variant === "sheet" ? "min-h-10" : "min-h-6 coarse:min-h-10"
            )}
          >
            <DisclosureChevron open={open} />
            Raw error
          </button>
          <DisclosurePanel open={open}>
            {open ? <JsonTree value={error.detail} rootLabel="detail" rootPath={`nodes.${name}.error.detail`} variant={variant} /> : null}
          </DisclosurePanel>
        </>
      ) : null}
    </div>
  );
};

/** The agent's report: the outcome it chose, its summary and its typed outputs. */
const ReportPanel: React.FC<{ node: WorkflowNode | undefined; block: WorkflowBlockRun | undefined; name: string; variant: RunsVariant }> = ({ node, block, name, variant }) => {
  const report = blockReportView(node, block);
  if (!report) return null;
  return (
    <div role="group" className="space-y-1.5" aria-label="Reported result">
      <div className="flex flex-wrap items-center gap-1.5">
        <RunSectionLabel>{report.provisional ? "Reported so far" : "Reported result"}</RunSectionLabel>
        {report.outcome ? (
          <Badge>{report.outcome}</Badge>
        ) : null}
      </div>
      <p className="whitespace-pre-wrap text-ui text-neutral-200 [overflow-wrap:anywhere]">{report.summary}</p>
      {report.outputs.length > 0 ? (
        <JsonTree value={Object.fromEntries(report.outputs.map((entry) => [entry.name, entry.value]))} rootLabel="outputs" rootPath={`nodes.${name}.output.outputs`} variant={variant} />
      ) : null}
    </div>
  );
};

const Muted: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <p className="px-2.5 py-2 text-ui text-neutral-400">{children}</p>
);

const OutputPanel: React.FC<{
  block: WorkflowBlockRun | undefined;
  name: string;
  full: FullOutput;
  /** Null for an earlier pass: only the latest pass's whole output can be loaded. */
  onLoadFull: (() => void) | null;
  sheet: boolean;
  variant: RunsVariant;
}> = ({ block, name, full, onLoadFull, sheet, variant }) => {
  if (!block || !("output" in block) || block.output === undefined) {
    const live = block && (block.status === "running" || block.status === "waiting" || block.status === "queued");
    return <Muted>{live ? "No output yet. It arrives when the block finishes." : "This block has no output."}</Muted>;
  }
  // A whole output loaded for the latest pass never shows on an earlier one.
  const value = full.status === "loaded" && onLoadFull ? full.value : block.output;
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-1.5">
      {block.outputTruncated && !onLoadFull ? (
        <p className="px-2.5 text-xs text-neutral-400">A preview: the whole output of an earlier pass is not kept.</p>
      ) : null}
      {block.outputTruncated && onLoadFull && full.status !== "loaded" ? (
        <div className="flex flex-wrap items-center gap-2 pl-2.5 text-xs text-neutral-400">
          <span className="min-w-0 flex-1">
            {full.status === "error" ? (
              <span className="text-danger">{full.error}</span>
            ) : (
              "A preview: the whole output is large."
            )}
          </span>
          <Button type="button" size="sm" variant="secondary" onClick={onLoadFull} disabled={full.status === "loading"} className={cn(sheet && "h-10")}>
            {full.status === "loading" ? <Loader2 size={13} aria-hidden className="motion-safe:animate-spin" /> : null}
            {full.status === "error" ? "Try again" : "Load full output"}
          </Button>
        </div>
      ) : null}
      <JsonTree
        value={value}
        rootLabel="output"
        rootPath={`nodes.${name}.output`}
        variant={variant}
        className="min-h-0 flex-1"
      />
    </div>
  );
};

const AgentSection: React.FC<{
  block: WorkflowBlockRun;
  now: number;
  sheet: boolean;
  sessionNote: string | null;
  onOpenSession: (sessionId: string) => void;
}> = ({ block, now, sheet, sessionNote, onOpenSession }) => {
  const elapsed = blockElapsedMs(block, now);
  const live =
    agentLiveLine(block, now) ??
    (elapsed !== null && (block.status === "succeeded" || block.status === "failed" || block.status === "cancelled")
      ? `${block.status === "succeeded" ? "Worked" : "Ran"} for ${formatStepDuration(elapsed)}`
      : null);
  const hops = block.hops ?? [];
  const selection = block.selection;
  const [showSkips, setShowSkips] = useState(false);
  const skips = selection?.skipped ?? [];
  return (
    <div className="space-y-4">
      {live || block.sessionId ? (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
          <div className="min-w-0 flex-1">
            {live ? (
              <p className="flex items-center gap-2 text-ui font-medium tabular-nums text-neutral-100">
                {block.status === "running" ? <ActivityPulse size={10} /> : null}
                {live}
              </p>
            ) : null}
            {block.activity && block.status === "running" ? (
              <p className="truncate text-xs leading-5 text-neutral-400" title={block.activity}>
                {block.activity}
              </p>
            ) : null}
          </div>
          {block.sessionId ? (
            <Button type="button" size="sm" variant="secondary" onClick={() => onOpenSession(block.sessionId!)} className={cn(sheet && "h-10")}>
              <MessageSquare size={13} aria-hidden />
              Open session
            </Button>
          ) : null}
          {sessionNote ? <p className="w-full text-xs text-warn">{sessionNote}</p> : null}
        </div>
      ) : null}

      {selection ? (
        <div className="space-y-1">
          <RunSectionLabel>Account</RunSectionLabel>
          <div className="flex min-w-0 items-start gap-2">
            {selection.chosen ? (
              <span className="mt-0.5 shrink-0 text-neutral-300">
                {getRegistryIcon("agent", selection.chosen.agent, 14)}
              </span>
            ) : null}
            <p className="min-w-0 text-xs leading-5 text-neutral-300 [overflow-wrap:anywhere]">{selectionText(selection, now)}</p>
          </div>
          {skips.length > 0 ? (
            <>
              <button
                type="button"
                aria-expanded={showSkips}
                onClick={() => setShowSkips((open) => !open)}
                className={cn(
                  "-ml-1 inline-flex items-center gap-1 rounded-md pr-1.5 text-xs text-neutral-400 transition-colors duration-150 can-hover:hover:text-neutral-100",
                  FOCUS_RING,
                  sheet ? "min-h-10" : "min-h-6 coarse:min-h-10"
                )}
              >
                <DisclosureChevron open={showSkips} />
                {skips.length === 1 ? "1 account skipped" : `${skips.length} accounts skipped`}
              </button>
              <DisclosurePanel open={showSkips}>
                {showSkips ? (
                  <ul className="space-y-1 pl-4">
                    {skips.map((skip) => (
                      <li key={`${skip.agent}:${skip.accountId}`} className="text-xs leading-5 text-neutral-400 [overflow-wrap:anywhere]">
                        {skipText(skip)}
                      </li>
                    ))}
                  </ul>
                ) : null}
              </DisclosurePanel>
            </>
          ) : null}
        </div>
      ) : null}

      {hops.length > 0 ? (
        <div className="space-y-1.5">
          <RunSectionLabel>
            {hops.length > 1 ? (
              <>
                Hops <span className="font-normal tabular-nums text-neutral-500">{hops.length - 1}</span>
              </>
            ) : (
              "Agent"
            )}
          </RunSectionLabel>
          {hops.length > 1 ? (
            <p className="text-xs leading-5 text-neutral-500">{hopsText(hops, { status: block.status, gateId: block.gateId, now })}</p>
          ) : null}
          <ol className="space-y-2">
            {hops.map((hop, index) => (
              <HopRow
                key={`${hop.sessionId}:${index}`}
                hop={hop}
                index={index}
                last={index === hops.length - 1}
                status={block.status}
                now={now}
              />
            ))}
          </ol>
        </div>
      ) : null}
    </div>
  );
};

const HopRow: React.FC<{
  hop: AgentHop;
  index: number;
  last: boolean;
  status: WorkflowBlockRun["status"];
  now: number;
}> = ({ hop, index, last, status, now }) => {
  const reason = hopReasonText(hop, now);
  const end = hop.endedAt ? formatClock(hop.endedAt, now) : last && status === "running" ? "now" : "";
  const range = [formatClock(hop.startedAt, now), end].filter(Boolean).join(" – ");
  return (
    <li className="flex min-w-0 items-start gap-2.5">
      <span className="flex h-5 w-4 shrink-0 items-center justify-center text-neutral-300">{getRegistryIcon("agent", hop.agent, 14)}</span>
      <span className="min-w-0 flex-1">
        <span className="flex min-w-0 items-baseline gap-2">
          <span className="truncate text-ui font-medium text-neutral-200">
            {accountText(hop.agent, hop.accountId, hop.accountLabel)}
          </span>
          <span className="shrink-0 text-xs text-neutral-500">{index === 0 ? "started" : hopViaText(hop.via)}</span>
        </span>
        <span className="block truncate text-xs tabular-nums text-neutral-500">
          {[hop.model, range].filter(Boolean).join(" · ")}
        </span>
        {reason ? (
          <span className="flex items-center gap-1.5 text-xs text-warn">
            <TriangleAlert size={11} aria-hidden className="shrink-0" />
            {reason}
          </span>
        ) : last && (status === "succeeded" || status === "running") ? (
          <span className={cn("block text-xs", status === "running" ? "text-accent" : "text-ok")}>
            {status === "running" ? "Working" : "Finished"}
          </span>
        ) : null}
      </span>
    </li>
  );
};
