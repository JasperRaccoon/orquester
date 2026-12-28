/**
 * The daemon's coarse view of every chat thread.
 *
 * It reads `GET /threads/:id/summary` on the agent-host socket — the host's
 * own projection of the seven derived fields — and from that one read produces
 * everything the daemon owes the rest of the app:
 *
 * 1. the seven `SessionSummary` fields, so every surface that already reads only
 *    a `SessionSummary` — tab strip, Attention Center, command palette, push
 *    gate — keeps working with no thread subscription;
 * 2. `session.activity`, resolved by the ONE ladder of `activity-ladder.ts`
 *    (never re-derived per surface), plus the coarse bus events;
 * 3. the "needs your input" / "finished" pushes, now produced from protocol
 *    state instead of bells and hooks, behind the existing 30 s per-session
 *    per-type debounce and the liveness suppression.
 *
 * **Why a poll rather than a subscription.** `backgroundLiveness` lives in an
 * in-memory registry inside the host ("deliberately not persisted"), so
 * no fold over `events.ndjson` can produce it and the host's per-thread event
 * stream does not carry it — `…/summary` is its only source. The poll is
 * scoped to threads that have an open tab, runs only while at least one
 * exists, and is skipped entirely while the host is not healthy, so an idle
 * daemon costs nothing. Nothing higher-rate than this ever rides the bus.
 */

import type { SessionActivity, SessionActivityEvent, SessionSummary } from "@orquester/api";
import type {
  AgentChatGoalSummary,
  AgentChatPendingEventPayload,
  AgentChatSessionSummaryFields,
  AgentChatTurnEventPayload,
  AgentGoalStatus,
  AgentProvidersChangedPayload,
  BackgroundLiveness,
  IdleCompactionCandidate,
  LatestTurnSummary,
  ThreadSessionStatus,
  ThreadUsageLimitNotice,
  TurnState
} from "@orquester/api/agent-chat";
import { AGENT_GOAL_STATUSES, parseDelegateView, SETTLED_TURN_STATES } from "@orquester/api/agent-chat";
import {
  agentHostExtraRoutes,
  type AgentHostPendingRequest,
  type AgentHostThreadUsageLimits
} from "../agent-host/server/index.ts";
import {
  pushTypeForFields,
  resolveChatActivity,
  type ChatPushType
} from "./activity-ladder.ts";
import type { ChatSessionManager } from "./chat-sessions.ts";
import type { HostClient } from "./host-client.ts";
import type { HostDirectory } from "./host-directory.ts";

/**
 * How often the open tabs' summaries are re-read. Fast enough that a tab's dot
 * and a "needs your input" push feel immediate, slow enough to be free: each
 * tick is one small JSON read per OPEN chat tab over a local unix socket.
 */
const SUMMARY_POLL_INTERVAL_MS = 1_500;

/** A read that hangs must never stall the next tick. */
const SUMMARY_READ_TIMEOUT_MS = 5_000;

export interface SummaryBroadcaster {
  publish(channel: string, type: string, payload: unknown): void;
}

export interface SummaryPush {
  notifyStructural(session: SessionSummary, type: ChatPushType): Promise<void>;
  /**
   * An Orquester approval card opened: a push titled "Approval needed:
   * <title>" deep-linking to the session, with NO action button (approval
   * happens only on the card) and no value. Optional: without it the card's
   * needs-input transition pushes the structural "needs your input" instead.
   */
  notifyApprovalNeeded?(session: SessionSummary, cardTitle: string): Promise<void>;
}

interface AgentChatSummaryOptions {
  /**
   * The routing client (`RoutingHostClient`) in the daemon: each thread's summary is read from
   * the host that owns it, so a thread on a retiring host is folded,
   * and fires every listener below, exactly like one on the primary.
   */
  client: HostClient;
  chat: ChatSessionManager;
  broadcaster: SummaryBroadcaster;
  push: SummaryPush;
  /**
   * False while the (primary) host is restarting or foreign — the poll then idles, unless
   * `directory` still lists a retiring host: its threads keep running and are still read.
   */
  isHostHealthy?: () => boolean;
  directory?: Pick<HostDirectory, "hosts">;
  logger?: { warn?: (...a: unknown[]) => void; error?: (...a: unknown[]) => void };
  /**
   * A turn reached a settled state. The supervisor's version drain-restart
   * waits on "no thread has an active turn", and this is what
   * lets a deploy hand over the moment the host goes quiet instead of on the
   * next 15 s health tick.
   */
  onTurnSettled?: (threadId: string) => void;
  /**
   * A thread's background liveness went from live to none. The same drain
   * window as `onTurnSettled`: the restart also waits on subagent fleets
   * and watch loops, which have no turn to settle.
   */
  onBackgroundWorkEnded?: (threadId: string) => void;
  /**
   * A thread reported a NEW live account-usage reading (its `usageLimits`
   * moved since the last poll). The daemon's usage service takes it for the
   * account named, so usage follows every model response.
   */
  onUsageLimits?: (reading: ThreadUsageReading) => void;
  /**
   * A thread's current usage limit (`AgentHostThreadSummary.usageLimit`) on its first read and
   * whenever it moves — a limit appearing, its row or parked state changing, or it clearing
   * (`null`). Never called for a host older than the field. The usage-limit recovery
   * (`limit-recovery.ts`) is the listener.
   */
  onUsageLimitNotice?: (threadId: string, notice: ThreadUsageLimitNotice | null) => void;
  /**
   * A thread's idle-compaction candidate (`AgentHostThreadSummary.idleCompaction`) on every read,
   * after the tab's own fields were updated from the same read: the idle compaction
   * (`idle-compaction.ts`) decides again only when its inputs moved. Never called for a host older
   * than the field.
   */
  onIdleCompactionCandidate?: (threadId: string, candidate: IdleCompactionCandidate | null) => void;
}

