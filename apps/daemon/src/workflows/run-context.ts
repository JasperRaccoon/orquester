// Automated workflows — the engine's pure helpers: limits, per-type timeouts, output capping,
// the run views that cross the wire, and a resumable wall-clock sleep.

import {
  WORKFLOW_LIMITS,
  evaluateExpression,
  nodeTemplateFields,
  parseTemplate,
  type Workflow,
  type WorkflowBlockRun,
  type WorkflowErrorCode,
  type WorkflowInputError,
  type WorkflowNode,
  type WorkflowProblem,
  type WorkflowRun,
  type WorkflowRunSummary
} from "@orquester/api";

import type { Clock, PersistedBlockState, PersistedRun } from "./contracts.ts";

// ---------------------------------------------------------------------------
// Errors the engine throws at its callers (routes, MCP)
// ---------------------------------------------------------------------------

/** A refusal with a wire code and an HTTP status; `problems` for INVALID_WORKFLOW, `inputErrors` for INVALID_INPUT. */
export class WorkflowEngineError extends Error {
  constructor(
    readonly statusCode: number,
    readonly code: WorkflowErrorCode,
    message: string,
    readonly problems?: WorkflowProblem[],
    readonly inputErrors?: WorkflowInputError[]
  ) {
    super(message);
    this.name = "WorkflowEngineError";
  }
}

/**
 * Thrown by `setWaitingOn` once the engine has stopped (or the run was finalized): the state can no
 * longer reach disk, so the executor must NOT go on to its side effect — the next engine resumes the
 * block from what `run.json` last held.
 */
export class EngineStoppedError extends Error {
  constructor() {
    super("The workflow engine stopped; this block resumes after the restart.");
    this.name = "EngineStoppedError";
  }
}

/**
 * Thrown by `setWaitingOn` when `run.json` could not be written: the executor must NOT go on to its
 * side effect, which a restart would not find. The block fails, and may be retried. The gate host
 * throws it too, for a gate's change it undid.
 */
export class WaitNotSavedError extends Error {
  constructor(readonly detail: string) {
    super(`The block's progress could not be saved: ${detail}`);
    this.name = "WaitNotSavedError";
  }
}

/**
 * `runChild` cannot tell whether this attempt's child run exists (its record unreadable, or one still
 * being started): the block fails `interrupted` and is never retried — a child is never started twice.
 */
export class ChildRunUnknownError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ChildRunUnknownError";
  }
}

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

export const DEFAULT_ENGINE_LIMITS = {
  maxConcurrentRuns: WORKFLOW_LIMITS.maxConcurrentRuns,
  maxConcurrentAgentBlocks: WORKFLOW_LIMITS.maxConcurrentAgentBlocks,
  maxConcurrentProcesses: WORKFLOW_LIMITS.maxConcurrentProcesses,
  maxSubWorkflowDepth: WORKFLOW_LIMITS.maxSubWorkflowDepth,
  maxOutputBytes: WORKFLOW_LIMITS.maxOutputBytes,
  inlineOutputPreviewBytes: WORKFLOW_LIMITS.inlineOutputPreviewBytes,
  /** Minimum spacing of `workflowRun.updated` per run (≤ 4/s). */
  eventIntervalMs: 250,
  /** How long an ending run waits for blocks that ignore their abort before finalizing anyway. */
  endingGraceMs: 30_000,
  /** How many recent runs `fromNodeId` searches for upstream outputs. */
  seedSearchRuns: 20
};

const MINUTE = 60_000;

