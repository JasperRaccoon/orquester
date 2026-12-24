/**
 * Agent host — orchestration (spec §3.1, §3.3, §3.4, §4.1 rules, §5.5, §6.2, §6.3).
 *
 * Ported from T3 Code (MIT):
 * `apps/server/src/orchestration/Layers/OrchestrationEngine.ts` (the serial
 * command queue, the receipt-first check, append + project + receipt in one
 * step and publication strictly after commit),
 * `apps/server/src/orchestration/decider.ts` (each command's invariants and the
 * event it decides to) and
 * `apps/server/src/orchestration/Layers/ProviderCommandReactor.ts` (session
 * ensure/restart, steering, the settle-then-interrupt order, the compaction
 * queue and the `provider.*.failed` activities).
 *
 * Two differences from T3, both deliberate:
 * - the command queue is **per thread**, not one global worker fiber: one slow
 *   provider must not stall every other tab (§3.1);
 * - a command's provider side effect runs on a second per-thread queue after
 *   the receipt has landed, because §6.2 requires `/turn` to answer as soon as
 *   the command is recorded and a provider-side failure to surface as a
 *   timeline row rather than an HTTP error.
 */

import {
  ACTIVITY_RETENTION_LIMIT,
  AGENT_ACTIVITY_RETENTION_LIMIT,
  AGENT_ACTIVITY_TOTAL_LIMIT,
  COMMANDS_ALLOWED_IN_ERROR_STATE,
  defaultRuntimeModeFor,
  GOAL_COMMAND_FAILED_ACTIVITY_KIND,
  GOAL_STATUS_ACTIVITY_KIND,
  IDENTITY_CHANGED_ACTIVITY_KIND,
  MAX_TURN_FILE_BYTES,
  MAX_TURN_IMAGE_BYTES,
  PROFILE_CHANGED_ACTIVITY_KIND,
  THREAD_HISTORY_DEFAULT_TURNS,
  THREAD_HISTORY_MAX_TURNS,
  THREAD_PROMPTS_DEFAULT_LIMIT,
  THREAD_SEARCH_MAX_RESULTS,
  applyDomainEvent,
  createEmptyThreadState,
  threadHeadOf,
  toThreadSnapshot,
  decodeHistoryCursor,
  deserializeFoldState,
  encodeHistoryCursor,
  isHistoricalRuntimeEvent,
  isPlanImplementationMessage,
  isUnfinishedGoal,
  agentAdapterLabel,
  agentModelLabel,
  continuationBudgetBytes,
  HANDOFF_PREAMBLE_BYTES,
  handoffBudgetBytes,
  handoffContextWindow,
  parseThreadLineage,
  recallablePromptText,
  SETTLED_TURN_STATES,
  TASK_STOP_FAILED_ACTIVITY_KIND,
  TASK_STOP_REQUESTED_ACTIVITY_KIND,
  slimActivityPayload,
  startedTurns,
  taskStopRefusal,
  turnOrdinal,
  type AgentAdapterId,
  type AgentChatCommandName,
  type AgentChatGoalSummary,
  type AgentGoal,
  type AttachmentRef,
  type ComposerContextRecord,
  type DomainEvent,
  type HistoryCursor,
  type InteractionMode,
  type ModelSelection,
  type PendingApproval,
  type PendingUserInput,
  type ProviderSession,
  type ProviderSessionBinding,
  type ProviderSessionBindingPatch,
  type ProviderSnapshot,
  type RuntimeEvent,
  type RuntimeMode,
  type ThreadActivityItem,
  type ThreadFoldState,
  type ForkHandoffSummary,
  type ThreadForkStrategy,
  type ThreadHead,
  type ThreadLineage,
  type ThreadHistoryBounds,
  type ThreadHistoryPage,
  type ThreadHistoryTurn,
  type ThreadItem,
  type ThreadItemOutputResponse,
  type ThreadItemOutputWindowQuery,
  type ThreadItemOutputWindowResponse,
  type ThreadPromptsResponse,
  type ThreadPromptTextResponse,
  type ThreadHeadQuery,
  type ThreadHeadResponse,
  type ThreadReadResponse,
  type ThreadReadWindow,
  type ThreadSearchResponse,
  type ThreadSessionState,
  type ThreadSessionStatus,
  type ThreadSnapshotPayload,
  type Turn,
  AGENT_CHAT_REPLAY_MAX_EVENTS,
  AGENT_CHAT_REPLAY_PAYLOAD_BUDGET_BYTES,
  AGENT_ROWS_FRAME_MAX_BYTES,
  AGENT_ROWS_ON_DEMAND,
  agentRowsFrameOf,
  omitOnDemandAgentRows,
  type AgentRowsFrame,
  type AgentRowsMode
} from "@orquester/api/agent-chat";

import type { AccountHome, HistoryImportProgress, ImageToolReference, McpAppOperation, McpAppReference } from "@orquester/api/agent-chat";
import {
  htmlRenderReferenceOfActivityPayload,
  IMAGE_GENERATION_ITEM_TYPE,
  imageToolReferenceOfActivityPayload,
  isHtmlRenderAttachmentId,
  mcpAppReferenceOfActivityPayload
} from "@orquester/api/agent-chat";
import {
  APPROVAL_ALREADY_ANSWERED_REASON,
  APPROVAL_ARRIVED_REASON,
  parseCausedBy,
  QUESTION_ALREADY_ANSWERED_REASON,
  REDIRECT_COMPACT_REASON,
  SUBAGENT_FEEDBACK_ATTACHMENTS_REASON,
  usageLimitNoticeOf
} from "@orquester/api/agent-chat";
import { IDLE_COMPACTION_SENT_BY, idleCompactionCandidateOf, type ThreadMessageSentBy } from "@orquester/api/agent-chat";
import { delegatePreviewOf, parseInterruptCause, STOP_CASCADED_ACTIVITY_KIND, stopCascadedSummary } from "@orquester/api/agent-chat";
import { runMcpAppRequest } from "../mcp-apps.ts";

import { stat } from "node:fs/promises";

import type {
  AdapterLogger,
  AgentAdapter,
  ApprovalResponseOptions,
  GoalCommandOptions,
  GoalCommandResult,
  HostGoalCommand,
  RollbackTarget,
  StartSessionInput
} from "../adapter.ts";
import {
  AUTO_CONTINUE_LOOP_MESSAGE,
  CONTINUATION_FAILED_MESSAGE,
  CONTINUATION_SEND_FAILED_MESSAGE,
  COMPACTION_FAILED_MESSAGE,
  CRASH_RESUME_LIMIT_MESSAGE,
  CRASH_RESUME_SUMMARY,
  crashResumeDetail,
  crashRevivalDetail,
  type AgentHostBackgroundTask,
  type AgentHostPendingWake,
  type CreateHostThreadRequest,
  type ForkHostThreadRequest,
  type ForkHostThreadResponse,
  type HostThreadCatalogResponse,
  type HostThreadProfile,
  type SetThreadIdentityRequest,
  type AppendThreadNoticeRequest,
  type SetThreadIdentityResponse
} from "../host-protocol.ts";
import type {
  AppendableDomainEvent,
  AppendResult,
  CaptureResult,
  CheckpointService,
  ForeignThreadRead,
  Ingestion,
  LivenessRegistry,
  ProviderSnapshotRegistry,
  ThreadStore
} from "../services.ts";
import {
  CheckpointRefUnavailableError,
  CheckpointTurnRangeError
} from "../checkpoints/index.ts";
import type { IndexedItemPosition, IndexedTurn, ThreadIndex } from "../index/index.ts";
import type { AgentHostThreadSummary, AgentHostThreadUsageLimits } from "../server/extra-routes.ts";
import { referencedTurnId } from "../index/turn-reference.ts";
import { slimActivityEvent } from "../ingestion/coalesce.ts";
import { bindingResumeCursor } from "../store/binding.ts";
import { joinToolOutput, toolOutputWindow } from "../store/tool-output.ts";
import { projectSnapshotActivities } from "../ingestion/index.ts";
import {
  AGENT_HOST_DEADLINES,
  DeadlineExceededError,
  GOAL_CONTINUATION_GRACE_MS,
  GOAL_HOLD_IDLE_MS,
  GOAL_HOLD_LEASE_MS,
  withDeadline
} from "../support/deadline.ts";
import { attachedFileLine } from "../adapters/attachment-lines.ts";
import { loadProfileManifest } from "../adapters/profile-manifest.ts";
import { isSessionProfileAgentId } from "@orquester/api";
import type { FetchLaunchProfile } from "./launch-profile.ts";
import {
  cancelledRequestActivity,
  createEventBuilder,
  describeFailure,
  makeActivity,
  type BuildEvent
} from "./events.ts";
import {
  AgentChatCommandError,
  commandRejected,
  compactionUnavailable,
  invalidCommand,
  isAgentChatCommandError,
  replayRecordedRejection,
  threadNotFound
} from "./errors.ts";
import { applyEventsChunked } from "./fold-ops.ts";
import {
  MAX_WAKE_DELIVERY_ATTEMPTS,
  PENDING_WAKE_EXPIRY_MS,
  WAKE_NOTE_SUMMARY,
  stoppedBackgroundWork,
  wakeConsumed,
  wakeExpired,
  wakeNoteDetail,
  wakePrompt,
  wakingTaskEnd,
  withWakeTask
} from "./pending-wake.ts";
import {
  backgroundWorkStoppedNotice,
  stoppedWorkNotice,
  legacyLaunchStarts,
  leftoverWorkClosings,
  leftRunningAfterHostStopNote,
  type LeftoverClosing
} from "./leftover-work.ts";
import {
  activeTopLevelWork,
  autoContinueChain,
  continuationRetryDelay,
  loopCapReached,
  mergeStoppedWork,
  namedLiveWork,
  promptlessAllowed,
  requestPending,
  revivalMarkFor,
  stopMarkFor,
  stoppedWorkFields,
  withAutoContinue
} from "./continuation-policy.ts";
import { continuationPrompt } from "./continuation-prompt.ts";
import {
  launchConfigFromRequest,
  parseHostThreadProfile,
  type LaunchConfigStore,
  type ThreadLaunchConfig
} from "./launch-config.ts";
import {
  createDeferred,
  createSerialQueue,
  systemClock,
  systemIdGen,
  type Clock,
  type Deferred,
  type IdGen,
  type SerialQueue
} from "./runtime-seams.ts";
import {
  autoCompactKeyOf,
  decideSessionRestart,
  identitySwitchRefusal,
  modelSelectionEquals,
  profileKeyOf,
  type BoundSessionShape,
  type DesiredSessionShape
} from "./session-policy.ts";
import {
  blockedProviderCommandMessage,
  COMPACT_COMMAND_TEXT,
  isHostNativeCompact,
  parseHostGoalCommand
} from "./slash.ts";
import { createTurnWatchdog, stalledTurnMessage, type TurnWatchdog } from "./turn-watchdog.ts";
import { checkMinimumVersion } from "./version-gate.ts";
import { trimToWireWindow, wireWindowCut } from "./wire-window.ts";
import {
  parseAnswers,
  parseApprovalDecision,
  parseAttachments,
  parseAttachmentsByQuestionId,
  parseComposerContext,
  parseDeclineApprovals,
  parseInteractionMode,
  parseModelSelection,
  parseOptionalTurnId,
  parseTaskId,
  parseRequestId,
  parseRuntimeMode,
  parseTargetTurnCount,
  parseTurnInput,
  requireBody,
  requireCommandId,
  idleCompactionOf
} from "./validate.ts";
import { isUsableConversationId, resumeCursorFor } from "./resume.ts";
import {
  buildContinuationTranscript,
  buildForkTranscript,
  continuationDetail,
  FORK_TRANSCRIPT_MAX_BYTES,
  parseForkContinuation,
  createMemoryForkHandoffStore,
  ForkRefusal,
  resolveForkCut,
  withForkHandoff,
  type ForkHandoffStore,
  type ResolvedForkCut
} from "./fork.ts";
import type { ForkHandoffRecord } from "@orquester/config";
import {
  createThreadOwnership,
  guardThreadWrites,
  hostRetiring,
  threadNotOwned,
  type ThreadOwnership
} from "./ownership.ts";
import { createRetirement, RETIRE_RELEASE_BACKSTOP_MS, type RetireLiveWork } from "./retire.ts";

// ---------------------------------------------------------------------------
// Dependencies
// ---------------------------------------------------------------------------

/** The snapshot registry, plus the change flag `agent.providers.changed` needs. */
type HostProviderSnapshotRegistry = ProviderSnapshotRegistry & {
  /** §7.7: an `auth.status {error}` from a turn must reach the snapshot. */
  applyAuthStatus?(adapterId: AgentAdapterId, event: RuntimeEvent): void;
  /** Monotonic; lets the daemon notice a host-triggered change (§6.4). */
  changeCount?(): number;
  refreshDetailed?(
    adapterId: AgentAdapterId,
    input?: { cwd?: string }
  ): Promise<{ snapshot: ProviderSnapshot; changed: boolean }>;
};

/**
 * The store plus the four optional members W2's implementation adds beyond the
 * `ThreadStore` seam: the parse message for a thread that could not be read,
 * the item read that serves a `GET …/items/:id` for a row the fold's retention
 * window already dropped, and the join of a tool call's streamed output that
 * serves `GET …/items/:id/output` — whole, or one window of it. Without the
 * last three the orchestrator reads `readAll` itself.
 */
export type HostThreadStore = ThreadStore & {
  threadError?(threadId: string): string | null;
  readItem?(threadId: string, itemId: string): Promise<ThreadItem | null>;
  /** One `readLog` joining a call's `tool.output` chunks (`store/tool-output.ts`). */
  readToolOutput?(threadId: string, itemId: string): Promise<ThreadItemOutputResponse | null>;
  /** One window of that join, from the store's incremental cache (`store/tool-output-cache.ts`). */
  readToolOutputWindow?(
    threadId: string,
    itemId: string,
    window: ThreadItemOutputWindowQuery
  ): Promise<ThreadItemOutputWindowResponse | null>;
  /**
   * Host updates (spec 2026-11-01 P2.3 R16): another host's thread off disk without a write or a
   * cache of it (`store/index.ts`); null when it does not exist. Absent: such a read is refused.
   */
  readThreadReadOnly?(threadId: string): Promise<ForeignThreadRead | null>;
  /** Host updates (P2.3 R17): the receipts another host wrote, taken in (`store/index.ts`). */
  refreshReceipts?(): Promise<void>;
};


/** How one thread read is projected (`readThread`). */
export interface ThreadReadOptions {
  /** `?window=recent`: a snapshot keeps the latest turns whole, the rest is load older (`wire-window.ts`). */
  window?: ThreadReadWindow;
  /** `?agentRows=on-demand`: a snapshot then leaves out the settled agents' on-demand rows. */
  agentRows?: AgentRowsMode;
}

export interface OrchestratorOptions {
  store: HostThreadStore;
  ingestion: Ingestion;
  checkpoints: CheckpointService;
  liveness: LivenessRegistry;
  snapshots: HostProviderSnapshotRegistry;
  /** Acquired before the command gate opens (§3.1) — never lazily imported (§8). */
  adapters: ReadonlyMap<AgentAdapterId, AgentAdapter>;
  logger: AdapterLogger;
  hostInstanceId: string;
  /** Registry id (`claude`, `codex`, …) → adapter id, from the catalog. */
  adapterForRefId(refId: string): AgentAdapterId | null;
  /** Absolute home dir for a thread's account (§3.1). Host-side only. */
  resolveHome(input: {
    /** So the resolver can consult that thread's §6.1 `homePath`. */
    threadId: string;
    adapter: AgentAdapterId;
    refId: string;
    accountId: string;
    home: "system" | "account";
  }): Promise<AccountHome>;
  /**
   * §3.3: whether the project continues its chats after a restart — per
   * project over a host-wide default that is **on** (spec 2026-11-01 R1).
   */
  continuationEnabled?(projectPath: string): boolean | Promise<boolean>;
  /** A tab the user closed: settled on the next boot, never continued (§3.3). */
  isThreadClosed?(threadId: string): boolean | Promise<boolean>;
  /**
   * Where the §6.1 `launchEnv`/`unsetEnv`/`homePath` are kept. The
   * daemon sends them once, at create; a session may be started much later by
   * lazy recovery or by the reconcile, so they must survive a host restart.
   */
  launchConfigs: LaunchConfigStore;
  /**
   * Where a transcript-handoff fork's conversation waits for the child's
   * first message (`fork-handoff.json`, spec 2026-10-14 §6). In memory when
   * absent (tests).
   */
  forkHandoffs?: ForkHandoffStore;
  clock?: Clock;
  ids?: IdGen;
  /**
   * The host-wide thread index (design 2026-09-23, C): a disposable cache of
   * turn boundaries and full text, fed from `commit` strictly after the log.
   * Absent or `available: false`, history answers 503 `INDEX_UNAVAILABLE`,
   * search answers `indexed: false`, and nothing else changes.
   */
  index?: ThreadIndex;
  /**
   * Told whenever the host interrupts a thread's turn — the user's Stop or
   * the stall watchdog — just before the adapter is: the session tools'
   * calls that turn was waiting on are aborted with it (design 2026-10-14
   * §1.1). Optional; must not throw.
   */
  onTurnInterrupt?: (threadId: string) => void;
  /**
   * Unified MCP design 2026-10-15 §9.3: true when the thread's live provider session advertises
   * another session-tool list than the daemon last pushed for the thread, and its provider cannot take
   * it in-session (`session-tools/index.ts` `needsRestart`). The ensure step then restarts it with
   * resume — only when no turn is running (a steer never restarts), so the change lands at the
   * thread's next idle point. Optional; must not throw.
   */
  sessionToolsStale?: (threadId: string) => boolean;
  /**
   * The user's autocompact limits for one adapter's models (`AgentPrefs.autoCompactLimits`), read
   * at every ensure so a change reaches a live chat at its next idle send.
   */
  autoCompactLimits?: (adapter: AgentAdapterId) => Promise<Readonly<Record<string, number>>>;
  /**
   * boxes (spec 2026-10-19 §8.3, §8.5): a live (not replayed) turn of a thread ended. A box
   * thread mirrors its provider transcript back and closes the turn's config-change set. Called
   * after the turn-end capture is queued; fire-and-forget, must not throw.
   */
  onTurnEnded?: (input: {
    threadId: string;
    adapter: AgentAdapterId;
    cwd: string;
    launch: ThreadLaunchConfig | null;
    resumeCursor: unknown;
  }) => void;
  /**
   * boxes (spec 2026-10-19 §8.3): a live (not replayed) turn of a thread started — one the host
   * dispatched or the provider's own. A box thread marks it in the daemon's config sync, so the
   * box changes the turn makes wait for its `onTurnEnded`. Fire-and-forget, must not throw.
   */
  onTurnStarted?: (input: { threadId: string; launch: ThreadLaunchConfig | null }) => void;
  /** A thread was deleted (after everything of it is freed): per-thread state elsewhere goes too. Must not throw. */
  onThreadDeleted?: (threadId: string) => void;
  /**
   * Agent Profiles (spec 2026-10-18 §5.6, §6.5): the daemon's current launch for a profile
   * thread, asked before every provider-session start (`launch-profile.ts`). Never throws.
   * Absent (tests, a host built without it): every start reads as "daemon unavailable" and
   * launches from the persisted profile only if its manifest still validates.
   */
  launchProfile?: FetchLaunchProfile;
  /**
   * Session-tool secrets (design 2026-10-14 §5, `session-tools/secret-redaction.ts`)
   * beyond ingestion's: `link` — a fork's child is masked with its parent's
   * values (called before the child's history replay); `maskValue` — an MCP
   * App's proxied answer, masked before it leaves for the client. Optional.
   */
  secrets?: {
    link(threadId: string, parentThreadId: string): void;
    maskValue(threadId: string, value: unknown): unknown;
  };
  /**
   * Host updates (spec 2026-11-01 P2.3, `ownership.ts`): which threads this host owns — the
   * boot's foreign threads, and while retiring its owned set. Absent: it owns every thread.
   */
  ownership?: ThreadOwnership;
  /** Host updates (P2.3 R19): a thread was released to the next host; its open streams end. Must not throw. */
  onThreadReleased?: (threadId: string) => void;
  /**
   * Host updates (P2.3 R17, P2.5 I4): stop the provider processes another host may have left for
   * a thread this host is adopting (`stopThreadProviderGroups`), before anything resumes it.
   * Never rejects. Absent: nothing is looked for (tests).
   */
  stopForeignProviderProcesses?: (threadId: string) => Promise<void>;
}

interface ThreadSubscription {
  /** Stamped events, in order, exactly as they were persisted. */
  onEvents(events: DomainEvent[]): void;
  /**
   * Where a resumed conversation's history replay stands. Told at once on
   * subscribing while one runs, then on every change; never persisted.
   */
  onHistoryImport?(progress: HistoryImportProgress): void;
}

// ---------------------------------------------------------------------------
// Per-thread runtime state
// ---------------------------------------------------------------------------

interface QueuedTurn {
  messageId: string;
  input: string;
  attachments: AttachmentRef[];
  interactionMode: InteractionMode;
  modelSelection?: ModelSelection;
}

interface ThreadRuntime {
  id: string;
  /** Decide + append + receipt, one at a time (§6.2 "Ordering"). */
  commands: SerialQueue;
  /** Provider work, one at a time (§3.1 "one command at a time"). */
  effects: SerialQueue;
  /**
   * Checkpoint capture, on its own queue: git work must never sit in front of
   * an interrupt, and a capture or diff failure never fails the turn (§5.4).
   */
  captures: SerialQueue;
  state: ThreadFoldState;
  /**
   * `continueAfterRestart` is head-only state: no domain event carries it, so
   * it lives in `meta.json` and is merged back onto every projected head.
   */
  continueAfterRestart: ThreadHead["continueAfterRestart"];
  /**
   * Crash-safe resume (§3.3), head-only like {@link continueAfterRestart}: the
   * running continuation this host started after the previous host stopped
   * unexpectedly, and how many such resumes in a row it is — so a turn that
   * keeps taking the host down is resumed a bounded number of times.
   */
  crashResumedTurn: ThreadHead["crashResumedTurn"];
  /**
   * Head-only like {@link continueAfterRestart}: a background task finished after the last turn
   * settled and the provider has not started the turn it wakes the agent with yet
   * (`pending-wake.ts`) — or, read off `meta.json`, one the previous host left undelivered.
   */
  pendingWake: ThreadHead["pendingWake"];
  /**
   * Host updates (spec 2026-11-01 R3), head-only like {@link continueAfterRestart}: the liveness
   * registry holds a subagent or background command of this thread — on `meta.json`, so a host
   * that dies with it running leaves the next boot a reason to fold the thread and revive it.
   */
  backgroundWorkLive: true | undefined;
  /** Host updates (R4), head-only: the automatic continues in a row (`continuation-policy.ts`). */
  autoContinues: ThreadHead["autoContinues"];
  /**
   * Host updates (R4), in memory: the turn the user's Stop asked to interrupt. A `/stop` that
   * finds that turn still running does not mark it: the user's Stop is not undone by a restart.
   */
  userInterruptedTurnId: string | null;
  /**
   * Goals §5.5, head-only like {@link continueAfterRestart}: the handover
   * found this thread's goal continuing, so this host resumes its provider
   * session after the gate opens — and the summary keeps the goal
   * `continuing` until then.
   */
  resumeGoalAfterRestart: true | undefined;
  /**
   * Goals §5.7, head-only like {@link resumeGoalAfterRestart}: this thread's
   * continuing goal is HELD for a deploy — paused between two of its turns —
   * and owed a resume. Set by this host's hold BEFORE its pause is sent, and
   * cleared again when the pause does not land (the thread joins `goalsHeld`
   * once it has); or read off `meta.json` for a hold the previous host handed
   * over. The goal reads `continuing` while it is set.
   */
  goalHeldForHandover: true | undefined;
  /** Head-only like {@link continueAfterRestart}: how this fork was carried over (`forkThread`). */
  forkStrategy: ThreadForkStrategy | undefined;
  /**
   * When this host last started a provider session for the thread (epoch ms),
   * or null. A (re)started session is an idle point a provider continues its
   * goal from (Codex, right after a resume), so it opens the
   * {@link GOAL_CONTINUATION_GRACE_MS} window as a settled turn does.
   */
  sessionStartedAt: number | null;
  /**
   * Goals §5.7: when this host last set a paused goal going again (epoch ms)
   * — a HELD goal it released or handed over, or the user's own `/goal
   * resume` — or null. A set that leaves a goal active is an idle point the
   * provider continues from (Codex, §3.2), exactly as a session start is, so
   * it opens the same grace — and through that grace the goal reads
   * continuing even while the fold still says `paused`, the provider's own
   * update being on its way ({@link goalJustResumed}); a Stop in that moment
   * still pauses it. The user's own goal action or Stop clears it.
   */
  goalResumedAt: number | null;
  /**
   * `binding.json` — the durable provider-session binding (§3.3, §4.1) and the
   * AUTHORITY for the resume cursor. `null` until the thread has one; the head's
   * cursor is the fallback for a thread written before bindings existed (§8).
   */
  binding: ProviderSessionBinding | null;
  eventsSinceHeadSave: number;
  /**
   * Events committed since the last fold snapshot (`state.json`) was written
   * (design 2026-09-23, A2) — or folded at load on top of the one read back.
   */
  eventsSinceSnapshot: number;
  /** When this runtime last wrote `state.json` (epoch ms); 0 until it has. */
  lastSnapshotAt: number;
  /**
   * `revertedTo` and `titleManual` exactly as the LOG derives them, advanced
   * inside `commit` with every batch. This — not the live pair below — is what
   * a fold snapshot carries in `extras`: the live `revertedTo` is lifted by
   * the runtime `turn.started` and armed only after the revert's append
   * returns, and the live `titleManual` is set only after the rename commits,
   * so a snapshot written inside the very commit that moved them would carry
   * the old value and a restart would lose the manual title or the late-
   * capture guard. A reload from snapshot + tail must equal a reload from the
   * whole log, and this is the value the whole log gives.
   */
  logDerived: LogDerived;
  compacting: boolean;
  queuedTurns: QueuedTurn[];
  /**
   * The interaction mode of the last `/turn` (§6.2: client-local, re-sent
   * with every turn). A message-mode answer starts or steers a turn without a
   * body of its own, so it inherits this rather than inventing a mode.
   */
  lastInteractionMode: InteractionMode;
  bound: BoundSessionShape | null;
  watchdog: TurnWatchdog | null;
  subscribers: Set<ThreadSubscription>;
  /**
   * §5.1: a thread directory that fails to parse marks **that thread** `error`
   * with the parse message; it never affects another thread or host startup.
   */
  parseError: string | null;
  /**
   * §5.1: a manual rename is NEVER overwritten by a provider retitle. A client
   * `PUT` carries a `commandId`; a provider retitle is appended by ingestion
   * with `commandId: null`, which is the discriminator.
   */
  titleManual: boolean;
  /** The §6.1 launcher env, loaded once with the thread. */
  launch: ThreadLaunchConfig | null;
  /**
   * E6: this thread resumes a conversation and has nothing of its own yet, so
   * the provider's history is still owed.
   *
   * Decided when the thread is loaded or created — NOT at session start: by
   * then the `/turn` that triggered the start has already appended its user
   * message, and an items-based test would never fire.
   */
  historyPending: boolean;
  /**
   * Non-null while `projectHistoryIfEmpty` replays the provider's history:
   * what the ingestion sink produced and has not committed yet. A long
   * conversation is hundreds of events, and committing each one alone (an
   * fsync, an index update and a client frame apiece) made a resume take
   * seconds; they land {@link HISTORY_IMPORT_CHUNK} at a time instead, in
   * the order the sink saw them.
   */
  historyBuffer: AppendableDomainEvent[] | null;
  /** The replay's progress while one runs (`reportHistoryImport`), else null. */
  historyImport: HistoryImportProgress | null;
  /**
   * Target of the most recent `thread.reverted`, until the next turn starts;
   * otherwise null.
   *
   * A capture that lands after a revert belongs to a turn the revert
   * truncated, and appending it raises `head.turnCount` past the target —
   * visibly undoing the rewind and leaving a checkpoint row with no turn. It
   * cannot be derived from the fold: after the revert the head's count and the
   * highest surviving checkpoint are equal again.
   *
   * The guard compares COUNTS, so it must end where the next genuine turn
   * begins: that turn is numbered `target + 1` (§5.5, turns count by order)
   * and would otherwise be dropped — and with it every turn after it, for the
   * life of the thread. A `turn.started` clears it (`consume`), and a host
   * restart re-derives it the same way (`advanceLogDerived`).
   */
  revertedTo: number | null;
  /**
   * Set once `captureBaseline` answers `null` — a non-git project skips
   * checkpoints silently (§5.4), and no placeholder may be written for it.
   */
  checkpointsUnavailable: boolean;
  deleted: boolean;
  /**
   * The requests the HOST closed itself while the adapter may still hold them
   * — a Stop's cancel (`settlePendingRequests`), a turn end's dismissal of a
   * stranded question (`settleStrandedQuestions`) — so the adapter's own
   * report of that closure is not written as a second row
   * (`repeatsHostClosure`). Insertion-ordered, capped at
   * {@link HOST_CLOSED_REQUESTS_LIMIT}.
   */
  hostClosedRequests: Set<string>;
  /**
   * A transcript-handoff fork's conversation (spec 2026-10-14 §6), as
   * `fork-handoff.json` holds it: `undefined` until read for this runtime,
   * `null` when there is none. Delivered once `deliveredTurnId` is set.
   */
  forkHandoff: ForkHandoffRecord | null | undefined;
}

/**
 * How many host-closed request ids a thread remembers. An id leaves with the
 * adapter's report of it, or when a new request reuses it; one whose report
 * never comes (an adapter that had already let go) is dropped oldest-first
 * past this, and the worst that costs is the old second row.
 */
const HOST_CLOSED_REQUESTS_LIMIT = 256;

/** A question's answers that answer nothing: none at all, or an empty record. */
function isUnanswered(answers: unknown): boolean {
  return (
    answers === undefined ||
    answers === null ||
    (typeof answers === "object" && !Array.isArray(answers) && Object.keys(answers).length === 0)
  );
}

const HEAD_SAVE_EVENT_INTERVAL = 50;

/** Events per commit while a resumed thread's history is replayed (`historyBuffer`). */
const HISTORY_IMPORT_CHUNK = 500;

/** Provider history events between two `history-import` progress frames. */
const HISTORY_IMPORT_PROGRESS_STEP = 100;

/**
 * Inside a long turn a fold snapshot is written once at least this many
 * events AND {@link FOLD_SNAPSHOT_MIN_INTERVAL_MS} have passed since the last
 * one (design 2026-09-23, A2); every session transition writes one anyway.
 */
const FOLD_SNAPSHOT_EVENT_INTERVAL = 200;

/**
 * The time half of the in-turn gate. Serializing a big thread's state blocks
 * the loop for ~160 ms (a 22 MiB `state.json`, measured on real logs), so a
 * subagent-heavy turn appending hundreds of events a minute must not write one
 * every 200 events — that is a loop-stalling, disk-churning loop.
 */
const FOLD_SNAPSHOT_MIN_INTERVAL_MS = 30_000;

/** `ThreadRuntime.logDerived`: the two derivations a fold snapshot carries in `extras`. */
interface LogDerived {
  revertedTo: number | null;
  titleManual: boolean;
}

const EMPTY_LOG_DERIVED: LogDerived = { revertedTo: null, titleManual: false };

/**
 * §3.4's "bounded grace window" on a queued turn start. A `pending` turn older
 * than this on a host that is only now starting belongs to a send that never
 * happened; anything shorter would settle a turn that is merely slow to reach
 * the provider.
 */
const PENDING_TURN_GRACE_MS = 5 * 60_000;

/**
 * Crash-safe resume (§3.3): how many automatic resumes in a row one piece of
 * work gets after unexpected host stops. A host that dies again while it
 * resumes — or during the resumed turn — counts on; past this the turn is
 * settled instead, so a turn that keeps taking the host down never loops.
 */
const MAX_CRASH_RESUME_ATTEMPTS = 2;

/** The runtime events that move the liveness registry (`liveness.ts` `transitionFor`). */
const LIVENESS_EVENT_TYPES: ReadonlySet<string> = new Set([
  "task.started",
  "task.progress",
  "task.updated",
  "task.completed",
  "session.exited"
]);

/**
 * Goals §5.7: the row a goal held for a deploy leaves on its timeline, the one
 * word the user gets for why a working goal stopped between two turns. It is a
 * `goal.status` row, like a `/goal status` answer, so it carries the payload
 * flag {@link GOAL_HELD_FOR_UPDATE_KEY} for a reader to tell the two apart by.
 */
const GOAL_HELD_FOR_UPDATE_SUMMARY =
  "Goal paused for an Orquester update. It resumes by itself once the agent host has restarted.";

/**
 * Goals §5.7: the payload key every `goal.status` row a deploy's hold writes
 * sets to `true` — {@link GOAL_HELD_FOR_UPDATE_SUMMARY} and
 * {@link GOAL_RESUME_FAILED_SUMMARY} alike, and the provider's own words when
 * it refuses the hold's resume. None of them answers a `/goal` the user sent,
 * which is what the MCP's wait for a `/goal` answer must not mistake them for.
 */
const GOAL_HELD_FOR_UPDATE_KEY = "heldForUpdate";

/**
 * Goals §5.7: the row that takes back the hold's promise when the resume it
 * promised did not happen — the provider failed or ran out of time, or the
 * held session could not be started again — and the goal stays paused.
 */
const GOAL_RESUME_FAILED_SUMMARY =
  "The goal could not be resumed after the update. Send /goal resume to continue it.";


/** Events that change `meta.json`'s own fields, so the head is rewritten. */
const HEAD_WRITING_EVENTS: ReadonlySet<string> = new Set([
  "thread.created",
  "thread.meta-updated",
  "thread.runtime-mode-set",
  "thread.session-set",
  "thread.turn-diff-completed",
  "thread.reverted",
  "thread.deleted"
]);

// ---------------------------------------------------------------------------
// The orchestrator
// ---------------------------------------------------------------------------

export interface Orchestrator {
  /** Resolves when the gate opens; rejects with the startup error (§3.1). */
  readonly ready: Promise<void>;
  openGate(): void;
  failGate(error: unknown): void;
  /** Queue until the gate opens, then run in arrival order (§3.1). */
  whenReady<T>(task: () => Promise<T>): Promise<T>;

  createThread(request: CreateHostThreadRequest): Promise<ThreadHead>;
  /** Thread lineage (spec 2026-10-14 §6): `POST /threads/:parentId/fork`. */
  forkThread(parentThreadId: string, request: ForkHostThreadRequest): Promise<ForkHostThreadResponse>;
  /**
   * `input.seed` marks a client auto-seeded title (§7.7): it is written like
   * any other, but leaves `titleManual` false so a provider retitle may still
   * replace it (§5.1). Only a title the USER typed is manual.
   */
  updateThread(threadId: string, input: { title?: string; seed?: boolean }): Promise<{ seq: number }>;
  /**
   * §3.4's account switch — and the Agent Profile switch (spec 2026-10-18
   * §5.3) — applied on the thread's next message.
   *
   * Serialised on the thread's own command queue and receipt-tracked by
   * `commandId`, exactly like a §6.2 command, but it starts **no** session: the
   * `ensureSession` step on the next `/turn` sees the changed `accountKey`
   * (reason `"account"`) or `profileKey` (reason `"profile"`), restarts and
   * carries the resume cursor.
   */
  setIdentity(threadId: string, request: SetThreadIdentityRequest): Promise<SetThreadIdentityResponse>;
  /**
   * `POST /threads/:id/notice`: one `runtime.warning` row the daemon writes on the thread's
   * timeline (a busy account switch that failed after stopping the work). Receipt-tracked by
   * `commandId` on the thread's command queue; starts nothing.
   */
  appendNotice(threadId: string, request: AppendThreadNoticeRequest): Promise<{ seq: number }>;
  deleteThread(threadId: string): Promise<void>;

  command(
    threadId: string,
    name: AgentChatCommandName,
    body: unknown
  ): Promise<{ seq: number }>;

  /**
   * The §6.3 read. With `window: "recent"` — asked for by a client on the stream or on
   * `GET …/thread` (`ThreadReadWindow`) — a snapshot keeps only the latest turns whole and leaves the settled turns before
   * them to `readHistory` (`recentSnapshotOf`); with `agentRows: "on-demand"` (`?agentRows=on-demand`) it then
   * leaves out the settled agents' on-demand rows (`omitOnDemandAgentRows`, `@orquester/api`'s `agent-rows.ts`).
   * Both are steps of the projection, in that order; a replay is the same either way.
   */
  readThread(threadId: string, afterSeq?: number, options?: ThreadReadOptions): Promise<ThreadReadResponse>;
  /**
   * The `agent-rows` frame of `agentIds` over the thread's fold as it stands NOW
   * (`agentRowsFrameOf`), or null for a thread this host has not loaded. Synchronous on
   * purpose: an open stream writes it in the same step it builds it, so every event at or
   * below its `seq` has already been offered to that stream (`stream.ts`).
   */
  agentRowsFrame(threadId: string, agentIds: readonly string[]): AgentRowsFrame | null;
  /**
   * The thread's head (`threadHeadOf`, `@orquester/api`'s `thread-head.ts`) from the in-memory fold:
   * the same answer the daemon derives from a snapshot at the same `seq`, without serialising the
   * retained window.
   */
  readThreadHead(threadId: string, query: ThreadHeadQuery): Promise<ThreadHeadResponse>;
  /**
   * A page of turns OLDER than the retained window (design 2026-09-23, C):
   * their turn rows from the index, their items folded from exactly the log
   * bytes they span. Throws `INDEX_UNAVAILABLE` (503) without a usable index.
   */
  readHistory(
    threadId: string,
    query: { before?: string; turns?: number; windowCut?: string }
  ): Promise<ThreadHistoryPage>;
  /** Full-text search over every indexed thread; `indexed: false` without an index. */
  searchThreads(query: { q: string; limit: number; projectPath?: string }): ThreadSearchResponse;
  /**
   * The thread's own prompts, newest first, read from the index — the whole
   * thread, not the retained window (the right rail's History), and only once
   * the index holds all of it. `indexed: false, catchingUp: true` while it
   * catches up; `indexed: false` without a usable index, or for a thread it
   * will not catch up before the host restarts; throws `INDEX_UNAVAILABLE`
   * (503) when a read failed.
   */
  readPrompts(
    threadId: string,
    query: { before?: string; limit?: number }
  ): Promise<ThreadPromptsResponse>;
  /**
   * What the thread's LIVE session loaded (`AgentAdapter.sessionCatalog`): `live: false` when
   * there is no live session, its adapter has no such read, or the read failed or timed out.
   * Throws `THREAD_NOT_FOUND` for a thread that does not exist. Never starts a session.
   */
  readCatalog(threadId: string): Promise<HostThreadCatalogResponse>;
  /**
   * One of those prompts' whole normalised text; null when the index holds
   * the whole thread and this is not one of its prompts. Throws
   * `INDEX_UNAVAILABLE` (503) whenever the index cannot say.
   */
  readPromptText(threadId: string, messageId: string): Promise<ThreadPromptTextResponse | null>;
  readItem(threadId: string, itemId: string): Promise<ThreadItem | null>;
  /**
   * `POST …/mcp-apps/:operation` (spec 2026-10-14 §3): one request of the MCP
   * App a completed tool row of this thread carries, through the thread's
   * live provider session (`mcp-apps.ts`). Throws `AgentChatCommandError`s.
   */
  mcpAppRequest(threadId: string, operation: McpAppOperation, body: unknown): Promise<unknown>;
  /**
   * `GET …/items/:itemId/output`: the streamed output of the tool call the item
   * belongs to, joined from the log; null when the item names no call.
   */
  readToolOutput(threadId: string, itemId: string): Promise<ThreadItemOutputResponse | null>;
  /**
   * `GET …/items/:itemId/output?offset=&maxBytes=`: one UTF-8 window of that
   * join; null when the item names no call.
   */
  readToolOutputWindow(
    threadId: string,
    itemId: string,
    window: ThreadItemOutputWindowQuery
  ): Promise<ThreadItemOutputWindowResponse | null>;
  readTurnDiff(
    threadId: string,
    turnCount: number,
    options?: { ignoreWhitespace?: boolean }
  ): Promise<{ fromTurnCount: number; toTurnCount: number; diff: string } | null>;
  summary(threadId: string): AgentHostThreadSummary | null;

  subscribe(threadId: string, subscription: ThreadSubscription): Promise<() => void>;

  providers(): ProviderSnapshot[];
  /**
   * Monotonic counter of snapshot changes. The daemon polls it to publish
   * `agent.providers.changed` for a change the HOST noticed on its own — a CLI
   * upgraded underneath it, a login gone stale — which no client request would
   * otherwise reveal.
   */
  providersChangeCount(): number;
  refreshProvider(
    adapterId: AgentAdapterId,
    input?: { cwd?: string }
  ): Promise<{ provider: ProviderSnapshot; changed: boolean }>;

  /**
   * `GET /health` — the drain-restart of §3.1 waits on `activeTurnThreadIds`
   * AND `backgroundWorkThreadIds`: a subagent fleet or a background shell that
   * outlives its turn is work a host restart would kill.
   */
  liveThreadIds(): string[];
  activeTurnThreadIds(): string[];
  backgroundWorkThreadIds(): string[];
  /**
   * `GET /health` `pendingWakes`: every thread whose background task finished after its last
   * turn settled, on a provider that is about to start a turn by itself for it, with no turn
   * started since (`ThreadHead.pendingWake`, `pending-wake.ts`). The drain waits on these too.
   */
  pendingWakes(): AgentHostPendingWake[];
  /** `GET /health` `backgroundTasks`: every live background task, for the pending-restart view. */
  backgroundTasks(): AgentHostBackgroundTask[];
  /**
   * The host's teardown begins (`main.ts` `stop()`, before any adapter is stopped): background
   * work the teardown stops from here on is named in the chat by {@link stop}, since no process
   * is left to say so. Idempotent.
   */
  beginTeardown(): void;

  /**
   * Goals §5.7, `POST /goals/hold`: a deploy's drain is waiting. Renews the
   * hold lease to `GOAL_HOLD_LEASE_MS` from now and — once continuing goals
   * are all that is left in the drain's way — pauses every continuing goal
   * between its turns, marked so the next host resumes it (or this one, when
   * the lease runs out). While other work is in the way it holds nothing new,
   * and lets go of a held goal that has sat idle behind that work for
   * `GOAL_HOLD_IDLE_MS`. Answers every thread held after the request.
   */
  holdContinuingGoals(): Promise<string[]>;

  /**
   * Goals §5.7, `POST /goals/resume-sessions`: the other half of a legacy
   * handover. The daemon stopped these Codex threads' sessions at a turn
   * boundary on a host from before the goal hold — which cannot pause a goal —
   * so a deploy could go ahead, their goals still active in Codex's own
   * store. Each is marked as a §5.5 handover marks a continuing goal
   * (`resumeGoalAfterRestart`) and its session resumed after the gate
   * WITHOUT a turn: Codex continues the goal by itself. Answers the threads
   * it took — a thread this host does not know, or one deleted, is skipped.
   */
  resumeGoalSessionsAfterHandover(threadIds: readonly string[]): Promise<string[]>;

  /**
   * Agent profile §4.8, `POST /opencode/recycle-idle`: the OpenCode adapter's
   * `recycleIdleServers`, or nothing recycled when no adapter serves it.
   */
  recycleIdleOpenCodeServers(input?: { poolKey?: string }): Promise<{ recycled: number; deferred: number }>;
  /**
   * Unified MCP §12.1: a thread's provider session started with its MCP denials degraded (the
   * daemon could not be asked and nothing is known for its launch): one `runtime.warning` row, so
   * it is never silent. Fire and forget; a thread not loaded is skipped. Never throws.
   */
  noteSessionToolsWarning(threadId: string, detail: string): void;

  /**
   * Host updates (spec 2026-11-01 P2.3 R18, `retire.ts`): `POST /retire` — keep the threads with
   * live work, release every other one, refuse new threads. Answers the owned set; repeatable.
   */
  retire(): Promise<string[]>;
  /** P2.3 R21, `POST /unretire`: every released thread is served here again. Answers the threads taken back and kept. */
  unretire(): Promise<string[]>;
  /**
   * P2.3 R17, `POST /threads/:id/adopt`: a foreign thread brought in exactly as the boot brings in
   * a thread from a stopped host (`reconcileThread`), then its index caught up. False when it was
   * not foreign. Idempotent; a repeat waits for the adoption in flight.
   */
  adoptThread(threadId: string): Promise<boolean>;
  /** P2.3 R20: while retiring, the threads still owned; else null. */
  ownedThreadIds(): string[] | null;
  /** True between `/retire` and `/unretire`. */
  isRetiring(): boolean;
  /**
   * P2.3 R16, R19: the gate of one thread-scoped request (`ThreadOwnership.enter`): 409
   * `THREAD_NOT_OWNED` for a thread this host does not own; else counted in flight until the
   * returned exit runs.
   */
  enterThread(threadId: string, options?: { readsForeign?: boolean }): Promise<() => void>;

  /** §3.3 step 1, for an intentional stop. Returns the threads it marked. */
  markThreadsForContinuation(): Promise<string[]>;
  clearContinuationMarkers(threadIds: readonly string[]): Promise<void>;

  /** §3.3, run before the gate opens. Never throws. */
  reconcile(): Promise<void>;
  /** Consume one adapter's event stream. Forked once per adapter at startup. */
  consume(adapter: AgentAdapter): Promise<void>;
  /** Flush every queue — the drain seam tests wait on instead of sleeping (§9). */
  drain(): Promise<void>;
  stop(): Promise<void>;
  /**
   * `IngestionOptions.threadContext` (§5.1 title rule, §3.3 restart): the
   * head's session state, plus whether the user renamed the thread.
   */
  threadContext(threadId: string): { session?: ThreadSessionState; titleManual?: boolean } | null;
  /**
   * `IngestionOptions.placeholderCheckpoint` (§5.4): the turn count a
   * `turn.diff.updated` placeholder would take, or `null` when there is no git
   * repo, a real checkpoint already covers the turn, or the turn is not the
   * running one.
   */
  placeholderCheckpoint(input: {
    threadId: string;
    turnId: string;
  }): { turnCount: number } | null;
  /**
   * `IngestionOptions.onAccountEvent` (§5.1): `auth.status` and
   * `account.rate-limits.updated` are not thread facts — they update the
   * provider snapshot. The adapter is resolved from the thread's head.
   */
  onAccountEvent(event: RuntimeEvent): void;
  /** The adapter serving a thread, or null when it is not loaded. */
  adapterForThread(threadId: string): AgentAdapterId | null;
  /**
   * The §6.1 launcher env for a loaded thread. `main.ts` reads it when it
   * builds a provider child's environment (§3.1).
   */
  launchConfig(threadId: string): ThreadLaunchConfig | null;
  /**
   * Agent Profiles, `GET /profiles/leases`: the prepared directories of every live provider
   * session and every session start in flight (spec 2026-10-18 §6.5) — what the daemon's GC
   * must never delete. Deduplicated.
   */
  profileLeases(): string[];
  /**
   * The launcher env of a loaded thread in this project or working directory.
   *
   * OpenCode runs **one server per project**, shared by its threads (§3.2), so
   * the child that needs the env belongs to no single thread. Every thread of
   * one project launches from the same registry entry, so any of their configs
   * is the right one; the newest is used so a re-created tab wins.
   */
  launchConfigForCwd(cwd: string): ThreadLaunchConfig | null;
  /**
   * Where `createIngestion({sink})` delivers translated domain events (§5.1).
   * They are appended through the store, in order, on the thread's own command
   * queue, so an ingestion append can never interleave with a command's.
   */
  ingestionSink(threadId: string, events: AppendableDomainEvent[]): Promise<void>;
}

export function createOrchestrator(options: OrchestratorOptions): Orchestrator {
  const clock = options.clock ?? systemClock;
  const ids = options.ids ?? systemIdGen;
  const buildEvent: BuildEvent = createEventBuilder({ clock, ids });
  const { ingestion, checkpoints, liveness, snapshots, logger } = options;
  // Host updates (P2.3, P2.5 I1): no write of a thread this host does not own reaches the disk.
  const ownership = options.ownership ?? createThreadOwnership();
  const store = guardThreadWrites(options.store, ownership);
  const launchConfigs = guardThreadWrites(options.launchConfigs, ownership);
  const forkHandoffs = guardThreadWrites(options.forkHandoffs ?? createMemoryForkHandoffStore(), ownership);

  const runtimes = new Map<string, ThreadRuntime>();
  // §3.1: a background task is live until its work ends — and only the
  // adapter that runs it can tell (`AgentAdapter.backgroundTaskLive`).
  liveness.setProbe((threadId, taskId) => {
    const adapterId = runtimes.get(threadId)?.state.head?.adapter;
    const adapter = adapterId !== undefined ? options.adapters.get(adapterId) : undefined;
    return adapter?.backgroundTaskLive?.(threadId, taskId);
  });
  /**
   * §6.1 / E5: which thread owns a provider conversation.
   *
   * Two tabs resuming one provider thread would advance one cursor from two
   * processes — the invariant §3.1 spends a whole paragraph on. The provider's
   * own id is only knowable once a session announces it (`thread.started`), so
   * the map is fed from there and cleared when the thread stops or is deleted.
   * In memory only: after a host restart nothing is live, which is correct.
   */
  const providerThreadOwners = new Map<string, string>();
  /** In-flight `loadRuntime` calls, memoised so two never build two runtimes. */
  const loadingRuntimes = new Map<string, Promise<ThreadRuntime>>();
  /**
   * The lazy boot (design 2026-09-23, A1): threads the §3.3 reconcile judged
   * NOT orphaned from `meta.json` alone, and therefore did not fold. The
   * stale-pending-turn settle the reconcile used to run on every one of them
   * at boot runs instead on the thread's first load, before anyone can see
   * it (`loadRuntime`).
   */
  const bootSettlePending = new Set<string>();
  const gate: Deferred<void> = createDeferred<void>();
  const gateQueue = createSerialQueue();
  let gateOpen = false;
  let stopped = false;

  // -------------------------------------------------------------------------
  // The readiness gate (§3.1 "Readiness is a gate, not a race")
  // -------------------------------------------------------------------------

  const whenReady = <T>(task: () => Promise<T>): Promise<T> => {
    if (gateOpen) {
      return task();
    }
    // Commands that arrive before the gate opens are queued and run in arrival
    // order once it resolves; if startup fails, the gate is failed with that
    // error and every queued and subsequent command answers with it rather
    // than hanging (§3.1). One at a time, like T3's single command worker.
    return gateQueue.run(async () => {
      await gate.promise;
      return task();
    });
  };

  const openGate = (): void => {
    if (gateOpen) return;
    gateOpen = true;
    gate.resolve();
    // Goals §5.5: what the reconcile collected, after readiness — never on it.
    startGoalResumes();
  };

  const failGate = (error: unknown): void => {
    gate.reject(error);
  };

  // -------------------------------------------------------------------------
  // Thread runtimes
  // -------------------------------------------------------------------------

  const adapterFor = (adapterId: AgentAdapterId): AgentAdapter => {
    const adapter = options.adapters.get(adapterId);
    if (!adapter) {
      throw new Error(`No adapter registered for '${adapterId}'.`);
    }
    return adapter;
  };

  /**
   * One runtime per thread, even under concurrent first-touches.
   *
   * The normal tab-open flow issues `GET …/thread` and `GET …/events`
   * together, and the stream's `subscribe` runs concurrently with the read. If
   * both miss the cache and both build a runtime, the second `runtimes.set`
   * discards the first — and with it the `subscribers` set the stream just
   * registered on, so that tab renders its snapshot and never updates again.
   * The loser's command queue is also no longer the serialising one, which
   * lets two `commit()`s interleave on one thread.
   *
   * So the in-flight promise is memoised **synchronously**, before the first
   * await — the same shape `ProviderSnapshotRegistry.ensureWorkspaceSnapshot`
   * uses. The entry is dropped in a `finally`, on success and failure alike:
   * the resolved runtime is in `runtimes` by then, and a transient read error
   * must not poison the thread for the life of the host.
   */
  const loadRuntime = (threadId: string): Promise<ThreadRuntime> => {
    // Host updates (P2.3 R16): another host's thread is never folded here.
    if (ownership.isForeign(threadId)) return Promise.reject(threadNotOwned(threadId));
    const existing = runtimes.get(threadId);
    if (existing) {
      return Promise.resolve(existing);
    }
    const inFlight = loadingRuntimes.get(threadId);
    if (inFlight) {
      return inFlight;
    }
    const load = buildRuntime(threadId)
      .then(async (runtime) => {
        // `deleteThread` evicts the in-flight entry as its last act, so an
        // entry that is no longer ours means the thread was deleted while this
        // read was in flight. Caching it now would resurrect a runtime whose
        // store directory is gone — the class V1 §10 #5 names. The caller still
        // gets its object; it is simply not published.
        //
        // Defensive, deliberately: `deleteThread` holds the runtime in
        // `runtimes` across all of its awaits, so today every concurrent
        // `loadRuntime` hits the cache and no load is actually in flight at the
        // eviction — which is also why this has no test that could fail without
        // it. It costs one comparison and closes the class if that ordering
        // ever changes.
        if (loadingRuntimes.get(threadId) !== load) {
          return runtime;
        }
        // A1: the boot-time settle this thread was spared, run BEFORE the
        // runtime is published. Every concurrent caller awaits this same
        // promise, so the first thing anyone can see of the thread — a read,
        // a stream's snapshot, a command's decide — is already settled.
        if (bootSettlePending.delete(threadId)) {
          await settleOnFirstLoad(runtime);
        }
        runtimes.set(threadId, runtime);
        return runtime;
      })
      .finally(() => {
        loadingRuntimes.delete(threadId);
      });
    loadingRuntimes.set(threadId, load);
    return load;
  };

  /**
   * One thread's fold state, off disk: `state.json` plus the log's tail when
   * the snapshot still matches the log, the whole log otherwise (design
   * 2026-09-23, A2). The log is the only authority — a snapshot that is
   * missing, corrupt, another version, another thread's, or no longer a
   * prefix of the log is discarded and the log is folded from the top. Either
   * way the fold yields to the event loop every 500 events (invariant 7).
   */
  const foldFromDisk = async (
    threadId: string
  ): Promise<{
    state: ThreadFoldState;
    derived: LogDerived;
    /** Events folded here — on top of the snapshot, or all of them. */
    folded: number;
    /** Byte length of the log the state covers; null when it is not known. */
    logBytes: number | null;
    truncated: boolean;
  }> => {
    const snapshot = await loadUsableSnapshot(threadId);
    if (snapshot !== null) {
      const tail = await store.readEventsFrom(threadId, {
        byteOffset: snapshot.logBytes,
        afterSeq: snapshot.seq
      });
      // A cut at the very line the snapshot points at, or a log that ends
      // exactly there but on another sequence, is a log that is not the one
      // the snapshot was taken of.
      const stale =
        tail.mismatch ||
        (tail.truncated && tail.events.length === 0) ||
        (tail.events.length === 0 && (await store.lastSeq(threadId)) !== snapshot.seq);
      if (!stale) {
        return {
          state: await applyEventsChunked(snapshot.state, tail.events),
          derived: advanceLogDerived(snapshot.derived, tail.events),
          folded: tail.events.length,
          logBytes: tail.logBytes,
          truncated: tail.truncated
        };
      }
      logger.info("agent-host: the fold snapshot no longer matches the log; folding the log", {
        threadId,
        snapshotSeq: snapshot.seq
      });
    }

    const whole = await store.readEventsFrom(threadId, { byteOffset: 0, afterSeq: 0 });
    if (!whole.mismatch) {
      return {
        state: await applyEventsChunked(createEmptyThreadState(), whole.events),
        derived: advanceLogDerived(EMPTY_LOG_DERIVED, whole.events),
        folded: whole.events.length,
        logBytes: whole.logBytes,
        truncated: whole.truncated
      };
    }
    // A log that does not open on seq 1 cannot be read by position at all; it
    // is folded exactly as it always was, and never snapshotted.
    const tail = await store.readAll(threadId);
    return {
      state: await applyEventsChunked(createEmptyThreadState(), tail.events),
      derived: advanceLogDerived(EMPTY_LOG_DERIVED, tail.events),
      folded: tail.events.length,
      logBytes: null,
      truncated: tail.truncated
    };
  };

  /**
   * `state.json`, validated beyond what the store checks: the state must
   * deserialize field-wise, be this thread's, sit at the file's own `seq`, and
   * carry the orchestrator's `extras`. Anything else is a cache miss, never an
   * error — the log is folded instead.
   */
  const loadUsableSnapshot = async (
    threadId: string
  ): Promise<{ state: ThreadFoldState; seq: number; logBytes: number; derived: LogDerived } | null> => {
    let file: Awaited<ReturnType<ThreadStore["loadFoldSnapshot"]>>;
    try {
      file = await store.loadFoldSnapshot(threadId);
    } catch (error) {
      logger.warn(`agent-host: failed to read the fold snapshot of ${threadId}`, error);
      return null;
    }
    if (file === null) {
      return null;
    }
    const state = deserializeFoldState(file.state);
    const derived = parseLogDerived(file.extras);
    if (
      state === null ||
      derived === null ||
      state.seq !== file.seq ||
      state.head?.id !== threadId ||
      !Number.isSafeInteger(file.logBytes) ||
      file.logBytes < 0
    ) {
      logger.info("agent-host: discarding an unusable fold snapshot", { threadId });
      return null;
    }
    return { state, seq: file.seq, logBytes: file.logBytes, derived };
  };

  /**
   * Write `state.json` for the runtime as it stands, off the command path:
   * fire-and-forget on the store's own per-thread queue, a failure logged and
   * nothing else. `logBytes` must be the log's length right after the last
   * event `runtime.state` holds — the caller's append result, or the read it
   * folded.
   */
  const writeFoldSnapshot = (runtime: ThreadRuntime, logBytes: number): void => {
    runtime.eventsSinceSnapshot = 0;
    // A deleted thread's directory is about to go, and a headless state is no
    // thread at all.
    if (runtime.deleted || runtime.state.head === null) {
      return;
    }
    runtime.lastSnapshotAt = clock.now().getTime();
    const failed = (error: unknown): void => {
      logger.warn(`agent-host: failed to write the fold snapshot for ${runtime.id}`, error);
    };
    try {
      void store
        .saveFoldSnapshot({
          threadId: runtime.id,
          seq: runtime.state.seq,
          logBytes,
          state: runtime.state,
          extras: {
            revertedTo: runtime.logDerived.revertedTo,
            titleManual: runtime.logDerived.titleManual
          }
        })
        .catch(failed);
    } catch (error) {
      failed(error);
    }
  };

  /**
   * Host updates (spec 2026-11-01 P2.3 R16): another host's thread, read in place — its whole log
   * folded from the file (a trailing line still being written ignored), its head and binding read
   * off disk — through the store's write-free read (`readThreadReadOnly`), which touches none of
   * its caches, cuts no torn tail and writes nothing. For a read that creates a thread here (a fork
   * of a parent a retiring host still serves); the view is never published and never written.
   */
  const readForeignThread = async (
    threadId: string
  ): Promise<{
    loaded: Awaited<ReturnType<typeof foldFromDisk>>;
    head: ThreadHead | null;
    binding: ProviderSessionBinding | null;
  }> => {
    const read = await store.readThreadReadOnly?.(threadId);
    if (read === undefined || read === null || read.head === null) throw threadNotFound(threadId);
    return {
      loaded: {
        state: await applyEventsChunked(createEmptyThreadState(), read.events),
        derived: advanceLogDerived(EMPTY_LOG_DERIVED, read.events),
        folded: read.events.length,
        logBytes: null,
        truncated: read.truncated
      },
      head: read.head,
      binding: read.binding
    };
  };

  const buildRuntime = async (threadId: string, readOnly = false): Promise<ThreadRuntime> => {
    const foreign = readOnly ? await readForeignThread(threadId) : null;
    const loaded = foreign?.loaded ?? (await foldFromDisk(threadId));
    const state = loaded.state;
    const persistedHead = foreign !== null ? foreign.head : await store.loadHead(threadId).catch(() => null);
    const binding = foreign !== null ? foreign.binding : await store.loadBinding(threadId).catch(() => null);
    const launch = await launchConfigs.load(threadId).catch(() => null);
    const runtime: ThreadRuntime = {
      id: threadId,
      commands: createSerialQueue(),
      effects: createSerialQueue(),
      captures: createSerialQueue(),
      state,
      continueAfterRestart: persistedHead?.continueAfterRestart,
      crashResumedTurn: persistedHead?.crashResumedTurn,
      pendingWake: persistedHead?.pendingWake,
      backgroundWorkLive: persistedHead?.backgroundWorkLive === true ? true : undefined,
      autoContinues: persistedHead?.autoContinues,
      userInterruptedTurnId: null,
      resumeGoalAfterRestart: persistedHead?.resumeGoalAfterRestart === true ? true : undefined,
      goalHeldForHandover: persistedHead?.goalHeldForHandover === true ? true : undefined,
      forkStrategy: persistedHead?.forkStrategy,
      sessionStartedAt: null,
      goalResumedAt: null,
      binding,
      eventsSinceHeadSave: 0,
      eventsSinceSnapshot: loaded.folded,
      // Nothing written yet by this runtime: the first write is never delayed.
      lastSnapshotAt: 0,
      logDerived: loaded.derived,
      compacting: false,
      queuedTurns: [],
    lastInteractionMode: "default",
      bound: null,
      watchdog: null,
      subscribers: new Set(),
      parseError: store.threadError?.(threadId) ?? null,
      launch,
      // A resumed thread with no timeline of its own still owes its history —
      // including after a host restart, when nothing replayed it the first time.
      historyPending:
        (state.items ?? []).length === 0 &&
        (bindingResumeCursor(binding) ?? state.head?.session.resumeCursor) !== undefined,
      historyBuffer: null,
      historyImport: null,
      // Both as the log leaves them (§5.1, §5.5): a restart re-derives them.
      revertedTo: loaded.derived.revertedTo,
      titleManual: loaded.derived.titleManual,
      checkpointsUnavailable: false,
      deleted: state.deleted,
      hostClosedRequests: new Set(),
      forkHandoff: undefined
    };
    // A long fold is paid once: the next load of this thread starts from here,
    // even if it is never written to again — an idle open tab would otherwise
    // be folded from the top on every host restart (the upgrade to snapshots
    // starts with none at all). Never for a log cut at a malformed line.
    if (
      !readOnly &&
      loaded.logBytes !== null &&
      !loaded.truncated &&
      loaded.folded >= FOLD_SNAPSHOT_EVENT_INTERVAL
    ) {
      writeFoldSnapshot(runtime, loaded.logBytes);
    }
    return runtime;
  };

  const headOf = (runtime: ThreadRuntime): ThreadHead | null => {
    const head = runtime.state.head;
    return head ? withHeadOnlyState(runtime, head) : null;
  };

  /**
   * The head-only state, merged onto a projected head (§3.3, goals §5.5,
   * §5.7, a fork's strategy) — so every head rewrite, whoever triggers it,
   * carries it.
   */
  const withHeadOnlyState = (runtime: ThreadRuntime, head: ThreadHead): ThreadHead =>
    runtime.continueAfterRestart === undefined &&
    runtime.crashResumedTurn === undefined &&
    runtime.pendingWake === undefined &&
    runtime.backgroundWorkLive === undefined &&
    runtime.autoContinues === undefined &&
    runtime.resumeGoalAfterRestart === undefined &&
    runtime.goalHeldForHandover === undefined &&
    runtime.forkStrategy === undefined
      ? head
      : {
          ...head,
          ...(runtime.continueAfterRestart !== undefined
            ? { continueAfterRestart: runtime.continueAfterRestart }
            : {}),
          ...(runtime.crashResumedTurn !== undefined ? { crashResumedTurn: runtime.crashResumedTurn } : {}),
          ...(runtime.pendingWake !== undefined ? { pendingWake: runtime.pendingWake } : {}),
          ...(runtime.backgroundWorkLive === true ? { backgroundWorkLive: true } : {}),
          ...(runtime.autoContinues !== undefined ? { autoContinues: runtime.autoContinues } : {}),
          ...(runtime.resumeGoalAfterRestart === true ? { resumeGoalAfterRestart: true } : {}),
          ...(runtime.goalHeldForHandover === true ? { goalHeldForHandover: true } : {}),
          ...(runtime.forkStrategy !== undefined ? { forkStrategy: runtime.forkStrategy } : {})
        };

  const requireHead = (runtime: ThreadRuntime): ThreadHead => {
    const head = headOf(runtime);
    if (!head || runtime.deleted) {
      if (runtime.parseError !== null && !runtime.deleted) {
        // The thread exists but its log could not be read: that thread alone
        // is in error, and the message says why (§5.1).
        throw commandRejected(`This thread could not be read: ${runtime.parseError}`);
      }
      throw threadNotFound(runtime.id);
    }
    return head;
  };

  const publish = (runtime: ThreadRuntime, events: DomainEvent[]): void => {
    if (events.length === 0) return;
    for (const subscriber of [...runtime.subscribers]) {
      try {
        subscriber.onEvents(events);
      } catch (error) {
        logger.warn("agent-host: thread subscriber failed", error);
      }
    }
  };

  /**
   * Tell the thread's streams where its history replay stands, so a resumed
   * tab shows a loading screen rather than an empty thread. `done` ends it.
   */
  const reportHistoryImport = (runtime: ThreadRuntime, progress: HistoryImportProgress): void => {
    runtime.historyImport = progress.phase === "done" ? null : progress;
    for (const subscriber of [...runtime.subscribers]) {
      try {
        subscriber.onHistoryImport?.(progress);
      } catch (error) {
        logger.warn("agent-host: thread subscriber failed", error);
      }
    }
  };

  const saveHeadNow = async (runtime: ThreadRuntime): Promise<void> => {
    const head = headOf(runtime);
    if (!head) return;
    runtime.eventsSinceHeadSave = 0;
    try {
      await store.saveHead(head);
    } catch (error) {
      logger.warn(`agent-host: failed to persist meta.json for ${runtime.id}`, error);
    }
  };

  /**
   * The one write path. Events, their projection and (when given) the receipt
   * land in one step, and nothing is published until they have.
   */
  const commit = async (
    runtime: ThreadRuntime,
    events: AppendableDomainEvent[],
    receipt?: { commandId: string; status: "accepted" | "rejected"; error?: AgentChatCommandError }
  ): Promise<{ seq: number; events: DomainEvent[] }> => {
    const result = await store.append({
      threadId: runtime.id,
      events,
      ...(receipt
        ? {
            receipt: {
              commandId: receipt.commandId,
              threadId: runtime.id,
              status: receipt.status,
              acceptedAt: clock.nowIso(),
              ...(receipt.error
                ? {
                    error: {
                      code: receipt.error.code,
                      message: receipt.error.message,
                      ...(receipt.error.detail !== undefined
                        ? { detail: receipt.error.detail }
                        : {})
                    }
                  }
                : {})
            }
          }
        : {})
    });
    for (const event of result.events) {
      runtime.state = applyDomainEvent(runtime.state, event);
      if (event.type === "thread.deleted") {
        runtime.deleted = true;
      }
    }
    runtime.logDerived = advanceLogDerived(runtime.logDerived, result.events);
    runtime.eventsSinceHeadSave += result.events.length;
    runtime.eventsSinceSnapshot += result.events.length;
    observeIndex(runtime, result);
    publish(runtime, result.events);
    // Host updates (P2.3 R19): a write may end a retiring host's last live work on the thread.
    retirement.poke(runtime.id);
    // Rewritten every 50 events and on every head-shaped change (§5.1). A
    // session transition always writes: the §3.3 reconcile reads `meta.json`
    // alone, so a head that lagged behind the log would make a live turn look
    // settled on the next boot.
    const headChanged = result.events.some((event) => HEAD_WRITING_EVENTS.has(event.type));
    // A2: `state.json` on every session transition — the same head-shaped
    // changes, a turn settling above all — so a restart right after a long
    // turn folds almost nothing; inside a long turn only once both 200 events
    // and 30 s have passed, because serializing a big state stalls the loop.
    // Never awaited: the store writes it on the thread's own queue.
    const snapshotDue =
      headChanged ||
      (runtime.eventsSinceSnapshot >= FOLD_SNAPSHOT_EVENT_INTERVAL &&
        clock.now().getTime() - runtime.lastSnapshotAt >= FOLD_SNAPSHOT_MIN_INTERVAL_MS);
    // Not mid-import: the replay's chunks would each serialize the growing
    // state; the `thread.session-set` that ends the start writes one anyway.
    if (result.events.length > 0 && snapshotDue && runtime.historyBuffer === null) {
      writeFoldSnapshot(runtime, result.logBytes);
    }
    if (runtime.eventsSinceHeadSave >= HEAD_SAVE_EVENT_INTERVAL || headChanged) {
      await saveHeadNow(runtime);
    }
    return result;
  };

  /**
   * C: hand the index what just landed, with the byte positions the store
   * wrote it at. Strictly after the append returned — the index is a cache of
   * the log and may lag it after a crash, never lead it (invariant 4) — and
   * never allowed to fail the command whose events are already on disk.
   */
  const observeIndex = (runtime: ThreadRuntime, result: AppendResult): void => {
    const index = options.index;
    const head = runtime.state.head;
    if (index === undefined || head === null || result.events.length === 0) {
      return;
    }
    try {
      index.observe({
        threadId: runtime.id,
        projectPath: head.projectPath,
        title: head.title,
        events: result.events,
        positions: result.positions
      });
    } catch (error) {
      logger.warn(`agent-host: the thread index could not take ${runtime.id}'s events`, error);
    }
  };

  /** Append outside a command (ingestion, provider failures, reconcile). */
  const append = (runtime: ThreadRuntime, events: AppendableDomainEvent[]): Promise<{ seq: number }> =>
    runtime.commands.run(async () => {
      if (events.length === 0) {
        return { seq: runtime.state.seq };
      }
      return commit(runtime, events);
    });

  const appendActivity = async (
    runtime: ThreadRuntime,
    input: {
      id?: string;
      kind: string;
      summary: string;
      detail?: string;
      tone?: ThreadActivityItem["tone"];
      turnId?: string | null;
      requestId?: string;
      payload?: Record<string, unknown>;
    }
  ): Promise<void> => {
    const createdAt = clock.nowIso();
    const activity = makeActivity({
      id: input.id ?? ids.eventId(),
      tone: input.tone ?? "error",
      activityKind: input.kind,
      summary: input.summary,
      payload: {
        ...(input.detail !== undefined ? { detail: input.detail } : {}),
        ...(input.requestId !== undefined ? { requestId: input.requestId } : {}),
        ...(input.payload ?? {})
      },
      turnId: input.turnId ?? runtime.state.head?.session.activeTurnId ?? null,
      createdAt
    });
    await append(runtime, [
      buildEvent(runtime.id, "thread.activity-appended", { activity }, { occurredAt: createdAt })
    ]);
  };

  /**
   * §5.1: between a `/turn` command and the provider's first `turn.started` the
   * turn exists as a **pending row**, and that row is *adopted* when the id
   * arrives — never settled. A `ready` session state published in that window
   * settles it (`settledTurnStateForSessionStatus("ready") === "completed"`),
   * so one user message grows two turn rows and every ambient surface reads
   * `completed` milliseconds after the user pressed send.
   *
   * `startSession` already maps its own `ready` to `starting` for exactly this
   * reason; this applies the same rule to every writer, including the events
   * ingestion translates from the adapter's own `session.state.changed`.
   */
  const coerceSessionForPendingTurn = (
    runtime: ThreadRuntime,
    session: ThreadSessionState
  ): ThreadSessionState => {
    if (session.status !== "ready" || session.activeTurnId !== null) {
      return session;
    }
    const hasUnstartedTurn = (runtime.state.turns ?? []).some(
      (turn) => turn.state === "pending" && turn.startedAt === null
    );
    return hasUnstartedTurn ? { ...session, status: "starting" } : session;
  };

  const sessionStateEquals = (left: ThreadSessionState, right: ThreadSessionState): boolean =>
    left.status === right.status &&
    left.activeTurnId === right.activeTurnId &&
    (left.lastError ?? null) === (right.lastError ?? null) &&
    (left.providerThreadId ?? null) === (right.providerThreadId ?? null) &&
    left.resumeCursor === right.resumeCursor;

  /**
   * `occurredAt` is the clock's unless given — only a settle of a turn whose
   * process died before the host could see it end gives one
   * ({@link crashSettleAt}).
   *
   * `force` appends the session even when it is unchanged: the one caller is
   * a settle whose whole point is the turn it ends, not a new session state
   * — a stale `pending` turn behind a session that already reads `stopped`
   * (`settleStalePendingTurns`); any session-set that leaves `running`
   * settles every unsettled turn (`sessionSetTurns` in `fold.ts`).
   */
  const persistSession = async (
    runtime: ThreadRuntime,
    session: ThreadSessionState,
    options: { occurredAt?: string; force?: boolean } = {}
  ): Promise<void> => {
    const next = coerceSessionForPendingTurn(runtime, session);
    // An unchanged republish is pure noise on every open stream, and it is the
    // republish — not a real transition — that produced the phantom row above.
    if (options.force !== true && sessionStateEquals(currentSession(runtime), next)) {
      return;
    }
    await append(runtime, [
      buildEvent(
        runtime.id,
        "thread.session-set",
        { session: next },
        options.occurredAt !== undefined ? { occurredAt: options.occurredAt } : {}
      )
    ]);
  };

  const currentSession = (runtime: ThreadRuntime): ThreadSessionState =>
    runtime.state.head?.session ?? { status: "idle", activeTurnId: null };

  /**
   * Goals §5.5: the thread's goal is CONTINUING — `active` in the fold, on an
   * adapter whose provider starts its next turn by itself
   * (`goals.continuesAcrossTurns`, Codex) — so the gaps between its turns are
   * not idle. Whether a provider process is there to start that turn is each
   * caller's own question ({@link sessionIsLive}).
   */
  const goalContinues = (runtime: ThreadRuntime, adapter: AgentAdapter | undefined): boolean =>
    runtime.state.goal?.status === "active" &&
    adapter?.capabilities.goals?.continuesAcrossTurns === true;

  /**
   * A provider session this host serves for the thread — the child is there
   * and the head does not say `stopped` or `error`, whatever the provider
   * still holds.
   */
  const sessionIsLive = (
    runtime: ThreadRuntime,
    head: ThreadHead,
    adapter: AgentAdapter | undefined
  ): boolean =>
    adapter !== undefined &&
    adapter.hasSession(runtime.id) &&
    head.session.status !== "stopped" &&
    head.session.status !== "error";

  /**
   * Goals §5.7: the thread's goal is HELD for a deploy — paused by this host
   * between two of its turns, or by the host before it with the resume still
   * owed ({@link ThreadRuntime.goalHeldForHandover}) — on an adapter whose
   * provider continues goals by itself. The fold reads `paused` once the
   * provider has answered the pause, or still `active` while that update is
   * on its way. Any other status means the goal ended, blocked or hit a limit
   * during its final turn: nothing will set it going again, so it holds
   * nothing up.
   */
  const goalHeld = (runtime: ThreadRuntime, adapter: AgentAdapter | undefined): boolean => {
    if (runtime.goalHeldForHandover !== true) return false;
    if (adapter?.capabilities.goals?.continuesAcrossTurns !== true) return false;
    return heldGoalMayGoOn(runtime);
  };

  /**
   * Goals §5.7: a held goal's fold status still owes it a resume — `paused`
   * once the provider's update of the hold's pause has landed, or `active`
   * while that update trails the pause's reply (or never came: the host
   * stopped first). Any other status is the goal having ended, blocked or hit
   * a limit, which nothing sets going again. Which of the first two the
   * PROVIDER holds is its own word to give: the resume asks it
   * (`onlyIfPaused`).
   */
  const heldGoalMayGoOn = (runtime: ThreadRuntime): boolean => {
    const status = runtime.state.goal?.status;
    return status === "paused" || status === "active";
  };

  /**
   * Goals §5.7: a paused goal this host has just set going again — a held
   * goal it released or handed over, or the user's own `/goal resume`. A
   * held goal's marks go the moment the provider answers the resume, but the
   * fold reads `paused` until the provider's own update lands — neither
   * {@link goalHeld} nor {@link goalContinues} sees it then, and a summary
   * poll in that moment would raise "finished" and a push. So it reads
   * continuing while the fold still says `paused`, for as long as the grace of
   * that resume lasts, on a live session (a session that failed or stopped
   * since masks nothing), and a Stop then still pauses it. The user's own
   * goal action or Stop ends it at once (`goalResumedAt` cleared).
   */
  const goalJustResumed = (
    runtime: ThreadRuntime,
    head: ThreadHead,
    adapter: AgentAdapter | undefined
  ): boolean =>
    runtime.goalResumedAt !== null &&
    adapter?.capabilities.goals?.continuesAcrossTurns === true &&
    runtime.state.goal?.status === "paused" &&
    sessionIsLive(runtime, head, adapter) &&
    clock.now().getTime() - runtime.goalResumedAt < GOAL_CONTINUATION_GRACE_MS;

  /**
   * Goals §4.7, §5.5, §5.7: the goal is CONTINUING right now — the summary's
   * `continuing`, and the one expression the account-switch gate and the
   * `/compact` advice read too, so none of them can disagree with what the
   * tab shows. Either the goal is held for a deploy ({@link goalHeld}) —
   * whatever the fold and the session say, since only its handover (or the
   * lease's end) keeps it from going on — or this host has just set a held
   * goal going again ({@link goalJustResumed}), or it continues
   * ({@link goalContinues}), and either
   * - a restart's resume is still owed (the mark), whatever the session says; or
   * - a provider session is live, AND a turn is running or the provider is
   *   still inside {@link GOAL_CONTINUATION_GRACE_MS} of an idle point it
   *   continues from — its last turn settling, its session (re)starting, or
   *   this host setting a held goal going again.
   *
   * The grace is what keeps a continuation that never starts from reading as
   * "working" forever. Read against the clock on every call: the summary poll
   * sees it end with no event.
   */
  const goalContinuingNow = (
    runtime: ThreadRuntime,
    head: ThreadHead,
    adapter: AgentAdapter | undefined
  ): boolean => {
    // First: a held goal reads `paused`, and every check below would take the
    // pause for the end of the work — the settled final turn would raise a
    // "finished" stamp and a push in the middle of a deploy. The same holds
    // for the moment after this host resumed one, before the fold knows.
    if (goalHeld(runtime, adapter) || goalJustResumed(runtime, head, adapter)) return true;
    if (!goalContinues(runtime, adapter)) return false;
    if (runtime.resumeGoalAfterRestart === true) return true;
    if (!sessionIsLive(runtime, head, adapter)) return false;
    if (turnIsActive(runtime)) return true;
    const idleSince = lastContinuationPoint(runtime);
    return idleSince !== null && clock.now().getTime() - idleSince < GOAL_CONTINUATION_GRACE_MS;
  };

  /**
   * The latest idle point a provider continues a goal from, or null (epoch
   * ms): its last turn settling, its session (re)starting, or this host
   * setting a held goal going again (goals §5.7).
   */
  const lastContinuationPoint = (runtime: ThreadRuntime): number | null => {
    const points = [
      lastTurnSettledAt(runtime) ?? Number.NaN,
      runtime.sessionStartedAt ?? Number.NaN,
      runtime.goalResumedAt ?? Number.NaN
    ].filter((point) => Number.isFinite(point));
    return points.length === 0 ? null : Math.max(...points);
  };

  /** When the thread's latest turn settled (epoch ms), or null — none, or still running. */
  const lastTurnSettledAt = (runtime: ThreadRuntime): number | null => {
    const turns = runtime.state.turns ?? [];
    const settledAt = Date.parse(turns[turns.length - 1]?.completedAt ?? "");
    return Number.isFinite(settledAt) ? settledAt : null;
  };

  // -------------------------------------------------------------------------
  // The provider session binding (§3.3, §4.1) — the cursor's real home
  // -------------------------------------------------------------------------

  /**
   * The ONE way this process writes the binding. Field-wise by construction:
   * whatever the patch omits is left exactly as it was persisted, so a caller
   * that knows nothing about the cursor cannot erase it — which is precisely
   * what `thread.session-set` did to the head.
   *
   * Never throws: a binding that cannot be written costs at worst one resume
   * (the head's carried-forward cursor is still there), and failing a turn over
   * it would be strictly worse.
   *
   * *T3: `ProviderService.ts:1053-1076` (`upsertSessionBinding`).*
   */
  const upsertBinding = async (
    runtime: ThreadRuntime,
    patch: ProviderSessionBindingPatch
  ): Promise<void> => {
    const adapter = runtime.state.head?.adapter ?? runtime.binding?.adapter;
    if (adapter === undefined) return;
    try {
      runtime.binding = await store.upsertSessionBinding({
        threadId: runtime.id,
        adapter,
        patch
      });
    } catch (error) {
      logger.warn(`agent-host: failed to persist the session binding for ${runtime.id}`, error);
    }
  };

  /**
   * The cursor to resume from: the binding's, else the head's.
   *
   * The fallback is the §8 rollback boundary in one expression — a thread
   * written before `binding.json` existed, or one whose binding could not be
   * read, still resumes from what `meta.json` recorded. It is also why nothing
   * here ever writes `resumeCursor: null`: a binding that says "no cursor" and
   * a binding that has not learned one yet must not be told apart by the read
   * path, or a status-only write would strand a thread that has a head cursor.
   *
   * *T3: `ProviderService.ts:1462-1466` — `input.resumeCursor ?? persistedBinding.resumeCursor`.*
   */
  const persistedResumeCursor = (runtime: ThreadRuntime, head: ThreadHead): unknown =>
    bindingResumeCursor(runtime.binding) ?? head.session.resumeCursor;

  // -------------------------------------------------------------------------
  // Session lifecycle (§3.4 + §4.1 lazy recovery)
  // -------------------------------------------------------------------------

  const desiredShapeFor = (
    runtime: ThreadRuntime,
    head: ThreadHead,
    autoCompactLimits: Readonly<Record<string, number>>
  ): DesiredSessionShape => ({
    adapter: head.adapter,
    runtimeMode: head.runtimeMode,
    cwd: head.cwd,
    accountKey: `${head.home}:${head.accountId}`,
    modelSelection: head.modelSelection,
    // The profile comes off `launch.json`, the daemon's resolved answer, as the
    // launch env and home do.
    profileKey: profileKeyOf(runtime.launch?.profile),
    autoCompactKey: autoCompactKeyOf(head.adapter, head.modelSelection.model, autoCompactLimits)
  });

  const mapSessionStatus = (
    status: ProviderSession["status"],
    pendingTurnStart: boolean
  ): ThreadSessionStatus =>
    // A `ready` session with a turn start pending is reported as `starting`, so
    // the UI never shows idle between the restart and the send
    // (*T3: `ProviderCommandReactor.ts:734-750`*).
    pendingTurnStart && status === "ready" ? "starting" : status;

  const stopStaleSessions = async (runtime: ThreadRuntime, keep: AgentAdapterId): Promise<void> => {
    // One live session per thread: a resume cursor must never be advanced by
    // two processes (*T3: `ProviderService.ts:1362-1394`*).
    for (const [adapterId, adapter] of options.adapters) {
      if (adapterId === keep) continue;
      if (!adapter.hasSession(runtime.id)) continue;
      try {
        await adapter.stopSession(runtime.id);
      } catch (error) {
        logger.warn(`agent-host: failed to stop stale ${adapterId} session`, error);
      }
    }
  };

  /**
   * What makes a thread busy for a session restart, or null when it is idle: the status light's
   * "not idle" (`resolveSidebarThreadStatus`: a turn running, an approval or question open, live
   * subagents or monitors) plus a goal its provider is continuing. A restart kills all of it.
   * The turn is read off the session alone, not `turnIsActive`: the send that asks is itself a
   * turn on its way.
   */
  const restartBlocker = (
    runtime: ThreadRuntime,
    head: ThreadHead,
    adapter: AgentAdapter | undefined
  ): "turn" | "request" | "background" | "goal" | null => {
    const live = currentSession(runtime);
    if (live.activeTurnId !== null || live.status === "running") return "turn";
    if (requestPending(runtime.state.pending)) return "request";
    if (liveness.liveness(runtime.id) !== null) return "background";
    if (goalContinuingNow(runtime, head, adapter)) return "goal";
    return null;
  };

  /**
   * §3.4: "the check runs on the send path, not beside it". Either returns the
   * live session or restarts it and rebinds, and only then does the caller
   * send. Nothing else starts sessions.
   */
  const ensureSession = async (
    runtime: ThreadRuntime,
    opts: { pendingTurnStart?: boolean; rewind?: RollbackTarget } = {}
  ): Promise<ProviderSession> => {
    // Read before the head: nothing may move between the checks below and the start or the send.
    const autoCompactLimits = (await options.autoCompactLimits?.(requireHead(runtime).adapter)) ?? {};
    const head = requireHead(runtime);
    const adapter = adapterFor(head.adapter);
    const desired = desiredShapeFor(runtime, head, autoCompactLimits);
    const pendingTurnStart = opts.pendingTurnStart === true;

    // A session the thread reads as `error` is never reused: a message sent
    // into it (the one command `decide` lets through) restarts it from the
    // cursor. Its provider is usually gone already (a host restart); one that
    // still runs is stopped first — as a restart, never the user's end, so what
    // its agent left running survives, as it does every other restart.
    if (currentSession(runtime).status === "error") {
      runtime.bound = null;
      if (adapter.hasSession(runtime.id)) {
        try {
          await adapter.stopSession(runtime.id);
        } catch (error) {
          logger.warn("agent-host: failed to stop an errored session before restarting it", error);
        }
      }
    }

    const bound = runtime.bound;
    if (bound && adapter.hasSession(runtime.id) && bound.session.status !== "stopped") {
      const decision = decideSessionRestart({
        desired,
        bound,
        capabilities: adapter.capabilities
      });
      // Unified MCP §9.3: a session-tool list the session cannot take in-session, carrying the
      // cursor.
      if (!decision.restart && options.sessionToolsStale?.(runtime.id) === true) {
        decision.restart = true;
        decision.reasons.push("sessionTools");
      }
      // The session itself asks for a fresh process (`AgentAdapter.wantsSessionRestart`), carrying
      // the cursor.
      if (!decision.restart && adapter.wantsSessionRestart?.(runtime.id) === true) {
        decision.restart = true;
        decision.reasons.push("adapterRequested");
      }
      // A restart kills the provider process and everything running inside it — the turn, its
      // subagents, its monitors — so it only ever happens at an idle point; a busy thread keeps
      // its live session (a steer goes into it) and restarts at the first send that finds it idle.
      const blocker = decision.restart ? restartBlocker(runtime, head, adapter) : null;
      if (blocker !== null) {
        logger.info("agent-host: provider session restart deferred until idle", {
          threadId: runtime.id,
          reasons: decision.reasons,
          blocker
        });
      }
      if (!decision.restart || blocker !== null) {
        snapshots.ensureWorkspaceSnapshot(head.adapter, head.cwd);
        return bound.session;
      }
      logger.info("agent-host: restarting provider session", {
        threadId: runtime.id,
        reasons: decision.reasons
      });
      try {
        await adapter.stopSession(runtime.id);
      } catch (error) {
        logger.warn("agent-host: failed to stop session before restart", error);
      }
      const cursor = decision.carryResumeCursor
        ? (bound.session.resumeCursor ?? persistedResumeCursor(runtime, head))
        : undefined;
      return startSession(runtime, head, desired, cursor, pendingTurnStart, {
        // goals §5.3: the goal may live in the OLD account's home (Codex's
        // `goals_1.sqlite`), which the new session cannot see.
        carryGoal: decision.reasons.includes("account"),
        rewind: opts.rewind,
        autoCompactLimits
      });
    }

    await stopStaleSessions(runtime, head.adapter);
    // Lazy recovery (§4.1): a crashed, OOM-killed or restarted session is
    // indistinguishable from a fresh one — start from the persisted cursor,
    // which comes off the BINDING (§3.3): the head's copy is a projection an
    // event can replace, the binding's is only ever merged field-wise.
    return startSession(
      runtime,
      head,
      desired,
      persistedResumeCursor(runtime, head),
      pendingTurnStart,
      { carryGoal: accountMovedSinceLastSession(runtime, desired), rewind: opts.rewind, autoCompactLimits }
    );
  };

  /**
   * goals §5.3, for a start with no live session to compare against: the
   * account switch of §3.4 is applied on the next message, and the session it
   * restarts may already be gone by then — stopped, crashed, or a host
   * restarted in between. The binding still names the identity the last
   * session ran under (`providerInstanceId`, written by every start), so a
   * start under another identity is exactly an account switch. A binding that
   * never recorded one says nothing.
   */
  const accountMovedSinceLastSession = (
    runtime: ThreadRuntime,
    desired: DesiredSessionShape
  ): boolean => {
    const previous = runtime.binding?.providerInstanceId ?? null;
    return previous !== null && previous !== desired.accountKey;
  };

  /**
   * goals §5.3: the goal the fold holds, as an adapter compares it — without
   * the row stamp, which is the host's and not the provider's. `null` when the
   * thread has none, so an adapter can tell "no goal" from "not told".
   */
  const knownGoalOf = (runtime: ThreadRuntime): AgentGoal | null => {
    const goal = runtime.state.goal ?? null;
    if (goal === null) return null;
    const { updatedAt: _updatedAt, ...known } = goal;
    void _updatedAt;
    return known;
  };

  /**
   * The Agent Profile a session start launches with: `launch.json`'s. A thread
   * whose log names a profile (`head.profileId`) but whose launch config has
   * none — the file lost or unreadable — is REFUSED rather than started as
   * Global (spec 2026-10-18 §2 anti-goals); switching its profile rewrites the
   * file and lets it start again.
   */
  const launchProfileOf = (runtime: ThreadRuntime, head: ThreadHead): HostThreadProfile | undefined => {
    const profile = runtime.launch?.profile;
    if (runtime.launch?.profileUnreadable === true && profile === undefined) {
      throw new Error(
        "This chat's Agent Profile record could not be read, so the agent was not started. Choose the chat's profile again to continue."
      );
    }
    if (profile === undefined && head.profileId !== undefined) {
      throw new Error(
        "This chat's Agent Profile is not known to the agent host, so the agent was not started. Choose the chat's profile again to continue."
      );
    }
    return profile;
  };

  interface SessionRecovery {
    carryGoal: boolean;
    rewind?: RollbackTarget;
    /** The limits `desired.autoCompactKey` was made from, so the session starts with those very ones. */
    autoCompactLimits: Readonly<Record<string, number>>;
  }

  const startSession = async (
    runtime: ThreadRuntime,
    head: ThreadHead,
    desired: DesiredSessionShape,
    resumeCursor: unknown,
    pendingTurnStart: boolean,
    recovery: SessionRecovery
  ): Promise<ProviderSession> => {
    // Host updates (P2.5 I4): never a provider start for a runtime this host let go of.
    if (!servesRuntime(runtime)) throw threadNotOwned(runtime.id);
    // A resumed thread with no timeline yet: its streams show a loading
    // screen from now — the agent's start-up is part of the wait — until the
    // replay below is over, however it ends.
    const replaying = resumeCursor !== undefined && runtime.historyPending;
    if (!replaying) {
      return startSessionNow(runtime, head, desired, resumeCursor, pendingTurnStart, recovery);
    }
    reportHistoryImport(runtime, { phase: "reading", done: 0, total: null });
    try {
      return await startSessionNow(runtime, head, desired, resumeCursor, pendingTurnStart, recovery);
    } finally {
      const total = runtime.historyImport?.total ?? 0;
      reportHistoryImport(runtime, { phase: "done", done: total, total });
    }
  };

  /**
   * Prepared dirs of the session starts in flight, by thread: leased from the refresh until the
   * session is live (then `adapter.hasSession` covers it) or the start failed.
   */
  const startingProfileDirs = new Map<string, string>();

  /**
   * Every live session's dir: the one it STARTED on (`runtime.bound.preparedDir` — a switch
   * rewrites `launch.json` at once while the old provider process runs on until the next start)
   * and the pending one in `launch.json`.
   */
  const profileLeases = (): string[] => {
    const dirs = new Set<string>(startingProfileDirs.values());
    for (const runtime of runtimes.values()) {
      const adapterId = runtime.state.head?.adapter;
      if (adapterId === undefined || options.adapters.get(adapterId)?.hasSession(runtime.id) !== true) continue;
      if (runtime.bound?.preparedDir !== undefined) dirs.add(runtime.bound.preparedDir);
      const pending = runtime.launch?.profile;
      if (pending !== undefined) dirs.add(pending.preparedDir);
    }
    return [...dirs];
  };

  /**
   * Agent Profiles (spec 2026-10-18 §5.6, §6.5): before a profile thread's session starts, ask the
   * daemon for the profile's current prepared version and launch fields and rewrite
   * `launch.json` with them, so an edited profile applies now and a removed version never fails
   * the start. A deleted profile's fallback (interactive chats only — the daemon decides) is
   * recorded here: `thread.meta-updated {profileId: ""}` and the notice. A refusal fails the
   * start with its reason; a daemon that cannot be asked leaves the persisted profile — only if
   * its manifest still validates (never Global). A Global thread asks nothing.
   */
  const refreshLaunchProfile = async (runtime: ThreadRuntime, head: ThreadHead): Promise<void> => {
    const profileId = runtime.launch?.profile?.profileId ?? head.profileId;
    if (profileId === undefined) return;
    const answer = options.launchProfile
      ? await options.launchProfile(runtime.id, profileId, { accountId: head.accountId })
      : ({ kind: "unavailable", reason: "no daemon to ask" } as const);
    if (answer.kind === "refused") {
      throw new Error(answer.message);
    }
    if (answer.kind === "unavailable") {
      const persisted = runtime.launch?.profile;
      const unavailable =
        "Orquester could not be reached to prepare this chat's Agent Profile, and the version it last launched with is no longer available, so the agent was not started. Try again in a moment.";
      // No profile persisted: `launchProfileOf` refuses the start in its own words.
      if (persisted === undefined) return;
      if (!isSessionProfileAgentId(head.adapter)) throw new Error(unavailable);
      try {
        await loadProfileManifest({ profile: persisted }, head.adapter);
      } catch {
        throw new Error(unavailable);
      }
      logger.warn(`agent-host: could not refresh ${runtime.id}'s Agent Profile (${answer.reason}); launching the version it has`);
      // Visible in the chat too: an edit made since that version does not apply to this start.
      await appendActivity(runtime, {
        kind: "runtime.warning",
        tone: "info",
        turnId: null,
        summary:
          "Orquester could not be reached in time to refresh this chat's Agent Profile, so the agent started with the version it last launched with. Recent changes to the profile apply at its next start.",
        payload: { profileId: persisted.profileId, reason: "profile-refresh-unavailable" }
      });
      return;
    }
    const next = launchConfigFromRequest(answer.launch, answer.launch.profile ?? undefined);
    // boxes: the profile answer carries no location; a project never leaves its box.
    if (runtime.launch?.box !== undefined) next.box = runtime.launch.box;
    if (runtime.launch?.boxUnreadable === true) next.boxUnreadable = true;
    if (JSON.stringify(next) !== JSON.stringify(runtime.launch ?? {})) {
      try {
        await launchConfigs.save(runtime.id, next);
      } catch (error) {
        // Never launch from an environment `launch.json` does not hold: a host restart would
        // relaunch the thread under another one.
        throw new Error(`Could not record this chat's Agent Profile launch: ${describeFailure(error)}`);
      }
      runtime.launch = next;
    }
    const nextProfileId = answer.launch.profile?.profileId ?? null;
    if (nextProfileId === (head.profileId ?? null)) return;
    const occurredAt = clock.nowIso();
    const events: AppendableDomainEvent[] = [
      buildEvent(
        runtime.id,
        "thread.meta-updated",
        {
          // `""` is Global on the log (`ThreadMetaUpdatedPayload`).
          profileId: nextProfileId ?? "",
          ...(answer.launch.profile ? { profileRevision: answer.launch.profile.revision } : {})
        },
        { occurredAt }
      )
    ];
    if (nextProfileId === null) {
      events.push(
        buildEvent(
          runtime.id,
          "thread.activity-appended",
          {
            activity: makeActivity({
              id: ids.eventId(),
              tone: "info",
              activityKind: "runtime.warning",
              summary: answer.launch.fallback?.notice ?? "This chat's Agent Profile is no longer available; it now uses Global.",
              payload: {
                profileId: null,
                previousProfileId: answer.launch.fallback?.previousProfileId ?? head.profileId ?? null,
                reason: "profile-deleted"
              },
              turnId: null,
              createdAt: occurredAt
            })
          },
          { occurredAt }
        )
      );
    }
    await commit(runtime, events);
    await saveHeadNow(runtime);
  };

  const startSessionNow = async (
    runtime: ThreadRuntime,
    head: ThreadHead,
    desired: DesiredSessionShape,
    resumeCursor: unknown,
    pendingTurnStart: boolean,
    recovery: SessionRecovery
  ): Promise<ProviderSession> => {
    adapterFor(head.adapter);
    // §3.2: an out-of-range CLI is refused with the required version in the
    // message rather than started and allowed to fail on the first frame.
    // boxes: a box thread's CLI is the box's, gated by the adapter against the box's own version.
    const gateResult = runtime.launch?.box !== undefined ? { ok: true as const, message: undefined } : checkMinimumVersion({
      adapter: head.adapter,
      version: snapshots.get(head.adapter)?.version ?? null
    });
    if (!gateResult.ok) {
      throw new Error(gateResult.message);
    }
    await refreshLaunchProfile(runtime, head);
    // The refresh may have moved the profile (a new version, the deleted one's fallback): the
    // session is bound to what it actually starts with, so the next ensure sees no change.
    desired = { ...desired, profileKey: profileKeyOf(runtime.launch?.profile) };
    head = requireHead(runtime);
    const profile = launchProfileOf(runtime, head);
    if (profile !== undefined) startingProfileDirs.set(runtime.id, profile.preparedDir);
    try {
      return await startProfiledSession(runtime, head, desired, resumeCursor, pendingTurnStart, recovery, profile);
    } finally {
      startingProfileDirs.delete(runtime.id);
    }
  };

  const startProfiledSession = async (
    runtime: ThreadRuntime,
    head: ThreadHead,
    desired: DesiredSessionShape,
    resumeCursor: unknown,
    pendingTurnStart: boolean,
    recovery: SessionRecovery,
    profile: HostThreadProfile | undefined
  ): Promise<ProviderSession> => {
    const adapter = adapterFor(head.adapter);
    // boxes: a box thread whose `launch.json` lost its box must never run its CLI here instead.
    if (runtime.launch?.boxUnreadable === true) {
      throw new Error(
        "This chat's project runs in a box, but the box this chat was launched with could not be read. Close the tab and open a new chat in the project."
      );
    }
    const home = await options.resolveHome({
      threadId: runtime.id,
      adapter: head.adapter,
      refId: head.refId,
      accountId: head.accountId,
      home: head.home
    });
    const input: StartSessionInput = {
      threadId: runtime.id,
      // R4-6: the PROJECT ROOT, not the thread's `cwd`. OpenCode pools one
      // `opencode serve` per project (§3.2) and keys that pool on this field;
      // it is optional on the seam, so omitting it silently keys the pool on
      // `cwd` and a thread opened on a subdirectory spawns a second server for
      // the same checkout. `tsc` cannot catch the omission — the test does.
      projectPath: head.projectPath,
      cwd: head.cwd,
      home,
      // The keyed server the daemon named at create, from `launch.json`, so a
      // resumed thread lands on a server with the same key and env after a
      // restart or a handover.
      ...(runtime.launch?.serverPool !== undefined ? { serverPool: runtime.launch.serverPool } : {}),
      // The Agent Profile, also from `launch.json`: on every start — create,
      // resume, a crash restart, a host restart's rehydrate, a switch.
      ...(profile !== undefined ? { profile } : {}),
      // boxes: the box the CLI runs in, from `launch.json` (spec 2026-10-19 §8.5).
      ...(runtime.launch?.box !== undefined ? { box: runtime.launch.box } : {}),
      title: head.title,
      modelSelection: head.modelSelection,
      runtimeMode: head.runtimeMode,
      ...(Object.keys(recovery.autoCompactLimits).length > 0 ? { autoCompactLimits: recovery.autoCompactLimits } : {}),
      ...(resumeCursor !== undefined ? { resumeCursor } : {}),
      // goals §5.3: on EVERY start, so an adapter emits only real changes — a
      // resumed provider repeating the goal the thread already shows is not one.
      knownGoal: knownGoalOf(runtime),
      ...(recovery.carryGoal ? { carryGoal: true } : {}),
      ...(recovery.rewind ? { requireResume: true } : {}),
      // `projectHistoryIfEmpty` below reads the history right after the start;
      // let the adapter overlap that read with its own start-up.
      ...(resumeCursor !== undefined && runtime.historyPending ? { prefetchHistory: true } : {})
    };
    const session = recovery.rewind && adapter.startRewoundSession
      ? await adapter.startRewoundSession(input, recovery.rewind)
      : await adapter.startSession(input);
    runtime.bound = { ...desired, session, ...(profile !== undefined ? { preparedDir: profile.preparedDir } : {}) };
    runtime.sessionStartedAt = clock.now().getTime();
    // The binding is written BEFORE the session is announced and before any
    // history replay: a host that dies between the provider handing back a
    // cursor and `thread.session-set` landing must still find that cursor on
    // the next boot (§3.3).
    await upsertBinding(runtime, {
      adapter: head.adapter,
      adapterKey: head.refId,
      runtimeMode: head.runtimeMode,
      providerInstanceId: `${head.home}:${head.accountId}`,
      status: session.status,
      ...(session.resumeCursor !== undefined
        ? { resumeCursor: session.resumeCursor }
        : resumeCursor !== undefined
          ? { resumeCursor }
          : {})
    });
    // E6: a resumed thread whose log is empty must show the conversation it is
    // resuming. Before the session is announced, not after — otherwise the
    // first live frames interleave with history and the timeline is scrambled.
    if (resumeCursor !== undefined) {
      await projectHistoryIfEmpty(runtime, adapter);
    }
    await persistSession(runtime, {
      status: mapSessionStatus(session.status, pendingTurnStart),
      activeTurnId: session.activeTurnId ?? null,
      ...(session.resumeCursor !== undefined
        ? { resumeCursor: session.resumeCursor }
        : resumeCursor !== undefined
          ? { resumeCursor }
          : {}),
      ...(session.lastError !== undefined ? { lastError: session.lastError } : {})
    });
    // Forked off the session start so it never delays a turn (§4.6.4).
    snapshots.ensureWorkspaceSnapshot(head.adapter, head.cwd);
    return session;
  };

  /**
   * Replay the provider's own history into the thread, once, for a thread that
   * resumes from a cursor and has nothing of its own (§4.1 `readThread`).
   *
   * Everything it produces is stamped {@link HISTORICAL_RAW_SOURCE}, so it is
   * persisted and rendered but ignored by anything that reacts to new work.
   * Failure is never fatal: a thread that cannot show its history is still a
   * usable thread, so the reason lands as one activity row.
   */
  const projectHistoryIfEmpty = async (
    runtime: ThreadRuntime,
    adapter: AgentAdapter
  ): Promise<void> => {
    if (!runtime.historyPending) return;
    runtime.historyPending = false;
    const head = requireHead(runtime);
    if (!adapter.projectHistory) {
      await appendActivity(runtime, {
        kind: "runtime.warning",
        tone: "info",
        summary: "History not available for this provider",
        detail:
          "This conversation was resumed, but the agent cannot replay what was said before. New messages appear here as usual."
      });
      return;
    }
    try {
      const snapshot = await withDeadline(() => adapter.readThread(runtime.id), {
        timeoutMs: AGENT_HOST_DEADLINES.sessionOpenMs,
        label: `history:${adapter.id}`
      });
      const events = stampHistoryTimes(adapter.projectHistory(snapshot), head.createdAt);
      if (events.length === 0) {
        // An empty replay is not an empty conversation: say so, as above.
        await appendActivity(runtime, {
          kind: "runtime.warning",
          tone: "info",
          summary: "History not available for this provider",
          detail: "The agent replayed nothing for this conversation. New messages appear here as usual."
        });
        return;
      }
      const total = events.length;
      const forked = await forkedReferences(head);
      reportHistoryImport(runtime, { phase: "importing", done: 0, total });
      runtime.historyBuffer = [];
      try {
        for (const [index, event] of events.entries()) {
          if (index > 0 && index % HISTORY_IMPORT_PROGRESS_STEP === 0) {
            reportHistoryImport(runtime, { phase: "importing", done: index, total });
          }
          if (!isHistoricalRuntimeEvent(event)) {
            logger.warn("agent-host: a projected history event was not marked historical", {
              threadId: runtime.id,
              type: event.type
            });
          }
          await ingestion.ingest(withForkedReferences(event, forked));
        }
        await ingestion.flushThread(runtime.id);
      } finally {
        // Whatever was translated lands, even when the replay failed part-way.
        const rest = runtime.historyBuffer;
        runtime.historyBuffer = null;
        await append(runtime, rest);
      }
    } catch (error) {
      await appendActivity(runtime, {
        kind: "runtime.warning",
        tone: "info",
        summary: "History not available for this provider",
        detail: describeFailure(error)
      });
    }
  };

  /**
   * A native fork's child replays its MCP App calls from the provider's
   * history, which never names the app: the reference (`data.mcpApp`) is the
   * adapter's, attached live. So the parent's rows lend theirs, by call id —
   * the provider's fork keeps its item ids — and the snapshot they name is
   * the child's own copy (`copyRetainedPages` copied every retained turn's),
   * which the child's sweep then keeps because a row names it. Codex's own
   * images (`image_generation` items) are the same: the adapter stores the
   * image from the live stream only (`adapters/codex/image-generation.ts`),
   * so a replayed item gets its parent row's `data.imageRef`, naming the
   * child's copy. What is lent lands in the child's log with the replayed
   * row, which stays the record. Read from the parent's fold at replay time:
   * a parent deleted before the child's first start, or a row its window no
   * longer holds, lends nothing and the call replays as it was projected.
   */
  const forkedReferences = async (head: ThreadHead): Promise<ForkedReferences> => {
    const lent = { apps: new Map<string, McpAppReference>(), images: new Map<string, ImageToolReference>() };
    if (head.lineage?.relation !== "fork") return lent;
    try {
      const parent = await loadRuntime(head.lineage.parentThreadId);
      if (parent.deleted || parent.state.deleted) return lent;
      for (const activity of parent.state.activities) {
        const payload = activity.payload as { toolUseId?: unknown; itemType?: unknown } | null;
        const callId = payload?.toolUseId;
        if (typeof callId !== "string") continue;
        const reference = mcpAppReferenceOfActivityPayload(activity.payload);
        if (reference !== undefined) lent.apps.set(callId, reference);
        if (payload?.itemType === IMAGE_GENERATION_ITEM_TYPE) {
          const image = imageToolReferenceOfActivityPayload(activity.payload);
          if (image !== undefined) lent.images.set(callId, image);
        }
      }
    } catch (error) {
      logger.warn("agent-host: a fork's parent could not lend its MCP App and image rows", {
        threadId: head.id,
        parentThreadId: head.lineage.parentThreadId,
        error: describeFailure(error)
      });
    }
    return lent;
  };

  /**
   * **One request, one closing row.** When the HOST closes a request itself —
   * a Stop's cancel, a turn end's dismissal of a stranded question — it
   * writes the row, in its own words, and remembers the id: the adapter may
   * still hold the request and report its end later — the echo of the cancel
   * the host handed it, or the provider's own resolution — which ingestion
   * wrote as a second row, "Approval resolved" / "User input submitted",
   * saying someone answered. Such a report is dropped at the sink.
   *
   * Only a CANCELLATION repeats the host's closure — an approval's `decision:
   * "cancel"`, a question with no answer (the adapters' echo, and ingestion's
   * `withdrawn` row): a real answer racing the Stop keeps its row. A new
   * request under the same id is not the host's closure (ids may be recycled,
   * `pending.ts`), and the adapter's answer on the wire is never touched —
   * only its row is not written.
   */
  const rememberHostClosures = (runtime: ThreadRuntime, requestIds: readonly string[]): void => {
    for (const requestId of requestIds) {
      runtime.hostClosedRequests.delete(requestId);
      runtime.hostClosedRequests.add(requestId);
    }
    for (const oldest of runtime.hostClosedRequests) {
      if (runtime.hostClosedRequests.size <= HOST_CLOSED_REQUESTS_LIMIT) break;
      runtime.hostClosedRequests.delete(oldest);
    }
  };

  /** Whether `event` is an adapter's report of a closure the host already wrote (it forgets the id). */
  const repeatsHostClosure = (runtime: ThreadRuntime, event: AppendableDomainEvent): boolean => {
    if (event.type !== "thread.activity-appended") return false;
    const activity = event.payload.activity;
    const payload = activity.payload as { requestId?: unknown; decision?: unknown; answers?: unknown } | null;
    const requestId = payload?.requestId;
    if (typeof requestId !== "string") return false;
    switch (activity.activityKind) {
      case "approval.requested":
      case "user-input.requested":
        runtime.hostClosedRequests.delete(requestId);
        return false;
      case "approval.resolved":
        return payload?.decision === "cancel" && runtime.hostClosedRequests.delete(requestId);
      case "user-input.resolved":
        return isUnanswered(payload?.answers) && runtime.hostClosedRequests.delete(requestId);
      default:
        return false;
    }
  };

  /**
   * §4.1: every pending approval and user-input request is resolved with
   * `cancel` and emitted as `request.resolved` / `user-input.resolved`
   * **before** `interruptTurn` or `stopSession` reaches the provider.
   *
   * Not a UI nicety: a transport that answers server requests inline on its
   * read loop is blocked by an open prompt, so cancelling after the interrupt
   * RPC deadlocks Stop exactly when a card is open (§3.1).
   */
  const settlePendingRequests = async (runtime: ThreadRuntime): Promise<void> => {
    const pending = runtime.state.pending;
    const approvals = pending?.approvals ?? [];
    const userInputs = pending?.userInputs ?? [];
    if (approvals.length === 0 && userInputs.length === 0) {
      return;
    }
    const head = headOf(runtime);
    const adapter = head ? options.adapters.get(head.adapter) : undefined;
    const createdAt = clock.nowIso();
    const turnId = currentSession(runtime).activeTurnId;
    const cancelled = (requestId: string, kind: "approval" | "question"): AppendableDomainEvent =>
      buildEvent(
        runtime.id,
        "thread.activity-appended",
        { activity: cancelledRequestActivity({ requestId, kind, turnId, createdAt }) },
        { occurredAt: createdAt, metadata: { requestId } }
      );
    const events: AppendableDomainEvent[] = [
      ...approvals.map((approval) => cancelled(approval.requestId, "approval")),
      ...userInputs.map((question) => cancelled(question.requestId, "question"))
    ];
    await append(runtime, events);
    // The adapter answers the provider and reports the cancel it is handed:
    // the host's row above is the one closing row (`repeatsHostClosure`).
    rememberHostClosures(runtime, [
      ...approvals.map((approval) => approval.requestId),
      ...userInputs.map((question) => question.requestId)
    ]);
    if (!adapter) return;
    for (const approval of approvals) {
      try {
        await adapter.respondToApproval(runtime.id, approval.requestId, "cancel");
      } catch (error) {
        logger.warn("agent-host: failed to cancel a pending approval", error);
      }
    }
    for (const question of userInputs) {
      try {
        // Flagged as the host's cancel: `{}` alone is also what a user's
        // empty answer looks like, and a provider with a cancel of its own
        // (Grok) must not be told the user answered nothing.
        await adapter.respondToUserInput(runtime.id, question.requestId, {}, { cancel: true });
      } catch (error) {
        logger.warn("agent-host: failed to cancel a pending question", error);
      }
    }
  };

  /**
   * §6.2: **a terminal turn cannot accept native-callback answers.**
   *
   * When a turn ends with a protocol-callback question still open, nothing
   * will ever answer it: the provider's request died with the turn, but the
   * card stays on screen, the thread stays `waiting` and the composer stays
   * blocked. Force-resolve those — and only those.
   *
   * **A message-mode question may outlive its turn** and still accept a later
   * user message, which is the whole point of `delivery: "async"`; dismissing
   * it here would delete a question the user is still meant to answer.
   *
   * *T3: `ProviderRuntimeIngestion.ts:2330-2360`* — same filter
   * (`kind === "user-input.requested" && activity.turnId === turnId &&
   * payload.responseMode !== "message"`), same "User input dismissed" summary.
   *
   * The drain is load-bearing: ingestion batches, so the request that opened
   * moments ago may still be in its buffer when the terminal event arrives,
   * and the fold this reads would not yet know about it.
   */
  const settleStrandedQuestions = async (
    runtime: ThreadRuntime,
    turnId: string | null
  ): Promise<void> => {
    if (turnId === null) return;
    await ingestion.drain();
    const stranded = (runtime.state.pending?.userInputs ?? []).filter(
      (question) => question.responseMode !== "message" && question.turnId === turnId
    );
    if (stranded.length === 0) return;
    const createdAt = clock.nowIso();
    await append(
      runtime,
      stranded.map((question) =>
        buildEvent(
          runtime.id,
          "thread.activity-appended",
          {
            activity: makeActivity({
              id: `turn-end-dismiss:${turnId}:${question.requestId}`,
              tone: "info",
              activityKind: "user-input.resolved",
              summary: "User input dismissed",
              payload: { requestId: question.requestId },
              turnId,
              createdAt
            })
          },
          { occurredAt: createdAt, metadata: { requestId: question.requestId } }
        )
      )
    );
    // The adapter is never answered here, so it may still hold the question
    // and report its end later — when the provider says so, or at a Stop.
    rememberHostClosures(runtime, stranded.map((question) => question.requestId));
  };

  const stopSessionInternal = async (runtime: ThreadRuntime): Promise<void> => {
    const head = headOf(runtime);
    if (!head) return;
    const adapter = options.adapters.get(head.adapter);
    runtime.watchdog?.stop();
    runtime.watchdog = null;
    // The user ended the session: nothing of it is to be continued (§3.3),
    // and no finished background work is handed over later either.
    await dropContinuationMarker(runtime);
    await dropCrashResume(runtime);
    await clearPendingWake(runtime);
    // FIRST, before the host answers the session's cards: a card's cancel can
    // end the provider, and an adapter that must read what its provider
    // started while it lives — or mark the end as the user's — does it now
    // (Grok: `prepareUserEnd`).
    if (adapter?.prepareUserEnd && adapter.hasSession(runtime.id)) {
      try {
        await adapter.prepareUserEnd(runtime.id);
      } catch (error) {
        logger.warn("agent-host: failed to prepare the user's end of the session", error);
      }
    }
    await settlePendingRequests(runtime);
    if (adapter && adapter.hasSession(runtime.id)) {
      try {
        // The session stop command and a closed tab are the user ending the
        // session: an adapter whose provider leaves its work running past its
        // own exit stops that work now, and only now (Grok).
        await adapter.stopSession(runtime.id, { endedByUser: true });
      } catch (error) {
        await appendActivity(runtime, {
          kind: "provider.session.stop.failed",
          summary: "Provider session stop failed",
          detail: describeFailure(error)
        });
      }
    }
    // And what EARLIER launches left running — a deploy, a restart or a crash
    // ended them without the user — live session or not (Grok).
    if (adapter?.sweepEndedSession) {
      try {
        await adapter.sweepEndedSession(runtime.id);
      } catch (error) {
        logger.warn("agent-host: failed to sweep the work earlier launches left running", error);
      }
    }
    runtime.bound = null;
    releaseProviderThreads(runtime.id);
    liveness.clear(runtime.id);
    await syncBackgroundWorkMark(runtime);
    // Goals §5.5, §5.7: a session the user stopped — or a thread they deleted,
    // which comes through here — is not a goal to resume. The stop wins over a
    // handover's mark the boot has not acted on yet, and over a deploy's hold,
    // which is taken back with nothing resumed.
    const heldReleased = releaseGoalHoldForUser(runtime);
    if (runtime.resumeGoalAfterRestart === true || heldReleased) {
      runtime.resumeGoalAfterRestart = undefined;
      await saveHeadNow(runtime);
    }
    await ingestion.flushThread(runtime.id).catch(() => undefined);
  };

  // -------------------------------------------------------------------------
  // Effects (provider work), serialised per thread
  // -------------------------------------------------------------------------

  const watchdogFor = (runtime: ThreadRuntime): TurnWatchdog => {
    if (runtime.watchdog) return runtime.watchdog;
    const watchdog = createTurnWatchdog({
      threadId: runtime.id,
      clock,
      // A card the user holds is never a stall — an earlier turn's included
      // (a question whose asker outlived its turn rides none, and the
      // watchdog's own per-turn pause forgets it when that turn ends). Only a
      // card that blocks the provider: a message-mode question parks nothing,
      // an ordinary message answers it, so it pauses no later turn.
      waitingOnUser: () => {
        const pending = runtime.state.pending;
        return (
          (pending?.approvals.length ?? 0) > 0 ||
          (pending?.userInputs ?? []).some((question) => question.responseMode !== "message")
        );
      },
      // goals §5.2, for every adapter: an active goal can be silent far past a
      // turn's idle window (Grok's verifiers), so the window is the goal's.
      isGoalActive: () => runtime.state.goal?.status === "active",
      onStalled: ({ threadId, turnId, elapsedMs, windowMs }) => {
        const message = stalledTurnMessage(elapsedMs, windowMs);
        void runEffect(runtime, async () => {
          const head = headOf(runtime);
          const adapter = head ? options.adapters.get(head.adapter) : undefined;
          if (adapter) {
            options.onTurnInterrupt?.(threadId);
            try {
              await adapter.interruptTurn(threadId, turnId);
            } catch (error) {
              logger.warn("agent-host: failed to cancel a stalled turn", error);
            }
          }
          await appendActivity(runtime, {
            kind: "runtime.error",
            summary: "Turn cancelled after inactivity",
            detail: message,
            turnId
          });
          // Settled as failed: the fold settles a turn from the session status.
          await persistSession(runtime, {
            ...currentSession(runtime),
            status: "error",
            activeTurnId: null,
            lastError: message
          });
        });
      }
    });
    runtime.watchdog = watchdog;
    return watchdog;
  };

  const runEffect = (runtime: ThreadRuntime, task: () => Promise<void>): Promise<void> =>
    // Counted in flight (host updates P2.3 R19): a retiring host never releases a thread under it.
    ownership.track(
      runtime.id,
      runtime.effects
        .run(async () => {
          // A timer or a late answer still holding a runtime this host let go of (released,
          // deleted, replaced) runs nothing: no provider work for a thread it does not serve.
          if (!servesRuntime(runtime)) {
            logger.info("agent-host: dropping provider work of a thread this host no longer serves", { threadId: runtime.id });
            return;
          }
          await task();
        })
        .catch((error: unknown) => {
          logger.error(`agent-host: effect failed for ${runtime.id}`, error);
        })
    );

  /**
   * Host updates (P2.5 I1, I4): this runtime is the one this host serves the thread with — still
   * published, the thread owned. Every provider start checks it (`startSession`), so no stale
   * runtime can ever start a CLI beside the one another host resumed.
   */
  const servesRuntime = (runtime: ThreadRuntime): boolean =>
    runtimes.get(runtime.id) === runtime && !ownership.isForeign(runtime.id);

  /** A transcript-handoff fork's record, read once per runtime ({@link ThreadRuntime.forkHandoff}). */
  const forkHandoffOf = async (runtime: ThreadRuntime, head: ThreadHead): Promise<ForkHandoffRecord | null> => {
    if (head.lineage?.relation !== "fork") return null;
    if (runtime.forkHandoff === undefined) {
      runtime.forkHandoff = await forkHandoffs.load(runtime.id);
    }
    return runtime.forkHandoff;
  };

  /** Keep the handoff record (delivered or owed again) in memory and on disk. */
  const saveForkHandoff = async (runtime: ThreadRuntime, record: ForkHandoffRecord): Promise<void> => {
    runtime.forkHandoff = record;
    await forkHandoffs.save(runtime.id, record).catch((error: unknown) => {
      logger.warn(`agent-host: could not record the fork handoff of ${runtime.id}`, error);
    });
  };

  /**
   * The conversation a transcript-handoff fork still owes its provider. Only
   * a fork the host could not fork natively has one (`forkThread`). A turn
   * that carried it marks it delivered — kept for the child's lifetime, not
   * deleted (it lives in the child's own thread directory and goes with it):
   * when that turn FAILED the provider may never have taken it in, so the
   * next message carries it again (a Stop's turn did reach the provider, and
   * is not resent); a rewind that drops the turn re-arms it
   * ({@link rearmRewoundForkHandoff}).
   */
  const pendingForkHandoff = async (
    runtime: ThreadRuntime,
    head: ThreadHead
  ): Promise<string | null> => {
    const record = await forkHandoffOf(runtime, head);
    if (record === null) return null;
    const delivered = record.deliveredTurnId;
    if (delivered === undefined) return record.transcript;
    const carrier = (runtime.state.turns ?? []).find((turn) => turn.turnId === delivered);
    if (carrier?.state !== "failed") return null;
    const { deliveredTurnId: _failed, ...owed } = record;
    await saveForkHandoff(runtime, owed);
    return owed.transcript;
  };

  /** A rewind dropped the turn that carried the handoff: the provider no longer has it. */
  const rearmRewoundForkHandoff = async (
    runtime: ThreadRuntime,
    head: ThreadHead,
    droppedTurnIds: ReadonlySet<string>
  ): Promise<void> => {
    const record = await forkHandoffOf(runtime, head);
    if (record?.deliveredTurnId === undefined || !droppedTurnIds.has(record.deliveredTurnId)) return;
    const { deliveredTurnId: _dropped, ...owed } = record;
    await saveForkHandoff(runtime, owed);
  };

  const sendTurnEffect = async (runtime: ThreadRuntime, turn: QueuedTurn): Promise<void> => {
    const head = headOf(runtime);
    if (!head) return;
    // Every path that sends — a direct turn, a steer, a turn queued behind a
    // compaction, a message-mode answer — lands here, so this is where each
    // attachment is resolved and held to §6.3's bounds against the file the
    // host STAT'd. A refusal is a timeline row, and nothing is captured,
    // started or sent for it.
    let attachments: AttachmentRef[];
    try {
      attachments = await resolveTurnAttachments(runtime.id, turn.attachments);
    } catch (error) {
      await appendActivity(runtime, {
        kind: "provider.turn.start.failed",
        summary: "Attachment rejected",
        detail: describeFailure(error),
        requestId: turn.messageId
      });
      return;
    }
    // The pre-turn baseline, BEFORE the session is ensured and before the
    // provider is asked (§5.4; T3 captures it from the domain turn-start for
    // the same reason). Waiting on `turn.started` would fold everything the
    // agent writes in the meantime — and anything a provider writes on session
    // start — into the baseline, and the turn's numstat would under-report it.
    await captureBaseline(runtime, { turnCount: dispatchBaselineTurnCount(runtime) });
    // A new turn — not a steer into a running one — means the thread moved on
    // from any turn a `/stop` marked: the marker goes before the session is
    // ensured, so a crash while it starts can never continue the old turn in
    // this one's place (§3.3).
    if (currentSession(runtime).activeTurnId === null) {
      await dropContinuationMarker(runtime);
      await dropCrashResume(runtime);
    }
    try {
      await ensureSession(runtime, { pendingTurnStart: true });
    } catch (error) {
      const detail = describeFailure(error);
      await appendActivity(runtime, {
        kind: "provider.turn.start.failed",
        summary: "Provider turn start failed",
        detail,
        requestId: turn.messageId
      });
      await persistSession(runtime, {
        ...currentSession(runtime),
        status: "error",
        activeTurnId: null,
        lastError: detail
      });
      return;
    }

    const adapter = adapterFor(head.adapter);
    // Spec 2026-10-14 §6: a transcript-handoff fork hands the provider the
    // parent's conversation with its first ordinary message — on the wire
    // only: the timeline's message is what the user typed.
    const handoff = await pendingForkHandoff(runtime, head);
    const input = handoff === null ? null : withForkHandoff(turn.input, handoff);
    try {
      const result = await adapter.sendTurn({
        threadId: runtime.id,
        input: input ?? turn.input,
        // Each carries the STAT'd size; the adapter names in an
        // `Attached files:` block whatever it does not ingest natively (§4.1).
        attachments,
        ...(turn.modelSelection !== undefined ? { modelSelection: turn.modelSelection } : {}),
        interactionMode: turn.interactionMode
      });
      if (input !== null && runtime.forkHandoff) {
        // The provider has it now: not sent again unless this turn fails or
        // a rewind drops it (`pendingForkHandoff`).
        await saveForkHandoff(runtime, { ...runtime.forkHandoff, deliveredTurnId: result.turnId });
      }
      if (runtime.bound) {
        runtime.bound = {
          ...runtime.bound,
          session: {
            ...runtime.bound.session,
            status: "running",
            activeTurnId: result.turnId,
            ...(result.resumeCursor !== undefined ? { resumeCursor: result.resumeCursor } : {})
          }
        };
      }
      // §4.1 "Cursor per turn": persisted every time, not only when it changed
      // — into the binding first, because that is the copy a restart reads.
      await upsertBinding(runtime, {
        status: "running",
        ...(result.resumeCursor !== undefined ? { resumeCursor: result.resumeCursor } : {})
      });
      await persistSession(runtime, {
        ...currentSession(runtime),
        status: "running",
        activeTurnId: result.turnId,
        ...(result.resumeCursor !== undefined
          ? { resumeCursor: result.resumeCursor }
          : currentSession(runtime).resumeCursor !== undefined
            ? { resumeCursor: currentSession(runtime).resumeCursor }
            : {})
      });
      watchdogFor(runtime);
    } catch (error) {
      const detail = describeFailure(error);
      await appendActivity(runtime, {
        kind: "provider.turn.start.failed",
        summary: "Provider turn start failed",
        detail,
        requestId: turn.messageId
      });
      // `ensureSession` persisted `starting` for the pending turn start. The
      // provider produced no frames, so nothing else will ever settle it: left
      // alone the tab spins on "starting" forever, `/compact` is refused by its
      // `status === "starting"` guard and the error-state recovery carve-out
      // (`/session/stop`, `/revert`) does not apply either.
      await persistSession(runtime, {
        ...currentSession(runtime),
        status: "error",
        activeTurnId: null,
        lastError: detail
      });
    }
  };

  const cancelQueuedTurns = async (runtime: ThreadRuntime, detail: string): Promise<void> => {
    const queued = runtime.queuedTurns;
    runtime.queuedTurns = [];
    for (const turn of queued) {
      await appendActivity(runtime, {
        kind: "provider.turn.start.failed",
        summary: "Queued message was not sent",
        detail,
        requestId: turn.messageId
      });
    }
  };

  const drainQueuedTurns = async (runtime: ThreadRuntime): Promise<void> => {
    // Ordered replay, one awaited at a time (*T3: `ProviderCommandReactor.ts:327-370`*).
    while (runtime.queuedTurns.length > 0 && !runtime.compacting) {
      const turn = runtime.queuedTurns.shift();
      if (!turn) break;
      await sendTurnEffect(runtime, turn);
    }
  };

  const compactEffect = async (runtime: ThreadRuntime, messageId: string): Promise<void> => {
    try {
      await ensureSession(runtime, { pendingTurnStart: true });
      const head = requireHead(runtime);
      await adapterFor(head.adapter).compact(runtime.id);
      runtime.compacting = false;
      await drainQueuedTurns(runtime);
    } catch (error) {
      runtime.compacting = false;
      await appendActivity(runtime, {
        kind: "provider.turn.start.failed",
        summary: "Context compaction failed",
        detail: describeFailure(error),
        requestId: messageId
      });
      // A queued message is never silently dropped and never sent into a
      // conversation that was not compacted (§3.4).
      await cancelQueuedTurns(runtime, COMPACTION_FAILED_MESSAGE);
    }
  };

  /**
   * goals §5.1: run a host-parsed `/goal …` against the provider. The session
   * is ensured first, exactly as a turn ensures it — after a host restart or a
   * crash the thread has no live provider until something starts one.
   *
   * The result is at most one row: the adapter's non-empty summary as a
   * visible `goal.status`, or the failure as a `goal.command.failed`. Never an
   * HTTP error and never the session's error state: the command was already
   * recorded, and a refused goal command leaves the conversation usable. The
   * goal ITSELF moves only through the adapter's `thread.goal.updated` events.
   */
  const goalCommandEffect = async (
    runtime: ThreadRuntime,
    command: HostGoalCommand,
    goalOptions: GoalCommandOptions
  ): Promise<void> => {
    const head = headOf(runtime);
    if (!head) return;
    // Goals §5.7, the user wins: their own goal command takes a deploy's hold
    // back, resuming nothing — the command below then does exactly what it
    // says (a `/goal resume` sets the goal going again, and the drain waits
    // for it as it did before holds existed). Except `status`, which acts on
    // nothing: a read must not cancel the resume the hold's row promised.
    if (command.kind !== "status" && releaseGoalHoldForUser(runtime)) {
      await saveHeadNow(runtime);
    }
    try {
      const adapter = adapterFor(head.adapter);
      if (!adapter.goalCommand) {
        throw new Error(`${head.adapter} cannot run goal commands.`);
      }
      await ensureSession(runtime);
      const result = await adapter.goalCommand(runtime.id, command, goalOptions);
      const worded = typeof result.summary === "string" && result.summary.length > 0;
      if (command.kind === "resume" && !worded) {
        // Goals §5.7: the provider's own `active` update trails this answer,
        // and until it lands the fold still reads `paused` — the same moment
        // a host resume leaves ({@link goalJustResumed}): no "finished", and a
        // Stop then still pauses the goal.
        runtime.goalResumedAt = clock.now().getTime();
      }
      if (worded) {
        await appendActivity(runtime, {
          kind: GOAL_STATUS_ACTIVITY_KIND,
          tone: "info",
          summary: result.summary
        });
      }
    } catch (error) {
      await appendActivity(runtime, {
        kind: GOAL_COMMAND_FAILED_ACTIVITY_KIND,
        tone: "error",
        summary: "Goal command failed",
        detail: describeFailure(error)
      });
    }
  };

  /**
   * Goals §5.5, §6.2.4: a Stop on a thread whose goal continues pauses the goal
   * FIRST — before any open card is cancelled. On Codex a `cancel` ends the
   * turn by itself, and a goal still active starts the next turn at once,
   * before the adapter's own pause-then-interrupt inside `interruptTurn` gets
   * to run. The adapter skips its own pause only once this pause's
   * notification has reached it; when the notification trails the reply, the
   * adapter pauses a second time — harmless, the goal is already paused.
   *
   * A courtesy in front of the interrupt, never a gate on it: bounded by
   * {@link AGENT_HOST_DEADLINES.goalPauseMs}, and a failure or a timeout is
   * logged and the Stop goes on. No row either way — the user asked to stop,
   * and the goal's own update tells the timeline it is paused.
   *
   * `resumeInFlight` (goals §5.7): the goal was set going again a moment ago
   * ({@link goalJustResumed}) and the fold, still reading `paused`, has not
   * heard of it yet — it is paused all the same, or the provider starts its
   * next turn as soon as its own update lands.
   */
  const pauseContinuingGoal = async (
    runtime: ThreadRuntime,
    adapter: AgentAdapter,
    resumeInFlight = false
  ): Promise<void> => {
    if (
      adapter.goalCommand === undefined ||
      (!resumeInFlight && !goalPauseApplies(runtime, adapter))
    ) {
      return;
    }
    try {
      await withDeadline(() => adapter.goalCommand!(runtime.id, { kind: "pause" }), {
        timeoutMs: AGENT_HOST_DEADLINES.goalPauseMs,
        label: `goal-pause:${adapter.id}`
      });
    } catch (error) {
      logger.warn(`agent-host: could not pause ${runtime.id}'s goal before a Stop`, {
        threadId: runtime.id,
        error: describeFailure(error)
      });
    }
  };

  /** A continuing goal the provider can be asked to pause (goals §5.5). */
  const goalPauseApplies = (runtime: ThreadRuntime, adapter: AgentAdapter): boolean =>
    adapter.goalCommand !== undefined && goalContinues(runtime, adapter);

  /**
   * A turn the fold recorded through its provider-initiated path — no user
   * message started it: a goal's continuation, a turn after a resume. A turn
   * row that cannot be found is treated as the user's, and protected.
   */
  const isProviderInitiatedTurn = (runtime: ThreadRuntime, turnId: string): boolean => {
    const turn = (runtime.state.turns ?? []).find((entry) => entry.turnId === turnId);
    return turn !== undefined && turn.userMessageId === undefined;
  };

  /** Cards first, then the provider (§4.1); a refusal is a row, never an HTTP error. */
  const interruptTurnNow = async (
    runtime: ThreadRuntime,
    adapter: AgentAdapter,
    turnId: string | undefined
  ): Promise<void> => {
    await settlePendingRequests(runtime);
    options.onTurnInterrupt?.(runtime.id);
    try {
      await adapter.interruptTurn(runtime.id, turnId);
      runtime.watchdog?.stop();
    } catch (error) {
      await appendActivity(runtime, {
        kind: "provider.turn.interrupt.failed",
        summary: "Provider turn interrupt failed",
        detail: describeFailure(error),
        turnId: turnId ?? null
      });
    }
  };

  /**
   * Goals §5.5: a Stop on a thread whose goal CONTINUES — or was set going
   * again a moment ago, its update still on its way (§5.7,
   * `resumeInFlight`). The goal is paused first, then the turn to stop is
   * read AGAIN — the provider may have ended
   * the Stop's turn and started its next goal turn before the Stop, or while
   * the pause was being asked:
   * - no turn named, or the named turn still running → it is interrupted, as
   *   any Stop interrupts;
   * - the named turn is over → the staleness guard's case: the turn running
   *   now is interrupted when the provider started it by itself (no user
   *   message behind it), and left alone when the user started it — the
   *   guard's protection of the user's own next turn holds. With nothing
   *   running, the pause was the whole Stop.
   * Either way in the normal order: pause, then cards, then the interrupt.
   */
  const stopContinuingGoal = async (
    runtime: ThreadRuntime,
    adapter: AgentAdapter,
    turnId: string | undefined,
    resumeInFlight = false
  ): Promise<void> => {
    await pauseContinuingGoal(runtime, adapter, resumeInFlight);
    const activeTurnId = currentSession(runtime).activeTurnId;
    if (turnId === undefined || activeTurnId === turnId) {
      await interruptTurnNow(runtime, adapter, turnId);
      return;
    }
    if (activeTurnId !== null && isProviderInitiatedTurn(runtime, activeTurnId)) {
      await interruptTurnNow(runtime, adapter, activeTurnId);
    }
  };

  const interruptEffect = async (
    runtime: ThreadRuntime,
    turnId: string | undefined,
    housekeeping = false
  ): Promise<void> => {
    // Goals §5.7: a goal set going again a moment ago — a held goal this host
    // released, or the user's own `/goal resume` — reads `paused` until the
    // provider's own update lands, and a Stop in that moment must pause it
    // all the same. Read before the release below forgets the resume.
    const stoppedHead = headOf(runtime);
    const resumeInFlight =
      stoppedHead !== null &&
      goalJustResumed(runtime, stoppedHead, options.adapters.get(stoppedHead.adapter));
    // Goals §5.7, the user wins: a Stop takes a deploy's hold back and resumes
    // nothing. The held goal is paused already — `goalPauseApplies` reads
    // false below — so what follows is an ordinary interrupt of whatever runs.
    if (releaseGoalHoldForUser(runtime)) {
      await saveHeadNow(runtime);
    }
    await cancelQueuedTurns(
      runtime,
      "Context compaction was interrupted. Send this message again to continue."
    );
    // Host updates R6: a continuation waiting to retry its start runs nothing
    // to interrupt — the Stop takes it back instead.
    if (await cancelWaitingContinuation(runtime)) return;
    const head = headOf(runtime);
    const adapter = head ? options.adapters.get(head.adapter) : undefined;
    const session = currentSession(runtime);
    const live =
      adapter !== undefined && adapter.hasSession(runtime.id) && session.status !== "stopped";
    if (live && (goalPauseApplies(runtime, adapter) || resumeInFlight)) {
      await stopContinuingGoal(runtime, adapter, turnId, resumeInFlight);
      return;
    }
    // Interrupt is turn-scoped (§4.1): a Stop the client aimed at a turn that
    // is no longer the active one must not kill the next turn. Enforced here so
    // no adapter can forget it.
    if (
      turnId !== undefined &&
      session.activeTurnId !== null &&
      session.activeTurnId !== turnId
    ) {
      logger.debug("agent-host: dropping a stale interrupt", {
        threadId: runtime.id,
        turnId,
        activeTurnId: session.activeTurnId
      });
      return;
    }
    if (!live) {
      // Orquester's own interrupt (`cascade: false`) found nothing left to
      // stop — the busy switch's second one, after the first ended the
      // session: its job is done, not failed.
      if (housekeeping) return;
      // Against a thread with no bound session, or one already stopped, the
      // host appends an activity rather than answering an HTTP error (§6.2).
      await appendActivity(runtime, {
        kind: "provider.turn.interrupt.failed",
        summary: "Provider turn interrupt failed",
        detail: "No active provider session is bound to this thread.",
        turnId: turnId ?? null
      });
      return;
    }
    await interruptTurnNow(runtime, adapter, turnId);
  };

  const approvalEffect = async (
    runtime: ThreadRuntime,
    requestId: string,
    decision: Parameters<AgentAdapter["respondToApproval"]>[2],
    responseOptions?: ApprovalResponseOptions
  ): Promise<void> => {
    const head = headOf(runtime);
    const adapter = head ? options.adapters.get(head.adapter) : undefined;
    if (!adapter || !adapter.hasSession(runtime.id)) {
      await appendActivity(runtime, {
        kind: "provider.approval.respond.failed",
        summary: "Provider approval response failed",
        detail: "No active provider session is bound to this thread.",
        requestId
      });
      return;
    }
    try {
      await adapter.respondToApproval(
        runtime.id,
        requestId,
        decision,
        ...(responseOptions !== undefined ? [responseOptions] : [])
      );
    } catch (error) {
      await appendActivity(runtime, {
        kind: "provider.approval.respond.failed",
        summary: "Provider approval response failed",
        detail: describeFailure(error),
        requestId
      });
    }
  };

  /**
   * The prose a message-mode answer becomes.
   *
   * **Every question is echoed before its answer**, joined by blank lines, and
   * each question's attachments follow as `Attached file: <name> (<path>)`
   * lines — T3 `decider.ts:1642-1660`. The echo is not decoration: the provider
   * parked no request, so the agent receives this as an ordinary user turn and
   * has nothing but the text to tell it which question was answered. The old
   * shape dropped the question whenever there was exactly one, which reads as
   * a bare "yes" arriving from nowhere in a transcript the agent resumes
   * later. A multi-select answer is joined with commas.
   *
   * The line names the absolute host path (`pathById`), where T3's printed the
   * id, which means nothing to an agent: the steer carries the same refs, and
   * the adapters' `Attached files:` block (§4.5) then finds every path already
   * named and appends nothing — so the echo says both which question a file
   * belongs to and where it is. An image gets the same line: Claude, Codex and
   * OpenCode ingest it natively as well; Grok ingests nothing and reads the
   * path. `decide` refuses an answer whose file no longer resolves before this
   * runs, so every line names a real path.
   */
  const answerMessageText = (
    questions: readonly { id: string; question: string }[],
    answers: Record<string, unknown>,
    attachmentsByQuestionId?: Record<string, AttachmentRef[]>,
    pathById: Record<string, string> = {}
  ): string => {
    const parts: string[] = [];
    for (const entry of questions) {
      const raw = answers[entry.id];
      const value = Array.isArray(raw)
        ? raw.filter((item): item is string => typeof item === "string").join(", ")
        : typeof raw === "string"
          ? raw
          : "";
      const attachments = attachmentsByQuestionId?.[entry.id] ?? [];
      if (value.trim().length === 0 && attachments.length === 0) continue;
      const lines = [`${entry.question}\n${value.trim()}`.trimEnd()];
      for (const attachment of attachments) {
        lines.push(attachedFileLine(attachment.name, pathById[attachment.id]));
      }
      parts.push(lines.join("\n"));
    }
    return parts.join("\n\n");
  };

  const answerEffect = async (
    runtime: ThreadRuntime,
    requestId: string,
    answers: Record<string, unknown>,
    attachmentsByQuestionId: Record<string, AttachmentRef[]> | undefined
  ): Promise<void> => {
    const head = headOf(runtime);
    const adapter = head ? options.adapters.get(head.adapter) : undefined;
    if (!adapter || !adapter.hasSession(runtime.id)) {
      await appendActivity(runtime, {
        kind: "provider.user-input.respond.failed",
        summary: "Provider question response failed",
        detail: "No active provider session is bound to this thread.",
        requestId
      });
      return;
    }
    // §6.2: attachments are folded into the answer by the host, so the adapter
    // interface stays free of a second attachment channel — as the
    // `Attached file: <name> (<absolute path>)` lines a message-mode echo
    // prints, after the answer. `decide` refused any file that did not
    // resolve; "(not available)" covers one that vanished since, rather than
    // a bare name the agent cannot tell from prose.
    const folded: Record<string, unknown> = { ...answers };
    for (const [questionId, attachments] of Object.entries(attachmentsByQuestionId ?? {})) {
      if (attachments.length === 0) continue;
      const lines: string[] = [];
      for (const attachment of attachments) {
        let path: string | undefined;
        try {
          path = await store.resolveAttachment(runtime.id, attachment.id);
        } catch {
          path = undefined;
        }
        lines.push(attachedFileLine(attachment.name, path));
      }
      // A multi-select answer stays an array, its lines one more entry after
      // the selections: every adapter matches each selection to its option
      // (Grok reads anything unmatched as a free-text note), so joining them
      // into one string would lose them as selections. A single answer is text.
      const answer = folded[questionId];
      const block = lines.join("\n");
      folded[questionId] = Array.isArray(answer)
        ? [...answer.filter((item): item is string => typeof item === "string"), block]
        : typeof answer === "string" && answer.length > 0
          ? `${answer}\n\n${block}`
          : block;
    }
    try {
      await adapter.respondToUserInput(runtime.id, requestId, folded);
    } catch (error) {
      await appendActivity(runtime, {
        kind: "provider.user-input.respond.failed",
        summary: "Provider question response failed",
        detail: describeFailure(error),
        requestId
      });
    }
  };

  /**
   * §6.3: "the bounds are checked against the file the host stat'd, not against
   * what the client claimed". The upload hop checks the stat against the
   * *declared* mime and the command hop checks the *declared* size, so neither
   * alone closes the gap — this is the one place both are known.
   *
   * Resolves every ref of a turn, in order, against the thread's attachments
   * dir and stamps the STAT'd size on it: that size is what the adapter judges
   * native ingestion on (OpenCode's 20 MiB file-part cap). Throws
   * `INVALID_COMMAND` for the first attachment that is gone or over its bound.
   */
  const resolveTurnAttachments = async (
    threadId: string,
    refs: readonly AttachmentRef[]
  ): Promise<AttachmentRef[]> => {
    const resolved: AttachmentRef[] = [];
    for (const ref of refs) {
      let path: string;
      try {
        path = await store.resolveAttachment(threadId, ref.id);
      } catch {
        throw invalidCommand(`Attachment '${ref.name}' is not available.`);
      }
      let sizeBytes: number;
      try {
        sizeBytes = (await stat(path)).size;
      } catch {
        throw invalidCommand(`Attachment '${ref.name}' is not available.`);
      }
      const limit = ref.type === "image" ? MAX_TURN_IMAGE_BYTES : MAX_TURN_FILE_BYTES;
      if (sizeBytes > limit) {
        throw invalidCommand(
          `Attachment '${ref.name}' is ${sizeBytes} bytes, over the ${limit}-byte limit.`
        );
      }
      resolved.push({ ...ref, sizeBytes });
    }
    return resolved;
  };

  /**
   * The highest checkpoint count the fold holds. NOT the thread's turn count:
   * turns count by ORDER (§5.5, `startedTurns`), and the checkpoint list is
   * sparse wherever git was absent, a capture failed or history was resumed.
   * Only the diff route's range check and the placeholder's no-ordinal
   * fallback still read it.
   */
  const maxCheckpointTurnCount = (runtime: ThreadRuntime): number =>
    (runtime.state.checkpoints ?? []).reduce(
      (max, checkpoint) => Math.max(max, checkpoint.checkpointTurnCount),
      0
    );

  const rewindProvider = async (runtime: ThreadRuntime, head: ThreadHead, target: RollbackTarget): Promise<void> => {
    const adapter = adapterFor(head.adapter);
    // A stopped tab or a new host has the conversation on disk only.
    // Load it in its own account. A file-backed adapter can open directly
    // on the cut, saving a provider launch and shutdown.
    if (!adapter.hasSession(runtime.id) && persistedResumeCursor(runtime, head) !== undefined) {
      await ensureSession(runtime, { rewind: target });
      if (adapter.startRewoundSession) return;
    }
    const bound = runtime.bound;
    const replacement = await adapter.rollbackThread(runtime.id, target.droppedTurnIds.length, target);
    // A native fork moves the conversation even if no further turn is
    // sent. Claude also closes the old process, which clears runtime.bound.
    if (!replacement) return;
    if (bound && adapter.hasSession(runtime.id)) runtime.bound = { ...bound, session: replacement };
    if (replacement.resumeCursor !== undefined) {
      await upsertBinding(runtime, { resumeCursor: replacement.resumeCursor });
      await persistSession(runtime, { ...currentSession(runtime), resumeCursor: replacement.resumeCursor });
    }
  };

  /**
   * §5.5, cut by turn ORDER. `targetTurnCount` is the number of started turns
   * kept; the rest are named to the adapter by id (`RollbackTarget`), and
   * their checkpoints are pruned by their own counts as well as by `> target`
   * — a thread checkpointed before the counts followed the turns can hold a
   * dropped turn's ref far below the target.
   */
  const revertEffect = async (runtime: ThreadRuntime, targetTurnCount: number): Promise<void> => {
    const head = headOf(runtime);
    if (!head) return;
    try {
      // §5.5 step 2, before anything on disk, in the ref store or in the
      // provider is touched.
      checkpoints.assertRollbackSupported(head.adapter);
      const started = startedTurns(runtime.state.turns ?? []);
      const dropped = started.slice(targetTurnCount);
      const retained = started.slice(0, targetTurnCount);
      const droppedTurnIds = dropped.map((turn) => turn.turnId);
      if (dropped.length > 0) {
        await rewindProvider(runtime, head, {
          firstRemovedTurnId: dropped[0]!.turnId,
          droppedTurnIds,
          retainedTurnIds: retained.map((turn) => turn.turnId)
        });
      }
      const droppedIds = new Set(droppedTurnIds);
      await rearmRewoundForkHandoff(runtime, head, droppedIds);
      const droppedTurnCounts = [
        ...new Set(
          (runtime.state.checkpoints ?? [])
            .filter(
              (checkpoint) => checkpoint.turnId !== null && droppedIds.has(checkpoint.turnId)
            )
            .map((checkpoint) => checkpoint.checkpointTurnCount)
        )
      ];
      await checkpoints.pruneAbove({
        threadId: runtime.id,
        cwd: head.cwd,
        targetTurnCount,
        droppedTurnCounts
      });
      await append(runtime, [
        buildEvent(runtime.id, "thread.reverted", { turnCount: targetTurnCount })
      ]);
      runtime.revertedTo = targetTurnCount;
      await store.pruneAttachments({ threadId: runtime.id }).catch(() => undefined);
    } catch (error) {
      // Any failure is appended as an activity with tone `error`, not raised as
      // a modal (§5.5 step 6).
      await appendActivity(runtime, {
        kind: "checkpoint.revert.failed",
        summary: "Rewind failed",
        detail: describeFailure(error),
        payload: { turnCount: targetTurnCount }
      });
    }
  };

  // -------------------------------------------------------------------------
  // Commands (§6.2)
  // -------------------------------------------------------------------------

  interface Decision {
    events: AppendableDomainEvent[];
    /** Provider work, run on the thread's effect queue after the receipt lands. */
    effect?: () => Promise<void>;
    /**
     * Runs **synchronously** right after the commit, still inside the command
     * queue. The compaction queue of §3.4 needs this: whether a `/turn` is
     * queued or dispatched is decided at command time, while the compaction is
     * genuinely in flight, not later when the effect queue reaches it.
     */
    schedule?: () => void;
  }

  /**
   * The approvals a redirect declines (`TurnCommandBody.declineApprovals`): every
   * pending approval nobody has answered yet, when the user saw them all. One
   * already answered — resolved, or its answer committed and the provider's
   * resolution still on its way (the fold's `answeredApprovals`: another tab's
   * Approve, an MCP `respond_to_request`) — is skipped: declining it too would
   * answer it twice. Refused when an unanswered approval is pending that the
   * list does not name: it arrived after the user sent, and they have not read it.
   */
  const redirectDeclines = (runtime: ThreadRuntime, listed: readonly string[] | undefined): string[] => {
    if (listed === undefined) return [];
    const seen = new Set(listed);
    const answered = runtime.state.answeredApprovals;
    const open = (runtime.state.pending?.approvals ?? []).filter(
      (approval) => answered?.has(approval.requestId) !== true
    );
    if (open.some((approval) => !seen.has(approval.requestId))) {
      throw commandRejected(APPROVAL_ARRIVED_REASON);
    }
    return open.map((approval) => approval.requestId);
  };

  /**
   * The declined approvals that are a subagent's (`PendingApproval.requestingAgentId`) on an
   * adapter that hands a denial's text to the agent that asked
   * (`AdapterCapabilities.approvalFeedbackToSubagents`): those get the user's words.
   */
  const subagentFeedbackRequests = (
    runtime: ThreadRuntime,
    head: ThreadHead,
    declined: readonly string[]
  ): Set<string> => {
    if (declined.length === 0) return new Set();
    if (options.adapters.get(head.adapter)?.capabilities.approvalFeedbackToSubagents !== true) {
      return new Set();
    }
    const listed = new Set(declined);
    return new Set(
      (runtime.state.pending?.approvals ?? [])
        .filter((approval) => listed.has(approval.requestId) && approval.requestingAgentId !== undefined)
        .map((approval) => approval.requestId)
    );
  };

  const turnIsActive = (runtime: ThreadRuntime): boolean => {
    const session = currentSession(runtime);
    if (session.activeTurnId !== null) return true;
    return (runtime.state.turns ?? []).some((turn: Turn) => !SETTLED_TURN_STATES.has(turn.state));
  };

  /**
   * Both delivery preconditions exclude startup, compaction and open requests. Only ifReady
   * accepts an active turn, and only once the provider has assigned it an id for steering.
   */
  const threadReadyForDelivery = (runtime: ThreadRuntime, allowSteer = false): boolean => {
    const session = currentSession(runtime);
    if (session.status === "starting") return false;
    if ((!allowSteer || session.activeTurnId === null) && (turnIsActive(runtime) || session.status === "running")) return false;
    if (runtime.compacting || runtime.queuedTurns.length > 0) return false;
    const pending = runtime.state.pending;
    return (pending?.approvals.length ?? 0) === 0 && (pending?.userInputs.length ?? 0) === 0;
  };

  /**
   * Idle compaction (`@orquester/api` `idle-compaction.ts`): the daemon's own `/compact`, sent
   * before the chat's prompt cache expires. Refused before anything is committed — and so with no
   * receipt, the same id may come again for the next window — unless `turnId` is still the latest
   * turn, settled `completed`, and the chat is idle as a delivery reads it (no turn, no session
   * starting or running, no compaction, no approval or question). A chat that moved on since the
   * daemon looked is never compacted under the user. Then the ordinary compaction, its message
   * marked as sent by Orquester.
   */
  const decideIdleCompaction = (
    runtime: ThreadRuntime,
    commandId: string,
    idle: { turnId: string }
  ): Decision => {
    const latest = (runtime.state.turns ?? []).at(-1);
    if (latest === undefined || latest.turnId !== idle.turnId || latest.state !== "completed") {
      throw new IdleCompactionRefusal("The chat moved on since this idle compaction was scheduled.");
    }
    if (!threadReadyForDelivery(runtime)) {
      throw new IdleCompactionRefusal("The chat is not idle; the idle compaction waits for its next idle point.");
    }
    try {
      return decideCompaction(runtime, commandId, COMPACT_COMMAND_TEXT, IDLE_COMPACTION_SENT_BY);
    } catch (error) {
      // Every refusal of an idle compaction is of the moment: none may become this id's receipt.
      if (error instanceof AgentChatCommandError) throw new IdleCompactionRefusal(error.message);
      throw error;
    }
  };

  const decideCompaction = (
    runtime: ThreadRuntime,
    commandId: string,
    text: string,
    sentBy?: ThreadMessageSentBy
  ): Decision => {
    const session = currentSession(runtime);
    const userMessages = (runtime.state.items ?? []).filter(
      (item) => item.kind === "message" && item.role === "user"
    );
    if (userMessages.length === 0) {
      throw commandRejected("Context compaction requires an existing conversation.");
    }
    // A compaction in flight, or turns queued behind one, is named first — it
    // ends by itself, and a goal command waits for it too (the account-switch
    // gate names it first for the same reason).
    if (runtime.compacting || runtime.queuedTurns.length > 0) {
      throw compactionUnavailable(
        "Context compaction is unavailable while a provider turn is running."
      );
    }
    if (session.status === "starting" || session.status === "running" || turnIsActive(runtime)) {
      // Goals §5.5: under a continuing goal, waiting for the turn to finish is
      // useless advice — the provider starts the next one by itself. Except a
      // goal held for an Orquester update (§5.7): it is paused already and
      // starts no next turn, so this turn ending is exactly what to wait for.
      const head = headOf(runtime);
      const adapter = head === null ? undefined : options.adapters.get(head.adapter);
      throw compactionUnavailable(
        head !== null && goalContinuingNow(runtime, head, adapter) && !goalHeld(runtime, adapter)
          ? "Pause the goal before compacting."
          : "Context compaction is unavailable while a provider turn is running."
      );
    }
    const messageId = ids.messageId("user:");
    const occurredAt = clock.nowIso();
    return {
      events: [
        buildEvent(
          runtime.id,
          "thread.message-sent",
          {
            messageId,
            role: "user",
            // Persisted verbatim and rendered as a compaction marker (§4.6.5(b)).
            text,
            streaming: false,
            turnId: null,
            ...(sentBy !== undefined ? { sentBy } : {})
          },
          { commandId, occurredAt }
        )
      ],
      schedule: () => {
        // Claimed synchronously, so a `/turn` committed a moment later is
        // queued rather than dispatched into an uncompacted conversation.
        runtime.compacting = true;
        void runEffect(runtime, () => compactEffect(runtime, messageId));
      }
    };
  };

  /**
   * goals §5.1: a `/goal …` the host parsed is a goal command, not a turn.
   *
   * The user's text is committed as their message — on the running turn when
   * there is one, exactly like a steer's — and **no
   * `thread.turn-start-requested`**: the host starts no turn, so no pending
   * row opens for one. Any turn Codex then starts by itself (a goal set active
   * continues at once) arrives as a provider-initiated turn and is recorded by
   * the fold's adoption path like any other.
   *
   * Refused, before anything is committed, while a compaction runs or turns
   * are queued behind one — the same moment `decideCompaction` refuses at: the
   * effect queue would otherwise run the command after messages the user sent
   * later, or after a compaction that failed and dropped them.
   */
  const decideGoalCommand = (
    runtime: ThreadRuntime,
    head: ThreadHead,
    commandId: string,
    request: {
      input: string;
      command: HostGoalCommand;
      context: ComposerContextRecord[] | undefined;
      modelSelection: ModelSelection | undefined;
    }
  ): Decision => {
    if (runtime.compacting || runtime.queuedTurns.length > 0) {
      throw invalidCommand("Wait for the compaction to finish before changing the goal.");
    }
    const { input, command, context, modelSelection } = request;
    const occurredAt = clock.nowIso();
    const events: AppendableDomainEvent[] = [];
    // A model picked together with the command is recorded exactly as a turn
    // records it, so the next turn Orquester starts runs on it — AND handed to
    // the goal command: the provider starts a goal's turns by itself (Codex),
    // on the thread's own settings, and the adapter applies the new model
    // before the goal request so those turns run on it too.
    const changedModel =
      modelSelection !== undefined && !modelSelectionEquals(modelSelection, head.modelSelection)
        ? modelSelection
        : undefined;
    if (changedModel !== undefined) {
      events.push(
        buildEvent(
          runtime.id,
          "thread.meta-updated",
          { modelSelection: changedModel },
          { commandId, occurredAt }
        )
      );
    }
    events.push(
      buildEvent(
        runtime.id,
        "thread.message-sent",
        {
          messageId: ids.messageId("user:"),
          role: "user",
          // As typed: the command is the provider's business, the bubble the user's.
          text: input,
          streaming: false,
          turnId: currentSession(runtime).activeTurnId,
          ...(context !== undefined ? { context } : {})
        },
        { commandId, occurredAt }
      )
    );
    return {
      events,
      schedule: () => {
        void runEffect(runtime, () =>
          goalCommandEffect(
            runtime,
            command,
            changedModel !== undefined ? { modelSelection: changedModel } : {}
          )
        );
      }
    };
  };

  /**
   * Async for one branch only: a message-mode `answer` resolves its attachment
   * paths before its events are built, because the text naming them commits
   * together with the resolved activity (§6.2). Safe because `command` calls
   * this inside the thread's command queue — the queue every `commit` and
   * `append` takes — so nothing can move `runtime.state` across the await.
   * That guarantee stops at the command queue: the fields the effect queue
   * writes (`bound`, `compacting`, `queuedTurns`, …) are not covered, so read
   * them before the await or in `schedule`.
   */
  const decide = async (
    runtime: ThreadRuntime,
    name: AgentChatCommandName,
    raw: unknown,
    commandId: string
  ): Promise<Decision> => {
    const body = requireBody(raw);
    const head = requireHead(runtime);
    const session = currentSession(runtime);

    // 409 for any command against a thread in `error` except `/session/stop`
    // and `/revert` — without that carve-out a wedged session is unrecoverable.
    // A new message is let through too, unless the log itself is unreadable:
    // its send path restarts the errored session from the persisted cursor
    // (`ensureSession`), which is what "Send a new message to continue" — the
    // notice a restart that could not continue a turn writes — promises. Before,
    // the user had to stop a session that was already dead, or close the tab.
    if (
      (session.status === "error" || runtime.parseError !== null) &&
      !COMMANDS_ALLOWED_IN_ERROR_STATE.has(name) &&
      !(name === "turn" && runtime.parseError === null)
    ) {
      throw commandRejected(
        "This thread's session is in an error state. Stop the session or rewind to continue."
      );
    }

    switch (name) {
      case "turn": {
        const input = parseTurnInput(body.input);
        const attachments = parseAttachments(body.attachments);
        const context = parseComposerContext(body.context);
        const interactionMode = parseInteractionMode(body.interactionMode);
        // The agent exchange another chat's tool (or Orquester delivering a reply or merge) caused
        // this turn in (unified MCP design 2026-10-15 §8.4). The daemon alone sets it — the remote
        // transport strips it — so a value that does not parse is dropped, never a refusal.
        const causedBy = parseCausedBy(body.causedBy);
        // A redirect over pending approvals (`TurnCommandBody.declineApprovals`); parsed up
        // front so a malformed list refuses before anything else is decided.
        const declineApprovals = parseDeclineApprovals(body.declineApprovals);
        // A request may have opened since the daemon checked the head. Refuse before writing
        // a receipt so the same command can retry. ifIdle always wins when both are supplied.
        const allowSteer = body.ifReady === true && body.ifIdle !== true;
        if ((body.ifIdle === true || allowSteer) && !threadReadyForDelivery(runtime, allowSteer)) {
          throw new TurnNotIdleRefusal();
        }
        runtime.lastInteractionMode = interactionMode;
        const modelSelection =
          body.modelSelection === undefined
            ? undefined
            : parseModelSelection(body.modelSelection);
        if (input.length === 0 && attachments.length === 0) {
          throw invalidCommand("A turn needs input or at least one attachment.");
        }
        // R2-7: refuse BEFORE anything is committed. The adapter throws for the
        // same text, but that happens in the turn effect — after the user's
        // message is on disk and rendered, which is the bug.
        const blocked = blockedProviderCommandMessage(head.adapter, input);
        if (blocked !== null) {
          throw invalidCommand(blocked);
        }
        // A compaction waits for the turn the card holds, so it can redirect nothing.
        if (declineApprovals !== undefined && isHostNativeCompact({ text: input, attachments })) {
          throw commandRejected(REDIRECT_COMPACT_REASON);
        }
        // §4.6.5(b): the same host path as the `/compact` command, including
        // its refusal and queueing rules.
        if (isHostNativeCompact({ text: input, attachments })) {
          return decideCompaction(runtime, commandId, input);
        }
        // goals §5.1: where goals are the HOST's to parse (Codex), `/goal …` is
        // a goal command and never reaches the model as text (T3 #13252). A
        // malformed one is refused here, before anything is committed (R2-7).
        if (options.adapters.get(head.adapter)?.capabilities.goals?.command === "host") {
          const goalCommand = parseHostGoalCommand(input, attachments);
          if (goalCommand !== null) {
            if ("error" in goalCommand) {
              throw invalidCommand(goalCommand.error);
            }
            return decideGoalCommand(runtime, head, commandId, {
              input,
              command: goalCommand,
              context,
              modelSelection
            });
          }
        }

        // The approvals this message declines, in the order the fold holds them: every listed
        // one still pending. One the user never saw refuses the whole send — declining it on
        // their behalf would answer a request they have not read.
        const declined = redirectDeclines(runtime, declineApprovals);
        // A subagent's approval takes the user's words as its denial — the only
        // way they reach the agent that asked. When every declined approval is
        // a subagent's, the message goes there alone: nothing is steered into
        // the main agent, and a denial carries no files.
        const feedbackTo = subagentFeedbackRequests(runtime, head, declined);
        const feedbackOnly = declined.length > 0 && feedbackTo.size === declined.length;
        if (feedbackOnly && attachments.length > 0) {
          throw commandRejected(SUBAGENT_FEEDBACK_ATTACHMENTS_REASON);
        }

        const messageId = ids.messageId("user:");
        const occurredAt = clock.nowIso();
        const events: AppendableDomainEvent[] = [];
        // Each decline is the same `approval-response-requested` an answer on the card writes,
        // under this command, ahead of the message it makes way for.
        for (const requestId of declined) {
          events.push(
            buildEvent(
              runtime.id,
              "thread.approval-response-requested",
              { requestId, decision: "decline" },
              { commandId, occurredAt, metadata: { requestId } }
            )
          );
        }
        if (
          modelSelection !== undefined &&
          !modelSelectionEquals(modelSelection, head.modelSelection)
        ) {
          events.push(
            buildEvent(runtime.id, "thread.meta-updated", { modelSelection }, { commandId, occurredAt })
          );
        }
        events.push(
          buildEvent(
            runtime.id,
            "thread.message-sent",
            {
              messageId,
              role: "user",
              text: input,
              streaming: false,
              turnId: session.activeTurnId,
              ...(attachments.length > 0 ? { attachments } : {}),
              ...(context !== undefined ? { context } : {}),
              // A steer carries its own mode: every adapter applies it to the
              // running turn (Claude/Grok switch the live session, Codex and
              // OpenCode send it with the steered prompt), so a default turn
              // steered into plan now plans — `currentInteractionMode` reads
              // it off this message (T6-M2). A new turn's mode is on its
              // `turn-start-requested` instead. A subagent's answer steers
              // nothing, so it carries none.
              ...(session.activeTurnId !== null && !feedbackOnly ? { interactionMode } : {})
            },
            { commandId, occurredAt }
          )
        );
        // Steering: `sendTurn` while a turn is active reuses the active turn id
        // and injects into the running loop. It is neither an error nor a
        // second turn (§4.1), so no pending turn row is opened for it. A
        // subagent's answer is recorded as the user's message and starts nothing.
        if (session.activeTurnId === null && !feedbackOnly) {
          events.push(
            buildEvent(
              runtime.id,
              "thread.turn-start-requested",
              {
                turnId: null,
                messageId,
                interactionMode,
                ...(modelSelection !== undefined ? { modelSelection } : {}),
                // A steer joins the running turn and leaves its own exchange (no event here).
                ...(causedBy !== undefined ? { causedBy } : {})
              },
              { commandId, occurredAt }
            )
          );
        }

        // The upload cap keyed on the mime the CLIENT declared at upload time,
        // and the command bounds key on the size it declares here — so a
        // 40 MiB file uploaded as `application/octet-stream` could be sent as a
        // 1 KB "image". §6.3's rule is that the bounds hold against the file
        // the host STAT'd: `sendTurnEffect` re-checks it on EVERY path that
        // sends, including a turn queued behind a compaction and a message-mode
        // answer, which a check here would miss.
        const queuedTurn: QueuedTurn = {
          messageId,
          input,
          attachments,
          interactionMode,
          ...(modelSelection !== undefined ? { modelSelection } : {})
        };
        return {
          events,
          schedule: () => {
            // The declines go first, on the same effect queue: the provider
            // is unblocked (and, where it takes one, told why) before the
            // message reaches it as a steer. A decline that fails writes its
            // `respond.failed` row and the message is sent all the same.
            if (declined.length > 0) {
              void runEffect(runtime, async () => {
                for (const requestId of declined) {
                  await approvalEffect(
                    runtime,
                    requestId,
                    "decline",
                    feedbackTo.has(requestId) ? { redirect: true, feedback: input } : { redirect: true }
                  );
                }
              });
            }
            if (feedbackOnly) return;
            // A `/turn` that arrives during a compaction is queued per thread
            // and replayed in order afterwards, each awaited before the next is
            // dispatched and the original message id reused so the user sees
            // one bubble, not two (§3.4).
            if (runtime.compacting || runtime.queuedTurns.length > 0) {
              runtime.queuedTurns.push(queuedTurn);
              return;
            }
            void runEffect(runtime, () => sendTurnEffect(runtime, queuedTurn));
          }
        };
      }

      case "interrupt": {
        const turnId = parseOptionalTurnId(body.turnId);
        // The daemon's stop cascade says why it interrupts a delegated chat (socket-trusted; the
        // remote transport strips it): the timeline shows the chat stopped because its parent did.
        // A cause that does not parse is dropped, never a refusal.
        const cause = parseInterruptCause(body.cause);
        const occurredAt = clock.nowIso();
        // Host updates R4: a restart that lands while this Stop is under way does not undo it.
        runtime.userInterruptedTurnId = turnId ?? currentSession(runtime).activeTurnId;
        const events: AppendableDomainEvent[] = [
          buildEvent(
            runtime.id,
            "thread.turn-interrupt-requested",
            { turnId: turnId ?? null },
            { commandId, occurredAt }
          )
        ];
        if (cause !== undefined) {
          events.push(
            buildEvent(
              runtime.id,
              "thread.activity-appended",
              {
                activity: makeActivity({
                  id: ids.eventId(),
                  tone: "info",
                  activityKind: STOP_CASCADED_ACTIVITY_KIND,
                  summary: stopCascadedSummary(cause.action, cause.parentTitle),
                  payload: cause,
                  turnId: turnId ?? null,
                  createdAt: occurredAt
                })
              },
              { commandId, occurredAt }
            )
          );
        }
        return {
          events,
          effect: () => interruptEffect(runtime, turnId, body.cascade === false)
        };
      }

      case "approval": {
        const requestId = parseRequestId(body);
        const decision = parseApprovalDecision(body.decision);
        // One answer per request: a second one (another tab, the MCP, a
        // redirect that got there first) while the provider's resolution of
        // the first is on its way would answer it twice. A retry of the SAME
        // command is its receipt's; this is a different command.
        if (runtime.state.answeredApprovals?.has(requestId) === true) {
          throw commandRejected(APPROVAL_ALREADY_ANSWERED_REASON);
        }
        return {
          events: [
            buildEvent(
              runtime.id,
              "thread.approval-response-requested",
              { requestId, decision },
              { commandId, metadata: { requestId } }
            )
          ],
          effect: () => approvalEffect(runtime, requestId, decision)
        };
      }

      case "answer": {
        const requestId = parseRequestId(body);
        // One answer per question, as for an approval: a second one (another
        // tab, the MCP) while the provider's resolution of the first is on its
        // way would answer it twice. A retry of the SAME command is its receipt's.
        if (runtime.state.answeredQuestions?.has(requestId) === true) {
          throw commandRejected(QUESTION_ALREADY_ANSWERED_REASON);
        }
        const answers = parseAnswers(body.answers);
        const attachmentsByQuestionId = parseAttachmentsByQuestionId(
          body.attachmentsByQuestionId
        );
        // Persisted so an answered card renders without the original request.
        const question = (runtime.state.pending?.userInputs ?? []).find(
          (entry) => entry.requestId === requestId
        );
        const questionTextById: Record<string, string> = {};
        for (const entry of question?.questions ?? []) {
          questionTextById[entry.id] = entry.question;
        }
        // Every attachment must still resolve. An answer naming a file the host
        // no longer has is refused HERE, before anything is committed, so the
        // card stays open instead of closing on an answer that can never reach
        // the agent intact (§6.3). The paths name each file in a message-mode
        // echo.
        const pathById: Record<string, string> = {};
        for (const attachment of Object.values(attachmentsByQuestionId ?? {}).flat()) {
          try {
            pathById[attachment.id] = await store.resolveAttachment(runtime.id, attachment.id);
          } catch {
            throw invalidCommand(`Attachment '${attachment.name}' is not available.`);
          }
        }
        const responseRequested = buildEvent(
          runtime.id,
          "thread.user-input-response-requested",
          {
            requestId,
            answers,
            ...(Object.keys(questionTextById).length > 0 ? { questionTextById } : {})
          },
          { commandId, metadata: { requestId } }
        );
        // §4.5's second question path (Codex `delivery: "async"`, T3
        // `decider.ts:1629-1702`): the provider parked NO request, so there is
        // nothing to reply to over RPC — the answer IS an ordinary message,
        // steered into the running turn (or starting one), and the card
        // closes with the same deterministic activity a dismissal writes.
        //
        // **Resolution and message are ONE command sequence.** T3 commits them
        // with a single `decideCommandSequence([activity.append,
        // turn.start])`, and the reason is an invariant rather than a tidiness
        // preference: the card must not be able to close without the message
        // being committed, nor the message be committed while the card stays
        // open. Here that is one `events` array on one decision — every event
        // below reaches `append` together or not at all — with the steer as the
        // decision's ONLY effect.
        if (question?.responseMode === "message") {
          const text = answerMessageText(
            question.questions,
            answers,
            attachmentsByQuestionId,
            pathById
          );
          if (text.length === 0) {
            throw invalidCommand("An answer needs some text.");
          }
          const occurredAt = clock.nowIso();
          // Deterministic, like the activity's own id (T3 mints
          // `async-answer:<requestId>` for both): a replayed command writes the
          // same message id rather than a duplicate.
          const messageId = `async-answer:${requestId}`;
          const attachments = Object.values(attachmentsByQuestionId ?? {}).flat();
          const events: AppendableDomainEvent[] = [
            responseRequested,
            buildEvent(
              runtime.id,
              "thread.activity-appended",
              {
                activity: makeActivity({
                  id: `async-answer:${requestId}`,
                  tone: "info",
                  activityKind: "user-input.resolved",
                  summary: "User input answered",
                  payload: {
                    requestId,
                    responseMode: "message",
                    answers,
                    ...(attachmentsByQuestionId !== undefined
                      ? { attachmentsByQuestionId }
                      : {})
                  },
                  turnId: session.activeTurnId,
                  createdAt: occurredAt
                })
              },
              { commandId, occurredAt, metadata: { requestId } }
            ),
            buildEvent(
              runtime.id,
              "thread.message-sent",
              {
                messageId,
                role: "user",
                text,
                streaming: false,
                turnId: session.activeTurnId,
                ...(attachments.length > 0 ? { attachments } : {})
              },
              { commandId, occurredAt }
            )
          ];
          if (session.activeTurnId === null) {
            events.push(
              buildEvent(
                runtime.id,
                "thread.turn-start-requested",
                { turnId: null, messageId, interactionMode: runtime.lastInteractionMode },
                { commandId, occurredAt }
              )
            );
          }
          const queuedTurn: QueuedTurn = {
            messageId,
            input: text,
            attachments,
            interactionMode: runtime.lastInteractionMode
          };
          return {
            events,
            schedule: () => {
              if (runtime.compacting || runtime.queuedTurns.length > 0) {
                runtime.queuedTurns.push(queuedTurn);
                return;
              }
              void runEffect(runtime, () => sendTurnEffect(runtime, queuedTurn));
            }
          };
        }
        return {
          events: [responseRequested],
          effect: () => answerEffect(runtime, requestId, answers, attachmentsByQuestionId)
        };
      }

      case "dismiss": {
        const requestId = parseRequestId(body);
        const question = (runtime.state.pending?.userInputs ?? []).find(
          (entry) => entry.requestId === requestId
        );
        if (!question) {
          throw commandRejected("This question has already been answered.");
        }
        // Dismiss is legal ONLY for a message-mode question (T3
        // `decider.ts:1769-1775`): a native callback leaves the provider
        // blocked until it gets a reply, so it still needs an answer or an
        // interrupted turn.
        if (question.responseMode !== "message") {
          throw commandRejected("This question needs an answer. Answer it or stop the turn.");
        }
        const createdAt = clock.nowIso();
        return {
          events: [
            buildEvent(
              runtime.id,
              "thread.activity-appended",
              {
                activity: makeActivity({
                  // The deterministic id of §6.2.
                  id: `async-dismiss:${requestId}`,
                  tone: "info",
                  activityKind: "user-input.resolved",
                  summary: "User input dismissed",
                  payload: { requestId, responseMode: "message" },
                  turnId: session.activeTurnId,
                  createdAt
                })
              },
              { commandId, occurredAt: createdAt, metadata: { requestId } }
            )
          ]
          // The agent is not messaged.
        };
      }

      case "revert": {
        const targetTurnCount = parseTargetTurnCount(body.targetTurnCount);
        // Turns count by ORDER (§5.5) — never by the checkpoint list, which a
        // non-git project, a failed capture or a resumed history leaves sparse.
        const current = startedTurns(runtime.state.turns ?? []).length;
        if (targetTurnCount > current) {
          throw commandRejected(
            `Cannot rewind to turn ${targetTurnCount}: this thread has ` +
              `${current} turn${current === 1 ? "" : "s"}.`
          );
        }
        if (turnIsActive(runtime)) {
          throw commandRejected("Stop the current turn before rewinding this thread.");
        }
        return {
          events: [
            buildEvent(
              runtime.id,
              "thread.checkpoint-revert-requested",
              { targetTurnCount },
              { commandId }
            )
          ],
          effect: () => revertEffect(runtime, targetTurnCount)
        };
      }

      case "compact": {
        const idle = idleCompactionOf(body);
        return idle === null
          ? decideCompaction(runtime, commandId, COMPACT_COMMAND_TEXT)
          : decideIdleCompaction(runtime, commandId, idle);
      }

      case "background": {
        // The user's Ctrl+B (§4.5). Refused, not ignored, where the provider
        // cannot do it — the button is gated on the same capability, so a
        // refusal here means a stale client, and it should hear so.
        const adapter = options.adapters.get(head.adapter);
        if (!adapter?.backgroundTasks || adapter.capabilities.supportsBackgroundTasks !== true) {
          throw commandRejected(`${head.adapter} cannot move a running command to the background.`);
        }
        if (session.activeTurnId === null) {
          throw commandRejected("Nothing is running.");
        }
        const toolUseId =
          typeof body.toolUseId === "string" && body.toolUseId.length > 0
            ? body.toolUseId
            : undefined;
        const createdAt = clock.nowIso();
        return {
          events: [
            buildEvent(
              runtime.id,
              "thread.activity-appended",
              {
                activity: makeActivity({
                  id: `background:${commandId}`,
                  tone: "info",
                  activityKind: "background.requested",
                  summary: toolUseId ? "Moved the command to the background" : "Moved running work to the background",
                  payload: toolUseId ? { toolUseId } : {},
                  turnId: session.activeTurnId,
                  createdAt
                })
              },
              { commandId, occurredAt: createdAt }
            )
          ],
          effect: async () => {
            if (!adapter.hasSession(runtime.id)) {
              await appendActivity(runtime, {
                kind: "provider.background.failed",
                summary: "Could not move the command to the background",
                detail: "No active provider session is bound to this thread."
              });
              return;
            }
            try {
              const moved = await adapter.backgroundTasks!(runtime.id, toolUseId);
              if (!moved) {
                await appendActivity(runtime, {
                  kind: "provider.background.failed",
                  summary: "Nothing to move to the background",
                  detail: "The command had already finished."
                });
              }
            } catch (error) {
              await appendActivity(runtime, {
                kind: "provider.background.failed",
                summary: "Could not move the command to the background",
                detail: describeFailure(error)
              });
            }
          }
        };
      }

      case "task/stop": {
        // One live task — a workflow run, a subagent, a shell — stopped while
        // the turn and every other task keep running. Refused, not ignored,
        // where the provider cannot do it (the Stop is gated on the same
        // capability, so a refusal means a stale client or an MCP caller), and
        // for any row `taskStopRefusal` rules out — a workflow's member among
        // them, which the provider cannot stop on its own.
        const adapter = options.adapters.get(head.adapter);
        if (!adapter?.stopTask || adapter.capabilities.supportsTaskStop !== true) {
          throw commandRejected(`${head.adapter} cannot stop a single background task. Use Stop to end all of them.`);
        }
        const taskId = parseTaskId(body.taskId);
        const refusal = taskStopRefusal(runtime.state.roster, taskId);
        if (refusal !== null) {
          throw commandRejected(refusal);
        }
        const title = runtime.state.roster.find((agent) => agent.id === taskId)?.title ?? taskId;
        const createdAt = clock.nowIso();
        return {
          events: [
            buildEvent(
              runtime.id,
              "thread.activity-appended",
              {
                activity: makeActivity({
                  id: `task-stop:${commandId}`,
                  tone: "info",
                  activityKind: TASK_STOP_REQUESTED_ACTIVITY_KIND,
                  summary: `Stopping ${title}`,
                  // Not `taskId`: a row carrying one joins that task's rows
                  // in the timeline, and this is the user's request, not the
                  // task's.
                  payload: { targetTaskId: taskId },
                  turnId: session.activeTurnId,
                  createdAt
                })
              },
              { commandId, occurredAt: createdAt }
            )
          ],
          effect: async () => {
            if (!adapter.hasSession(runtime.id)) {
              await appendActivity(runtime, {
                kind: TASK_STOP_FAILED_ACTIVITY_KIND,
                summary: `Could not stop ${title}`,
                detail: "No active provider session is bound to this thread.",
                payload: { targetTaskId: taskId }
              });
              return;
            }
            try {
              await adapter.stopTask!(runtime.id, taskId);
            } catch (error) {
              await appendActivity(runtime, {
                kind: TASK_STOP_FAILED_ACTIVITY_KIND,
                summary: `Could not stop ${title}`,
                detail: describeFailure(error),
                payload: { targetTaskId: taskId }
              });
            }
          }
        };
      }

      case "mode": {
        const runtimeMode: RuntimeMode | undefined =
          body.runtimeMode === undefined ? undefined : parseRuntimeMode(body.runtimeMode);
        const modelSelection =
          body.modelSelection === undefined
            ? undefined
            : parseModelSelection(body.modelSelection);
        if (runtimeMode === undefined && modelSelection === undefined) {
          throw invalidCommand("mode requires runtimeMode or modelSelection.");
        }
        const events: AppendableDomainEvent[] = [];
        const occurredAt = clock.nowIso();
        const modeAdapter = options.adapters.get(head.adapter);
        // A live session restarts for either change, which never happens while the thread is busy
        // (`restartBlocker`). A model change waits for the idle point; a permission change is
        // refused instead, so a running agent never keeps permissions the user just took away.
        const busy =
          modeAdapter !== undefined && modeAdapter.hasSession(runtime.id)
            ? restartBlocker(runtime, head, modeAdapter)
            : null;
        if (busy !== null && runtimeMode !== undefined && runtimeMode !== head.runtimeMode) {
          throw commandRejected(
            busy === "turn"
              ? "Wait for the agent to finish the current turn before changing the permission mode."
              : busy === "request"
                ? "Answer the agent's open request before changing the permission mode."
                : busy === "background"
                  ? "Wait for the background work to finish before changing the permission mode."
                  : "Pause the goal before changing the permission mode."
          );
        }
        if (runtimeMode !== undefined && runtimeMode !== head.runtimeMode) {
          events.push(
            buildEvent(
              runtime.id,
              "thread.runtime-mode-set",
              { runtimeMode },
              { commandId, occurredAt }
            )
          );
        }
        if (
          modelSelection !== undefined &&
          !modelSelectionEquals(modelSelection, head.modelSelection)
        ) {
          events.push(
            buildEvent(
              runtime.id,
              "thread.meta-updated",
              { modelSelection },
              { commandId, occurredAt }
            )
          );
          if (busy !== null) {
            events.push(
              buildEvent(
                runtime.id,
                "thread.activity-appended",
                {
                  activity: makeActivity({
                    id: `mode-deferred:${commandId}`,
                    tone: "info",
                    activityKind: "provider.session.restart.deferred",
                    summary: "The new model settings apply once the agent is idle",
                    payload: {},
                    turnId: session.activeTurnId,
                    createdAt: occurredAt
                  })
                },
                { commandId, occurredAt }
              )
            );
          }
        }
        if (events.length === 0) {
          // Nothing changed: still a receipt, still `{seq}`, no provider work.
          events.push(
            buildEvent(
              runtime.id,
              "thread.meta-updated",
              { ...(modelSelection !== undefined ? { modelSelection } : {}) },
              { commandId, occurredAt }
            )
          );
          return { events };
        }
        return {
          events,
          effect: async () => {
            // §3.4: the ensure step is the only thing that restarts a session,
            // and it is a no-op when nothing changed. A thread with no live
            // session is left alone — the next `/turn` starts it with the new
            // mode rather than spending a provider child on a setting change.
            const adapter = options.adapters.get(head.adapter);
            if (!adapter || !adapter.hasSession(runtime.id)) {
              return;
            }
            try {
              await ensureSession(runtime);
            } catch (error) {
              const detail = describeFailure(error);
              await appendActivity(runtime, {
                kind: "provider.turn.start.failed",
                summary: "Provider session restart failed",
                detail
              });
              await persistSession(runtime, {
                ...currentSession(runtime),
                status: "error",
                activeTurnId: null,
                lastError: detail
              });
            }
          }
        };
      }

      case "session/stop": {
        return {
          events: [
            buildEvent(
              runtime.id,
              "thread.session-set",
              {
                session: {
                  ...session,
                  status: "stopped",
                  activeTurnId: null
                }
              },
              { commandId }
            )
          ],
          effect: () => stopSessionInternal(runtime)
        };
      }

      default: {
        const never: never = name;
        throw invalidCommand(`Unknown command '${String(never)}'.`);
      }
    }
  };

  const command = async (
    threadId: string,
    name: AgentChatCommandName,
    raw: unknown
  ): Promise<{ seq: number }> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      return runtime.commands.run(async () => {
        const body = requireBody(raw);
        const commandId = requireCommandId(body);

        // Receipt first: a receipt only proves that exact command was handled.
        const receipt = await store.getReceipt(commandId);
        if (receipt) {
          if (receipt.threadId !== threadId) {
            throw new AgentChatCommandError(
              "COMMAND_ID_CONFLICT",
              `commandId '${commandId}' is already recorded against another thread.`,
              { threadId: receipt.threadId }
            );
          }
          if (receipt.status === "accepted") {
            return { seq: receipt.seq };
          }
          throw replayRecordedRejection(
            receipt.error ?? { code: "COMMAND_REJECTED", message: "Previously rejected." }
          );
        }

        let decision: Decision;
        try {
          decision = await decide(runtime, name, body, commandId);
        } catch (error) {
          if (isAgentChatCommandError(error) && error.recorded) {
            await store
              .putReceipt({
                commandId,
                threadId,
                seq: runtime.state.seq,
                status: "rejected",
                acceptedAt: clock.nowIso(),
                error: {
                  code: error.code,
                  message: error.message,
                  ...(error.detail !== undefined ? { detail: error.detail } : {})
                }
              })
              .catch((writeError: unknown) => {
                logger.warn("agent-host: failed to record a rejected receipt", writeError);
              });
          }
          throw error;
        }

        const result = await commit(runtime, decision.events, {
          commandId,
          status: "accepted"
        });
        // Strictly after the receipt: `/turn` answers as soon as the command is
        // recorded, and a provider refusal becomes a timeline row (§6.2).
        if (decision.schedule) {
          decision.schedule();
        } else if (decision.effect) {
          const effect = decision.effect;
          void runEffect(runtime, effect);
        }
        return { seq: result.seq };
      });
    });

  // -------------------------------------------------------------------------
  // Thread lifecycle (§6.1)
  // -------------------------------------------------------------------------

  const createThread = async (request: CreateHostThreadRequest): Promise<ThreadHead> =>
    whenReady(async () => {
      const threadId = request.threadId;
      if (typeof threadId !== "string" || threadId.length === 0) {
        throw invalidCommand("threadId is required.");
      }
      // Host updates (P2.3 R18): a retiring host takes no new thread (a repeat for one it still owns
      // answers its head, as on any host).
      if (ownership.retiring && ownership.isForeign(threadId)) throw hostRetiring();
      // Counted in flight for the whole creation, in the same step as the check above: a retire
      // meanwhile keeps the new thread (its runtime is headless until `thread.created`).
      return ownership.track(threadId, (async (): Promise<ThreadHead> => {
      const adapterId = options.adapterForRefId(request.refId);
      if (!adapterId) {
        throw invalidCommand(`Registry entry '${request.refId}' has no chat adapter.`);
      }
      const profile = requestedProfile(request, { allowGlobal: false }) ?? undefined;
      const runtime = await loadRuntime(threadId);
      if (runtime.state.head) {
        return requireHead(runtime);
      }
      const modelSelection = parseModelSelection(request.modelSelection);
      const runtimeMode =
        request.runtimeMode === undefined
          ? defaultRuntimeModeFor(request.refId)
          : parseRuntimeMode(request.runtimeMode);
      const home = request.home;
      if (home !== "system" && home !== "account") {
        throw invalidCommand("home must be system or account.");
      }

      let resumeCursor: unknown;
      if (request.resume !== undefined) {
        // E5: the conversation may already be open in another tab. Resuming it
        // there too would advance one provider cursor from two processes, and
        // what the user actually saw was a silent FRESH thread that remembered
        // nothing. Refuse by name unless the adapter can fork it.
        const owner = ownerOfProviderThread(request.resume.conversationId);
        if (owner !== null && owner !== threadId) {
          const canFork =
            options.adapters.get(adapterId)?.capabilities.supportsSessionFork === true;
          if (!canFork) {
            // Titles default to the first prompt, which can be a whole paragraph.
            const fullTitle = headOf(runtimes.get(owner)!)?.title ?? owner;
            const ownerTitle = fullTitle.length > 60 ? `${fullTitle.slice(0, 59)}…` : fullTitle;
            throw new AgentChatCommandError(
              "COMMAND_REJECTED",
              `That conversation is already open in "${ownerTitle}". Close that tab first, or open a new conversation.`,
              { code: "RESUME_UNAVAILABLE", ownerThreadId: owner }
            );
          }
          logger.info("agent-host: forking a conversation already open elsewhere", {
            threadId,
            ownerThreadId: owner
          });
        }
        // §6.1: refused at creation rather than opening a fresh thread the user
        // believes is their old one. The only route that answers this code.
        if (!isUsableConversationId(request.resume.conversationId)) {
          throw new AgentChatCommandError(
            "INVALID_COMMAND",
            "This conversation cannot be resumed with the selected agent.",
            { code: "RESUME_UNAVAILABLE" }
          );
        }
        resumeCursor = resumeCursorFor(adapterId, threadId, request.resume.conversationId);
      }

      return createThreadNow(runtime, request, {
        adapterId,
        modelSelection,
        runtimeMode,
        home,
        resumeCursor,
        // A delegate's parent, as the daemon checked it (spec 2026-10-14 §6).
        lineage: parseThreadLineage(request.lineage),
        profile
      });
      })());
    });

  /**
   * The Agent Profile a create, fork or identity request names: `undefined`
   * when it names none (create: Global; fork: the parent's; identity: the
   * thread's own), `null` for an explicit Global (fork and identity only), else
   * the profile. `profileId` is a mirror of `profile.profileId` and may only
   * agree with it: a `profileId` alone — or a profile that does not read —
   * would otherwise launch the thread as Global, so it is refused.
   */
  /** `ForkHostThreadRequest.profileFallback`, field-wise; undefined when it does not read. */
  const parseProfileFallback = (raw: unknown): { previousProfileId: string; notice: string } | undefined => {
    if (typeof raw !== "object" || raw === null) return undefined;
    const { previousProfileId, notice } = raw as Record<string, unknown>;
    if (typeof previousProfileId !== "string" || typeof notice !== "string" || notice.trim() === "") return undefined;
    return { previousProfileId: previousProfileId.slice(0, 128), notice: notice.slice(0, 500) };
  };

  const requestedProfile = (
    request: { profile?: unknown; profileId?: unknown },
    opts: { allowGlobal: boolean }
  ): HostThreadProfile | null | undefined => {
    const { profile: raw, profileId } = request;
    if (raw === undefined) {
      if (profileId !== undefined) {
        throw invalidCommand("profileId needs the prepared profile (profile) beside it.");
      }
      return undefined;
    }
    if (raw === null) {
      if (!opts.allowGlobal) {
        throw invalidCommand("profile must be an object; omit it for Global.");
      }
      if (profileId !== undefined && profileId !== null) {
        throw invalidCommand("profileId does not match profile.");
      }
      return null;
    }
    const profile = parseHostThreadProfile(raw);
    if (profile === undefined) {
      throw invalidCommand(
        "profile must carry a profileId, a revision and an absolute preparedDir."
      );
    }
    if (profileId !== undefined && profileId !== profile.profileId) {
      throw invalidCommand("profileId does not match profile.");
    }
    return profile;
  };

  /**
   * The create itself, once everything that can refuse has run (§6.1): the
   * `thread.created` (+ a resume's `session-set`), the launch config, the
   * binding a resume seeds, and a resume's eager session start with its
   * history replay. Shared by {@link createThread} and {@link forkThread} —
   * a native fork IS a create-time resume of the forked conversation.
   */
  const createThreadNow = async (
    runtime: ThreadRuntime,
    request: Omit<CreateHostThreadRequest, "profile" | "profileId">,
    input: {
      adapterId: AgentAdapterId;
      modelSelection: ModelSelection;
      runtimeMode: RuntimeMode;
      home: "system" | "account";
      resumeCursor: unknown;
      lineage: ThreadLineage | undefined;
      /** The thread's Agent Profile, resolved and validated by the caller; omitted, Global. */
      profile: HostThreadProfile | undefined;
      /** Runs after the create commits and before the eager session starts. */
      afterCreate?: () => Promise<void>;
    }
  ): Promise<ThreadHead> => {
    const threadId = runtime.id;
    const { adapterId, modelSelection, runtimeMode, home, resumeCursor } = input;
    const occurredAt = clock.nowIso();
    const events: AppendableDomainEvent[] = [
      buildEvent(
        threadId,
        "thread.created",
        {
          projectPath: request.projectPath,
          cwd: request.cwd,
          title: request.title,
          adapter: adapterId,
          refId: request.refId,
          accountId: request.accountId,
          home,
          modelSelection,
          runtimeMode,
          ...(input.lineage !== undefined ? { lineage: input.lineage } : {}),
          // The durable record of the profile (the fold's `head.profileId`);
          // `launch.json` below is what a launch reads.
          ...(input.profile !== undefined
            ? { profileId: input.profile.profileId, profileRevision: input.profile.revision }
            : {})
        },
        { occurredAt }
      )
    ];
    if (resumeCursor !== undefined) {
      events.push(
        buildEvent(
          threadId,
          "thread.session-set",
          { session: { status: "idle", activeTurnId: null, resumeCursor } },
          { occurredAt }
        )
      );
    }
    // Persisted BEFORE the thread exists on the wire: the very first turn
    // may start a session, and it must already see the launcher env.
    const launch = launchConfigFromRequest(request, input.profile);
    runtime.launch = launch;
    await launchConfigs.save(threadId, launch).catch((error: unknown) => {
      logger.warn(`agent-host: failed to persist the launch config for ${threadId}`, error);
    });
    await runtime.commands.run(() => commit(runtime, events));
    runtime.historyPending = resumeCursor !== undefined;
    await saveHeadNow(runtime);
    await input.afterCreate?.();
    if (resumeCursor !== undefined) {
      // §6.1 create-time resume: the binding is seeded here, not at the first
      // session start, so a host that dies before the eager start still has
      // the cursor the tab was opened with.
      await upsertBinding(runtime, {
        adapter: adapterId,
        adapterKey: request.refId,
        runtimeMode,
        providerInstanceId: `${home}:${request.accountId}`,
        status: "stopped",
        resumeCursor
      });
    }
    if (resumeCursor !== undefined) {
      // E2E R2-2: open the session NOW rather than on the first turn. History
      // can only be read through a live provider session, so a lazy start
      // left a resumed tab blank until the user typed — and then replayed the
      // old conversation UNDER the new prompt, because the `/turn` had
      // already committed its message. Queued on `effects`, so it neither
      // delays this response nor races a later turn's session start.
      //
      // The tab's loading screen starts now, before this answers, so the
      // client's first stream already shows it rather than an empty thread.
      reportHistoryImport(runtime, { phase: "reading", done: 0, total: null });
      // Counted in flight like every effect (host updates P2.3 R19); `startSession` refuses a
      // runtime this host has let go of meanwhile.
      void ownership.track(runtime.id, runtime.effects
        .run(() => ensureSession(runtime))
        .catch(async (error: unknown) => {
          // A resume that cannot open its session is reported by the turn
          // that needs it; opening early is an optimisation, not a contract.
          logger.info("agent-host: eager resume session did not open", {
            threadId,
            error: describeFailure(error)
          });
          // But the tab must say so: without a row it showed an empty
          // thread, as if the conversation had never existed (a signed-out
          // account's "Authentication required" was only in this log).
          await appendActivity(runtime, {
            kind: "runtime.warning",
            tone: "info",
            summary: "This conversation could not be opened",
            detail: describeFailure(error)
          }).catch(() => undefined);
        })
        .finally(() => {
          // However the eager start went, the loading screen ends with it.
          if (runtime.historyImport !== null) {
            reportHistoryImport(runtime, { phase: "done", done: 0, total: 0 });
          }
        }));
    }
    return requireHead(runtime);
  };

  /**
   * Thread lineage (spec 2026-10-14 §6): create `request.threadId` as a fork
   * of `parentThreadId`, its conversation the parent's up to the fork point
   * (`resolveForkCut`). The parent is only read — its session, cursor and log
   * stay as they are.
   *
   * - The adapter's native fork (`forkConversation`) answers a cursor the
   *   child resumes exactly as a §6.1 create-time resume, so the eager start
   *   replays the inherited history into the child's timeline.
   * - Without one (Grok), or when it refuses (a cut a compaction made
   *   unreachable, an id the provider cannot place), the child starts fresh
   *   and the parent's conversation waits in `fork-handoff.json` for the
   *   child's first message (`sendTurnEffect`); a row says so.
   * - Nothing before the fork point: a fresh child with the lineage alone.
   */
  const forkThread = async (
    parentThreadId: string,
    request: ForkHostThreadRequest
  ): Promise<ForkHostThreadResponse> =>
    whenReady(async () => {
      const threadId = request.threadId;
      if (typeof threadId !== "string" || threadId.length === 0 || threadId === parentThreadId) {
        throw invalidCommand("threadId is required and must name a new thread.");
      }
      // Host updates (P2.3 R18): a fork creates a thread, which a retiring host does not; the child
      // counts in flight for the whole fork (its runtime is headless while the provider forks).
      if (ownership.retiring && ownership.isForeign(threadId)) throw hostRetiring();
      return ownership.track(threadId, forkThreadCounted(parentThreadId, request, threadId));
    });

  const forkThreadCounted = async (
    parentThreadId: string,
    request: ForkHostThreadRequest,
    threadId: string
  ): Promise<ForkHostThreadResponse> => {
    // One fork per child at a time: a repeat (the daemon's retry of an answer it lost, or its
    // reconcile) that arrives while the first is still cutting waits for it and gets its
    // answer, never a second `thread.created` racing the first.
    for (let running = forksInFlight.get(threadId); running; running = forksInFlight.get(threadId)) {
      await running.catch(() => undefined);
    }
    if (request.confirmOnly === true) {
      const runtime = await loadRuntime(threadId);
      const existing = headOf(runtime);
      if (
        existing &&
        !runtime.deleted &&
        !runtime.state.deleted &&
        existing.lineage?.relation === "fork" &&
        existing.lineage.parentThreadId === parentThreadId
      ) {
        return { head: existing, lineage: existing.lineage, strategy: recordedForkStrategy(runtime) };
      }
      throw threadNotFound(threadId);
    }
    const run = forkThreadNow(parentThreadId, request, threadId);
    forksInFlight.set(threadId, run);
    try {
      return await run;
    } finally {
      if (forksInFlight.get(threadId) === run) forksInFlight.delete(threadId);
    }
  };

  /** The forks being cut, by child id ({@link forkThread}). */
  const forksInFlight = new Map<string, Promise<ForkHostThreadResponse>>();

  const forkThreadNow = async (
    parentThreadId: string,
    request: ForkHostThreadRequest,
    threadId: string
  ): Promise<ForkHostThreadResponse> => {
    const adapterId = options.adapterForRefId(request.refId);
    if (!adapterId) {
      throw invalidCommand(`Registry entry '${request.refId}' has no chat adapter.`);
    }
    // Host updates (P2.3 R16): a parent a retiring host still serves is read in place — never
    // folded into this host, never written — and the child is this host's own thread.
    const parent = ownership.isForeign(parentThreadId)
      ? await buildRuntime(parentThreadId, true)
      : await loadRuntime(parentThreadId);
    const parentHead = headOf(parent);
    if (parentHead === null || parent.deleted) {
      throw threadNotFound(parentThreadId);
    }
    if (!ownership.isForeign(parentThreadId)) {
      return forkFromParent(parent, parentHead, adapterId, request, threadId);
    }
    foreignParents.set(parentThreadId, parent);
    try {
      return await forkFromParent(parent, parentHead, adapterId, request, threadId);
    } finally {
      if (foreignParents.get(parentThreadId) === parent) foreignParents.delete(parentThreadId);
    }
  };

  /**
   * Host updates (P2.3 R16): the foreign parents a fork is reading right now, so the parent's
   * launch config (its account home, its box) answers {@link launchConfig} as a loaded one does.
   */
  const foreignParents = new Map<string, ThreadRuntime>();

  const forkFromParent = async (
    parent: ThreadRuntime,
    parentHead: ThreadHead,
    adapterId: AgentAdapterId,
    request: ForkHostThreadRequest,
    threadId: string
  ): Promise<ForkHostThreadResponse> => {
    const parentThreadId = parent.id;
    // "Continue in another agent" (`continuation`): another adapter, or another account of this
    // one. Without it a fork runs on its parent's agent, exactly as before.
    const continuation = parseForkContinuation(request.continuation);
    if (parentHead.adapter !== adapterId && continuation === undefined) {
      throw invalidCommand("A fork runs on its parent's agent.");
    }
    const runtime = await loadRuntime(threadId);
    // A child being deleted (or deleted, its log's last word `thread.deleted`) is never handed
    // back for a repeated fork: refused while it goes. Once it is gone its id is free — the
    // daemon, which knows the tab was closed, refuses such a repeat before it gets here.
    if (runtime.deleted || runtime.state.deleted) {
      throw invalidCommand(`Thread '${threadId}' was deleted.`);
    }
    const existing = headOf(runtime);
    if (existing) {
      // The daemon's repeat of a fork it already asked for (its `commandId` names
      // the child): the same answer, never a second fork. Anything else is refused.
      if (existing.lineage?.relation === "fork" && existing.lineage.parentThreadId === parentThreadId) {
        return { head: existing, lineage: existing.lineage, strategy: recordedForkStrategy(runtime) };
      }
      throw invalidCommand(`Thread '${threadId}' already exists.`);
    }
    let cut: ResolvedForkCut;
    try {
      cut = resolveForkCut(parent.state, request.fork ?? {});
    } catch (error) {
      if (error instanceof ForkRefusal) throw commandRejected(error.message);
      throw error;
    }
    const crossAgent = parentHead.adapter !== adapterId;
    if (crossAgent && request.modelSelection === undefined) {
      throw invalidCommand("modelSelection is required to continue in another agent.");
    }
    const modelSelection =
      request.modelSelection === undefined
        ? parentHead.modelSelection
        : parseModelSelection(request.modelSelection);
    const inheritedMode = crossAgent && adapterId === "antigravity"
      ? defaultRuntimeModeFor(request.refId)
      : parentHead.runtimeMode;
    const runtimeMode = request.runtimeMode === undefined ? inheritedMode : parseRuntimeMode(request.runtimeMode);
    // A continuation's home is its own (another agent's, or another account's), never the parent's.
    const childHome = continuation !== undefined ? request.home : parentHead.home;
    if (childHome !== "system" && childHome !== "account") {
      throw invalidCommand("home must be system or account.");
    }
    // The child's Agent Profile: the parent's own (`launch.json`) unless the
    // request names one — `null` for Global. The account is the parent's too,
    // so the parent's prepared directory is the child's. A continuation's
    // agent or account is another, so the parent's prepared directory is not
    // its own: only a profile the request names applies, else Global.
    const requested = requestedProfile(request, { allowGlobal: true });
    const childProfile =
      requested === undefined
        ? continuation !== undefined
          ? undefined
          : parent.launch?.profile
        : (requested ?? undefined);
    if (
      continuation === undefined &&
      requested === undefined &&
      childProfile === undefined &&
      parentHead.profileId !== undefined
    ) {
      // The parent names a profile its launch config lost: never fork it as Global.
      throw commandRejected(
        "The parent chat's Agent Profile is not known to the agent host; choose a profile for the fork."
      );
    }
    // The daemon made the child Global because the parent's profile was deleted: its notice.
    const fallback = requested === null ? parseProfileFallback(request.profileFallback) : undefined;
    const sourceModel = parentHead.modelSelection.model.trim();
    const lineage: ThreadLineage = {
      parentThreadId,
      relation: "fork",
      ...(cut.forkedFrom !== undefined ? { forkedFrom: cut.forkedFrom } : {}),
      createdAt: clock.nowIso(),
      // A continuation says where it came from: the lineage bar and the timeline name the agent.
      ...(continuation !== undefined
        ? {
            sourceAgent: parentHead.adapter,
            ...(sourceModel.length > 0 && sourceModel.length <= 200 ? { sourceModel } : {})
          }
        : {})
    };

    let strategy: ThreadForkStrategy = "empty";
    let resumeCursor: unknown;
    let nativeFailure: string | null = null;
    // A continuation is never native: another agent cannot read this one's conversation, and
    // another account's home does not hold it (a resume identity stays where it was made).
    if (cut.retained.length > 0 && continuation === undefined) {
      const adapter = options.adapters.get(adapterId);
      const sourceCursor = persistedResumeCursor(parent, parentHead);
      if (adapter?.forkConversation !== undefined && sourceCursor !== undefined) {
        try {
          const home = await options.resolveHome({
            threadId: parentThreadId,
            adapter: parentHead.adapter,
            refId: parentHead.refId,
            accountId: parentHead.accountId,
            home: parentHead.home
          });
          const childLaunch = launchConfigFromRequest(request);
          const childServerPool = childLaunch.serverPool;
          // boxes: a box parent's conversation lives in its box; the fork is made there.
          const childBox = childLaunch.box ?? parent.launch?.box;
          const forked = await adapter.forkConversation({
            sourceThreadId: parentThreadId,
            sourceResumeCursor: sourceCursor,
            threadId,
            projectPath: request.projectPath,
            cwd: request.cwd,
            home,
            ...(childServerPool !== undefined ? { serverPool: childServerPool } : {}),
            ...(childProfile !== undefined ? { profile: childProfile } : {}),
            ...(childBox !== undefined ? { box: childBox } : {}),
            cut: {
              retainedTurnIds: cut.retained.map((turn) => turn.turnId),
              firstRemovedTurnId: cut.firstRemovedTurnId
            }
          });
          resumeCursor = forked.resumeCursor;
          strategy = "native";
        } catch (error) {
          nativeFailure = describeFailure(error);
          logger.warn("agent-host: native fork failed; handing the conversation over as a transcript", {
            threadId,
            parentThreadId,
            error: nativeFailure
          });
        }
      }
    }
    let transcript: string | null = null;
    let handoff: ForkHandoffSummary | undefined;
    const sourceLabel = agentModelLabel(
      agentAdapterLabel(parentHead.adapter),
      snapshots.get(parentHead.adapter)?.models.find((model) => model.slug === sourceModel)?.name ?? sourceModel
    );
    const targetLabel = agentAdapterLabel(adapterId);
    // The child's model's window sizes its handoff: its catalogue entry's, else the parent's own
    // reading when the child runs the very same model, else the fallback (`handoffContextWindow`).
    const childWindow = handoffContextWindow({
      target: modelSelection,
      catalog: snapshots.get(adapterId)?.models,
      sameAgent: parentHead.adapter === adapterId,
      source: { modelSelection: parentHead.modelSelection, items: parent.state.items }
    });
    if (continuation !== undefined && cut.retained.length > 0) {
      const built = buildContinuationTranscript({
        items: parent.state.items,
        retained: cut.retained,
        parentThreadId,
        parentTitle: parentHead.title,
        sourceLabel,
        targetLabel,
        ...(continuation.gitStatus !== undefined ? { gitStatus: continuation.gitStatus } : {}),
        budgetBytes: continuationBudgetBytes(childWindow)
      });
      transcript = built?.transcript ?? null;
      handoff = built?.summary;
      strategy = built !== null ? "transcript" : "unavailable";
    } else if (strategy !== "native" && cut.retained.length > 0) {
      transcript = buildForkTranscript({
        items: parent.state.items,
        retained: cut.retained,
        parentTitle: parentHead.title,
        budgetBytes: handoffBudgetBytes({
          contextWindow: childWindow,
          reservedBytes: HANDOFF_PREAMBLE_BYTES,
          capBytes: FORK_TRANSCRIPT_MAX_BYTES
        })
      });
      strategy = transcript !== null ? "transcript" : "unavailable";
    }

    // The child's rows — the parent's turns its history replay carries over
    // first — are masked with the parent's secrets, never given them.
    options.secrets?.link(threadId, parentThreadId);
    // On the head from its first save, so a repeated request answers it
    // however long the child's timeline grows (`recordedForkStrategy`).
    runtime.forkStrategy = strategy;
    // boxes: the child runs where its parent's conversation lives — in the parent's box when the
    // request (from a daemon that predates boxes) does not name one.
    const childRequest =
      request.box === undefined && parent.launch?.box !== undefined ? { ...request, box: parent.launch.box } : request;
    const head = await createThreadNow(runtime, childRequest, {
      adapterId,
      modelSelection,
      runtimeMode,
      home: childHome,
      resumeCursor,
      lineage,
      profile: childProfile,
      afterCreate: async () => {
        if (fallback !== undefined) {
          await appendActivity(runtime, {
            kind: "runtime.warning",
            tone: "info",
            turnId: null,
            summary: fallback.notice,
            payload: { profileId: null, previousProfileId: fallback.previousProfileId, reason: "profile-deleted" }
          });
        }
        if (strategy === "native") {
          await copyRetainedPages(parentThreadId, threadId, parent.state.activities, cut.retained);
        }
        if (transcript !== null) {
          await forkHandoffs.save(threadId, {
            version: 1,
            parentThreadId,
            transcript,
            createdAt: lineage.createdAt
          });
        }
        if (strategy === "native") return;
        if (continuation !== undefined) {
          await appendActivity(runtime, {
            kind: "thread.forked",
            tone: "info",
            turnId: null,
            summary: `Continued from "${parentHead.title}" (${sourceLabel})`,
            detail: continuationDetail(strategy, handoff, targetLabel),
            payload: {
              parentThreadId,
              strategy,
              continuation: {
                sourceAgent: parentHead.adapter,
                ...(sourceModel.length > 0 ? { sourceModel } : {}),
                sourceLabel,
                sourceTitle: parentHead.title,
                targetAgent: adapterId,
                ...(handoff !== undefined ? { handoff } : {})
              }
            }
          });
          return;
        }
        await appendActivity(runtime, {
          kind: "thread.forked",
          tone: "info",
          turnId: null,
          summary: `Forked from "${parentHead.title}"`,
          detail:
            strategy === "transcript"
              ? `${nativeFailure !== null ? `The agent could not fork the conversation itself (${nativeFailure}), so the` : "This agent has no fork of its own, so the"} conversation so far is handed to it with your first message.`
              : strategy === "unavailable"
                ? `The conversation before this point could not be carried over${nativeFailure !== null ? ` (${nativeFailure})` : ""}: its messages are no longer held here, so the agent starts fresh.`
                : "Forked before the first message: the agent starts fresh.",
          payload: { parentThreadId, strategy }
        });
      }
    });
    return { head, strategy, lineage, ...(handoff !== undefined ? { handoff } : {}) };
  };

  /**
   * A native fork's child replays the parent's retained turns from the
   * provider, and their rows name the parent's published pages and MCP App
   * snapshots — `-html` attachments in the PARENT's directory, which the
   * store resolves for the parent only. So they are copied into the child
   * under the same ids (`store.copyPages`) before its session starts: the
   * child's own sweep keeps what its rows name, and deleting the parent
   * breaks nothing. Copied: every page a retained turn's row references,
   * and every page no row of the parent's fold references any more — the
   * window drops the OLDEST rows first, and a fork keeps the oldest turns,
   * so such a page belongs to a kept turn (one past the cut is swept from
   * the child once its grace ends). A transcript fork replays no rows, so
   * names no page. A copy that fails costs the child its pages, never the
   * fork.
   */
  const copyRetainedPages = async (
    parentThreadId: string,
    threadId: string,
    activities: readonly ThreadActivityItem[],
    retained: readonly { turnId: string }[]
  ): Promise<void> => {
    if (store.copyPages === undefined) return;
    const retainedTurns = new Set(retained.map((turn) => turn.turnId));
    const named = new Set<string>();
    const kept = new Set<string>();
    for (const activity of activities) {
      for (const reference of [
        htmlRenderReferenceOfActivityPayload(activity.payload),
        mcpAppReferenceOfActivityPayload(activity.payload),
        ...(imageToolReferenceOfActivityPayload(activity.payload)?.images ?? [])
      ]) {
        if (reference === undefined) continue;
        named.add(reference.attachmentId);
        if (activity.turnId !== null && retainedTurns.has(activity.turnId)) kept.add(reference.attachmentId);
      }
    }
    try {
      // An image row's image (design 2026-11-10 §9) when a retained turn's row
      // shows it, or — no fold row naming it — when the parent's log names it
      // as an image reference: a row the window dropped, so one of the oldest,
      // which a fork keeps (as a page no row names). An image the log names
      // only as a message's attachment is a pasted upload, never copied.
      await store.copyPages(
        parentThreadId,
        threadId,
        (id) => kept.has(id) || (!named.has(id) && isHtmlRenderAttachmentId(id)),
        { orLoggedImage: (id) => !named.has(id) }
      );
    } catch (error) {
      logger.warn("agent-host: a fork's pages could not be copied to the child", {
        threadId,
        parentThreadId,
        error: describeFailure(error)
      });
    }
  };

  /**
   * How an existing fork was carried over, for a repeated fork request: the
   * strategy its head recorded; for a head an older build wrote, the one its
   * `thread.forked` row recorded while the fold still holds it, else `native`
   * — the one strategy that writes no row (its history replay says it all).
   */
  const recordedForkStrategy = (runtime: ThreadRuntime): ThreadForkStrategy => {
    if (runtime.forkStrategy !== undefined) return runtime.forkStrategy;
    for (const item of runtime.state.activities) {
      if (item.activityKind !== "thread.forked") continue;
      const strategy = (item.payload as { strategy?: unknown } | null)?.strategy;
      if (strategy === "transcript" || strategy === "empty" || strategy === "unavailable") return strategy;
    }
    return "native";
  };

  const updateThread = async (
    threadId: string,
    input: { title?: string; seed?: boolean }
  ): Promise<{ seq: number }> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      return runtime.commands.run(async () => {
        requireHead(runtime);
        if (typeof input.title !== "string" || input.title.trim().length === 0) {
          throw invalidCommand("title is required.");
        }
        if (input.title.length > 300) {
          throw invalidCommand("title is too long.");
        }
        // A client-minted `rename:` id marks the user's OWN rename, which a
        // provider retitle may never overwrite (§5.1). The client's auto-seed
        // from the first message travels this same route but is not a rename
        // (§7.7): it carries no such id and leaves `titleManual` alone, so the
        // provider's generated name can still land. Without this split every
        // real thread — they all get seeded — froze at the seed forever.
        const seeded = input.seed === true;
        const result = await commit(runtime, [
          buildEvent(
            threadId,
            "thread.meta-updated",
            { title: input.title.trim() },
            seeded ? {} : { commandId: `rename:${ids.uuid()}` }
          )
        ]);
        if (!seeded) {
          runtime.titleManual = true;
        }
        await saveHeadNow(runtime);
        return { seq: result.seq };
      });
    });

  /**
   * §3.4's "account changed", for a thread that already exists.
   *
   * **`launch.json` is rewritten before the head is.** `main.ts`'s `buildEnv`
   * and `resolveHome` both prefer the launch config over the head's account —
   * they have to, it is the daemon's resolved answer — so a head that moved
   * first would name the new account while every relaunch kept the old home's
   * credentials, silently billing the wrong identity. If the append then fails
   * the launch config is rolled back, because the reverse (a launch config
   * ahead of the head) is the same bug mirrored.
   *
   * Nothing is started here: the next `/turn` runs `ensureSession`, which sees
   * the changed `accountKey`, restarts with reason `"account"` and carries the
   * resume cursor. A thread with no live session simply starts under the new
   * identity — the same rule `/mode` follows.
   *
   * The same request switches the Agent Profile (spec 2026-10-18 §5.3):
   * `profile` absent keeps the thread's, `null` is Global, a profile is that
   * one. A profile-only switch is NOT an account switch: the head's account and
   * the binding's `providerInstanceId` stay, so the restart (reason
   * `"profile"`, from the changed `profileKey`) carries the cursor and no goal.
   * OpenCode takes a profile switch — `serverPool` moves it to the new
   * profile's server — but still never an account switch.
   */
  const applyIdentity = async (
    runtime: ThreadRuntime,
    request: SetThreadIdentityRequest,
    commandId: string
  ): Promise<{ seq: number }> => {
    const head = requireHead(runtime);
    const accountId = typeof request.accountId === "string" ? request.accountId : undefined;
    if (accountId === undefined) {
      throw invalidCommand("accountId is required.");
    }
    const home = request.home;
    if (home !== "system" && home !== "account") {
      throw invalidCommand("home must be system or account.");
    }
    if (home === "account" && accountId.length === 0) {
      throw invalidCommand("An account home needs an account id.");
    }
    const requested = requestedProfile(request, { allowGlobal: true });
    const accountChanged = accountId !== head.accountId || home !== head.home;
    // One live session per thread, and OpenCode's is shared by every thread of
    // the project and runs under the server's own identity (§3.2) — there is
    // no per-thread account to move. Its profile can move: that is a server key.
    if (head.adapter === "antigravity" && accountChanged) {
      throw invalidCommand("Antigravity uses the CLI login on this host.");
    }
    if (head.adapter === "opencode" && accountChanged) {
      throw invalidCommand("OpenCode threads always run under the server's own identity.");
    }
    const previousProfile = runtime.launch?.profile;
    const nextProfile = requested === undefined ? previousProfile : (requested ?? undefined);
    // A launch config that lost or garbled the profile the log names is
    // repaired by naming it again, so that counts as a change too.
    const profileChanged =
      requested !== undefined &&
      (profileKeyOf(nextProfile) !== profileKeyOf(previousProfile) ||
        runtime.launch?.profileUnreadable === true ||
        (nextProfile?.profileId ?? null) !== (head.profileId ?? null));
    if (!accountChanged && !profileChanged) {
      // Unchanged: still a receipt and still a `{seq}`, so a retry of the same
      // `commandId` is free — but no event, no activity and no restart.
      const unchanged = await commit(runtime, [], { commandId, status: "accepted" });
      return { seq: unchanged.seq };
    }

    const session = currentSession(runtime);
    const pending = runtime.state.pending ?? { approvals: [], userInputs: [] };
    const adapter = options.adapters.get(head.adapter);
    const refusal = identitySwitchRefusal({
      status: session.status,
      activeTurnId: session.activeTurnId,
      hasUnsettledTurn: turnIsActive(runtime),
      pendingRequestCount: pending.approvals.length + pending.userInputs.length,
      queuedTurnCount: runtime.queuedTurns.length,
      compacting: runtime.compacting,
      backgroundLive: liveness.liveness(runtime.id) !== null,
      // Goals §5.5, in the summary's sense: only a goal continuing NOW blocks
      // the switch. A stopped or errored session may switch — pausing a
      // stopped Codex session would itself resume it and start a goal turn —
      // and `carryGoal` re-creates the goal on the new account; except one
      // whose resume mark is still pending (after a handover it may read
      // `stopped` or `error`), which reads as continuing and is refused.
      goalContinuing: goalContinuingNow(runtime, head, adapter),
      // Goals §5.7: a held goal continues too, but it is paused already —
      // the refusal names the hold, and the user's own `/goal pause` that
      // takes it back. One the host has just set going again
      // ({@link goalJustResumed}) is not held: it gets the pause advice.
      goalHeldForUpdate: goalHeld(runtime, adapter),
      // Spec 2026-11-14 §3–§4: the daemon's busy switch stopped the work (pausing a continuing
      // goal) or found a held goal, whose marks this switch leaves on the head.
      busySwitch: request.busySwitch === true,
      goalRunning: runtime.state.goal?.status === "active" || goalJustResumed(runtime, head, adapter)
    }, accountChanged ? "accounts" : "profiles");
    if (refusal !== null) {
      throw commandRejected(refusal);
    }

    const previousLaunch = runtime.launch;
    // Every launch field the request carries replaces the old one, `serverPool`
    // included; the profile is the one resolved above.
    const launch = launchConfigFromRequest(request, nextProfile);
    try {
      await launchConfigs.save(runtime.id, launch);
    } catch (error) {
      // Refused, not warned: an unwritten launch config means the next child
      // launches under the OLD credentials while the user is told otherwise.
      throw commandRejected(
        `Could not record the new ${accountChanged ? "account" : "profile"} for this thread: ${describeFailure(error)}`
      );
    }
    runtime.launch = launch;

    const occurredAt = clock.nowIso();
    const previousAccountId = head.accountId;
    const events: AppendableDomainEvent[] = [
      buildEvent(
        runtime.id,
        "thread.meta-updated",
        {
          ...(accountChanged ? { accountId, home } : {}),
          ...(profileChanged
            ? {
                // `""` is Global on the log (`ThreadMetaUpdatedPayload`).
                profileId: nextProfile?.profileId ?? "",
                ...(nextProfile !== undefined ? { profileRevision: nextProfile.revision } : {})
              }
            : {})
        },
        { commandId, occurredAt }
      )
    ];
    if (accountChanged) {
      events.push(
        buildEvent(
          runtime.id,
          "thread.activity-appended",
          {
            activity: makeActivity({
              id: ids.eventId(),
              tone: "info",
              activityKind: IDENTITY_CHANGED_ACTIVITY_KIND,
              summary: "Switched account",
              payload: {
                accountId,
                home,
                ...(previousAccountId.length > 0 ? { previousAccountId } : {})
              },
              turnId: null,
              createdAt: occurredAt
            })
          },
          { occurredAt }
        )
      );
    }
    if (profileChanged) {
      events.push(
        buildEvent(
          runtime.id,
          "thread.activity-appended",
          {
            activity: makeActivity({
              id: ids.eventId(),
              tone: "info",
              activityKind: PROFILE_CHANGED_ACTIVITY_KIND,
              summary: nextProfile !== undefined ? "Switched Agent Profile" : "Switched to Global",
              payload: {
                profileId: nextProfile?.profileId ?? null,
                previousProfileId: head.profileId ?? null
              },
              turnId: null,
              createdAt: occurredAt
            })
          },
          { occurredAt }
        )
      );
    }
    try {
      const result = await commit(runtime, events, { commandId, status: "accepted" });
      await saveHeadNow(runtime);
      return { seq: result.seq };
    } catch (error) {
      runtime.launch = previousLaunch;
      if (previousLaunch !== null) {
        await launchConfigs.save(runtime.id, previousLaunch).catch((writeError: unknown) => {
          logger.warn(
            `agent-host: failed to roll the launch config back for ${runtime.id}`,
            writeError
          );
        });
      }
      throw error;
    }
  };

  const setIdentity = async (
    threadId: string,
    request: SetThreadIdentityRequest
  ): Promise<SetThreadIdentityResponse> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      // Every acceptance — a replayed receipt too — names the profile the thread has now.
      const answer = (seq: number): SetThreadIdentityResponse => ({ seq, profileId: headOf(runtime)?.profileId ?? null });
      return runtime.commands.run(async () => {
        const body = requireBody(request);
        const commandId = requireCommandId(body);
        // Receipt first, exactly as `command` does: a receipt only ever proves
        // that one command was handled.
        const receipt = await store.getReceipt(commandId);
        if (receipt) {
          if (receipt.threadId !== threadId) {
            throw new AgentChatCommandError(
              "COMMAND_ID_CONFLICT",
              `commandId '${commandId}' is already recorded against another thread.`,
              { threadId: receipt.threadId }
            );
          }
          if (receipt.status === "accepted") {
            return answer(receipt.seq);
          }
          throw replayRecordedRejection(
            receipt.error ?? { code: "COMMAND_REJECTED", message: "Previously rejected." }
          );
        }
        try {
          return answer((await applyIdentity(runtime, request, commandId)).seq);
        } catch (error) {
          if (isAgentChatCommandError(error) && error.recorded) {
            await store
              .putReceipt({
                commandId,
                threadId,
                seq: runtime.state.seq,
                status: "rejected",
                acceptedAt: clock.nowIso(),
                error: {
                  code: error.code,
                  message: error.message,
                  ...(error.detail !== undefined ? { detail: error.detail } : {})
                }
              })
              .catch((writeError: unknown) => {
                logger.warn("agent-host: failed to record a rejected receipt", writeError);
              });
          }
          throw error;
        }
      });
    });

  const appendNotice = async (
    threadId: string,
    request: AppendThreadNoticeRequest
  ): Promise<{ seq: number }> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      return runtime.commands.run(async () => {
        const body = requireBody(request);
        const commandId = requireCommandId(body);
        const receipt = await store.getReceipt(commandId);
        if (receipt) {
          if (receipt.threadId !== threadId) {
            throw new AgentChatCommandError(
              "COMMAND_ID_CONFLICT",
              `commandId '${commandId}' is already recorded against another thread.`,
              { threadId: receipt.threadId }
            );
          }
          return { seq: receipt.seq };
        }
        requireHead(runtime);
        const summary = typeof request.summary === "string" ? request.summary.trim() : "";
        if (summary.length === 0) throw invalidCommand("summary is required.");
        const detail = typeof request.detail === "string" && request.detail.trim().length > 0 ? request.detail.trim() : undefined;
        const occurredAt = clock.nowIso();
        const activity = makeActivity({
          id: ids.eventId(),
          tone: "info",
          activityKind: "runtime.warning",
          summary: summary.slice(0, 200),
          payload: {
            message: summary.slice(0, 2_000),
            ...(detail !== undefined ? { detail: detail.slice(0, 4_000) } : {})
          },
          turnId: null,
          createdAt: occurredAt
        });
        const result = await commit(
          runtime,
          [buildEvent(runtime.id, "thread.activity-appended", { activity }, { occurredAt })],
          { commandId, status: "accepted" }
        );
        return { seq: result.seq };
      });
    });

  const deleteThread = async (threadId: string): Promise<void> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      const head = headOf(runtime);
      // The host settles pending requests, stops the provider child, prunes
      // every checkpoint ref under the thread's prefix and removes the
      // directory. A closed tab whose record is gone is gone (§6.1).
      await runtime.effects.run(() => stopSessionInternal(runtime));
      if (head) {
        // One last frame for anything still watching this thread, before the
        // log it would replay from stops existing.
        await append(runtime, [
          buildEvent(threadId, "thread.deleted", { deletedAt: clock.nowIso() })
        ]).catch(() => undefined);
      }
      // The store also calls `deleteThreadRefs` through its own hook before it
      // removes the directory (a throw there aborts the delete). Doing it here
      // too keeps the cascade honest for any store that has no hook wired;
      // deleting refs under a prefix is idempotent.
      if (head) {
        await checkpoints
          .deleteThreadRefs({ threadId, cwd: head.cwd })
          .catch((error: unknown) => {
            logger.warn("agent-host: failed to prune checkpoint refs", error);
          });
      }
      await store.deleteThread(threadId);
      runtime.deleted = true;
      // The index's rows are a cache of a log that no longer exists (C). The
      // `thread.deleted` above already reached it through `commit`; this is
      // the idempotent backstop for a thread whose head could not be read.
      try {
        options.index?.deleteThread(threadId);
      } catch (error) {
        logger.warn(`agent-host: the thread index could not drop ${threadId}`, error);
      }
      // The `thread.deleted` event above is the last frame every open stream
      // gets; detach them so a stream that outlives this call cannot be
      // published into, and free the per-thread ingestion state — nothing else
      // ever tells ingestion a thread is gone.
      runtime.subscribers.clear();
      runtime.watchdog?.stop();
      await ingestion.forget(threadId);
      releaseProviderThreads(threadId);
      liveUsageLimits.delete(threadId);
      runtimes.delete(threadId);
      loadingRuntimes.delete(threadId);
      try {
        options.onThreadDeleted?.(threadId);
      } catch (error) {
        logger.warn("agent-host: a thread-deleted listener failed", error);
      }
    });

  // -------------------------------------------------------------------------
  // Reads (§6.3)
  // -------------------------------------------------------------------------

  /**
   * On-demand agent rows: the projection's last step, after slimming and after the turn trim
   * (which keeps every agent's rows: the drill-in reads the window alone) — the read that did
   * not opt in gets its snapshot byte for byte.
   */
  const withOnDemandAgentRows = (read: ThreadReadOptions, snapshot: ThreadSnapshotPayload): ThreadSnapshotPayload =>
    read.agentRows === AGENT_ROWS_ON_DEMAND ? omitOnDemandAgentRows(snapshot) : snapshot;

  const snapshotOf = (runtime: ThreadRuntime): ThreadSnapshotPayload => {
    const payload = toThreadSnapshot(runtime.state);
    // §5.6's two snapshot-time drops are not applied on the write path, so the
    // read applies them: a superseded `tool.updated` and a stale
    // `context-window.updated` never reach a client that loads the thread cold.
    // §5.6: the full payload is persisted and slimmed on the way to the wire.
    // This is the snapshot half of the choke point (`stream.ts` is the live
    // half); `GET …/items/:itemId` stays unslimmed and is what "load full
    // output" reads.
    const items = slimItemsForRead(payload.items);
    const head = withHeadOnlyState(runtime, payload.head);
    return { ...payload, head, items, history: historyBoundsOf(runtime) };
  };

  /**
   * C: where the retained window ends and the indexed history begins, stamped
   * on every snapshot — the activity the window begins at (`windowBoundary`),
   * and whether the index holds any activity older than it.
   */
  const historyBoundsOf = (runtime: ThreadRuntime): ThreadHistoryBounds => {
    const index = options.index;
    if (index === undefined || !index.available) {
      return {
        indexed: false,
        hasOlder: false,
        beforeCursor: null,
        oldestRetainedOrdinal: null,
        totalTurns: 0
      };
    }
    try {
      const totalTurns = index.totalTurns(runtime.id);
      const boundary = windowBoundary(runtime.state, index, runtime.id);
      const anchor = boundary === null ? null : anchorTurnOf(index, runtime.id, boundary.seq);
      if (boundary === null || anchor === null) {
        return {
          indexed: true,
          hasOlder: false,
          beforeCursor: null,
          oldestRetainedOrdinal: anchor?.ordinal ?? null,
          totalTurns
        };
      }
      const hasOlder = index.hasItemsBefore(runtime.id, boundary.seq);
      return {
        indexed: true,
        hasOlder,
        // A boundary no cursor can name: the client asks without one.
        beforeCursor:
          hasOlder && boundary.named
            ? encodeHistoryCursor(blockCursor(runtime.id, anchor, boundary.seq))
            : null,
        oldestRetainedOrdinal: anchor.ordinal,
        totalTurns
      };
    } catch (error) {
      logger.warn(`agent-host: the thread index could not bound ${runtime.id}'s history`, error);
      return {
        indexed: false,
        hasOlder: false,
        beforeCursor: null,
        oldestRetainedOrdinal: null,
        totalTurns: 0
      };
    }
  };

  /**
   * The snapshot with only its latest turns whole (`wire-window.ts`): the rows of the settled
   * turns before them that a history page serves are left to "load older", and the bounds name
   * the page that serves them. `snapshotOf`'s own answer whenever any of that cannot be made
   * exact: no usable index, an index that does not hold every line of the thread yet, a cut no
   * cursor can name, or nothing to trim.
   *
   * Only rows whose every line lies below the cut go — the kept turn's first line, moved back
   * past a message it would split (`outsideMessages`, as `historyBlockEnd` moves a cursor's end),
   * so the pages below it fold each of them whole. A row the index cannot place stays. The
   * cursor is the window's own when that already ends at or above the cut (the pages below it
   * hold those rows already), else a `blockCursor` at the cut — the cursor a page hands the next
   * older page, so every client pages it the way it pages any other. The cut lies past the
   * thread's latest revert, so the cursor names a line no revert removed.
   */
  const recentSnapshotOf = async (runtime: ThreadRuntime): Promise<ThreadSnapshotPayload> => {
    const index = options.index;
    if (index === undefined || !index.available) {
      return snapshotOf(runtime);
    }
    let coverage: Awaited<ReturnType<ThreadIndex["coverage"]>>;
    try {
      coverage = await index.coverage(runtime.id, runtime.state.seq);
    } catch (error) {
      logger.warn(`agent-host: the thread index could not say whether it holds ${runtime.id}`, error);
      coverage = "failed";
    }
    // Read after the wait: the snapshot is never newer than the coverage it is judged by, bar
    // rows landed since, which the index may not place yet and so stay.
    const snapshot = snapshotOf(runtime);
    if (coverage !== "complete" || snapshot.history?.indexed !== true) {
      return snapshot;
    }
    try {
      return boundedSnapshot(runtime, index, snapshot) ?? snapshot;
    } catch (error) {
      logger.warn(`agent-host: the thread index could not bound ${runtime.id}'s snapshot`, error);
      return snapshot;
    }
  };

  const boundedSnapshot = (
    runtime: ThreadRuntime,
    index: ThreadIndex,
    snapshot: ThreadSnapshotPayload
  ): ThreadSnapshotPayload | null => {
    const history = snapshot.history;
    const cut = wireWindowCut(snapshot.turns, snapshot.items);
    if (history === undefined || cut === null) {
      return null;
    }
    const threadId = runtime.id;
    const end = turnCutOf(index, threadId, cut.oldestKept.turnId);
    if (
      end === null ||
      end.seq <= index.latestRevertSeq(threadId) ||
      // A page holds at least one activity: below a cut with none there is no page at all.
      !index.hasItemsBefore(threadId, end.seq)
    ) {
      return null;
    }
    const endSeq = end.seq;
    const items = trimToWireWindow(snapshot.items, cut, (candidates) => {
      // One read per table for every candidate: the latest line of each.
      const latest = index.latestSeqs(threadId, {
        activities: candidates.flatMap((item) => (item.kind === "activity" ? [item.id] : [])),
        messages: candidates.flatMap((item) => (item.kind === "message" ? [item.id] : []))
      });
      return new Set(
        candidates.filter((item) => {
          const seq = (item.kind === "activity" ? latest.activities : latest.messages).get(item.id);
          return seq !== undefined && seq < endSeq;
        })
      );
    });
    if (items === null) {
      return null;
    }
    const boundary = windowBoundary(runtime.state, index, threadId);
    if (boundary !== null && boundary.seq >= endSeq && history.hasOlder) {
      return { ...snapshot, items };
    }
    const anchor = anchorTurnOf(index, threadId, endSeq);
    if (anchor === null) {
      return null;
    }
    const cursor = encodeHistoryCursor(blockCursor(threadId, anchor, endSeq));
    return {
      ...snapshot,
      items,
      history: {
        indexed: true,
        hasOlder: true,
        beforeCursor: cursor,
        oldestRetainedOrdinal: anchor.ordinal,
        totalTurns: history.totalTurns,
        // A client whose window evicts since asks without the cursor: with this, never below it.
        windowCut: cursor
      }
    };
  };

  const indexUnavailable = (): AgentChatCommandError =>
    new AgentChatCommandError(
      "INDEX_UNAVAILABLE",
      "Older history is not available on this host right now."
    );

  /**
   * One block of history (design 2026-09-23, C, "History page"): the
   * `HISTORY_PAGE_ACTIVITIES` activities below the cursor — or below the
   * retained window, for a request without a usable one — with everything the
   * log holds between them, folded. Pages are blocks of the LOG, not of turns:
   * a subagent fleet's single turn runs to thousands of events, and is walked
   * in blocks like any other stretch. `turns` in the answer is information
   * about the block; a turn can span two blocks.
   *
   * A block that holds a revert's gap folds out of it exactly the rows the
   * fold keeps (`historyBlockEvents`) — a kept turn's late rows, turnless
   * rows, rows written after the latest revert — and lists the newest kept
   * turn they belong to when it lists no later one (`withGapTurns`). The
   * index counts none of the rows of a cut — the revert dropped their
   * positions — so they are counted here, against the same
   * `HISTORY_PAGE_ACTIVITIES`: the block is planned again from the same end
   * with that many fewer of the index's activities (`indexedActivityBudget`),
   * and a page never folds more rows than a lossless one. A cut holding more
   * of them than a page can fold beside a single activity is served without
   * them, as before, whenever folding them would evict a row.
   */
  const readHistory = async (
    threadId: string,
    query: { before?: string; turns?: number; windowCut?: string }
  ): Promise<ThreadHistoryPage> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      requireHead(runtime);
      const index = options.index;
      if (index === undefined || !index.available) {
        throw indexUnavailable();
      }
      const seq = runtime.state.seq;
      const empty: ThreadHistoryPage = {
        threadId,
        turns: [],
        items: [],
        checkpoints: [],
        page: { beforeCursor: null },
        seq
      };
      let end: BlockEnd | null;
      let plan: HistoryBlock | null;
      try {
        end = historyBlockEnd(runtime, index, query);
        plan =
          end === null
            ? null
            : planHistoryBlock(index, threadId, end, query, HISTORY_PAGE_ACTIVITIES);
      } catch (error) {
        logger.warn(`agent-host: the thread index could not page ${threadId}`, error);
        throw indexUnavailable();
      }
      if (end === null || plan === null) {
        return empty;
      }
      const range = await store.readEventRange(threadId, {
        fromByte: plan.fromByte,
        toByte: plan.toByte
      });
      if (range.truncated) {
        // Positions the log no longer honours: an index behind a rewritten
        // log, or a line that does not decode. Nothing is served rather than
        // a block with a hole in it; the catch-up re-derives the positions.
        logger.warn("agent-host: a history block does not read back whole; serving none", {
          threadId,
          fromByte: plan.fromByte,
          toByte: plan.toByte
        });
        return empty;
      }
      const rules: GapRules = {
        latestRevertSeq: index.latestRevertSeq(threadId),
        turnOf: askedOnce((turnId) => index.turnById(threadId, turnId)),
        turnOfPrompt: askedOnce((messageId) => index.turnByPrompt(threadId, messageId)),
        keepsUserMessage: askedOnce((messageId) => index.keepsUserMessage(threadId, messageId))
      };
      const whole = historyBlockEvents(range.events, plan.turns, plan.firstTurnSeq, rules);
      let served = plan;
      let block = whole;
      if (whole.gapActivities.size > 0) {
        let narrower: HistoryBlock | null;
        try {
          const count = indexedActivityBudget(index, threadId, end, whole.gapActivities);
          narrower =
            count < HISTORY_PAGE_ACTIVITIES
              ? planHistoryBlock(index, threadId, end, query, count)
              : null;
        } catch (error) {
          logger.warn(`agent-host: the thread index could not page ${threadId}`, error);
          throw indexUnavailable();
        }
        // The same end, fewer activities: a tail of the block already read.
        if (narrower !== null && narrower.fromByte > plan.fromByte) {
          const from = narrower.startSeq;
          served = narrower;
          block = historyBlockEvents(
            range.events.filter((event) => event.seq >= from),
            narrower.turns,
            narrower.firstTurnSeq,
            rules
          );
        }
      }
      let state = await applyEventsChunked(createEmptyThreadState(), block.events);
      let gapTurns = block.gapTurns;
      if (
        (block.gapActivities.size > 0 && state.evicted?.activities === true) ||
        (block.gapMessages.size > 0 && state.evicted?.messages === true)
      ) {
        logger.warn("agent-host: a history page cannot fold its gap rows whole; serving it without them", {
          threadId,
          gapRows: block.gapActivities.size + block.gapMessages.size
        });
        served = plan;
        gapTurns = [];
        state = await applyEventsChunked(createEmptyThreadState(), whole.inRange);
      }
      return {
        threadId,
        turns: withGapTurns(served.turns, gapTurns).map((turn) =>
          historyTurnOf(index, threadId, turn)
        ),
        items: slimItemsForRead(state.items ?? []),
        checkpoints: state.checkpoints ?? [],
        page: {
          beforeCursor: served.beforeCursor,
          endItemId: await rowAtSeq(threadId, index, served.endSeq)
        },
        seq
      };
    });

  /**
   * The row whose line sits at `seq` — an activity's line or a message's
   * chunk — read off the log itself, because the index positions lines, not
   * rows. Null for any other line, and for a line the log no longer honours.
   */
  const rowAtSeq = async (
    threadId: string,
    index: ThreadIndex,
    seq: number
  ): Promise<string | null> => {
    const position = index.eventPositionBySeq(threadId, seq);
    if (position === null) return null;
    const line = await store.readEventRange(threadId, {
      fromByte: position.byteOffset,
      toByte: position.byteOffset + position.byteLength
    });
    const event = line.truncated ? undefined : line.events[0];
    if (event === undefined || event.seq !== seq) return null;
    if (event.type === "thread.activity-appended") return event.payload.activity.id;
    if (event.type === "thread.message-sent") return event.payload.messageId;
    return null;
  };

  /**
   * Where a block ends, in seqs and in bytes: the request's cursor, else the
   * window's boundary — or the cut of the bounded snapshot the client's window
   * came from (`windowCut`, `boundedSnapshot`) where that lies higher: a client
   * whose window evicted since its snapshot asks without its cursor, and the
   * rows that snapshot left out lie below its cut. A malformed, foreign or
   * no-longer-known cursor is a first-page request. Null when there is
   * nothing to end at.
   */
  const historyBlockEnd = (
    runtime: ThreadRuntime,
    index: ThreadIndex,
    query: { before?: string; windowCut?: string }
  ): BlockEnd | null => {
    const threadId = runtime.id;
    const cursor =
      query.before !== undefined && query.before.length > 0
        ? decodeHistoryCursor(query.before, threadId)
        : null;
    let end = cursor === null ? null : endOfCursor(index, threadId, cursor);
    if (end === null) {
      const boundary = windowBoundary(runtime.state, index, threadId);
      end = boundary === null ? null : { seq: boundary.seq, byteOffset: boundary.byteOffset };
      // Never below the cut the client's window was bounded at: a page ending lower would leave
      // the rows that snapshot left out above it unserved. Only for a client that says so — any
      // other asks for the block just below the window as the host holds it, as always.
      const windowCut =
        query.windowCut !== undefined && query.windowCut.length > 0
          ? decodeHistoryCursor(query.windowCut, threadId)
          : null;
      const cutEnd = windowCut === null ? null : endOfCursor(index, threadId, windowCut);
      if (cutEnd !== null && (end === null || cutEnd.seq > end.seq)) {
        end = cutEnd;
      }
    }
    if (end === null) {
      return null;
    }
    // An end inside a streamed message moves to where the message began: the
    // block above — or the window — holds it whole, so none of its chunks
    // belong here.
    const endSeq = outsideMessages(index, threadId, end.seq);
    if (endSeq !== end.seq) {
      const moved = index.eventPositionBySeq(threadId, endSeq);
      if (moved === null) {
        return null;
      }
      end = { seq: endSeq, byteOffset: moved.byteOffset };
    }
    return end;
  };

  /**
   * Where a block that ends at `end` starts, in seqs and in bytes — `count`
   * of the index's activities back — and the cursor of the block below it.
   * Every boundary is a line start the index recorded — an activity's latest
   * line, a message's first chunk, or the log's first byte — and never falls
   * inside a streamed message, so consecutive blocks meet exactly: nothing is
   * skipped, no message is split across two, and only an activity rewritten
   * under the same id can repeat. Null when there is nothing below.
   */
  const planHistoryBlock = (
    index: ThreadIndex,
    threadId: string,
    end: BlockEnd,
    query: { turns?: number },
    count: number
  ): HistoryBlock | null => {
    // The START — `count` activities back...
    let startSeq = index.activitySeqBefore(threadId, { beforeSeq: end.seq, count });
    if (startSeq === null) {
      return null;
    }
    // ...but, as a soft cap, never before the start of the `turns`-th turn
    // back, and never past the newest activity below the end: every block
    // carries at least one activity, or paging could stall.
    if (query.turns !== undefined) {
      const cap = capTurnOf(index, threadId, end, clampHistoryTurns(query.turns));
      if (cap !== null && cap.firstSeq > startSeq) {
        const newest = index.activitySeqBefore(threadId, { beforeSeq: end.seq, count: 1 });
        startSeq = newest !== null && cap.firstSeq > newest ? newest : cap.firstSeq;
      }
    }
    // ...and never inside a streamed message: the block takes it whole.
    startSeq = outsideMessages(index, threadId, startSeq);

    // Bytes. The oldest block reaches back to the log's first byte, so the
    // first prompt and anything before the first activity are served too.
    const older = index.hasItemsBefore(threadId, startSeq);
    let fromByte = 0;
    if (older) {
      const position = index.eventPositionBySeq(threadId, startSeq);
      if (position === null) {
        return null;
      }
      fromByte = position.byteOffset;
    }
    if (end.byteOffset <= fromByte) {
      return null;
    }

    let beforeCursor: string | null = null;
    if (older) {
      const anchor = anchorTurnOf(index, threadId, startSeq);
      beforeCursor =
        anchor === null ? null : encodeHistoryCursor(blockCursor(threadId, anchor, startSeq));
    }
    return {
      fromByte,
      toByte: end.byteOffset,
      startSeq: older ? startSeq : 0,
      endSeq: end.seq,
      turns: index.turnsInSeqRange(threadId, { fromSeq: older ? startSeq : 0, toSeq: end.seq }),
      firstTurnSeq: index.turnByOrdinal(threadId, 1)?.firstSeq ?? null,
      beforeCursor
    };
  };

  const historyTurnOf = (
    index: ThreadIndex,
    threadId: string,
    turn: IndexedTurn
  ): ThreadHistoryTurn => {
    let rewindable = false;
    try {
      rewindable = index.rewindable(threadId, turn);
    } catch (error) {
      // Withheld, never offered: a rewind across a compaction is one the
      // provider cannot honour (§5.5).
      logger.warn(`agent-host: the thread index could not judge a rewind on ${threadId}`, error);
    }
    return {
      turnId: turn.turnId,
      ordinal: turn.ordinal,
      userMessageId: turn.userMessageId,
      requestedAt: turn.requestedAt,
      startedAt: turn.startedAt,
      completedAt: turn.completedAt,
      rewindable
    };
  };

  const searchThreads = (query: {
    q: string;
    limit: number;
    projectPath?: string;
  }): ThreadSearchResponse => {
    const text = query.q;
    const index = options.index;
    if (index === undefined || !index.available) {
      return { query: text, hits: [], truncated: false, indexed: false };
    }
    if (text.trim().length === 0) {
      return { query: text, hits: [], truncated: false, indexed: true };
    }
    const limit = Math.min(
      THREAD_SEARCH_MAX_RESULTS,
      Math.max(1, Number.isFinite(query.limit) ? Math.floor(query.limit) : THREAD_SEARCH_MAX_RESULTS)
    );
    try {
      const hits = index.search({
        q: text,
        limit,
        ...(query.projectPath !== undefined ? { projectPath: query.projectPath } : {})
      });
      return { query: text, hits, truncated: hits.length >= limit, indexed: true };
    } catch (error) {
      logger.warn("agent-host: a thread search failed", error);
      return { query: text, hits: [], truncated: false, indexed: false };
    }
  };

  /**
   * The thread's own prompts (the right rail's History), a page at a time
   * from the index, which alone holds the whole thread — the fold keeps a
   * window. Served only once the index holds every line of the thread's log
   * (`coverage`): a page of a partly indexed thread reads exactly like the
   * whole list, and the client keeps it as such. Never an empty page for
   * "cannot answer", which the client would take for "this thread has none":
   * - catching up (the file not open yet, the boot catch-up not done with
   *   the thread) — `indexed: false, catchingUp: true`: ask again shortly;
   * - no usable index, or a thread it will not catch up before the host
   *   restarts — `indexed: false`: the client lists what it holds;
   * - a read that failed — 503 `INDEX_UNAVAILABLE`, a retryable refusal.
   */
  const readPrompts = async (
    threadId: string,
    query: { before?: string; limit?: number }
  ): Promise<ThreadPromptsResponse> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      requireHead(runtime);
      const unindexed: ThreadPromptsResponse = { threadId, prompts: [], before: null, indexed: false };
      const index = options.index;
      if (index === undefined) {
        return unindexed;
      }
      switch (await index.coverage(threadId, runtime.state.seq)) {
        case "catching-up":
          return { ...unindexed, catchingUp: true };
        case "unavailable":
        case "behind":
          return unindexed;
        case "failed":
          throw promptsUnreadable();
        case "complete":
          break;
      }
      let page: ReturnType<ThreadIndex["prompts"]>;
      try {
        page = index.prompts(threadId, {
          ...(query.before !== undefined ? { before: query.before } : {}),
          limit: query.limit ?? THREAD_PROMPTS_DEFAULT_LIMIT
        });
      } catch (error) {
        logger.warn(`agent-host: the thread index could not list ${threadId}'s prompts`, error);
        page = null;
      }
      if (page === null) {
        throw promptsUnreadable();
      }
      return { threadId, prompts: page.prompts, before: page.before, indexed: true };
    });

  /** A read the index could not answer just now: retryable, never "none". */
  const promptsUnreadable = (): AgentChatCommandError =>
    new AgentChatCommandError(
      "INDEX_UNAVAILABLE",
      "Prompt history is not available on this host right now."
    );

  /**
   * One prompt's whole normalised text, for a History entry the page cut at
   * `THREAD_PROMPT_TEXT_MAX_CHARS`. Null — a 404 — only when the index holds
   * the whole thread and this is not one of its prompts; an index that cannot
   * say (catching up, behind, a failed read, none at all) is a 503
   * `INDEX_UNAVAILABLE`, never a "no such prompt". The index's copy is whole
   * unless it may be one of `capText`'s heads (`MAX_INDEXED_TEXT_CHARS`); then
   * the prompt's own line is read back from the log, the authority, where
   * nothing is cut. A message written more than once (a history replayed
   * twice) has no single line holding its latest text, so there the index's
   * copy stands and says it is `truncated`.
   */
  const readPromptText = async (
    threadId: string,
    messageId: string
  ): Promise<ThreadPromptTextResponse | null> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      requireHead(runtime);
      const index = options.index;
      if (index === undefined || (await index.coverage(threadId, runtime.state.seq)) !== "complete") {
        throw promptsUnreadable();
      }
      const lookup = index.prompt(threadId, messageId);
      if (lookup.status === "failed") {
        throw promptsUnreadable();
      }
      if (lookup.status === "absent") {
        return null;
      }
      const prompt = lookup.prompt;
      if (!prompt.cut) {
        return { messageId, text: prompt.text, truncated: false };
      }
      const whole =
        prompt.lastSeq === prompt.line.seq
          ? await promptLineText(threadId, messageId, prompt.line)
          : null;
      return whole === null
        ? { messageId, text: prompt.text, truncated: true }
        : { messageId, text: whole, truncated: false };
    });

  /**
   * The recallable text of a prompt's own line, read off the log (as
   * `rowAtSeq` reads a row) — null when the line there is not that prompt
   * (an index behind a rewritten log, a line that does not decode) or the
   * read fails: the caller then serves the index's copy.
   */
  const promptLineText = async (
    threadId: string,
    messageId: string,
    line: IndexedItemPosition
  ): Promise<string | null> => {
    try {
      const read = await store.readEventRange(threadId, {
        fromByte: line.byteOffset,
        toByte: line.byteOffset + line.byteLength
      });
      const event = read.truncated ? undefined : read.events[0];
      if (
        event === undefined ||
        event.seq !== line.seq ||
        event.type !== "thread.message-sent" ||
        event.payload.messageId !== messageId ||
        event.payload.role !== "user" ||
        typeof event.payload.text !== "string"
      ) {
        return null;
      }
      return recallablePromptText(event.payload.text);
    } catch (error) {
      logger.warn(`agent-host: a prompt of ${threadId} could not be read from its log`, error);
      return null;
    }
  };

  const readCatalog = async (threadId: string): Promise<HostThreadCatalogResponse> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      const head = requireHead(runtime);
      const none: HostThreadCatalogResponse = { live: false, slashCommands: [], skills: [] };
      const adapter = adapterFor(head.adapter);
      if (adapter.sessionCatalog === undefined) return none;
      try {
        const catalog = await withDeadline(() => adapter.sessionCatalog!(runtime.id), {
          timeoutMs: AGENT_HOST_DEADLINES.authProbeMs,
          label: "agent-host/session-catalog"
        });
        return catalog === null ? none : { live: true, slashCommands: catalog.slashCommands, skills: catalog.skills };
      } catch (error) {
        logger.warn(`agent-host: the session catalog of ${threadId} could not be read`, error);
        return none;
      }
    });

  const readThreadHead = async (threadId: string, query: ThreadHeadQuery): Promise<ThreadHeadResponse> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      const head = requireHead(runtime);
      const { state } = runtime;
      // The snapshot's own pieces (`snapshotOf`) with no copy of the window: the head reads only
      // messages of `items`, which the read-time slimming leaves untouched.
      const read = threadHeadOf(
        {
          // `requireHead` answers it with the head-only state applied, as `snapshotOf` does.
          head,
          turns: state.turns,
          items: state.items,
          pending: state.pending,
          seq: state.seq,
          goal: state.goal ?? null
        },
        query
      );
      // The live facts a busy account switch decides by (spec 2026-11-14 §3–§4), which no
      // snapshot holds: a running compaction refuses it up front, and on an adapter that
      // continues goals by itself the Stop pauses an active goal the switch must resume.
      const compacting = runtime.compacting || runtime.queuedTurns.length > 0;
      const goalContinuesAcrossTurns = options.adapters.get(head.adapter)?.capabilities.goals?.continuesAcrossTurns === true;
      return {
        ...read,
        ...(compacting ? { compacting: true as const } : {}),
        ...(goalContinuesAcrossTurns ? { goalContinuesAcrossTurns: true as const } : {})
      };
    });

  const readThread = async (
    threadId: string,
    afterSeq?: number,
    readOptions: ThreadReadOptions = {}
  ): Promise<ThreadReadResponse> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      requireHead(runtime);
      const snapshot = async (): Promise<ThreadReadResponse> => ({
        kind: "snapshot",
        thread: withOnDemandAgentRows(
          readOptions,
          readOptions.window === "recent" ? await recentSnapshotOf(runtime) : snapshotOf(runtime)
        )
      });
      if (afterSeq === undefined) {
        return snapshot();
      }
      const replay = await measureReplay(runtime, afterSeq);
      if (replay) {
        return { kind: "events", seq: runtime.state.seq, events: replay };
      }
      return snapshot();
    });

  const agentRowsFrame = (threadId: string, agentIds: readonly string[]): AgentRowsFrame | null => {
    const runtime = runtimes.get(threadId);
    if (runtime === undefined || runtime.deleted || runtime.state.head === null) return null;
    // The snapshot's own projection of the window (§5.6), so the rows are exactly the ones a
    // full snapshot at this sequence carries.
    return agentRowsFrameOf({
      items: slimItemsForRead(runtime.state.items ?? []),
      roster: runtime.state.roster ?? [],
      seq: runtime.state.seq,
      agentIds,
      // One stream line each, under the cap the stream paces frames by (`stream.ts`).
      maxBytes: AGENT_ROWS_FRAME_MAX_BYTES
    });
  };

  /**
   * Snapshot-or-replay is the SERVER's decision (§6.3). Events after `after`
   * are replayed only when the range — measured over this thread's rows alone —
   * is within BOTH budgets; past either, a snapshot. A range containing the
   * thread's own creation, a revert truncation below `after`, or an `after`
   * above the current head all force a snapshot.
   */
  const measureReplay = async (
    runtime: ThreadRuntime,
    afterSeq: number
  ): Promise<DomainEvent[] | null> => {
    if (afterSeq < 0 || afterSeq > runtime.state.seq) {
      return null;
    }
    // Up to date (a reconnect after a blip with nothing new): nothing to read. Not for a thread
    // whose log did not fold cleanly — its replay answers a snapshot, as the read below would.
    if (afterSeq === runtime.state.seq && runtime.parseError === null) {
      return [];
    }
    // `seq` is per thread and increments by one per event, so the head minus
    // the cursor IS the row count. Checking it before the read keeps an
    // oversized range from being loaded just to be discarded.
    if (runtime.state.seq - afterSeq > AGENT_CHAT_REPLAY_MAX_EVENTS) {
      return null;
    }
    const tail = await store.readTail(runtime.id, afterSeq);
    if (tail === null || tail.truncated) {
      // An oversized scan or a malformed line makes replay unavailable.
      return null;
    }
    if (tail.events.length > AGENT_CHAT_REPLAY_MAX_EVENTS) {
      return null;
    }
    let bytes = 0;
    const replay: DomainEvent[] = [];
    for (const event of tail.events) {
      if (event.type === "thread.created" || event.type === "thread.reverted") {
        // A recreated thread, or a revert truncation below `after`.
        return null;
      }
      // R5-1: a replay is a READ, so §5.6 slimming applies to it exactly as it
      // does to the snapshot and the live stream — this is the third arm of
      // the same choke point. Without it a reconnect ships the full persisted
      // payload (a 32 KiB `tool.completed` went out at ~33 KB) and, worse,
      // arrives with `truncated` unset, so the client can never offer "load
      // full output" for a row it received on this path.
      const slimmed = slimActivityEvent(event);
      // Row count alone is not a bound: a handful of events with large tool
      // payloads decode to far more than their number suggests, which is why
      // the byte budget is measured before the replay is used. Measured on the
      // SLIMMED row, because the budget bounds what goes on the wire — sizing
      // the persisted payload would force a snapshot for a range that fits.
      bytes += Buffer.byteLength(JSON.stringify(slimmed));
      if (bytes > AGENT_CHAT_REPLAY_PAYLOAD_BUDGET_BYTES) {
        return null;
      }
      replay.push(slimmed);
    }
    return replay;
  };

  const mcpAppRequest = (threadId: string, operation: McpAppOperation, body: unknown): Promise<unknown> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      const head = requireHead(runtime);
      const answer = await runMcpAppRequest(
        {
          threadId: runtime.id,
          adapter: options.adapters.get(head.adapter),
          readItem: (itemId) => readItem(threadId, itemId)
        },
        operation,
        body
      );
      // A remembered secret never reaches an app through its own server's answer.
      return options.secrets ? options.secrets.maskValue(runtime.id, answer) : answer;
    });

  const readItem = async (threadId: string, itemId: string): Promise<ThreadItem | null> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      requireHead(runtime);
      const inFold = (runtime.state.items ?? []).find((item) => item.id === itemId);
      // A message the resident fold still holds is answered from it: the fold
      // merges a message's deltas exactly as the store's whole-log fold does
      // (the snapshot's own invariant: snapshot + tail folds to the whole log),
      // and it slims nothing — only a read's activities are slimmed (§5.6).
      // The store would scan the log to learn the id is a message, then read
      // and fold the whole log for its body.
      if (inFold?.kind === "message") {
        return inFold;
      }
      // Retention drops the oldest 500 activities from the fold, and a
      // `tool.updated` row is persisted already slimmed while its
      // `tool.completed` carries the full payload — so the LOG, read
      // backwards, is the authoritative answer, not the projection (§5.6).
      // So is it for a message retention dropped from the fold.
      if (store.readItem) {
        return store.readItem(threadId, itemId);
      }
      if (inFold) {
        return inFold;
      }
      const tail = await store.readAll(threadId);
      for (let index = tail.events.length - 1; index >= 0; index -= 1) {
        const event = tail.events[index]!;
        if (event.type === "thread.activity-appended" && event.payload.activity.id === itemId) {
          return event.payload.activity;
        }
      }
      return null;
    });

  const readToolOutput = async (
    threadId: string,
    itemId: string
  ): Promise<ThreadItemOutputResponse | null> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      requireHead(runtime);
      // The LOG, as for `readItem`: a call's streamed chunks are the rows the
      // per-agent windows evict first, and the wire caps each one (§5.6).
      if (store.readToolOutput) {
        return store.readToolOutput(threadId, itemId);
      }
      return joinToolOutput((await store.readAll(threadId)).events, itemId);
    });

  const readToolOutputWindow = async (
    threadId: string,
    itemId: string,
    window: ThreadItemOutputWindowQuery
  ): Promise<ThreadItemOutputWindowResponse | null> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      requireHead(runtime);
      // The store's cache extends the join by the log's tail alone; a store
      // without one windows the whole join — the same bytes either way.
      if (store.readToolOutputWindow) {
        return store.readToolOutputWindow(threadId, itemId, window);
      }
      const joined = joinToolOutput((await store.readAll(threadId)).events, itemId);
      return joined === null ? null : toolOutputWindow(joined, window);
    });

  const readTurnDiff = async (
    threadId: string,
    turnCount: number,
    diffOptions: { ignoreWhitespace?: boolean } = {}
  ): Promise<{ fromTurnCount: number; toTurnCount: number; diff: string } | null> =>
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      const head = requireHead(runtime);
      const highest = maxCheckpointTurnCount(runtime);
      // A turn above the thread's highest checkpoint is a 404 rather than an
      // empty result (§5.4).
      if (turnCount > highest || turnCount < 0) {
        return null;
      }
      const fromTurnCount = Math.max(0, turnCount - 1);
      try {
        const diff = await checkpoints.readTurnDiff({
          threadId,
          cwd: head.cwd,
          fromTurnCount,
          toTurnCount: turnCount,
          ignoreWhitespace: diffOptions.ignoreWhitespace ?? false
        });
        return { fromTurnCount, toTurnCount: turnCount, diff };
      } catch (error) {
        // A range the checkpoints cannot serve is a 404, not a 500: the ref may
        // have been pruned by a revert between the read and the request (§5.4).
        if (
          error instanceof CheckpointTurnRangeError ||
          error instanceof CheckpointRefUnavailableError
        ) {
          return null;
        }
        throw error;
      }
    });

  const summary = (threadId: string): AgentHostThreadSummary | null => {
    const runtime = runtimes.get(threadId);
    const head = runtime ? headOf(runtime) : null;
    if (!runtime || !head) return null;
    const pending = runtime.state.pending ?? { approvals: [], userInputs: [] };
    const turns = runtime.state.turns ?? [];
    const latest = turns.length > 0 ? turns[turns.length - 1]! : null;
    return {
      hasPendingApprovals: pending.approvals.length > 0,
      hasPendingUserInput: pending.userInputs.length > 0,
      // The ids and labels the daemon's `agentChat.pending` needs (§6.4): the
      // booleans say that something is pending, not which.
      pendingRequests: [
        ...pending.approvals.map((approval) => ({
          requestId: approval.requestId,
          kind: "approval" as const,
          title: approvalTitle(approval)
        })),
        ...pending.userInputs.map((question) => ({
          requestId: question.requestId,
          kind: "question" as const,
          title: questionTitle(question)
        }))
      ],
      hasActionableProposedPlan: hasActionableProposedPlan(runtime),
      backgroundLiveness: liveness.liveness(threadId),
      latestTurn: latest
        ? {
            turnId: latest.turnId,
            state: latest.state,
            startedAt: latest.startedAt,
            completedAt: latest.completedAt,
            // Forwarded so the daemon can carry it on `agentChat.turn` (§6.4)
            // without a second read; absent until the fold stamps it.
            ...(latest.tokenUsage !== undefined ? { tokenUsage: latest.tokenUsage } : {})
          }
        : null,
      chatSessionStatus: head.session.status,
      goal: goalSummaryOf(runtime, head),
      // A delegated child's model and latest word, for its parent's strip: only a delegate's,
      // so an ordinary chat's streaming text never moves its summary.
      ...(head.lineage?.relation === "delegate"
        ? {
            delegateView: {
              model: head.modelSelection?.model ?? null,
              preview: delegatePreviewOf(runtime.state.items ?? [], turns)
            }
          }
        : {}),
      usageLimits: liveUsageLimits.get(threadId) ?? null,
      // Usage-limit recovery (`usage-limit.ts`): the limit the thread stopped on, if it still is.
      usageLimit: usageLimitNoticeOf(runtime.state.items ?? [], turns),
      // Idle compaction (`idle-compaction.ts`): the prompt cache the latest completed turn left.
      idleCompaction: idleCompactionCandidateOf(runtime.state.items ?? [], turns)
    };
  };

  /**
   * goals §4.7, §5.5: the thread's unfinished goal for every ambient surface,
   * or `null`. `continuing` ({@link goalContinuingNow}) says the provider will
   * start the next turn by itself, which is what keeps a settled turn, and the
   * gap across a deploy, from reading as "finished" between two of those
   * turns — for as long as that is still believable.
   */
  const goalSummaryOf = (runtime: ThreadRuntime, head: ThreadHead): AgentChatGoalSummary | null => {
    const goal = runtime.state.goal ?? null;
    if (goal === null || !isUnfinishedGoal(goal)) {
      return null;
    }
    return {
      objective: goal.objective,
      status: goal.status,
      continuing: goalContinuingNow(runtime, head, options.adapters.get(head.adapter))
    };
  };

  const threadContext = (
    threadId: string
  ): { session?: ThreadSessionState; titleManual?: boolean } | null => {
    const runtime = runtimes.get(threadId);
    if (!runtime) return null;
    const head = headOf(runtime);
    return {
      ...(head ? { session: head.session } : {}),
      titleManual: runtime.titleManual
    };
  };

  const placeholderCheckpoint = (input: {
    threadId: string;
    turnId: string;
  }): { turnCount: number } | null => {
    const runtime = runtimes.get(input.threadId);
    if (!runtime || runtime.checkpointsUnavailable) {
      return null;
    }
    // Only the session's running turn may open a placeholder.
    if (currentSession(runtime).activeTurnId !== input.turnId) {
      return null;
    }
    const existing = (runtime.state.checkpoints ?? []).find(
      (checkpoint) => checkpoint.turnId === input.turnId
    );
    if (existing) {
      // A real checkpoint already covers this turn; §5.4 reuses its own count.
      return null;
    }
    // The running turn's own ordinal (§5.5) — the count its completion
    // checkpoint will take. The checkpoint-derived rule survives only for a
    // turn the fold cannot place.
    return {
      turnCount: turnOrdinalOf(runtime, input.turnId) ?? maxCheckpointTurnCount(runtime) + 1
    };
  };

  const launchConfig = (threadId: string): ThreadLaunchConfig | null =>
    runtimes.get(threadId)?.launch ?? foreignParents.get(threadId)?.launch ?? null;

  const launchConfigForCwd = (cwd: string): ThreadLaunchConfig | null => {
    let best: { launch: ThreadLaunchConfig; updatedAt: string } | null = null;
    for (const runtime of runtimes.values()) {
      const head = headOf(runtime);
      if (!head || runtime.deleted || !runtime.launch) continue;
      if (head.cwd !== cwd && head.projectPath !== cwd) continue;
      if (best === null || head.updatedAt > best.updatedAt) {
        best = { launch: runtime.launch, updatedAt: head.updatedAt };
      }
    }
    return best?.launch ?? null;
  };

  const adapterForThread = (threadId: string): AgentAdapterId | null => {
    const runtime = runtimes.get(threadId);
    const head = runtime ? headOf(runtime) : null;
    if (head) return head.adapter;
    for (const [id, adapter] of options.adapters) {
      if (adapter.hasSession(threadId)) return id;
    }
    return null;
  };

  /**
   * Each thread's latest live account usage, for its summary (the daemon's
   * usage service reads it per account). Memory only: a reading is only as
   * good as the process that reported it, and the daemon persists its own.
   */
  const liveUsageLimits = new Map<string, AgentHostThreadUsageLimits>();

  const recordLiveUsageLimits = (event: RuntimeEvent): boolean => {
    if (event.type !== "account.rate-limits.updated") return true;
    const runtime = runtimes.get(event.threadId);
    const head = runtime ? headOf(runtime) : null;
    if (!head) return true;
    const previous = liveUsageLimits.get(event.threadId);
    // A reading under another account replaces the windows rather than merging
    // them: the previous account's numbers are not this one's.
    const sameAccount = previous !== undefined && previous.home === head.home && previous.accountId === head.accountId;
    const byId = new Map((sameAccount ? previous.windows : []).map((window) => [window.id, window]));
    for (const window of event.payload.limits.windows) {
      byId.set(window.id, { ...byId.get(window.id), ...window });
    }
    liveUsageLimits.set(event.threadId, {
      observedAt: clock.nowIso(),
      home: head.home,
      accountId: head.accountId,
      windows: [...byId.values()]
    });
    // The provider snapshot describes the daemon user's own login (its probe
    // runs there), so only a thread on that login may move its windows: a
    // managed account's numbers merged into it read as the system login's.
    return head.home === "system";
  };

  const onAccountEvent = (event: RuntimeEvent): void => {
    const adapterId = adapterForThread(event.threadId);
    if (!adapterId) return;
    const onSystemLogin = recordLiveUsageLimits(event);
    // Two different facts arrive on this hook: a rate-limit window and an auth
    // failure. `applyUsageLimits` ignores everything but the former, so the
    // latter needs its own sink or it is dropped on the floor and §7.7's toast
    // never fires.
    if (onSystemLogin) snapshots.applyUsageLimits(adapterId, event);
    snapshots.applyAuthStatus?.(adapterId, event);
  };

  const subscribe = async (
    threadId: string,
    subscription: ThreadSubscription
  ): Promise<() => void> =>
    // Through the gate like every other entry point: a stream that loaded a
    // runtime before the gate opened would race the §3.3 reconcile for it.
    whenReady(async () => {
      const runtime = await loadRuntime(threadId);
      runtime.subscribers.add(subscription);
      if (runtime.historyImport !== null) {
        subscription.onHistoryImport?.(runtime.historyImport);
      }
      return () => {
        runtime.subscribers.delete(subscription);
      };
    });

  // -------------------------------------------------------------------------
  // Checkpoints (§5.4) — driven off the runtime turn boundary
  // -------------------------------------------------------------------------

  /**
   * One activity per capture: `checkpoint.captured` when the ref landed clean,
   * `checkpoint.capture.failed` when the capture failed **or** only the diff
   * summary was unavailable. Never fails the turn (§5.4).
   */
  const appendCaptureOutcome = async (
    runtime: ThreadRuntime,
    result: CaptureResult,
    turnId: string | null
  ): Promise<void> => {
    const failed = result.status === "error" || result.detail !== undefined;
    await appendActivity(runtime, {
      kind: failed ? "checkpoint.capture.failed" : "checkpoint.captured",
      summary: failed ? "Checkpoint capture failed" : "Checkpoint captured",
      tone: failed ? "error" : "info",
      ...(result.detail !== undefined ? { detail: result.detail } : {}),
      turnId,
      payload: { turnCount: result.turnCount, ref: result.ref, status: result.status }
    });
  };

  /** A turn's 1-based position among the thread's started turns (§5.5), or null. */
  const turnOrdinalOf = (runtime: ThreadRuntime, turnId: string | null): number | null =>
    turnId === null ? null : turnOrdinal(runtime.state.turns ?? [], turnId);

  /**
   * The dispatch-time baseline's count (§5.4, §5.5): the ordinal of the turn
   * about to start, minus one — i.e. how many turns have started so far.
   *
   * A steer is the exception. It joins the RUNNING turn rather than starting
   * one, so its baseline is that turn's own, already captured; counting the
   * running turn in would name its COMPLETION ref and capture it mid-turn.
   */
  const dispatchBaselineTurnCount = (runtime: ThreadRuntime): number => {
    const running = turnOrdinalOf(runtime, currentSession(runtime).activeTurnId);
    return running !== null ? running - 1 : startedTurns(runtime.state.turns ?? []).length;
  };

  /**
   * Awaitable on purpose (§5.4, R5 #6): the baseline must be "the tree as it
   * was before the turn", so the `/turn` dispatch path waits for it. The
   * `turn.started` call site stays fire-and-forget — by then it is only the
   * idempotent backstop, and `checkpoints.captureBaseline` answers `ready`
   * without touching the tree once the ref exists.
   *
   * `turnCount` is the baseline's own count — the ordinal of the turn it
   * precedes, minus one (§5.5); omitted, the service derives it from the
   * checkpoints as it always did.
   */
  const captureBaseline = (
    runtime: ThreadRuntime,
    input: { turnId?: string | null; turnCount?: number | null } = {}
  ): Promise<void> => {
    const head = headOf(runtime);
    if (!head) return Promise.resolve();
    const { turnId, turnCount } = input;
    return runtime.captures
      .run(async () => {
        const result = await checkpoints.captureBaseline({
          threadId: runtime.id,
          cwd: head.cwd,
          checkpoints: runtime.state.checkpoints ?? [],
          ...(turnId === undefined ? {} : { turnId }),
          ...(typeof turnCount === "number" ? { turnCount } : {})
        });
        // A non-git project skips silently — and stops the ingestion
        // placeholder of §5.4 being written for it at all.
        if (!result) {
          runtime.checkpointsUnavailable = true;
          return;
        }
        runtime.checkpointsUnavailable = false;
        if (result.status === "error" || result.detail !== undefined) {
          await appendCaptureOutcome(runtime, result, currentSession(runtime).activeTurnId);
        }
      })
      .catch((error: unknown) => {
        logger.warn(`agent-host: baseline capture failed for ${runtime.id}`, error);
      });
  };

  /**
   * `turnCount` is the completing turn's ordinal (§5.5), read when the turn
   * ended — not when the capture queue gets to it, by which time a revert may
   * have truncated the row. Omitted, the service falls back to a placeholder's
   * count and then to its own derivation.
   */
  const captureTurnEnd = (
    runtime: ThreadRuntime,
    turnId: string | null,
    turnCount: number | null
  ): void => {
    const head = headOf(runtime);
    if (!head) return;
    void runtime.captures
      .run(async () => {
        const turn = (runtime.state.turns ?? []).find((entry) => entry.turnId === turnId);
        const summary = await checkpoints.captureTurnEnd({
          threadId: runtime.id,
          cwd: head.cwd,
          turnId,
          assistantMessageId: turn?.assistantMessageId ?? null,
          checkpoints: runtime.state.checkpoints ?? [],
          activeTurnId: currentSession(runtime).activeTurnId,
          ...(turnCount !== null ? { turnCount } : {})
        });
        if (!summary) return;
        // A capture that lands after a revert belongs to a turn the revert
        // truncated; appending it raises `head.turnCount` past the target and
        // visibly undoes the rewind (the checkpoint list keeps a row with no
        // matching turn). The guard is lifted by the next `turn.started`, so a
        // genuinely new turn — numbered `target + 1` — is never mistaken for
        // one of these.
        const revertedTo = runtime.revertedTo;
        if (revertedTo !== null && summary.turnCount > revertedTo) {
          logger.info("agent-host: dropping a checkpoint for a reverted turn", {
            threadId: runtime.id,
            turnCount: summary.turnCount,
            revertedTo
          });
          return;
        }
        await append(runtime, [
          buildEvent(runtime.id, "thread.turn-diff-completed", {
            turnCount: summary.turnCount,
            turnId: summary.turnId,
            ref: summary.ref,
            status: summary.status,
            files: summary.files,
            assistantMessageId: summary.assistantMessageId,
            completedAt: summary.completedAt
          })
        ]);
        await appendCaptureOutcome(runtime, summary, turnId);
      })
      .catch((error: unknown) => {
        logger.warn(`agent-host: turn-end capture failed for ${runtime.id}`, error);
      });
  };

  // -------------------------------------------------------------------------
  // Runtime event consumption
  // -------------------------------------------------------------------------

  const consume = async (adapter: AgentAdapter): Promise<void> => {
    try {
      for await (const event of adapter.events) {
        if (stopped) break;
        try {
          const runtime = runtimes.get(event.threadId);
          liveness.observe(event);
          // In the same synchronous step as the liveness drop, so no `/health`
          // read can fall between a task's end and its pending wake.
          const wakeWrite = runtime ? notePendingWake(runtime, adapter, event) : null;
          if (wakeWrite !== null) await wakeWrite;
          if (runtime && LIVENESS_EVENT_TYPES.has(event.type)) await syncBackgroundWorkMark(runtime);
          if (runtime) {
            // §3.1 for EVERY live turn. A turn the provider starts by itself —
            // a goal's continuation, the turn Codex starts for a host `/goal`,
            // one after a create-time or a goals §5.5 boot resume — never went
            // through `sendTurnEffect`, so nothing armed a watchdog for it: its
            // first `turn.started` does. The explicit arms stay. A replayed
            // turn is the past and is never watched.
            if (
              event.type === "turn.started" &&
              runtime.watchdog === null &&
              !isHistoricalRuntimeEvent(event)
            ) {
              watchdogFor(runtime);
            }
            runtime.watchdog?.observe(event);
            if (event.type === "session.exited") {
              runtime.watchdog?.stop();
              runtime.watchdog = null;
              runtime.bound = null;
            }
            trackSessionCursor(runtime, event);
            if (event.type === "thread.started") {
              providerThreadOwners.set(event.payload.providerThreadId, event.threadId);
            }
          }
          // `auth.status` and `account.rate-limits.updated` are not thread
          // facts: ingestion hands them to `onAccountEvent`, which routes them
          // to the snapshot registry (§5.1). One path, not two.
          await ingestion.ingest(event);
          if (runtime) {
            // After ingestion, so the fold already holds the turn row the
            // capture reads its `assistantMessageId` from — and the row
            // carries the provider's id, which is what places the turn in the
            // thread's ORDER (§5.5): its ordinal is the checkpoint's count.
            const turnId = event.turnId ?? null;
            if (event.type === "turn.started") {
              // A new turn after a rewind legitimately advances the count past
              // the target, so the late-capture guard ends here (§5.5).
              if (!isHistoricalRuntimeEvent(event)) {
                runtime.revertedTo = null;
                // Any other turn starting — the provider's own, a
                // continuation's — means the marked turn is behind the thread
                // (§3.3).
                if (
                  runtime.continueAfterRestart !== undefined &&
                  runtime.continueAfterRestart.turnId !== turnId
                ) {
                  await dropContinuationMarker(runtime);
                }
                if (runtime.crashResumedTurn !== undefined && runtime.crashResumedTurn.turnId !== turnId) {
                  await dropCrashResume(runtime);
                }
                // boxes: a live turn's start marks a box thread's turn for its config changes.
                if (options.onTurnStarted !== undefined) {
                  try {
                    options.onTurnStarted({ threadId: runtime.id, launch: runtime.launch });
                  } catch (error) {
                    logger.warn(`agent-host: the turn-start hook failed for ${runtime.id}`, error);
                  }
                }
              }
              // Backstop for turns the host did not dispatch itself (a
              // continuation, an adapter-initiated turn). The turn id is
              // recorded with it, so a stale abort for another turn cannot
              // mint a checkpoint later (§5.4).
              const ordinal = turnOrdinalOf(runtime, turnId);
              void captureBaseline(runtime, {
                turnId,
                turnCount: ordinal === null ? null : ordinal - 1
              });
            } else if (event.type === "turn.completed" || event.type === "turn.aborted") {
              persistCursorAtTurnEnd(runtime);
              // The crash-resumed turn ended: the next unexpected stop counts from one —
              // unless the work it started runs on (host updates R3): a host that dies
              // under those subagents again counts on, so their revivals are bounded
              // too. The count goes when that work ends (`syncBackgroundWorkMark`).
              if (
                !isHistoricalRuntimeEvent(event) &&
                runtime.crashResumedTurn?.turnId === turnId &&
                liveness.liveTasks(runtime.id).length === 0
              ) {
                await dropCrashResume(runtime);
              }
              captureTurnEnd(runtime, turnId, turnOrdinalOf(runtime, turnId));
              // boxes: a live turn's end mirrors a box thread's transcript and config changes.
              if (!isHistoricalRuntimeEvent(event) && options.onTurnEnded !== undefined) {
                const ended = headOf(runtime);
                if (ended !== null) {
                  try {
                    options.onTurnEnded({
                      threadId: runtime.id,
                      adapter: ended.adapter,
                      cwd: ended.cwd,
                      launch: runtime.launch,
                      resumeCursor: runtime.bound?.session.resumeCursor ?? persistedResumeCursor(runtime, ended)
                    });
                  } catch (error) {
                    logger.warn(`agent-host: the turn-end hook failed for ${runtime.id}`, error);
                  }
                }
              }
              // A replayed turn is the past: its questions were settled when it
              // happened, and there is no live provider to strand.
              if (!isHistoricalRuntimeEvent(event)) {
                await settleStrandedQuestions(runtime, turnId);
              }
            }
            // Host updates (P2.3 R19): every event may end a retiring host's last live work.
            retirement.poke(runtime.id);
          }
        } catch (error) {
          logger.error("agent-host: failed to ingest a runtime event", error);
        }
      }
    } catch (error) {
      if (!stopped) {
        logger.error(`agent-host: ${adapter.id} event stream failed`, error);
      }
    }
  };

  /** The thread that currently owns a provider conversation, if any is live. */
  const ownerOfProviderThread = (providerThreadId: string): string | null => {
    const owner = providerThreadOwners.get(providerThreadId);
    if (owner === undefined) return null;
    // An owner whose session is gone no longer owns anything.
    const runtime = runtimes.get(owner);
    const head = runtime ? headOf(runtime) : null;
    const live =
      head !== null &&
      head.session.status !== "stopped" &&
      head.session.status !== "idle" &&
      (options.adapters.get(head.adapter)?.hasSession(owner) ?? false);
    if (!live) {
      providerThreadOwners.delete(providerThreadId);
      return null;
    }
    return owner;
  };

  const releaseProviderThreads = (threadId: string): void => {
    for (const [providerThreadId, owner] of [...providerThreadOwners]) {
      if (owner === threadId) providerThreadOwners.delete(providerThreadId);
    }
  };

  /**
   * Claude refreshes its cursor mid-turn; keep the bound copy current — and the
   * binding with it. The bound copy is process state and dies with the host;
   * the binding is the only thing the next one can read.
   */
  const trackSessionCursor = (runtime: ThreadRuntime, event: RuntimeEvent): void => {
    if (event.type === "thread.started") {
      void upsertBinding(runtime, { providerThreadId: event.payload.providerThreadId });
      return;
    }
    if (event.type !== "session.started") return;
    const resume = event.payload.resume;
    if (resume === undefined) return;
    void upsertBinding(runtime, { resumeCursor: resume });
    if (!runtime.bound) return;
    runtime.bound = {
      ...runtime.bound,
      session: { ...runtime.bound.session, resumeCursor: resume }
    };
  };

  /**
   * A turn ending is the other moment a provider's native boundary moves, and
   * for a turn the host did not dispatch (a background turn, a continuation)
   * there is no `sendTurn` result to record it from. Read the adapter's live
   * session and save the cursor before anything can checkpoint the turn.
   *
   * *T3: `ProviderService.ts:1104-1129` — the same hook on
   * `turn.completed` / `turn.aborted`.*
   */
  const persistCursorAtTurnEnd = (runtime: ThreadRuntime): void => {
    const head = runtime.state.head;
    if (!head) return;
    const adapter = options.adapters.get(head.adapter);
    const session = adapter?.listSessions().find((entry) => entry.threadId === runtime.id);
    if (session?.resumeCursor === undefined) return;
    void upsertBinding(runtime, { resumeCursor: session.resumeCursor });
  };

  /** The sink `createIngestion` writes translated domain events into. */
  const ingestionSink = async (
    threadId: string,
    events: AppendableDomainEvent[]
  ): Promise<void> => {
    if (events.length === 0) return;
    // Host updates (P2.3 R19): a released thread's late rows (its closed session's last words)
    // belong to no one here; the next host writes the thread from its own session.
    if (ownership.isForeign(threadId)) {
      logger.info("agent-host: dropping rows of a thread another host owns", { threadId, events: events.length });
      return;
    }
    const runtime = runtimes.get(threadId) ?? (await loadRuntime(threadId));
    // The pending-turn rule is the host's, not any one writer's: an adapter
    // that reports `ready` while a turn start is in flight must not settle the
    // row the command opened. Nor is a closure the host already wrote written
    // twice (`repeatsHostClosure`).
    const guarded = events.flatMap((event): AppendableDomainEvent[] => {
      if (repeatsHostClosure(runtime, event)) return [];
      if (event.type !== "thread.session-set") return [event];
      const session = coerceSessionForPendingTurn(runtime, event.payload.session);
      return [
        session === event.payload.session
          ? event
          : { ...event, payload: { ...event.payload, session } }
      ];
    });
    const buffer = runtime.historyBuffer;
    if (buffer !== null) {
      buffer.push(...guarded);
      if (buffer.length >= HISTORY_IMPORT_CHUNK) {
        await append(runtime, buffer.splice(0));
      }
      return;
    }
    await append(runtime, guarded);
  };

  // -------------------------------------------------------------------------
  // §3.3 continuation markers and reconcile
  // -------------------------------------------------------------------------

  const writeMarker = async (
    runtime: ThreadRuntime,
    marker: ThreadHead["continueAfterRestart"]
  ): Promise<void> => {
    runtime.continueAfterRestart = marker;
    await saveHeadNow(runtime);
  };

  /**
   * The thread moved on from the turn a `/stop` marked (§3.3): the user ended
   * its session, or a new turn started. The marker goes, so no later
   * reconcile can continue the old turn — a stale one used to survive every
   * path but a continuation, a settle and a failed stop (final review A r1,
   * I1). Best-effort: a failure is logged, and the reconcile's own checks
   * still refuse a marker whose turn is not the latest.
   */
  const dropContinuationMarker = async (runtime: ThreadRuntime): Promise<void> => {
    if (runtime.continueAfterRestart === undefined) return;
    try {
      await writeMarker(runtime, undefined);
    } catch (error) {
      logger.warn(`agent-host: failed to clear the continuation marker on ${runtime.id}`, error);
    }
  };

  /**
   * Crash-safe resume (§3.3): the crash-resumed turn is over — it ended, a
   * new turn started, the user ended the session — so the next unexpected
   * stop counts from one again. Best-effort like the marker's drop: the
   * reconcile only counts on while that very turn is still the running one.
   */
  const dropCrashResume = async (runtime: ThreadRuntime): Promise<void> => {
    if (runtime.crashResumedTurn === undefined) return;
    runtime.crashResumedTurn = undefined;
    try {
      await saveHeadNow(runtime);
    } catch (error) {
      logger.warn(`agent-host: failed to clear the crash-resume record on ${runtime.id}`, error);
    }
  };

  // -------------------------------------------------------------------------
  // Pending wakes (`pending-wake.ts`): a background task's end the provider is
  // about to start a turn for by itself
  // -------------------------------------------------------------------------

  /** One expiry timer per thread with a pending wake ({@link PENDING_WAKE_EXPIRY_MS}). */
  const pendingWakeTimers = new Map<string, NodeJS.Timeout>();

  /** The head-only mark goes: a turn took the wake, the user ended the session, it expired. */
  const clearPendingWake = async (runtime: ThreadRuntime): Promise<void> => {
    const timer = pendingWakeTimers.get(runtime.id);
    if (timer !== undefined) {
      clearTimeout(timer);
      pendingWakeTimers.delete(runtime.id);
    }
    if (runtime.pendingWake === undefined) return;
    runtime.pendingWake = undefined;
    await saveHeadNow(runtime);
  };

  /**
   * A wake the provider never acted on is let go of once {@link PENDING_WAKE_EXPIRY_MS} has
   * passed since its first end — on this host only: a host that is going away keeps the mark
   * for the next one. Unref'd, cleared with the mark and at the orchestrator's stop.
   */
  const armPendingWakeExpiry = (runtime: ThreadRuntime): void => {
    const wake = runtime.pendingWake;
    if (wake === undefined || pendingWakeTimers.has(runtime.id)) return;
    const since = Date.parse(wake.since);
    const remaining = Number.isFinite(since)
      ? Math.max(0, since + PENDING_WAKE_EXPIRY_MS - clock.now().getTime())
      : 0;
    const timer = setTimeout(() => {
      pendingWakeTimers.delete(runtime.id);
      if (hostStopping() || runtime.pendingWake === undefined) return;
      if (!wakeExpired(runtime.pendingWake, clock.now().getTime())) {
        armPendingWakeExpiry(runtime);
        return;
      }
      logger.info(`agent-host: ${runtime.id}'s provider never picked up its finished background work; no longer holding it`);
      void clearPendingWake(runtime);
    }, remaining);
    timer.unref?.();
    pendingWakeTimers.set(runtime.id, timer);
  };

  /**
   * The pending-wake half of consuming one runtime event: a live turn's start
   * consumes the wake; a background task's own end while no turn runs, on a
   * provider that wakes the agent for it, is one. The in-memory mark is set
   * synchronously; the head write it needs is the returned promise (null when
   * nothing changed), so `meta.json` holds it before the event is ingested — a
   * host that dies now leaves it for the next one.
   */
  const notePendingWake = (
    runtime: ThreadRuntime,
    adapter: AgentAdapter,
    event: RuntimeEvent
  ): Promise<void> | null => {
    if (isHistoricalRuntimeEvent(event)) return null;
    if (event.type === "turn.started") {
      return runtime.pendingWake === undefined && !pendingWakeTimers.has(runtime.id)
        ? null
        : clearPendingWake(runtime);
    }
    if (adapter.capabilities.wakesOnBackgroundCompletion !== true) return null;
    // A turn running takes the result in itself: a completion during a turn
    // is followed by no wake of its own.
    if (currentSession(runtime).activeTurnId !== null) return null;
    const task = wakingTaskEnd(event, clock.nowIso());
    if (task === null) return null;
    runtime.pendingWake = withWakeTask(runtime.pendingWake, task);
    armPendingWakeExpiry(runtime);
    return saveHeadNow(runtime);
  };

  /**
   * Host updates (spec 2026-11-01 R3): `meta.json` says whether background work runs in the
   * thread — rewritten only when that changes, so a host that dies with work running leaves
   * the mark the next boot revives the thread by. Null when nothing changed.
   */
  const syncBackgroundWorkMark = (runtime: ThreadRuntime): Promise<void> | null => {
    if (runtime.deleted || !runtime.state.head) return null;
    const live = liveness.liveTasks(runtime.id).length > 0 ? true : undefined;
    if (live === runtime.backgroundWorkLive) return null;
    runtime.backgroundWorkLive = live;
    // The work a crash-resumed turn left running ended, with no turn running:
    // the next unexpected stop counts from one again (R3).
    if (live === undefined && currentSession(runtime).activeTurnId === null) {
      runtime.crashResumedTurn = undefined;
    }
    return saveHeadNow(runtime);
  };

  /**
   * What of its adapter's work outlives a stop of the thread's session (Grok's
   * shells): never counted as stopped by a restart or a crash (R2, R3).
   */
  const stopSurvivalOf = (runtime: ThreadRuntime) => {
    const adapterId = runtime.state.head?.adapter;
    return adapterId === undefined ? undefined : options.adapters.get(adapterId)?.capabilities;
  };

  /** What `/stop` is about to kill in the thread, named for the continue prompt (R2). */
  const liveWorkOf = (runtime: ThreadRuntime) =>
    namedLiveWork(
      liveness.liveTasks(runtime.id),
      runtime.state.roster,
      (taskId) => launchCommandOf(runtime.state.activities, taskId),
      stopSurvivalOf(runtime)
    );

  /**
   * `GET /health` `backgroundTasks`: what the liveness registry holds live, named from the
   * thread's roster and, for a shell, its launching call's command.
   */
  const backgroundTasks = (): AgentHostBackgroundTask[] => {
    const tasks: AgentHostBackgroundTask[] = [];
    for (const runtime of runtimes.values()) {
      const live = liveness.liveTasks(runtime.id);
      if (live.length === 0) continue;
      const adapterId = runtime.state.head?.adapter;
      const canStop =
        adapterId !== undefined && options.adapters.get(adapterId)?.capabilities.supportsTaskStop === true;
      for (const task of live) {
        const row = runtime.state.roster.find((agent) => agent.id === task.taskId);
        const command = launchCommandOf(runtime.state.activities, task.taskId);
        const title = row?.title.trim() ? row.title : task.title;
        tasks.push({
          threadId: runtime.id,
          taskId: task.taskId,
          kind: task.kind,
          since: task.since,
          ...(task.taskType !== undefined ? { taskType: task.taskType } : {}),
          ...(title !== undefined ? { title } : {}),
          ...(command !== undefined ? { command } : {}),
          stoppable: canStop && taskStopRefusal(runtime.state.roster, task.taskId) === null
        });
      }
    }
    return tasks;
  };

  /** `GET /health` `pendingWakes`: every live mark, an expired one excepted. */
  const pendingWakes = (): AgentHostPendingWake[] => {
    const now = clock.now().getTime();
    const wakes: AgentHostPendingWake[] = [];
    for (const runtime of runtimes.values()) {
      const wake = runtime.pendingWake;
      if (wake === undefined || runtime.deleted || wakeExpired(wake, now)) continue;
      wakes.push({ threadId: runtime.id, since: wake.since });
    }
    return wakes;
  };

  /**
   * The previous host left a pending wake nobody consumed — it stopped (a
   * deploy that waited out the drain's cap, a crash, a reboot) between a
   * background task's end and the turn the provider would have started for
   * it. Under the §3.3 continuation rules — an open tab, the project's opt-in,
   * a resume cursor, bounded attempts — the agent is handed the results in a
   * turn of their own, with a visible row saying so; otherwise the row says
   * what finished and that a message continues. Either way the mark goes, so
   * nothing is delivered twice: a host that dies after the send finds a turn
   * started after the wake (`wakeConsumed`), and one that dies before it finds
   * the prepared mark and counts on ({@link MAX_WAKE_DELIVERY_ATTEMPTS}).
   */
  const deliverPendingWake = async (
    runtime: ThreadRuntime,
    head: ThreadHead,
    wake: NonNullable<ThreadHead["pendingWake"]>
  ): Promise<void> => {
    const threadId = runtime.id;
    // A queued message the dead host never sent is settled first, as on any
    // first load; then a session that still reads running — the provider's
    // wake was streaming when its process died, no turn open yet — is
    // stopped at the time it last wrote. Nothing the user asked for failed,
    // so neither is an error.
    await settleStalePendingTurns(runtime);
    if (isLiveOrphan(head) && currentSession(runtime).status !== "stopped") {
      await persistSession(
        runtime,
        { ...currentSession(runtime), status: "stopped", activeTurnId: null },
        { occurredAt: crashSettleAt(runtime), force: true }
      );
    }
    // No marker can name anything here: any turn after the wake consumed it.
    if (runtime.continueAfterRestart !== undefined) await writeMarker(runtime, undefined);
    // What the dead process still ran is closed and named before anything is
    // continued — and is listed to the agent below.
    await repairLeftovers(runtime);
    const closed = runtime.deleted || (await options.isThreadClosed?.(threadId)) === true;
    if (closed) {
      await clearPendingWake(runtime);
      return;
    }
    // Not a shell its adapter leaves running (Grok's): a crash's closings
    // read it stopped, but its process runs on (R3).
    const shellsSurvive = stopSurvivalOf(runtime)?.backgroundShellsOutliveSession === true;
    const stoppedWork = stoppedBackgroundWork(runtime.state.roster, wake).filter(
      (row) => !(shellsSurvive && row.agentKind === "background")
    );
    const attempt = (wake.prepared === true ? (wake.attempt ?? 1) : 0) + 1;
    const optIn = (await options.continuationEnabled?.(head.projectPath)) === true;
    const hasCursor = persistedResumeCursor(runtime, head) !== undefined;
    const outcome = !optIn
      ? "opted-out"
      : !hasCursor
        ? "no-cursor"
        : attempt > MAX_WAKE_DELIVERY_ATTEMPTS
          ? "attempts"
          : "delivered";
    const note = (): Promise<void> =>
      appendActivity(runtime, {
        kind: "runtime.warning",
        tone: "info",
        summary: WAKE_NOTE_SUMMARY,
        detail: wakeNoteDetail(wake, stoppedWork, outcome),
        turnId: null,
        payload: { pendingWake: { taskIds: wake.tasks.map((task) => task.taskId), outcome } }
      }).catch((error: unknown) => {
        logger.warn(`agent-host: could not note the finished background work of ${threadId}`, error);
      });
    if (outcome !== "delivered") {
      await note();
      await clearPendingWake(runtime);
      // A delivery the previous host prepared left the session `starting`.
      if (currentSession(runtime).status === "starting") {
        await upsertBinding(runtime, { status: "stopped" });
        await persistSession(runtime, { ...currentSession(runtime), status: "stopped", activeTurnId: null });
      }
      return;
    }
    // Durable first, dispatched second, as a continuation's prepare (§3.3).
    try {
      runtime.pendingWake = { ...wake, prepared: true, attempt };
      await saveHeadNow(runtime);
      await upsertBinding(runtime, { status: "starting" });
      await persistSession(runtime, { ...currentSession(runtime), status: "starting", activeTurnId: null });
    } catch (error) {
      logger.warn(`agent-host: failed to prepare handing ${threadId} its finished background work`, error);
      await clearPendingWake(runtime);
      await settleAsError(runtime, CONTINUATION_FAILED_MESSAGE);
      return;
    }
    logger.info(`agent-host: handing ${threadId} the background work that finished while the host restarted (attempt ${attempt} of ${MAX_WAKE_DELIVERY_ATTEMPTS})`);
    await note();
    const input = wakePrompt(wake, stoppedWork);
    void runEffect(runtime, async () => {
      try {
        await ensureSession(runtime, { pendingTurnStart: true });
        const adapter = adapterFor(head.adapter);
        const result = await adapter.sendTurn({
          threadId,
          input,
          attachments: [],
          interactionMode: "default"
        });
        await upsertBinding(runtime, {
          status: "running",
          ...(result.resumeCursor !== undefined ? { resumeCursor: result.resumeCursor } : {})
        });
        await persistSession(runtime, {
          ...currentSession(runtime),
          status: "running",
          activeTurnId: result.turnId,
          ...(result.resumeCursor !== undefined ? { resumeCursor: result.resumeCursor } : {})
        });
        watchdogFor(runtime);
        await clearPendingWake(runtime);
      } catch (error) {
        logger.warn(`agent-host: failed to hand ${threadId} its finished background work`, error);
        await clearPendingWake(runtime);
        await settleAsError(runtime, CONTINUATION_SEND_FAILED_MESSAGE);
      }
    });
  };

  /**
   * When this host's teardown began (`beginTeardown`, or the intentional
   * stop's marking pass), or null while it serves.
   */
  let teardownStartedAt: string | null = null;

  /**
   * The teardown stopped background work — a subagent, a background shell —
   * that was still running: its roster rows already say "stopped", and this
   * says it where the user reads, as the next host does for work a crash left
   * open (`closeLeftoverWork`). Best-effort.
   */
  const noteWorkTheTeardownStopped = async (runtime: ThreadRuntime): Promise<void> => {
    if (teardownStartedAt === null || runtime.deleted || !runtime.state.head) return;
    const since = Date.parse(teardownStartedAt);
    const stoppedRows = (runtime.state.roster ?? []).filter((row) => {
      if (row.status !== "interrupted" || row.parentAgentId !== null) return false;
      const ended = row.completedAt !== null ? Date.parse(row.completedAt) : Number.NaN;
      return Number.isFinite(ended) && ended >= since;
    });
    const notice = stoppedWorkNotice(
      stoppedRows.map((row) => ({
        name: row.title.trim() !== "" ? row.title : row.id,
        background: row.agentKind === "background"
      }))
    );
    if (notice === null) return;
    await appendActivity(runtime, {
      kind: "runtime.warning",
      tone: "info",
      summary: notice.summary,
      detail: notice.detail
    }).catch((error: unknown) => {
      logger.warn(`agent-host: could not note the background work ${runtime.id}'s teardown stopped`, error);
    });
  };

  const markThreadsForContinuation = async (): Promise<string[]> => {
    // The intentional stop begins here: a goal resume that has not reached
    // the provider yet must not start a child now (goals §5.5).
    handoverStarted = true;
    teardownStartedAt ??= clock.nowIso();
    const marked: string[] = [];
    // `/stop` is the deploy handover's critical path. Most production threads
    // are idle and some have 40-100 MB histories, so loading all of them here
    // folded every log on disk before the host could acknowledge its stop —
    // the cost the lazy boot (A1) took out of startup, moved to shutdown,
    // where a deploy's drain-restart waits on it. Only a thread that can be
    // running is loaded: every thread this host serves, every thread with a
    // live provider session, and an unloaded thread only when its `meta.json`
    // (read alone, never the log) says a turn is running — and the project
    // opted in, and a cursor exists, the two predicates repeated after the
    // load — or when it cannot be read at all, the same rule the reconcile
    // applies. `binding.json` is small too and stays the cursor authority, so
    // a head written by an older version still works. A continuing goal
    // (goals §5.5) needs no rule of its own here: it has a live session, so
    // its thread is a candidate already. Nor does a goal a deploy HOLDS (goals
    // §5.7): its `goalHeldForHandover` is on `meta.json` since the pause
    // landed, it IS the resume mark the next host acts on, and it is left as
    // it is — every head rewrite below carries it (`withHeadOnlyState`).
    const candidates = new Set<string>(runtimes.keys());
    const liveSessions = new Set<string>();
    for (const adapter of options.adapters.values()) {
      for (const session of adapter.listSessions()) {
        liveSessions.add(session.threadId);
      }
    }
    for (const threadId of await store.listThreads()) {
      // Host updates (P2.3 R16, R22): another host's thread is never marked here.
      if (ownership.isForeign(threadId)) continue;
      if (candidates.has(threadId)) continue;
      if (liveSessions.has(threadId)) {
        candidates.add(threadId);
        continue;
      }
      try {
        const persistedHead = await store.loadHead(threadId, { seedRuntime: false });
        if (persistedHead !== null) {
          const persistedSession = persistedHead.session;
          if (persistedSession.status !== "running" || persistedSession.activeTurnId === null) {
            continue;
          }
          if ((await options.continuationEnabled?.(persistedHead.projectPath)) !== true) continue;
          const persistedBinding = await store.loadBinding(threadId).catch(() => null);
          if (
            (bindingResumeCursor(persistedBinding) ?? persistedSession.resumeCursor) === undefined
          ) {
            continue;
          }
        }
      } catch {
        // Undecidable from the small files: the fold below decides, and logs.
      }
      candidates.add(threadId);
    }
    for (const threadId of candidates) {
      try {
        // The authoritative fold, for the small set of candidates: every
        // predicate is repeated on it, in case the turn settled since.
        const runtime = await loadRuntime(threadId);
        const head = headOf(runtime);
        if (!head || runtime.deleted) continue;
        // A pending wake is its own handover: written when the task ended,
        // written again here so the next host finds it whatever came between.
        if (runtime.pendingWake !== undefined) await saveHeadNow(runtime);
        const { activeTurnId, status } = head.session;
        // Only threads with a usable cursor (§3.3). The cursor is read from
        // the BINDING: a marker is only ever written for a thread that really
        // can be resumed, and the head's copy is a projection that an event may
        // already have replaced.
        if (persistedResumeCursor(runtime, head) === undefined) continue;
        // A thread is continued only where the project opted in (a
        // per-project choice over a host-wide default): a marker written for
        // an opted-out thread would make the next boot resume it — the
        // reconcile trusts a marker on its own, exactly because the stop path
        // is supposed to be the place that filter is applied.
        // Goals §5.5: a goal the provider continues by itself is resumed
        // WITHOUT that opt-in — setting the goal was the user's opt-in to
        // autonomous work. Only one that IS continuing, on a live session: a
        // goal whose session the user stopped must not be revived by a deploy.
        // Both marks when both apply (a manual stop mid-turn in an opted-in
        // project): the turn is continued and the goal's session resumed.
        const adapter = options.adapters.get(head.adapter);
        const resumeGoal = goalContinues(runtime, adapter) && sessionIsLive(runtime, head, adapter);
        // Host updates R2 (`continuation-policy.ts`): the running turn — or,
        // with none, a revival of the subagents and background commands this
        // stop kills; never a turn the user's Stop is ending. A goal's own
        // resume (or hold) brings its session back already: no revival turn.
        const mark =
          (await options.continuationEnabled?.(head.projectPath)) === true
            ? stopMarkFor({
                session: { status, activeTurnId },
                turns: runtime.state.turns,
                live: liveWorkOf(runtime),
                requestPending: requestPending(runtime.state.pending),
                userInterruptedTurnId: runtime.userInterruptedTurnId,
                nowMs: clock.now().getTime()
              })
            : null;
        const turnToContinue =
          mark !== null && (mark.revival !== true || (!resumeGoal && runtime.goalHeldForHandover !== true))
            ? mark
            : null;
        if (turnToContinue === null && !resumeGoal) continue;
        if (resumeGoal) {
          runtime.resumeGoalAfterRestart = true;
        }
        // Stamped (`markedAt`): only a marker this code wrote may continue a
        // turn the host's own teardown then settles (`continuesSettledTurn`).
        await writeMarker(
          runtime,
          turnToContinue !== null
            ? { ...turnToContinue, markedAt: clock.nowIso() }
            : runtime.continueAfterRestart
        );
        marked.push(threadId);
      } catch (error) {
        logger.warn(`agent-host: failed to mark ${threadId} for continuation`, error);
      }
    }
    return marked;
  };

  const clearContinuationMarkers = async (threadIds: readonly string[]): Promise<void> => {
    // The stop was aborted. No resume is restarted from here — this path runs
    // when a teardown failed part-way, and a goal a resume skipped keeps its
    // mark on disk for the next boot.
    handoverStarted = false;
    teardownStartedAt = null;
    for (const threadId of threadIds) {
      const runtime = runtimes.get(threadId);
      if (!runtime) continue;
      try {
        // Both kinds: a cancelled restart must not resume anything next boot.
        runtime.resumeGoalAfterRestart = undefined;
        await writeMarker(runtime, undefined);
      } catch (error) {
        logger.warn(`agent-host: failed to clear the continuation marker on ${threadId}`, error);
      }
    }
    // Goals §5.7: a deploy's hold is not one of this stop's markers — it has
    // its own lease, which the stop only suspended. This host lives on, so
    // the lease counts again: re-armed, or released at once if it ran out
    // while the stop was under way.
    checkGoalHoldLease();
  };

  /**
   * When the thread's log was last written: the `occurredAt` of its last
   * event, which the fold stamps on the head (`updatedAt`) for every event, so
   * nothing is read for it. The clock's time for a head with no usable stamp.
   *
   * The time a turn whose process died is settled at (§3.3). That process
   * wrote nothing after this line, so its turn was over by then; the host
   * notices only at its next start, and a settle stamped with that restart —
   * the fold settles a turn at its settling `thread.session-set`'s
   * `occurredAt` — counted the whole downtime in the turn's duration. It is
   * read right before the settle is appended, so a settle is never stamped
   * earlier than the line above it and the log's times stay non-decreasing: a
   * caller settles FIRST, before any row of its own, and that settle carries
   * the dead process's last write; every row it appends after — a notice, a
   * closing — keeps the clock's time, which is when it was noticed.
   */
  const lastWriteAt = (runtime: ThreadRuntime): string => {
    const stamp = runtime.state.head?.updatedAt;
    return typeof stamp === "string" && Number.isFinite(Date.parse(stamp)) ? stamp : clock.nowIso();
  };

  /**
   * The time a crash settle is stamped with: {@link lastWriteAt}, or the
   * start of a turn it settles when that is later — for a turn that never
   * started, its request. The log's times are not strictly in order:
   * ingestion stamps a flushed message with its first delta's time, so the
   * last line can read seconds before the start of the very turn it belongs
   * to, and a settle stamped there ended the turn before it began (the GUI
   * shows no duration for it). Never earlier than the line above it either
   * way: the latest of that line's time and those.
   */
  const crashSettleAt = (runtime: ThreadRuntime): string => {
    let settleAt = lastWriteAt(runtime);
    let settleMs = Date.parse(settleAt);
    for (const turn of runtime.state.turns ?? []) {
      // The turns the settle ends: every one still unsettled.
      if (SETTLED_TURN_STATES.has(turn.state)) continue;
      for (const began of [turn.startedAt, turn.requestedAt]) {
        const beganMs = typeof began === "string" ? Date.parse(began) : Number.NaN;
        if (Number.isFinite(beganMs) && beganMs > settleMs) {
          settleAt = began as string;
          settleMs = beganMs;
        }
      }
    }
    return settleAt;
  };

  /**
   * `settledAt` stamps the settling `thread.session-set`. The reconcile's
   * settle of an orphaned turn it does not continue gives
   * {@link crashSettleAt}: it is the reconcile's first row. Every other caller
   * settles at the clock's time: a continuation that was sent and failed ran
   * in this host's lifetime, and a prepare that could not reach disk comes
   * after the repairs the reconcile has already appended at the clock's time
   * (`repairLeftovers`), so a settle stamped with the dead process's last
   * write would go back past them.
   */
  const settleAsError = async (
    runtime: ThreadRuntime,
    message: string,
    options: { settledAt?: string } = {}
  ): Promise<void> => {
    runtime.crashResumedTurn = undefined;
    await writeMarker(runtime, undefined);
    // The binding follows the session (`status`), never the cursor: a thread
    // that could not be continued is still resumable by hand from the same
    // cursor, so clearing it here would throw away the conversation the user
    // is about to send into (*T3: `serverRuntimeStartup.ts:588-604`*).
    await upsertBinding(runtime, { status: "stopped" });
    await persistSession(
      runtime,
      {
        ...currentSession(runtime),
        status: "error",
        activeTurnId: null,
        lastError: message
      },
      options.settledAt !== undefined ? { occurredAt: options.settledAt } : {}
    );
    await appendActivity(runtime, {
      kind: "runtime.error",
      summary: "Session did not survive a restart",
      detail: message
    });
  };

  /**
   * A `pending` turn belongs to a `/turn` whose effect never ran — the host
   * died between the commit and the send. Nothing on the live path settles it
   * (the provider produced no frames at all), so the reconcile does, bounded
   * by {@link PENDING_TURN_GRACE_MS} so a turn that is merely slow to start on
   * a live session is left alone.
   *
   * The settle comes first, at {@link crashSettleAt}: nothing sent the turn
   * after that line, and an orphan's running turn — which the same
   * `stopped` settles — ended there too. The notice follows, at the time it
   * was noticed. The settle is written even when the session already reads
   * `stopped` (a message sent to a stopped session, the host dead before the
   * send): it is what ends the turn, and a settle skipped as an unchanged
   * session left the turn `pending` for good — the thread read "working"
   * forever and every later first load wrote the notice again.
   */
  const settleStalePendingTurns = async (runtime: ThreadRuntime): Promise<void> => {
    const head = headOf(runtime);
    if (!head) return;
    const now = clock.now().getTime();
    const stale = (runtime.state.turns ?? []).some((turn) => {
      if (turn.state !== "pending") return false;
      const requestedAt = Date.parse(turn.requestedAt);
      return !Number.isFinite(requestedAt) || now - requestedAt > PENDING_TURN_GRACE_MS;
    });
    if (!stale) return;
    // The notice rides the turn the head says is running, as it always did:
    // read before the settle clears it.
    const runningTurnId = currentSession(runtime).activeTurnId;
    // Settling is by session status (§5.1): `stopped` folds the pending turn
    // to `interrupted` without claiming the session itself failed.
    await persistSession(
      runtime,
      {
        ...currentSession(runtime),
        status: "stopped",
        activeTurnId: null
      },
      { occurredAt: crashSettleAt(runtime), force: true }
    );
    await appendActivity(runtime, {
      kind: "provider.turn.start.failed",
      summary: "Queued message was not sent",
      detail: CONTINUATION_FAILED_MESSAGE,
      turnId: runningTurnId
    });
  };

  /** True while an adapter lists a provider session for the thread. */
  const hasLiveSession = (threadId: string): boolean => {
    for (const adapter of options.adapters.values()) {
      if (adapter.listSessions().some((session) => session.threadId === threadId)) {
        return true;
      }
    }
    return false;
  };

  /**
   * §3.1 "a running state never outlives its process", for a process that
   * never got to say so. A host killed under a turn, a background shell or a
   * subagent fleet leaves its parked requests, calls and tasks open in the log
   * for good — the adapters' own teardown (Claude's `cancelPendingRequests`
   * and `closeLiveTasks`, Codex's `failPendingRequests` and `closeOpenItems`)
   * never ran — and a reader shows them waiting or running again: a card no
   * process can answer blocks the composer, a task reads running the moment a
   * session is live. On a thread's first load in a host lifetime no provider
   * process of this host can own any of it yet, so the rows that close it are
   * appended here — for a request the host's own cancellation, the rows a Stop
   * writes (`settlePendingRequests`); for a call or a task what that teardown
   * would have written — through the one write path, before anyone can read
   * the thread: inside `loadRuntime` before the runtime is published, or in the
   * reconcile behind the readiness gate — after an orphaned turn is settled,
   * before one is continued (`leftover-work.ts` derives them from the folded
   * window, and says why a message-mode question and a message still
   * streaming are left as they are). Never for a thread an adapter lists as
   * live: what a live session runs is its own.
   *
   * `runningTurnId` is the turn a parked request is cancelled in — the one
   * the head said was running — for a caller that settled it first; the
   * head's own when absent.
   *
   * In passes, because the roster lists at most `ROSTER_LIMIT` rows, live
   * ones first — past that many running tasks the rest come into view only
   * once the first are closed. A pass skips every unit an earlier one closed,
   * so the loop ends. Best-effort, like the settle: a failure is logged and
   * the thread still loads; a later load finds nothing left to close.
   */
  const closeLeftoverWork = async (
    runtime: ThreadRuntime,
    runningTurnId?: string | null
  ): Promise<void> => {
    try {
      if (!headOf(runtime) || runtime.deleted || hasLiveSession(runtime.id)) return;
      const closed = new Set<string>();
      const appended: LeftoverClosing[] = [];
      for (;;) {
        const occurredAt = clock.nowIso();
        const closings = leftoverWorkClosings(runtime.state, {
          now: occurredAt,
          nextId: () => ids.eventId(),
          closed,
          ...(stopSurvivalOf(runtime)?.backgroundShellsOutliveSession === true
            ? { backgroundLeftRunningNote: leftRunningAfterHostStopNote() }
            : {}),
          ...(runningTurnId !== undefined ? { runningTurnId } : {})
        });
        if (closings.length === 0) break;
        for (const closing of closings) closed.add(closing.key);
        await append(
          runtime,
          closings.map((closing) =>
            buildEvent(
              runtime.id,
              "thread.activity-appended",
              { activity: closing.activity },
              {
                occurredAt,
                ...(closing.requestId !== undefined
                  ? { metadata: { requestId: closing.requestId } }
                  : {})
              }
            )
          )
        );
        appended.push(...closings);
      }
      // Background work that died with the process is said where the user
      // reads, not only in the roster rows the closings just ended.
      const notice = backgroundWorkStoppedNotice(appended);
      if (notice !== null) {
        await appendActivity(runtime, {
          kind: "runtime.warning",
          tone: "info",
          summary: notice.summary,
          detail: notice.detail,
          ...(runningTurnId !== undefined ? { turnId: runningTurnId } : {})
        });
      }
    } catch (error) {
      logger.warn(
        `agent-host: failed to close what ${runtime.id}'s last process left running`,
        error
      );
    }
  };

  /**
   * The start that names a launch id for every settled agent an older host
   * launched with none (`legacyLaunchStarts` in `leftover-work.ts`, which
   * says which agents and why the row changes nothing but that). The roster
   * reopens a settled agent only on a start naming a launch id different from
   * its last, so without one the first relaunch a host with the relaunch fix
   * writes for such an agent reads as a late delivery, and the agent stays
   * settled while it works. The paths and guards of the closings — a first
   * load, never a thread an adapter lists as live — and best-effort likewise.
   * Once per agent: the row names a launch id, so a later load finds none.
   */
  const recordLegacyLaunches = async (runtime: ThreadRuntime): Promise<void> => {
    try {
      if (!headOf(runtime) || runtime.deleted || hasLiveSession(runtime.id)) return;
      const launches = legacyLaunchStarts(runtime.state, { nextId: () => ids.eventId() });
      if (launches.length === 0) return;
      const occurredAt = clock.nowIso();
      await append(
        runtime,
        launches.map((activity) =>
          buildEvent(runtime.id, "thread.activity-appended", { activity }, { occurredAt })
        )
      );
    } catch (error) {
      logger.warn(`agent-host: failed to name the launches of ${runtime.id}'s legacy agents`, error);
    }
  };

  /**
   * What a thread's first load in a host lifetime owes the rows its last
   * process wrote: the work it left open, closed ({@link closeLeftoverWork}),
   * then the launch ids an older host never wrote
   * ({@link recordLegacyLaunches}) — after the closings, so an agent they
   * just stopped reads as the settled agent it is.
   */
  const repairLeftovers = async (
    runtime: ThreadRuntime,
    runningTurnId?: string | null
  ): Promise<void> => {
    await closeLeftoverWork(runtime, runningTurnId);
    await recordLegacyLaunches(runtime);
    // Host updates R3: the work the mark said ran is closed now (or a live
    // session of this host owns it): the mark has done its job.
    await syncBackgroundWorkMark(runtime);
  };

  /**
   * A1: the settle a thread the reconcile did not fold is owed, on its first
   * load — and what its last process left, repaired. Best-effort, exactly as
   * it was at boot — a failure is logged and the thread still loads, rather
   * than a transient write error making it unreadable.
   */
  const settleOnFirstLoad = async (runtime: ThreadRuntime): Promise<void> => {
    try {
      await settleStalePendingTurns(runtime);
    } catch (error) {
      logger.warn(`agent-host: failed to settle ${runtime.id} on its first load`, error);
    }
    await repairLeftovers(runtime);
  };

  const reconcile = async (): Promise<void> => {
    // The head is the startup index. A deploy waits for the old host to drain,
    // so almost every persisted thread is idle and needs no reconciliation at
    // all. Loading a runtime for each one used to call `readAll()` and fold its
    // complete NDJSON history before the readiness gate opened; a handful of
    // long-lived 40-100 MB threads turned an ordinary deploy into a multi-
    // minute outage. `reconcileThread` inspects the small atomic head first
    // and cold-folds only a thread that can actually be orphaned.
    //
    // Never blocks or fails startup on one bad thread: every candidate is
    // handled and settled individually, and a failure of the whole pass is
    // logged (§3.3).
    try {
      const live = new Set<string>();
      for (const adapter of options.adapters.values()) {
        for (const session of adapter.listSessions()) {
          live.add(session.threadId);
        }
      }
      const threadIds = await store.listThreads();
      for (const threadId of threadIds) {
        // Host updates (P2.3 R16): another host's thread waits for its adoption (`adoptThread`).
        if (ownership.isForeign(threadId)) continue;
        try {
          await reconcileThread(threadId, live);
        } catch (error) {
          logger.warn(`agent-host: reconcile failed for ${threadId}`, error);
        }
      }
    } catch (error) {
      logger.warn("agent-host: thread reconciliation failed", error);
    }
    // Goals §5.5: a no-op before the gate — `openGate` starts them then.
    startGoalResumes();
  };

  /**
   * Goals §5.5, §5.7: threads whose persisted head asks for their goal's
   * provider session back — a handover's `resumeGoalAfterRestart`, or a
   * deploy's hold (`goalHeldForHandover`), which also owes the goal its
   * resume — as the reconcile found them from `meta.json` alone. Resumed only
   * once the gate is open — never on the readiness path.
   */
  const goalResumePending = new Set<string>();
  /** The resume pass in flight; `drain` waits on it (§9). */
  let goalResumes: Promise<void> = Promise.resolve();

  /**
   * The intentional stop has begun: `/stop` runs `markThreadsForContinuation`
   * first, before any adapter is torn down, so this is the earliest this host
   * can know it is going away. Reset only when that stop is aborted
   * (`clearContinuationMarkers`).
   */
  let handoverStarted = false;

  /**
   * This host is going away — the handover pass has begun, or the orchestrator
   * itself is stopping. A goal resume cut short by it keeps its mark: the next
   * host owes the resume, and a provider child started now would outlive
   * `stopAll`.
   */
  const hostStopping = (): boolean => stopped || handoverStarted;

  const startGoalResumes = (): void => {
    if (!gateOpen || hostStopping() || goalResumePending.size === 0) {
      return;
    }
    // A thread another host serves keeps its place: its resume is owed again after an unretire.
    const threadIds = [...goalResumePending].filter((threadId) => !ownership.isForeign(threadId));
    for (const threadId of threadIds) goalResumePending.delete(threadId);
    if (threadIds.length === 0) return;
    goalResumes = goalResumes
      // A macrotask later, so the health answer the gate just released goes
      // out first.
      .then(() => new Promise<void>((resolve) => setImmediate(resolve)))
      // Side by side: each resume is bounded by its own session-open deadline,
      // and one wedged provider must not hold every other goal back.
      .then(() => Promise.all(threadIds.map((threadId) => resumeGoalSession(threadId))))
      .then(() => undefined)
      .catch((error: unknown) => {
        logger.warn("agent-host: the goal resume pass failed", error);
      });
  };

  /**
   * Goals §5.5, §5.7: bring back the provider session of a thread whose goal
   * was continuing when the previous host stopped — through the same
   * ensure-session path a turn uses, and WITHOUT sending a turn: the provider
   * continues an active goal by itself once its session is back (Codex,
   * §3.2). A goal a deploy HELD is paused, and a paused goal does not continue
   * by itself, so it is then resumed too ({@link resumeHeldGoal}) — only while
   * it still reads `paused`. Both marks are then cleared, success or not; a
   * failure is logged and never retried.
   *
   * Except when a stop cut the resume short ({@link hostStopping}, checked
   * before the provider is asked and again after each of its answers): both
   * marks are KEPT for the next host, and a session the resume did start is
   * stopped again — `stopAll` may already have run, and nothing else would
   * stop it.
   */
  const resumeGoalSession = async (threadId: string): Promise<void> => {
    // Another host's thread (host updates P2.3 R16) keeps its mark for the host that adopts it.
    if (hostStopping() || ownership.isForeign(threadId)) return;
    let runtime: ThreadRuntime;
    try {
      runtime = await loadRuntime(threadId);
    } catch (error) {
      if (hostStopping()) return;
      logger.warn(`agent-host: could not load ${threadId} to resume its goal`, error);
      await clearGoalResumeMarkOnDisk(threadId);
      return;
    }
    await runEffect(runtime, async () => {
      // Cleared since — the user's own session stop or goal command, an
      // aborted handover: nothing owed.
      if (runtime.resumeGoalAfterRestart !== true && runtime.goalHeldForHandover !== true) return;
      // Read once: nothing but this effect clears it while it runs — every
      // user action that could lives on this same queue.
      const heldGoal = runtime.goalHeldForHandover === true;
      let keepMark = false;
      try {
        const head = headOf(runtime);
        if (!head || runtime.deleted) return;
        // A closed tab's thread is settled, never continued (§3.3).
        if ((await options.isThreadClosed?.(threadId)) === true) {
          logger.info("agent-host: not resuming the goal of a closed tab", { threadId });
          return;
        }
        if (persistedResumeCursor(runtime, head) === undefined) {
          logger.warn(`agent-host: ${threadId}'s goal has no resume cursor; not resuming it`);
          // A held goal stays paused: its row must stop promising otherwise.
          if (heldGoal) await appendGoalResumeFailed(runtime);
          return;
        }
        if (hostStopping()) {
          keepMark = true;
          return;
        }
        await ensureSession(runtime);
        if (hostStopping()) {
          keepMark = true;
          await stopResumedSession(runtime);
          return;
        }
        if (heldGoal) {
          await resumeHeldGoal(runtime, options.adapters.get(head.adapter));
          // The goal may be going again, but the session this starts is the
          // one a stop kills: the next host owes both, and a paused-in-the-
          // fold goal it finds is simply resumed a second time.
          if (hostStopping()) {
            keepMark = true;
            await stopResumedSession(runtime);
            return;
          }
        }
        logger.info("agent-host: resumed a continuing goal's session after a restart", {
          threadId,
          ...(heldGoal ? { heldForHandover: true } : {})
        });
      } catch (error) {
        if (hostStopping()) {
          // Most likely the stop itself tore the starting child down.
          keepMark = true;
          await stopResumedSession(runtime);
          return;
        }
        logger.warn(`agent-host: could not resume ${threadId}'s goal session after a restart`, error);
        // The session did not come back, so neither does a held goal: its row
        // promised it would.
        if (heldGoal) await appendGoalResumeFailed(runtime);
      } finally {
        if (!keepMark) {
          runtime.resumeGoalAfterRestart = undefined;
          runtime.goalHeldForHandover = undefined;
          if (!runtime.deleted) {
            await saveHeadNow(runtime);
          }
        }
      }
    });
  };

  /**
   * Goals §5.7: resume a goal a deploy held — after the handover's session
   * resume, or when this host lets go of it — but ONLY a goal the provider
   * still holds `paused`: a goal achieved, cleared, blocked or limited during
   * its final turn is not set going again (a plain `resume` would re-activate
   * even a completed Codex goal), and one going already needs nothing. The
   * fold cannot say which: it trails the provider — the pause's own update
   * can still be on its way, or never have reached the host that paused — so
   * a fold reading `paused` or `active` hands the question to the provider
   * (`goalCommand {kind:"resume"}` with `onlyIfPaused`), and any other status
   * is the answer already. Bounded by `AGENT_HOST_DEADLINES.goalResumeMs`.
   * Never throws.
   *
   * The hold's row promised the goal would go on by itself, so a resume that
   * does not happen says so: a failure or an expiry appends
   * {@link GOAL_RESUME_FAILED_SUMMARY}, a refusal in the provider's own words
   * appends those words — the better advice there. Neither while the host is
   * stopping: the caller then keeps the marks, and the next host owes the
   * resume. A resume that lands appends nothing — the goal's own update says
   * it is going again — and neither does a goal the provider does not hold
   * paused: its own updates say what became of it.
   */
  const resumeHeldGoal = async (
    runtime: ThreadRuntime,
    adapter: AgentAdapter | undefined
  ): Promise<void> => {
    if (!heldGoalMayGoOn(runtime)) {
      logger.info("agent-host: a held goal has ended, blocked or hit a limit; not resuming it", {
        threadId: runtime.id,
        status: runtime.state.goal?.status ?? null
      });
      return;
    }
    if (adapter?.goalCommand === undefined) return;
    try {
      const answer = await withDeadline(
        () => adapter.goalCommand!(runtime.id, { kind: "resume" }, { onlyIfPaused: true }),
        { timeoutMs: AGENT_HOST_DEADLINES.goalResumeMs, label: `goal-resume:${adapter.id}` }
      );
      if (answer.notPaused === true) {
        logger.info("agent-host: the provider does not hold the held goal paused; nothing to resume", {
          threadId: runtime.id
        });
        return;
      }
      if (typeof answer.summary === "string" && answer.summary.length > 0) {
        logger.info("agent-host: the provider did not resume a held goal", {
          threadId: runtime.id,
          answer: answer.summary
        });
        if (!hostStopping()) await appendGoalHoldRow(runtime, answer.summary);
        return;
      }
      // An idle point the provider continues from: the goal reads continuing
      // through the grace while its next turn is on its way.
      runtime.goalResumedAt = clock.now().getTime();
    } catch (error) {
      logger.warn(`agent-host: could not resume ${runtime.id}'s held goal; it stays paused`, {
        threadId: runtime.id,
        error: describeFailure(error)
      });
      if (!hostStopping()) await appendGoalResumeFailed(runtime);
    }
  };

  /**
   * One `goal.status` row of a deploy's hold (goals §5.7): tone `info`, and the
   * {@link GOAL_HELD_FOR_UPDATE_KEY} flag that tells it from a `/goal status`
   * answer. A row that cannot be written is logged, never thrown: the hold
   * and its resumes stand without it.
   */
  const appendGoalHoldRow = (runtime: ThreadRuntime, summary: string): Promise<void> =>
    appendActivity(runtime, {
      kind: GOAL_STATUS_ACTIVITY_KIND,
      tone: "info",
      summary,
      payload: { [GOAL_HELD_FOR_UPDATE_KEY]: true }
    }).catch((error: unknown) => {
      logger.warn(`agent-host: could not write a goal hold row on ${runtime.id}`, error);
    });

  /** The hold's promise taken back: the goal stays paused (goals §5.7). */
  const appendGoalResumeFailed = (runtime: ThreadRuntime): Promise<void> =>
    appendGoalHoldRow(runtime, GOAL_RESUME_FAILED_SUMMARY);

  /**
   * Take back a session the goal resume started after the host began to stop.
   * The head's session state is left as it was: the kept mark, not the head,
   * is what the next host acts on.
   */
  const stopResumedSession = async (runtime: ThreadRuntime): Promise<void> => {
    runtime.watchdog?.stop();
    runtime.watchdog = null;
    runtime.bound = null;
    releaseProviderThreads(runtime.id);
    const adapterId = runtime.state.head?.adapter;
    const adapter = adapterId === undefined ? undefined : options.adapters.get(adapterId);
    if (adapter === undefined || !adapter.hasSession(runtime.id)) return;
    try {
      await adapter.stopSession(runtime.id);
    } catch (error) {
      logger.warn(`agent-host: could not stop ${runtime.id}'s resumed session during a stop`, error);
    }
  };

  /**
   * The marks of a thread this host cannot even load: the resume failed, so
   * both go, once (goals §5.5, §5.7). Off `meta.json` itself — the read the
   * reconcile found them with — since there is no runtime to clear them on.
   */
  const clearGoalResumeMarkOnDisk = async (threadId: string): Promise<void> => {
    try {
      const persisted = await store.loadHead(threadId, { seedRuntime: false });
      if (
        persisted === null ||
        (persisted.resumeGoalAfterRestart !== true && persisted.goalHeldForHandover !== true)
      ) {
        return;
      }
      const {
        resumeGoalAfterRestart: _resumed,
        goalHeldForHandover: _held,
        ...cleared
      } = persisted;
      void _resumed;
      void _held;
      await store.saveHead(cleared);
    } catch (error) {
      logger.warn(`agent-host: could not clear ${threadId}'s goal resume mark`, error);
    }
  };

  const reconcileThread = async (threadId: string, live: Set<string>): Promise<void> => {
    // Anything the host can see running is excluded first, so an adopted host
    // is not reconciled against itself.
    if (live.has(threadId)) return;
    // A1 (design 2026-09-23): orphaned-or-not is decided from `meta.json`
    // alone — `commit` rewrites it on every session transition for exactly
    // this reader — and only an orphan is folded here. An idle thread is left
    // on disk; the settle it is owed runs on its first load. A thread already
    // in memory keeps the full path (it costs nothing), and a head that cannot
    // be read decides nothing: that thread is folded, as every thread was.
    // Metadata only (`seedRuntime: false`): deciding that a thread needs
    // nothing must not read its `events.ndjson` either.
    if (!runtimes.has(threadId) && !loadingRuntimes.has(threadId)) {
      const persistedHead = await store
        .loadHead(threadId, { seedRuntime: false })
        .catch(() => null);
      if (
        persistedHead !== null &&
        !isOrphanedHead(persistedHead) &&
        persistedHead.pendingWake === undefined &&
        // Host updates R3: work a dead process ran may be the agent's to revive.
        persistedHead.backgroundWorkLive !== true
      ) {
        bootSettlePending.add(threadId);
        // Goals §5.5, §5.7, decided off the same `meta.json` read: the
        // handover marked this thread's continuing goal for a resume after the
        // gate, or a deploy held it (a crash while holding leaves the same).
        if (
          persistedHead.resumeGoalAfterRestart === true ||
          persistedHead.goalHeldForHandover === true
        ) {
          goalResumePending.add(threadId);
        }
        return;
      }
    }
    const runtime = await loadRuntime(threadId);
    const head = headOf(runtime);
    if (!head) {
      // A thread directory that fails to parse marks that thread `error`; it
      // never affects other threads or host startup (§5.1).
      return;
    }
    // Goals §5.5, §5.7 on the full path too: an orphan the handover also
    // marked (a manual stop mid-turn, a crash during a held goal's final
    // turn), or a thread already in memory.
    if (head.resumeGoalAfterRestart === true || head.goalHeldForHandover === true) {
      goalResumePending.add(threadId);
    }
    const session = head.session;
    // A pending wake the previous host left (`pending-wake.ts`): a turn that
    // started after it — or the user's own message — consumed it, and it
    // goes; otherwise the agent is handed what finished, and nothing below
    // applies: no turn was running.
    const wake = runtime.pendingWake;
    if (wake !== undefined) {
      if (session.activeTurnId !== null || wakeConsumed(wake, runtime.state.turns)) {
        await clearPendingWake(runtime);
      } else {
        await deliverPendingWake(runtime, head, wake);
        return;
      }
    }
    const marker = head.continueAfterRestart;
    // Host updates R3 (`continuation-policy.ts`): a crash that killed
    // subagents — or fresh background commands — in a thread with no turn
    // running revives it as a `/stop`'s revival marker would, decided off the
    // roster the dead process left.
    const crashRevival =
      marker === undefined && !isLiveOrphan(head) && head.backgroundWorkLive === true
        ? revivalMarkFor({
            turns: runtime.state.turns,
            stopped: activeTopLevelWork(runtime.state.roster, stopSurvivalOf(runtime)),
            stopAtMs: clock.now().getTime()
          })
        : null;
    const orphaned = isOrphanedHead(head, runtime.state.turns) || crashRevival !== null;
    // The intentional stop's handover: a marked turn the host's teardown
    // settled — continued, never settled again (`continuesSettledTurn`).
    const settledByTeardown = orphaned && !isLiveOrphan(head);
    if (!orphaned) {
      // A marker that names nothing to continue — its turn ended on its own,
      // or is no longer the latest — is stale: it goes, so it can never
      // continue an old turn later (`markerMatches` below).
      if (marker !== undefined) {
        await writeMarker(runtime, undefined);
      }
      // Threads without an active turn are not resumed eagerly; the first
      // `sendTurn` re-adopts them (lazy recovery, §4.1). One folded here all
      // the same — its head could not be read, or it was already in memory —
      // is owed what `settleOnFirstLoad` does: no live session serves it
      // (`live`, above), so nothing can own what its log still shows running.
      await settleStalePendingTurns(runtime);
      await repairLeftovers(runtime);
      return;
    }

    // Decided before anything is written — every input is a read — because
    // an orphan that is not continued is settled before anything else.
    const closed = runtime.deleted || (await options.isThreadClosed?.(threadId)) === true;
    // With no active turn a marker matches only when it was prepared (a host
    // died between preparing and sending) or names the turn the teardown
    // settled: an unprepared marker that names neither is a stale one, and a
    // crash while a NEW turn's session was starting must not continue the
    // old turn in its place (final review A r1, I1).
    const markerMatches =
      marker !== undefined &&
      (session.activeTurnId === null
        ? marker.prepared === true || settledByTeardown
        : marker.turnId === session.activeTurnId);
    const optIn = (await options.continuationEnabled?.(head.projectPath)) === true;
    const hasCursor = persistedResumeCursor(runtime, head) !== undefined;
    // The turn a continuation continues: the running one, else the marker's
    // (or, for a crash's revival, the thread's latest).
    const turnId = session.activeTurnId ?? marker?.turnId ?? crashRevival?.turnId;
    // Crash-safe resume. A clean stop hands its running turns over: `/stop`
    // marks them first (an unprepared marker naming the turn), and the
    // teardown settles them. An orphan with no such marker — its head still
    // reads running, or a resume was prepared and never finished — is what a
    // host that stopped UNEXPECTEDLY leaves (a crash, an OOM kill, its tmux
    // session killed): `meta.json` is rewritten on every session transition,
    // so the head is the in-flight record. Such a resume is counted — the
    // marker's `crashAttempt` while it is prepared, `crashResumedTurn` while
    // the resumed turn runs — so work that keeps taking the host down is
    // resumed at most MAX_CRASH_RESUME_ATTEMPTS times in a row, never in a
    // loop; and it says so in the chat.
    const handedOver = marker !== undefined && marker.prepared !== true && markerMatches;
    const crashAttempt = handedOver ? null : priorCrashAttempts(head, runtime.state.turns) + 1;
    // A newer turn — the user's message after the one that was running — wins:
    // the older turn is never continued in its place.
    const superseded = typeof turnId === "string" && hasLaterTurn(runtime.state.turns, turnId);
    const eligible =
      !closed &&
      hasCursor &&
      !superseded &&
      (markerMatches ||
        (optIn && session.status === "running" && session.activeTurnId !== null) ||
        (optIn && crashRevival !== null));
    const exhausted = eligible && crashAttempt !== null && crashAttempt > MAX_CRASH_RESUME_ATTEMPTS;
    // Host updates R4: a thread the hosts keep continuing — restart after
    // restart, nobody writing in between — is not continued again.
    const chain = autoContinueChain(head.autoContinues, runtime.state.turns, clock.now().getTime());
    const looping = eligible && !exhausted && loopCapReached(chain);
    const continuable = eligible && !exhausted && !looping;
    // What the restart stopped, read before any repair below closes it: the
    // marker's record of a `/stop`, and what the roster still shows running
    // (a crash, or a teardown whose rows never reached the log) (R2, R3, R5).
    const stopped = mergeStoppedWork(marker?.stoppedWork ?? [], activeTopLevelWork(runtime.state.roster, stopSurvivalOf(runtime)));
    const revival = marker?.revival === true || crashRevival !== null;
    const requestCancelled = marker?.requestCancelled === true || requestPending(runtime.state.pending);

    // §3.4's bounded grace window. A `/turn` commits its message and its
    // pending turn row BEFORE the effect runs, so a host that dies in that
    // window leaves a `pending` turn with an idle head: not "orphaned" by the
    // filter above, but the latest-turn summary reports it forever and the status
    // line shows the thread working with nothing behind it. Its settle is the
    // reconcile's first row when it writes one, and ends this orphan's running
    // turn with the pending one.
    await settleStalePendingTurns(runtime);

    if (settledByTeardown && !looping && !exhausted && (!continuable || typeof turnId !== "string")) {
      // The teardown's rows already said what happened — the turn
      // interrupted, the session stopped — and the thread cannot be continued
      // (its tab closed, its cursor gone): the marker goes, nothing else is
      // written.
      await writeMarker(runtime, undefined);
      await repairLeftovers(runtime);
      return;
    }

    if (!continuable || typeof turnId !== "string") {
      // Archived and deleted threads, threads whose project opted out, and
      // threads with no cursor are settled, never continued (§3.3) — at the
      // time the dead process last wrote (`crashSettleAt`: that line, or the
      // turn's start when a line flushed out of order reads before it), not
      // at this restart. That is honest: the turn ended when its process
      // died, and nothing it did ran past that process's last line; the host
      // notices only now, so what it then writes — the error, and the closing
      // of the work the process left open — carries the clock's time. The
      // settle comes first, so the log's times never go back. A turn whose
      // automatic resumes after unexpected stops ran out says so instead.
      // So does one the loop cap stopped (R4) — even when the teardown had
      // settled its turn already: the user is told why nothing goes on.
      if (exhausted) {
        logger.warn(`agent-host: not resuming ${threadId} again: the agent host stopped unexpectedly ${crashAttempt! - 1} time(s) in a row while it ran`);
      }
      if (looping) {
        logger.warn(`agent-host: not continuing ${threadId} again: it was continued ${chain.length} times in a row after restarts`);
        runtime.autoContinues = undefined;
      }
      await settleAsError(
        runtime,
        exhausted ? CRASH_RESUME_LIMIT_MESSAGE : looping ? AUTO_CONTINUE_LOOP_MESSAGE : CONTINUATION_FAILED_MESSAGE,
        { settledAt: crashSettleAt(runtime) }
      );
      // A parked request's cancellation rides the turn the head said was
      // running, as a Stop's does, though the settle has just cleared it.
      await repairLeftovers(runtime, session.activeTurnId);
      return;
    }

    // What the dead process still had running is closed before its turn is
    // continued — and its legacy agents' launches named: a continuation's
    // process owns none of it, and may relaunch any of them.
    await repairLeftovers(runtime, session.activeTurnId);

    // 1/2. The marker is written AGAIN, with `prepared`, immediately before the
    // continuation is sent: that is what makes recovery survive a host that
    // dies between resuming and sending.
    // Durable first, dispatched second: the marker and the binding's
    // `starting` both reach disk BEFORE any send, so a host that dies between
    // resuming and sending is recovered by the next boot rather than looking
    // like a settled thread (*T3: `serverRuntimeStartup.ts:655-690`*).
    try {
      // An unexpected stop's resume carries its attempt, so a host that dies
      // before the send below counts on from it — and what was stopped, which
      // the repair above has just closed, so its prompt still names it.
      await writeMarker(runtime, {
        turnId,
        prepared: true,
        markedAt: clock.nowIso(),
        ...(crashAttempt !== null ? { crashAttempt } : {}),
        ...(revival ? { revival: true as const } : {}),
        ...stoppedWorkFields(stopped, marker?.moreStoppedWork ?? 0),
        ...(requestCancelled ? { requestCancelled: true as const } : {})
      });
      await upsertBinding(runtime, { status: "starting" });
      await persistSession(runtime, { ...session, status: "starting", activeTurnId: null });
    } catch (error) {
      // A prepare that cannot reach disk must not be followed by a send: the
      // turn would then be running with nothing durable saying so
      // (*T3: `serverRuntimeStartup.ts:684-693`*).
      logger.warn(`agent-host: failed to prepare the continuation of ${threadId}`, error);
      await settleAsError(runtime, CONTINUATION_FAILED_MESSAGE);
      return;
    }

    if (crashAttempt !== null) {
      // The user is told: a turn picked up after a crash is not one they
      // expect, unlike a deploy's handover. Best-effort — a lost note never
      // stops the resume.
      logger.info(`agent-host: resuming ${threadId} after an unexpected stop (attempt ${crashAttempt} of ${MAX_CRASH_RESUME_ATTEMPTS})`);
      await appendActivity(runtime, {
        kind: "runtime.warning",
        tone: "info",
        summary: CRASH_RESUME_SUMMARY,
        detail: (revival ? crashRevivalDetail : crashResumeDetail)(crashAttempt, MAX_CRASH_RESUME_ATTEMPTS),
        turnId,
        payload: { crashResume: { attempt: crashAttempt, maxAttempts: MAX_CRASH_RESUME_ATTEMPTS } }
      }).catch((error: unknown) => {
        logger.warn(`agent-host: could not note the crash resume of ${threadId}`, error);
      });
    }

    // R8: what was cut and what was stopped, named, so the agent relaunches
    // what it still needs (`continuation-prompt.ts`).
    const prompt = continuationPrompt({
      cause: crashAttempt !== null ? "crash" : "restart",
      revival,
      stopped,
      moreStopped: marker?.moreStoppedWork ?? 0,
      requestCancelled
    });
    const promptlessOk = promptlessAllowed({
      stopped,
      ...(revival ? { revival: true as const } : {}),
      ...(marker?.moreStoppedWork !== undefined ? { moreStoppedWork: marker.moreStoppedWork } : {}),
      ...(requestCancelled ? { requestCancelled: true as const } : {})
    });

    // 3. Forked: the loop only prepares the continuation (§3.3). A start that
    // fails for a transient reason is tried again later (R6).
    const sendContinuation = async (retriesDone: number): Promise<void> => {
      try {
        await ensureSession(runtime, { pendingTurnStart: true });
        const adapter = adapterFor(head.adapter);
        // Promptless where the adapter declares it (Codex) and nothing but the
        // turn was cut (R7); otherwise the prompt that says what was.
        const promptless = adapter.capabilities.promptlessTurnContinuation === true && promptlessOk;
        const result = await adapter.sendTurn({
          threadId,
          input: promptless ? "" : prompt,
          attachments: [],
          interactionMode: "default",
          ...(promptless ? { continuation: true } : {})
        });
        await upsertBinding(runtime, {
          status: "running",
          ...(result.resumeCursor !== undefined ? { resumeCursor: result.resumeCursor } : {})
        });
        await persistSession(runtime, {
          ...currentSession(runtime),
          status: "running",
          activeTurnId: result.turnId,
          ...(result.resumeCursor !== undefined ? { resumeCursor: result.resumeCursor } : {})
        });
        // The continuation is the one send that bypasses `sendTurnEffect`, and
        // a turn resumed from a cursor is the case most likely to wedge — arm
        // the §3.1 watchdog for it too, or it has no liveness bound at all.
        watchdogFor(runtime);
        // 4. Clear the marker on success — in the same head write, the
        // crash resume's count moves onto the turn it started, so a host that
        // dies during it counts on (`priorCrashAttempts`).
        runtime.crashResumedTurn =
          crashAttempt !== null ? { turnId: result.turnId, attempt: crashAttempt } : undefined;
        // R4: and the loop cap's count onto it, in the same write.
        runtime.autoContinues = withAutoContinue(chain, { turnId: result.turnId, at: clock.nowIso() });
        await writeMarker(runtime, undefined);
      } catch (error) {
        const retryInMs = hostStopping() ? null : continuationRetryDelay(error, retriesDone);
        if (retryInMs !== null) {
          logger.warn(`agent-host: could not continue ${threadId} after a restart yet; trying again in ${retryInMs} ms`, error);
          await retryContinuationLater(runtime, error, retryInMs, () => sendContinuation(retriesDone + 1));
          return;
        }
        logger.warn(`agent-host: failed to continue ${threadId} after a restart`, error);
        // A continuation that was ATTEMPTED and failed says so; the orphan
        // message above is for a thread that was never eligible (§3.3 step 4).
        await settleAsError(runtime, CONTINUATION_SEND_FAILED_MESSAGE);
      }
    };
    void runEffect(runtime, () => sendContinuation(0));
  };

  /** R6: continuations waiting to try their start again, by thread; cleared at the stop. */
  const continuationRetryTimers = new Map<string, NodeJS.Timeout>();

  /**
   * R6: a continuation whose start failed for a transient reason is tried
   * again after `delayMs`, with a row that says so. Its prepared marker and
   * the session's `starting` stay as they are meanwhile, so a host that stops
   * before the retry leaves the next one the same continuation. The retry is
   * dropped when the thread moved on — a turn started (the user's message: the
   * marker went with it), the session was ended, the thread deleted — or this
   * host began to stop.
   */
  const retryContinuationLater = async (
    runtime: ThreadRuntime,
    error: unknown,
    delayMs: number,
    retry: () => Promise<void>
  ): Promise<void> => {
    await appendActivity(runtime, {
      kind: "runtime.warning",
      tone: "info",
      summary: "Could not continue after the restart yet",
      detail: `The agent did not start (${describeFailure(error)}). Trying again in ${Math.round(delayMs / 1000)} seconds.`,
      turnId: null
    }).catch((appendError: unknown) => {
      logger.warn(`agent-host: could not note the continuation retry of ${runtime.id}`, appendError);
    });
    clearTimeout(continuationRetryTimers.get(runtime.id));
    const timer = setTimeout(() => {
      continuationRetryTimers.delete(runtime.id);
      if (hostStopping() || runtime.deleted || runtime.continueAfterRestart?.prepared !== true) return;
      if (!servesRuntime(runtime)) return;
      void runEffect(runtime, retry);
    }, delayMs);
    timer.unref?.();
    continuationRetryTimers.set(runtime.id, timer);
  };

  /**
   * R6, the user's Stop while a continuation waits to retry its start: the
   * retry goes, and its prepared marker with it (no later host continues it
   * either), and the session stops reading `starting` — nothing runs, and a
   * message continues the chat. False when no continuation was waiting.
   */
  const cancelWaitingContinuation = async (runtime: ThreadRuntime): Promise<boolean> => {
    const timer = continuationRetryTimers.get(runtime.id);
    if (timer === undefined) return false;
    clearTimeout(timer);
    continuationRetryTimers.delete(runtime.id);
    await writeMarker(runtime, undefined);
    await upsertBinding(runtime, { status: "stopped" });
    await persistSession(runtime, { ...currentSession(runtime), status: "stopped", activeTurnId: null });
    await appendActivity(runtime, {
      kind: "runtime.warning",
      tone: "info",
      summary: "Not continued after the restart",
      detail: "Stopped while the agent was waiting to be started again. Send a message to continue.",
      turnId: null
    }).catch((error: unknown) => {
      logger.warn(`agent-host: could not note the cancelled continuation of ${runtime.id}`, error);
    });
    return true;
  };

  // -------------------------------------------------------------------------
  // The drain's view (`GET /health`), and goals §5.7 — a deploy holds a
  // continuing goal between its turns
  // -------------------------------------------------------------------------
  //
  // A code-only deploy's drain waits until no thread has a turn running or
  // background work live. A continuing goal's turns follow each other within
  // milliseconds, so that moment never came while one ran — hours, for a long
  // goal. While the daemon waits on such a drain it renews a LEASE here
  // (`POST /goals/hold`); under it the host pauses each continuing goal
  // between two of its turns — the turn running finishes as it would have, no
  // next one starts — marks it for the next host, and the drain goes ahead.
  // Only while goals are the last thing in the way: a goal never waits long
  // behind other work (GOAL_HOLD_IDLE_MS), and the user's own action on a
  // goal always takes it back.

  /** Threads with a turn running: the drain-restart waits on these (§3.1). */
  const activeTurnThreadIds = (): string[] =>
    [...runtimes.values()]
      .filter((runtime) => currentSession(runtime).activeTurnId !== null)
      .map((runtime) => runtime.id);

  /**
   * Threads with live BACKGROUND work, which the drain waits on too. Both
   * buckets count: an agent fleet ("working") is hours of real work, and a
   * watch loop ("monitoring") loses its output the same way. The registry's
   * own TTL bounds a silent watch loop, so a dev server left running cannot
   * defer a deploy for longer than that window.
   */
  const backgroundWorkThreadIds = (): string[] =>
    [...runtimes.values()]
      .filter((runtime) => liveness.liveness(runtime.id) !== null)
      .map((runtime) => runtime.id);

  /**
   * When the hold lease runs out (epoch ms), or null while no deploy is asking.
   * Each request pushes it to {@link GOAL_HOLD_LEASE_MS} from now, and the
   * daemon renews it on every blocked drain evaluation, whatever blocks it — so
   * one that runs out means the daemon stopped asking: the deploy was
   * withdrawn, or a daemon running this host's own code adopted it, and what
   * is held here is resumed here.
   */
  let goalHoldUntil: number | null = null;
  /** The one timer that notices the lease ran out; re-armed for the rest of a renewed one. */
  let goalHoldTimer: NodeJS.Timeout | null = null;
  /** Threads THIS host paused under the lease — each owed a resume. */
  const goalsHeld = new Set<string>();
  /**
   * Threads the user acted on while the lease ran (the user wins), held at the
   * time or not: not held again before it runs out, then forgotten.
   */
  const goalHoldReleased = new Set<string>();
  /**
   * Since when each held goal has sat idle — its own turn over — while OTHER
   * work keeps the drain waiting (epoch ms). Emptied whenever nothing but goals
   * is in the way; past {@link GOAL_HOLD_IDLE_MS} the goal is let go of.
   */
  const goalHoldIdleSince = new Map<string, number>();

  /**
   * `POST /goals/hold`, the lease's renewal: hold goals only when they are the
   * last thing in the drain's way, and let go of a held one that has sat idle
   * behind other work for too long. Answers every thread held after the
   * request.
   *
   * IN THE WAY is every thread with background work — a hold never ends
   * background work, a held or holdable thread's own included — and every
   * thread with a turn running that is neither held nor holdable: a subagent
   * fleet or a Claude run in another tab, the user's own turn. While anything
   * is, the deploy waits anyway and holding goals would only leave them idle
   * for as long as it runs, so nothing new is held; and because the daemon
   * renews the lease for as long as ANYTHING blocks, a goal held earlier would
   * otherwise stay paused behind work that began after it — for hours. So a
   * held goal whose own turn is over starts an idle clock, and once it has sat
   * idle for {@link GOAL_HOLD_IDLE_MS} this host lets go of it
   * ({@link letGoOfIdleHolds}); it may be held again when goals are once more
   * all that is left. Once nothing is in the way, the clocks are cleared and
   * EVERY holdable goal is held — the one between two of its turns too, which
   * would otherwise start its next turn the moment the others settle.
   *
   * The answer waits for this request's pauses, each on its thread's effect
   * queue and bounded there: the daemon awaits it so a `/stop` never overtakes
   * a hold being applied, and one that gives up first loses nothing — the next
   * renewal answers what landed. It does NOT wait for a release, which may
   * have to start a session again first: a thread being let go of counts as
   * held until its release has run.
   */
  const holdContinuingGoals = async (): Promise<string[]> => {
    // A stop is under way: the handover carries every mark there is, and a
    // pause sent now would race the teardown.
    if (hostStopping()) return [...goalsHeld];
    const now = clock.now().getTime();
    goalHoldUntil = now + GOAL_HOLD_LEASE_MS;
    if (goalHoldTimer === null) armGoalHoldTimer(GOAL_HOLD_LEASE_MS);
    const holdable = new Map<string, { runtime: ThreadRuntime; adapter: AgentAdapter }>();
    for (const runtime of runtimes.values()) {
      const adapter = holdableGoalAdapter(runtime);
      if (adapter !== null) holdable.set(runtime.id, { runtime, adapter });
    }
    const inTheWay = new Set(backgroundWorkThreadIds());
    for (const threadId of activeTurnThreadIds()) {
      if (!goalsHeld.has(threadId) && !holdable.has(threadId)) inTheWay.add(threadId);
    }
    if (inTheWay.size > 0) {
      logger.debug("agent-host: other work keeps the drain waiting; no new goal is held", {
        inTheWay: inTheWay.size,
        threadId: inTheWay.values().next().value
      });
      letGoOfIdleHolds(now);
      return [...goalsHeld];
    }
    goalHoldIdleSince.clear();
    await Promise.all(
      [...holdable.values()].map(({ runtime, adapter }) => holdGoal(runtime, adapter))
    );
    return [...goalsHeld];
  };

  /**
   * While other work is in the way: the idle clock of every held goal. One
   * whose own turn runs has none; one whose turn is over starts one at this
   * renewal, restarted by a turn that came and went since — the user's own
   * message to it; one idle-held for {@link GOAL_HOLD_IDLE_MS} is let go of.
   * A HOST release, through the lease's own ({@link releaseHeldGoal}): only a
   * still-`paused` goal is resumed, both marks go, and nothing bars the thread
   * — it is held again once goals are the last blockers again.
   */
  const letGoOfIdleHolds = (now: number): void => {
    for (const threadId of goalsHeld) {
      const runtime = runtimes.get(threadId);
      if (runtime === undefined) continue;
      if (currentSession(runtime).activeTurnId !== null) {
        goalHoldIdleSince.delete(threadId);
        continue;
      }
      const started = goalHoldIdleSince.get(threadId);
      if (started === undefined) {
        goalHoldIdleSince.set(threadId, now);
        continue;
      }
      const since = Math.max(started, lastTurnSettledAt(runtime) ?? started);
      if (now - since < GOAL_HOLD_IDLE_MS) {
        goalHoldIdleSince.set(threadId, since);
        continue;
      }
      goalHoldIdleSince.delete(threadId);
      logger.info("agent-host: letting go of a goal held idle behind other work", {
        threadId,
        idleMs: now - since
      });
      void runEffect(runtime, () => releaseHeldGoal(runtime, "idle"));
    }
  };

  /**
   * The adapter to pause a thread's goal through, when it can be held: the
   * goal continues ({@link goalContinues} — the grace ignored, as at the
   * handover: a late continuation must not slip through) on a live session,
   * the provider takes goal commands, the thread is not held already, and the
   * user did not act on its goal during this lease. Scope follows: only a
   * provider that continues goals by itself (Codex) holds — a Claude or Grok
   * goal runs inside one turn, which the drain waits for anyway.
   */
  const holdableGoalAdapter = (runtime: ThreadRuntime): AgentAdapter | null => {
    if (runtime.deleted || goalsHeld.has(runtime.id) || goalHoldReleased.has(runtime.id)) {
      return null;
    }
    const head = headOf(runtime);
    const adapter = head === null ? undefined : options.adapters.get(head.adapter);
    if (head === null || adapter?.goalCommand === undefined) return null;
    return goalContinues(runtime, adapter) && sessionIsLive(runtime, head, adapter)
      ? adapter
      : null;
  };

  /**
   * Hold one thread's goal, on its effect queue: behind whatever the thread
   * already owes the provider, and never beside the user's own goal command,
   * Stop or session stop, which run there too. Decided again there — the goal
   * may have ended, the user acted on it, the lease run out or a stop begun
   * while the pause waited its turn.
   *
   * The MARK comes first, in memory and on `meta.json`, and only then the
   * pause (`goalCommand {kind:"pause"}`, no options — the Stop's own, bounded
   * by `AGENT_HOST_DEADLINES.goalPauseMs`): a crash between a pause that landed
   * and a mark written after it would leave a paused goal nobody resumes,
   * while a mark on a goal the pause never reached is harmless — every resume
   * of a held goal skips one that does not read `paused`, and the provider
   * continues an active goal by itself once its session is back. A pause that
   * fails, or that the provider answers in words (no goal left to pause, one
   * already at its budget), clears the mark again and holds nothing: logged,
   * and the next renewal tries again. One that lands is held
   * ({@link completeHold}). The pause stops only the NEXT continuation (goals
   * §3.2): a turn running finishes as it would have.
   */
  const holdGoal = (runtime: ThreadRuntime, adapter: AgentAdapter): Promise<void> =>
    runEffect(runtime, async () => {
      // A retiring host holds without a lease (host updates P2.3 R19): the adopting host resumes it.
      if ((goalHoldUntil === null && !ownership.retiring) || hostStopping() || holdableGoalAdapter(runtime) === null) {
        return;
      }
      runtime.goalHeldForHandover = true;
      await saveHeadNow(runtime);
      let pausing: Promise<GoalCommandResult> | undefined;
      let answer: GoalCommandResult;
      try {
        pausing = adapter.goalCommand!(runtime.id, { kind: "pause" });
        answer = await withDeadline(pausing, {
          timeoutMs: AGENT_HOST_DEADLINES.goalPauseMs,
          label: `goal-hold:${adapter.id}`
        });
      } catch (error) {
        // A stop cut the pause short — its teardown rejects the request — but
        // the request may have reached the provider, and a goal it paused with
        // no mark would never be resumed. So the mark stays for the next host,
        // whose resume asks the provider whether the goal is paused at all,
        // and the thread counts as held: a stop that is aborted leaves it to
        // this host's lease. No row — nobody knows whether it paused.
        if (hostStopping()) {
          goalsHeld.add(runtime.id);
          logger.warn(`agent-host: a stop cut ${runtime.id}'s goal hold short; its mark stays for the next host`, {
            threadId: runtime.id,
            error: describeFailure(error)
          });
          return;
        }
        await unmarkUnheldGoal(runtime);
        logger.warn(`agent-host: could not hold ${runtime.id}'s goal for a deploy; the next renewal retries`, {
          threadId: runtime.id,
          error: describeFailure(error)
        });
        // An expiry is no refusal: the pause may land yet, and a goal it
        // pauses with no mark would never be resumed.
        if (error instanceof DeadlineExceededError && pausing !== undefined) {
          adoptLatePause(runtime, pausing);
        }
        return;
      }
      if (typeof answer.summary === "string" && answer.summary.length > 0) {
        await unmarkUnheldGoal(runtime);
        logger.info("agent-host: the provider paused no goal to hold", {
          threadId: runtime.id,
          answer: answer.summary
        });
        return;
      }
      await completeHold(runtime);
    });

  /**
   * The pause landed: held from here on, whatever changed while the provider
   * answered — a goal paused for a handover and left unmarked would never be
   * resumed by anyone. The mark is on `meta.json` already; one row (with the
   * {@link GOAL_HELD_FOR_UPDATE_KEY} flag) says why the goal stopped.
   */
  const completeHold = async (runtime: ThreadRuntime): Promise<void> => {
    goalsHeld.add(runtime.id);
    goalHoldIdleSince.delete(runtime.id);
    await appendGoalHoldRow(runtime, GOAL_HELD_FOR_UPDATE_SUMMARY);
    // The lease ran out while the provider answered: nobody asks any more,
    // so the release it would have had is owed now.
    if (goalHoldUntil === null) checkGoalHoldLease();
  };

  /** A pause that did not land: the mark set before it asked goes again. */
  const unmarkUnheldGoal = async (runtime: ThreadRuntime): Promise<void> => {
    runtime.goalHeldForHandover = undefined;
    if (!runtime.deleted) await saveHeadNow(runtime);
  };

  /**
   * A pause the hold stopped waiting for (its deadline expired) that lands
   * after all is adopted as a hold, on the thread's effect queue — mark, then
   * held with its row — unless the thread is held already (a renewal paused
   * it again), the user acted on its goal during the lease, or it is gone.
   */
  const adoptLatePause = (runtime: ThreadRuntime, pausing: Promise<GoalCommandResult>): void => {
    // Host updates (P2.3 R19): a retiring host keeps the thread while the pause may land yet.
    latePauses.add(runtime.id);
    void pausing.then(
      (late) => {
        if (typeof late.summary === "string" && late.summary.length > 0) {
          latePauses.delete(runtime.id);
          return;
        }
        latePauses.delete(runtime.id);
        void runEffect(runtime, async () => {
          if (goalsHeld.has(runtime.id) || goalHoldReleased.has(runtime.id) || runtime.deleted) {
            return;
          }
          logger.info("agent-host: a goal hold's late pause landed; the goal is held", {
            threadId: runtime.id
          });
          runtime.goalHeldForHandover = true;
          await saveHeadNow(runtime);
          await completeHold(runtime);
        });
      },
      () => {
        latePauses.delete(runtime.id);
      }
    );
  };

  /** Threads whose goal pause outlived its deadline and may land yet (`adoptLatePause`). */
  const latePauses = new Set<string>();

  const armGoalHoldTimer = (ms: number): void => {
    if (goalHoldTimer !== null) clearTimeout(goalHoldTimer);
    goalHoldTimer = setTimeout(
      () => {
        goalHoldTimer = null;
        checkGoalHoldLease();
      },
      Math.max(0, ms)
    ).unref();
  };

  /**
   * The lease's clock: a lease renewed since the timer was set is waited out
   * for its remainder; one that ran out ends — this lease's releases and idle
   * clocks are forgotten — and every held goal is released. Nothing at all
   * while a stop is under way: the handover carries every mark, and a resume
   * sent now would start a turn the teardown kills; a stop that is aborted
   * checks again (`clearContinuationMarkers`).
   */
  const checkGoalHoldLease = (): void => {
    // Retiring (host updates P2.3 R19): a held goal goes to the adopting host with its mark.
    if (hostStopping() || ownership.retiring) return;
    if (goalHoldUntil !== null) {
      const remaining = goalHoldUntil - clock.now().getTime();
      if (remaining > 0) {
        armGoalHoldTimer(remaining);
        return;
      }
      goalHoldUntil = null;
      goalHoldReleased.clear();
      goalHoldIdleSince.clear();
    }
    for (const threadId of goalsHeld) {
      const runtime = runtimes.get(threadId);
      if (runtime === undefined) {
        goalsHeld.delete(threadId);
        continue;
      }
      void runEffect(runtime, () => releaseHeldGoal(runtime, "lease"));
    }
  };

  /**
   * This host lets go of one held goal — the lease ran out with the host
   * still up, or the goal sat idle behind other work for
   * {@link GOAL_HOLD_IDLE_MS} — and resumes it ({@link resumeHeldSession}),
   * then clears both of its marks, in memory and on `meta.json`. A resume
   * that does not happen is said on the timeline and the marks go anyway: the
   * goal stays paused for the user.
   *
   * On the thread's effect queue, and skipped when the user took the goal back
   * first, when a new lease began before a LEASE release ran (it stays held
   * under that one — no pointless resume-then-pause; an idle release is let go
   * of under the lease it ran in), and while a stop is under way (the handover
   * carries the mark). A stop that begins while the provider answers keeps the
   * mark too: the goal may be going again, but the session is the one the stop
   * kills, and the next host owes it back.
   */
  const releaseHeldGoal = async (runtime: ThreadRuntime, why: "lease" | "idle"): Promise<void> => {
    if (!goalsHeld.has(runtime.id) || hostStopping()) return;
    if (why === "lease" && goalHoldUntil !== null) return;
    goalsHeld.delete(runtime.id);
    goalHoldIdleSince.delete(runtime.id);
    await resumeHeldSession(runtime);
    if (hostStopping()) {
      goalsHeld.add(runtime.id);
      return;
    }
    runtime.goalHeldForHandover = undefined;
    if (!runtime.deleted) {
      await saveHeadNow(runtime);
    }
  };

  /**
   * A release's resume: the held session first, as a `/goal` command ensures
   * it — a provider that died while the goal was held is started again from
   * its cursor — then the goal ({@link resumeHeldGoal}). Only for a goal that
   * may still go on ({@link heldGoalMayGoOn}): nothing is started for one
   * that ended meanwhile. Never while a stop is under way: a session this
   * starts then is stopped again (it would outlive `stopAll`), and the caller
   * keeps the mark. A session that cannot be brought back is the resume's
   * failure, said on the timeline.
   */
  const resumeHeldSession = async (runtime: ThreadRuntime): Promise<void> => {
    const head = headOf(runtime);
    const adapter = head === null ? undefined : options.adapters.get(head.adapter);
    if (head !== null && heldGoalMayGoOn(runtime)) {
      const wasLive = adapter?.hasSession(runtime.id) === true;
      try {
        await ensureSession(runtime);
      } catch (error) {
        if (hostStopping()) return;
        logger.warn(`agent-host: could not bring back ${runtime.id}'s session to resume its held goal`, error);
        await appendGoalResumeFailed(runtime);
        return;
      }
      if (hostStopping()) {
        if (!wasLive) await stopResumedSession(runtime);
        return;
      }
    }
    await resumeHeldGoal(runtime, adapter);
  };

  /** See {@link Orchestrator.resumeGoalSessionsAfterHandover}. */
  const resumeGoalSessionsAfterHandover = async (
    threadIds: readonly string[]
  ): Promise<string[]> => {
    const taken: string[] = [];
    for (const threadId of new Set(threadIds)) {
      if (hostStopping()) break;
      // Off `meta.json` first, as the reconcile decides: an unknown or unsafe
      // id is never folded, let alone given a runtime.
      const persisted = await store.loadHead(threadId, { seedRuntime: false }).catch(() => null);
      if (persisted === null) continue;
      let runtime: ThreadRuntime;
      try {
        runtime = await loadRuntime(threadId);
      } catch (error) {
        logger.warn(`agent-host: could not load ${threadId} to resume its goal session`, error);
        continue;
      }
      if (runtime.deleted) continue;
      // On the effect queue, so the mark lands between the thread's own
      // effects; `resumeGoalSession` clears it — on success, on failure, for
      // a closed tab — exactly as it clears a handover's.
      await runEffect(runtime, async () => {
        if (runtime.deleted) return;
        runtime.resumeGoalAfterRestart = true;
        await saveHeadNow(runtime);
      });
      if (runtime.deleted) continue;
      goalResumePending.add(threadId);
      taken.push(threadId);
    }
    if (taken.length > 0) {
      logger.info("agent-host: resuming Codex goal sessions a legacy handover stopped", {
        threads: taken.length
      });
    }
    // After the gate, a macrotask later — and a no-op before it, the gate
    // starting them then.
    startGoalResumes();
    return taken;
  };

  /**
   * Goals §5.7, the user wins: the user's own action on a thread's goal — a
   * host `/goal` command, a Stop, a session stop, deleting the thread — takes
   * a hold back, and NOTHING is resumed: the action then runs exactly as it
   * would have. While a lease runs, the thread is not held again before it
   * runs out, held at the time or not: a hold queued behind the action decided
   * on a fold that has not heard of it yet (a pause's own update trails its
   * reply), and must not undo it. The continuing a host resume stood in for
   * ends with it too ({@link goalJustResumed}). A pending mark a previous host
   * handed over goes the same way, so the boot's resume cannot set going a
   * goal the user has just paused.
   *
   * Called from that action's own effect, on the thread's effect queue — the
   * queue every hold's pause takes — so a hold is either fully in place or
   * not begun. Answers whether a mark was cleared; the caller writes the
   * head, once.
   */
  const releaseGoalHoldForUser = (runtime: ThreadRuntime): boolean => {
    if (goalHoldUntil !== null) goalHoldReleased.add(runtime.id);
    runtime.goalResumedAt = null;
    goalHoldIdleSince.delete(runtime.id);
    const held = goalsHeld.delete(runtime.id) || runtime.goalHeldForHandover === true;
    if (!held) return false;
    runtime.goalHeldForHandover = undefined;
    logger.info("agent-host: the user took back a goal held for a deploy; nothing is resumed", {
      threadId: runtime.id
    });
    return true;
  };

  // -------------------------------------------------------------------------
  // Host updates (spec 2026-11-01 P2.3): retire, release, adopt — `ownership.ts`, `retire.ts`
  // -------------------------------------------------------------------------

  /** What keeps a thread on a retiring host (R18): see `RetireLiveWork`. */
  const retireLiveWork = (threadId: string): RetireLiveWork | null => {
    if (loadingRuntimes.has(threadId) || ownership.inFlight(threadId) > 0) return "busy";
    // A continuation waiting to try its start again (R6) is a turn on its way.
    if (continuationRetryTimers.has(threadId)) return "turn";
    // A goal pause that outlived its deadline may land yet: its mark must be written here.
    if (latePauses.has(threadId)) return "goal";
    const runtime = runtimes.get(threadId);
    const head = runtime === undefined ? null : headOf(runtime);
    if (runtime === undefined || head === null || runtime.deleted) return null;
    const session = currentSession(runtime);
    if (
      turnIsActive(runtime) ||
      session.status === "starting" ||
      session.status === "running" ||
      runtime.compacting ||
      runtime.queuedTurns.length > 0 ||
      runtime.historyBuffer !== null ||
      // An approval or a question waits for the user (`continuation-policy.ts`, R5).
      requestPending(runtime.state.pending)
    ) {
      return "turn";
    }
    // The live work `/health` and the stop's revival read (`liveWorkOf`): the liveness registry's.
    if (liveness.liveTasks(threadId).length > 0) return "background";
    if (runtime.pendingWake !== undefined) return "wake";
    // A goal held for the handover (its mark on the head) goes with the thread: the adopting
    // host's reconcile resumes it (goals §5.7). One still continuing is held first.
    if (runtime.goalHeldForHandover !== true && goalContinuingNow(runtime, head, options.adapters.get(head.adapter))) {
      return "goal";
    }
    return null;
  };

  /** When a retirement last asked each thread's goal to hold (epoch ms): a refused hold is asked again only this much later. */
  const retireHoldAskedAt = new Map<string, number>();

  const holdGoalForRetire = (threadId: string): void => {
    const runtime = runtimes.get(threadId);
    const adapter = runtime === undefined ? null : holdableGoalAdapter(runtime);
    if (runtime === undefined || adapter === null) return;
    const now = clock.now().getTime();
    const asked = retireHoldAskedAt.get(threadId);
    if (asked !== undefined && now - asked < RETIRE_RELEASE_BACKSTOP_MS) return;
    retireHoldAskedAt.set(threadId, now);
    void holdGoal(runtime, adapter);
  };

  /**
   * R19's release of one owned thread, on its effect queue behind everything it owes the provider:
   * its live work checked once more, then its provider session closed as a restart closes it
   * (cursor kept, its agent's work untouched — there is none), its session written `stopped`, its
   * head (with any handover mark) and every queued write flushed — all while the thread is still
   * owned — and only then dropped from memory. False when live work came back meanwhile.
   */
  const releaseThread = async (threadId: string): Promise<boolean> => {
    await loadingRuntimes.get(threadId)?.catch(() => undefined);
    bootSettlePending.delete(threadId);
    goalResumePending.delete(threadId);
    const runtime = runtimes.get(threadId);
    if (runtime === undefined) return true;
    await runtime.commands.drain();
    return runtime.effects.run(async () => {
      if (retireLiveWork(threadId) !== null) return false;
      const head = headOf(runtime);
      const adapter = head === null ? undefined : options.adapters.get(head.adapter);
      runtime.watchdog?.stop();
      runtime.watchdog = null;
      const hadSession = adapter?.hasSession(threadId) === true;
      if (hadSession) {
        try {
          await adapter!.stopSession(threadId);
        } catch (error) {
          // I4: a session that may still run is never handed over — the thread stays, and is
          // looked at again at its next event or the backstop.
          logger.warn(`agent-host: could not close ${threadId}'s provider session; it stays on this host`, error);
          return false;
        }
      }
      runtime.bound = null;
      releaseProviderThreads(threadId);
      if (head !== null && !runtime.deleted) {
        if (hadSession) {
          await upsertBinding(runtime, { status: "stopped" });
          await persistSession(runtime, { ...currentSession(runtime), status: "stopped", activeTurnId: null });
        }
        await saveHeadNow(runtime);
      }
      await ingestion.flushThread(threadId).catch(() => undefined);
      await runtime.captures.drain();
      await runtime.commands.drain();
      await store.drain();
      const wakeTimer = pendingWakeTimers.get(threadId);
      if (wakeTimer !== undefined) clearTimeout(wakeTimer);
      pendingWakeTimers.delete(threadId);
      clearTimeout(continuationRetryTimers.get(threadId));
      continuationRetryTimers.delete(threadId);
      goalsHeld.delete(threadId);
      goalHoldIdleSince.delete(threadId);
      goalHoldReleased.delete(threadId);
      retireHoldAskedAt.delete(threadId);
      liveUsageLimits.delete(threadId);
      runtime.subscribers.clear();
      await ingestion.forget(threadId).catch(() => undefined);
      runtimes.delete(threadId);
      releasedWhileRetiring.add(threadId);
      return true;
    });
  };

  /** Threads this retirement released, which an `/unretire` brings back in through the reconcile. */
  const releasedWhileRetiring = new Set<string>();

  const retirement = createRetirement({
    ownership,
    logger,
    loadedThreadIds: () => [...new Set([...runtimes.keys(), ...loadingRuntimes.keys()])],
    liveWork: retireLiveWork,
    holdGoal: holdGoalForRetire,
    release: releaseThread,
    onReleased: (threadId) => {
      try {
        options.onThreadReleased?.(threadId);
      } catch (error) {
        logger.warn("agent-host: a thread-released listener failed", error);
      }
    }
  });

  const liveSessionThreadIds = (): Set<string> => {
    const live = new Set<string>();
    for (const adapter of options.adapters.values()) {
      for (const session of adapter.listSessions()) live.add(session.threadId);
    }
    return live;
  };

  /** R17's last step, never awaited: the index brought up to the adopted thread's log from its cursor. */
  const catchUpAdoptedIndex = async (threadId: string): Promise<void> => {
    const index = options.index;
    if (index === undefined) return;
    try {
      const head = await store.loadHead(threadId, { seedRuntime: false });
      if (head === null) {
        // Gone while another host held it (deleted there): its rows are a cache of nothing.
        index.deleteThread(threadId);
        return;
      }
      await index.catchUp({
        threadId,
        projectPath: head.projectPath,
        title: head.title,
        logSeq: await store.lastSeq(threadId),
        read: (cursor) => store.readEventsFrom(threadId, cursor)
      });
    } catch (error) {
      logger.warn(`agent-host: the thread index could not catch up the adopted ${threadId}`, error);
    }
  };

  const adoptions = new Map<string, Promise<boolean>>();
  /** Adoptions' index catch-ups in flight: the test drain waits on them, a stop never does. */
  const indexCatchUps = new Set<Promise<void>>();

  const adoptThread = (threadId: string): Promise<boolean> =>
    whenReady(async () => {
      const running = adoptions.get(threadId);
      if (running !== undefined) {
        await running.catch(() => undefined);
        return false;
      }
      // A thread whose directory is gone (deleted on the host that held it) is answered 404, which
      // the daemon reads as "gone"; its index rows are a cache of nothing.
      if (!(await store.listThreads()).includes(threadId)) {
        ownership.adopt(threadId)?.();
        options.index?.deleteThread(threadId);
        throw threadNotFound(threadId);
      }
      // Off the foreign set first (throws HOST_RETIRING on a retiring host): the reconcile below
      // loads and writes the thread, which only an owner may. Requests for it wait meanwhile. It
      // answers once the thread is servable: a continuation the reconcile starts runs on.
      const finish = ownership.adopt(threadId);
      if (finish === null) return false;
      const run = (async () => {
        try {
          // A command the old host accepted and the daemon retries here answers its receipt.
          await store.refreshReceipts?.().catch((error: unknown) => {
            logger.warn("agent-host: could not read the receipts another host wrote", error);
          });
          // Nothing the previous owner left running for it may run beside the session resumed here.
          await options.stopForeignProviderProcesses?.(threadId);
          // Exactly the boot's per-thread reconcile: an orphan settled or continued, a marker or a
          // revival applied, a pending wake delivered, a held goal queued for its resume.
          await reconcileThread(threadId, liveSessionThreadIds());
        } catch (error) {
          logger.warn(`agent-host: the reconcile of the adopted ${threadId} failed`, error);
        } finally {
          finish();
        }
        startGoalResumes();
        const catchUp = catchUpAdoptedIndex(threadId);
        indexCatchUps.add(catchUp);
        void catchUp.finally(() => indexCatchUps.delete(catchUp));
        logger.info("agent-host: adopted a thread from another host", { threadId });
        return true;
      })();
      adoptions.set(threadId, run);
      try {
        return await run;
      } finally {
        adoptions.delete(threadId);
      }
    });

  const retire = (): Promise<string[]> =>
    whenReady(async () => {
      // What the boot left owed (`bootSettlePending`, `goalResumePending`) stays: a foreign thread
      // is never loaded nor resumed here, and an unretire owes it again.
      return await retirement.retire();
    });

  const unretire = (): Promise<string[]> =>
    whenReady(async () => {
      const kept = ownership.ownedThreadIds() ?? [];
      retirement.unretire();
      const taken = [...releasedWhileRetiring];
      releasedWhileRetiring.clear();
      // Each released thread comes back as a thread from a stopped host does: a handover mark its
      // release left (a held goal) is acted on again.
      const live = liveSessionThreadIds();
      for (const threadId of taken) {
        try {
          await reconcileThread(threadId, live);
        } catch (error) {
          logger.warn(`agent-host: the reconcile of ${threadId} after an unretire failed`, error);
        }
      }
      startGoalResumes();
      // Holds a retirement made with no lease behind them are let go of here (goals §5.7).
      checkGoalHoldLease();
      return [...new Set([...kept, ...taken])].sort();
    });

  // -------------------------------------------------------------------------
  // Lifecycle
  // -------------------------------------------------------------------------

  const drain = async (final = false): Promise<void> => {
    await retirement.drain();
    if (!final) await Promise.allSettled([...indexCatchUps]);
    await goalResumes;
    for (const runtime of [...runtimes.values()]) {
      await runtime.commands.drain();
      await runtime.effects.drain();
      await runtime.captures.drain();
      await runtime.commands.drain();
    }
    // The teardown's drain is final: ingestion also releases what it held back.
    await ingestion.drain(final ? { final: true } : undefined);
    await store.drain();
    for (const runtime of [...runtimes.values()]) {
      await runtime.captures.drain();
      await runtime.commands.drain();
    }
    // Host updates (P2.3 R19): what settled just now may owe a release (never at the teardown).
    if (!final) await retirement.settle();
  };

  let stopping: Promise<void> | null = null;
  const stop = (): Promise<void> => {
    // A second caller awaits the first rather than returning to a half-stopped
    // host.
    stopping ??= runStop();
    return stopping;
  };

  const runStop = async (): Promise<void> => {
    stopped = true;
    retirement.stop();
    // Goals §5.7: a held goal is the next host's to resume — its mark is on
    // the head, which the saves below rewrite with it — never this host's.
    if (goalHoldTimer !== null) {
      clearTimeout(goalHoldTimer);
      goalHoldTimer = null;
    }
    for (const runtime of runtimes.values()) {
      runtime.watchdog?.stop();
    }
    // A pending wake's mark stays on the head for the next host; only this
    // host's expiry clocks go.
    for (const timer of pendingWakeTimers.values()) clearTimeout(timer);
    pendingWakeTimers.clear();
    // Likewise a continuation waiting to retry (R6): its prepared marker is the next host's.
    for (const timer of continuationRetryTimers.values()) clearTimeout(timer);
    continuationRetryTimers.clear();
    await drain(true);
    for (const runtime of runtimes.values()) {
      await noteWorkTheTeardownStopped(runtime);
    }
    await drain(true);
    for (const runtime of runtimes.values()) {
      await saveHeadNow(runtime);
    }
  };

  return {
    ready: gate.promise,
    openGate,
    failGate,
    whenReady,
    createThread,
    forkThread,
    updateThread,
    setIdentity,
    appendNotice,
    deleteThread,
    command,
    readThread,
    agentRowsFrame,
    readThreadHead,
    readHistory,
    searchThreads,
    readPrompts,
    readPromptText,
    readCatalog,
    readItem,
    mcpAppRequest,
    readToolOutput,
    readToolOutputWindow,
    readTurnDiff,
    summary,
    subscribe,
    threadContext,
    launchConfig,
    launchConfigForCwd,
    profileLeases,
    placeholderCheckpoint,
    onAccountEvent,
    adapterForThread,
    providers: () => snapshots.all(),
    providersChangeCount: () => snapshots.changeCount?.() ?? 0,
    refreshProvider: async (adapterId, input) => {
      if (snapshots.refreshDetailed) {
        const { snapshot, changed } = await snapshots.refreshDetailed(adapterId, input);
        return { provider: snapshot, changed };
      }
      // An identical configuration short-circuits to the cached value, so a
      // registry without the detailed call reports "changed" by identity.
      const before = snapshots.get(adapterId);
      const provider = await snapshots.refresh(adapterId, input);
      return { provider, changed: before !== provider };
    },
    liveThreadIds: () => {
      const live = new Set<string>();
      for (const adapter of options.adapters.values()) {
        for (const session of adapter.listSessions()) {
          live.add(session.threadId);
        }
      }
      return [...live];
    },
    activeTurnThreadIds,
    backgroundWorkThreadIds,
    pendingWakes,
    backgroundTasks,
    beginTeardown: () => {
      teardownStartedAt ??= clock.nowIso();
    },
    holdContinuingGoals,
    resumeGoalSessionsAfterHandover,
    recycleIdleOpenCodeServers: async (input) =>
      (await options.adapters.get("opencode")?.recycleIdleServers?.(input)) ?? { recycled: 0, deferred: 0 },
    noteSessionToolsWarning: (threadId, detail) => {
      const runtime = runtimes.get(threadId);
      if (!runtime || !runtime.state.head) return;
      // The activity tones have no "warning": `error` is the one a user does not scroll past.
      void appendActivity(runtime, { kind: "runtime.warning", tone: "error", summary: "MCP server denial degraded", detail }).catch((error: unknown) =>
        logger.warn("agent-host: could not record a session-tools warning", error)
      );
    },
    retire,
    unretire,
    adoptThread,
    ownedThreadIds: () => ownership.ownedThreadIds(),
    isRetiring: () => ownership.retiring,
    enterThread: (threadId, enterOptions) => ownership.enter(threadId, enterOptions),
    markThreadsForContinuation,
    clearContinuationMarkers,
    reconcile,
    consume,
    drain: () => drain(),
    stop,
    // The sink `createIngestion({sink})` is wired to in `main.ts`.
    ingestionSink
  };
}

/**
 * §3.3's orphan predicate: a turn was in flight, or a continuation was
 * prepared and never sent — or an intentional stop marked a running turn that
 * the host's own teardown then settled ({@link continuesSettledTurn}). One
 * expression for both of its readers — the boot decision off `meta.json` (A1)
 * and the full path off the folded state — so the two never disagree in the
 * direction that drops a turn: the boot decision cannot see the turns, so it
 * folds every head a marker could make an orphan, and the full path decides.
 */
function isOrphanedHead(head: ThreadHead, turns?: readonly Turn[]): boolean {
  return isLiveOrphan(head) || continuesSettledTurn(head, turns);
}

/**
 * Crash-safe resume (§3.3): how many automatic resumes after unexpected stops
 * this orphan's work has had in a row — the prepared marker's `crashAttempt`
 * when a host died while it resumed, `crashResumedTurn` when it died during
 * the resumed turn (only while that turn is still the running one). Zero for
 * work no host resumed yet: a deploy's continuation that was cut short starts
 * the count.
 */
function priorCrashAttempts(head: ThreadHead, turns: readonly Turn[] | undefined): number {
  const marker = head.continueAfterRestart;
  const fromMarker = marker?.prepared === true ? (marker.crashAttempt ?? 0) : 0;
  const resumed = head.crashResumedTurn;
  // Host updates R3: with no turn running, the resumed turn counts on while it
  // is still the latest — it ended with the subagents it started still at work
  // (the record outlives such a turn), and the host died under them again.
  const counted =
    resumed !== undefined &&
    (resumed.turnId === head.session.activeTurnId ||
      (head.session.activeTurnId === null && turns?.at(-1)?.turnId === resumed.turnId));
  const fromTurn = resumed !== undefined && counted ? resumed.attempt : 0;
  return Math.max(fromMarker, fromTurn);
}

/**
 * Whether the thread has a turn after `turnId` — one the user asked for after
 * it, even one only requested. Positional, as the latest-turn summary reads
 * turns; false for a turn the fold does not list.
 */
function hasLaterTurn(turns: readonly Turn[] | undefined, turnId: string): boolean {
  const list = turns ?? [];
  for (let index = list.length - 1; index >= 0; index -= 1) {
    if (list[index]!.turnId === turnId) return index < list.length - 1;
  }
  return false;
}

/** A turn was in flight, or a continuation was prepared and never sent. */
function isLiveOrphan(head: ThreadHead): boolean {
  const session = head.session;
  return (
    session.status === "starting" ||
    session.status === "running" ||
    session.activeTurnId !== null ||
    (session.status === "ready" && head.continueAfterRestart?.prepared === true)
  );
}

/**
 * The intentional stop's handover, after the host's teardown wrote what it
 * did (§3.3): `/stop` marked a running turn (`{turnId}`, not yet prepared),
 * and the teardown — which waits for every adapter's rows since the Grok fix
 * wave — settled that turn `interrupted` and the session `stopped`. The head
 * then reads settled, and without this the next host left the turn
 * interrupted and the marker on the head for good (final review A r1, I1).
 * The marked turn must still be the thread's LATEST turn (positional, as
 * the latest-turn summary reads it — a newer turn, even one only requested, means
 * the user moved on) and settled `interrupted`: a turn that ended on its own
 * between the mark and the teardown is not continued. And the marker must be
 * STAMPED (`markedAt`, on every marker this code writes): an older host could
 * leave one on a turn its own teardown settled — Claude's and OpenCode's
 * teardown rows always reached its log, and its reconcile never folded such a
 * head — where it stuck, however old. An unstamped marker keeps the rule it
 * was written under (continued only while the head reads running) and is
 * cleared here, never continued (final review A r2, M1). `turns` undefined is
 * the boot decision's read of `meta.json` alone, which cannot tell: every
 * unprepared marker on a settled head is a candidate, folded once and then
 * continued or cleared.
 */
function continuesSettledTurn(head: ThreadHead, turns: readonly Turn[] | undefined): boolean {
  const marker = head.continueAfterRestart;
  if (marker === undefined || marker.prepared === true || isLiveOrphan(head)) {
    return false;
  }
  if (turns === undefined) {
    return true;
  }
  const latest = turns[turns.length - 1];
  return (
    marker.markedAt !== undefined &&
    latest !== undefined &&
    latest.turnId === marker.turnId &&
    // Host updates R2b: a revival names the turn that had ENDED when the stop
    // killed its subagents — still the latest, so nothing came after it.
    (latest.state === "interrupted" || marker.revival === true)
  );
}

/**
 * `ThreadRuntime.revertedTo` and `titleManual` as the log leaves them, advanced
 * over `events` — the one derivation a cold fold, a snapshot's tail and every
 * `commit` share, so a reload from `state.json` + tail equals a reload from the
 * whole log.
 *
 * `revertedTo` is the target of the last `thread.reverted`, unless a turn
 * started after it — the rule the live path applies on `turn.started`, read
 * off the `thread.session-set` that names a running turn. Without the second
 * half a host restart would re-arm a guard the running host had already
 * lifted, and drop the next capture of a turn that is not a truncated one at
 * all.
 *
 * `titleManual` is set by a `thread.meta-updated` that carries a title AND a
 * `commandId` — the user's own rename (§5.1); a provider retitle is appended
 * with `commandId: null`.
 */
function advanceLogDerived(from: LogDerived, events: readonly DomainEvent[]): LogDerived {
  let { revertedTo, titleManual } = from;
  for (const event of events) {
    if (event.type === "thread.reverted") {
      revertedTo = event.payload.turnCount;
    } else if (
      revertedTo !== null &&
      event.type === "thread.session-set" &&
      event.payload.session.status === "running" &&
      event.payload.session.activeTurnId !== null
    ) {
      revertedTo = null;
    } else if (
      !titleManual &&
      event.type === "thread.meta-updated" &&
      event.payload.title !== undefined &&
      event.commandId !== null
    ) {
      titleManual = true;
    }
  }
  return revertedTo === from.revertedTo && titleManual === from.titleManual
    ? from
    : { revertedTo, titleManual };
}

/**
 * A fold snapshot's `extras`, validated field-wise (it is read from disk):
 * null unless both derivations are present and well-formed, in which case the
 * snapshot is not used at all rather than half-trusted.
 */
function parseLogDerived(extras: unknown): LogDerived | null {
  if (extras === null || typeof extras !== "object" || Array.isArray(extras)) {
    return null;
  }
  const record = extras as Record<string, unknown>;
  const { revertedTo, titleManual } = record;
  if (typeof titleManual !== "boolean") {
    return null;
  }
  if (
    revertedTo !== null &&
    !(typeof revertedTo === "number" && Number.isSafeInteger(revertedTo) && revertedTo >= 0)
  ) {
    return null;
  }
  return { revertedTo, titleManual };
}

/**
 * §5.6's read-time projection of a timeline, shared by the snapshot and a
 * history page: a superseded `tool.updated` and a stale
 * `context-window.updated` are dropped, and every activity payload is slimmed
 * on its way to the wire. `GET …/items/:itemId` stays unslimmed.
 */
function slimItemsForRead(items: readonly ThreadItem[]): ThreadItem[] {
  const kept = new Set(
    projectSnapshotActivities(
      items.filter((item): item is ThreadActivityItem => item.kind === "activity")
    ).map((activity) => activity.id)
  );
  return items
    .filter((item) => item.kind !== "activity" || kept.has(item.id))
    .map((item) => {
      if (item.kind !== "activity") return item;
      const slimmed = slimActivityPayload(item.payload);
      return slimmed === item.payload ? item : { ...item, payload: slimmed };
    });
}

/**
 * Activities per history block (design 2026-09-23, C, "History page") — below
 * the fold's 500-row window, so folding a block never evicts one of its rows.
 */
const HISTORY_PAGE_ACTIVITIES = 400;

/** Where a history block ends (`historyBlockEnd`): the first line it does not hold. */
interface BlockEnd {
  seq: number;
  byteOffset: number;
}

/** Where the retained window begins (`windowBoundary`). */
interface WindowBoundary extends BlockEnd {
  /**
   * Whether a cursor may name it. False past a revert (`pastLatestRevert`):
   * it may be the index's end, where no line is yet, and a line a cursor names
   * that the index no longer positions ends a block before the cut. A client
   * given no cursor asks without one, and the host places the boundary again.
   */
  named: boolean;
}

/** One planned history block (`planHistoryBlock`). */
interface HistoryBlock {
  fromByte: number;
  toByte: number;
  /** The seq of the line at `fromByte`; 0 for a block from the log's first byte. */
  startSeq: number;
  /** The seq of the line at `toByte`: the first line the block does not hold. */
  endSeq: number;
  /** The turns whose ranges meet the block, in ordinal order. */
  turns: IndexedTurn[];
  /** The first turn's opening seq: what lies before it is the thread's preamble, not a revert's cut. */
  firstTurnSeq: number | null;
  beforeCursor: string | null;
}

/**
 * The activity the retained window begins at — where the history below it
 * starts — as the index positions it; null when the index knows none.
 *
 * Not simply the oldest activity the fold holds: retention keeps a few rows
 * out of age order (an agent's launch and end, a compaction marker, an open
 * question, the opening row of work still running), and it evicts per class —
 * the parent timeline's 500 rows, each agent's own 200, 2 000 across agents.
 * An anchor kept from the first turn would put the boundary there, and every
 * block would start below it while the rows evicted after it were never
 * served; a fleet whose agents lost their early rows while the parent's few
 * rows survived would read as having nothing older at all. So each FULL
 * class's window is found where retention would find it — its last `limit`
 * rows — and the boundary is the newest of their first rows: everything
 * evicted lies below it.
 *
 * Only once the fold has evicted an activity at all (`state.evicted`). Under
 * batch retention (design 2026-09-23 fold performance) a class grows to its
 * limit + slack before a trim, so "at least `limit` rows" no longer means
 * "lost rows": a thread holding 501–550 parent rows that never trimmed would
 * report older history and serve a first page the window already shows.
 * After a trim the positional windows stay right, just conservative: a class
 * holding up to its slack past its limit puts its boundary at or after the
 * true cut, so the first page may repeat that many of the window's oldest
 * rows, which the client renders once. With nothing evicted, the oldest
 * activity the index knows is the boundary.
 *
 * A rewind breaks both rules, so once a thread has been rewound and retention
 * has dropped an activity, the boundary never lies before the first line past
 * the latest revert (`pastLatestRevert`). A revert shrinks the classes whose
 * rows it removed below their limits, and a class that is no longer full has
 * no window here, though the rows it evicted before the revert are still gone:
 * the oldest activity left may be a row kept out of age order, an agent's
 * launch, with every row the class lost after it. And a class whose window
 * lies wholly in a revert's cut — a kept turn's late rows, which the revert
 * dropped from the index — cannot be positioned at all. Every row either case
 * hides was written before the latest revert (a class that trims after it is
 * full again), and every page folds the late rows of a cut, so a boundary
 * past that revert leaves none of them out; the first page may repeat what
 * the window holds of the kept turns, rendered once. Such a boundary may be
 * the end of the index, where no line is yet, so no cursor names it (`named`).
 */
function windowBoundary(
  state: ThreadFoldState,
  index: ThreadIndex,
  threadId: string
): WindowBoundary | null {
  const activities = state.activities ?? [];
  const parentRows: ThreadActivityItem[] = [];
  const agentRows: ThreadActivityItem[] = [];
  const rowsByAgent = new Map<string, ThreadActivityItem[]>();
  for (const activity of activities) {
    const owner =
      typeof activity.agentId === "string" && activity.agentId.length > 0 ? activity.agentId : null;
    if (owner === null) {
      parentRows.push(activity);
      continue;
    }
    agentRows.push(activity);
    const rows = rowsByAgent.get(owner);
    if (rows) rows.push(activity);
    else rowsByAgent.set(owner, [activity]);
  }
  const windows: ThreadActivityItem[][] = [];
  const addWindow = (rows: readonly ThreadActivityItem[], limit: number): void => {
    if (rows.length >= limit) windows.push(rows.slice(rows.length - limit));
  };
  if (state.evicted?.activities === true) {
    addWindow(parentRows, ACTIVITY_RETENTION_LIMIT);
    for (const rows of rowsByAgent.values()) {
      addWindow(rows, AGENT_ACTIVITY_RETENTION_LIMIT);
    }
    // The ceiling across every agent keeps the newest rows by time — compared
    // as plain strings, exactly as the fold's trim orders them.
    addWindow(
      [...agentRows].sort((left, right) =>
        left.createdAt < right.createdAt ? -1 : left.createdAt > right.createdAt ? 1 : 0
      ),
      AGENT_ACTIVITY_TOTAL_LIMIT
    );
  }

  const firstKnown = (rows: readonly ThreadActivityItem[]): IndexedItemPosition | null => {
    for (const activity of rows) {
      const position = index.itemPosition(threadId, activity.id);
      if (position !== null) return position;
    }
    return null;
  };
  let boundary: IndexedItemPosition | null = null;
  if (windows.length === 0) {
    boundary = firstKnown(activities);
  }
  for (const window of windows) {
    const position = firstKnown(window);
    if (position !== null && (boundary === null || position.seq > boundary.seq)) {
      boundary = position;
    }
  }
  const named: WindowBoundary | null =
    boundary === null ? null : { seq: boundary.seq, byteOffset: boundary.byteOffset, named: true };
  if (state.evicted?.activities !== true) {
    return named;
  }
  const pastRevert = pastLatestRevert(index, threadId);
  return pastRevert !== null && (named === null || pastRevert.seq > named.seq)
    ? { ...pastRevert, named: false }
    : named;
}

/**
 * Where a page may end just past the thread's latest revert: the first line
 * after it the index positions — an activity's or a message's first — else
 * the end of what the index holds, where no line is yet. No line between that
 * revert and this one is a row: every row after the revert is positioned.
 * Null for a thread never rewound.
 */
function pastLatestRevert(index: ThreadIndex, threadId: string): BlockEnd | null {
  const revertSeq = index.latestRevertSeq(threadId);
  if (revertSeq <= 0) {
    return null;
  }
  const next = index.firstBoundaryAfter(threadId, revertSeq);
  if (next !== null) {
    return { seq: next.seq, byteOffset: next.byteOffset };
  }
  const cursor = index.cursor(threadId);
  return cursor === null || cursor.lastSeq < revertSeq
    ? null
    : { seq: cursor.lastSeq + 1, byteOffset: cursor.lastByte };
}

/**
 * The turn a block boundary is named after in a cursor: the one whose range
 * holds `seq`, or the first turn for a row older than every turn. Its id and
 * anchor are information once the cursor carries `beforeSeq`.
 */
function anchorTurnOf(index: ThreadIndex, threadId: string, seq: number): IndexedTurn | null {
  return index.turnOfSeq(threadId, seq) ?? index.turnByOrdinal(threadId, 1);
}

/**
 * Where a block that leaves a turn whole above it ends: the turn's first line a boundary may sit
 * on — its prompt, as a rule — moved back past any message a boundary there would split, as
 * `historyBlockEnd` moves a cursor's end. Null when the index cannot place it.
 */
function turnCutOf(index: ThreadIndex, threadId: string, turnId: string): BlockEnd | null {
  const turn = index.turnById(threadId, turnId);
  if (turn === null) {
    return null;
  }
  const first =
    index.eventPositionBySeq(threadId, turn.firstSeq) ?? index.firstBoundaryAfter(threadId, turn.firstSeq);
  if (first === null) {
    return null;
  }
  const seq = outsideMessages(index, threadId, first.seq);
  const position = seq === first.seq ? first : index.eventPositionBySeq(threadId, seq);
  return position === null ? null : { seq, byteOffset: position.byteOffset };
}

/** The cursor of the block that ends just below the activity line at `seq`. */
function blockCursor(threadId: string, turn: IndexedTurn, seq: number): HistoryCursor {
  return {
    threadId,
    beforeAnchorAt: turn.requestedAt,
    beforeTurnId: turn.turnId,
    beforeSeq: seq
  };
}

/**
 * Where a cursor's block ends: just below the line it names (`beforeSeq` — an
 * activity's line or a message's first chunk), or at the start of the turn it
 * names. Null when the cursor names nothing the index still knows — a first-
 * page request, then.
 *
 * A `beforeSeq` goes stale when its activity is rewritten under the same id
 * (the index follows its latest line): the block then ends just past the
 * activity below it, so at most that gap's non-activity rows go unserved —
 * never an activity, and never a row twice.
 */
function endOfCursor(
  index: ThreadIndex,
  threadId: string,
  cursor: HistoryCursor
): { seq: number; byteOffset: number } | null {
  if (cursor.beforeSeq !== undefined) {
    const position = index.eventPositionBySeq(threadId, cursor.beforeSeq);
    if (position !== null) {
      return { seq: position.seq, byteOffset: position.byteOffset };
    }
    const below = index.activitySeqBefore(threadId, { beforeSeq: cursor.beforeSeq, count: 1 });
    const belowAt = below === null ? null : index.itemPositionBySeq(threadId, below);
    // Nothing below it at all: the block is empty, not the first page again.
    return belowAt === null
      ? { seq: cursor.beforeSeq, byteOffset: 0 }
      : { seq: cursor.beforeSeq, byteOffset: belowAt.byteOffset + belowAt.byteLength };
  }
  const turn = index.turnById(threadId, cursor.beforeTurnId);
  return turn === null ? null : { seq: turn.firstSeq, byteOffset: turn.firstByte };
}

/**
 * `seq`, moved back past every streamed message it would split: a message
 * whose first chunk lies below `seq` and whose later chunks do not. Moving to
 * such a message's first chunk may land inside an older one, so it repeats —
 * bounded, since each step only moves back.
 */
function outsideMessages(index: ThreadIndex, threadId: string, seq: number): number {
  let bound = seq;
  for (let round = 0; round < 8; round += 1) {
    const spanning = index.messagesSpanning(threadId, bound);
    if (spanning.length === 0) {
      return bound;
    }
    const earliest = Math.min(...spanning.map((message) => message.firstSeq));
    if (earliest >= bound) {
      return bound;
    }
    bound = earliest;
  }
  return bound;
}

/**
 * The `turns` soft cap: the turn a block ending at `end` may reach back to —
 * the `turns`-th started turn back, counting the end's own turn when the end
 * falls inside it. Null when the thread has fewer turns than that.
 */
function capTurnOf(
  index: ThreadIndex,
  threadId: string,
  end: { seq: number },
  turns: number
): IndexedTurn | null {
  const endTurn = index.turnOfSeq(threadId, end.seq);
  if (endTurn === null) {
    return null;
  }
  const ordinal = endTurn.ordinal - turns + (end.seq > endTurn.firstSeq ? 1 : 0);
  return ordinal >= 1 ? index.turnByOrdinal(threadId, ordinal) : null;
}

/** A history block's events, by what the block folds of them (`historyBlockEvents`). */
interface HistoryBlockEvents {
  /** Every event the block folds, in log order: `inRange` and the gap rows. */
  events: DomainEvent[];
  /** Only the events inside some turn's range or before the first turn. */
  inRange: DomainEvent[];
  /**
   * Every activity a gap line writes, by id, with the seq of its newest gap
   * line — what the page counts against its activities (`indexedActivityBudget`).
   */
  gapActivities: Map<string, number>;
  /**
   * Every message a gap line writes, by id. A page counts activities, never
   * messages — an in-range prompt does not count against its 400 either — so
   * these only arm the lossless check: a page whose fold evicts a message
   * beside them is served without its gap rows (`readHistory`).
   */
  gapMessages: Set<string>;
  /** The kept turns the gap rows belong to. */
  gapTurns: IndexedTurn[];
}

/** What decides which lines of a gap a block folds (`historyBlockEvents`). */
interface GapRules {
  /** The seq of the thread's latest `thread.reverted`; 0 for a thread never rewound. */
  latestRevertSeq: number;
  /** The index's turn by id. */
  turnOf(turnId: string): IndexedTurn | null;
  /** The index's turn that names a message as its opening prompt. */
  turnOfPrompt(messageId: string): IndexedTurn | null;
  /**
   * Whether the thread still holds a user message: the revert rule the index
   * applied to it, the fold's own (`ThreadIndex.keepsUserMessage`).
   */
  keepsUserMessage(messageId: string): boolean | null;
}

/**
 * What a history block folds. The index's turn ranges tile the log except
 * where a revert removed turns: those turns' lines, the `thread.reverted`
 * itself and whatever follows it until the next turn begins belong to no
 * turn, a surviving range ending where the first removed turn began
 * (`clipAtCut` in `index/indexer.ts`). Every event inside some turn's
 * `[firstSeq, lastSeq]`, or before the first turn (the thread's preamble), is
 * folded. Out of such a gap, exactly the rows the fold keeps (`keptOutOfGap`):
 * a kept turn's late rows — a turn-end capture that landed after the next
 * prompt, a first-load closer, a background agent's late completion stamped
 * with the turn its call started in — the turnless rows every revert keeps,
 * and whatever was written after the latest revert, which no revert has
 * judged. Never a removed turn's row, a session change or the revert:
 * folding the cut would bring the removed turns back and apply a `turnCount`
 * counted from the thread's first turn, not the block's.
 *
 * A turn-less user message written before the latest revert is judged by
 * that revert's own rule wherever it lies — out of a gap and inside a range
 * alike (`droppedByRevert`): the fold keeps it with the turn that claims it,
 * or by its fallback pass (`retainMessagesAfterRevert`: up to `turnCount`
 * prompts no turn claims, counted over the whole thread, which no block can
 * replay), and the index applied exactly that rule when the revert landed
 * (`dropRevertedUserMessages`), so a block asks it rather than counting
 * again. A prompt can lie inside a kept turn's range and still be dropped —
 * an idle `/goal` no turn claims — and in a cut and still be kept.
 *
 * A line lies in exactly one block, so each gap row is on one page; the
 * window may still hold it (retention keeps an agent's rows in windows of
 * their own), and the reader renders one row per id, as it does for any row a
 * first page repeats. `turns` are the block's own, in ordinal order.
 */
function historyBlockEvents(
  events: readonly DomainEvent[],
  turns: readonly IndexedTurn[],
  firstTurnSeq: number | null,
  rules: GapRules
): HistoryBlockEvents {
  if (firstTurnSeq === null) {
    // No started turn at all: a legacy log, numbered by checkpoints. The block
    // folds its reverts itself, and the index judged no user message of it.
    return {
      events: [...events],
      inRange: [...events],
      gapActivities: new Map(),
      gapMessages: new Set(),
      gapTurns: []
    };
  }
  // A turnless capture is judged by the reverts after it, which the block
  // holds whole when it holds the latest.
  const reverts: RevertLine[] = [];
  for (const event of events) {
    if (event.type === "thread.reverted") {
      reverts.push({ seq: event.seq, turnCount: event.payload.turnCount });
    }
  }
  const revertsAfter = reverts.some((revert) => revert.seq === rules.latestRevertSeq)
    ? (seq: number): RevertLine[] => reverts.filter((revert) => revert.seq > seq)
    : null;
  const folded: DomainEvent[] = [];
  const inRange: DomainEvent[] = [];
  const gapActivities = new Map<string, number>();
  const gapMessages = new Set<string>();
  const gapTurns = new Map<string, IndexedTurn>();
  let turn = 0;
  for (const event of events) {
    if (droppedByRevert(event, rules)) {
      continue;
    }
    if (event.seq < firstTurnSeq) {
      folded.push(event);
      inRange.push(event);
      continue;
    }
    while (turn < turns.length && event.seq > turns[turn]!.lastSeq) {
      turn += 1;
    }
    if (turn < turns.length && event.seq >= turns[turn]!.firstSeq) {
      folded.push(event);
      inRange.push(event);
      continue;
    }
    const kept = keptOutOfGap(event, rules, revertsAfter);
    if (kept === null) {
      continue;
    }
    folded.push(event);
    if (kept.turn !== null) {
      gapTurns.set(kept.turn.turnId, kept.turn);
    }
    if (event.type === "thread.activity-appended") {
      gapActivities.set(event.payload.activity.id, event.seq);
    } else if (event.type === "thread.message-sent") {
      gapMessages.add(event.payload.messageId);
    }
  }
  return {
    events: folded,
    inRange,
    gapActivities,
    gapMessages,
    gapTurns: [...gapTurns.values()]
  };
}

/**
 * A turn-less user message a revert dropped (`historyBlockEvents`): written
 * before the latest revert, and no longer held by the index, which judged it
 * by the fold's own rule. Never a line written after the latest revert, which
 * no revert has judged, nor a message naming a turn, which follows its turn.
 */
function droppedByRevert(event: DomainEvent, rules: GapRules): boolean {
  return (
    event.type === "thread.message-sent" &&
    event.payload.role === "user" &&
    event.seq < rules.latestRevertSeq &&
    referencedTurnId(event) === null &&
    rules.keepsUserMessage(event.payload.messageId) !== true
  );
}

/** A `thread.reverted` a block holds: its seq and the started turns it kept. */
interface RevertLine {
  seq: number;
  turnCount: number;
}

/**
 * Whether the fold keeps a gap line — and the kept turn it belongs to, if it
 * names one — or null. Exactly `reduceReverted`'s arms, as every revert after
 * the line applies them:
 * - a row written after the latest revert: no revert has judged it, and the
 *   fold keeps it whatever it names;
 * - a row naming a turn: kept while the turn is (the index still has it); one
 *   the index has that began after the line is an id minted again, and the
 *   row was another turn's;
 * - a turnless activity: every revert keeps it;
 * - a turnless user message: kept by every revert since it was written, both
 *   passes of `retainMessagesAfterRevert` — a kept turn's opening prompt, or
 *   one the fallback restored — which the index judged already
 *   (`droppedByRevert` has let through only those); any other turnless
 *   message is none of the parent's prompts, and the fold keeps it only by a
 *   fallback count over the whole thread no block can replay;
 * - a turnless checkpoint: while its count is within every later revert's
 *   (`planRevert`), known only when the block holds them (`revertsAfter`);
 * - anything else — a session change, a turn request, the revert — is no row.
 */
function keptOutOfGap(
  event: DomainEvent,
  rules: GapRules,
  revertsAfter: ((seq: number) => RevertLine[]) | null
): { turn: IndexedTurn | null } | null {
  if (
    event.type !== "thread.activity-appended" &&
    event.type !== "thread.message-sent" &&
    event.type !== "thread.turn-diff-completed"
  ) {
    return null;
  }
  const turnId = referencedTurnId(event);
  const named = turnId === null ? null : rules.turnOf(turnId);
  const owner = named !== null && named.firstSeq < event.seq ? named : null;
  const prompt =
    turnId === null && event.type === "thread.message-sent"
      ? rules.turnOfPrompt(event.payload.messageId)
      : null;
  if (event.seq > rules.latestRevertSeq) {
    return { turn: owner ?? prompt };
  }
  if (turnId !== null) {
    return owner === null ? null : { turn: owner };
  }
  switch (event.type) {
    case "thread.activity-appended":
      return { turn: null };
    case "thread.message-sent":
      return event.payload.role === "user" ? { turn: prompt } : null;
    case "thread.turn-diff-completed": {
      const count = event.payload.turnCount;
      const later = revertsAfter?.(event.seq) ?? null;
      return later !== null && later.every((revert) => count <= revert.turnCount)
        ? { turn: null }
        : null;
    }
  }
}

/**
 * `read`, asked once per key for one page: a turn's rows name its id, and a
 * streamed message's chunks its message id, line after line — one index query
 * each.
 */
function askedOnce<T>(read: (key: string) => T | null): (key: string) => T | null {
  const known = new Map<string, T | null>();
  return (key) => {
    let value = known.get(key);
    if (value === undefined) {
      value = read(key);
      known.set(key, value);
    }
    return value;
  };
}

/**
 * How many of the index's activities a block ending at `end` may hold beside
 * the rows it folds out of a revert's gap (`historyBlockEvents`): the most,
 * `n`, for which the `n` activities below the end and the gap rows from the
 * `n`-th on — or all of them, for a block that reaches the log's first byte —
 * are no more than `HISTORY_PAGE_ACTIVITIES`. A gap row counts where its
 * newest gap line lies, unless that line is the one the index positions it at
 * (written after the revert, before the next turn began): the index counts
 * that row already. `late` holds those of the block planned with the whole
 * count, which every smaller block's are among. At least 1, so paging always
 * moves.
 */
function indexedActivityBudget(
  index: ThreadIndex,
  threadId: string,
  end: BlockEnd,
  late: ReadonlyMap<string, number>
): number {
  const lateSeqs = [...late]
    .filter(([activityId, seq]) => index.itemPosition(threadId, activityId)?.seq !== seq)
    .map(([, seq]) => seq);
  if (lateSeqs.length === 0) {
    return HISTORY_PAGE_ACTIVITIES;
  }
  const lateFrom = (start: number): number =>
    index.hasItemsBefore(threadId, start)
      ? lateSeqs.filter((seq) => seq >= start).length
      : lateSeqs.length;
  let budget = 1;
  let low = 1;
  let high = HISTORY_PAGE_ACTIVITIES;
  // Moving the start back never drops a late row: `count + lateFrom` only
  // grows with `count`, so the largest count that fits is found by halving.
  while (low <= high) {
    const count = Math.floor((low + high) / 2);
    const start = index.activitySeqBefore(threadId, { beforeSeq: end.seq, count });
    if (start !== null && count + lateFrom(start) <= HISTORY_PAGE_ACTIVITIES) {
      budget = count;
      low = count + 1;
    } else {
      high = count - 1;
    }
  }
  return budget;
}

/**
 * A block's turns — those its ranges meet, the index's word about the block —
 * and, when none of them comes after the kept turns its gap rows belong to,
 * the newest of those. The client drops its loaded pages when a rewind
 * removes a turn one of them lists (`historyAfterRevert` in the UI), and a
 * rewind that removes a gap row's turn removes every turn after it too: a
 * page that lists a later turn is reached already, and one that lists none is
 * reached through the newest turn its gap rows name. Nothing else reads a
 * page's turns for the rows it holds: a search reveal judges a page by the
 * rows it shows (`planReveal`).
 */
function withGapTurns(turns: readonly IndexedTurn[], gap: readonly IndexedTurn[]): IndexedTurn[] {
  let newest: IndexedTurn | null = null;
  for (const turn of gap) {
    if (newest === null || turn.ordinal > newest.ordinal) newest = turn;
  }
  if (newest === null || turns.some((turn) => turn.ordinal >= newest.ordinal)) {
    return [...turns];
  }
  return [...turns, newest].sort((left, right) => left.ordinal - right.ordinal);
}

/** `turns` of a history request: an integer in `[1, THREAD_HISTORY_MAX_TURNS]`. */
function clampHistoryTurns(turns: number | undefined): number {
  if (typeof turns !== "number" || !Number.isFinite(turns)) {
    return THREAD_HISTORY_DEFAULT_TURNS;
  }
  return Math.min(THREAD_HISTORY_MAX_TURNS, Math.max(1, Math.floor(turns)));
}

/**
 * §6.4 / §7.3: `hasActionableProposedPlan` is `implementedAt === null` for the
 * **latest** proposed plan — not "a plan was ever proposed". Without the
 * second half the flag is sticky-true for as long as that one row survives
 * retention, so every surface reading it shows a permanent "Plan Ready" and
 * §6.4's ranking puts it above Monitoring forever.
 */
function hasActionableProposedPlan(runtime: ThreadRuntime): boolean {
  const items = runtime.state.items ?? [];
  let latestPlanIndex = -1;
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index]!;
    if (item.kind === "activity" && item.activityKind === "turn.proposed.completed") {
      latestPlanIndex = index;
      break;
    }
  }
  if (latestPlanIndex < 0) {
    return false;
  }
  for (let index = latestPlanIndex + 1; index < items.length; index += 1) {
    const item = items[index]!;
    if (item.kind === "message" && item.role === "user" && isPlanImplementationMessage(item.text)) {
      return false;
    }
  }
  return true;
}

const REQUEST_KIND_TITLES: Readonly<Record<string, string>> = {
  command: "Run a command",
  "file-read": "Read a file",
  "file-change": "Change a file",
  "mcp-elicitation": "Answer an MCP request",
  permission: "Grant a permission"
};

/** A short, safe label — never the tool payload, which can be the repository. */
function approvalTitle(approval: PendingApproval): string {
  return REQUEST_KIND_TITLES[approval.requestKind] ?? "Approve a request";
}

function questionTitle(question: PendingUserInput): string {
  const first = question.questions[0];
  const text = first?.header?.trim() || first?.question?.trim();
  return text && text.length > 0 ? text : "Answer a question";
}

/**
 * Give every projected history row a time that sorts BEFORE the thread's own
 * first row (E2E R2-2).
 *
 * An adapter that reads a real timestamp out of its transcript keeps it — that
 * is the honest answer and the only one that survives a sort. An adapter that
 * stamps `now` (all of them did at first) would otherwise render a year-old
 * conversation as having happened after the prompt the user just typed, so
 * those rows are laid out on a monotonic ramp of one millisecond each, ending
 * just before the thread was created. Order within the projection is the
 * adapter's, and is preserved either way.
 *
 * A stamp that is merely unparseable is treated as missing, not as a reason to
 * drop the row: history that renders at an approximate time beats no history.
 */
function stampHistoryTimes<TEvent extends { createdAt?: string }>(
  events: readonly TEvent[],
  createdAt: string
): TEvent[] {
  const anchorMs = Date.parse(createdAt);
  if (!Number.isFinite(anchorMs)) {
    return [...events];
  }
  return events.map((event, index) => {
    const ownMs = event.createdAt === undefined ? NaN : Date.parse(event.createdAt);
    if (Number.isFinite(ownMs) && ownMs < anchorMs) {
      return event;
    }
    return { ...event, createdAt: new Date(anchorMs - (events.length - index)).toISOString() };
  });
}

/** What a fork's parent rows lend its replayed items, by item id ({@link forkedReferences}). */
interface ForkedReferences {
  apps: ReadonlyMap<string, McpAppReference>;
  images: ReadonlyMap<string, ImageToolReference>;
}

/**
 * A replayed call's completion with the app its parent row named, or a
 * replayed Codex image with its parent row's image ({@link forkedReferences});
 * else as it was.
 */
function withForkedReferences(event: RuntimeEvent, lent: ForkedReferences): RuntimeEvent {
  if ((lent.apps.size === 0 && lent.images.size === 0) || event.type !== "item.completed" || event.itemId === undefined) return event;
  const data = event.payload.data;
  const record = data !== null && typeof data === "object" && !Array.isArray(data) ? (data as Record<string, unknown>) : {};
  const mcpApp = lent.apps.get(event.itemId);
  if (mcpApp !== undefined) {
    if ("mcpApp" in record) return event;
    return { ...event, payload: { ...event.payload, data: { ...record, mcpApp } } };
  }
  const imageRef = event.payload.itemType === IMAGE_GENERATION_ITEM_TYPE ? lent.images.get(event.itemId) : undefined;
  if (imageRef === undefined || "imageRef" in record || event.payload.status !== "completed") return event;
  // The projection's "not imported" note is about the image now shown.
  const { detail: _detail, ...payload } = event.payload;
  return { ...event, payload: { ...payload, data: { ...record, imageRef } } };
}

/**
 * The `/turn` delivery precondition (ifIdle or ifReady) was refused.
 * 409 `TURN_NOT_IDLE` (`TurnCommandBody.ifIdle`), which is not a recorded rejection code: a refusal
 * of the moment, the same command id may land later.
 */
class TurnNotIdleRefusal extends AgentChatCommandError {
  constructor() {
    super("TURN_NOT_IDLE", "The thread cannot take this message yet.");
  }
}

/**
 * An idle compaction's precondition (`CompactCommandBody.idle`) refused. 409 `TURN_NOT_IDLE`, never
 * recorded as a receipt — the same fixed id `idle-compact:<chat>:<turn>` may come again inside the
 * window once the chat is idle (the daemon's scheduler re-posts it), and a recorded refusal would
 * replay to that retry and lose the turn's compaction.
 */
class IdleCompactionRefusal extends AgentChatCommandError {
  constructor(message: string) {
    super("TURN_NOT_IDLE", message);
  }
}

/**
 * The command line a background task's launching call ran, from the folded window: the latest
 * call row naming the task's own call (`bgshell:<taskId>`, Claude's shell item) or the call its
 * start names (`toolUseId`). `undefined` when no row there names one.
 */
function launchCommandOf(activities: readonly ThreadActivityItem[], taskId: string): string | undefined {
  let launchCall: string | undefined;
  for (let index = activities.length - 1; index >= 0; index -= 1) {
    const payload = activities[index]!.payload as Record<string, unknown> | undefined;
    if (payload === undefined || payload === null) continue;
    if (payload.taskId === taskId && typeof payload.toolUseId === "string") {
      launchCall ??= payload.toolUseId;
    }
  }
  const calls = new Set([`bgshell:${taskId}`, ...(launchCall !== undefined ? [launchCall] : [])]);
  for (let index = activities.length - 1; index >= 0; index -= 1) {
    const payload = activities[index]!.payload as Record<string, unknown> | undefined;
    if (payload === undefined || payload === null || typeof payload.toolUseId !== "string") continue;
    if (!calls.has(payload.toolUseId) || payload.taskId !== undefined) continue;
    const data = payload.data as Record<string, unknown> | undefined;
    const input = data?.input as Record<string, unknown> | undefined;
    const command = [data?.command, input?.command].find(
      (value): value is string => typeof value === "string" && value.trim().length > 0
    );
    if (command !== undefined) return command.length > 500 ? `${command.slice(0, 500)}…` : command;
  }
  return undefined;
}