/** A thread's live account-usage reading, with the tab's registry entry. */
export interface ThreadUsageReading {
  threadId: string;
  /** The tab's registry entry (`claude`, `codex`, …). */
  refId: string;
  limits: AgentHostThreadUsageLimits;
}

/** What the service remembers per thread, beyond the summary itself. */
interface ThreadState {
  fields: AgentChatSessionSummaryFields;
  /** The host's own fields and requests as last read, before the daemon's secret requests are folded in. */
  host: { fields: AgentChatSessionSummaryFields; pending: readonly AgentHostPendingRequest[] };
  activity: SessionActivity;
  /**
   * The open requests as of the last poll, keyed by `requestId`. Diffed against
   * the next poll so `agentChat.pending` fires once per open and once per
   * close, never once per tick (nothing higher-rate rides the bus).
   */
  pending: Map<string, AgentHostPendingRequest>;
  /**
   * The instant the last poll's read was SENT. The host builds its answer after it, so a settled
   * turn the answer does not show has a later `completedAt`, however long the answer took.
   */
  polledAt: number;
  /** A "finished" push withheld because background work was still live; sent when that work ends. */
  pushHeld: boolean;
}

/**
 * The daemon's own pending cards, which the host does not know: `request_secret` cards and
 * Orquester approval cards.
 */
export interface SummarySecretRequests {
  list(threadId: string): ReadonlyArray<{ requestId: string; name: string }>;
  /** The thread's pending approval cards (`agent-chat/tool-approvals.ts`), oldest first: id and sanitised title. */
  approvals?(threadId: string): ReadonlyArray<{ approvalId: string; title: string }>;
}

/** The pending-request id a secret card is announced under (`agentChat.pending`). */
export function secretPendingRequestId(requestId: string): string {
  return `secret:${requestId}`;
}

/** The pending-request id an approval card is announced under (`agentChat.pending`). */
export function approvalPendingRequestId(approvalId: string): string {
  return `approval:${approvalId}`;
}

/** The Attention Center's and the push's words for a pending approval card. */
export function approvalNeededTitle(cardTitle: string): string {
  return `Approval needed: ${cardTitle}`;
}

export class AgentChatSummaryService {
  private readonly threads = new Map<string, ThreadState>();
  private secretRequests: SummarySecretRequests | null = null;
  /**
   * Approval cards already pushed, per thread, for each card's life: a card is pushed at most once
   * even when its thread's state is dropped and re-adopted (a host 404, `forget`, a handover).
   * Pruned to the thread's pending cards on every fold, and with the tab.
   */
  private readonly pushedApprovals = new Map<string, Set<string>>();
  /** The `observedAt` of each thread's last usage reading handed on. */
  private readonly usageObservedAt = new Map<string, string>();
  /** Each thread's last usage-limit notice handed on, as a comparable key ("" = none). */
  private readonly limitNoticeKeys = new Map<string, string>();
  private timer: ReturnType<typeof setInterval> | null = null;
  private polling = false;
  /** True once one poll round has completed — before that the view is unknown. */
  private polledOnce = false;

  constructor(private readonly opts: AgentChatSummaryOptions) {}

  /** Start the poll. Idempotent. */
  start(): void {
    if (this.timer !== null) return;
    const handle = setInterval(() => void this.refreshAll(), SUMMARY_POLL_INTERVAL_MS);
    // Unref'd: a poll must never hold the process open on shutdown.
    handle.unref?.();
    this.timer = handle;
  }

  private stop(): void {
    if (this.timer === null) return;
    clearInterval(this.timer);
    this.timer = null;
  }

  /** Awaits an in-flight tick. Test/teardown helper. */
  async stopAndWait(): Promise<void> {
    this.stop();
    // `refreshAll` is re-entrancy guarded, so once `polling` clears nothing is
    // in flight.
    while (this.polling) {
      await new Promise((resolve) => setImmediate(resolve));
    }
  }