/** A block's timeout in ms, its type's default and maximum applied. */
export function blockTimeoutMs(node: WorkflowNode): number {
  const nodeMinutes = typeof node.timeoutMinutes === "number" && node.timeoutMinutes > 0 ? node.timeoutMinutes : undefined;
  switch (node.type) {
    case "code":
    case "shell": {
      const { default: fallback, max } = WORKFLOW_LIMITS.processTimeoutMinutes;
      const minutes = node.config.timeoutMinutes ?? nodeMinutes ?? fallback;
      return Math.min(minutes, max) * MINUTE;
    }
    case "http": {
      const { default: fallback, max } = WORKFLOW_LIMITS.httpTimeoutSeconds;
      const seconds = node.config.timeoutSeconds ?? (nodeMinutes !== undefined ? nodeMinutes * 60 : fallback);
      return Math.min(seconds, max) * 1000;
    }
    case "agent": {
      const { default: fallback, max } = WORKFLOW_LIMITS.agentMaxMinutes;
      return Math.min(nodeMinutes ?? node.config.maxMinutes ?? fallback, max) * MINUTE;
    }
    case "wait":
      return WORKFLOW_LIMITS.waitMaxMinutes * MINUTE;
    case "workflow":
      return nodeMinutes !== undefined ? nodeMinutes * MINUTE : Number.POSITIVE_INFINITY;
    case "gate":
      // Exempt from the 5-minute default: its phases carry their own deadlines.
      return Number.POSITIVE_INFINITY;
    default:
      return (nodeMinutes ?? 5) * MINUTE;
  }
}

export function maxTriesOf(node: WorkflowNode): number {
  const tries = node.retry?.maxTries;
  return typeof tries === "number" && tries >= 1 ? Math.min(10, Math.floor(tries)) : 1;
}

export function retryDelayMs(node: WorkflowNode): number {
  const seconds = node.retry?.delaySeconds;
  return typeof seconds === "number" && seconds > 0 ? Math.min(3600, seconds) * 1000 : 0;
}

// ---------------------------------------------------------------------------
// Waiting on the wall clock
// ---------------------------------------------------------------------------

/** Re-armed at most this far ahead, so a clock jump is absorbed within a minute. */
const MAX_TIMER_STEP_MS = 60_000;

/**
 * Resolves true once the wall clock reaches `until`, false when `signal` aborts first. Re-arms in
 * steps of at most a minute and reads the clock each time — a restart or a clock jump never
 * stretches a deadline.
 */
export function sleepUntil(clock: Clock, until: Date, signal: AbortSignal): Promise<boolean> {
  return new Promise((resolve) => {
    if (signal.aborted) {
      resolve(false);
      return;
    }
    let timer: { cancel(): void } | null = null;
    const onAbort = (): void => {
      timer?.cancel();
      resolve(false);
    };
    const arm = (): void => {
      const left = until.getTime() - clock.now().getTime();
      if (left <= 0) {
        signal.removeEventListener("abort", onAbort);
        resolve(true);
        return;
      }
      timer = clock.setTimeout(arm, Math.min(left, MAX_TIMER_STEP_MS));
    };
    signal.addEventListener("abort", onAbort, { once: true });
    arm();
  });
}

// ---------------------------------------------------------------------------
// Outputs
// ---------------------------------------------------------------------------

/** JSON text of a value; undefined for `undefined`; null when it cannot be serialized. */
export function jsonText(value: unknown): string | undefined | null {
  if (value === undefined) return undefined;
  try {
    return JSON.stringify(value);
  } catch {
    return null;
  }
}

/** Unserializable values exceed any finite JSON size limit. */
export function jsonBytes(value: unknown): number {
  const text = jsonText(value);
  return text === null ? Number.POSITIVE_INFINITY : text === undefined ? 0 : Buffer.byteLength(text, "utf8");
}

/** The first `maxBytes` UTF-8 bytes of `text`, never splitting a character. */
export function truncateUtf8(text: string, maxBytes: number): string {
  if (Buffer.byteLength(text, "utf8") <= maxBytes) return text;
  const buf = Buffer.from(text, "utf8");
  let end = Math.max(0, maxBytes);
  while (end > 0 && (buf[end]! & 0xc0) === 0x80) end -= 1;
  return buf.subarray(0, end).toString("utf8");
}

/** The last `maxBytes` UTF-8 bytes of `text`, never splitting a character. */
export function tailUtf8(text: string, maxBytes: number): string {
  const buf = Buffer.from(text, "utf8");
  if (buf.length <= maxBytes) return text;
  let start = buf.length - Math.max(0, maxBytes);
  while (start < buf.length && (buf[start]! & 0xc0) === 0x80) start += 1;
  return buf.subarray(start).toString("utf8");
}

