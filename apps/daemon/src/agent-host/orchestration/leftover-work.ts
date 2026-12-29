/**
 * Agent host: what a dead process left running, and the rows that close it.
 *
 * An adapter settles its own work when its session ends cleanly. A host that is killed (a crash, an
 * OOM, a deploy's hard stop) runs none of that, and the log keeps the requests, calls and tasks that
 * process owned open for good; an open request also blocks the composer. So the orchestrator appends,
 * on a thread's first load in a host lifetime, the rows its last process never wrote; this module
 * derives them from the fold.
 *
 * Pure: no clock, no ids, no I/O of its own. The caller hands in both.
 *
 * - **Every request the fold shows pending but a message-mode question** is cancelled first, the way
 *   the host cancels one itself on a Stop, on the turn the head says is running (or said,
 *   {@link LeftoverWorkInput.runningTurnId}). A message-mode question stays pending: it parked no
 *   request, may outlive its turn by design, and a later user message answers it.
 * - **Every open call** gets a `tool.completed`, `failed`. Item type, title, turn, owner, parent call
 *   and data are its latest lifecycle row's: the turn and the call id are what the GUI collapses a
 *   call's rows on, and the owner is its retention class (a closer in another class than the opener
 *   can leave the window first, and the call reads open again). The data rides along because the
 *   snapshot read drops every `tool.updated` a later completion supersedes. **Except a call no row of
 *   the window anchors** ({@link anchorsCall}; logs written before 2026-09-28 hold them): no view
 *   shows it, and a closer would bring it back as a failed row.
 * - **Every task the roster shows active** gets a `task.completed {status: "stopped"}`; `idle` is left
 *   alone. It rides its start's turn: a rewind keeps or drops a row by its turn, so a closer on any
 *   other could go with a rewind that keeps the start. Calls come before tasks, so a background
 *   shell's item closes before its task.
 *
 * **A message still `streaming: true` is left as the log has it**: a settle appended here would
 * stretch an old message's span in the thread index to the end of the log, and rows in between would
 * be on no history page. Its readers decide instead (`isMessageStreaming`).
 *
 * **A first load also names the launches an older OpenCode, Codex or Grok host never wrote**
 * ({@link legacyLaunchStarts}).
 */

import {
  ACTIVE_SUBAGENT_STATUSES,
  anchorsCall,
  CALL_ROW_KINDS,
  commandOutputText,
  foldSubagentActivities,
  openWorkOf,
  TERMINAL_SUBAGENT_STATUSES,
  type AgentAdapterId,
  type OpenCall,
  type RuntimeSubagent,
  type ThreadActivityItem,
  type ThreadFoldState
} from "@orquester/api/agent-chat";

import { taskLinkageActivityFields } from "../ingestion/activities.ts";
import { cancelledRequestActivity } from "./events.ts";

/** The detail a call a dead process left open is closed with. */
const LEFTOVER_CALL_DETAIL = "Stopped when the agent host restarted.";

/** One row that ends one unit of leftover work: a `thread.activity-appended` payload's activity. */
export interface LeftoverClosing {
  /**
   * `request:<requestId>`, `call:<toolUseId>` or `task:<taskId>` — one per
   * unit, so a caller can skip what it closed.
   */
  readonly key: string;
  readonly activity: ThreadActivityItem;
  /** The request a resolution closes: its event's `metadata.requestId`, as the host's own settle writes it. */
  readonly requestId?: string;
}

