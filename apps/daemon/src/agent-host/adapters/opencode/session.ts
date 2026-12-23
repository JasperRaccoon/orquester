/**
 * Agent host — one OpenCode thread session (spec §4.1, §4.5 OpenCode).
 *
 * Ported from T3 Code (MIT):
 * `apps/server/src/provider/Layers/OpenCodeAdapter.ts` — session
 * create/resume/fork, `promptAsync`, the three completion machines, the
 * permission/question round-trips, interrupt with descendant abort, native
 * compaction and the fork-based rollback — translated from Effect into plain
 * promises.
 *
 * What lives here and not in `normalize.ts`: everything that needs I/O or a
 * deadline. The normaliser decodes a frame and hands back **signals**; this
 * class is what polls `GET /session/status`, replies to a permission, walks a
 * session's children, and kills a wedged turn.
 */

import { pathToFileURL } from "node:url";
import { randomBytes } from "node:crypto";

import type {
  ApprovalDecision,
  AttachmentRef,
  ModelSelection,
  ProviderSession,
  RuntimeEvent,
  RuntimeEventBase,
  RuntimeMode,
  ThreadSnapshot
} from "@orquester/api/agent-chat";

import {
  APPROVAL_REDIRECT_MESSAGE,
  approvalFeedbackText,
  type AdapterContext,
  type ApprovalResponseOptions,
  type RollbackTarget,
  type SendTurnInput,
  type SendTurnResult
} from "../../adapter.ts";
import { AGENT_HOST_DEADLINES, withDeadline } from "../../support/deadline.ts";
import { appendAttachmentPathLines, planAttachments, type AttachmentPathLine } from "../attachment-lines.ts";
import { OpenCodeHttpError, isOpenCodeNotFound, type OpenCodeClient } from "./http.ts";
import {
  NormalizerEmitter,
  REWIND_LEFT_BEHIND_REASON,
  closeChildWorkLeftBehind,
  closeLiveChildAgents,
  emitTerminalPermission,
  emitTerminalQuestion,
  hasLiveChildAgents,
  endInterruptionIfNewRun,
  normalizeOpenCodeEvent,
  openHeldRequest,
  openPermissionCard,
  settleChildSurvival,
  type NormalizeContext,
  type NormalizerSignal,
  type OpenCodeHeldRequest
} from "./normalize.ts";
import {
  asRawEvent,
  isRecord,
  type OpenCodePart,
  type OpenCodePermissionRequest,
  type OpenCodeQuestionRequest,
  type OpenCodeRawEvent,
  type OpenCodeSessionInfo
} from "./protocol.ts";
import {
  openCodeRoutes,
  type CreateSessionBody,
  type ForkBody,
  type OpenCodeCommandRow,
  type OpenCodeMessageWithParts,
  type OpenCodePartInput,
  type PromptAsyncBody,
  type SessionCommandBody,
  type SessionStatusMap,
  type SummarizeBody,
  type UpdateSessionBody
} from "./routes.ts";
import { buildOpenCodePermissionRules, toOpenCodePermissionReply } from "./ruleset.ts";
import {
  disconnectOpenCodeSessionTools,
  registerOpenCodeSessionTools,
  withSessionToolInstructions,
  resolveOpenCodeDenials,
  withSessionToolRules,
  type OpenCodeSessionToolsLaunch
} from "./session-tools.ts";
import type { OpenCodeServerHandle } from "./server.ts";
import { readSseFrames } from "./sse.ts";
import {
  claimPrompt,
  createSessionState,
  endInterruption,
  openTurn,
  repointSession,
  takeTurnTokenUsage,
  type OpenCodeCancellation,
  type OpenCodeIdleReconciliation,
  type OpenCodePromptAdmission,
  type OpenCodeSessionState
} from "./state.ts";
import { Mutex, backoffMs, deferred, delay, forEachLimited } from "./util.ts";

// ---------------------------------------------------------------------------
// Constants §4.5 pins
// ---------------------------------------------------------------------------

/** The cursor shape; a wrong version or empty id means "no resume", never an error. */
const OPENCODE_RESUME_VERSION = 1 as const;
/** `POST /session/{id}/summarize` is bounded at ten minutes. */
const COMPACTION_TIMEOUT_MS = 10 * 60_000;
/** The event stream must connect within this window after the session opens. */
const FIRST_CONNECTION_TIMEOUT_MS = 10_000;
/** Machine (3) hard-fails after this many attempts. */
const ADMISSION_MAX_ATTEMPTS = 5;
/** Ancestry retries for a terminal request frame. */
const ANCESTRY_TERMINAL_MAX_ATTEMPTS = 5;
/**
 * Ancestry retries for an `*.asked` frame. T3 retries these forever, which is
 * safe only with a per-thread server; ours is per project, so a co-tenant
 * thread's ask would otherwise poll for the session's whole life (§3.2).
 */
const ANCESTRY_ASKED_MAX_ATTEMPTS = 12;
/**
 * OpenCode ingests the four image mimes, `text/*` and PDF natively (under the
 * cap below, judged on the size the host STAT'd and stamped on the ref); anything
 * else rides as a path line in the text (`attachment-lines.ts`).
 */
const NATIVE_IMAGE_MIMES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"]);
const NATIVE_FILE_PART_MAX_BYTES = 20 * 1024 * 1024;

interface OpenCodeResumeCursor {
  schemaVersion: typeof OPENCODE_RESUME_VERSION;
  sessionId: string;
  /** Original turn id and its current message id after a rewind. */
  forkedMessageIds?: Array<[string, string]>;
}

export function parseOpenCodeResume(raw: unknown): OpenCodeResumeCursor | undefined {
  if (!isRecord(raw)) {
    return undefined;
  }
  if (raw.schemaVersion !== OPENCODE_RESUME_VERSION) {
    return undefined;
  }
  if (typeof raw.sessionId !== "string" || raw.sessionId.trim().length === 0) {
    return undefined;
  }
  const cursor: OpenCodeResumeCursor = { schemaVersion: OPENCODE_RESUME_VERSION, sessionId: raw.sessionId.trim() };
  if (Array.isArray(raw.forkedMessageIds)) {
    cursor.forkedMessageIds = raw.forkedMessageIds.filter(
      (pair): pair is [string, string] =>
        Array.isArray(pair) && pair.length === 2 && pair.every((id) => typeof id === "string" && id.length > 0)
    );
  }
  return cursor;
}

/** `msg_` + 48-bit sortable time + 14 random alnum — OpenCode's own shape. */
const MESSAGE_ID_ALPHABET = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
let messageIdEpochMillis = -1;
let messageIdCounter = 0;

function mintOpenCodeMessageId(nowMs = Date.now()): string {
  if (nowMs !== messageIdEpochMillis) {
    messageIdEpochMillis = nowMs;
    messageIdCounter = 0;
  }
  messageIdCounter += 1;
  const encodedTime = BigInt.asUintN(48, BigInt(nowMs) * 0x1000n + BigInt(messageIdCounter))
    .toString(16)
    .padStart(12, "0");
  const random = Array.from(
    randomBytes(14),
    (byte) => MESSAGE_ID_ALPHABET[byte % MESSAGE_ID_ALPHABET.length]
  ).join("");
  return `msg_${encodedTime}${random}`;
}

interface ParsedModelSlug {
  providerID: string;
  modelID: string;
}

/** `"<providerID>/<modelID>"`; the model id itself may contain slashes. */
function parseOpenCodeModelSlug(slug: string | undefined): ParsedModelSlug | null {
  const trimmed = slug?.trim();
  if (trimmed === undefined || trimmed.length === 0) {
    return null;
  }
  const separator = trimmed.indexOf("/");
  if (separator <= 0 || separator === trimmed.length - 1) {
    return null;
  }
  return {
    providerID: trimmed.slice(0, separator),
    modelID: trimmed.slice(separator + 1)
  };
}

function selectedOption(
  selection: ModelSelection | undefined,
  id: string
): string | undefined {
  const value = selection?.options?.find((option) => option.id === id)?.value;
  return typeof value === "string" && value.trim().length > 0 ? value.trim() : undefined;
}

/**
 * The per-turn `system` addendum. `session.command` accepts none, so a native
 * slash command runs without it (§4.6.5) — that is a documented gap, not a bug.
 */
function buildRuntimeInstructions(model: string): string {
  const single = model.replace(/\s+/g, " ").trim();
  const modelInfo = single.length > 0 && single !== "auto" ? `, as ${single}` : "";
  return `<runtime_info>In case you're asked: you are running inside Orquester's agent chat through the OpenCode harness${modelInfo}. No need to mention this otherwise. You can embed images in your response using Markdown with absolute file paths.</runtime_info>`;
}

// ---------------------------------------------------------------------------
// The session
// ---------------------------------------------------------------------------

interface OpenCodeThreadSessionDeps {
  ctx: AdapterContext;
  emit: (event: RuntimeEvent) => void;
  /**
   * Called exactly once: after `session.exited` has been emitted, or — for a
   * server recycle (`detachForRecycle`) — when the idle session is let go of
   * with no exit at all.
   */
  onClosed: (threadId: string) => void;
}

interface StartOpenCodeSessionInput {
  threadId: string;
  cwd: string;
  title?: string;
  modelSelection: ModelSelection;
  runtimeMode: RuntimeMode;
  resumeCursor?: unknown;
  requireResume?: boolean;
  /**
   * `provider/model → limit.context` off the server's catalogue (§7.6). Passed
   * whole rather than as the one resolved number so an in-session model switch
   * re-points the meter's denominator without another HTTP read.
   */
  contextLimits?: ReadonlyMap<string, number>;
  server: OpenCodeServerHandle;
  /**
   * The thread's own session-tool server (design 2026-10-14 §1.2) — present
   * only when a toolkit is registered and its credential was issued.
   * `session-tools.ts`.
   */
  sessionTools?: OpenCodeSessionToolsLaunch;
  /**
   * The host has session tools at all: the ruleset hides every thread's
   * session-tool servers even when this thread got none of its own.
   */
  isolateSessionTools?: boolean;
  /** MCP servers this thread's session denies (§12.1) — with or without its own grant. */
  deniedMcpServers?: readonly string[];
}

export class OpenCodeThreadSession {
  readonly state: OpenCodeSessionState;
  private readonly deps: OpenCodeThreadSessionDeps;
  private readonly server: OpenCodeServerHandle;
  private client: OpenCodeClient;
  private record: ProviderSession;
  private readonly promptLock = new Mutex();
  private readonly pumpAbort = new AbortController();
  private readonly firstConnection = deferred<void>();
  /** Resolves once `doStop` runs, so shared-promise listeners can detach. */
  private readonly closed$ = deferred<void>();
  private readonly ancestryAttempts = new Map<string, number>();
  /** The interrupts under way (`asInterrupt`), each settling when it ends. */
  private readonly interruptFlights = new Set<Promise<void>>();
  /**
   * The descendant aborts under way that the end of a Stop whose abort
   * request failed sent (`endFailedStopTurn`), each settling when it ends.
   * That end closes the children first and aborts them after, outside
   * `asInterrupt`, so a judge waits for these too (`abortsSettled`).
   */
  private readonly descendantAborts = new Set<Promise<void>>();
  /**
   * How many interrupts have begun, the descendant abort a failed Stop's end
   * sends counted as one. A judge compares it across its reads: one that
   * began — and maybe already ended — while the server answered may have
   * ended what was asked about, so that answer is stale.
   */
  private interruptsBegun = 0;
  private pumpConnections = 0;
  private closed = false;
  private closing: Promise<void> | undefined;
  private lastModelSlug: string;
  private readonly contextLimits: ReadonlyMap<string, number>;
  /**
   * A message id the fold may still name → the id that message carries in
   * the session this thread points at now. A rollback fork re-mints every
   * message id (fixtures README observation 17) while the fold keeps the ids
   * it saw, so a later rewind to a turn an earlier one kept must be
   * translated. Filled by `rememberFork` and restored with the cursor.
   */
  private forkedMessageIds = new Map<string, string>();
  /** The thread's session-tool server, revoked when this session ends. */
  private readonly sessionTools: OpenCodeSessionToolsLaunch | undefined;
  /** Every ruleset this session sends carries the session-tool isolation rules. */
  private readonly isolateSessionTools: boolean;
  /** The denied servers whose `<name>_*` rule every ruleset carries (`resolveOpenCodeDenials`). */
  private deniedRules: readonly string[];
  /** Every MCP server this thread denies (§12.1): disconnected again at every turn start. */
  private readonly deniedServers: readonly string[];

  private constructor(input: {
    deps: OpenCodeThreadSessionDeps;
    server: OpenCodeServerHandle;
    client: OpenCodeClient;
    state: OpenCodeSessionState;
    record: ProviderSession;
    modelSlug: string;
    contextLimits: ReadonlyMap<string, number>;
    sessionTools: OpenCodeSessionToolsLaunch | undefined;
    isolateSessionTools: boolean;
    deniedRules: readonly string[];
    deniedServers: readonly string[];
  }) {
    this.sessionTools = input.sessionTools;
    this.isolateSessionTools = input.isolateSessionTools;
    this.deniedRules = input.deniedRules;
    this.deniedServers = input.deniedServers;
    this.deps = input.deps;
    this.server = input.server;
    this.client = input.client;
    this.state = input.state;
    this.record = input.record;
    this.lastModelSlug = input.modelSlug;
    this.contextLimits = input.contextLimits;
  }