  /**
   * Drop what we know about a thread — the tab was closed, so no further
   * activity or push may be produced for it.
   */
  forget(threadId: string): void {
    this.threads.delete(threadId);
    this.usageObservedAt.delete(threadId);
    this.limitNoticeKeys.delete(threadId);
  }

  /**
   * Threads whose last summary reported live background work (a subagent
   * fleet, a watch loop) — the daemon's own view for the drain-restart
   * (`SupervisorAdapters.backgroundWorkThreadIds`), which a host from before
   * `GET /health` carried the field cannot report itself. During an update it is the union over
   * every host, each thread as its owner reported it.
   */
  threadsWithBackgroundLiveness(): string[] {
    const out: string[] = [];
    for (const [threadId, state] of this.threads) {
      if (hasBackgroundLiveness(state.fields)) out.push(threadId);
    }
    return out;
  }

  /** The coarse `agent.providers.changed`; the client re-reads. */
  publishProvidersChanged(payload: AgentProvidersChangedPayload = {}): void {
    this.opts.broadcaster.publish("registry", "agent.providers.changed", payload);
  }

  /** One tick: re-read every open chat tab's summary. Never throws. */
  async refreshAll(): Promise<void> {
    if (this.polling) return;
    if (this.opts.isHostHealthy && !this.opts.isHostHealthy() && !this.retiringHostLive()) return;
    const ids = this.opts.chat.list().map((s) => s.id);
    if (ids.length === 0) {
      // Nothing open: drop any stale state and do no I/O at all.
      this.threads.clear();
      this.polledOnce = true;
      return;
    }
    this.polling = true;
    try {
      await Promise.all(ids.map((id) => this.refreshThread(id)));
    } finally {
      this.polling = false;
      this.polledOnce = true;
    }
  }

  /** A retiring host is serving its threads, whatever the primary's state. */
  private retiringHostLive(): boolean {
    return this.opts.directory?.hosts().some((host) => host.role === "retiring") ?? false;
  }

  /**
   * False until the first poll round has completed. The supervisor's boot
   * adoption runs BEFORE the poll starts, so a stale host it wants to drain
   * must not be judged on an empty view: `threadsWithBackgroundLiveness` is
   * "unknown", not "none", until this flips.
   */
  hasPolled(): boolean {
    return this.polledOnce;
  }

  /**
   * Fold the daemon's `request_secret` cards into each thread's attention:
   * a pending card is a pending question — the
   * `hasPendingUserInput` field, the needs-input rung and its push, and an
   * `agentChat.pending` "question" whose title names the secret, never its
   * prompt or a value. The source's `approvals` (Orquester approval cards)
   * fold in the same way, titled "Approval needed: <title>".
   */
  setSecretRequests(source: SummarySecretRequests): void {
    this.secretRequests = source;
  }

  /** A thread's secret cards changed: re-resolve it now from the host fields last read. */
  secretRequestsChanged(threadId: string): void {
    const state = this.threads.get(threadId);
    if (state === undefined) return;
    this.applyFields(threadId, state.host.fields, state.host.pending, state.polledAt);
  }

  /**
   * Read one thread's summary and fold it in. A read that fails leaves the last
   * known state alone rather than blanking the tab: a host restarting mid-poll
   * must not make every tab flicker to "unknown".
   */
  private async refreshThread(threadId: string): Promise<void> {
    const readAt = Date.now();
    let raw: unknown;
    try {
      const response = await this.opts.client.json<unknown>(
        "GET",
        agentHostExtraRoutes.summary(threadId),
        undefined,
        { timeoutMs: SUMMARY_READ_TIMEOUT_MS }
      );
      if (response.status === 404) {
        // The host has no such thread (deleted there, or never created). The
        // TAB may still exist here, so close out every request we told clients
        // about rather than leaving a card that can never be answered, and clear
        // what the tab last said of the thread.
        const state = this.threads.get(threadId);
        if (state) {
          for (const request of state.pending.values()) {
            this.publishPending(threadId, request, false);
          }
          this.publishTab(threadId, GONE_THREAD_FIELDS, {
            state: "idle",
            attention: null,
            lastOutputAt: state.activity.lastOutputAt,
            needsAttentionAt: null
          });
        }
        this.threads.delete(threadId);
        this.limitNoticeKeys.delete(threadId);
        return;
      }
      if (response.status !== 200) return;
      raw = response.value;
    } catch {
      return;
    }
    this.applyFields(threadId, sanitizeFields(raw), sanitizePendingRequests(raw), readAt);
    this.applyUsageLimits(threadId, sanitizeUsageLimits(raw));
    this.applyUsageLimitNotice(threadId, raw);
    this.applyIdleCompaction(threadId, raw);
  }

