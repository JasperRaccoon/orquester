// The `x.ai/*` extension surface of the Grok CLI's ACP transport.
//
// NOT generated from the upstream ACP schema — xAI publishes none. Every name and
// shape below was either observed in the captures under
// `apps/daemon/test/fixtures/grok/` (CLI 1.0.34: 2026-09-21, and the subagent,
// background-task and monitor captures of 2026-09-25) or is registered by T3 Code
// and kept here so the adapter tolerates it if this CLI starts sending it.
// Every method below was observed, always in the underscore spelling and with its
// params unwrapped; T3 also accepts them wrapped as `{ method, params }`.
//
// See ../../../../../test/fixtures/grok/README.md ("Protocol observations").

import type { SessionId, StopReason, ToolCallId } from "./schema";

/* ------------------------------------------------------------------ names */

/**
 * Every extension method may exist in a bare (`x.ai/…`) and an underscore-prefixed
 * (`_x.ai/…`) spelling. Dispatch is an exact string match, so BOTH must be
 * registered for each entry.
 */
export function xaiMethodSpellings(bare: string): readonly [string, string] {
  return [bare, `_${bare}`] as const;
}

/** Agent -> client extension REQUESTS (they expect a JSON-RPC result). */
export const XAI_EXTENSION_REQUESTS = {
  /**
   * Only fires when `GROK_ASK_USER_QUESTION=1` is in the child environment. A question carries no
   * `id`, so answers must be keyed by question text.
   */
  ask_user_question: "x.ai/ask_user_question",
  /**
   * Fires when the model calls the `exit_plan_mode` tool. `planContent` was populated with the full
   * plan markdown.
   */
  exit_plan_mode: "x.ai/exit_plan_mode",
} as const;

/** Agent -> client extension NOTIFICATIONS (no result). */
export const XAI_EXTENSION_NOTIFICATIONS = {
  /**
   * Races the `session/prompt` RPC; carries the authoritative stop reason. Always arrived 1-3 ms
   * BEFORE the RPC's result, never instead of it.
   */
  prompt_complete: "x.ai/session/prompt_complete",
  /**
   * Live private session events (see `XaiSessionUpdate`). A subagent's child session speaks on it
   * too, under the child's own sessionId. `retry_state` and `compaction_checkpoint` were read off
   * 1.0.3 sessions and are named by the 1.0.34 binary (observations 57-58).
   */
  session_notification: "x.ai/session_notification",
  /**
   * The same payload shape as `session_notification`, used only for `_meta.isReplay` frames during
   * `session/load`.
   */
  session_update: "x.ai/session/update",
  /**
   * A `{sessionId, update, _meta}` frame of its own when a shell command, or a monitor, is
   * backgrounded. Ties `tool_call_id` to `task_id`, and names the on-disk `output_file`. A
   * monitor's also carries `monitor_description`. Never sent for a subagent.
   */
  task_backgrounded: "x.ai/task_backgrounded",
  /**
   * A background shell's or monitor's end: `{update: {sessionUpdate, task_snapshot, will_wake}}`,
   * the snapshot with its final output, exit_code, signal and explicitly_killed (observation 39).
   * Sent in the session that owns the task: a subagent's own shell ends in the child's. Never sent
   * for a subagent.
   */
  task_completed: "x.ai/task_completed",
  /**
   * One line a monitor's command printed: `{update: {sessionUpdate, task_id, description,
   * event_text}}` (observation 41). The CLI then wakes the agent with it as a prompt of its own.
   */
  monitor_event: "x.ai/monitor_event",
  /**
   * A scheduled prompt (`/loop`, `scheduler_create`) created: `{update: {sessionUpdate, task_id,
   * prompt, human_schedule, next_fire_at}}`; `_meta` adds `x.ai/schedulerGeneration` and
   * `x.ai/schedulerRevision` (fixture 29, observation 52).
   */
  scheduled_task_created: "x.ai/scheduled_task_created",
  /**
   * One fire of it: the same fields and `subagent_id`, the detached background subagent the CLI
   * spawns itself to run it; its `subagent_spawned` follows (fixture 29).
   */
  scheduled_task_fired: "x.ai/scheduled_task_fired",
  /**
   * `{update: {sessionUpdate, task_id, reason}}`, `reason: "deleted"` after `scheduler_delete`
   * (fixture 29). Expiry after seven days is read off the docs, not captured.
   */
  scheduled_task_deleted: "x.ai/scheduled_task_deleted",
  /** A `SessionModelState`, identical in shape to `initialize`'s `_meta.modelState`. */
  models_update: "x.ai/models/update",
  /**
   * Server-pushed product settings: tips, announcements, campaigns, gating, permission_mode
   * (observed null).
   */
  settings_update: "x.ai/settings/update",
  /** Marketing announcements keyed by `gen`. Never surface these in the timeline. */
  announcements_update: "x.ai/announcements/update",
  /**
   * DANGER: echoes every configured MCP server INCLUDING its env values, i.e. the host's real
   * credentials. Must never be written to raw.ndjson unredacted.
   */
  mcp_servers_updated: "x.ai/mcp/servers_updated",
  /** `{total, connected, sessionId}` while MCP servers boot after `session/new`. */
  mcp_init_progress: "x.ai/mcp/init_progress",
  /** `{sessionId, name, source, status, reason, tools}`. */
  mcp_server_status: "x.ai/mcp/server_status",
  /**
   * `{sessionId, mcpToolCount, elapsedMs}`. Fires AFTER the first turn may already have completed.
   */
  mcp_initialized: "x.ai/mcp_initialized",
  /**
   * The prompt queue: how a steering prompt is visible before it starts running. A client's prompt
   * is listed in `entries` before it runs; a prompt the CLI starts on its own (a wake:
   * subagent-completed-*, task-completed-*, notifications-*) appears only as `runningPromptId`.
   */
  queue_changed: "x.ai/queue/changed",
  /** `{upserted: SessionRow[], removed: []}` with activity working|idle and a resident flag. */
  sessions_changed: "x.ai/sessions/changed",
} as const;