  // -- lifecycle ----------------------------------------------------------

  /**
   * Resume re-adopts the upstream session id. Same directory ⇒ reuse in place
   * **and re-assert the ruleset** (a runtime-mode change would otherwise leave
   * the session on its original permissions); different directory ⇒ fork into
   * the requested one, which preserves history. Only a **structurally
   * confirmed 404** falls through to a fresh session (§4.5).
   */
  static async start(
    deps: OpenCodeThreadSessionDeps,
    input: StartOpenCodeSessionInput
  ): Promise<OpenCodeThreadSession> {
    const client = input.server.client(input.cwd);
    // The session-tool isolation rules ride every ruleset this session sends
    // (`session-tools.ts`); none without session tools.
    const isolateSessionTools = input.isolateSessionTools === true || input.sessionTools !== undefined;
    // §12.1: the thread's denied MCP servers, disconnected on this instance and ruled out.
    const deniedServers = input.deniedMcpServers ?? input.sessionTools?.deny ?? [];
    const deniedRules = await resolveOpenCodeDenials(client, deniedServers, deps.ctx.logger);
    const ruleset = withSessionToolRules(buildOpenCodePermissionRules(input.runtimeMode), {
      isolate: isolateSessionTools,
      ...(input.sessionTools !== undefined ? { own: input.sessionTools } : {}),
      deny: deniedRules
    });
    const resume = parseOpenCodeResume(input.resumeCursor);
    if (input.sessionTools !== undefined) {
      // Before the session exists, so its first prompt is offered the tools.
      // A failed registration costs the tools, never the thread.
      try {
        await registerOpenCodeSessionTools(client, input.sessionTools);
      } catch (error) {
        deps.ctx.logger.warn("opencode: could not register the session-tool server", {
          threadId: input.threadId,
          error: error instanceof Error ? error.message : String(error)
        });
      }
    }

    let adopted: OpenCodeSessionInfo | undefined;
    if (resume !== undefined) {
      try {
        adopted = await client.get<OpenCodeSessionInfo>(openCodeRoutes.session(resume.sessionId), {
          timeoutMs: AGENT_HOST_DEADLINES.sessionOpenMs
        });
      } catch (error) {
        if (input.requireResume || !isOpenCodeNotFound(error)) {
          throw error;
        }
        deps.ctx.logger.warn("opencode resume session is gone; starting fresh", {
          threadId: input.threadId,
          sessionId: resume.sessionId
        });
      }
    }

    if (input.requireResume && (adopted === undefined || !sameDirectory(adopted.directory, input.cwd))) {
      // The usual directory-move fork would replace every id the cut names.
      throw new Error("Cannot rewind without the saved OpenCode conversation in this directory.");
    }
    let sessionInfo: OpenCodeSessionInfo;
    let resumed = false;
    if (adopted !== undefined && sameDirectory(adopted.directory, input.cwd)) {
      await client.patch<unknown>(openCodeRoutes.session(adopted.id), {
        timeoutMs: AGENT_HOST_DEADLINES.sessionOpenMs,
        body: { permission: ruleset } satisfies UpdateSessionBody
      });
      sessionInfo = adopted;
      resumed = true;
    } else if (adopted !== undefined) {
      // The thread moved (a worktree, a renamed project). Fork into the
      // requested directory rather than minting an empty session — the fork
      // carries the full history. NOTE (fixtures README observation 17): a
      // fork RE-MINTS every message id, so nothing the host persisted that
      // points at an upstream message id survives this.
      deps.ctx.logger.info("opencode session was created under another directory; forking", {
        threadId: input.threadId,
        from: adopted.directory,
        to: input.cwd
      });
      const forked = await client.post<OpenCodeSessionInfo>(openCodeRoutes.fork(adopted.id), {
        timeoutMs: AGENT_HOST_DEADLINES.sessionOpenMs,
        body: { directory: input.cwd } satisfies ForkBody
      });
      if (forked === undefined || typeof forked.id !== "string") {
        throw new Error("OpenCode session fork returned no session payload.");
      }
      await client.patch<unknown>(openCodeRoutes.session(forked.id), {
        timeoutMs: AGENT_HOST_DEADLINES.sessionOpenMs,
        body: { permission: ruleset } satisfies UpdateSessionBody
      });
      sessionInfo = forked;
    } else {
      const created = await client.post<OpenCodeSessionInfo>(openCodeRoutes.sessions, {
        timeoutMs: AGENT_HOST_DEADLINES.sessionOpenMs,
        body: {
          ...(input.title !== undefined ? { title: input.title } : {}),
          permission: ruleset
        } satisfies CreateSessionBody
      });
      if (created === undefined || typeof created.id !== "string") {
        throw new Error("OpenCode session create returned no session payload.");
      }
      sessionInfo = created;
    }

    const now = deps.ctx.clock.nowIso();
    const contextLimits = input.contextLimits ?? new Map<string, number>();
    const contextMaxTokens = contextLimits.get(input.modelSelection.model);
    const state = createSessionState({
      threadId: input.threadId,
      openCodeSessionId: sessionInfo.id,
      directory: input.cwd,
      runtimeMode: input.runtimeMode,
      ...(contextMaxTokens !== undefined ? { contextMaxTokens } : {})
    });
    const restoredCursor = resumed && resume?.sessionId === sessionInfo.id ? resume : undefined;
    const record: ProviderSession = {
      threadId: input.threadId,
      status: "starting",
      runtimeMode: input.runtimeMode,
      cwd: input.cwd,
      model: input.modelSelection.model,
      resumeCursor: restoredCursor ?? {
        schemaVersion: OPENCODE_RESUME_VERSION,
        sessionId: sessionInfo.id
      } satisfies OpenCodeResumeCursor,
      createdAt: now,
      updatedAt: now
    };

    const session = new OpenCodeThreadSession({
      deps,
      server: input.server,
      client,
      state,
      record,
      modelSlug: input.modelSelection.model,
      contextLimits,
      sessionTools: input.sessionTools,
      isolateSessionTools,
      deniedRules,
      deniedServers
    });
    if (restoredCursor?.forkedMessageIds) {
      session.forkedMessageIds = new Map(restoredCursor.forkedMessageIds);
    }

    session.emit({
      ...session.base({}),
      type: "session.started",
      payload: {
        ...(resumed ? { resume: record.resumeCursor } : {}),
        message: `OpenCode ${input.server.version} on ${input.server.url}`
      }
    });
    session.emit({
      ...session.base({}),
      type: "thread.started",
      payload: { providerThreadId: sessionInfo.id }
    });

    void session.pump();
    try {
      await withDeadline(session.firstConnection.promise, {
        label: "opencode event stream",
        timeoutMs: FIRST_CONNECTION_TIMEOUT_MS,
        signal: deps.ctx.signal
      });
    } catch (error) {
      await session.stop({ reason: "event stream did not connect", hostInitiated: true });
      throw error;
    }

    // The server dying is what settles every thread it carried: a running
    // state never outlives its process (§3.1/§4.1).
    //
    // `server.exited` is the SAME promise for every handle of a project's
    // server, so a bare `.then` would pin this whole session — its text parts,
    // its request sets — for as long as the project keeps any thread open.
    // Racing it against the session's own closed signal lets the loser be
    // collected as soon as this session stops.
    void Promise.race([
      input.server.exited.then((reason) => ({ exited: true as const, reason })),
      session.closedSignal.then(() => ({ exited: false as const }))
    ]).then((outcome) => {
      if (outcome.exited) {
        void session.stop({
          reason: `OpenCode server ${describeReason(outcome.reason)}`,
          hostInitiated: false
        });
      }
    });

    session.updateRecord({ status: "ready" });
    session.emit({
      ...session.base({}),
      type: "session.state.changed",
      payload: { state: "ready" }
    });
    return session;
  }

  /** Settles when this session stops, whatever the reason. */
  get closedSignal(): Promise<void> {
    return this.closed$.promise;
  }

  get session(): ProviderSession {
    return this.record;
  }

  get sessionId(): string {
    return this.state.openCodeSessionId;
  }

  get resumeCursor(): OpenCodeResumeCursor {
    return {
      schemaVersion: OPENCODE_RESUME_VERSION,
      sessionId: this.state.openCodeSessionId,
      ...(this.forkedMessageIds.size > 0 ? { forkedMessageIds: [...this.forkedMessageIds] } : {})
    };
  }

  // -- event plumbing -----------------------------------------------------

  private base(input: {
    turnId?: string | undefined;
    itemId?: string | undefined;
    requestId?: string | undefined;
    /** The frame that triggered this, kept for §4.2 correlation. */
    raw?: unknown;
  }): RuntimeEventBase {
    return {
      eventId: this.deps.ctx.ids.eventId(),
      threadId: this.state.threadId,
      createdAt: this.deps.ctx.clock.nowIso(),
      ...(input.turnId !== undefined ? { turnId: input.turnId } : {}),
      ...(input.itemId !== undefined ? { itemId: input.itemId } : {}),
      ...(input.requestId !== undefined ? { requestId: input.requestId } : {}),
      providerRefs: { providerTurnId: this.state.openCodeSessionId },
      ...(input.raw === undefined
        ? {}
        : {
            raw: {
              source: "opencode.sdk.event" as const,
              ...(isRecord(input.raw) && typeof input.raw.type === "string"
                ? { messageType: input.raw.type }
                : {}),
              payload: input.raw
            }
          })
    };
  }

  private emit(event: RuntimeEvent): void {
    this.deps.emit(event);
  }

  /** Wait `ms` before the next attempt; the stop ends it early. */
  private async backoff(ms: number): Promise<void> {
    await delay(ms, this.pumpAbort.signal);
  }

  /**
   * Run `work` as an interrupt (`OpenCodeSessionState.interrupting`): from its
   * first step to its last, a request is held (`holdsRequests` in
   * `normalize.ts`), and judged only once every abort is over
   * (`abortsSettled`) — the abort is what ends an asker, and a Stop's
   * first step, withdrawing the parked cards, comes before it.
   */
  private async asInterrupt<T>(work: () => Promise<T>): Promise<T> {
    const flight = deferred<void>();
    this.interruptFlights.add(flight.promise);
    this.interruptsBegun += 1;
    this.state.interrupting = true;
    // Only an idle from here on says the run this interrupts is over.
    this.state.idleAfterInterrupt = false;
    try {
      return await work();
    } finally {
      this.interruptFlights.delete(flight.promise);
      this.state.interrupting = this.interruptFlights.size > 0;
      if (!this.state.interrupting) {
        // A new run said `busy` while this was under way, after the stopped
        // run's idle: its leftovers are over now.
        endInterruptionIfNewRun(this.state);
      }
      flight.resolve();
    }
  }

  /** Settles once no interrupt is in flight — one that begins meanwhile included. */
  private async interruptsSettled(): Promise<void> {
    while (this.interruptFlights.size > 0) {
      await Promise.all([...this.interruptFlights]);
    }
  }

  /**
   * Settles once no interrupt is in flight and no descendant abort a failed
   * Stop's end sent is (`descendantAborts`), one that begins meanwhile
   * included. The abort is what ends a child or an asker, so a judge asks the
   * server about one only once every abort that may end it is over.
   */
  private async abortsSettled(): Promise<void> {
    while (this.interruptFlights.size > 0 || this.descendantAborts.size > 0) {
      await Promise.all([...this.interruptFlights, ...this.descendantAborts]);
    }
  }

  /**
   * §3.1: every live task is closed with `task.completed {status:"stopped"}` —
   * which the roster folds to `interrupted` (§7.6) — before the turn or the
   * session settles. A subagent row must never outlive the process that ran it.
   */
  private closeChildAgents(reason?: string, scope: "all" | "foreground" = "all"): void {
    for (const event of closeLiveChildAgents(this.state, this.normalizeContext(), reason, scope)) {
      this.emit(event);
    }
  }

  /** Whether any subagent is still live — §6.4's `backgroundLiveness` input. */
  hasLiveSubagents(): boolean {
    return hasLiveChildAgents(this.state);
  }

  /**
   * Agent profile §4.8: nothing runs on this thread — no turn, no prompt or
   * compaction or rollback in progress, no run the server says is busy, no
   * interrupt ending, no request waiting on the user, no live subagent (a
   * background `task` can wake the parent later, which needs the stream).
   * Only such a session may be let go of by a server recycle.
   */
  isIdleForRecycle(): boolean {
    const state = this.state;
    return (
      !this.closed &&
      !this.promptLock.busy &&
      state.activeTurnId === undefined &&
      !state.parentBusy &&
      !state.hostCompacting &&
      !state.interrupting &&
      state.failedStopTurnId === undefined &&
      state.promptAdmission === undefined &&
      state.pendingIdleReconciliation === undefined &&
      state.cancellation === undefined &&
      state.pendingPermissions.size === 0 &&
      state.pendingQuestions.size === 0 &&
      state.heldRequestIds.size === 0 &&
      state.requestRelationRetries.size === 0 &&
      this.interruptFlights.size === 0 &&
      this.descendantAborts.size === 0 &&
      !this.hasLiveSubagents()
    );
  }