  /** Hand a thread's idle-compaction candidate on. Never throws. */
  private applyIdleCompaction(threadId: string, raw: unknown): void {
    const candidate = sanitizeIdleCompactionCandidate(raw);
    // `undefined`: a host older than the field — nothing is known, nothing is scheduled.
    if (candidate === undefined || !this.opts.chat.has(threadId)) return;
    try {
      this.opts.onIdleCompactionCandidate?.(threadId, candidate);
    } catch (error) {
      this.opts.logger?.warn?.("agent-chat: idle-compaction listener failed", error);
    }
  }

  /** Hand a thread's usage-limit notice on when it moved (or on its first read). Never throws. */
  private applyUsageLimitNotice(threadId: string, raw: unknown): void {
    const notice = sanitizeUsageLimitNotice(raw);
    // `undefined`: a host older than the field — nothing is known, nothing is said.
    if (notice === undefined || !this.opts.chat.has(threadId)) return;
    const key =
      notice === null ? "" : JSON.stringify([notice.activityId, notice.turnId, notice.resetsAt ?? null, notice.parked]);
    if (this.limitNoticeKeys.get(threadId) === key) return;
    this.limitNoticeKeys.set(threadId, key);
    try {
      this.opts.onUsageLimitNotice?.(threadId, notice);
    } catch (error) {
      this.opts.logger?.warn?.("agent-chat: usage-limit listener failed", error);
    }
  }

  /** Hand a thread's usage reading on once per new `observedAt`. Never throws. */
  private applyUsageLimits(threadId: string, limits: AgentHostThreadUsageLimits | null): void {
    const tab = this.opts.chat.get(threadId);
    if (!limits || !tab) {
      if (!tab) this.usageObservedAt.delete(threadId);
      return;
    }
    if (this.usageObservedAt.get(threadId) === limits.observedAt) return;
    this.usageObservedAt.set(threadId, limits.observedAt);
    try {
      this.opts.onUsageLimits?.({ threadId, refId: tab.refId ?? "", limits });
    } catch (error) {
      this.opts.logger?.warn?.("agent-chat: usage reading listener failed", error);
    }
  }