/* -------------------------------------------------------------- the shapes */

/**
 * `x.ai/ask_user_question` params. Observed verbatim on 1.0.34 (gated behind
 * `GROK_ASK_USER_QUESTION=1`); see README 16.
 */
export interface XaiAskUserQuestionParams {
  readonly sessionId: SessionId;
  readonly toolCallId: ToolCallId;
  readonly questions: ReadonlyArray<XaiAskUserQuestion>;
  /** Required in T3's decoder. */
  readonly mode: "default" | "plan";
}

export interface XaiAskUserQuestion {
  readonly id?: string;
  readonly question: string;
  readonly options: ReadonlyArray<XaiAskUserQuestionOption>;
  readonly multiSelect?: boolean | null;
}

export interface XaiAskUserQuestionOption {
  readonly label: string;
  readonly description?: string;
  readonly preview?: string;
  readonly id?: string;
}

/** `x.ai/exit_plan_mode` params. Observed verbatim on 1.0.34. */
export interface XaiExitPlanModeParams {
  readonly sessionId: SessionId;
  readonly toolCallId: ToolCallId;
  readonly planContent?: string | null;
}

/** `_x.ai/session/prompt_complete` params. */
export interface XaiPromptCompleteParams {
  readonly sessionId: SessionId;
  readonly promptId?: string;
  /** Observed values are the ACP `StopReason` set; `rate_limit` and `error` are T3's extras. */
  readonly stopReason?: StopReason | "rate_limit" | "error" | (string & {});
  readonly agentResult?: unknown;
}

/** Per-turn token accounting, as it appears in several places. */
export interface XaiUsage {
  readonly inputTokens: number;
  readonly outputTokens: number;
  readonly totalTokens: number;
  readonly cachedReadTokens?: number;
  readonly cacheCreationTokens?: number;
  readonly reasoningTokens?: number;
  readonly modelCalls?: number;
  readonly apiDurationMs?: number;
  /** USD * 1e9. 121_754_000 ticks = $0.121754. */
  readonly costUsdTicks?: number;
  readonly modelUsage?: { readonly [modelId: string]: XaiUsage };
  readonly numTurns?: number;
}