interface LeftoverWorkInput {
  /** Stamped on every row. */
  readonly now: string;
  /**
   * The thread's adapter runs background shells and monitors that outlive its process
   * (`AdapterCapabilities.backgroundShellsOutliveSession`, Grok): the process that died did not
   * take them with it. Their closer then says so, `leftRunning` with this note as its summary, as
   * the adapter's own teardown writes it — never a bare "stopped" for work that runs on.
   */
  readonly backgroundLeftRunningNote?: string;
  /** A fresh activity id, asked once per row. */
  readonly nextId: () => string;
  /** Keys of units already closed: a later pass skips them. */
  readonly closed?: ReadonlySet<string>;
  /**
   * The turn a Stop would cancel a parked request in: the one the head said
   * was running before the caller wrote anything. The head's own when absent;
   * a caller that settles the turn first — the orphaned-thread reconcile, which
   * ends the turn at the time its process last wrote — names the turn it
   * settled.
   */
  readonly runningTurnId?: string | null;
}

const NOTHING_CLOSED: ReadonlySet<string> = new Set();

const TASK_ROW_KINDS: ReadonlySet<string> = new Set([
  "task.started",
  "task.progress",
  "task.updated",
  "task.completed"
]);

/**
 * The rows that close what `state` shows running: the parked requests, then
 * the open calls, then the active tasks. `[]` when nothing is.
 *
 * The roster lists at most `ROSTER_LIMIT` rows, live ones first, so a thread
 * with more running tasks than that shows the rest only once these are
 * closed: fold these rows on and ask again, with {@link LeftoverWorkInput.closed}.
 */
export function leftoverWorkClosings(
  state: Pick<ThreadFoldState, "head" | "activities" | "pending">,
  input: LeftoverWorkInput
): LeftoverClosing[] {
  const closed = input.closed ?? NOTHING_CLOSED;
  const closings: LeftoverClosing[] = [];

  // First, as a teardown settles them before anything else; approvals, then
  // questions, as `settlePendingRequests` lists them.
  const parked: ParkedRequest[] = [
    ...(state.pending?.approvals ?? []).map((approval) => ({
      requestId: approval.requestId,
      kind: "approval" as const
    })),
    ...(state.pending?.userInputs ?? [])
      .filter((question) => question.responseMode !== "message")
      .map((question) => ({ requestId: question.requestId, kind: "question" as const }))
  ];
  // The turn a Stop cancels its requests in: the one the head says is running
  // — or said, before a caller that settled it first.
  const turnId =
    input.runningTurnId !== undefined ? input.runningTurnId : (state.head?.session.activeTurnId ?? null);
  for (const request of parked) {
    const key = `request:${request.requestId}`;
    if (closed.has(key)) continue;
    closings.push({
      key,
      requestId: request.requestId,
      activity: cancelledRequestActivity({ ...request, turnId, createdAt: input.now })
    });
  }

  const anchored = anchoredCallsOf(state.activities);
  for (const call of openWorkOf(state.activities).calls) {
    const key = `call:${call.toolUseId}`;
    if (closed.has(key) || !anchored.has(call.toolUseId)) continue;
    closings.push({ key, activity: callCloser(call, input) });
  }

  const active = foldSubagentActivities(state.activities).filter((agent) =>
    ACTIVE_SUBAGENT_STATUSES.has(agent.status)
  );
  if (active.length > 0) {
    const rows = taskRowsOf(state.activities);
    for (const agent of active) {
      const key = `task:${agent.id}`;
      const taskRows = rows.get(agent.id);
      // The roster is folded from these very rows, so an active agent has one.
      if (closed.has(key) || taskRows === undefined) continue;
      closings.push({ key, activity: taskCloser(agent, taskRows, input) });
    }
  }
  return closings;
}

/** How many stopped tasks the notice names before it counts the rest. */
const NOTICE_TASK_NAMES = 8;

/**
 * The one row a thread's first load writes after its closings when they
 * stopped BACKGROUND work — a subagent, a background shell — that died with
 * the process that ran it. Each closing already ends its roster row; this
 * says it where the user reads, rather than leaving a fleet that vanished to
 * be noticed in the roster. `null` when no task was closed.
 */