  /**
   * Agent profile §4.8: let go of an IDLE session so its project's server can
   * be recycled — the event stream closed, the server reference dropped, the
   * adapter told (`onClosed`) — WITHOUT `session.exited`.
   *
   * Deliberately silent: an exit would be ingested as `thread.session-set
   * {status: "stopped"}` on every idle thread of the project, a change the user
   * did not make, turning each tab to "Send a new message to continue". Nothing
   * is lost by not saying it: there is no turn, request or task to settle
   * (that is what idle means), and the resume cursor is untouched — it is the
   * upstream `ses_…` id, which the next server serves from the same store. The
   * thread is then exactly where a host restart leaves an idle thread: head
   * `ready`, no live session, and the next turn's `ensureSession` starts one
   * from the binding's cursor.
   *
   * Refuses (false) unless {@link isIdleForRecycle}.
   */
  detachForRecycle(): boolean {
    if (!this.isIdleForRecycle()) {
      return false;
    }
    this.closed = true;
    this.state.stopped = true;
    this.closing = Promise.resolve();
    this.closed$.resolve();
    this.cancelIdleReconciliation();
    this.pumpAbort.abort();
    // The server is about to be recycled with its registrations; the next
    // start registers afresh under a new credential.
    this.sessionTools?.revoke();
    this.server.release();
    this.deps.onClosed(this.state.threadId);
    return true;
  }

  private normalizeContext(): NormalizeContext {
    return {
      eventId: () => this.deps.ctx.ids.eventId(),
      nowIso: () => this.deps.ctx.clock.nowIso()
    };
  }

  private updateRecord(patch: Partial<ProviderSession>, clear?: {
    activeTurnId?: boolean;
    lastError?: boolean;
  }): void {
    const next: ProviderSession = {
      ...this.record,
      ...patch,
      updatedAt: this.deps.ctx.clock.nowIso(),
      resumeCursor: this.resumeCursor
    };
    if (clear?.activeTurnId === true) {
      delete next.activeTurnId;
    }
    if (clear?.lastError === true) {
      delete next.lastError;
    }
    this.record = next;
  }

  /**
   * The SSE pump. It reconnects on its own: a dropped stream is a warning, not
   * a dead session — but a **reconnect** marks usage incomplete and re-arms
   * both completion machines, because frames were missed (§4.5).
   */
  private async pump(): Promise<void> {
    let attempt = 0;
    let warned = false;
    while (!this.closed && !this.pumpAbort.signal.aborted) {
      try {
        const response = await this.client.openEventStream(this.pumpAbort.signal);
        this.pumpConnections += 1;
        if (this.pumpConnections === 1) {
          this.firstConnection.resolve();
        } else {
          this.onReconnect();
        }
        let sawFrame = false;
        for await (const frame of readSseFrames(response.body)) {
          if (!sawFrame) {
            // The backoff resets on PROGRESS, not on a successful connect. A
            // server that answers `200 text/event-stream` and immediately
            // closes the body would otherwise drive a flat 250 ms loop that
            // re-arms both completion machines four times a second.
            sawFrame = true;
            attempt = 0;
            warned = false;
          }
          if (this.closed) {
            break;
          }
          this.handleFrame(frame.data);
        }
        if (!sawFrame && !this.closed && !warned) {
          warned = true;
          this.emit({
            ...this.base({ turnId: this.state.activeTurnId }),
            type: "runtime.warning",
            payload: {
              message: "OpenCode accepted the event stream but sent nothing. Reconnecting.",
              detail: { attempt }
            }
          });
        }
      } catch (error) {
        if (this.closed || this.pumpAbort.signal.aborted) {
          break;
        }
        if (!warned) {
          warned = true;
          this.emit({
            ...this.base({ turnId: this.state.activeTurnId }),
            type: "runtime.warning",
            payload: {
              message: "OpenCode connection lost. Reconnecting.",
              detail: error instanceof Error ? error.message : String(error)
            }
          });
        }
      }
      if (this.closed || this.pumpAbort.signal.aborted) {
        break;
      }
      await this.backoff(backoffMs(attempt, 250, 5_000));
      attempt += 1;
    }
  }

  private onReconnect(): void {
    if (this.state.turnTokenUsage !== undefined) {
      this.state.turnTokenUsage.complete = false;
    }
    // Frames were missed: a run's `busy` seen before the gap may have ended
    // in it, so it is no evidence for a reply after it (`claimReply`). A live
    // run says `busy` again at its next loop iteration.
    this.state.parentBusy = false;
    const turnId = this.state.activeTurnId;
    if (turnId === undefined) {
      return;
    }
    if (this.state.promptAdmission !== undefined) {
      void this.runPromptAdmissionRecovery(this.state.promptAdmission);
    } else {
      this.scheduleIdleReconciliation(turnId, { type: "server.reconnected" });
    }
    void this.recoverPendingRequests();
  }

  private handleFrame(data: string): void {
    let parsed: unknown;
    try {
      parsed = JSON.parse(data);
    } catch {
      return;
    }
    const raw = asRawEvent(parsed);
    if (raw === null) {
      return;
    }
    this.deps.ctx.logRawFrame(this.state.threadId, {
      source: "opencode.sdk.event",
      messageType: raw.type,
      payload: raw
    });
    const result = normalizeOpenCodeEvent(this.state, raw, this.normalizeContext());
    for (const event of result.events) {
      this.emit(event);
    }
    for (const signal of result.signals) {
      this.handleSignal(signal);
    }
  }

  private handleSignal(signal: NormalizerSignal): void {
    switch (signal.kind) {
      case "status-busy": {
        this.cancelIdleReconciliation();
        this.state.awaitingBusyAfterInterruption = false;
        const admission = this.state.promptAdmission;
        if (admission !== undefined && admission.turnId === this.state.activeTurnId) {
          admission.busyObserved = true;
          void this.runPromptAdmissionRecovery(admission);
        }
        this.updateRecord({
          status: "running",
          ...(this.state.activeTurnId !== undefined
            ? { activeTurnId: this.state.activeTurnId }
            : {})
        });
        return;
      }
      case "status-idle":
      case "session-idle": {
        this.onIdle(signal.raw);
        return;
      }
      case "user-message-observed": {
        const admission = this.state.promptAdmission;
        if (admission === undefined || admission.messageId !== signal.messageId) {
          return;
        }
        admission.messageObserved = true;
        if (!admission.accepted) {
          return;
        }
        const idle = admission.idleDuringAdmission;
        this.state.awaitingBusyAfterInterruption = false;
        this.state.promptAdmission = undefined;
        if (idle !== undefined) {
          this.scheduleIdleReconciliation(idle.turnId, idle.raw);
        }
        return;
      }
      case "auto-reply-permission": {
        void this.autoReplyOnce(signal.request, signal.raw);
        return;
      }
      case "turn-failed": {
        this.failActiveTurn(signal.message);
        return;
      }
      case "ancestry-probe": {
        void this.resolveAncestry(signal.sessionId, signal.raw);
        return;
      }
      case "compacted": {
        return;
      }
      case "turn-woken": {
        // The parent's reply to a prompt the server wrote itself — a
        // background `task` call's answer — opened this turn (`claimReply`).
        // From here it is any turn: the machines above settle it.
        this.cancelIdleReconciliation();
        this.updateRecord(
          { status: "running", activeTurnId: signal.turnId },
          { lastError: true }
        );
        return;
      }
      case "request-after-interrupt": {
        void this.judgeHeldRequest(signal.held, signal.raw);
        return;
      }
      case "child-reports-run": {
        void this.judgeChildSurvival(signal.childId, signal.checkId);
        return;
      }
      default: {
        const exhaustive: never = signal;
        void exhaustive;
        return;
      }
    }
  }

  // -- completion machines (§4.5) -----------------------------------------

  /** Every deferral condition, in T3's order. */
  private onIdle(raw: unknown): void {
    const turnId = this.state.activeTurnId;
    if (turnId === undefined) {
      return;
    }
    const cancellation = this.state.cancellation;
    if (cancellation !== undefined && cancellation.turnId === turnId) {
      cancellation.deferredIdle = true;
      return;
    }
    // A Stop of this turn failed before the stream said the run was over, and
    // now it has: the turn ends as that Stop would have ended it.
    if (this.state.failedStopTurnId === turnId) {
      this.endFailedStopTurn(turnId);
      return;
    }
    const admission = this.state.promptAdmission;
    if (admission !== undefined && admission.turnId === turnId) {
      admission.idleDuringAdmission = { turnId, raw };
      void this.runPromptAdmissionRecovery(admission);
      return;
    }
    if (this.state.awaitingBusyAfterInterruption) {
      return;
    }
    if (this.state.reconcileIdleStatus) {
      this.scheduleIdleReconciliation(turnId, raw);
      return;
    }
    this.completeTurn(turnId, this.state.promptGeneration, raw);
  }

  private cancelIdleReconciliation(): void {
    const pending = this.state.pendingIdleReconciliation;
    if (pending !== undefined) {
      pending.cancelled = true;
      this.state.pendingIdleReconciliation = undefined;
    }
  }

  /**
   * Machine (2). On an idle for the active turn, poll `GET /session/status`
   * with a 1 s timeout and one retry: a **missing entry counts as idle**
   * (fixtures README observation 7), `busy`/`retry` abandons unless a newer
   * idle marked it dirty, and undecidable emits one `runtime.warning` and
   * backs off `min(250·2^n, 5000)`.
   */
  private scheduleIdleReconciliation(turnId: string, raw: unknown): void {
    const existing = this.state.pendingIdleReconciliation;
    if (
      existing !== undefined &&
      existing.turnId === turnId &&
      existing.promptGeneration === this.state.promptGeneration
    ) {
      existing.raw = raw;
      existing.dirty = true;
      return;
    }
    this.cancelIdleReconciliation();
    const pending: OpenCodeIdleReconciliation = {
      turnId,
      promptGeneration: this.state.promptGeneration,
      raw,
      warned: false,
      dirty: false,
      running: true,
      cancelled: false
    };
    this.state.pendingIdleReconciliation = pending;
    void this.runIdleReconciliation(pending);
  }

  private async runIdleReconciliation(pending: OpenCodeIdleReconciliation): Promise<void> {
    let attempt = 0;
    try {
      while (this.state.pendingIdleReconciliation === pending && !pending.cancelled) {
        if (
          this.closed ||
          this.state.activeTurnId !== pending.turnId ||
          this.state.awaitingBusyAfterInterruption ||
          this.state.promptGeneration !== pending.promptGeneration
        ) {
          this.state.pendingIdleReconciliation = undefined;
          return;
        }
        const status = await this.pollSessionStatus();
        if (
          this.state.pendingIdleReconciliation !== pending ||
          pending.cancelled ||
          this.state.activeTurnId !== pending.turnId ||
          this.state.promptGeneration !== pending.promptGeneration
        ) {
          return;
        }
        if (status.kind === "idle") {
          this.state.pendingIdleReconciliation = undefined;
          this.completeTurn(pending.turnId, pending.promptGeneration, pending.raw);
          return;
        }
        if (status.kind === "busy") {
          if (pending.dirty) {
            pending.dirty = false;
            continue;
          }
          this.state.pendingIdleReconciliation = undefined;
          return;
        }
        if (!pending.warned) {
          pending.warned = true;
          this.emit({
            ...this.base({ turnId: pending.turnId }),
            type: "runtime.warning",
            payload: {
              message: "OpenCode turn completion is waiting for session status.",
              detail: status.detail ?? "session.status returned missing or invalid data."
            }
          });
        }
        await this.backoff(backoffMs(attempt, 250, 5_000));
        attempt += 1;
      }
    } finally {
      if (this.state.pendingIdleReconciliation === pending) {
        this.state.pendingIdleReconciliation = undefined;
      }
    }
  }

  private async pollSessionStatus(): Promise<{
    kind: "idle" | "busy" | "unknown";
    detail?: string;
  }> {
    for (let attempt = 0; attempt < 2; attempt += 1) {
      try {
        const map = await this.client.get<SessionStatusMap>(openCodeRoutes.sessionStatus, {
          timeoutMs: 1_000
        });
        if (!isRecord(map)) {
          return { kind: "unknown", detail: "session.status returned a non-object body." };
        }
        const entry = map[this.state.openCodeSessionId];
        // A missing entry IS idle — an idle session is simply absent from the
        // map (fixtures README observation 7).
        if (entry === undefined || entry.type === "idle") {
          return { kind: "idle" };
        }
        if (entry.type === "busy" || entry.type === "retry") {
          return { kind: "busy" };
        }
        return { kind: "unknown", detail: `unrecognised status '${String(entry.type)}'` };
      } catch (error) {
        if (attempt === 1) {
          return {
            kind: "unknown",
            detail: error instanceof Error ? error.message : String(error)
          };
        }
      }
    }
    return { kind: "unknown" };
  }