/** The private event channel's `update`: xAI's own vocabulary, which does NOT overlap the ACP `SessionUpdate` union. */
export type XaiSessionUpdate =
  | { readonly sessionUpdate: "model_changed"; readonly model_id: string; readonly reasoning_effort?: string }
  | {
      readonly sessionUpdate: "turn_completed";
      readonly prompt_id: string;
      readonly stop_reason: StopReason | (string & {});
      readonly usage?: XaiUsage;
      readonly elapsed_ms?: number;
    }
  | {
      readonly sessionUpdate: "response_completed";
      readonly usage?: {
        readonly input_tokens: number;
        readonly output_tokens: number;
        readonly cache_read_input_tokens?: number;
        readonly cache_creation_input_tokens?: number;
        readonly reasoning_tokens?: number;
      };
      readonly signature?: string;
    }
  | {
      readonly sessionUpdate: "tool_call_delta_chunk";
      readonly tool_call_id?: string;
      readonly tool_index: number;
      readonly name?: string;
      readonly arguments_delta?: string;
    }
  | {
      readonly sessionUpdate: "pending_interaction";
      readonly tool_call_id: string;
      /** `question` accompanies `_x.ai/ask_user_question` (README 33). */
      readonly kind: "permission" | "plan_approval" | "question" | (string & {});
    }
  | { readonly sessionUpdate: "interaction_resolved"; readonly tool_call_id: string }
  | {
      readonly sessionUpdate: "hook_run_started";
      readonly event_name: string;
      readonly prompt_id?: string;
      readonly tool_name?: string;
      readonly count: number;
    }
  | {
      readonly sessionUpdate: "hook_execution";
      readonly event_name: string;
      readonly prompt_id?: string;
      readonly tool_name?: string;
      readonly runs: ReadonlyArray<{
        readonly name: string;
        readonly status: { readonly status: string; readonly elapsed_ms?: number };
      }>;
    }
  | { readonly sessionUpdate: "background_tasks"; readonly tasks: ReadonlyArray<XaiBackgroundTask> }
  | {
      readonly sessionUpdate: "auto_compact_completed";
      readonly tokens_before: number;
      readonly tokens_after: number;
      readonly summary_preview?: string | null;
    }
  | { readonly sessionUpdate: "last_turn_summary"; readonly summary: string; readonly prompt_id?: string }
  | { readonly sessionUpdate: "session_summary_generated"; readonly session_summary: string }
  | XaiGoalUpdate
  | XaiSubagentSpawnedUpdate
  | XaiSubagentProgressUpdate
  | XaiSubagentFinishedUpdate
  | XaiRetryState
  | XaiCompactionCheckpoint
  | { readonly sessionUpdate: string; readonly [key: string]: unknown };

/**
 * `goal_updated` — the WHOLE state of the session's `/goal`, on every change
 * and again whenever its counters move; byte-identical repeats happen
 * (fixtures README observation 57). Shaped on a real goal session's persisted
 * `updates.jsonl`, written by 1.0.3 — 119 rows, which `session/load` replays
 * under `_x.ai/session/update` — and on 1.0.34's live frames on
 * `_x.ai/session_notification` (fixture 30, observation 53): `token_budget` on
 * every frame when the goal was set with one, `planning: true` while its
 * planner runs, `status: "budget_limited"` with `last_event:
 * "budget_exceeded"`, and `/goal clear` as `status: "cleared"` with `goal_id`
 * and `objective` emptied and NO `last_event`. The adapter reads it field by
 * field (`../../goal.ts`), never through this type.
 */