export function backgroundWorkStoppedNotice(
  closings: readonly LeftoverClosing[]
): { summary: string; detail: string } | null {
  return stoppedWorkNotice(
    closings
      // A task left running did not stop: its own row says where it runs on.
      .filter((closing) => closing.key.startsWith("task:") && asRecord(closing.activity.payload)?.leftRunning !== true)
      .map((closing) => {
        const payload = asRecord(closing.activity.payload) ?? {};
        return {
          name: nonBlank(payload.title) ?? nonBlank(payload.detail) ?? closing.key.slice("task:".length),
          background: payload.agentKind === "background"
        };
      })
  );
}

/**
 * The notice for background work — each task by name, a background task or an
 * agent — that stopped with the agent host: a dead process's work the next
 * host closed ({@link backgroundWorkStoppedNotice}), or what a host's own
 * teardown stopped. `null` for none.
 */
export function stoppedWorkNotice(
  tasks: ReadonlyArray<{ name: string; background: boolean }>
): { summary: string; detail: string } | null {
  const names = tasks.map(({ name, background }) =>
    background ? `${name} (background task)` : `${name} (agent)`
  );
  if (names.length === 0) return null;
  const listed = names.slice(0, NOTICE_TASK_NAMES).join(", ");
  const more = names.length > NOTICE_TASK_NAMES ? `, and ${names.length - NOTICE_TASK_NAMES} more` : "";
  return {
    summary:
      names.length === 1
        ? "Background work stopped with the agent host"
        : `${names.length} background tasks stopped with the agent host`,
    detail: `The agent host stopped while this was still running, and it ended with it: ${listed}${more}. Ask the agent to start it again if it is still needed.`
  };
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function nonBlank(value: unknown): string | undefined {
  return typeof value === "string" && value.trim().length > 0 ? value : undefined;
}

/** An id as the fold reads one: any non-empty string, blank or not. */
function presentId(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

/**
 * The agent that owns a row — its retention class — or undefined for the
 * parent's: the fold's own rule (`fold.ts` `ownerOf`), so a closer lands in
 * exactly the class the fold gives the row it closes.
 */
function ownerOf(activity: ThreadActivityItem): string | undefined {
  return presentId(activity.agentId);
}

/**
 * The calls some row of `activities` anchors ({@link anchorsCall}: it names a
 * turn, an agent owns it, or it closes the call), keyed as `openWorkOf` keys
 * them — the non-blank `toolUseId`, as written. One pass.
 */
function anchoredCallsOf(activities: readonly ThreadActivityItem[]): Set<string> {
  const anchored = new Set<string>();
  for (const activity of activities) {
    if (!CALL_ROW_KINDS.has(activity.activityKind) || !anchorsCall(activity)) continue;
    const toolUseId = nonBlank(asRecord(activity.payload)?.toolUseId);
    if (toolUseId !== undefined) anchored.add(toolUseId);
  }
  return anchored;
}

/** A payload that carries `data` at all. */
function hasData(payload: Record<string, unknown>): boolean {
  return payload.data !== undefined && payload.data !== null;
}

/**
 * The data a call's closer carries, and whether it is marked cut: the latest
 * lifecycle row's, else the opening row's — ingestion stores a `tool.updated`
 * already slimmed (`truncated`), and what that cut means depends on
 * what the data holds. An identity only (Claude's `{command, toolName}`, its
 * input projected to the command) holds nothing more anywhere: it rides
 * unmarked, the command kept, and no "Load full output" or `outputItemId`
 * points at a read that finds nothing more. An OUTPUT cut to its preview
 * (`commandOutputText` finds one: Grok's `rawOutput`, the result on a Claude
 * update whose completion never landed) must not pass for the whole output —
 * `read_tool_output` answers a command's output from an unmarked completion —
 * so the opening row's whole data rides instead, unmarked, and only when no
 * row holds whole data does the cut copy ride, with its `truncated`.
 */
function closerData(
  latest: Record<string, unknown>,
  opening: Record<string, unknown>
): { data: unknown; truncated: boolean } {
  const source = hasData(latest) ? latest : opening;
  if (source.truncated !== true || commandOutputText(source.data) === undefined) {
    return { data: source.data, truncated: false };
  }
  if (source !== opening && hasData(opening) && opening.truncated !== true) {
    return { data: opening.data, truncated: false };
  }
  return { data: source.data, truncated: true };
}

/**
 * The files a lifecycle row names at its top level — the slimmer's promotion
 * out of its data (`slimActivityPayload`), which is all a stored update keeps
 * of a patch: a Codex `patchUpdated` update is `data: {}` and `changedFiles`.
 * Undefined when the row names none.
 */
function changedFilesOf(payload: Record<string, unknown>): string[] | undefined {
  if (!Array.isArray(payload.changedFiles)) return undefined;
  const files = payload.changedFiles.filter((file): file is string => typeof file === "string");
  return files.length > 0 ? files : undefined;
}

/** `item.completed`'s row, as ingestion writes one, for a call nothing will complete. */
function callCloser(call: OpenCall, input: LeftoverWorkInput): ThreadActivityItem {
  const latest = call.latestLifecycle;
  const payload = asRecord(latest.payload) ?? {};
  const opening = asRecord(call.opening.payload) ?? {};
  const itemType = nonBlank(payload.itemType) ?? nonBlank(opening.itemType);
  const title = nonBlank(payload.title) ?? nonBlank(opening.title);
  const { data, truncated } = closerData(payload, opening);
  // The one top-level field a stored lifecycle row carries beyond what this
  // row writes itself (`ItemLifecyclePayload` has no other): the GUI's row
  // and the MCP's entry read a call's files there, and the data beside them
  // is `{}` once an update was slimmed.
  const changedFiles = changedFilesOf(payload);
  const owner = ownerOf(latest);
  const parentToolUseId = presentId(latest.parentToolUseId) ?? presentId(payload.parentToolUseId);
  return {
    kind: "activity",
    id: input.nextId(),
    tone: "tool",
    activityKind: "tool.completed",
    summary: title ?? "Tool",
    payload: {
      ...(itemType !== undefined ? { itemType } : {}),
      toolUseId: call.toolUseId,
      status: "failed",
      ...(title !== undefined ? { title } : {}),
      detail: LEFTOVER_CALL_DETAIL,
      ...(data !== undefined ? { data } : {}),
      ...(changedFiles !== undefined ? { changedFiles } : {}),
      ...(truncated ? { truncated: true } : {}),
      ...(owner !== undefined ? { agentId: owner } : {}),
      ...(parentToolUseId !== undefined ? { parentToolUseId } : {})
    },
    turnId: latest.turnId,
    ...(owner !== undefined ? { agentId: owner } : {}),
    ...(parentToolUseId !== undefined ? { parentToolUseId } : {}),
    status: "failed",
    createdAt: input.now,
    updatedAt: input.now
  };
}

/** A request the fold shows pending that no process of this host can answer. */
interface ParkedRequest {
  readonly requestId: string;
  readonly kind: "approval" | "question";
}

interface TaskRows {
  /** The task's first `task.started`: whose window and turn it opened in. */
  start: ThreadActivityItem | undefined;
  /** Its newest `task.*` row: the linkage bundle as it now stands. */
  latest: ThreadActivityItem;
}

/** Each task's rows, by the trimmed id the roster keys it on. One pass. */
function taskRowsOf(activities: readonly ThreadActivityItem[]): Map<string, TaskRows> {
  const rows = new Map<string, TaskRows>();
  for (const activity of activities) {
    if (!TASK_ROW_KINDS.has(activity.activityKind)) continue;
    const taskId = nonBlank(asRecord(activity.payload)?.taskId)?.trim();
    if (taskId === undefined) continue;
    const known = rows.get(taskId);
    if (known === undefined) {
      rows.set(taskId, {
        start: activity.activityKind === "task.started" ? activity : undefined,
        latest: activity
      });
      continue;
    }
    if (known.start === undefined && activity.activityKind === "task.started") {
      known.start = activity;
    }
    known.latest = activity;
  }
  return rows;
}

/** Whether `agent` is a shell or monitor whose process outlived the one that died. */
function leftRunning(agent: RuntimeSubagent, input: LeftoverWorkInput): boolean {
  return input.backgroundLeftRunningNote !== undefined && agent.agentKind === "background";
}

/**
 * The note a closer left running says (`LeftoverWorkInput.backgroundLeftRunningNote`), worded as
 * the Grok adapter's own teardown words it. Settings → System lists such processes from `/proc`,
 * so only Linux points there.
 */
export function leftRunningAfterHostStopNote(): string {
  return process.platform === "linux"
    ? "Left running when the agent host stopped — stop it from Settings → System."
    : "Left running when the agent host stopped.";
}

/** `task.completed {status: "stopped"}`, as a teardown's `closeLiveTasks` writes it. */
function taskCloser(agent: RuntimeSubagent, rows: TaskRows, input: LeftoverWorkInput): ThreadActivityItem {
  const source = asRecord(rows.latest.payload) ?? {};
  const linkage = taskLinkageActivityFields(source);
  // The status is this row's own, and an error the last row reported is not
  // what stopped it.
  delete linkage.status;
  delete linkage.error;
  // Sticky on the roster: a row that ever named the task an agent made it one.
  linkage.agentKind = agent.agentKind;
  // The row that opened the task decides both the window and the turn the
  // stop rides; without one in the window, its latest row does.
  const opener = rows.start ?? rows.latest;
  const owner = ownerOf(opener);
  return {
    kind: "activity",
    id: input.nextId(),
    tone: "info",
    activityKind: "task.completed",
    summary: "Task stopped",
    payload: {
      // The rows' own spelling: `openWorkOf` keys a task on it untrimmed.
      taskId: nonBlank(asRecord(rows.start?.payload)?.taskId) ?? nonBlank(source.taskId) ?? agent.id,
      status: "stopped",
      ...linkage,
      ...(leftRunning(agent, input) ? { summary: input.backgroundLeftRunningNote, leftRunning: true } : {})
    },
    turnId: opener.turnId,
    ...(owner !== undefined ? { agentId: owner } : {}),
    createdAt: input.now,
    updatedAt: input.now
  };
}

// ---------------------------------------------------------------------------
// Launch ids an older host never wrote
// ---------------------------------------------------------------------------

/**
 * The adapters whose older hosts wrote an agent's first `task.started` with no launch id (OpenCode's
 * `session.created` start, Codex's `subAgentActivity started`, Grok's unexplained
 * `subagent_spawned`); such logs still exist. Claude's starts always name the launching `tool_use_id`.
 */
const LEGACY_LAUNCH_ADAPTERS: ReadonlySet<AgentAdapterId> = new Set(["opencode", "codex", "grok"]);

/** The launch id a first load gives an agent an older host launched with none. */
function legacyLaunchId(taskId: string): string {
  return `legacy-launch:${taskId}`;
}

/** One agent's rows, as {@link legacyLaunchStarts} reads them. */
interface AgentRows {
  /** Every row naming the task — the roster folds the kinds it reads, skips the rest. */
  readonly rows: ThreadActivityItem[];
  /** Its first `task.started`: the launch this row stands for, its turn and its owner. */
  readonly start: ThreadActivityItem;
  /** Its newest `task.*` row: the linkage bundle as it now stands. */
  latest: ThreadActivityItem;
  /** Some `task.started` of it names a launch id, as the roster reads one. */
  launched: boolean;
}

/**
 * The `task.started` rows that give a settled agent the launch id an older host never wrote on its
 * start: `[]` for anything but an OpenCode, Codex or Grok thread (the head's adapter), and once per
 * agent, as the row names a launch id. Pure: `nextId` is asked once per row.
 *
 * The roster reopens a settled agent that has a start only on a start whose `toolUseId` differs from
 * the previous start's, both defined: an agent launched with none reads its first relaunch as a late
 * delivery and stays settled while it works. For every agent the roster reads as one
 * (`agentKind: "agent"`) with a start in the window, none of whose starts names a launch id, and whose
 * own fold is TERMINAL: there the start only records the id. An `idle` agent gets none (any start
 * reopens it), nor does one with no start in the window (the row would create it in the roster,
 * running).
 *
 * The row is the agent's launch again: its first start's turn (a rewind keeps or drops both), owner,
 * tone and summary, its newest row's linkage. Its stamps are the roster's own `updatedAt` for the
 * agent, written back unchanged: with the load's time, a thread of more than `ROSTER_LIMIT` agents
 * would rank every legacy one newest among the settled rows.
 */
export function legacyLaunchStarts(
  state: Pick<ThreadFoldState, "head" | "activities">,
  input: { readonly nextId: () => string }
): ThreadActivityItem[] {
  const adapter = state.head?.adapter;
  if (adapter === undefined || !LEGACY_LAUNCH_ADAPTERS.has(adapter)) return [];

  // One pass: every row naming a task, by the trimmed id the roster keys it on.
  const tasks = new Map<string, ThreadActivityItem[]>();
  const agents = new Map<string, AgentRows>();
  for (const activity of state.activities) {
    const payload = asRecord(activity.payload);
    const taskId = nonBlank(payload?.taskId)?.trim();
    if (taskId === undefined) continue;
    let rows = tasks.get(taskId);
    if (rows === undefined) {
      rows = [];
      tasks.set(taskId, rows);
    }
    rows.push(activity);
    if (!TASK_ROW_KINDS.has(activity.activityKind)) continue;
    const known = agents.get(taskId);
    const launches = activity.activityKind === "task.started" && nonBlank(payload?.toolUseId) !== undefined;
    if (known !== undefined) {
      known.latest = activity;
      known.launched ||= launches;
    } else if (activity.activityKind === "task.started") {
      agents.set(taskId, { rows, start: activity, latest: activity, launched: launches });
    }
  }

  const starts: ThreadActivityItem[] = [];
  for (const [taskId, agent] of agents) {
    if (agent.launched) continue;
    // The task's own fold, alone: one task is never capped, and every arm of
    // the roster fold reads its own task only. Its roster row can differ by
    // the cross-task post-passes (`rosterFromEngine`): the session-death rule,
    // which a fold without `sessionLive` never applies, and the workflow
    // cascade, which settles a member of a settled `local_workflow`
    // coordinator — a Claude task type; OpenCode, Codex and Grok tasks are
    // `subagent`, so neither moves a row this function reads.
    const [folded] = foldSubagentActivities(agent.rows);
    if (folded === undefined || folded.agentKind !== "agent" || !TERMINAL_SUBAGENT_STATUSES.has(folded.status)) {
      continue;
    }
    const linkage = taskLinkageActivityFields(asRecord(agent.latest.payload) ?? {});
    delete linkage.status;
    delete linkage.error;
    linkage.agentKind = folded.agentKind;
    const owner = ownerOf(agent.start);
    starts.push({
      kind: "activity",
      id: input.nextId(),
      tone: agent.start.tone,
      activityKind: "task.started",
      summary: agent.start.summary,
      payload: {
        // The rows' own spelling, as a closer writes it.
        taskId: nonBlank(asRecord(agent.start.payload)?.taskId) ?? taskId,
        ...linkage,
        toolUseId: legacyLaunchId(taskId)
      },
      turnId: agent.start.turnId,
      ...(owner !== undefined ? { agentId: owner } : {}),
      createdAt: folded.updatedAt,
      updatedAt: folded.updatedAt
    });
  }
  return starts;
}