  /**
   * Machine (3). For **idle arriving before `promptAsync` returns**: confirm
   * the user message exists via `GET /session/{id}/message/{msgId}`, poll
   * status, and require **two consecutive idle confirmations** before
   * completing. After five attempts it hard-fails with
   * `turn.completed {state:"failed"}` plus `runtime.error {transport_error}`
   * — which is also the terminal path for fixtures README observation 14, a
   * prompt admitted, gone busy, gone idle and produced nothing at all.
   */
  private async runPromptAdmissionRecovery(admission: OpenCodePromptAdmission): Promise<void> {
    if (admission.recovering || admission.cancelled) {
      return;
    }
    admission.recovering = true;
    try {
      for (let attempt = 0; attempt < ADMISSION_MAX_ATTEMPTS; attempt += 1) {
        if (!this.admissionStillCurrent(admission)) {
          return;
        }
        if (!admission.messageObserved) {
          const seen = await this.confirmUserMessage(admission.messageId);
          if (!this.admissionStillCurrent(admission)) {
            return;
          }
          if (seen) {
            admission.messageObserved = true;
            this.state.messageRoleById.set(admission.messageId, "user");
            this.state.textPartsByMessageId.delete(admission.messageId);
          }
        }

        // A native command's response only arrives once generation finished,
        // so its receipt — not a submit cap — is what proves admission.
        if (admission.requiresMessageReceipt && !admission.accepted) {
          await this.backoff(backoffMs(attempt, 250, 2_000));
          continue;
        }
        if (!admission.accepted) {
          await this.backoff(backoffMs(attempt, 250, 2_000));
          continue;
        }

        const status = await this.pollSessionStatus();
        if (!this.admissionStillCurrent(admission)) {
          return;
        }
        if (status.kind === "busy") {
          admission.busyObserved = true;
          admission.idleStatusConfirmations = 0;
          this.state.awaitingBusyAfterInterruption = false;
          this.state.promptAdmission = undefined;
          return;
        }
        const idle = admission.idleDuringAdmission ?? admission.priorIdle;
        if (
          status.kind === "idle" &&
          idle !== undefined &&
          (admission.messageObserved || admission.busyObserved)
        ) {
          this.state.promptAdmission = undefined;
          this.state.awaitingBusyAfterInterruption = false;
          this.scheduleIdleReconciliation(admission.turnId, idle.raw);
          return;
        }
        if (status.kind === "idle" && admission.messageObserved) {
          admission.idleStatusConfirmations += 1;
          if (admission.idleStatusConfirmations >= 2) {
            this.state.promptAdmission = undefined;
            this.state.awaitingBusyAfterInterruption = false;
            this.completeTurn(admission.turnId, admission.generation, {
              type: "session.status.recovered"
            });
            return;
          }
        } else if (status.kind !== "idle") {
          admission.idleStatusConfirmations = 0;
        }
        await this.backoff(backoffMs(attempt, 250, 2_000));
      }
      await this.failPromptAdmission(admission);
    } finally {
      admission.recovering = false;
    }
  }

  private admissionStillCurrent(admission: OpenCodePromptAdmission): boolean {
    return (
      !this.closed &&
      this.state.promptAdmission === admission &&
      this.state.activeTurnId === admission.turnId &&
      this.state.promptGeneration === admission.generation &&
      !admission.cancelled
    );
  }

  private async confirmUserMessage(messageId: string): Promise<boolean> {
    try {
      const message = await this.client.get<OpenCodeMessageWithParts>(
        openCodeRoutes.message(this.state.openCodeSessionId, messageId),
        { timeoutMs: 1_000 }
      );
      return message?.info?.id === messageId && message.info.role === "user";
    } catch {
      return false;
    }
  }

  private async failPromptAdmission(admission: OpenCodePromptAdmission): Promise<void> {
    if (!this.admissionStillCurrent(admission)) {
      return;
    }
    const detail =
      "OpenCode accepted the prompt, but Orquester could not confirm its message or session status.";
    // The abort is an interrupt like a Stop's: a request that reaches the
    // thread while it runs, or after it before a new run says `busy`, is judged
    // on the server's word rather than shown to a run it may have ended.
    await this.asInterrupt(async () => {
      await this.abortSession(1_000).catch(() => undefined);
      const tokenUsage = takeTurnTokenUsage(this.state, false);
      this.state.promptAdmission = undefined;
      this.state.activeTurnId = undefined;
      this.state.activeAgent = undefined;
      this.state.activeVariant = undefined;
      // What the aborted run still sends is its leftovers, as after a Stop —
      // which this replaces, if one was still lingering.
      this.state.interruptedTurnId = admission.turnId;
      this.state.reconcileIdleStatus = true;
      this.state.awaitingBusyAfterInterruption = false;
      this.updateRecord({ status: "error", lastError: detail }, { activeTurnId: true });
      // Every child, a background one too: the abort above is 1.18.32's
      // `SessionRunState.cancel`, which cancels the session's background jobs
      // (read from the source) — unlike a turn that fails on its own.
      this.closeChildAgents(detail);
      this.emit({
        ...this.base({ turnId: admission.turnId }),
        type: "turn.completed",
        payload: { state: "failed", errorMessage: detail, tokenUsage }
      });
      this.emit({
        ...this.base({ turnId: admission.turnId }),
        type: "runtime.error",
        payload: { message: detail, class: "transport_error" }
      });
    });
  }

  private completeTurn(turnId: string, generation: number, raw: unknown): void {
    if (this.state.activeTurnId !== turnId || this.state.promptGeneration !== generation) {
      return;
    }
    // The run of a turn whose Stop failed is over — the server's status said
    // so (Machine 2 after a reconnect, the admission's recovery): the turn
    // ends as that Stop would have ended it, as when its idle says so
    // (`onIdle`).
    if (this.state.failedStopTurnId === turnId) {
      this.endFailedStopTurn(turnId);
      return;
    }
    const usage = this.state.turnTokenUsage;
    const costUsd = usage?.costUsd ?? 0;
    const tokenUsage = takeTurnTokenUsage(this.state, true);
    this.state.activeTurnId = undefined;
    this.state.activeAgent = undefined;
    this.state.activeVariant = undefined;
    this.endInterruptionBefore(turnId);
    this.state.lastSessionErrorMessage = undefined;
    for (const requestId of this.state.autoRepliedRequestIds) {
      this.state.emittedTerminalRequestIds.add(requestId);
    }
    this.state.autoRepliedRequestIds.clear();
    this.cancelIdleReconciliation();
    this.updateRecord({ status: "ready" }, { activeTurnId: true });
    void this.recoverPendingRequests();
    this.emit({
      ...this.base({ turnId, raw }),
      type: "turn.completed",
      payload: {
        state: "completed",
        tokenUsage,
        ...(costUsd > 0 ? { totalCostUsd: costUsd } : {})
      }
    });
  }

  private failActiveTurn(message: string): void {
    const turnId = this.state.activeTurnId;
    this.cancelIdleReconciliation();
    const tokenUsage = turnId !== undefined ? takeTurnTokenUsage(this.state, false) : undefined;
    this.state.activeTurnId = undefined;
    this.state.activeAgent = undefined;
    this.state.activeVariant = undefined;
    this.state.reconcileIdleStatus = false;
    if (turnId !== undefined) {
      this.endInterruptionBefore(turnId);
    }
    this.updateRecord(
      { status: turnId !== undefined ? "ready" : "error", lastError: message },
      { activeTurnId: true }
    );
    // A run in the background outlives the failure: 1.18.32 cancels its job
    // only through `SessionRunState.cancel` — a Stop, a session stop, a failed
    // admission's abort — and this sends none (`closeLiveChildAgents`).
    this.closeChildAgents(message, "foreground");
    void this.recoverPendingRequests();
    if (turnId !== undefined) {
      this.emit({
        ...this.base({ turnId }),
        type: "turn.completed",
        payload: { state: "failed", errorMessage: message, ...(tokenUsage ? { tokenUsage } : {}) }
      });
      // The failure was the turn's, not the session's: OpenCode's session
      // lives on, and so does any run in the background — which the roster
      // reads as interrupted, and the thread's commands refuse, while the
      // session reads `error`. So it goes back to `ready`, as Claude's and
      // Grok's do after every settled turn; the turn stays `failed`, and the
      // `runtime.error` the frame raised keeps the reason on the timeline.
      this.emit({
        ...this.base({ turnId }),
        type: "session.state.changed",
        payload: { state: "ready", reason: "turn:failed" }
      });
    }
  }

  /**
   * `turnId` has settled, and it is not the turn a Stop interrupted: that
   * turn's run ended before this one's began, so the Stop's leftovers are
   * over and nothing of it may keep dropping the parent's output
   * (`suppressInterruptedOutput` in `normalize.ts`) — a background answer that
   * wakes the parent later included, whose reply would otherwise never be
   * written. Every path a turn settles by calls it: only `completeTurn` used
   * to clear these, so a later turn that failed (a rate limit, say) left the
   * Stop's id behind for good. The interrupted turn's own settle keeps them,
   * as does a submit the server refused (`rollbackAdmission`): no run began.
   */
  private endInterruptionBefore(turnId: string): void {
    if (this.state.interruptedTurnId === turnId) {
      return;
    }
    endInterruption(this.state);
  }

  // -- requests -----------------------------------------------------------

  /**
   * Full access answers every ask **`once`**, never `always` (§4.3): an
   * `always` is stored per directory and fixture 04 shows it silencing the ask
   * in a brand-new session on the same server — which would widen a supervised
   * thread sharing this project's server.
   */
  private async autoReplyOnce(request: OpenCodePermissionRequest, raw: unknown): Promise<void> {
    try {
      await this.client.post<unknown>(openCodeRoutes.permissionReply(request.id), {
        timeoutMs: AGENT_HOST_DEADLINES.submitMs,
        body: { reply: "once" }
      });
    } catch (error) {
      this.deps.ctx.logger.warn("opencode auto-approval failed; falling back to the card", {
        threadId: this.state.threadId,
        requestId: request.id,
        error: error instanceof Error ? error.message : String(error)
      });
      if (this.closed) {
        // The stop settled every card it knew of; a card now would outlive it.
        return;
      }
      // Fall back to the dialog, built by exactly the code the supervised path
      // uses and never answered `once` again — after an interrupt, held for
      // the server's word on its asker like any request (`openPermissionCard`).
      this.state.autoRepliedRequestIds.delete(request.id);
      this.state.resolvedRequestIds.delete(request.id);
      const result = openPermissionCard(this.state, request, raw, this.normalizeContext());
      for (const event of result.events) {
        this.emit(event);
      }
      for (const signal of result.signals) {
        this.handleSignal(signal);
      }
    }
  }

  /**
   * A request that reached the thread while an interrupt was ending its runs,
   * or after one before any run has said `busy` (`holdsRequests` in
   * `normalize.ts`). Its asker may be one the abort ended — its frame reached
   * the stream late — or one the abort never reached, which waits on it for
   * good unless it is shown. So once every abort in flight is over — a failed
   * Stop's end's too (`abortsSettled`) — the server is asked (`askerWaits`): a
   * request whose asker still waits is shown as any would be
   * (`openHeldRequest`); one whose asker is gone writes no card and is
   * rejected on the wire, which releases what an older server kept listed
   * (fixtures README observation 11). A request answered elsewhere meanwhile
   * is dropped from the hold by its terminal frame, and nothing is done here.
   */
  private async judgeHeldRequest(held: OpenCodeHeldRequest, raw: unknown): Promise<void> {
    const requestId = held.request.id;
    for (let round = 0; ; round += 1) {
      // The abort is what ends an asker: ask only once every abort is over.
      await this.abortsSettled();
      if (this.closed || !this.state.heldRequestIds.has(requestId)) {
        return;
      }
      const interruptsBefore = this.interruptsBegun;
      const waits = await this.askerWaits(held);
      if (this.closed || !this.state.heldRequestIds.has(requestId)) {
        return;
      }
      // An interrupt that began while the server answered — under way still,
      // or already over — may have ended the asker: that answer is stale.
      if (this.interruptsBegun !== interruptsBefore && round < 2) {
        continue;
      }
      this.state.heldRequestIds.delete(requestId);
      if (waits) {
        const result = openHeldRequest(this.state, held, raw, this.normalizeContext());
        for (const event of result.events) {
          this.emit(event);
        }
        for (const signal of result.signals) {
          this.handleSignal(signal);
        }
        return;
      }
      // Nothing waits on it: no card, and its closing frame writes no row.
      this.state.emittedTerminalRequestIds.add(requestId);
      this.deps.ctx.logger.info("opencode request after an interrupt: its asker is gone; rejecting it", {
        threadId: this.state.threadId,
        requestId,
        sessionId: held.request.sessionID
      });
      await this.rejectOnTheWire(held.type, requestId);
      return;
    }
  }

  /**
   * Whether a held request's asker still waits on it, on the server's word
   * alone. Gone when the server no longer lists the request — 1.18.32 drops an
   * ask whose fiber an abort interrupted (fixtures README observation 29) — or
   * when the asker's session runs nothing, so nothing can wait on it: an older
   * server keeps such an ask listed (fixture 06), idle. A read that fails
   * decides nothing: the request is shown unless the other read says its
   * asker is gone. Shown, it is a card the user answers — a reply to a gone
   * request settles locally (`respondToApproval`, `respondToUserInput`) —
   * never a reject sent on their behalf without the server's word, which
   * 1.18.32 applies to every other ask of that session too
   * (`Permission.reply`).
   */
  private async askerWaits(held: OpenCodeHeldRequest): Promise<boolean> {
    const [listed, statuses] = await Promise.all([
      this.client
        .get<unknown>(
          held.type === "permission" ? openCodeRoutes.permissions : openCodeRoutes.questions,
          { timeoutMs: 2_000 }
        )
        .then(
          (rows) => (Array.isArray(rows) ? (rows as unknown[]) : undefined),
          () => undefined
        ),
      this.readSessionStatuses()
    ]);
    if (
      listed !== undefined &&
      !listed.some((row) => isRecord(row) && row.id === held.request.id)
    ) {
      return false;
    }
    return statuses === undefined || runsIn(statuses, held.request.sessionID);
  }