export interface XaiGoalUpdate {
  readonly sessionUpdate: "goal_updated";
  readonly goal_id: string;
  readonly objective: string;
  /**
   * Observed `active`, `complete` (1.0.3), `budget_limited` and `cleared`
   * (1.0.34); the binary also names the `*_paused` family and `blocked`.
   */
  readonly status: string;
  /** Observed `executing`, `idle`. */
  readonly phase: string;
  readonly tokens_used: number;
  readonly elapsed_ms: number;
  readonly total_deliverables: number;
  readonly completed_deliverables: number;
  readonly total_worker_rounds: number;
  readonly total_verify_rounds: number;
  readonly token_baseline: number;
  readonly finished_subagent_tokens: number;
  /**
   * Sticky: it names the LAST event, repeated on every frame until the next
   * one. Observed `goal_created`, `worker_completed`, `goal_completed`; the
   * rest are named by the binary (goals §3.3).
   */
  readonly last_event:
    | "goal_created"
    | "planning_completed"
    | "planning_failed"
    | "worker_started"
    | "worker_completed"
    | "worker_failed"
    | "context_rotated"
    | "goal_paused"
    | "goal_resumed"
    | "goal_completed"
    | "goal_cleared"
    | "budget_exceeded"
    | "premature_stop_detected"
    | (string & {});
  /** RFC 3339 with nanoseconds, e.g. `2026-08-31T11:16:34.622415836+00:00`. */
  readonly last_event_timestamp: string;
  readonly last_event_detail?: string;
  readonly planning?: boolean;
  /** While set, `last_classifier_verdict` is still the PREVIOUS verification's. */
  readonly verifying_completion?: boolean;
  readonly classifier_runs_attempted?: number;
  readonly classifier_max_runs?: number;
  readonly last_classifier_verdict?: "not_achieved" | "achieved" | (string & {});
  readonly last_classifier_details_path?: string;
  readonly token_budget?: number | null;
  readonly live_subagent_tokens?: number;
  readonly live_context_pct?: number;
  readonly live_turn_count?: number;
  readonly live_tool_call_count?: number;
}

// Two more kinds of a goal run's private traffic (fixtures README observation
// 58): not in the capture set, shaped on the rows of 1.0.3 sessions on this
// host, and named by the 1.0.34 binary. The adapter reads each field by field
// (`../../normalize.ts`), never through these types. The run's subagents and
// shells are the captured vocabulary below (`XaiSubagent*Update`,
// `XaiTaskSnapshot`).

/** The CLI retrying a failed model request; `attempt` restarts at 1 for the next request. */
export interface XaiRetryState {
  readonly sessionUpdate: "retry_state";
  /** Only `retrying` observed. */
  readonly type: string;
  readonly attempt: number;
  /** 15 in every observed row. */
  readonly max_retries: number;
  readonly reason: string;
}

/** The CLI's rewind checkpoint at a compaction boundary, just before `auto_compact_completed`. */
export interface XaiCompactionCheckpoint {
  readonly sessionUpdate: "compaction_checkpoint";
  readonly checkpoint_id: string;
  readonly prompt_index_at_compaction: number;
  /** Relative to the session directory: `compaction_checkpoints/<id>.json`. */
  readonly checkpoint_file: string;
  readonly schema_version: number;
  readonly created_at: string;
}

export interface XaiBackgroundTask {
  readonly task_id: string;
  readonly command: string;
  /** A monitor's `[monitor] <description>` (2026-09-25). */
  readonly display_command?: string;
  readonly description?: string;
  readonly cwd?: string;
  readonly kind: "bash" | "monitor" | (string & {});
  /** A killed shell was listed `failed` with `signal: "killed"` (fixture 18). */
  readonly status: "running" | "completed" | "failed" | "stopped" | (string & {});
  readonly started_at?: string;
  readonly ended_at?: string;
  readonly output_file?: string;
  readonly signal?: string | null;
}