/** The inline preview of an output too big to inline: its text (a string's own, else pretty JSON), cut. */
export function outputPreview(value: unknown, maxBytes: number): string {
  const text = typeof value === "string" ? value : (() => {
    try {
      return JSON.stringify(value, null, 2) ?? "";
    } catch {
      return "";
    }
  })();
  return `${truncateUtf8(text, Math.max(0, maxBytes - 64))}\n… (truncated — the whole output is available separately)`;
}

// ---------------------------------------------------------------------------
// Secrets
// ---------------------------------------------------------------------------

/**
 * Adds the secrets of a run above to those `union` redacts. A name both hold with different values
 * keeps both (the ancestor's under a suffixed name).
 */
export function addParentSecrets(union: Record<string, string>, above: Readonly<Record<string, string>>): void {
  for (const [name, value] of Object.entries(above)) {
    let key = name;
    for (let n = 1; Object.hasOwn(union, key) && union[key] !== value; n += 1) key = n === 1 ? `${name} (parent)` : `${name} (parent ${n})`;
    union[key] = value;
  }
}

/**
 * The texts `template`'s filters make of a secret (`{{ secrets.X | upper }}`), each filter's own, by
 * `X | upper`: a redactor of the raw values finds none of them. A text that `default` gives in place
 * of an empty one is not a secret's.
 */
function filteredSecretTexts(template: string, secrets: Readonly<Record<string, string>>): Record<string, string> {
  const texts: Record<string, string> = Object.create(null) as Record<string, string>;
  const context = { nodes: {}, input: undefined, trigger: undefined, run: undefined, project: undefined, secrets };
  for (const expr of parseTemplate(template).segments) {
    if (expr.kind !== "expr" || expr.root !== "secrets") continue;
    let name = String(expr.path[0]);
    let { value } = evaluateExpression({ ...expr, filters: [] }, context);
    for (const [index, filter] of expr.filters.entries()) {
      if (typeof value !== "string" || value === "") break;
      value = evaluateExpression({ ...expr, filters: expr.filters.slice(0, index + 1) }, context).value;
      name += ` | ${filter.name}${filter.args.length > 0 ? `(${JSON.stringify(filter.args[0])})` : ""}`;
      if (typeof value === "string") texts[name] = value;
    }
  }
  return texts;
}

/** The expressions of `template` that filter a secret (`secrets.X | upper`), as written. */
export function filteredSecretExpressions(template: string): string[] {
  return parseTemplate(template).segments.flatMap((expr) =>
    expr.kind === "expr" && expr.root === "secrets" && expr.filters.length > 0 ? [expr.source] : []
  );
}

/**
 * What a run of `workflow` redacts of its own: its secrets, and the texts its blocks' templates and
 * `expressions` (`PersistedRun.secretExpressions`) make of them. Reads a damaged definition as far as it can.
 */
export function ownRedactSecrets(
  workflow: Pick<Workflow, "nodes"> | undefined,
  secrets: Readonly<Record<string, string>>,
  expressions?: readonly string[]
): Record<string, string> {
  const own = Object.create(null) as Record<string, string>;
  for (const node of Array.isArray(workflow?.nodes) ? workflow.nodes : []) {
    for (const field of readableTemplateFields(node)) Object.assign(own, filteredSecretTexts(field.value, secrets));
  }
  for (const expression of Array.isArray(expressions) ? expressions : []) Object.assign(own, filteredSecretTexts(`{{ ${expression} }}`, secrets));
  return Object.assign(own, secrets);
}

/** A stored block's template fields; none for one whose config cannot be read. */
function readableTemplateFields(node: WorkflowNode): ReturnType<typeof nodeTemplateFields> {
  try {
    return nodeTemplateFields(node);
  } catch {
    return [];
  }
}

// ---------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------