  /**
   * A child whose run the adapter ended reported that it goes on
   * (`reportChildRun` in `normalize.ts`). Once every abort that may end it is
   * over — every interrupt, and the descendant abort a failed Stop's end
   * sends (`abortsSettled`) — the server says whether its session still runs,
   * and check `checkId` settles it (`settleChildSurvival`): a survivor is
   * relaunched. A read that fails relaunches it too: never let a deploy kill
   * running work.
   */
  private async judgeChildSurvival(childId: string, checkId: number): Promise<void> {
    for (let round = 0; ; round += 1) {
      await this.abortsSettled();
      if (this.closed) {
        return;
      }
      const interruptsBefore = this.interruptsBegun;
      const statuses = await this.readSessionStatuses();
      if (this.closed) {
        return;
      }
      // An abort that began while the server answered — a Stop's, or a failed
      // Stop's end's — may have ended the child: that answer is stale.
      if (this.interruptsBegun !== interruptsBefore && round < 2) {
        continue;
      }
      const running = statuses === undefined || runsIn(statuses, childId);
      for (const event of settleChildSurvival(this.state, childId, checkId, running, this.normalizeContext())) {
        this.emit(event);
      }
      return;
    }
  }

  /** `GET /session/status`, or `undefined` when the server cannot say. */
  private async readSessionStatuses(): Promise<SessionStatusMap | undefined> {
    return await this.client
      .get<SessionStatusMap>(openCodeRoutes.sessionStatus, { timeoutMs: 2_000 })
      .then(
        (map) => (isRecord(map) ? map : undefined),
        () => undefined
      );
  }

  /** Release a request nobody will answer: a permission `reject`, a question's reject route. */
  private async rejectOnTheWire(type: OpenCodeHeldRequest["type"], requestId: string): Promise<void> {
    await (
      type === "permission"
        ? this.client.post<unknown>(openCodeRoutes.permissionReply(requestId), {
            timeoutMs: 2_000,
            body: { reply: "reject" }
          })
        : this.client.post<unknown>(openCodeRoutes.questionReject(requestId), { timeoutMs: 2_000 })
    ).catch(() => undefined);
  }

  /**
   * Re-open anything `GET /permission` and `GET /question` still hold that we
   * are not tracking, and close anything we track that the server has already
   * forgotten. Best effort; a failure only shrinks the sweep.
   */
  private async recoverPendingRequests(): Promise<void> {
    if (this.closed) {
      return;
    }
    try {
      const [permissions, questions] = await Promise.all([
        this.client
          .get<OpenCodePermissionRequest[]>(openCodeRoutes.permissions, { timeoutMs: 2_000 })
          .catch(() => [] as OpenCodePermissionRequest[]),
        this.client
          .get<OpenCodeQuestionRequest[]>(openCodeRoutes.questions, { timeoutMs: 2_000 })
          .catch(() => [] as OpenCodeQuestionRequest[])
      ]);
      const livePermissions = new Set(
        (Array.isArray(permissions) ? permissions : [])
          .filter((request) => this.state.relatedSessionIds.has(request.sessionID))
          .map((request) => request.id)
      );
      const liveQuestions = new Set(
        (Array.isArray(questions) ? questions : [])
          .filter((request) => this.state.relatedSessionIds.has(request.sessionID))
          .map((request) => request.id)
      );
      for (const [requestId] of [...this.state.pendingPermissions]) {
        if (!livePermissions.has(requestId)) {
          const out = new NormalizerEmitter(this.state, this.normalizeContext());
          emitTerminalPermission(this.state, requestId, undefined, undefined, out);
          for (const event of out.events) {
            this.emit(event);
          }
        }
      }
      for (const [requestId] of [...this.state.pendingQuestions]) {
        if (!liveQuestions.has(requestId)) {
          const out = new NormalizerEmitter(this.state, this.normalizeContext());
          emitTerminalQuestion(this.state, requestId, undefined, undefined, out);
          for (const event of out.events) {
            this.emit(event);
          }
        }
      }
    } catch {
      // Recovery is best effort by construction.
    }
  }

  /**
   * A request event from a session we have not yet linked to this thread.
   * Walk `parentID` up to 32 steps.
   *
   * **Every** retry chain is capped, asked-events included. T3 could retry an
   * ask forever because its server was per *thread*, so a foreign session's
   * frame could not appear; Orquester's server is per **project** (§3.2), so
   * every thread's `GET /event` sees every co-tenant thread's frames. An
   * uncapped chain therefore meant: thread B opens an approval card, thread A
   * polls `GET /session/{B}` every 5 s **for the rest of its life**, one live
   * chain per foreign ask, with a map key that is never released.
   *
   * A root whose id is not ours is a definitive answer — that ask belongs to
   * another thread — so it gives up at once rather than retrying at all.
   */
  private async resolveAncestry(sessionId: string, raw: OpenCodeRawEvent): Promise<void> {
    const key = `${raw.type}:${sessionId}`;
    const attempt = this.ancestryAttempts.get(key) ?? 0;
    const terminal = raw.type !== "permission.asked" && raw.type !== "question.asked";
    const limit = terminal ? ANCESTRY_TERMINAL_MAX_ATTEMPTS : ANCESTRY_ASKED_MAX_ATTEMPTS;
    if (attempt >= limit) {
      this.ancestryAttempts.delete(key);
      return;
    }
    this.ancestryAttempts.set(key, attempt + 1);

    const outcome = await this.resolveSessionRoot(sessionId);
    if (this.closed) {
      this.ancestryAttempts.delete(key);
      return;
    }
    if (outcome === "descendant") {
      this.ancestryAttempts.delete(key);
      const result = normalizeOpenCodeEvent(this.state, raw, this.normalizeContext());
      for (const event of result.events) {
        this.emit(event);
      }
      for (const signal of result.signals) {
        if (signal.kind !== "ancestry-probe") {
          this.handleSignal(signal);
        }
      }
      return;
    }
    if (outcome === "foreign") {
      // A fully-walked tree with a different root: retrying cannot change it.
      this.ancestryAttempts.delete(key);
      return;
    }
    // "unknown" — the walk could not complete (a transient read, a session not
    // yet visible). Back off and try again, within the cap.
    await this.backoff(backoffMs(attempt, 250, 5_000));
    if (this.closed) {
      this.ancestryAttempts.delete(key);
      return;
    }
    void this.resolveAncestry(sessionId, raw);
  }

  /**
   * Walk a session's `parentID` chain, distinguishing the three answers a
   * retry loop needs:
   *
   * - `descendant` — it belongs to this thread;
   * - `foreign` — the walk completed and the root is somebody else's, or the
   *   session is gone. Definitive: retrying cannot change it;
   * - `unknown` — the walk could not complete (a transient read error, a
   *   cycle, the 32-step cap). Only this one is worth a retry.
   */
  private async resolveSessionRoot(
    candidate: string
  ): Promise<"descendant" | "foreign" | "unknown"> {
    const seen = new Set<string>();
    let sessionId: string | undefined = candidate;
    for (let depth = 0; sessionId !== undefined && depth < 32; depth += 1) {
      if (this.state.relatedSessionIds.has(sessionId)) {
        addRelated(this.state, candidate);
        return "descendant";
      }
      if (seen.has(sessionId)) {
        return "unknown";
      }
      seen.add(sessionId);
      try {
        const info: OpenCodeSessionInfo = await this.client.get<OpenCodeSessionInfo>(
          openCodeRoutes.session(sessionId),
          { timeoutMs: 2_000 }
        );
        sessionId = typeof info?.parentID === "string" ? info.parentID : undefined;
      } catch (error) {
        // A confirmed 404 is an answer: that session does not exist here.
        return isOpenCodeNotFound(error) ? "foreign" : "unknown";
      }
    }
    // The chain ended at a root that is not ours — a co-tenant thread's
    // session on this project's shared server.
    return sessionId === undefined ? "foreign" : "unknown";
  }

  async respondToApproval(
    requestId: string,
    decision: ApprovalDecision,
    options?: ApprovalResponseOptions
  ): Promise<void> {
    const reply = toOpenCodePermissionReply(decision);
    // A redirect rejects WITH a message: OpenCode hands it to the model as the
    // user's correction and keeps the loop going for the steer that follows,
    // where a bare reject stops the loop as a refusal of the work. A child
    // session's request gets the user's own words: no steer reaches it.
    const feedback = reply === "reject" ? approvalFeedbackText(options?.feedback) : undefined;
    const message =
      feedback ?? (reply === "reject" && options?.redirect === true ? APPROVAL_REDIRECT_MESSAGE : undefined);
    try {
      await this.client.post<unknown>(openCodeRoutes.permissionReply(requestId), {
        timeoutMs: AGENT_HOST_DEADLINES.submitMs,
        body: { reply, ...(message !== undefined ? { message } : {}) }
      });
    } catch (error) {
      if (!isOpenCodeNotFound(error)) {
        throw error;
      }
      // The provider already forgot it (an abort orphans the request —
      // fixtures README observation 11). Settle the card locally.
    }
    this.state.resolvedRequestIds.add(requestId);
    const out = new NormalizerEmitter(this.state, this.normalizeContext());
    emitTerminalPermission(this.state, requestId, decision, undefined, out);
    for (const event of out.events) {
      this.emit(event);
    }
  }

  async respondToUserInput(requestId: string, answers: Record<string, unknown>): Promise<void> {
    const request = this.state.pendingQuestions.get(requestId);
    const rejected = Object.keys(answers).length === 0;
    try {
      if (rejected) {
        // `POST /question/{id}/reject` works and is what `/dismiss` wants —
        // T3 never calls it (fixtures README observation, question notes).
        await this.client.post<unknown>(openCodeRoutes.questionReject(requestId), {
          timeoutMs: AGENT_HOST_DEADLINES.submitMs
        });
      } else {
        await this.client.post<unknown>(openCodeRoutes.questionReply(requestId), {
          timeoutMs: AGENT_HOST_DEADLINES.submitMs,
          body: { answers: toQuestionAnswers(request, answers) }
        });
      }
    } catch (error) {
      if (!isOpenCodeNotFound(error)) {
        throw error;
      }
    }
    this.state.resolvedRequestIds.add(requestId);
    const out = new NormalizerEmitter(this.state, this.normalizeContext());
    emitTerminalQuestion(
      this.state,
      requestId,
      rejected ? undefined : toQuestionAnswers(request, answers),
      undefined,
      out
    );
    for (const event of out.events) {
      this.emit(event);
    }
  }

  /**
   * §4.1 "settle before interrupt". Every pending approval and user-input
   * request is resolved with `cancel` and emitted **before** the interrupt
   * reaches the provider. Two reasons, both load-bearing: a transport that
   * answers server requests inline is blocked by an open prompt, and — proven
   * by fixture 06 — an aborted turn leaves its request **open forever** in
   * `GET /permission`, so without this the next recovery sweep re-opens a card
   * for a turn that no longer exists.
   *
   * *differs from T3:* the reject is also sent to the server, not only emitted
   * locally, so the orphan is actually released rather than merely ignored.
   */
  private async settlePendingRequests(): Promise<void> {
    const permissions = [...this.state.pendingPermissions.keys()];
    const questions = [...this.state.pendingQuestions.keys()];
    const out = new NormalizerEmitter(this.state, this.normalizeContext());
    // Withdrawn: nobody answered these cards — "Request cancelled" /
    // "Question cancelled", never "Approval resolved" / "User input submitted".
    for (const requestId of permissions) {
      this.state.resolvedRequestIds.add(requestId);
      emitTerminalPermission(this.state, requestId, "cancel", undefined, out, true);
    }
    for (const requestId of questions) {
      this.state.resolvedRequestIds.add(requestId);
      emitTerminalQuestion(this.state, requestId, undefined, undefined, out, true);
    }
    for (const event of out.events) {
      this.emit(event);
    }
    await forEachLimited([...permissions], 8, async (requestId) => {
      await this.rejectOnTheWire("permission", requestId);
    });
    await forEachLimited([...questions], 8, async (requestId) => {
      await this.rejectOnTheWire("question", requestId);
    });
  }

  // -- turns ---------------------------------------------------------------