  /**
   * Merge the seven fields onto the tab, resolve the ladder, broadcast what
   * changed, and push.
   */
  private applyFields(
    threadId: string,
    hostFields: AgentChatSessionSummaryFields,
    hostPending: readonly AgentHostPendingRequest[],
    /** When the host fields were read: a re-resolve between polls keeps the poll's instant. */
    readAt: number
  ): void {
    if (!this.opts.chat.has(threadId)) {
      // A thread the daemon has no tab for (closed here, still live there).
      this.threads.delete(threadId);
      this.pushedApprovals.delete(threadId);
      return;
    }
    const previous = this.threads.get(threadId);
    const host = { fields: hostFields, pending: hostPending };
    const secrets = this.secretRequests?.list(threadId) ?? [];
    // An approval card is pending user input exactly as a secret card is: the
    // field, the needs-input rung, an `agentChat.pending` row and a push — never its preview.
    const approvals = this.secretRequests?.approvals?.(threadId) ?? [];
    const fields: AgentChatSessionSummaryFields =
      secrets.length + approvals.length > 0 ? { ...hostFields, hasPendingUserInput: true } : hostFields;
    const pendingRequests: AgentHostPendingRequest[] = [
      ...hostPending,
      ...secrets.map((request) => ({
        requestId: secretPendingRequestId(request.requestId),
        kind: "question" as const,
        title: `Secret requested: ${request.name}`
      })),
      ...approvals.map((card) => ({
        requestId: approvalPendingRequestId(card.approvalId),
        kind: "question" as const,
        title: approvalNeededTitle(card.title)
      }))
    ];
    const resolution = resolveChatActivity(fields);
    const nowMs = Date.now();
    const nowIso = new Date(nowMs).toISOString();
    const attentionChanged = (previous?.activity.attention ?? null) !== resolution.attention;
    const previousPending = previous?.pending ?? new Map<string, AgentHostPendingRequest>();
    const pending = this.publishPendingTransitions(threadId, previousPending, pendingRequests);
    // Cards not pushed yet (by id, for the card's life — never by "new since the last poll", which a
    // re-adopted thread would read as new again). Only the oldest pushes; every one is marked.
    const pushedBefore = this.pushedApprovals.get(threadId) ?? new Set<string>();
    const unpushed = approvals.filter((card) => !pushedBefore.has(card.approvalId));
    const newApproval = unpushed[0];
    const pushedNow = new Set(approvals.filter((card) => pushedBefore.has(card.approvalId)).map((card) => card.approvalId));
    for (const card of unpushed) pushedNow.add(card.approvalId);
    if (pushedNow.size > 0) this.pushedApprovals.set(threadId, pushedNow);
    else this.pushedApprovals.delete(threadId);
    const previousTurn = previous?.fields.latestTurn ?? null;
    const latestTurn = fields.latestTurn ?? null;
    // `needsAttentionAt` is the Attention Center's `flaggedAt` and the MCP
    // `wait_for_session` cursor: it must move whenever something
    // NEW calls for the user, not only when the attention VALUE changes. Two
    // things happen inside one poll with the value unchanged — approval A
    // answered and approval B raised (`needs-input` throughout), and a turn that
    // starts and settles (`finished` throughout) — and a stamp that did not
    // move hid both from a waiter looping on its cursor. A request that stays
    // open, or a turn that stays settled, keeps its stamp; so does a rewind or
    // a history replay, which move `latestTurn` onto turns that settled long ago.
    const restamp =
      attentionChanged ||
      [...pending.keys()].some((requestId) => !previousPending.has(requestId)) ||
      (previous !== undefined && settledSince(latestTurn, previous.polledAt) && !sameSettledTurn(previousTurn, latestTurn));
    const activity: SessionActivity = {
      state: resolution.state,
      attention: resolution.attention,
      // A chat thread has no PTY output; the field stays null rather than
      // pretending to a timestamp the tab never produced.
      lastOutputAt: previous?.activity.lastOutputAt ?? null,
      needsAttentionAt:
        resolution.attention === null
          ? null
          : restamp
            ? nowIso
            : (previous?.activity.needsAttentionAt ?? nowIso)
    };
    const pushType = pushTypeForFields(fields);
    const attentionToPush =
      previous !== undefined && resolution.attention !== null && (attentionChanged || previous.pushHeld);
    const pushHeld = attentionToPush && pushType === null;
    this.threads.set(threadId, { fields, host, activity, pending, polledAt: readAt, pushHeld });
    // Background work ending reopens the drain window exactly as a turn
    // settling does: a deploy's handover otherwise waits for the next 15 s
    // health tick.
    if (
      previous !== undefined &&
      hasBackgroundLiveness(previous.fields) &&
      !hasBackgroundLiveness(fields)
    ) {
      this.opts.onBackgroundWorkEnded?.(threadId);
    }

    this.publishTab(threadId, fields, activity, previous?.activity);

    this.publishTurnTransition(threadId, previousTurn, latestTurn);

    // Push only on a NEW attention, never on every tick that keeps it raised —
    // and never on the FIRST observation of a thread.
    //
    // `previous === undefined` means the daemon is *discovering* this thread's
    // state, not watching it change: after a restart (every deploy) the first
    // poll reads a long-settled turn as a brand-new "finished" attention and
    // would push one notification per open chat tab for work the user saw hours
    // ago. The in-memory 30 s debounce resets with the process, so it is no
    // backstop. Seed the baseline silently; push only on a transition we
    // actually observed. Same guard covers re-adoption after `forget()` or a
    // host handover.
    //
    // An approval card is the exception: it only ever opens live (cards do not survive a
    // restart), so a NEW one pushes its own "Approval needed: <title>" even on a thread seen for
    // the first time — one push per newly seen card, the oldest when several appear at once.
    const approvalPushed = newApproval !== undefined && this.pushApproval(threadId, newApproval.title);
    // Gated on the attention VALUE, never on the stamp: a restamp alone (the
    // next approval under a still-raised `needs-input`) must not push again.
    if (!attentionToPush || pushType === null) return;
    // The card's own push already said it.
    if (approvalPushed && pushType === "needs-input") return;
    const summary = this.opts.chat.get(threadId);
    if (!summary) return;
    // The Knowledge Graph indexer's worker chats are background machinery: never a push.
    if (summary.owner?.kind === "knowledge-indexer") return;
    void this.opts.push.notifyStructural(summary, pushType);
  }

  /** Push "Approval needed: <title>" when the push service can; false when it cannot (the structural push then speaks). */
  private pushApproval(threadId: string, cardTitle: string): boolean {
    const notify = this.opts.push.notifyApprovalNeeded;
    const summary = this.opts.chat.get(threadId);
    if (!notify || !summary) return false;
    // A Knowledge Graph worker chat is the plugin's background machinery (its watcher answers what it
    // asks, `knowledge/linking/daemon-workers.ts`), never the user's to answer: no push (and
    // "pushed", so the structural push stays quiet too).
    if (summary.owner?.kind === "knowledge-indexer") return true;
    try {
      void notify.call(this.opts.push, summary, cardTitle).catch((error: unknown) => {
        this.opts.logger?.warn?.("agent-chat: approval push failed", error instanceof Error ? error.name : typeof error);
      });
    } catch (error) {
      this.opts.logger?.warn?.("agent-chat: approval push failed", error instanceof Error ? error.name : typeof error);
    }
    return true;
  }