/** Summary fields shared by the engine's events and the persisted run index. */
export function toRunSummary(run: PersistedRun): WorkflowRunSummary {
  const summary: WorkflowRunSummary = {
    id: run.id,
    workflowId: run.workflowId,
    workflowName: run.workflowName,
    status: run.status,
    trigger: { ...run.trigger },
    test: run.test,
    queuedAt: run.queuedAt
  };
  if (run.skipReason !== undefined) summary.skipReason = run.skipReason;
  if (run.startedAt !== undefined) summary.startedAt = run.startedAt;
  if (run.endedAt !== undefined) summary.endedAt = run.endedAt;
  if (run.durationMs !== undefined) summary.durationMs = run.durationMs;
  if (run.current !== undefined) summary.current = structuredClone(run.current);
  if (run.error !== undefined) summary.error = run.error;
  if (run.errorKind !== undefined) summary.errorKind = run.errorKind;
  if (run.projectPath !== undefined) summary.projectPath = run.projectPath;
  if (run.tempProject !== undefined) summary.tempProject = structuredClone(run.tempProject);
  if (run.parentRunId !== undefined) summary.parentRunId = run.parentRunId;
  if (run.retryOf !== undefined) summary.retryOf = run.retryOf;
  // gates
  if (typeof run.pendingGates === "number" && run.pendingGates > 0) summary.pendingGates = run.pendingGates;
  if (typeof run.pendingPersonGates === "number" && run.pendingPersonGates > 0) summary.pendingPersonGates = run.pendingPersonGates;
  if (run.parked === true) summary.parked = true;
  if (typeof run.skipDetail === "string") summary.skipDetail = run.skipDetail;
  return summary;
}

/** A block as it crosses the wire: no `waitingOn`, no output file paths, no loop bookkeeping. */
export function publicBlock(block: PersistedBlockState): WorkflowBlockRun {
  const { waitingOn: _waitingOn, outputFile: _outputFile, passes, passAttemptBase: _base, loopEdgeId: _edge, ...rest } = block;
  const out: WorkflowBlockRun = structuredClone(rest);
  if (passes !== undefined) {
    out.passes = passes.map(({ outputFile: _file, interruptedFrom: _interrupted, ...pass }) => structuredClone(pass));
  }
  return out;
}

export function publicRun(run: PersistedRun): WorkflowRun {
  const blocks: Record<string, WorkflowBlockRun> = {};
  for (const [id, block] of Object.entries(run.blocks)) blocks[id] = publicBlock(block);
  const out: WorkflowRun = {
    ...toRunSummary(run),
    definition: structuredClone(run.definition),
    triggerPayload: run.triggerPayload === null ? null : structuredClone(run.triggerPayload),
    blocks,
    takenEdges: [...run.takenEdges],
    deadEdges: [...run.deadEdges]
  };
  if (run.finalOutput !== undefined) out.finalOutput = structuredClone(run.finalOutput);
  // gates
  if (run.startedBy !== undefined) out.startedBy = structuredClone(run.startedBy);
  if (run.gates !== undefined) out.gates = structuredClone(run.gates);
  if (run.parkedMs !== undefined) out.parkedMs = run.parkedMs;
  if (run.parkedSince !== undefined) out.parkedSince = run.parkedSince;
  if (run.loopCounters !== undefined) out.loopCounters = { ...run.loopCounters };
  if (run.loopLimits !== undefined) out.loopLimits = { ...run.loopLimits };
  const revisions = subWorkflowRevisionsOf(run);
  if (revisions !== undefined) out.subWorkflowRevisions = revisions;
  return out;
}

/** The revisions of the sub-workflows a run froze (the wire's view of `subWorkflows`), or undefined with none. */
export function subWorkflowRevisionsOf(run: Pick<PersistedRun, "subWorkflows">): Record<string, number> | undefined {
  const frozen = run.subWorkflows;
  if (frozen === undefined || frozen === null || typeof frozen !== "object") return undefined;
  const out: Record<string, number> = {};
  for (const [id, workflow] of Object.entries(frozen)) if (typeof workflow?.revision === "number") out[id] = workflow.revision;
  return Object.keys(out).length > 0 ? out : undefined;
}

/** The top of a run's parent chain; a cycle ends at its last new run. */
export function rootRun<R extends { readonly run: PersistedRun }>(run: R, parentOf: (run: R) => R | null | undefined): R {
  let root = run;
  const seen = new Set<string>([run.run.id]);
  for (let parent = parentOf(root); parent && !seen.has(parent.run.id); parent = parentOf(root)) {
    seen.add(parent.run.id);
    root = parent;
  }
  return root;
}

export function isFinishedBlockStatus(status: WorkflowBlockRun["status"]): boolean {
  return status === "succeeded" || status === "failed" || status === "skipped" || status === "cancelled";
}