  /**
   * §12.1, again at every turn start (a reused session's too): a denied server whose name another
   * server's extends is denied by its DISCONNECT alone (no `<name>_*` rule), and anything that
   * reconnects it on the shared instance (a reload, another registration) would undeny it — so the
   * disconnect is re-asserted (idempotent). One that cannot be disconnected now takes its rule
   * after all (fail closed), sent with the session's ruleset; a failure to send it fails the turn.
   */
  private async reassertDenials(): Promise<void> {
    if (this.deniedServers.length === 0) return;
    const ruled = await resolveOpenCodeDenials(this.client, this.deniedServers, this.deps.ctx.logger);
    const added = ruled.filter((name) => !this.deniedRules.includes(name));
    if (added.length === 0) return;
    const deniedRules = [...this.deniedRules, ...added];
    await this.client.patch<unknown>(openCodeRoutes.session(this.state.openCodeSessionId), {
      timeoutMs: AGENT_HOST_DEADLINES.sessionOpenMs,
      body: {
        permission: withSessionToolRules(buildOpenCodePermissionRules(this.state.runtimeMode), {
          isolate: this.isolateSessionTools,
          ...(this.sessionTools !== undefined ? { own: this.sessionTools } : {}),
          deny: deniedRules
        })
      } satisfies UpdateSessionBody
    });
    // Recorded only once OpenCode has it: a failed send is tried again at the next turn start.
    this.deniedRules = deniedRules;
  }

  async sendTurn(input: SendTurnInput): Promise<SendTurnResult> {
    const selection = input.modelSelection ?? { model: this.lastModelSlug };
    const parsedModel = parseOpenCodeModelSlug(selection.model);
    if (parsedModel === null) {
      throw new Error("OpenCode model selection must use the 'provider/model' format.");
    }
    this.lastModelSlug = selection.model;
    // A model switch moves the meter's denominator with it; a model the
    // catalogue never described clears it, so the ring disappears rather than
    // measuring against the previous model's window.
    const contextMaxTokens = this.contextLimits.get(selection.model);
    if (contextMaxTokens === undefined) {
      delete this.state.contextMaxTokens;
    } else {
      this.state.contextMaxTokens = contextMaxTokens;
    }

    const { parts: fileParts, pathLines } = await this.splitAttachments(input.attachments);
    const text = appendAttachmentPathLines(input.input.trim(), pathLines);
    if (text.length === 0 && fileParts.length === 0) {
      throw new Error("OpenCode turns require text input or at least one attachment.");
    }
    await this.reassertDenials();

    // §4.6.5(c): a prompt matching `^/name( args)?$` whose name is in a
    // FRESHLY fetched `command.list` is dispatched natively; a name that is
    // not in the list falls through to an ordinary prompt.
    const commandMatch = /^\/([^\s/]+)(?:\s+([\s\S]*))?$/.exec(text);
    const nativeCommand =
      commandMatch === null ? undefined : await this.lookupCommand(commandMatch[1] ?? "");

    return await this.promptLock.run(async () => {
      // A Stop under way — from its first step, the withdrawn cards — ends
      // before a prompt opens a turn it would otherwise abort unannounced.
      await this.interruptsSettled();
      if (this.closed) {
        throw new Error("OpenCode session is closed.");
      }

      // A sendTurn while a turn is active is a STEER: OpenCode queues the
      // prompt into the running session, so the active turn id is reused
      // (§4.1 "Steering") — a turn a background answer woke included, whose
      // run the prompt joins as it would any. A new turn is NAMED by the
      // OpenCode id of the prompt that opens it — OpenCode keeps a
      // client-minted `messageID` verbatim (fixtures README observations 8
      // and 15) — so the id the fold keeps is the provider's own and a rewind
      // finds the turn again in `GET /session/:id/message`, across a host
      // restart too (§5.5).
      const steeringTurnId = this.state.activeTurnId;
      if (steeringTurnId !== undefined && steeringTurnId === this.state.failedStopTurnId) {
        // A steer into the turn a failed Stop left running is the user taking
        // it back: that Stop is over. The run's end completes the turn as any
        // (its children run on), and a later Stop is a fresh one — even if
        // the server refuses this prompt, which leaves the run going as it was.
        endInterruption(this.state);
      }
      const messageId = mintOpenCodeMessageId();
      const turnId = steeringTurnId ?? messageId;
      // Claimed before it is sent: a reply to it is this turn's, never one
      // the server started on its own (`claimReply`).
      claimPrompt(this.state, messageId);
      const agent =
        selectedOption(selection, "agent") ??
        (input.interactionMode === "plan" ? "plan" : undefined);
      const variant = selectedOption(selection, "variant");

      const priorReconciliation = this.state.pendingIdleReconciliation;
      const priorIdle =
        priorReconciliation !== undefined
          ? { turnId: priorReconciliation.turnId, raw: priorReconciliation.raw }
          : undefined;
      this.cancelIdleReconciliation();

      // Read before the turn opens, which may start a wait for a new busy: a
      // steer the server refuses restores it (`rollbackAdmission`).
      const priorAwaitingBusy = this.state.awaitingBusyAfterInterruption;
      let generation: number;
      if (steeringTurnId === undefined) {
        generation = openTurn(this.state, turnId);
      } else {
        // A steer joins the running turn: a new admission generation, the
        // turn's usage and its wait kept.
        generation = this.state.promptGeneration + 1;
        this.state.promptGeneration = generation;
        this.state.lastSessionErrorMessage = undefined;
      }
      const admission: OpenCodePromptAdmission = {
        generation,
        turnId,
        messageId,
        requiresMessageReceipt: nativeCommand !== undefined,
        messageObserved: false,
        busyObserved: false,
        accepted: false,
        cancelled: false,
        idleStatusConfirmations: 0,
        ...(priorIdle !== undefined ? { priorIdle } : {}),
        priorAwaitingBusy,
        recovering: false
      };
      this.state.promptAdmission = admission;
      this.state.activeAgent = agent;
      this.state.activeVariant = variant;
      this.state.turnTokenUsage?.promptMessageIds.add(messageId);

      this.updateRecord(
        { status: "running", activeTurnId: turnId, model: selection.model },
        { lastError: true }
      );
      if (steeringTurnId === undefined) {
        this.emit({
          ...this.base({ turnId }),
          type: "turn.started",
          payload: {
            model: selection.model,
            ...(variant !== undefined ? { effort: variant } : {})
          }
        });
      }

      try {
        if (nativeCommand !== undefined) {
          await this.submitCommand({
            messageId,
            command: nativeCommand.name,
            args: commandMatch?.[2] ?? "",
            model: `${parsedModel.providerID}/${parsedModel.modelID}`,
            agent,
            variant,
            parts: fileParts,
            admission
          });
        } else {
          await this.submitPrompt({
            messageId,
            model: parsedModel,
            agent,
            variant,
            text,
            parts: fileParts
          });
        }
      } catch (error) {
        this.rollbackAdmission(admission, steeringTurnId, error);
        throw error;
      }

      admission.accepted = true;
      if (admission.messageObserved) {
        const idle = admission.idleDuringAdmission;
        this.state.promptAdmission = undefined;
        this.state.awaitingBusyAfterInterruption = false;
        if (idle !== undefined) {
          this.scheduleIdleReconciliation(idle.turnId, idle.raw);
        }
      } else {
        void this.runPromptAdmissionRecovery(admission);
      }

      return { turnId, resumeCursor: this.resumeCursor };
    });
  }

  private async submitPrompt(input: {
    messageId: string;
    model: ParsedModelSlug;
    agent: string | undefined;
    variant: string | undefined;
    text: string;
    parts: OpenCodePartInput[];
  }): Promise<void> {
    const body: PromptAsyncBody = {
      messageID: input.messageId,
      model: input.model,
      ...(input.agent !== undefined ? { agent: input.agent } : {}),
      ...(input.variant !== undefined ? { variant: input.variant } : {}),
      // OpenCode appends this after its own agent/provider prompts.
      // The "Orquester" block (design 2026-10-14 §1.4) rides the same field:
      // OpenCode keeps it on the message's `system`, never in its parts.
      system: withSessionToolInstructions(
        buildRuntimeInstructions(`${input.model.providerID}/${input.model.modelID}`),
        this.sessionTools,
        input.text
      ),
      parts: [
        ...(input.text.length > 0 ? [{ type: "text" as const, text: input.text }] : []),
        ...input.parts
      ]
    };
    // `prompt_async` answers 204 with an empty body: nothing in the response
    // identifies the turn, which is why the client-minted `messageID` is
    // load-bearing (fixtures README observation 8).
    await this.client.post<unknown>(openCodeRoutes.promptAsync(this.state.openCodeSessionId), {
      timeoutMs: AGENT_HOST_DEADLINES.submitMs,
      body
    });
  }

  /**
   * `session.command` is **blocking** — 4.5 s in fixture 11 — and returns the
   * finished assistant message, so it is bounded by the user-message receipt
   * rather than the submit cap. Its `command.executed.messageID` is the
   * *assistant* id, never the minted user one.
   */
  private async submitCommand(input: {
    messageId: string;
    command: string;
    args: string;
    model: string;
    agent: string | undefined;
    variant: string | undefined;
    parts: OpenCodePartInput[];
    admission: OpenCodePromptAdmission;
  }): Promise<void> {
    const body: SessionCommandBody = {
      messageID: input.messageId,
      command: input.command,
      arguments: input.args,
      model: input.model,
      ...(input.agent !== undefined ? { agent: input.agent } : {}),
      ...(input.variant !== undefined ? { variant: input.variant } : {}),
      parts: input.parts
    };
    const receipt = deferred<void>();
    const watcher = setInterval(() => {
      if (input.admission.messageObserved) {
        receipt.resolve();
      }
    }, 25);
    watcher.unref?.();
    try {
      await Promise.race([
        this.client.post<unknown>(openCodeRoutes.command(this.state.openCodeSessionId), {
          // The call blocks for the whole generation, so the deadline is the
          // liveness window, not the submit cap.
          timeoutMs: COMPACTION_TIMEOUT_MS,
          body
        }),
        withDeadline(receipt.promise, {
          label: "opencode session.command receipt",
          timeoutMs: AGENT_HOST_DEADLINES.submitMs,
          // `withDeadline` deliberately keeps its timer ref'd, so without a
          // signal this 10 s timer outlives every native slash-command turn
          // and delays the drain-restart the shutdown design depends on.
          signal: this.pumpAbort.signal
        })
      ]);
    } finally {
      clearInterval(watcher);
    }
  }

  private rollbackAdmission(
    admission: OpenCodePromptAdmission,
    steeringTurnId: string | undefined,
    error: unknown
  ): void {
    if (this.state.promptAdmission !== admission) {
      return;
    }
    this.state.promptAdmission = undefined;
    if (steeringTurnId !== undefined) {
      // A failed steer must not kill the turn that is still running.
      this.state.awaitingBusyAfterInterruption = admission.priorAwaitingBusy;
      const idle = admission.idleDuringAdmission ?? admission.priorIdle;
      if (idle !== undefined) {
        this.scheduleIdleReconciliation(idle.turnId, idle.raw);
      }
      this.emit({
        ...this.base({ turnId: admission.turnId }),
        type: "runtime.warning",
        payload: {
          message: "OpenCode refused the steering message.",
          detail: error instanceof Error ? error.message : String(error)
        }
      });
      return;
    }
    const message = error instanceof Error ? error.message : String(error);
    const tokenUsage = takeTurnTokenUsage(this.state, false);
    this.state.activeTurnId = undefined;
    this.state.activeAgent = undefined;
    this.state.activeVariant = undefined;
    this.updateRecord({ status: "ready" }, { activeTurnId: true });
    this.emit({
      ...this.base({ turnId: admission.turnId }),
      type: "turn.completed",
      payload: { state: "failed", errorMessage: message, tokenUsage }
    });
    this.emit({
      ...this.base({ turnId: admission.turnId }),
      type: "runtime.error",
      payload: {
        message,
        class: error instanceof OpenCodeHttpError ? "provider_error" : "transport_error"
      }
    });
  }

  private async lookupCommand(name: string): Promise<OpenCodeCommandRow | undefined> {
    if (name.length === 0) {
      return undefined;
    }
    try {
      const rows = await this.client.get<OpenCodeCommandRow[]>(openCodeRoutes.commands, {
        timeoutMs: AGENT_HOST_DEADLINES.submitMs
      });
      return (Array.isArray(rows) ? rows : []).find((row) => row.name === name);
    } catch {
      // A failed catalogue lookup falls through to an ordinary prompt: the CLI
      // decides what a slash command means (§4.6.5(c)).
      return undefined;
    }
  }

  /**
   * Split the refs into what OpenCode ingests natively — the four image mimes,
   * `text/*` and `application/pdf` under the cap, as `file` parts the server
   * reads off this host's disk — and what rides as a path line in the text
   * (§4.1, §4.5). A ref whose path cannot be resolved fails the turn, as it
   * does for Claude, Codex and Grok — a silently vanished file is the bug this
   * task removes.
   */
  private async splitAttachments(
    attachments: AttachmentRef[]
  ): Promise<{ parts: OpenCodePartInput[]; pathLines: AttachmentPathLine[] }> {
    const parts: OpenCodePartInput[] = [];
    const pathLines: AttachmentPathLine[] = [];
    const planned = planAttachments(attachments, ref => {
      const mime = ref.mimeType?.trim().toLowerCase() ?? "";
      return (ref.sizeBytes ?? 0) <= NATIVE_FILE_PART_MAX_BYTES &&
        (NATIVE_IMAGE_MIMES.has(mime) || mime.startsWith("text/") || mime === "application/pdf");
    });
    for (const { attachment, native, pathLabel } of planned) {
      const absolute = await this.deps.ctx.resolveAttachmentPath(this.state.threadId, attachment.id);
      const mime = attachment.mimeType?.trim().toLowerCase() ?? "";
      if (!native) {
        pathLines.push({ name: pathLabel, path: absolute });
        continue;
      }
      parts.push({
        type: "file",
        mime,
        filename: attachment.name,
        url: pathToFileURL(absolute).href
      });
    }
    return { parts, pathLines };
  }