  /** The tab's own copy of the fields and the activity (the tab strip reads them off the summary), announced where they moved. */
  private publishTab(
    threadId: string,
    fields: AgentChatSessionSummaryFields,
    activity: SessionActivity,
    before?: SessionActivity
  ): void {
    this.opts.chat.applyFields(threadId, fields);
    this.opts.chat.setActivity(threadId, activity);
    // The stamp is compared too: a restamp with nothing else moving is exactly
    // what a waiter on the bus needs to hear.
    const sameActivity =
      before !== undefined &&
      before.state === activity.state &&
      before.attention === activity.attention &&
      before.needsAttentionAt === activity.needsAttentionAt;
    if (!sameActivity) {
      this.opts.broadcaster.publish("sessions", "session.activity", {
        id: threadId,
        activity
      } satisfies SessionActivityEvent);
    }
  }

  /**
   * `agentChat.pending` — one event per request appearing and one per it
   * disappearing, deduped by `requestId` across polls.
   *
   * The diff is against the previous poll's list rather than against the
   * booleans: a thread can close one approval and open another between two
   * ticks, and `hasPendingApprovals` would stay `true` through both — the
   * client would then never learn the first one was answered.
   *
   * Returns the new open set for the caller to store.
   */
  private publishPendingTransitions(
    threadId: string,
    before: ReadonlyMap<string, AgentHostPendingRequest>,
    after: readonly AgentHostPendingRequest[]
  ): Map<string, AgentHostPendingRequest> {
    const next = new Map(after.map((request) => [request.requestId, request]));
    for (const [requestId, request] of next) {
      if (before.has(requestId)) continue;
      this.publishPending(threadId, request, true);
    }
    for (const [requestId, request] of before) {
      if (next.has(requestId)) continue;
      this.publishPending(threadId, request, false);
    }
    return next;
  }

  private publishPending(
    threadId: string,
    request: AgentHostPendingRequest,
    open: boolean
  ): void {
    const payload: AgentChatPendingEventPayload = {
      id: threadId,
      requestId: request.requestId,
      kind: request.kind,
      title: request.title,
      open
    };
    this.opts.broadcaster.publish("sessions", "agentChat.pending", payload);
  }

  /** `agentChat.turn` — one per turn transition. Nothing higher-rate rides the bus. */
  private publishTurnTransition(
    threadId: string,
    before: LatestTurnSummary | null,
    after: LatestTurnSummary | null
  ): void {
    if (after === null || !turnMoved(before, after)) return;
    const payload: AgentChatTurnEventPayload = {
      id: threadId,
      turnId: after.turnId,
      state: after.state
    };
    this.opts.broadcaster.publish("sessions", "agentChat.turn", payload);
    if (SETTLED_TURN_STATES.has(after.state)) {
      this.opts.onTurnSettled?.(threadId);
    }
  }
}

/**
 * What a tab says once the host has no such thread. Explicit values, never absent
 * ones: a client merges summaries field-wise, so an absent field keeps its old value there.
 */
const GONE_THREAD_FIELDS: AgentChatSessionSummaryFields = {
  hasPendingApprovals: false,
  hasPendingUserInput: false,
  hasActionableProposedPlan: false,
  backgroundLiveness: null,
  latestTurn: null,
  chatSessionStatus: "stopped",
  goal: null
};

/**
 * The latest turn moved between two polls: a new turn id, or the same turn in
 * a new state. What `agentChat.turn` reports — every move, a rewind's included.
 */
function turnMoved(before: LatestTurnSummary | null, after: LatestTurnSummary): boolean {
  return before === null || before.turnId !== after.turnId || before.state !== after.state;
}

/**
 * The latest turn settled after `since`: a settled state, with a `completedAt`
 * later than that instant. This, not {@link turnMoved}, is what restamps the
 * attention:
 * - A rewind or a history replay moves `latestTurn` onto turns that settled long
 *   ago. A rewind keeps its rows whole, and `stampHistoryTimes` dates every
 *   replayed row before the thread was created.
 * - Two turns that fail before the provider names them settle with the same
 *   null id and state.
 * A settled turn's `completedAt` is written once and never rewritten
 * (`applySessionStatusToTurn`), so it is the one field that says "new". The
 * settled check is load-bearing too: a running turn's `completedAt` may hold a
 * mid-turn placeholder.
 */
function settledSince(turn: LatestTurnSummary | null, since: number): boolean {
  if (turn === null || turn.completedAt === null || !SETTLED_TURN_STATES.has(turn.state)) {
    return false;
  }
  // An unparseable stamp is NaN, and NaN is later than nothing: no restamp.
  return Date.parse(turn.completedAt) > since;
}

/** The last poll already showed this settle: its `completedAt` may lie between that read's start and its answer. */
function sameSettledTurn(before: LatestTurnSummary | null, after: LatestTurnSummary | null): boolean {
  return before !== null && SETTLED_TURN_STATES.has(before.state) && before.completedAt === after?.completedAt;
}