/** The twenty-field `TaskSnapshot`, as captured (a shell's has no `display_command`). */
export interface XaiTaskSnapshot {
  readonly task_id: string;
  readonly command: string;
  readonly display_command?: string;
  readonly cwd?: string;
  readonly start_time?: { readonly secs_since_epoch: number; readonly nanos_since_epoch: number };
  readonly end_time?: { readonly secs_since_epoch: number; readonly nanos_since_epoch: number };
  readonly output?: string;
  readonly output_file?: string;
  readonly truncated?: boolean;
  readonly output_total_bytes?: number;
  readonly exit_code?: number | null;
  /** `"killed"` after `kill_command_or_subagent`. */
  readonly signal?: string | null;
  readonly completed?: boolean;
  readonly kind?: "bash" | "monitor" | (string & {});
  /** The model was waiting on it (a positive `timeout_ms` poll) when it ended. */
  readonly block_waited?: boolean;
  readonly explicitly_killed?: boolean;
  readonly kill_result_delivered?: boolean;
  readonly owner_session_id?: string;
  readonly description?: string;
  readonly is_backgrounded?: boolean;
}

/**
 * `subagent_spawned` on the parent's `_x.ai/session_notification` (fixtures
 * 15–23). `subagent_id` equals `child_session_id`: the child's own frames
 * arrive under that session id. A `resume_from` launch spawns a NEW id,
 * naming its source in `resumed_from` (fixture 17).
 */
export interface XaiSubagentSpawnedUpdate {
  readonly sessionUpdate: "subagent_spawned";
  readonly subagent_id: string;
  readonly attempt_id?: string;
  readonly parent_session_id?: string;
  readonly parent_prompt_id?: string;
  readonly child_session_id?: string;
  /** Captured: `general-purpose`; 1.0.3 goal sessions also `explore` (observation 58). */
  readonly subagent_type?: string;
  readonly description?: string;
  /** `"new"`, or `"resumed"` with `resumed_from`. */
  readonly effective_context_source?: string;
  readonly resumed_from?: string;
  /** 1.0.3 goal sessions only, on `explore` agents (observation 58). */
  readonly role?: string;
  /** 1.0.3 goal sessions, e.g. `read-only` (observation 58). */
  readonly capability_mode?: string;
  readonly model?: string;
  readonly agentAddress?: string;
}

/** `subagent_progress`: a heartbeat about every 10 s while the child runs, and after each of its tool calls. */
export interface XaiSubagentProgressUpdate {
  readonly sessionUpdate: "subagent_progress";
  readonly subagent_id: string;
  readonly attempt_id?: string;
  readonly parent_session_id?: string;
  readonly child_session_id?: string;
  readonly duration_ms?: number;
  readonly turn_count?: number;
  readonly tool_call_count?: number;
  readonly tokens_used?: number;
  readonly context_window_tokens?: number;
  readonly context_usage_pct?: number;
  readonly tools_used?: ReadonlyArray<string>;
  readonly error_count?: number;
}

/**
 * `subagent_finished`: the run's end, foreground or background. `output` on a
 * completed run; `error` (and no `output`) on a cancelled one.
 */
export interface XaiSubagentFinishedUpdate {
  readonly sessionUpdate: "subagent_finished";
  readonly subagent_id: string;
  readonly attempt_id?: string;
  readonly child_session_id?: string;
  /** Captured: `completed`, `cancelled`. */
  readonly status: string;
  readonly output?: string;
  readonly error?: string;
  readonly tool_calls?: number;
  readonly turns?: number;
  readonly duration_ms?: number;
  readonly tokens_used?: number;
  /** A background run's end wakes the parent (`subagent-completed-<id>`). */
  readonly will_wake?: boolean;
}

/** `_meta["x.ai/tool"]` on every `tool_call` / `tool_call_update`. */
export interface XaiToolMeta {
  readonly version: number;
  readonly name: string;
  /** Authoritative tool kind. `enter_plan` / `exit_plan` make plan detection exact. */
  readonly kind:
    | "execute"
    | "read"
    | "write"
    | "edit"
    | "search"
    | "list"
    | "enter_plan"
    | "exit_plan"
    | (string & {});
  readonly namespace: string;
  readonly label: string;
  readonly read_only: boolean;
  readonly input?: { readonly [key: string]: unknown };
}
