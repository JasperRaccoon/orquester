/**
 * Agent chat —
 * provider-native goals.
 *
 * A goal is the PROVIDER's: Claude's `/goal` Stop hook, Codex's thread goal,
 * Grok's goal workflow. Orquester only mirrors it — an adapter normalises what
 * its provider says into {@link AgentGoal} and emits `thread.goal.updated`,
 * ingestion writes one `goal.updated` activity per update, and the fold keeps
 * the last one as the thread's {@link ThreadGoal}. Nothing here is
 * ported: T3 Code has no goal surface.
 *
 * Every goal that reaches typed code from the wire or the disk goes through
 * {@link parseAgentGoal} / {@link parseGoalUpdatedPayload} /
 * {@link parseThreadGoal} first: field-wise, unknown keys dropped, never a
 * throw.
 *
 * Imports only the leaf JSON guard, on purpose: `runtime-events.ts` and
 * `thread.ts` read these types, and the fold reads these helpers.
 */

import { isRecord } from "@orquester/config/json";

// ---------------------------------------------------------------------------
// The shape
// ---------------------------------------------------------------------------

/** Every goal status — what the parsers accept. */
export const AGENT_GOAL_STATUSES = [
  "active",
  "paused",
  "blocked",
  "budget-limited",
  "usage-limited",
  "complete",
  "failed"
] as const;

export type AgentGoalStatus = (typeof AGENT_GOAL_STATUSES)[number];

/** One provider-native goal, normalised. Everything but objective/status is optional. */
export interface AgentGoal {
  objective: string;
  status: AgentGoalStatus;
  /** The provider's own id when it has one (Grok `goal_id`). */
  goalId?: string;
  /**
   * Free-text provider phase: Grok's `executing`/`idle`, and `planning` while
   * its planner runs (a `planning: true` flag on `executing` frames); Claude's
   * "waiting-background".
   */
  phase?: string;
  /** Evaluation rounds so far: Claude's "not met" checks, Grok's worker rounds. */
  rounds?: number;
  /** Why the last check said "not met" / the last event's detail. */
  lastCheck?: string;
  tokensUsed?: number;
  tokenBudget?: number | null;
  /** Active wall-clock time in ms. */
  elapsedMs?: number;
  /** When the goal was set (ISO). */
  setAt?: string;
}

/** Every goal change — what the parsers accept. */
export const AGENT_GOAL_CHANGES = [
  "set",
  "replaced",
  "restored",
  "progress",
  "checked",
  "paused",
  "resumed",
  "blocked",
  "limited",
  "achieved",
  "failed",
  "cleared"
] as const;

export type AgentGoalChange = (typeof AGENT_GOAL_CHANGES)[number];

/** The folded goal: the last `goal.updated` row wins. */
export interface ThreadGoal extends AgentGoal {
  /** When the row that produced this state was written (ISO). */
  updatedAt: string;
}

/** The activity kind every goal row is written under. */
export const GOAL_ACTIVITY_KIND = "goal.updated";
/** A host `/goal` status answer (Codex) — a visible info row. */
export const GOAL_STATUS_ACTIVITY_KIND = "goal.status";
/** A host `/goal` command that failed — a visible error row. */
export const GOAL_COMMAND_FAILED_ACTIVITY_KIND = "goal.command.failed";

/** Payload of a `goal.updated` activity (and of the runtime event). */
export interface GoalUpdatedPayload {
  /** The whole current goal, or null when the thread has none any more. */
  goal: AgentGoal | null;
  change: AgentGoalChange;
  /** The goal as it ended, on achieved/failed/cleared rows whose `goal` is null. */
  previous?: AgentGoal;
}

// ---------------------------------------------------------------------------
// Parsers
// ---------------------------------------------------------------------------

const GOAL_STATUSES: ReadonlySet<string> = new Set(AGENT_GOAL_STATUSES);
const GOAL_CHANGES: ReadonlySet<string> = new Set(AGENT_GOAL_CHANGES);