  // -- interrupt and stop --------------------------------------------------

  /**
   * §4.5 Interrupt. `POST /session/{id}/abort` (10 s), **then** walk
   * `GET /session/{id}/children` and abort every descendant, concurrency 8,
   * cycle-guarded, 404s ignored. The acknowledgement arrives either as the
   * HTTP reply *or* as a `session.error` carrying `MessageAbortedError` —
   * fixture 06 shows the stream winning the race. Success emits
   * **`turn.aborted`**, not `turn.completed`.
   *
   * Interrupt is **turn-scoped**: a Stop aimed at a turn that is no longer the
   * active one is a no-op, so it cannot kill the next turn (§4.1). So is a
   * second Stop of a turn already interrupted — unless the first one's abort
   * failed before the stream said the run was over (`failedStopTurnId`): the
   * turn is still running on our books, and a retry is how the user stops it.
   * An abort whose request fails AFTER the stream said so — the run's idle
   * came while it was pending (`deferredIdle`) — ends the turn as any Stop
   * does (`settleStop`), and so does the run's end when it comes after the
   * failure: its idle, or the server's status (`endFailedStopTurn`). A steer
   * into that turn takes it back instead (`sendTurn`).
   */
  async interruptTurn(turnId?: string): Promise<void> {
    // An interrupt already under way — another Stop, a failed admission's
    // abort — ends what it reaches first; this one then acts on the thread
    // as it stands, turn-scoped as ever.
    await this.interruptsSettled();
    const activeTurnId = this.state.activeTurnId;
    if (turnId !== undefined && activeTurnId !== turnId) {
      return;
    }
    const target = turnId ?? activeTurnId;
    if (
      target !== undefined &&
      this.state.interruptedTurnId === target &&
      this.state.failedStopTurnId !== target
    ) {
      return;
    }

    // One interrupt from its first step: an ask that reaches the thread while
    // the parked cards are withdrawn below is judged after the abort too.
    await this.asInterrupt(async () => {
      // Settle first — see settlePendingRequests().
      await this.settlePendingRequests();

      this.cancelIdleReconciliation();
      if (target !== undefined) {
        this.state.interruptedTurnId = target;
      }
      this.state.failedStopTurnId = undefined;
      this.state.reconcileIdleStatus = true;
      this.state.awaitingBusyAfterInterruption = false;
      const admission = this.state.promptAdmission;
      if (admission !== undefined) {
        admission.cancelled = true;
      }

      const cancellation: OpenCodeCancellation = {
        ...(target !== undefined ? { turnId: target } : {}),
        deferredIdle: false
      };
      this.state.cancellation = cancellation;
      try {
        try {
          await this.abortSession(AGENT_HOST_DEADLINES.submitMs);
        } catch (error) {
          // The abort's request failed. If the stream has already said the
          // run is over — its idle came while the request was pending — the
          // Stop did its work: it ends the turn below as any Stop does.
          // Otherwise the turn is still the thread's, and the user's next Stop
          // of it tries again rather than finding it interrupted.
          if (!cancellation.deferredIdle) {
            if (target !== undefined && this.state.activeTurnId === target) {
              this.state.failedStopTurnId = target;
            }
            throw error;
          }
        }
        await this.abortDescendants();
        this.settleStop(target);
      } finally {
        if (this.state.cancellation === cancellation) {
          this.state.cancellation = undefined;
        }
      }
    });
  }

  /**
   * The run of a turn whose Stop failed is over — its idle came, or the
   * server's status says so (Machine 2): the turn ends as that Stop would have
   * ended it (`settleStop`), then its children are aborted on the server, as
   * the Stop would have. And that end is the idle after the interrupt
   * (`idleAfterInterrupt`): nothing of that run follows it, so the next
   * `busy` is a new run's (`endInterruptionAtNewRun`). An idle frame counts
   * only while the interruption lingers or an interrupt is under way
   * (`noteIdleAfterInterrupt`), and this one came while the stopped turn was
   * still the thread's: a lone `session.idle` (1.18.5's abort shape) or a
   * reconnect's status poll is the only word there is, and left uncounted it
   * kept the next woken run dropped and took the next turn's own abort for
   * the Stop's echo. A turn the user took back by a steer is no longer the
   * failed Stop's (`sendTurn`), and ends as any turn does.
   *
   * Unlike a Stop's, this abort comes after the children are closed, and
   * outside `asInterrupt`: it counts as an interrupt that begins
   * (`interruptsBegun`), and the judges wait for it (`descendantAborts`,
   * `abortsSettled`). A report of a child it is aborting, or an ask of one,
   * that arrives meanwhile is judged once it is over — or asked about again,
   * when the server answered while it began. Judged at once, the server's
   * `busy` from before that abort relaunched the child for a moment, until
   * the abort's own frames ended it again, and showed a card for an ask it
   * then ended.
   */
  private endFailedStopTurn(turnId: string): void {
    this.state.failedStopTurnId = undefined;
    this.cancelIdleReconciliation();
    this.settleStop(turnId);
    this.state.idleAfterInterrupt = true;
    this.interruptsBegun += 1;
    const aborting = this.abortDescendants().catch(() => undefined);
    this.descendantAborts.add(aborting);
    void aborting.then(() => {
      this.descendantAborts.delete(aborting);
    });
  }

  /**
   * What a Stop does once its abort took: every child closed and the turn
   * `turn.aborted`, the session back to `ready`.
   *
   * §6.2: "`/interrupt` is also the only way to stop background work, and it
   * stops all of it. It is addressed to the SESSION, not to a turn, so it is
   * valid with no turn running." The descendant abort before this already
   * killed the children provider-side; closing their roster rows is what lets
   * `backgroundLiveness` drop to null — without it the client's Stop button
   * stays on "Stopping…" forever. Runs on EVERY interrupt, with or without an
   * active turn, and is idempotent.
   */
  private settleStop(target: string | undefined): void {
    this.closeChildAgents("interrupted");
    const tokenUsage = takeTurnTokenUsage(this.state, false);
    if (target !== undefined && this.state.activeTurnId === target) {
      this.state.activeTurnId = undefined;
      this.state.activeAgent = undefined;
      this.state.activeVariant = undefined;
      this.state.promptAdmission = undefined;
      this.updateRecord({ status: "ready" }, { activeTurnId: true });
      this.emit({
        ...this.base({ turnId: target }),
        type: "turn.aborted",
        payload: { reason: "interrupted", tokenUsage }
      });
      // The Stop ended a turn, not the session: OpenCode's lives on, and so
      // may a run the abort never reached. `turn.aborted` alone reads
      // `stopped` — a session the roster reads as dead (every running row
      // `interrupted`, a child relaunched on the server's word included) and
      // the host refuses a later Stop on — so it goes back to `ready`, as
      // Claude's and Grok's do after every settled turn.
      this.emit({
        ...this.base({ turnId: target }),
        type: "session.state.changed",
        payload: { state: "ready", reason: "turn:interrupted" }
      });
    }
  }

  /** `POST /session/<nonexistent>/abort` answers `200 true` — it proves nothing. */
  private async abortSession(
    timeoutMs: number,
    sessionId: string = this.state.openCodeSessionId
  ): Promise<void> {
    await this.client
      .post<unknown>(openCodeRoutes.abort(sessionId), { timeoutMs })
      .catch((error: unknown) => {
        if (isOpenCodeNotFound(error)) {
          return;
        }
        throw error;
      });
  }

  private async abortDescendants(rootId: string = this.state.openCodeSessionId): Promise<void> {
    const visited = new Set([rootId]);
    const visit = async (sessionId: string, abortIt: boolean): Promise<void> => {
      if (abortIt) {
        await withDeadline(
          this.client
            .post<unknown>(openCodeRoutes.abort(sessionId), {
              timeoutMs: AGENT_HOST_DEADLINES.interruptChildMs
            })
            .catch(() => undefined),
          {
            label: "opencode child abort",
            timeoutMs: AGENT_HOST_DEADLINES.interruptChildMs
          }
        ).catch(() => undefined);
      }
      const children = await this.client
        .get<{ id: string }[]>(openCodeRoutes.children(sessionId), {
          timeoutMs: AGENT_HOST_DEADLINES.interruptChildMs
        })
        .catch(() => [] as { id: string }[]);
      const next = (Array.isArray(children) ? children : []).filter((child) => {
        if (typeof child?.id !== "string" || visited.has(child.id)) {
          return false;
        }
        visited.add(child.id);
        return true;
      });
      await forEachLimited(next, 8, async (child) => {
        await visit(child.id, true);
      });
    };
    // The whole fleet interrupt is bounded, however many children there are:
    // the runaway-fleet case is precisely when Stop has to work (§3.1).
    await withDeadline(visit(rootId, false), {
      label: "opencode descendant abort",
      timeoutMs: AGENT_HOST_DEADLINES.interruptAllMs
    }).catch(() => undefined);
  }

  /**
   * §3.1: before `session.exited` the adapter settles the in-flight turn,
   * closes every request parked on this transport, and only then reports the
   * exit. A running state never outlives its process.
   */
  async stop(input: { reason: string; hostInitiated: boolean }): Promise<void> {
    this.closing ??= this.doStop(input);
    return await this.closing;
  }

  private async doStop(input: { reason: string; hostInitiated: boolean }): Promise<void> {
    if (this.closed) {
      return;
    }
    this.closed = true;
    this.state.stopped = true;
    this.closed$.resolve();
    this.cancelIdleReconciliation();

    await this.settlePendingRequests().catch(() => undefined);
    this.closeChildAgents(input.reason);

    const turnId = this.state.activeTurnId;
    if (turnId !== undefined) {
      const tokenUsage = takeTurnTokenUsage(this.state, false);
      this.state.activeTurnId = undefined;
      this.emit({
        ...this.base({ turnId }),
        type: "turn.completed",
        payload: {
          state: input.hostInitiated ? "interrupted" : "failed",
          errorMessage: input.reason,
          tokenUsage
        }
      });
    }

    if (input.hostInitiated && !this.server.hasExited()) {
      // Abort the parent FIRST so it cannot spawn a new child while the
      // adapter reads the tree (§4.5 teardown ordering).
      await this.abortSession(1_000).catch(() => undefined);
      await this.abortDescendants().catch(() => undefined);
    }

    this.pumpAbort.abort();
    if (this.sessionTools !== undefined) {
      // Revoked at once — the endpoint refuses it from here on. The
      // disconnect is awaited (bounded, never throwing): the thread's next
      // start re-registers the same name, and must come after it.
      this.sessionTools.revoke();
      if (!this.server.hasExited()) {
        await disconnectOpenCodeSessionTools(this.client, this.sessionTools.serverName);
      }
    }
    this.updateRecord(
      {
        status: input.hostInitiated ? "stopped" : "error",
        ...(input.hostInitiated ? {} : { lastError: input.reason })
      },
      { activeTurnId: true }
    );
    this.emit({
      ...this.base({}),
      type: "session.exited",
      payload: {
        reason: input.reason,
        // A fresh session can always be opened from the persisted cursor.
        recoverable: true,
        exitKind: input.hostInitiated ? "graceful" : "error"
      }
    });
    this.server.release();
    this.deps.onClosed(this.state.threadId);
  }

  // -- compaction, reads and rollback --------------------------------------

  /**
   * Native compaction. The server does **not** refuse `summarize` during an
   * active turn (fixtures README observation 16) — it compacts anyway — so the
   * refusal is a **client-side invariant with no server backstop** and has to
   * be enforced right here, or a user can compact the context out from under a
   * running turn.
   */
  async compact(): Promise<void> {
    const parsedModel = parseOpenCodeModelSlug(this.lastModelSlug);
    if (parsedModel === null) {
      throw new Error("OpenCode compaction requires an active 'provider/model' selection.");
    }
    await this.promptLock.run(async () => {
      if (this.closed) {
        throw new Error("OpenCode session is closed.");
      }
      if (this.state.activeTurnId !== undefined) {
        throw new Error("OpenCode cannot compact while a turn is running.");
      }
      // The summary this writes is the host's own, no reply: it opens no turn
      // (`claimReply`). `summarize` answers once the compaction's run ended,
      // so the flag covers every frame of it that can open one.
      this.state.hostCompacting = true;
      try {
        await this.client.post<unknown>(openCodeRoutes.summarize(this.state.openCodeSessionId), {
          timeoutMs: COMPACTION_TIMEOUT_MS,
          body: {
            providerID: parsedModel.providerID,
            modelID: parsedModel.modelID,
            auto: false
          } satisfies SummarizeBody
        });
      } finally {
        this.state.hostCompacting = false;
      }
    });
  }

  async readThread(): Promise<ThreadSnapshot> {
    return toThreadSnapshot(
      this.state.threadId,
      await this.listMessages(this.state.openCodeSessionId)
    );
  }