/**
 * The `pendingRequests` half of the same body, validated row-wise. A malformed
 * row is dropped rather than published: `agentChat.pending` carries a
 * `requestId` a client will post an approval against, so a row without a usable
 * one is worse than no row.
 */
function sanitizePendingRequests(value: unknown): AgentHostPendingRequest[] {
  if (!value || typeof value !== "object") return [];
  const rows = (value as Record<string, unknown>).pendingRequests;
  if (!Array.isArray(rows)) return [];
  const out: AgentHostPendingRequest[] = [];
  for (const row of rows) {
    if (!row || typeof row !== "object") continue;
    const entry = row as Record<string, unknown>;
    if (typeof entry.requestId !== "string" || !entry.requestId) continue;
    if (entry.kind !== "approval" && entry.kind !== "question") continue;
    out.push({
      requestId: entry.requestId,
      kind: entry.kind,
      title: typeof entry.title === "string" ? entry.title : ""
    });
  }
  return out;
}

/** `working` or `monitoring`; an absent field reads as none. */
function hasBackgroundLiveness(fields: AgentChatSessionSummaryFields): boolean {
  return fields.backgroundLiveness === "working" || fields.backgroundLiveness === "monitoring";
}

/** The summary's `usageLimits`, or null when absent or malformed. */
function sanitizeUsageLimits(value: unknown): AgentHostThreadUsageLimits | null {
  if (!value || typeof value !== "object") return null;
  const raw = (value as { usageLimits?: unknown }).usageLimits;
  if (!raw || typeof raw !== "object") return null;
  const row = raw as Record<string, unknown>;
  if (typeof row.observedAt !== "string" || !Number.isFinite(Date.parse(row.observedAt))) return null;
  if (row.home !== "system" && row.home !== "account") return null;
  if (typeof row.accountId !== "string" || !Array.isArray(row.windows)) return null;
  const windows = row.windows.filter(
    (window): window is AgentHostThreadUsageLimits["windows"][number] =>
      !!window &&
      typeof window === "object" &&
      typeof (window as { id?: unknown }).id === "string" &&
      typeof (window as { kind?: unknown }).kind === "string" &&
      typeof (window as { usedPercent?: unknown }).usedPercent === "number" &&
      Number.isFinite((window as { usedPercent: number }).usedPercent)
  );
  return { observedAt: row.observedAt, home: row.home, accountId: row.accountId, windows };
}

/**
 * The summary's `usageLimit`: `undefined` when the host does not send the field (older host),
 * `null` when it says the thread is not limited (or sent a malformed notice — dropped, never
 * trusted: the recovery would schedule a resume on it), else the notice.
 */
export function sanitizeUsageLimitNotice(value: unknown): ThreadUsageLimitNotice | null | undefined {
  if (!value || typeof value !== "object" || !("usageLimit" in value)) return undefined;
  const raw = (value as { usageLimit?: unknown }).usageLimit;
  if (raw === undefined) return undefined;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const row = raw as Record<string, unknown>;
  if (typeof row.activityId !== "string" || row.activityId.length === 0 || row.activityId.length > 200) return null;
  if (row.turnId !== null && (typeof row.turnId !== "string" || row.turnId.length === 0 || row.turnId.length > 200)) return null;
  if (typeof row.at !== "string" || !Number.isFinite(Date.parse(row.at))) return null;
  // A kind this build does not know (a newer host's) is not acted on as a usage limit.
  if (row.kind !== undefined && row.kind !== "overloaded") return null;
  const resetsAt = typeof row.resetsAt === "string" && Number.isFinite(Date.parse(row.resetsAt)) ? row.resetsAt : undefined;
  return {
    activityId: row.activityId,
    turnId: row.turnId as string | null,
    ...(resetsAt !== undefined ? { resetsAt } : {}),
    message: typeof row.message === "string" ? row.message.slice(0, 500) : "",
    at: row.at,
    parked: row.parked === true,
    ...(row.kind === "overloaded" ? { kind: "overloaded" as const } : {})
  };
}

/**
 * `AgentHostThreadSummary.idleCompaction`, validated field-wise: `undefined` from a host older than
 * the field, `null` for none or a malformed one (nothing is scheduled on a guess).
 */
export function sanitizeIdleCompactionCandidate(value: unknown): IdleCompactionCandidate | null | undefined {
  if (!value || typeof value !== "object" || !("idleCompaction" in value)) return undefined;
  const raw = (value as { idleCompaction?: unknown }).idleCompaction;
  if (raw === undefined) return undefined;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const row = raw as Record<string, unknown>;
  if (typeof row.turnId !== "string" || row.turnId.length === 0 || row.turnId.length > 200) return null;
  if (typeof row.usedTokens !== "number" || !Number.isFinite(row.usedTokens) || row.usedTokens < 0) return null;
  if (typeof row.promptCacheExpiresAt !== "string" || !Number.isFinite(Date.parse(row.promptCacheExpiresAt))) return null;
  const ttl = row.promptCacheTtlMs;
  return {
    turnId: row.turnId,
    usedTokens: row.usedTokens,
    promptCacheExpiresAt: row.promptCacheExpiresAt,
    ...(typeof ttl === "number" && Number.isFinite(ttl) && ttl > 0 ? { promptCacheTtlMs: ttl } : {})
  };
}