function nonEmptyString(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

/** A finite number of at least 0; anything else is `undefined`. */
export function nonNegativeNumber(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : undefined;
}

/** The first `max` UTF-16 units of `text`, one fewer when the cut would leave half a surrogate pair. */
export function headChars(text: string, max: number): string {
  return text.length <= max ? text : text.slice(0, max).replace(/[\uD800-\uDBFF]$/, "");
}

/** `text` trimmed and on one-space gaps. */
export function oneLine(text: string): string {
  return text.replace(/\s+/g, " ").trim();
}

function isGoalStatus(value: unknown): value is AgentGoalStatus {
  return typeof value === "string" && GOAL_STATUSES.has(value);
}

function isGoalChange(value: unknown): value is AgentGoalChange {
  return typeof value === "string" && GOAL_CHANGES.has(value);
}

/**
 * A goal read from anything — a provider-shaped payload, a persisted row, a
 * snapshot — or `null` when it has no usable objective (a non-empty string) or
 * status (one of {@link AGENT_GOAL_STATUSES}). Every optional field is kept
 * only when it is well-formed (strings non-empty, numbers finite and ≥ 0,
 * `tokenBudget` also `null`) and dropped otherwise; unknown keys are dropped.
 * Always a fresh object, fields in declaration order, so parsing a parsed goal
 * gives the same goal. Never throws.
 */
export function parseAgentGoal(value: unknown): AgentGoal | null {
  if (!isRecord(value)) {
    return null;
  }
  const objective = nonEmptyString(value.objective);
  const status = value.status;
  if (objective === undefined || !isGoalStatus(status)) {
    return null;
  }
  const goalId = nonEmptyString(value.goalId);
  const phase = nonEmptyString(value.phase);
  const rounds = nonNegativeNumber(value.rounds);
  const lastCheck = nonEmptyString(value.lastCheck);
  const tokensUsed = nonNegativeNumber(value.tokensUsed);
  const tokenBudget = value.tokenBudget === null ? null : nonNegativeNumber(value.tokenBudget);
  const elapsedMs = nonNegativeNumber(value.elapsedMs);
  const setAt = nonEmptyString(value.setAt);
  return {
    objective,
    status,
    ...(goalId !== undefined ? { goalId } : {}),
    ...(phase !== undefined ? { phase } : {}),
    ...(rounds !== undefined ? { rounds } : {}),
    ...(lastCheck !== undefined ? { lastCheck } : {}),
    ...(tokensUsed !== undefined ? { tokensUsed } : {}),
    ...(tokenBudget !== undefined ? { tokenBudget } : {}),
    ...(elapsedMs !== undefined ? { elapsedMs } : {}),
    ...(setAt !== undefined ? { setAt } : {})
  };
}

/**
 * A `goal.updated` payload, or `null` when it is not one: `goal` must be
 * `null` or parse, and `change` must be one of {@link AGENT_GOAL_CHANGES}.
 * `previous` is optional — kept when it parses, dropped when it does not, as
 * any other optional field is. Never throws.
 */
export function parseGoalUpdatedPayload(value: unknown): GoalUpdatedPayload | null {
  if (!isRecord(value)) {
    return null;
  }
  const change = value.change;
  if (!isGoalChange(change)) {
    return null;
  }
  const goal = value.goal === null ? null : parseAgentGoal(value.goal);
  if (goal === null && value.goal !== null) {
    return null;
  }
  const previous = parseAgentGoal(value.previous);
  return {
    goal,
    change,
    ...(previous !== null ? { previous } : {})
  };
}

/**
 * The folded goal as a snapshot or `state.json` carries it: a goal that
 * parses plus the string `updatedAt` of the row that produced it — or `null`.
 * Never throws.
 */
export function parseThreadGoal(value: unknown): ThreadGoal | null {
  if (!isRecord(value) || typeof value.updatedAt !== "string") {
    return null;
  }
  const goal = parseAgentGoal(value);
  return goal === null ? null : { ...goal, updatedAt: value.updatedAt };
}

// ---------------------------------------------------------------------------
// The row text
// ---------------------------------------------------------------------------

/**
 * Free text a goal row's summary quotes — the objective, the last check — is
 * cut to this many characters, the last one an ellipsis. The payload
 * keeps the whole text; the summary is a row label and must stay one.
 */
const GOAL_SUMMARY_TEXT_CHARS = 200;

/** Cut to {@link GOAL_SUMMARY_TEXT_CHARS}, never splitting a surrogate pair. */
export function clipGoalText(text: string): string {
  if (text.length <= GOAL_SUMMARY_TEXT_CHARS) {
    return text;
  }
  return `${headChars(text, GOAL_SUMMARY_TEXT_CHARS - 1).trimEnd()}…`;
}

/**
 * The summary of a `goal.updated` row. It reads the current goal, or —
 * on the achieved/failed/cleared rows whose goal is null — the one that ended;
 * a row naming neither still gets its bare label. The text it quotes is cut to
 * {@link GOAL_SUMMARY_TEXT_CHARS}.
 */
export function goalActivitySummary(payload: GoalUpdatedPayload): string {
  const subject = payload.goal ?? payload.previous ?? null;
  const naming = (label: string, source: AgentGoal | null | undefined): string =>
    source === null || source === undefined ? label : `${label}: ${clipGoalText(source.objective)}`;
  const lastCheck = subject?.lastCheck !== undefined ? clipGoalText(subject.lastCheck) : undefined;
  switch (payload.change) {
    case "set":
      return naming("Goal set", subject);
    case "replaced":
      return naming("Goal replaced", subject);
    case "restored":
      return naming("Goal restored", subject);
    case "progress":
      return "Goal progress";
    case "checked": {
      const check =
        subject?.rounds !== undefined
          ? `Goal check ${subject.rounds}: not met`
          : "Goal check: not met";
      return lastCheck !== undefined ? `${check} — ${lastCheck}` : check;
    }
    case "paused":
      return "Goal paused";
    case "resumed":
      return "Goal resumed";
    case "blocked":
      return lastCheck !== undefined ? `Goal blocked: ${lastCheck}` : "Goal blocked";
    case "limited":
      // Only a usage limit names itself; a budget is the provider's other
      // limit, and Grok's `budget_exceeded` can arrive before its status does.
      return subject?.status === "usage-limited"
        ? "Goal stopped: usage limit reached"
        : "Goal stopped: token budget reached";
    case "achieved":
      return naming("Goal achieved", subject);
    case "failed":
      return lastCheck !== undefined ? `Goal can't be met: ${lastCheck}` : "Goal can't be met";
    case "cleared":
      return naming("Goal cleared", payload.previous);
    default: {
      const exhaustive: never = payload.change;
      void exhaustive;
      return "Goal updated";
    }
  }
}

// ---------------------------------------------------------------------------
// Predicates
// ---------------------------------------------------------------------------

/** A change the timeline does not show as a row of its own: `progress` only. */
export function isHiddenGoalChange(change: AgentGoalChange): boolean {
  return change === "progress";
}

/** The change a move to `to` names: never `progress`, which the timeline hides. */
export function goalStatusChange(to: AgentGoalStatus): AgentGoalChange {
  switch (to) {
    case "active":
      return "resumed";
    case "paused":
      return "paused";
    case "blocked":
      return "blocked";
    case "budget-limited":
    case "usage-limited":
      return "limited";
    case "complete":
      return "achieved";
    case "failed":
      return "failed";
    default:
      to satisfies never;
      return "progress";
  }
}

/**
 * A goal that is still being worked towards. The chip and the tab marker show
 * exactly these. No goal — `null`, or `undefined` from a state that predates
 * the field — is not one.
 */
export function isUnfinishedGoal(goal: AgentGoal | null | undefined): boolean {
  return (
    goal !== null && goal !== undefined && goal.status !== "complete" && goal.status !== "failed"
  );
}

/**
 * Whether two goals are the same STATE — objective, status, rounds, phase and
 * last check — which is what an adapter compares before it emits, so a
 * provider repeating itself produces no row. Counters, ids and times are not
 * state. No goal equals no goal, `null` and `undefined` alike.
 */
export function sameGoalState(
  a: AgentGoal | null | undefined,
  b: AgentGoal | null | undefined
): boolean {
  if (a === null || a === undefined || b === null || b === undefined) {
    return (a ?? null) === (b ?? null);
  }
  return (
    a.objective === b.objective &&
    a.status === b.status &&
    a.rounds === b.rounds &&
    a.phase === b.phase &&
    a.lastCheck === b.lastCheck
  );
}

// ---------------------------------------------------------------------------
// The typed command
// ---------------------------------------------------------------------------

const GOAL_COMMAND_PATTERN = /^\/goal(?:\s|$)/i;

/**
 * Whether typed text is a `/goal …` command: the trimmed text is
 * `/goal` followed by whitespace or nothing, in any case — `/goals` is not
 * one. Where goals are the host's to parse (`capabilities.goals.command ===
 * "host"`, Codex) such a text is a goal command and never a prompt; where the
 * provider parses it (Claude, Grok) it is an ordinary one. The ONE recognition
 * rule: the host's parser, the composer's send path and the MCP's
 * `send_message` all decide by it.
 */
export function isGoalCommandText(text: string): boolean {
  return GOAL_COMMAND_PATTERN.test(text.trim());
}