  /**
   * §4.5 "Rollback forks, deliberately not `session.revert`" — native revert
   * also rewrites workspace files, and this design keeps file restore out of a
   * revert (§5.5). The fork is verified to have kept exactly the expected
   * message count and errors otherwise, then the ruleset is re-applied and a
   * new cursor minted.
   *
   * With `target` the cut starts at the turn the host NAMED and `numTurns` is
   * not consulted. Every turn id the fold holds for this adapter is an
   * OpenCode message id — a replayed turn's is its assistant message or a
   * trailing unanswered prompt (`toThreadSnapshot`), a live turn's is the
   * prompt that opened it (`sendTurn`) — so it is looked up in the message
   * list itself, followed through this session's earlier rollback forks. A
   * count cannot stand in for it: the snapshot has a turn per ASSISTANT
   * message and a turn that ran tools writes several. An id that is not
   * there is a refusal, never a guess. Without `target` (a caller that
   * predates it) the cut is `turns[turns.length - numTurns]`. Either way the
   * fork lands on the user message that opens the boundary turn.
   */
  async rollbackThread(numTurns: number, target?: RollbackTarget): Promise<ThreadSnapshot> {
    return await this.promptLock.run(async () => {
      let boundaryId: string;
      if (target !== undefined) {
        boundaryId =
          this.forkedMessageIds.get(target.firstRemovedTurnId) ?? target.firstRemovedTurnId;
      } else {
        const snapshot = await this.readThread();
        const targetIndex = Math.max(0, snapshot.turns.length - numTurns);
        const turn = snapshot.turns[targetIndex];
        if (turn === undefined) {
          return snapshot;
        }
        boundaryId = turn.id;
      }
      const list = await this.listMessages(this.state.openCodeSessionId);
      const targetMessageIndex = list.findIndex((entry) => entry.info?.id === boundaryId);
      if (targetMessageIndex < 0) {
        throw new Error(
          target !== undefined
            ? "opencode: the turn to rewind to is no longer in this session"
            : "The OpenCode rewind boundary is no longer available."
        );
      }
      const head = list.slice(0, targetMessageIndex + 1);
      let firstRemoved = list[targetMessageIndex];
      for (let index = head.length - 1; index >= 0; index -= 1) {
        const entry = head[index];
        if (entry?.info?.role === "user") {
          firstRemoved = entry;
          break;
        }
      }
      if (firstRemoved === undefined) {
        throw new Error("The OpenCode rewind boundary is no longer available.");
      }
      const expectedCount = list.indexOf(firstRemoved);

      const fork = await this.client.post<OpenCodeSessionInfo>(
        openCodeRoutes.fork(this.state.openCodeSessionId),
        {
          timeoutMs: AGENT_HOST_DEADLINES.sessionOpenMs,
          body: {
            messageID: firstRemoved.info.id,
            directory: this.state.directory
          } satisfies ForkBody
        }
      );
      if (fork === undefined || typeof fork.id !== "string") {
        throw new Error("OpenCode session fork returned no session payload.");
      }
      // A fork the rewind cannot use is deleted, never left in OpenCode's
      // session list as an orphan no thread owns (as `fork.ts` does).
      let forked: OpenCodeMessageWithParts[];
      try {
        forked = await this.listMessages(fork.id);
        if (forked.length !== expectedCount) {
          throw new Error("OpenCode did not preserve the requested rewind boundary.");
        }
        await this.client.patch<unknown>(openCodeRoutes.session(fork.id), {
          timeoutMs: AGENT_HOST_DEADLINES.sessionOpenMs,
          body: {
            permission: withSessionToolRules(buildOpenCodePermissionRules(this.state.runtimeMode), {
              isolate: this.isolateSessionTools,
              ...(this.sessionTools !== undefined ? { own: this.sessionTools } : {}),
              deny: this.deniedRules
            })
          } satisfies UpdateSessionBody
        });
      } catch (error) {
        await this.client
          .delete<unknown>(openCodeRoutes.session(fork.id), { timeoutMs: AGENT_HOST_DEADLINES.sessionOpenMs })
          .catch(() => undefined);
        throw error;
      }

      this.rememberFork(list, forked, target?.retainedTurnIds);
      await this.settlePendingRequests().catch(() => undefined);
      // The fork leaves the source session's children behind, and their work
      // with the abandoned branch: closed on our books first — every open
      // call, then every live run — while their frames are still ours to
      // read; then aborted on the server, the source session first so it
      // cannot start another while the tree is read (as a stop does), once
      // the re-point has made every frame of theirs — the aborts' own
      // included — a foreign session's.
      const abandoned =
        this.state.childAgents.size > 0 ? this.state.openCodeSessionId : undefined;
      for (const event of closeChildWorkLeftBehind(
        this.state,
        this.normalizeContext(),
        REWIND_LEFT_BEHIND_REASON,
        new Set(target?.droppedTurnIds ?? [])
      )) {
        this.emit(event);
      }
      repointSession(this.state, fork.id);
      // Every prompt the fork holds is the past, re-minted: a copied reply
      // whose frame reaches the stream after this — one its run never
      // completed, say — is no reply beginning, and opens no turn.
      for (const entry of forked) {
        if (entry?.info?.role === "user" && typeof entry.info.id === "string") {
          claimPrompt(this.state, entry.info.id);
        }
      }
      if (abandoned !== undefined) {
        await this.abortSession(1_000, abandoned).catch(() => undefined);
        await this.abortDescendants(abandoned);
      }
      this.updateRecord({ status: "ready" }, { activeTurnId: true });
      this.emit({
        ...this.base({}),
        type: "thread.started",
        payload: { providerThreadId: fork.id }
      });
      return {
        threadId: this.state.threadId,
        turns: forked
          .filter((entry) => entry?.info?.role === "assistant")
          .map((entry) => ({
            id: entry.info.id,
            items: [entry.info, ...((entry.parts ?? []) as OpenCodePart[])] as unknown[]
          }))
      };
    });
  }

  /**
   * Thread lineage (spec 2026-10-14 §6): what another thread's fork of this
   * one needs — the upstream session the thread points at now, and a fold
   * turn id as this session's own rewinds re-minted it (`forkedMessageIds`).
   */
  forkSource(turnId: string | null): { sessionId: string; messageId: string | null } {
    return {
      sessionId: this.state.openCodeSessionId,
      messageId: turnId === null ? null : (this.forkedMessageIds.get(turnId) ?? turnId)
    };
  }

  private async listMessages(sessionId: string): Promise<OpenCodeMessageWithParts[]> {
    const messages = await this.client.get<OpenCodeMessageWithParts[]>(
      openCodeRoutes.messages(sessionId),
      { timeoutMs: AGENT_HOST_DEADLINES.sessionOpenMs }
    );
    return Array.isArray(messages) ? messages : [];
  }

  /**
   * Carry `forkedMessageIds` across a rollback fork. The fork holds `source`'s
   * messages before the boundary, in order, under fresh ids (fixtures README
   * observation 17), so the mapping is positional — and taken only when every
   * position's role agrees, or nothing carries over and a rewind to a turn
   * this one kept refuses. A message the fork cut drops out, and so does the
   * pre-fork spelling of one the map already names by its original id.
   */
  private rememberFork(
    source: readonly OpenCodeMessageWithParts[],
    fork: readonly OpenCodeMessageWithParts[],
    retainedTurnIds: readonly string[] | undefined
  ): void {
    const moved = new Map<string, string>();
    const aligned = fork.every((entry, index) => {
      const from = source[index]?.info;
      return (
        typeof entry?.info?.id === "string" &&
        typeof from?.id === "string" &&
        entry.info.role === from.role
      );
    });
    if (aligned) {
      fork.forEach((entry, index) => moved.set(source[index]!.info.id, entry.info.id));
    }
    const carried = new Map<string, string>();
    for (const [named, current] of this.forkedMessageIds) {
      const next = moved.get(current);
      if (next !== undefined) {
        carried.set(named, next);
        moved.delete(current);
      }
    }
    for (const [from, to] of moved) {
      carried.set(from, to);
    }
    // Keep only ids the host can name, avoiding every intermediate tool
    // message in the persisted cursor. Legacy count-only callers lack this list.
    if (retainedTurnIds !== undefined) {
      const retained = new Set(retainedTurnIds);
      for (const id of carried.keys()) {
        if (!retained.has(id)) carried.delete(id);
      }
    }
    this.forkedMessageIds = carried;
  }
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

/**
 * Whether `sessionId` runs, by `GET /session/status`: an idle session is simply
 * absent from the map (fixtures README observation 7); `busy` and `retry` run.
 */
function runsIn(statuses: SessionStatusMap, sessionId: string): boolean {
  const status = statuses[sessionId];
  return status !== undefined && status.type !== "idle";
}

function addRelated(state: OpenCodeSessionState, sessionId: string): void {
  state.relatedSessionIds.add(sessionId);
  if (state.activeTurnId !== undefined && state.turnTokenUsage !== undefined) {
    state.turnTokenUsage.hasSubagents = true;
  }
}

/**
 * `GET /session/:id/message` → the §4.1 snapshot.
 *
 * A **turn is keyed on the assistant message**, because that is the unit
 * `rollbackThread`'s count path counts: `numTurns` means exchanges, and keying
 * on every message would make `rollback(2)` remove one exchange instead of
 * two. (An exchange that ran tools still spans several assistant messages,
 * which is why a rewind by turn ID never counts.) A replayed turn's id — this
 * key — is what the fold keeps, so it is also what a rewind names.
 *
 * Each turn's `items` additionally carry the **user message that prompted it**
 * — `parentID` links them, and OpenCode can answer one prompt with several
 * assistant messages, so the prompt is attached to the first of them only. A
 * prompt no assistant message names becomes a turn of its own, where it
 * stands: the trailing one not answered yet, and one the user overtook — a
 * second prompt sent before the first was answered, or a compaction — which
 * OpenCode never answers. Either way replaying the history would otherwise
 * silently lose something the user said.
 *
 * `items` is `unknown[]` by contract; `history.ts` is the only reader that
 * knows this shape.
 */
function toThreadSnapshot(
  threadId: string,
  messages: readonly OpenCodeMessageWithParts[]
): ThreadSnapshot {
  const byId = new Map<string, OpenCodeMessageWithParts>();
  for (const entry of messages) {
    if (typeof entry?.info?.id === "string") {
      byId.set(entry.info.id, entry);
    }
  }

  const turns: ThreadSnapshot["turns"] = [];
  const answeredPrompts = new Set<string>();
  const claimedPrompts = new Set<string>();
  for (const entry of messages) {
    if (entry?.info?.role === "assistant" && typeof entry.info.parentID === "string") {
      answeredPrompts.add(entry.info.parentID);
    }
  }

  for (const entry of messages) {
    if (entry?.info?.role === "user" && !answeredPrompts.has(entry.info.id)) {
      turns.push({ id: entry.info.id, items: [entry.info, ...((entry.parts ?? []) as OpenCodePart[])] });
      continue;
    }
    if (entry?.info?.role !== "assistant") {
      continue;
    }
    const parentId = entry.info.parentID;
    const items: unknown[] = [];
    if (typeof parentId === "string") {
      const prompt = byId.get(parentId);
      // Only the FIRST assistant message of a prompt carries it, so a
      // multi-message answer does not replay the user's text twice.
      if (prompt !== undefined && !claimedPrompts.has(parentId)) {
        claimedPrompts.add(parentId);
        items.push(prompt.info, ...((prompt.parts ?? []) as OpenCodePart[]));
      }
    }
    items.push(entry.info, ...((entry.parts ?? []) as OpenCodePart[]));
    turns.push({ id: entry.info.id, items });
  }

  return { threadId, turns };
}

/**
 * Two directory spellings name the same location. Raw equality misreads a
 * trailing slash or a `.` segment as a cwd change and needlessly forks the
 * session on every resume.
 */
function sameDirectory(left: string | undefined, right: string): boolean {
  if (left === undefined || left.length === 0) {
    return true;
  }
  return normalizeDir(left) === normalizeDir(right);
}

function normalizeDir(value: string): string {
  const trimmed = value.replace(/\/+$/, "");
  return trimmed.length === 0 ? "/" : trimmed;
}

/** Answers are keyed by `question-<index>-<header-slug>`, then by header/text. */
function toQuestionAnswers(
  request: OpenCodeQuestionRequest | undefined,
  answers: Record<string, unknown>
): string[][] {
  if (request === undefined) {
    return Object.values(answers).map((value) => toAnswerList(value));
  }
  return request.questions.map((question, index) => {
    const slug = `question-${index}-${(question.header ?? "")
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9_-]+/g, "-")}`;
    const raw =
      answers[slug] ??
      answers[`question-${index}`] ??
      answers[question.header ?? ""] ??
      answers[question.question ?? ""];
    return toAnswerList(raw);
  });
}

function toAnswerList(value: unknown): string[] {
  if (Array.isArray(value)) {
    return value.filter((entry): entry is string => typeof entry === "string");
  }
  if (typeof value === "string") {
    return value.trim().length > 0 ? [value] : [];
  }
  return [];
}

function describeReason(reason: { kind: string }): string {
  return reason.kind === "exit" ? "exited" : reason.kind === "signal" ? "was killed" : "failed";
}