/**
 * Keep only the seven fields (added `goal`), each only when
 * it has the right shape.
 *
 * This is another process's JSON reaching typed code, so it goes through
 * field-wise validation with a fallback exactly as AGENTS.md requires of every
 * persisted/adapter load: a field written by a newer host with an unexpected
 * type is dropped rather than trusted, because the ladder branches on it.
 */
function sanitizeFields(value: unknown): AgentChatSessionSummaryFields {
  const fields: AgentChatSessionSummaryFields = {};
  if (!value || typeof value !== "object") {
    return fields;
  }
  const row = value as Record<string, unknown>;
  if (typeof row.hasPendingApprovals === "boolean") fields.hasPendingApprovals = row.hasPendingApprovals;
  if (typeof row.hasPendingUserInput === "boolean") fields.hasPendingUserInput = row.hasPendingUserInput;
  if (typeof row.hasActionableProposedPlan === "boolean") {
    fields.hasActionableProposedPlan = row.hasActionableProposedPlan;
  }
  if (row.backgroundLiveness === "working" || row.backgroundLiveness === "monitoring") {
    fields.backgroundLiveness = row.backgroundLiveness as BackgroundLiveness;
  } else if (row.backgroundLiveness === null) {
    fields.backgroundLiveness = null;
  }
  if (row.latestTurn === null) {
    fields.latestTurn = null;
  } else if (row.latestTurn && typeof row.latestTurn === "object") {
    const turn = row.latestTurn as Record<string, unknown>;
    // MEMBERSHIP, not just type: a bogus `state` string falls through
    // `SETTLED_TURN_STATES.has(...)` as *not settled*, so `onTurnSettled` would
    // never fire and the version drain-restart would stall a deploy's
    // handover with no diagnostic at all.
    if (isTurnState(turn.state)) {
      fields.latestTurn = {
        turnId: typeof turn.turnId === "string" ? turn.turnId : null,
        state: turn.state,
        startedAt: typeof turn.startedAt === "string" ? turn.startedAt : null,
        completedAt: typeof turn.completedAt === "string" ? turn.completedAt : null
      };
    }
  }
  if (isThreadSessionStatus(row.chatSessionStatus)) {
    fields.chatSessionStatus = row.chatSessionStatus;
  }
  if (row.goal === null) {
    fields.goal = null;
  } else {
    const goal = sanitizeGoal(row.goal);
    if (goal !== null) fields.goal = goal;
  }
  // A delegated child's model and latest word (`delegation.ts`), read field-wise like the rest.
  if (row.delegateView === null) {
    fields.delegateView = null;
  } else {
    const view = parseDelegateView(row.delegateView);
    if (view !== undefined) fields.delegateView = view;
  }
  return fields;
}

/**
 * The goal, or null when the host sent none that the ladder can
 * trust: the objective must be a non-empty string and the status one of
 * {@link AGENT_GOAL_STATUSES}. `continuing` falls back to `false`, the
 * pre-goal behaviour — a "finished" that turns out early is recoverable, a tab
 * that reads as working forever is not.
 */
function sanitizeGoal(value: unknown): AgentChatGoalSummary | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const goal = value as Record<string, unknown>;
  if (typeof goal.objective !== "string" || goal.objective.length === 0) return null;
  if (!isGoalStatus(goal.status)) return null;
  return { objective: goal.objective, status: goal.status, continuing: goal.continuing === true };
}

/** `TurnState` = `"pending" | "running"` plus the four `RuntimeTurnState`s. */
const TURN_STATES: ReadonlySet<string> = new Set<TurnState>([
  "pending",
  "running",
  "completed",
  "failed",
  "interrupted",
  "cancelled"
]);

const THREAD_SESSION_STATUSES: ReadonlySet<string> = new Set<ThreadSessionStatus>([
  "idle",
  "starting",
  "ready",
  "running",
  "stopped",
  "error"
]);

function isTurnState(value: unknown): value is TurnState {
  return typeof value === "string" && TURN_STATES.has(value);
}

function isThreadSessionStatus(value: unknown): value is ThreadSessionStatus {
  return typeof value === "string" && THREAD_SESSION_STATUSES.has(value);
}

const GOAL_STATUSES: ReadonlySet<string> = new Set<AgentGoalStatus>(AGENT_GOAL_STATUSES);

function isGoalStatus(value: unknown): value is AgentGoalStatus {
  return typeof value === "string" && GOAL_STATUSES.has(value);
}
