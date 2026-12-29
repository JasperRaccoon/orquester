/**
 * Reply subscriptions — the agent
 * conversation protocol's reply half.
 *
 * `send_message` / `create_session` with `reply: "wait" | "notify"` reach {@link ReplyRouter.subscribe}
 * through the socket-only route `agentChatRoutes.replySubscriptions(target)`. The subscription is
 * written to `agent-reply-outbox.json` BEFORE the message goes anywhere; the message then enters
 * the target's delivery queue (`lineage.ts`, entry kind `message`). Before the entry leaves the
 * queue, the router reads its command receipt's events and binds the subscription to the opening
 * user message of a new turn or the id of the running turn it steered. A steer also records its
 * position in the conversation so only assistant text after that message can go back.
 *
 * Exactly one consumer takes a settled reply (compare-and-set, every transition persisted before
 * its effect; JavaScript runs each CAS in one synchronous step):
 * - the router, on the bound turn settling: `waiting → claimed-by-waiter` when a waiter is
 *   attached (it is handed the result), else `waiting | notify → claimed-by-router` and the result
 *   becomes a delivery to the requester (the queue again, kind `reply`, a fixed command id);
 * - the waiter, on its timeout or the bound turn needing the target's user: `waiting → notify`; if
 *   the router won, the waiter returns what it is handed.
 * A wait that returns on needs-input leaves the subscription `notify`: the reply still comes.
 *
 * Restart: `waiting` (no waiter survives) and `claimed-by-waiter` (its answer died with the
 * process) load as `notify`; once the daemon's API is bound and BEFORE a new subscription is
 * accepted, every open subscription is re-read: a bound turn that settled while the daemon was down
 * is claimed and delivered once; a `claimed-by-router` one is not claimed again — its persisted
 * delivery is resumed (deliveries post under fixed command ids, so the host's receipts dedupe a
 * re-post). A message never saved to the queue (the request died first) is dropped.
 *
 * Closures: a target closed before replying delivers "closed before replying"; one closed after a
 * waiter took its reply still has that reply re-delivered (kept in memory when it was handed out)
 * should the call go away; a requester closed first drops its subscriptions and pending
 * deliveries (logged). Notices: an empty final reply, a failed or interrupted
 * bound turn, a message discarded from the target's queue. A delivery past
 * {@link MAX_EXCHANGE_HOPS} (one past the hop of the message that asked) is delivered with the
 * exchange-limit notice and outcome `exchange-limit`; its turn's hop is past the cap, so no tool
 * call from it can cause another turn.
 *
 * A Stop sticks ({@link ReplyRouter.delegatesStopped}): when a chat is stopped (interrupted, its
 * agent stopped, or its tab closed), the delegate stop cascade tells the router BEFORE it interrupts
 * the delegated chats below it, and the router marks everything along those delegate links in one
 * synchronous step. A message still queued for a child is taken back (never run). An open
 * subscription is marked `stopHold`: when its turn settles, an interrupted or failed one ends
 * `stopped` with nothing delivered — so the "interrupted before it replied" notice never wakes the
 * chat the user just stopped — and a completed one's reply is held for the user (Deliver now /
 * Discard), never lost. Deliveries already waiting are not posted either: a notice is dropped, a
 * reply held. The queue asks the router right before every post of its own ({@link
 * ReplyRouter.postVeto}, in the receiver's lane), so a hand-off in flight when the stop lands is
 * held or dropped too, and while a stop is on its way to the host ({@link ReplyRouter.stopRequested})
 * replies to that chat wait. A child the user stops directly, its parent left running, still
 * reports back as before.
 *
 * Additive fields ride the records (the config schemas are `passthrough`): on a subscription
 * `answeredNotice`, `released`, `handOuts`, `lostHandOuts`, `unreadable`, `stopHold` and `rereads`
 * (and `at`, `inputHash` inside its `posted`); on a delivery `held` (posted only by the user's
 * Deliver now), `stopped` (dropped because the chat it was for was stopped) and `notice`.
 */

import { createHash, randomUUID } from "node:crypto";
import { readFile, rename } from "node:fs/promises";
import { basename, dirname } from "node:path";

import type { SessionSummary } from "@orquester/api";
import {
  agentChatRoutes,
  buildThreadMessage,
  delegateAttentionContext,
  delegateAttentionNoticeText,
  exceedsExchangeLimit,
  MAX_EXCHANGE_HOPS,
  MAX_PENDING_REPLY_SUBSCRIPTIONS,
  MAX_TURN_INPUT_CHARS,
  oneLine,
  parseCausedBy,
  parseInterruptCause,
  replyDeliveryContext,
  replyNoticeText,
  SETTLED_TURN_STATES,
  STOP_CASCADED_ACTIVITY_KIND,
  THREAD_MESSAGE_OVERHEAD_CHARS,
  threadMessageContext,
  type AgentChatPendingEventPayload,
  type CallerPrincipal,
  type CausedBy,
  type ComposerContextRecord,
  type DelegateAttentionKind,
  type SecretRequestListResponse,
  type ToolApprovalListResponse,
  REPLY_SUBSCRIPTION_LIMIT,
  TARGET_BUSY,
  WAIT_CYCLE,
  type ReplySubscriptionResponse,
  type ReplyWaitResponse,
  THREAD_HEAD_LOOKUP_MAX,
  THREAD_HISTORY_MAX_TURNS,
  threadHeadQueryParams,
  type ThreadHeadQuery,
  type ThreadHeadResponse,
  type ThreadHistoryPage,
  type ThreadReadResponse,
  type ThreadSnapshotPayload,
  type Turn
} from "@orquester/api/agent-chat";
import {
  createDefaultReplyOutbox,
  parseReplyOutbox,
  serializeReplyOutbox,
  type MergeOutboxEntry,
  type ReplyAttentionNoticeRecord,
  type ReplyDeliveryOutcome,
  type ReplyDeliveryRecord,
  type ReplyOutbox,
  type ReplySubscriptionEnding,
  type ReplySubscriptionRecord
} from "@orquester/config";

import { atomicWriteFile } from "../agent-host/store/files.ts";
import type { DaemonApi } from "../mcp/daemon-api.ts";
import { ToolError } from "../mcp/errors.ts";
import { assistantTextForTurn } from "@orquester/api/agent-chat";
import { LineageError, type DeliveryListener, type LineageSessions, type PostVeto } from "./lineage.ts";
import { approvalPendingRequestId, secretPendingRequestId } from "./summary.ts";
import { registerWait, waitCycleError, waitsOn } from "./waits.ts";

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

export type ReplyErrorCode =
  | "THREAD_NOT_FOUND"
  | "INVALID_COMMAND"
  | "COMMAND_REJECTED"
  | "HOST_UNAVAILABLE"
  | "EXCHANGE_LIMIT"
  | typeof REPLY_SUBSCRIPTION_LIMIT
  | "PERMISSION_DENIED"
  | typeof WAIT_CYCLE
  | typeof TARGET_BUSY;

/** HTTP status per refusal (the routes answer `{error: {code, message}}`). */
export const REPLY_ERROR_STATUS: Record<ReplyErrorCode, number> = {
  THREAD_NOT_FOUND: 404,
  INVALID_COMMAND: 400,
  COMMAND_REJECTED: 409,
  HOST_UNAVAILABLE: 503,
  EXCHANGE_LIMIT: 409,
  REPLY_SUBSCRIPTION_LIMIT: 429,
  PERMISSION_DENIED: 403,
  WAIT_CYCLE: 409,
  TARGET_BUSY: 409
};

export class ReplyError extends Error {
  constructor(
    message: string,
    readonly code: ReplyErrorCode
  ) {
    super(message);
    this.name = "ReplyError";
  }
}

// ---------------------------------------------------------------------------
// Shapes
// ---------------------------------------------------------------------------

/** The delivery queue as the router uses it (`LineageService`). */
export interface DeliveryQueue {
  enqueue(entry: MergeOutboxEntry): Promise<{ delivery: "sent"; seq: number } | { delivery: "queued" }>;
  has(mergeId: string): boolean;
  drop(mergeId: string): Promise<void>;
  /** Take a queued entry back if no post of it started; true when it is gone now. */
  retract(mergeId: string): Promise<boolean>;
  /** Keep a queued entry for the user (Deliver now / Discard), never posted on its own, saying why. */
  hold(mergeId: string, reason: string): Promise<void>;
  /** Look at a receiver's queue again now (a deferral ended). */
  kick(receiverId: string): void;
}

export interface ReplyRouterOptions {
  outboxFile: string;
  sessions: LineageSessions;
  queue: DeliveryQueue;
  logger?: { warn?: (...args: unknown[]) => void };
  now?: () => Date;
  newId?: () => string;
  /** The safety re-check while anything is open; 0 disables it (tests). */
  recheckMs?: number;
  /** Whether the tab records loaded: until then a missing tab is not taken for a closed one. */
  sessionsLoaded?: () => boolean;
  /** A waiter's timer (tests pass a fake clock's). */
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

/**
 * A delivery record with its additive fields: `held` — the chat it is for was stopped while it
 * waited, so it is posted only when the user says Deliver now; `stopped` — dropped for that reason.
 */
type Delivery = ReplyDeliveryRecord & { held?: true; stopped?: true };

/** A delegate link a stop runs down: the stopped (or cascaded) chat and a chat it delegated to. */
export interface StoppedDelegateLink {
  parentId: string;
  childId: string;
}

/** What a held reply says in the delivery queue (the lineage bar shows it with Deliver now / Discard). */
export const HELD_AFTER_STOP_TEXT = "Held because this chat was stopped: Deliver now to hand it over, or Discard it.";

/** Delivery outcomes that carry the child's reply: held after a stop. The rest are notices: dropped. */
const REPLY_OUTCOMES: ReadonlySet<string> = new Set(["reply", "empty", "exchange-limit"]);

/**
 * The post that landed: its command id, the receipt's seq, when, the user message it opened, a
 * hash of the message text (the fallback match, never a `reply: "none"` turn), and the id of the
 * steering message when it joined a running turn.
 */
interface Posted {
  commandId: string;
  seq: number;
  at?: string;
  messageId?: string;
  inputHash?: string;
  steerMessageId?: string;
}

/**
 * `released`: the release tombstone (passthrough, persisted). The requester's waiting call went away
 * (cancelled, or its result never reached the provider): no waiter may take this reply any more —
 * a later wait answers `notify` at once — and its reply goes out as a message.
 */
type Sub = ReplySubscriptionRecord & {
  posted?: Posted;
  ended?: ReplySubscriptionEnding;
  toTitle?: string;
  answeredNotice?: string;
  released?: true;
  /**
   * How many calls a reply was handed to (the first waiter, a late waiter's take-back, a re-sent
   * call answered again) and how many of those calls went away without it (`release` after the
   * hand-out). The reply is re-delivered as a message only once every call that was handed it is
   * gone — so a host re-sending the call after a restart and the first call's undelivered result
   * never both deliver it. Passthrough, persisted.
   */
  handOuts?: number;
  lostHandOuts?: number;
  /** A reply a waiter took could not be read again when its call went away: no message follows. */
  unreadable?: true;
  /**
   * The requester (or a chat above it) was stopped while this waited: its turn's reply, if it
   * completes, is held for the user; an interrupted or failed turn ends it `stopped` (passthrough).
   * Also set when a waiter had already taken the reply: it counts if that call is then released.
   */
  stopHold?: true;
  /**
   * Failed reads of a released reply so far (transient ones are retried by the safety re-check).
   * Only reads that ran count: a look skipped while the history lookup backs off is no attempt.
   */
  rereads?: number;
};

/** What a bound turn (or its absence) produced. */
export type ReplyResult =
  | {
      kind: "turn";
      turnId: string | null;
      state: "completed" | "failed" | "interrupted";
      /** The final assistant text, trimmed ("" for none). */
      reply: string;
      error?: string;
    }
  /**
   * The target is closed. `afterReply`: it had replied (a waiter took the reply), but the reply
   * can no longer be read for a re-delivery — said truthfully, never "closed before replying".
   */
  | { kind: "closed"; afterReply?: true }
  /**
   * No reply will come, said in `text` (a whole sentence for the requester): the message was
   * discarded from the target's queue, its turn was rewound
   * or could not be identified, or the subscription outlived {@link MAX_SUBSCRIPTION_AGE_MS}.
   */
  | { kind: "notice"; text: string };

/**
 * One attached wait. `live` is the liveness token: false once its caller is gone (released,
 * timed out, aborted) — the router hands a result only to a live waiter, else delivers it.
 */
interface Waiter {
  live: boolean;
  resolve(result: ReplyResult): void;
  needsInput(): void;
  /** The caller is gone: settle the wait as `notify` (the reply comes as a message). */
  release(): void;
}

const DEFAULT_RECHECK_MS = 30_000;
/** Reads of a released reply before it is given up as unreadable (the first, then the safety re-checks). */
export const MAX_REDELIVERY_READS = 5;
/** Replies handed to waiters kept in memory, newest last, so a target closing afterwards does not lose them. */
const HANDED_OUT_MEMORY = 32;
/** Events a `/turn` command appends at most (meta, message, turn start): read back from its receipt seq. */
const TURN_COMMAND_EVENTS = 3;
/** `done` subscriptions and final deliveries kept for repeats and late waits; older ones are pruned. */
const DONE_MEMORY = 200;
const MAX_IDEMPOTENCY_KEY_CHARS = 180;
const MAX_WAIT_SECONDS = 600;
/** History pages read looking for a bound turn below the snapshot's window. */
const HISTORY_PAGES = 5;
/** After an inconclusive history lookup, the next one waits this long, doubling up to the max. */
export const HISTORY_RETRY_MIN_MS = 60_000;
export const HISTORY_RETRY_MAX_MS = 60 * 60 * 1000;
/** A subscription open this long ends with a notice and frees its slot (no reply came). */
export const MAX_SUBSCRIPTION_AGE_MS = 7 * 24 * 60 * 60 * 1000;
/** A posted message whose turn could not be identified (no readable receipt events, no fallback match) for this long ends with a notice. */
export const UNBOUND_GRACE_MS = 60 * 60 * 1000;
/** Room the exchange-limit line and the cut marker need below the turn cap. */
const DELIVERY_SLACK_CHARS = 512;
export const REPLY_DELIVERY_MAX_TEXT_CHARS = MAX_TURN_INPUT_CHARS - THREAD_MESSAGE_OVERHEAD_CHARS - DELIVERY_SLACK_CHARS;

// ---------------------------------------------------------------------------
// The router
// ---------------------------------------------------------------------------

/** Passes over one chat at a time: per id, the tail of its passes, and whether one more is already queued on it. */
interface PassChain {
  tail: Map<string, Promise<void>>;
  queued: Set<string>;
}

export class ReplyRouter implements DeliveryListener {
  private api: DaemonApi | null = null;
  private outbox: ReplyOutbox = createDefaultReplyOutbox();
  private readOnly: string | null = null;
  private writes: Promise<void> = Promise.resolve();
  /** Outbox writes queued and not yet landed ({@link hasWorkInFlight}). */
  private pendingWrites = 0;
  private unsubscribe: (() => void) | null = null;
  private recheck: ReturnType<typeof setInterval> | null = null;
  private stopped = false;
  /** Resolved once the boot reconciliation ran; new subscriptions wait for it. */
  private ready: Promise<void> | null = null;
  private readonly waiters = new Map<string, Waiter>();
  /** The looks at a target's thread, per target. */
  private readonly evaluations: PassChain = { tail: new Map(), queued: new Set() };
  /** Deliveries being handed to the queue right now: never twice at once. */
  private readonly handing = new Set<string>();
  /** Released replies being re-delivered right now. */
  private readonly redelivering = new Set<string>();
  /** `claimed-by-router` subscriptions being resumed right now. */
  private readonly resuming = new Set<string>();
  /** Per subscription, when an inconclusive history lookup may run again (and its current delay). */
  private readonly historyBackoff = new Map<string, { nextAt: number; delayMs: number }>();
  /** Per target, the summary fields last evaluated on: an event that changes none of them reads nothing. */
  private readonly seen = new Map<string, string>();
  /**
   * The reply each recent waiter was handed, by subscription: a closed target's thread can no
   * longer be read, so a re-delivery after it closed takes the reply from here (this process only).
   */
  private readonly handedOut = new Map<string, ReplyResult>();
  /** Steps started without a caller awaiting them (deliveries, a wait attaching): {@link whenIdle} waits for them. */
  private readonly inFlight = new Set<Promise<unknown>>();
  /** Chats whose stop is on its way to the host, by count ({@link stopRequested}). */
  private readonly stopping = new Map<string, number>();
  /** The attention scans, per delegated child. */
  private readonly attentionScans: PassChain = { tail: new Map(), queued: new Set() };

  constructor(private readonly opts: ReplyRouterOptions) {}

  // --- lifecycle ------------------------------------------------------------

  /**
   * Read the outbox (missing → empty; unreadable → empty and read-only for this run; not a
   * version-1 outbox → moved aside, empty), then turn every `waiting` and `claimed-by-waiter`
   * subscription into `notify`: no waiter survives a restart.
   */
  async load(): Promise<void> {
    this.outbox = createDefaultReplyOutbox();
    this.readOnly = null;
    let text: string;
    try {
      text = await readFile(this.opts.outboxFile, "utf8");
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code;
      if (code !== "ENOENT") {
        this.readOnly = `the reply outbox could not be read (${code ?? "unknown error"})`;
        this.opts.logger?.warn?.(`[replies] ${this.readOnly}; reply subscriptions are off until the next restart`);
      }
      return;
    }
    try {
      this.outbox = parseReplyOutbox(JSON.parse(text) as unknown);
    } catch (error) {
      const aside = `${this.opts.outboxFile}.corrupt-${this.now().toISOString().replace(/[:.]/g, "-")}`;
      try {
        await rename(this.opts.outboxFile, aside);
        this.opts.logger?.warn?.(`[replies] the reply outbox is not readable (${(error as Error).message}); moved it to ${aside}`);
      } catch {
        this.readOnly = "the reply outbox is corrupt and could not be moved aside";
        this.opts.logger?.warn?.(`[replies] ${this.readOnly}; reply subscriptions are off until the next restart`);
      }
      return;
    }
    let changed = false;
    for (const sub of this.subs()) {
      // The calls a reply was handed to died with the previous process: their releases never come.
      // Holders are counted afresh, so a re-sent call is the only one and its lost result delivers.
      if (sub.state === "done" && sub.ended === "waiter" && !sub.released && ((sub.handOuts ?? 1) !== 0 || (sub.lostHandOuts ?? 0) !== 0)) {
        sub.handOuts = 0;
        sub.lostHandOuts = 0;
        changed = true;
      }
      if (sub.state === "waiting" || sub.state === "claimed-by-waiter") {
        sub.state = "notify";
        sub.updatedAt = this.stamp();
        changed = true;
      }
    }
    if (changed) await this.persist();
  }

  /** Bound by the delivery queue's own `attachApi`: listen on the bus, then reconcile. */
  attachApi(api: DaemonApi): void {
    this.api = api;
    this.unsubscribe?.();
    this.unsubscribe = api.subscribe((event) => {
      if (event.channel !== "sessions") return;
      const id = (event.payload as { id?: unknown } | null)?.id;
      if (typeof id !== "string") return;
      if (event.type === "agentChat.pending") {
        // A request opened or closed on a chat: a delegated child blocked on its user wakes its parent.
        const pending = event.payload as Partial<AgentChatPendingEventPayload>;
        if (pending.open === true) this.track(this.scanAttention(id));
        else if (typeof pending.requestId === "string") this.track(this.attentionClosed(id, pending.requestId));
      }
      if (this.openSubs().some((sub) => sub.toThreadId === id) && this.summaryMoved(id)) void this.evaluate(id);
      if (this.isClosed(id)) {
        this.track(this.requesterClosed(id));
        // A closed child's requests closed with it.
        if (this.notices().some((notice) => notice.fromThreadId === id)) this.track(this.scanAttention(id));
      }
    });
    this.ready = this.track(
      this.reconcile().catch((error: unknown) => {
        this.opts.logger?.warn?.("[replies] the boot reconciliation failed", error);
      })
    );
    this.armRecheck();
  }

  /** Resolves once the boot reconciliation finished (tests, and every new subscription). */
  whenReady(): Promise<void> {
    return this.ready ?? Promise.resolve();
  }

  async stop(): Promise<void> {
    this.stopped = true;
    this.unsubscribe?.();
    this.unsubscribe = null;
    if (this.recheck) clearInterval(this.recheck);
    this.recheck = null;
    await this.writes;
  }

  /** Every readable subscription (tests, views). */
  subscriptions(): readonly ReplySubscriptionRecord[] {
    return this.outbox.subscriptions;
  }

  /** Every readable delivery (tests, views). */
  deliveries(): readonly ReplyDeliveryRecord[] {
    return this.outbox.deliveries;
  }

  // --- subscribe ------------------------------------------------------------

  /**
   * `POST agentChatRoutes.replySubscriptions(targetId)` (socket-only; every field socket-trusted;
   * an agent principal must be `fromThreadId`). Persists the subscription, then hands the message
   * to the delivery queue under the subscription's `commandId`.
   */
  async subscribe(targetId: string, raw: unknown, principal?: CallerPrincipal): Promise<ReplySubscriptionResponse> {
    if (!this.api || !this.ready) throw new ReplyError("Orquester is still starting. Try again in a moment.", "HOST_UNAVAILABLE");
    await this.ready;
    if (this.readOnly !== null) {
      throw new ReplyError("Orquester cannot save reply subscriptions right now; send without a reply, or try again after a restart.", "HOST_UNAVAILABLE");
    }
    const body = record(raw);
    const fromThreadId = body.fromThreadId;
    if (typeof fromThreadId !== "string" || fromThreadId.length === 0 || fromThreadId.length > 200) {
      throw new ReplyError("fromThreadId must name the requesting chat.", "INVALID_COMMAND");
    }
    if (principal?.kind === "agent" && principal.threadId !== fromThreadId) {
      throw new ReplyError("A chat may only ask for replies to itself.", "PERMISSION_DENIED");
    }
    const target = this.opts.sessions.get(targetId);
    if (!target) throw new ReplyError("No chat session with that id.", "THREAD_NOT_FOUND");
    if (!this.opts.sessions.get(fromThreadId)) throw new ReplyError("The requesting chat is not open.", "THREAD_NOT_FOUND");
    if (fromThreadId === targetId) throw new ReplyError("A chat cannot ask itself for a reply.", "INVALID_COMMAND");
    if (body.reply !== "wait" && body.reply !== "notify") throw new ReplyError('reply must be "wait" or "notify".', "INVALID_COMMAND");
    if (typeof body.input !== "string" || body.input.trim().length === 0) throw new ReplyError("input must be a non-empty string.", "INVALID_COMMAND");
    if (body.input.length > MAX_TURN_INPUT_CHARS) {
      throw new ReplyError(`input is ${body.input.length} characters; at most ${MAX_TURN_INPUT_CHARS} fit in a message.`, "INVALID_COMMAND");
    }
    const mode = body.interactionMode;
    if (mode !== undefined && mode !== null && mode !== "default" && mode !== "plan") {
      throw new ReplyError('interactionMode must be "default" or "plan".', "INVALID_COMMAND");
    }
    const origin = body.origin;
    if (origin !== undefined && origin !== null && origin !== "sent" && origin !== "opened" && origin !== "delegated") {
      throw new ReplyError('origin must be "sent", "opened" or "delegated".', "INVALID_COMMAND");
    }
    const causedBy = parseCausedBy(body.causedBy);
    if (!causedBy || causedBy.threadId !== fromThreadId) {
      throw new ReplyError("causedBy must be {threadId: fromThreadId, exchangeId, hop}.", "INVALID_COMMAND");
    }
    if (exceedsExchangeLimit(causedBy)) {
      throw new ReplyError(
        `This exchange reached its limit of ${MAX_EXCHANGE_HOPS} agent-caused turns; summarise for your user instead.`,
        "EXCHANGE_LIMIT"
      );
    }
    const key = body.idempotencyKey;
    if (
      key !== undefined &&
      key !== null &&
      (typeof key !== "string" || key.trim().length === 0 || key.length > MAX_IDEMPOTENCY_KEY_CHARS || key.includes(":"))
    ) {
      throw new ReplyError(`idempotencyKey must be 1 to ${MAX_IDEMPOTENCY_KEY_CHARS} characters, without ":".`, "INVALID_COMMAND");
    }
    if (typeof key === "string") {
      const known = this.subs().find((sub) => sub.fromThreadId === fromThreadId && sub.idempotencyKey === key);
      if (known) {
        if (known.toThreadId !== targetId) throw new ReplyError("That idempotencyKey names a subscription to another chat.", "COMMAND_REJECTED");
        // `queued` would promise a reply that never comes; a repeat that waits hears so from its wait.
        if (body.reply === "notify" && endedUnsent(known)) {
          throw new ReplyError("That message never ran (it was refused, discarded or stopped first), so no reply will come. Send it as a new message if it is still needed.", "COMMAND_REJECTED");
        }
        return this.responseOf(known);
      }
    }
    if (body.attachments !== undefined && body.attachments !== null && !Array.isArray(body.attachments)) {
      throw new ReplyError("attachments must be a list.", "INVALID_COMMAND");
    }
    if (body.context !== undefined && body.context !== null && !Array.isArray(body.context)) {
      throw new ReplyError("context must be a list.", "INVALID_COMMAND");
    }
    const context = Array.isArray(body.context) ? body.context.map((chip, index) => givenChip(index, chip)) : queueContext([threadMessageContext(fromThreadId)]);
    // A wait that would close a cycle is refused before anything is saved or queued.
    if (body.reply === "wait" && waitsOn(targetId, fromThreadId)) {
      throw new ReplyError(waitCycleError(targetId).message, WAIT_CYCLE);
    }
    const pending = this.subs().filter((sub) => sub.fromThreadId === fromThreadId && sub.state !== "done").length;
    if (pending >= MAX_PENDING_REPLY_SUBSCRIPTIONS) {
      throw new ReplyError(
        `This chat already waits for ${pending} replies (limit ${MAX_PENDING_REPLY_SUBSCRIPTIONS}). Wait for some to arrive first.`,
        REPLY_SUBSCRIPTION_LIMIT
      );
    }

    const createdAt = this.stamp();
    const id = this.newId();
    const commandId = this.newId();
    const sub: Sub = {
      id,
      fromThreadId,
      toThreadId: targetId,
      commandId,
      state: body.reply === "wait" ? "waiting" : "notify",
      interactionMode: mode === "plan" ? "plan" : "default",
      exchange: { id: causedBy.exchangeId, hop: causedBy.hop },
      ...(origin === "opened" || origin === "delegated" ? { origin } : {}),
      ...(typeof key === "string" ? { idempotencyKey: key } : {}),
      // The queue entry is the subscription's command id: its first post is `commandId`, a retry
      // `<commandId>:<n>` (`attemptCommandId`); the binding follows the post that landed.
      queueEntryId: commandId,
      createdAt,
      toTitle: target.title
    };
    this.outbox.subscriptions.push(sub);
    // Persisted BEFORE the message goes anywhere.
    if (!(await this.persist())) {
      this.outbox.subscriptions = this.outbox.subscriptions.filter((other) => other !== sub);
      throw new ReplyError("Orquester could not save the reply subscription; try again in a moment.", "HOST_UNAVAILABLE");
    }
    const entry: MergeOutboxEntry = {
      mergeId: commandId,
      parentSessionId: targetId,
      childSessionId: fromThreadId,
      input: body.input,
      queuedAt: createdAt,
      state: "queued",
      attempts: 0,
      kind: "message",
      steer: origin !== "opened" && origin !== "delegated",
      causedBy,
      subscriptionId: id,
      context,
      ...(mode === "plan" ? { interactionMode: "plan" as const } : {}),
      ...(Array.isArray(body.attachments) && body.attachments.length > 0 ? { attachments: body.attachments } : {})
    };
    let result: Awaited<ReturnType<DeliveryQueue["enqueue"]>>;
    try {
      result = await this.opts.queue.enqueue(entry);
    } catch (error) {
      // Nothing was queued or posted: the subscription ends here, and the caller hears why.
      this.finish(sub, "refused");
      this.waiters.delete(sub.id);
      await this.persist();
      if (error instanceof LineageError) {
        throw new ReplyError(error.message, error.code);
      }
      throw new ReplyError("The message could not be sent; try again in a moment.", "HOST_UNAVAILABLE");
    }
    void this.evaluate(targetId);
    return result.delivery === "sent"
      ? { subscriptionId: id, commandId, delivery: "sent", seq: result.seq }
      : { subscriptionId: id, commandId, queueEntryId: commandId, delivery: "queued" };
  }

  private responseOf(sub: Sub): ReplySubscriptionResponse {
    if (sub.posted) return { subscriptionId: sub.id, commandId: sub.commandId, delivery: "sent", seq: sub.posted.seq };
    return { subscriptionId: sub.id, commandId: sub.commandId, queueEntryId: sub.queueEntryId ?? sub.commandId, delivery: "queued" };
  }

  // --- wait -----------------------------------------------------------------

  /**
   * `POST agentChatRoutes.replySubscriptionWait(targetId, subscriptionId)`: attach the requester's
   * waiter until the bound turn's reply, the timeout, or the bound turn needing the target's user.
   * `signal` (the request going away) ends it like the timeout.
   */
  wait(
    targetId: string,
    subscriptionId: string,
    raw: unknown,
    opts: { principal?: CallerPrincipal; signal?: AbortSignal } = {}
  ): Promise<ReplyWaitResponse> {
    // In flight (whenIdle) until the waiter is attached or the wait answered at once — never
    // while it is attached: that lasts until a reply, a release or its timer.
    let attached!: () => void;
    this.track(new Promise<void>((resolve) => (attached = resolve)));
    const answer = this.waitNow(targetId, subscriptionId, raw, opts, attached);
    void answer.then(attached, attached);
    return answer;
  }

  private async waitNow(
    targetId: string,
    subscriptionId: string,
    raw: unknown,
    opts: { principal?: CallerPrincipal; signal?: AbortSignal },
    attached: () => void
  ): Promise<ReplyWaitResponse> {
    if (!this.api || !this.ready) throw new ReplyError("Orquester is still starting. Try again in a moment.", "HOST_UNAVAILABLE");
    await this.ready;
    const sub = this.subs().find((candidate) => candidate.id === subscriptionId && candidate.toThreadId === targetId);
    if (!sub) throw new ReplyError("No reply subscription with that id for this session.", "THREAD_NOT_FOUND");
    if (opts.principal?.kind === "agent" && opts.principal.threadId !== sub.fromThreadId) {
      throw new ReplyError("Only the chat that asked may wait for this reply.", "PERMISSION_DENIED");
    }
    const timeoutSeconds = record(raw).timeoutSeconds;
    if (typeof timeoutSeconds !== "number" || !Number.isInteger(timeoutSeconds) || timeoutSeconds < 1 || timeoutSeconds > MAX_WAIT_SECONDS) {
      throw new ReplyError(`timeoutSeconds must be a whole number from 1 to ${MAX_WAIT_SECONDS}.`, "INVALID_COMMAND");
    }
    if (sub.state === "notify") return this.messageAnswer(sub);
    if (sub.released) {
      // Tombstoned: never attached, never taken back — the reply is (or will be) a message.
      if (sub.unreadable) {
        return { outcome: "replied", turnId: sub.turnId ?? null, state: "failed", error: `The reply could not be read again after the call that took it went away; no message will follow. Read it with read_transcript {sessionId: "${sub.toThreadId}"}.` };
      }
      if (sub.state === "done" && sub.ended !== "delivered" && sub.ended !== "waiter" && sub.ended !== undefined) return this.answerForEnded(sub);
      return this.messageAnswer(sub);
    }
    if (sub.state === "done" && sub.ended !== "delivered" && sub.ended !== undefined) {
      return this.answerForEnded(sub);
    }
    if (sub.state === "claimed-by-router" || sub.state === "done") {
      if (sub.ended === "closed") return { outcome: "closed" };
      // The turn settled before this waiter attached: the reply was queued for the requester —
      // which is busy in this very tool call, so it has not landed. Taken back, it is returned here.
      const taken = await this.takeBack(sub);
      if (taken) return waitResponseOf(taken);
      return this.messageAnswer(sub);
    }
    if (sub.state === "claimed-by-waiter" || this.waiters.has(sub.id)) {
      throw new ReplyError("Another wait already holds this reply.", "COMMAND_REJECTED");
    }
    let unregister: () => void;
    try {
      unregister = registerWait(sub.fromThreadId, sub.toThreadId);
    } catch (error) {
      if (error instanceof ToolError) throw new ReplyError(error.message, WAIT_CYCLE);
      throw error;
    }
    const setTimer = this.opts.setTimer ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
    const clearTimer = this.opts.clearTimer ?? ((handle: unknown) => clearTimeout(handle as ReturnType<typeof setTimeout>));
    return new Promise<ReplyWaitResponse>((resolve) => {
      let settled = false;
      let timer: unknown = null;
      const onAbort = (): void => giveUp("timeout");
      const finishWith = (response: ReplyWaitResponse): void => {
        if (settled) return;
        settled = true;
        waiter.live = false;
        if (this.waiters.get(sub.id) === waiter) this.waiters.delete(sub.id);
        if (timer !== null) clearTimer(timer);
        opts.signal?.removeEventListener("abort", onAbort);
        unregister();
        resolve(response);
      };
      // The waiter's CAS: `waiting → notify`. Lost to the router (it set `claimed-by-waiter`
      // first), the router's result is on its way to `waiter.resolve` — while this waiter is live.
      const giveUp = (reason: "timeout" | "needs-input"): void => {
        if (settled || sub.state !== "waiting" || this.waiters.get(sub.id) !== waiter) return;
        waiter.live = false;
        this.waiters.delete(sub.id);
        sub.state = "notify";
        sub.updatedAt = this.stamp();
        void this.persist().then(() => finishWith({ outcome: "notify", reason, willNotify: true }));
        // Persisted `notify` can now be claimed by the router: look again (the turn may have settled).
        void this.evaluate(sub.toThreadId);
      };
      const waiter: Waiter = {
        live: true,
        resolve: (result) => finishWith(waitResponseOf(result)),
        needsInput: () => giveUp("needs-input"),
        release: () => finishWith({ outcome: "notify", reason: "timeout", willNotify: true })
      };
      this.waiters.set(sub.id, waiter);
      timer = setTimer(() => giveUp("timeout"), timeoutSeconds * 1000);
      if (opts.signal?.aborted) giveUp("timeout");
      else opts.signal?.addEventListener("abort", onAbort, { once: true });
      void this.evaluate(sub.toThreadId);
      attached();
    });
  }

  /**
   * What a wait answers when the reply is (or will be) a message: `notify` — or, when a stop of the
   * requester holds that reply for the user, that no message comes on its own (an agent acts on
   * `willNotify`).
   */
  private messageAnswer(sub: Sub): ReplyWaitResponse {
    const delivery = (this.outbox.deliveries as Delivery[]).find((d) => d.subscriptionId === sub.id);
    const held = delivery ? delivery.held && (delivery.state === "pending" || delivery.state === "queued") : sub.stopHold;
    if (!held) return { outcome: "notify", reason: "timeout", willNotify: true };
    return { outcome: "replied", turnId: sub.turnId ?? null, state: "failed", error: this.noticeText("stop-held", sub) };
  }

  /**
   * What a wait on a subscription that already ended answers, truthfully: the reply again when a
   * wait already took it (it is never delivered as a message too); `closed`; or, for one that
   * ended without a reply (dropped, refused, discarded), a `failed` answer saying no reply comes.
   */
  private async answerForEnded(sub: Sub): Promise<ReplyWaitResponse> {
    if (sub.ended === "closed") return { outcome: "closed" };
    if (sub.ended === "stopped") return { outcome: "replied", turnId: sub.turnId ?? null, state: "interrupted", error: this.noticeText("stopped", sub) };
    if (sub.ended === "waiter" && sub.answeredNotice !== undefined) {
      return { outcome: "replied", turnId: null, state: "failed", error: sub.answeredNotice };
    }
    if (sub.ended === "waiter") {
      const { result } = await this.readHandedOut(sub);
      // Released while the reply was read (every holder gone): it is a message now.
      if (sub.released) return this.messageAnswer(sub);
      // It replied and closed, and the reply is gone: said so, and nobody holds it now.
      if (result?.kind === "closed" && result.afterReply) {
        return { outcome: "replied", turnId: sub.turnId ?? null, state: "failed", error: this.closedAfterReplyText(sub) };
      }
      // A re-sent call (same idempotency key) is handed the reply again: one more holder.
      if (result && sub.state === "done") {
        sub.handOuts = (sub.handOuts ?? 1) + 1;
        this.rememberHandedOut(sub, result);
        await this.persist();
        return waitResponseOf(result);
      }
      return { outcome: "replied", turnId: sub.turnId ?? null, state: "failed", error: "This reply was already returned to an earlier wait; no message will follow." };
    }
    return { outcome: "replied", turnId: null, state: "failed", error: "This exchange ended without a reply; no message will follow." };
  }

  /**
   * `POST …/reply-subscriptions/:subscriptionId/release` (socket-only): the requester's waiting
   * call went away — cancelled (`DaemonApi.request` cannot abort its inject, so the caller says so)
   * or its result never reached the provider. Deterministic in every order, by a persisted tombstone
   * (`released`):
   * - a waiter attached: marked dead at once (the router never hands it a result) and `waiting →
   *   notify` (CAS, persisted) — the reply comes as a message;
   * - none attached yet: `waiting → notify` all the same, and a wait that attaches later answers
   *   `notify` at once — it can never become `claimed-by-waiter`;
   * - a waiter already took the reply (`done`, ended `waiter`, or taken back from the queue): the
   *   reply is re-delivered as a message, once (one delivery record per subscription).
   */
  async release(
    targetId: string,
    subscriptionId: string,
    principal?: CallerPrincipal
  ): Promise<{ released: boolean; state: ReplySubscriptionRecord["state"] }> {
    if (!this.api || !this.ready) throw new ReplyError("Orquester is still starting. Try again in a moment.", "HOST_UNAVAILABLE");
    const sub = this.subs().find((candidate) => candidate.id === subscriptionId && candidate.toThreadId === targetId);
    if (!sub) throw new ReplyError("No reply subscription with that id for this session.", "THREAD_NOT_FOUND");
    if (principal?.kind === "agent" && principal.threadId !== sub.fromThreadId) {
      throw new ReplyError("Only the chat that asked may release this wait.", "PERMISSION_DENIED");
    }
    const waiter = this.waiters.get(sub.id);
    if (sub.state === "done" && sub.ended === "waiter" && !waiter) {
      return this.releaseHandedOut(sub);
    }
    sub.released = true;
    if (waiter) {
      waiter.live = false;
      this.waiters.delete(sub.id);
    }
    if (sub.state === "waiting") {
      sub.state = "notify";
      sub.updatedAt = this.stamp();
    }
    await this.persist();
    if (waiter) {
      waiter.release();
      void this.evaluate(sub.toThreadId);
      return { released: true, state: sub.state };
    }
    void this.evaluate(sub.toThreadId);
    return { released: false, state: sub.state };
  }

  /**
   * A release after a waiter took the reply: one holder fewer. Once every call it was handed to is
   * gone, the reply is re-delivered as a message — the tombstone and the delivery in ONE persisted
   * write (no crash leaves a released record without its delivery). A reply that cannot be read
   * again is recorded as such (`unreadable`), so no wait promises a message that never comes.
   */
  private async releaseHandedOut(sub: Sub): Promise<{ released: boolean; state: ReplySubscriptionRecord["state"] }> {
    sub.lostHandOuts = (sub.lostHandOuts ?? 0) + 1;
    if (sub.lostHandOuts < (sub.handOuts ?? 1) || sub.released) {
      // Another call still holds it (a re-sent call answered again), or it was already re-delivered.
      await this.persist();
      return { released: false, state: sub.state };
    }
    const existing = (this.outbox.deliveries as Delivery[]).find((d) => d.subscriptionId === sub.id);
    if (existing) {
      // Taken back from the queue for a waiter: put back, with the tombstone, in one write
      // (after a stop of the requester: a reply held for the user, a notice still dropped).
      sub.released = true;
      if (existing.state === "dropped") {
        if (sub.stopHold && !REPLY_OUTCOMES.has(existing.outcome)) {
          existing.stopped = true;
          this.finish(sub, "stopped");
        } else {
          existing.state = "pending";
          if (sub.stopHold) existing.held = true;
        }
      }
      await this.persist();
      await this.hand(existing);
      return { released: true, state: sub.state };
    }
    sub.released = true;
    return (await this.redeliver(sub)) ? { released: true, state: sub.state } : { released: false, state: sub.state };
  }

  /**
   * Re-deliver a released reply a waiter took: read it again and claim it for the router — the
   * delivery and the tombstone in one write. A target closed since is no reason to lose the reply:
   * the requester still gets its text (the reply this process handed out); only a reply that can
   * no longer be read at all becomes a notice that the target closed after replying. A read that
   * fails is retried by the safety re-check (`recheckNow`), up to {@link MAX_REDELIVERY_READS}
   * reads that actually ran; only then is the reply `unreadable` (a later wait says no message
   * follows). True once the delivery is recorded.
   */
  private async redeliver(sub: Sub): Promise<boolean> {
    if (this.redelivering.has(sub.id)) return false;
    this.redelivering.add(sub.id);
    try {
      let result: ReplyResult | null;
      let read = true;
      if (sub.answeredNotice !== undefined) result = { kind: "notice", text: sub.answeredNotice };
      else ({ result, read } = await this.readHandedOut(sub));
      if (this.outbox.deliveries.some((d) => d.subscriptionId === sub.id) || sub.state !== "done" || sub.ended !== "waiter") return false;
      if (!result) {
        // A look that read nothing (the history lookup is backing off) is not a failed read — but the
        // release's tombstone and holder count are saved now, so a restart still re-delivers it.
        if (!read) {
          await this.persist();
          return false;
        }
        sub.rereads = (sub.rereads ?? 0) + 1;
        if (sub.rereads >= MAX_REDELIVERY_READS) {
          sub.unreadable = true;
          this.opts.logger?.warn?.("[replies] a released reply could not be read again; not re-delivered", { subscriptionId: sub.id });
        }
        await this.persist();
        return false;
      }
      // claimForRouter persists the claim, the delivery and the tombstone together.
      const deliver = await this.claimForRouter(sub, result);
      if (this.outbox.deliveries.some((d) => d.subscriptionId === sub.id)) {
        this.handedOut.delete(sub.id);
        await deliver();
        return true;
      }
      // No delivery: the requester closed or was stopped (claimForRouter recorded the end — and with
      // it the tombstone and the counts, which memory keeps as written), or the write failed and
      // nothing was recorded: the re-check tries again.
      return false;
    } finally {
      this.redelivering.delete(sub.id);
    }
  }

  /** Released replies still to be re-delivered (a read failed): the safety re-check retries them. */
  private pendingRedeliveries(): Sub[] {
    return this.subs().filter(
      (sub) => sub.released && sub.state === "done" && sub.ended === "waiter" && !sub.unreadable && !this.outbox.deliveries.some((d) => d.subscriptionId === sub.id)
    );
  }

  /**
   * A reply the router queued for a requester whose waiter attached only afterwards. Taken
   * back (CAS on the delivery: a `pending` one is marked `dropped` before it is handed; a `queued`
   * one is retracted from the queue in the requester's lane) and returned to the waiter — or null
   * once a post of it may have started, or for a notice.
   */
  private async takeBack(sub: Sub): Promise<ReplyResult | null> {
    const delivery = this.outbox.deliveries.find((d) => d.subscriptionId === sub.id);
    if (!delivery || (delivery as { notice?: unknown }).notice === true || this.handing.has(delivery.id)) return null;
    if (delivery.state !== "pending" && delivery.state !== "queued") return null;
    const result = await this.resultFor(sub);
    // The waiting call may have been released meanwhile: a cancelled waiter never receives the reply.
    if (!result || result.kind !== "turn" || sub.released) return null;
    if (delivery.state === "queued") {
      if (this.handing.has(delivery.id) || !(await this.opts.queue.retract(delivery.queueEntryId ?? delivery.id))) return null;
      if (sub.released) {
        // Released while the entry came out of the queue: it goes back in, as a message.
        delivery.state = "pending";
        await this.persist();
        await this.hand(delivery);
        return null;
      }
    } else if (this.handing.has(delivery.id)) {
      return null;
    }
    if (delivery.state !== "pending" && delivery.state !== "queued") return null;
    delivery.state = "dropped";
    this.finish(sub, "waiter");
    sub.handOuts = 1;
    this.rememberHandedOut(sub, result);
    await this.persist();
    return result;
  }

  // --- the delivery queue's hooks (DeliveryListener) -----------------------------

  /** A queued entry's turn landed: bind a message's subscription, or mark a reply delivered. */
  async posted(entry: MergeOutboxEntry, commandId: string, seq: number): Promise<void> {
    if (entry.kind === "reply") {
      const notice = this.notices().find((n) => n.commandId === entry.mergeId);
      if (notice) {
        if (notice.state !== "delivered") {
          notice.state = "delivered";
          notice.updatedAt = this.stamp();
          await this.persist();
        }
        return;
      }
      const delivery = this.outbox.deliveries.find((d) => (d.queueEntryId ?? d.id) === entry.mergeId);
      if (delivery && delivery.state !== "delivered") {
        delivery.state = "delivered";
        delivery.deliveredAt = this.stamp();
        await this.persist();
      }
      return;
    }
    if (entry.kind !== "message" || entry.subscriptionId === undefined) return;
    const sub = this.subs().find((candidate) => candidate.id === entry.subscriptionId);
    if (!sub || sub.posted) return;
    const { turnId, ...binding } = await this.bindingOf(entry.parentSessionId, commandId, seq);
    sub.posted = {
      commandId,
      seq,
      at: this.stamp(),
      // The host stores the text trimmed (`parseTurnInput`): hashed as it will be read back.
      inputHash: hashText(entry.input.trim()),
      ...binding
    };
    if (turnId !== undefined) sub.turnId = turnId;
    sub.updatedAt = this.stamp();
    await this.persist();
    void this.evaluate(entry.parentSessionId);
  }

  /** A pending entry was discarded (Deliver now / Discard): a reply dropped, or a message that never ran. */
  async discarded(entry: MergeOutboxEntry, bySessionId: string): Promise<void> {
    if (entry.kind === "reply") {
      const notice = this.notices().find((n) => n.commandId === entry.mergeId);
      if (notice) {
        if (notice.state !== "dropped" && notice.state !== "delivered") {
          notice.state = "dropped";
          notice.updatedAt = this.stamp();
          await this.persist();
        }
        return;
      }
      const delivery = this.outbox.deliveries.find((d) => (d.queueEntryId ?? d.id) === entry.mergeId);
      if (delivery && delivery.state !== "dropped" && delivery.state !== "delivered") {
        delivery.state = "dropped";
        await this.persist();
      }
      return;
    }
    if (entry.kind !== "message" || entry.subscriptionId === undefined) return;
    const sub = this.subs().find((candidate) => candidate.id === entry.subscriptionId);
    if (!sub || (sub.state !== "waiting" && sub.state !== "notify")) return;
    if (bySessionId === sub.fromThreadId) {
      // The requester took its own message back: nothing to tell it, a waiter hears it at once.
      const waiter = this.waiters.get(sub.id);
      this.finish(sub, "discarded");
      await this.persist();
      waiter?.resolve({ kind: "notice", text: "You discarded the message before it ran, so no reply will come." });
      return;
    }
    // The claim is recorded before the queue lets the entry go; its delivery follows outside the
    // target's lane (it goes into the requester's).
    const deliver = await this.claim(sub, { kind: "notice", text: this.noticeText("discarded", sub) });
    this.track(deliver());
  }

  // --- attention: a delegated child blocked on its user ------------------------------

  /**
   * A delegated child (lineage `delegate`, its parent waiting for its reply: an open `notify` or
   * `waiting` subscription) opened a question, approval or secret request and is blocked on it: one
   * short notice turn goes to the parent — per request id, ever — through the delivery queue (kind
   * `reply`, a fixed command id, queued while the parent is busy). Each notice is persisted BEFORE
   * it is handed, so a restart neither loses nor repeats it; one whose request closes before it is
   * posted is taken back. Serialized per child, one pass queued at most.
   */
  private scanAttention(childId: string): Promise<void> {
    return this.queuePass(this.attentionScans, childId, () => this.scanAttentionNow(childId), "[replies] could not look at a delegated chat's open requests");
  }

  /** The parent's open subscription to its delegated child `childId` the notice rides (its newest), or undefined. */
  private attentionSubscription(childId: string): { sub: Sub; child: SessionSummary } | undefined {
    const child = this.opts.sessions.get(childId);
    const lineage = child?.lineage;
    if (!child || lineage?.relation !== "delegate" || this.isClosed(lineage.parentThreadId)) return undefined;
    const subs = this.openSubs().filter(
      (sub) =>
        sub.toThreadId === childId &&
        sub.fromThreadId === lineage.parentThreadId &&
        (sub.state === "notify" || sub.state === "waiting")
    );
    const sub = subs.sort((a, b) => a.createdAt.localeCompare(b.createdAt)).at(-1);
    return sub ? { sub, child } : undefined;
  }

  private async scanAttentionNow(childId: string): Promise<void> {
    const api = this.api;
    if (!api || this.stopped || this.readOnly !== null) return;
    if (this.isClosed(childId)) {
      // Its requests closed with it: nothing unposted about it is worth a turn any more.
      await this.retractNotices((notice) => notice.fromThreadId === childId);
      return;
    }
    const found = this.attentionSubscription(childId);
    const unposted = this.notices().some((notice) => notice.fromThreadId === childId && (notice.state === "pending" || notice.state === "queued"));
    if (!found && !unposted) return;
    const { requests, head } = await this.openRequestsOf(api, childId);
    // Requests that closed meanwhile (answered, dismissed, timed out) take their unposted notices with them.
    const open = new Set(requests.map((request) => request.requestId));
    await this.retractNotices((notice) => notice.fromThreadId === childId && !open.has(notice.requestId));
    if (!found) return;
    const { sub, child } = found;
    const known = new Set(this.notices().filter((notice) => notice.fromThreadId === childId).map((notice) => notice.requestId));
    const fresh = requests.filter((request) => !known.has(request.requestId));
    if (fresh.length === 0) return;
    const created = fresh.map((request) => this.makeNotice(sub, child, request, head));
    this.notices().push(...created);
    // Persisted BEFORE anything is handed: a crash after this re-hands them under the same ids.
    if (!(await this.persist())) {
      this.outbox.attentionNotices = this.notices().filter((notice) => !created.includes(notice));
      return;
    }
    for (const notice of created) await this.handNotice(notice);
  }

  /**
   * The child's open requests, in the ids `agentChat.pending` announces them under: the host's
   * questions and approvals (its head), the daemon's secret cards and Orquester approval cards.
   * A list that cannot be read contributes nothing this pass.
   */
  private async openRequestsOf(
    api: DaemonApi,
    childId: string
  ): Promise<{ requests: Array<{ requestId: string; kind: DelegateAttentionKind; quote: string }>; head: ThreadHeadResponse | null }> {
    const requests: Array<{ requestId: string; kind: DelegateAttentionKind; quote: string }> = [];
    let head: ThreadHeadResponse | null = null;
    try {
      head = await readThreadHead(api, childId, {});
      for (const question of head.pending.userInputs) {
        const quote = (question.questions ?? [])
          .map((entry) => (typeof entry.question === "string" ? entry.question.trim() : ""))
          .filter(Boolean)
          .join(" / ");
        requests.push({ requestId: question.requestId, kind: "question", quote });
      }
      for (const approval of head.pending.approvals) {
        requests.push({ requestId: approval.requestId, kind: "approval", quote: approval.detail?.trim() || approval.requestKind });
      }
    } catch {
      // The head could not be read: the next pass looks again.
    }
    const secrets = await api.request("GET", agentChatRoutes.secretRequests(childId)).catch(() => null);
    if (secrets && secrets.status < 400) {
      for (const request of (secrets.body as SecretRequestListResponse | null)?.requests ?? []) {
        requests.push({ requestId: secretPendingRequestId(request.requestId), kind: "secret", quote: request.name });
      }
    }
    const cards = await api.request("GET", agentChatRoutes.toolApprovals(childId)).catch(() => null);
    if (cards && cards.status < 400) {
      for (const card of (cards.body as ToolApprovalListResponse | null)?.approvals ?? []) {
        requests.push({ requestId: approvalPendingRequestId(card.approvalId), kind: "approval", quote: card.title });
      }
    }
    return { requests, head };
  }

  /** One notice: the hop after the child's running turn, past the cap marked as such. */
  private makeNotice(
    sub: Sub,
    child: SessionSummary,
    request: { requestId: string; kind: DelegateAttentionKind; quote: string },
    head: ThreadHeadResponse | null
  ): ReplyAttentionNoticeRecord {
    const running = head?.recentTurns.at(-1)?.causedBy;
    const replying = running !== undefined && running.exchangeId === sub.exchange.id ? running.hop : sub.exchange.hop;
    const hop = replying + 1;
    const causedBy: CausedBy = { threadId: child.id, exchangeId: sub.exchange.id, hop: Math.min(hop, MAX_EXCHANGE_HOPS + 1) };
    let text = delegateAttentionNoticeText({ title: child.title, sessionId: child.id, requestId: request.requestId, kind: request.kind, quote: request.quote });
    if (exceedsExchangeLimit({ hop })) {
      text = `${text}\n\n${replyNoticeText("exchange-limit", { title: child.title, sessionId: child.id })}`;
    }
    const id = this.newId();
    return {
      id,
      subscriptionId: sub.id,
      toThreadId: sub.fromThreadId,
      fromThreadId: child.id,
      requestId: request.requestId,
      kind: request.kind,
      commandId: id,
      input: buildThreadMessage({
        origin: "attention",
        fromTitle: child.title,
        fromSessionId: child.id,
        ...(child.projectPath ? { fromProject: projectLabel(child.projectPath) } : {}),
        text
      }),
      interactionMode: sub.interactionMode,
      causedBy,
      state: "pending",
      createdAt: this.stamp()
    };
  }

  /** Into the parent's delivery queue (kind `reply`, its fixed id): only a `pending` notice, never twice at once. */
  private async handNotice(notice: ReplyAttentionNoticeRecord): Promise<void> {
    if (notice.state !== "pending" || this.handing.has(notice.id)) return;
    this.handing.add(notice.id);
    try {
      if (this.isClosed(notice.toThreadId) || this.isClosed(notice.fromThreadId)) {
        notice.state = "dropped";
        notice.updatedAt = this.stamp();
        await this.persist();
        return;
      }
      const entry: MergeOutboxEntry = {
        mergeId: notice.commandId,
        parentSessionId: notice.toThreadId,
        childSessionId: notice.fromThreadId,
        input: notice.input,
        queuedAt: notice.createdAt,
        state: "queued",
        attempts: 0,
        kind: "reply",
        causedBy: notice.causedBy,
        // Bound to the subscription: posted only as a new turn, at the parent's next idle point.
        subscriptionId: notice.subscriptionId,
        context: queueContext([delegateAttentionContext(notice.fromThreadId)]),
        ...(notice.interactionMode === "plan" ? { interactionMode: "plan" as const } : {})
      };
      try {
        const result = await this.opts.queue.enqueue(entry);
        // An immediate post already marked it delivered (`posted`).
        if (notice.state === "pending") notice.state = result.delivery === "sent" ? "delivered" : "queued";
      } catch (error) {
        // Stays `pending`: the safety re-check (or the next boot) hands it again under the same id.
        this.opts.logger?.warn?.("[replies] an attention notice could not be queued yet", { noticeId: notice.id, error: (error as Error)?.message });
      }
      notice.updatedAt = this.stamp();
      await this.persist();
    } finally {
      this.handing.delete(notice.id);
    }
  }

  /**
   * The notices `which` selects that have not been posted: taken back from the queue and dropped,
   * so a parent is never woken for a request that closed (answered, or its chat closed) first. A
   * notice being handed right now, or one whose post already started, is left to land.
   */
  private async retractNotices(which: (notice: ReplyAttentionNoticeRecord) => boolean): Promise<void> {
    let changed = false;
    for (const notice of this.notices()) {
      if (!which(notice) || this.handing.has(notice.id)) continue;
      const taken =
        notice.state === "pending" || (notice.state === "queued" && (await this.opts.queue.retract(notice.commandId)));
      if (!taken) continue;
      notice.state = "dropped";
      notice.updatedAt = this.stamp();
      changed = true;
    }
    if (changed) await this.persist();
  }

  /** `agentChat.pending` closed `requestId` on `childId`: its notice, if not posted yet, is taken back. */
  private attentionClosed(childId: string, requestId: string): Promise<void> {
    return this.retractNotices((notice) => notice.fromThreadId === childId && notice.requestId === requestId);
  }

  /** Every notice addressed to `requesterId` and not yet posted: dropped (the requester closed). */
  private async dropNoticesTo(requesterId: string): Promise<boolean> {
    let changed = false;
    for (const notice of this.notices()) {
      if (notice.toThreadId !== requesterId || (notice.state !== "pending" && notice.state !== "queued")) continue;
      if (notice.state === "queued") await this.opts.queue.drop(notice.commandId);
      notice.state = "dropped";
      notice.updatedAt = this.stamp();
      changed = true;
    }
    return changed;
  }

  /** The children worth a look for open requests: a delegate with an open subscription from its parent, asking now. */
  private attentionCandidates(): string[] {
    const ids = new Set<string>();
    for (const sub of this.openSubs()) {
      if (sub.state !== "notify" && sub.state !== "waiting") continue;
      const child = this.opts.sessions.get(sub.toThreadId);
      if (child?.lineage?.relation !== "delegate" || child.lineage.parentThreadId !== sub.fromThreadId) continue;
      if (child.hasPendingApprovals || child.hasPendingUserInput) ids.add(child.id);
    }
    return [...ids];
  }

  /** Notices persisted and never handed, or handed and missing from the queue (a write that did not land): handed again. */
  private async resumeNotices(): Promise<void> {
    for (const notice of this.notices()) {
      if (notice.state === "queued" && !this.opts.queue.has(notice.commandId)) {
        // Every post and discard is recorded here first, so this is a queue write that did not
        // land: handed again under the same id (the host's receipt dedupes a re-post).
        notice.state = "pending";
      }
      if (notice.state === "pending") await this.handNotice(notice);
    }
  }

  private notices(): ReplyAttentionNoticeRecord[] {
    this.outbox.attentionNotices ??= [];
    return this.outbox.attentionNotices;
  }

  // --- reconciliation and evaluation ------------------------------------------------

  /** Once the API is bound: every open subscription and every pending delivery, re-read. */
  private async reconcile(): Promise<void> {
    for (const sub of this.openSubs()) {
      if (sub.state === "claimed-by-router") {
        await this.resumeClaimed(sub);
        continue;
      }
      if (!sub.posted && !this.opts.queue.has(sub.queueEntryId ?? sub.commandId)) {
        // Never posted and not in the queue: the request died before its message was saved
        // (a post or a discard is recorded here before the entry leaves the queue).
        this.opts.logger?.warn?.("[replies] a subscription whose message was never saved was dropped", { subscriptionId: sub.id });
        this.finish(sub, "dropped");
        await this.persist();
      }
    }
    for (const delivery of this.outbox.deliveries) {
      if (delivery.state === "pending") await this.hand(delivery);
      else if (delivery.state === "queued" && !this.opts.queue.has(delivery.queueEntryId ?? delivery.id)) {
        // Every post and discard is recorded here first, so this is a queue write that did not
        // land: hand it again under the same id (the host's receipt dedupes a re-post).
        this.opts.logger?.warn?.("[replies] a queued reply missing from the delivery queue is queued again", { deliveryId: delivery.id });
        delivery.state = "pending";
        await this.hand(delivery);
      }
    }
    // A released reply whose re-delivery was not recorded yet (its read failed): tried again.
    for (const sub of this.pendingRedeliveries()) await this.redeliver(sub);
    // Attention notices persisted and not yet in the queue are handed (again, under their ids);
    // every child with one unposted, or asking its user now, is looked at afresh — a request that
    // opened or closed while the daemon was down is found here, never only by a bus event.
    await this.resumeNotices();
    const unposted = this.notices().filter((notice) => notice.state === "pending" || notice.state === "queued").map((notice) => notice.fromThreadId);
    await Promise.all([...new Set([...unposted, ...this.attentionCandidates()])].map((id) => this.scanAttention(id)));
    for (const requester of new Set(this.openSubs().map((sub) => sub.fromThreadId))) {
      if (this.isClosed(requester)) await this.requesterClosed(requester);
    }
    await Promise.all([...new Set(this.openSubs().map((sub) => sub.toThreadId))].map((id) => this.evaluate(id)));
  }

  /**
   * A `claimed-by-router` subscription: its persisted delivery resumes, never a second claim. One
   * without a delivery record (written by a build before claim and record were one write) has its
   * result read again — at boot and on every safety re-check, so it is never stranded.
   */
  private async resumeClaimed(sub: Sub): Promise<void> {
    if (this.resuming.has(sub.id)) return;
    this.resuming.add(sub.id);
    try {
      await this.resumeClaimedNow(sub);
    } finally {
      this.resuming.delete(sub.id);
    }
  }

  private async resumeClaimedNow(sub: Sub): Promise<void> {
    const delivery = this.outbox.deliveries.find((d) => d.subscriptionId === sub.id);
    if (delivery) {
      if (delivery.state === "pending") await this.hand(delivery);
      else if (sub.state !== "done") {
        this.finish(sub, sub.ended === "closed" ? "closed" : "delivered");
        await this.persist();
      }
      return;
    }
    const result = await this.resultFor(sub);
    if (!result) return;
    const deliver = await this.claimForRouter(sub, result);
    await deliver();
  }

  /** The bound turn's result now, for a subscription already claimed; null while it cannot be read. */
  private async resultFor(sub: Sub): Promise<ReplyResult | null> {
    return (await this.readResult(sub)).result;
  }

  /**
   * {@link resultFor}, saying whether a read actually ran: `read` is false when nothing was read
   * (no API yet, or the history lookup is backing off) — such a miss is no failed read.
   */
  private async readResult(sub: Sub): Promise<{ result: ReplyResult | null; read: boolean }> {
    if (this.isClosed(sub.toThreadId)) return { result: { kind: "closed" }, read: true };
    const api = this.api;
    if (!api) return { result: null, read: false };
    // The head first: a bound turn still running has no result yet, and that needs no window.
    const ahead = await this.runningBoundTurns(api, sub.toThreadId, [sub]);
    if (ahead === "unreadable") return { result: null, read: true };
    if (ahead !== null) return { result: null, read: true };
    let snap: ThreadSnapshotPayload;
    try {
      snap = await readThread(api, sub.toThreadId);
    } catch {
      return { result: null, read: true };
    }
    const turn = this.boundTurn(sub, snap);
    if (turn) return { result: SETTLED_TURN_STATES.has(turn.state) ? resultOf(snap, turn, sub.posted?.steerMessageId) : null, read: true };
    const outside = await this.lookOutsideWindow(api, sub, snap);
    if (outside.kind === "found") return { result: outside.result, read: true };
    return { result: null, read: !(outside.kind === "unknown" && outside.deferred === true) };
  }

  /**
   * The reply a waiter already took, for handing it out again: read afresh while the target is
   * open; once it closed (its thread can no longer be read), the reply this process handed out —
   * or, without one, the target closed after replying.
   */
  private async readHandedOut(sub: Sub): Promise<{ result: ReplyResult | null; read: boolean }> {
    if (!this.isClosed(sub.toThreadId)) return this.readResult(sub);
    return { result: this.handedOut.get(sub.id) ?? { kind: "closed", afterReply: true }, read: true };
  }

  /** Keep the reply a waiter was handed (the newest {@link HANDED_OUT_MEMORY}). */
  private rememberHandedOut(sub: Sub, result: ReplyResult): void {
    if (result.kind !== "turn") return;
    this.handedOut.delete(sub.id);
    this.handedOut.set(sub.id, result);
    for (const id of this.handedOut.keys()) {
      if (this.handedOut.size <= HANDED_OUT_MEMORY) break;
      this.handedOut.delete(id);
    }
  }

  /**
   * A bound turn missing from the snapshot may only have left its retained window (lazy boot,
   * retention): looked up in the indexed history (`GET …/history`, a few pages) before anything is
   * concluded. `found` (with its result once it settled — the index records completion, not the
   * end state, so a settled one reads `completed`), `absent` (the thread holds no such turn: no
   * older history, or every page read), or `unknown` (no usable index, or not reached; `deferred`
   * when no lookup ran because an earlier inconclusive one is backing off).
   */
  private async lookOutsideWindow(
    api: DaemonApi,
    sub: Sub,
    snap: ThreadSnapshotPayload
  ): Promise<{ kind: "found"; result: ReplyResult | null } | { kind: "absent" } | { kind: "unknown"; deferred?: true }> {
    const messageId = sub.posted?.messageId;
    if (messageId === undefined && sub.turnId === undefined) return { kind: "unknown" };
    const bounds = snap.history;
    if (!bounds || !bounds.hasOlder) return { kind: "absent" };
    // Recency: the message was posted after the oldest turn the window still holds, so its turn
    // would be in the window — its absence there is conclusive (a rewind), no history read.
    const oldest = snap.turns[0]?.requestedAt;
    const postedAt = sub.posted?.at;
    if (oldest !== undefined && postedAt !== undefined && Date.parse(postedAt) >= Date.parse(oldest)) return { kind: "absent" };
    // An inconclusive lookup is not repeated on every look: it backs off (1 min, doubling to 1 h).
    const backoff = this.historyBackoff.get(sub.id);
    const nowMs = this.now().getTime();
    if (backoff && nowMs < backoff.nextAt) return { kind: "unknown", deferred: true };
    const outcome = await this.readHistoryFor(api, sub, bounds.indexed ? bounds.beforeCursor : null, bounds.indexed);
    if (outcome.kind === "unknown") {
      const delayMs = Math.min(backoff ? backoff.delayMs * 2 : HISTORY_RETRY_MIN_MS, HISTORY_RETRY_MAX_MS);
      this.historyBackoff.set(sub.id, { nextAt: nowMs + delayMs, delayMs });
    } else {
      this.historyBackoff.delete(sub.id);
    }
    return outcome;
  }

  /** The history pages below the window, read for one bound turn (see {@link lookOutsideWindow}). */
  private async readHistoryFor(
    api: DaemonApi,
    sub: Sub,
    firstCursor: string | null,
    indexed: boolean
  ): Promise<{ kind: "found"; result: ReplyResult | null } | { kind: "absent" } | { kind: "unknown" }> {
    if (!indexed) return { kind: "unknown" };
    const messageId = sub.posted?.messageId;
    let cursor = firstCursor;
    for (let page = 0; cursor !== null && page < HISTORY_PAGES; page += 1) {
      let body: ThreadHistoryPage;
      try {
        const res = await api.request("GET", agentChatRoutes.history(sub.toThreadId), {
          query: { before: cursor, turns: String(THREAD_HISTORY_MAX_TURNS) }
        });
        if (res.status >= 400) return { kind: "unknown" };
        body = res.body as ThreadHistoryPage;
      } catch {
        return { kind: "unknown" };
      }
      const turn = body.turns.find(
        (candidate) => (sub.turnId !== undefined && candidate.turnId === sub.turnId) || (messageId !== undefined && candidate.userMessageId === messageId)
      );
      if (turn) {
        return {
          kind: "found",
          result:
            turn.completedAt === null
              ? null
              : { kind: "turn", turnId: turn.turnId, state: "completed", reply: replyText(body.items, turn.turnId, sub.posted?.steerMessageId) }
        };
      }
      cursor = body.page.beforeCursor;
    }
    return cursor === null ? { kind: "absent" } : { kind: "unknown" };
  }

  /**
   * Whether a target's summary moved since its last evaluation (latest turn, its state, open
   * requests, session status): a bus event that changes none of them needs no thread read.
   */
  private summaryMoved(targetId: string): boolean {
    const summary = this.opts.sessions.get(targetId);
    const key = summary
      ? JSON.stringify([
          summary.latestTurn?.turnId ?? null,
          summary.latestTurn?.state ?? null,
          summary.hasPendingApprovals === true,
          summary.hasPendingUserInput === true,
          summary.chatSessionStatus ?? null
        ])
      : "closed";
    if (this.seen.get(targetId) === key) return false;
    this.seen.set(targetId, key);
    return true;
  }

  /**
   * Resolves once nothing is in flight: every target's evaluation has finished, every step started
   * without an awaiting caller (a delivery, a requester's closure, a wait still attaching) is done,
   * and the queued outbox writes have landed. It loops while work keeps arriving, so work those
   * steps start meanwhile is waited for too (tests wait on it instead of counting event-loop
   * turns). It waits for in-flight work only, never for timers: an attached waiter, its timeout
   * and the safety re-check's next tick are not work in flight. What the delivery queue does with
   * a handed delivery afterwards is the queue's (`LineageService.whenIdle`).
   */
  async whenIdle(): Promise<void> {
    while (this.hasWorkInFlight()) await Promise.all([...this.evaluations.tail.values(), ...this.attentionScans.tail.values(), ...this.inFlight, this.writes]);
  }

  /** True while a step is in flight (see {@link whenIdle}). */
  hasWorkInFlight(): boolean {
    return this.evaluations.tail.size > 0 || this.attentionScans.tail.size > 0 || this.inFlight.size > 0 || this.pendingWrites > 0;
  }

  /** Count a step nobody awaits as in flight until it settles ({@link whenIdle}); never rejects. */
  private track<T>(step: Promise<T>): Promise<T | void> {
    const tracked = step.catch((error: unknown) => {
      this.opts.logger?.warn?.("[replies] a background step failed", error);
    });
    this.inFlight.add(tracked);
    void tracked.then(() => this.inFlight.delete(tracked));
    return tracked;
  }

  /** Look at a target's thread for its open subscriptions: serialized per target, one pass queued at most. */
  private evaluate(targetId: string): Promise<void> {
    return this.queuePass(this.evaluations, targetId, () => this.evaluateNow(targetId), "[replies] could not look at a target's reply");
  }

  /** Run `step` once every pass before it on `id` ended; with one already queued, that one is answered. A failure is only logged. */
  private queuePass(chain: PassChain, id: string, step: () => Promise<void>, warning: string): Promise<void> {
    const before = chain.tail.get(id) ?? Promise.resolve();
    if (chain.queued.has(id)) return before;
    chain.queued.add(id);
    const run = before
      .then(async () => {
        chain.queued.delete(id);
        await step();
      })
      .catch((error: unknown) => {
        this.opts.logger?.warn?.(warning, error);
      });
    chain.tail.set(id, run);
    void run.then(() => {
      if (chain.tail.get(id) === run) chain.tail.delete(id);
    });
    return run;
  }

  private async evaluateNow(targetId: string): Promise<void> {
    const api = this.api;
    if (!api || this.stopped) return;
    const open = (sub: Sub): boolean => sub.toThreadId === targetId && (sub.state === "waiting" || sub.state === "notify");
    // Past the maximum age: no reply came; the requester hears so and its slot is freed.
    for (const sub of this.openSubs().filter(open)) {
      if (this.ageMs(sub.createdAt) > MAX_SUBSCRIPTION_AGE_MS) {
        // Its message, if still queued, never runs: the requester is told no reply will come.
        if (!sub.posted) await this.opts.queue.drop(sub.queueEntryId ?? sub.commandId);
        const deliver = await this.claim(sub, { kind: "notice", text: this.noticeText("expired", sub) });
        await deliver();
      }
    }
    const subs = this.openSubs().filter(open);
    if (subs.length === 0) return;
    if (this.isClosed(targetId)) {
      for (const sub of subs) {
        if (!sub.posted) await this.opts.queue.drop(sub.queueEntryId ?? sub.commandId);
        const deliver = await this.claim(sub, { kind: "closed" });
        await deliver();
      }
      return;
    }
    // The head first: while every posted message's turn is found still running, it decides alone —
    // the same as the loop below decides on a snapshot holding those turns — and the window is not
    // read. A turn that settled, or one the head cannot place, takes the whole snapshot.
    const posted = subs.filter((sub) => sub.posted && (sub.state === "waiting" || sub.state === "notify"));
    // Nothing posted yet (every message still queued): nothing a read could decide.
    if (posted.length === 0) return;
    // If the host went away just after accepting the post, retry the receipt read. A steer
    // has no turn of its own for the opening-message hash fallback to find.
    let rebound = false;
    for (const sub of posted) {
      const receipt = sub.posted;
      if (!receipt || sub.turnId !== undefined || receipt.messageId !== undefined) continue;
      const { turnId, ...binding } = await this.bindingOf(targetId, receipt.commandId, receipt.seq);
      if (turnId === undefined && binding.messageId === undefined) continue;
      if (turnId !== undefined) sub.turnId = turnId;
      Object.assign(receipt, binding);
      rebound = true;
    }
    if (rebound) await this.persist();
    const ahead = await this.runningBoundTurns(api, targetId, posted);
    if (ahead === "unreadable") return;
    if (ahead !== null) {
      let moved = false;
      for (const sub of posted) {
        const turn = ahead.turns.get(sub)!;
        if (turn.turnId !== null && sub.turnId !== turn.turnId) {
          sub.turnId = turn.turnId;
          moved = true;
        }
        // The turn this message caused asks the target's user something.
        if (ahead.asking) this.waiters.get(sub.id)?.needsInput();
      }
      if (moved) await this.persist();
      return;
    }
    let snap: ThreadSnapshotPayload;
    try {
      snap = await readThread(api, targetId);
    } catch {
      return;
    }
    const asking = snap.pending.approvals.length + snap.pending.userInputs.length > 0;
    let dirty = false;
    for (const sub of subs) {
      if (!sub.posted || (sub.state !== "waiting" && sub.state !== "notify")) continue;
      const turn = this.boundTurn(sub, snap);
      if (!turn) {
        if (sub.posted.messageId !== undefined || sub.turnId !== undefined) {
          const outside = await this.lookOutsideWindow(api, sub, snap);
          if (outside.kind === "found") {
            if (outside.result) {
              const deliver = await this.claim(sub, outside.result);
              await deliver();
            }
            continue;
          }
          if (outside.kind === "unknown") continue;
        }
        if (this.bindingLost(sub, snap)) {
          // Rewound away, or never identifiable: no reply will come for it.
          const deliver = await this.claim(sub, { kind: "notice", text: this.noticeText("lost", sub) });
          await deliver();
        }
        continue;
      }
      if (turn.turnId !== null && sub.turnId !== turn.turnId) {
        sub.turnId = turn.turnId;
        dirty = true;
      }
      if (turn.state === "interrupted" && this.stoppedByCascade(sub, snap, turn)) {
        // Interrupted because the chat that asked was stopped, but heard of only now (the stop's
        // own ending was not written): it wakes nobody either.
        const waiter = this.waiters.get(sub.id);
        this.finish(sub, "stopped");
        dirty = true;
        waiter?.resolve({ kind: "notice", text: this.noticeText("stopped", sub) });
      } else if (SETTLED_TURN_STATES.has(turn.state)) {
        const deliver = await this.claim(sub, resultOf(snap, turn, sub.posted?.steerMessageId));
        await deliver();
      } else if (asking) {
        // The turn this message caused asks the target's user something: the waiter returns,
        // the subscription stays `notify`.
        this.waiters.get(sub.id)?.needsInput();
      }
    }
    if (dirty) await this.persist();
  }

  /**
   * Whether the delegate stop cascade interrupted `turn` (its `STOP_CASCADED_ACTIVITY_KIND` row on
   * that turn): the requester, or a chat above it, was stopped. Only for a delegate link — the
   * cascade follows nothing else.
   */
  private stoppedByCascade(sub: Sub, snap: ThreadSnapshotPayload, turn: Turn): boolean {
    const target = this.opts.sessions.get(sub.toThreadId);
    if (target?.lineage?.relation !== "delegate" || target.lineage.parentThreadId !== sub.fromThreadId) return false;
    return snap.items.some(
      (item) =>
        item.kind === "activity" &&
        item.activityKind === STOP_CASCADED_ACTIVITY_KIND &&
        item.turnId === turn.turnId &&
        parseInterruptCause(item.payload) !== undefined
    );
  }

  /**
   * The turn a posted message opened: by its recorded turn id, else by the user message the
   * command appended (`Turn.userMessageId`). Without a recorded message (the receipt's events
   * could not be read back): the requester's turn at this exchange hop whose own user message is
   * this very text (by hash — never a `reply: "none"` message's turn, whose header differs) and
   * that no other subscription holds, oldest first.
   */
  private boundTurn(sub: Sub, snap: ThreadSnapshotPayload): Turn | undefined {
    if (sub.turnId !== undefined) {
      const byId = snap.turns.find((turn) => turn.turnId === sub.turnId);
      if (byId) return byId;
    }
    const messageId = sub.posted?.messageId;
    if (messageId !== undefined) return snap.turns.find((turn) => turn.userMessageId === messageId);
    const inputHash = sub.posted?.inputHash;
    if (sub.turnId !== undefined || inputHash === undefined) return undefined;
    const held = new Set(
      this.subs()
        .filter((other) => other !== sub && other.toThreadId === sub.toThreadId && other.turnId !== undefined)
        .map((other) => other.turnId!)
    );
    const textOf = (id: string | undefined): string | undefined => {
      const item = id === undefined ? undefined : snap.items.find((candidate) => candidate.kind === "message" && candidate.id === id);
      return item?.kind === "message" ? item.text : undefined;
    };
    return snap.turns.find((turn) => {
      if (turn.causedBy?.threadId !== sub.fromThreadId || turn.causedBy.exchangeId !== sub.exchange.id || turn.causedBy.hop !== sub.exchange.hop) return false;
      if (turn.turnId !== null && held.has(turn.turnId)) return false;
      const text = textOf(turn.userMessageId);
      return text !== undefined && hashText(text.trim()) === inputHash;
    });
  }

  /**
   * What the target's HEAD alone says of `subs`' bound turns: each one's turn, found by its turn id
   * or its message (the first two of {@link boundTurn}'s rules, over the whole window through the
   * head's `matchedTurns`) and still unsettled — with whether the target asks its user something.
   * Null when any of them settled, is not in the window, or can only be found by its text: then the
   * whole snapshot decides. `unreadable` when the head could not be read (a snapshot read failing
   * the same way).
   */
  private async runningBoundTurns(
    api: DaemonApi,
    targetId: string,
    subs: readonly Sub[]
  ): Promise<{ asking: boolean; turns: Map<Sub, Turn> } | null | "unreadable"> {
    const turnIds = [...new Set(subs.flatMap((sub) => (sub.turnId !== undefined ? [sub.turnId] : [])))];
    const messageIds = [...new Set(subs.flatMap((sub) => (sub.posted?.messageId !== undefined ? [sub.posted.messageId] : [])))];
    if (subs.some((sub) => sub.turnId === undefined && sub.posted?.messageId === undefined)) return null;
    if (turnIds.length > THREAD_HEAD_LOOKUP_MAX || messageIds.length > THREAD_HEAD_LOOKUP_MAX) return null;
    let head: ThreadHeadResponse;
    try {
      head = await readThreadHead(api, targetId, { turnIds, messageIds });
    } catch {
      return "unreadable";
    }
    const matched = head.matchedTurns;
    if (subs.length > 0 && matched === undefined) return null;
    const turns = new Map<Sub, Turn>();
    for (const sub of subs) {
      const byId = sub.turnId !== undefined ? matched!.find((turn) => turn.turnId === sub.turnId) : undefined;
      const messageId = sub.posted?.messageId;
      const turn = byId ?? (messageId !== undefined ? matched!.find((turn) => turn.userMessageId === messageId) : undefined);
      if (turn === undefined || SETTLED_TURN_STATES.has(turn.state)) return null;
      turns.set(sub, turn);
    }
    return { asking: head.pending.approvals.length + head.pending.userInputs.length > 0, turns };
  }

  /**
   * A posted message's turn is gone for good: its user message and its turn are both absent from
   * the thread (a rewind), or it could not be identified at all for {@link UNBOUND_GRACE_MS}.
   */
  private bindingLost(sub: Sub, snap: ThreadSnapshotPayload): boolean {
    const messageId = sub.posted?.messageId;
    if (messageId !== undefined) {
      return !snap.turns.some((turn) => turn.userMessageId === messageId) && !snap.items.some((item) => item.id === messageId);
    }
    if (sub.turnId !== undefined) return !snap.turns.some((turn) => turn.turnId === sub.turnId);
    return this.ageMs(sub.posted?.at ?? sub.createdAt) > UNBOUND_GRACE_MS;
  }

  /**
   * What the command `commandId` opened, from its receipt's events: the user message of a new turn,
   * or the running turn and the user message that steered it.
   */
  private async bindingOf(targetId: string, commandId: string, seq: number): Promise<{ messageId?: string; turnId?: string; steerMessageId?: string }> {
    const api = this.api;
    if (!api) return {};
    try {
      const res = await api.request("GET", agentChatRoutes.thread(targetId), {
        query: { after: String(Math.max(0, seq - TURN_COMMAND_EVENTS)) }
      });
      const body = res.body as ThreadReadResponse | null;
      if (res.status >= 400 || body?.kind !== "events") return {};
      const own = body.events.filter((event) => event.commandId === commandId);
      const start = own.find((event) => event.type === "thread.turn-start-requested");
      if (start?.type === "thread.turn-start-requested") return { messageId: start.payload.messageId };
      const message = own.find((event) => event.type === "thread.message-sent" && event.payload.role === "user");
      if (message?.type === "thread.message-sent") {
        return message.payload.turnId !== null
          ? { turnId: message.payload.turnId, steerMessageId: message.payload.messageId }
          : { messageId: message.payload.messageId };
      }
      return {};
    } catch {
      return {};
    }
  }

  // --- claiming and delivering ------------------------------------------------------

  /**
   * The router's CAS on a settled (or ended) bound turn, persisted before any effect — a failed
   * write aborts it (state restored; the next look tries again). A LIVE waiter is handed the
   * result; a waiter released meanwhile is not, and the result is delivered instead. Returns the
   * delivery step of a router claim (a no-op otherwise): the caller runs it now or, inside another
   * chat's lane, outside it.
   */
  private async claim(sub: Sub, result: ReplyResult): Promise<() => Promise<void>> {
    const nothing = async (): Promise<void> => undefined;
    if (sub.state !== "waiting" && sub.state !== "notify") return nothing;
    if (sub.stopHold && !completed(result)) {
      // Stopped with the chat that asked: no notice wakes it (a completed reply is held instead).
      const waiter = this.waiters.get(sub.id);
      this.finish(sub, "stopped");
      await this.persist();
      waiter?.resolve({ kind: "notice", text: this.noticeText("stopped", sub) });
      return nothing;
    }
    const waiter = sub.state === "waiting" && !sub.released ? this.waiters.get(sub.id) : undefined;
    if (waiter?.live) {
      sub.state = "claimed-by-waiter";
      sub.updatedAt = this.stamp();
      if (!(await this.persist())) {
        sub.state = "waiting";
        return nothing;
      }
      if (waiter.live) {
        waiter.resolve(result);
        this.finish(sub, result.kind === "closed" ? "closed" : "waiter");
        sub.handOuts = 1;
        this.rememberHandedOut(sub, result);
        if (result.kind === "notice") sub.answeredNotice = result.text;
        await this.persist();
        return nothing;
      }
      // Released while the claim was written: nobody reads that answer, so it is delivered.
      sub.state = "notify";
    }
    return this.claimForRouter(sub, result);
  }

  /**
   * `waiting | notify → claimed-by-router` and the delivery record in ONE persisted write, so no
   * crash leaves a claim without its delivery. A requester already closed drops it instead; one
   * stopped meanwhile gets a completed reply held for the user, and nothing about any other end.
   */
  private async claimForRouter(sub: Sub, result: ReplyResult): Promise<() => Promise<void>> {
    const nothing = async (): Promise<void> => undefined;
    // One delivery per subscription, whoever claims (a boot reconciliation and a re-check may
    // resume the same claim at once): an existing record is handed, never a second one made.
    const existing = this.outbox.deliveries.find((d) => d.subscriptionId === sub.id);
    if (existing) return () => this.hand(existing);
    const prior = sub.state;
    if (this.isClosed(sub.fromThreadId)) {
      this.opts.logger?.warn?.("[replies] the requester closed before its reply arrived; dropped", { subscriptionId: sub.id });
      this.finish(sub, "dropped");
      await this.persist();
      return nothing;
    }
    if (sub.stopHold && !completed(result)) {
      this.finish(sub, "stopped");
      await this.persist();
      return nothing;
    }
    const delivery: Delivery = this.makeDelivery(sub, result);
    // The chat that asked was stopped while it waited: the reply waits for the user.
    if (sub.stopHold) delivery.held = true;
    sub.state = "claimed-by-router";
    sub.updatedAt = this.stamp();
    if (result.kind === "closed") sub.ended = "closed";
    this.outbox.deliveries.push(delivery);
    if (!(await this.persist())) {
      sub.state = prior;
      this.outbox.deliveries = this.outbox.deliveries.filter((other) => other !== delivery);
      return nothing;
    }
    return () => this.hand(delivery);
  }

  private makeDelivery(sub: Sub, result: ReplyResult): ReplyDeliveryRecord & { notice?: true } {
    const id = this.newId();
    const title = this.titleOf(sub);
    const project = this.opts.sessions.get(sub.toThreadId)?.projectPath ?? "";
    // The running turn may belong to a different exchange. Advance the requester's own hop.
    const hop = sub.exchange.hop + 1;
    const over = exceedsExchangeLimit({ hop });
    const causedBy: CausedBy = { threadId: sub.toThreadId, exchangeId: sub.exchange.id, hop: Math.min(hop, MAX_EXCHANGE_HOPS + 1) };
    let outcome: ReplyDeliveryOutcome;
    let text: string;
    const notice = { title, sessionId: sub.toThreadId };
    if (result.kind === "closed") {
      outcome = "closed";
      text = replyNoticeText(result.afterReply ? "closed-after-reply" : "closed", notice);
    } else if (result.kind === "notice") {
      outcome = "failed";
      text = result.text;
    } else if (result.state !== "completed") {
      outcome = result.state;
      text = replyNoticeText(result.state, { ...notice, ...(result.error ? { error: result.error } : {}) });
    } else if (result.reply.length === 0) {
      outcome = "empty";
      text = replyNoticeText("empty", notice);
    } else {
      outcome = "reply";
      text = cutReply(result.reply, sub.toThreadId);
    }
    if (over) {
      outcome = "exchange-limit";
      text = `${text}\n\n${replyNoticeText("exchange-limit", notice)}`;
    }
    const input = buildThreadMessage({
      origin: "reply",
      fromTitle: title,
      fromSessionId: sub.toThreadId,
      ...(project ? { fromProject: projectLabel(project) } : {}),
      text
    });
    return {
      id,
      subscriptionId: sub.id,
      toThreadId: sub.fromThreadId,
      fromThreadId: sub.toThreadId,
      commandId: id,
      queueEntryId: id,
      ...(result.kind === "turn" && result.turnId !== null ? { turnId: result.turnId } : {}),
      outcome,
      input,
      // An answer that beat its waiter to the queue must stay available for takeBack.
      ...(outcome === "reply" && sub.state === "notify" && (sub.origin ?? "sent") === "sent" ? { steer: true as const } : {}),
      interactionMode: sub.interactionMode,
      causedBy,
      state: "pending",
      createdAt: this.stamp(),
      // A notice is never taken back by a late waiter: it carries no reply.
      ...(result.kind === "notice" || result.kind === "closed" ? { notice: true as const } : {})
    };
  }

  /**
   * Into the requester's delivery queue (kind `reply`, a fixed id). Only a `pending` delivery, and never twice at once (`handing`).
   */
  private async hand(delivery: ReplyDeliveryRecord): Promise<void> {
    if (delivery.state !== "pending" || this.handing.has(delivery.id)) return;
    this.handing.add(delivery.id);
    try {
      await this.handNow(delivery);
    } finally {
      this.handing.delete(delivery.id);
    }
  }

  private async handNow(delivery: ReplyDeliveryRecord): Promise<void> {
    const sub = this.subs().find((candidate) => candidate.id === delivery.subscriptionId);
    if (this.isClosed(delivery.toThreadId)) {
      delivery.state = "dropped";
      if (sub && sub.state !== "done") this.finish(sub, "dropped");
      this.opts.logger?.warn?.("[replies] the requester closed before its reply arrived; dropped", { deliveryId: delivery.id });
      await this.persist();
      return;
    }
    const held = (delivery as Delivery).held === true;
    const entry: MergeOutboxEntry = {
      mergeId: delivery.queueEntryId ?? delivery.id,
      parentSessionId: delivery.toThreadId,
      childSessionId: delivery.fromThreadId,
      input: delivery.input,
      queuedAt: delivery.createdAt,
      // Held after a stop: it waits for the user's Deliver now, never for an idle point.
      state: held ? "failed" : "queued",
      ...(held ? { error: HELD_AFTER_STOP_TEXT, held: true as const } : {}),
      attempts: 0,
      kind: "reply",
      steer: delivery.steer,
      causedBy: delivery.causedBy,
      subscriptionId: delivery.subscriptionId,
      context: queueContext([replyDeliveryContext(delivery.fromThreadId)]),
      ...(delivery.interactionMode === "plan" ? { interactionMode: "plan" as const } : {})
    };
    try {
      const result = await this.opts.queue.enqueue(entry);
      // An immediate post already marked it delivered (`posted`).
      if (delivery.state === "pending") delivery.state = result.delivery === "sent" ? "delivered" : "queued";
    } catch (error) {
      // Stays `pending`: the safety re-check (or the next boot) hands it again under the same id.
      this.opts.logger?.warn?.("[replies] a reply could not be queued yet", { deliveryId: delivery.id, error: (error as Error)?.message });
      await this.persist();
      return;
    }
    if (sub && sub.state !== "done") this.finish(sub, sub.ended === "closed" ? "closed" : "delivered");
    await this.persist();
  }

  /** A requester closed: its open subscriptions (and their waiters) and undelivered replies are dropped (logged). */
  private async requesterClosed(requesterId: string): Promise<void> {
    if (!this.isClosed(requesterId)) return;
    let changed = false;
    for (const sub of this.openSubs()) {
      if (sub.fromThreadId !== requesterId || sub.state === "claimed-by-router") continue;
      const waiter = this.waiters.get(sub.id);
      this.finish(sub, "dropped");
      // Its wait ends now, its registration released (the chat that waited is gone).
      waiter?.resolve({ kind: "closed" });
      changed = true;
    }
    for (const delivery of this.outbox.deliveries) {
      if (delivery.toThreadId !== requesterId || (delivery.state !== "pending" && delivery.state !== "queued")) continue;
      if (delivery.state === "queued") await this.opts.queue.drop(delivery.queueEntryId ?? delivery.id);
      delivery.state = "dropped";
      changed = true;
    }
    if (await this.dropNoticesTo(requesterId)) changed = true;
    if (changed) {
      this.opts.logger?.warn?.("[replies] a requester closed: its pending replies were dropped", { requesterId });
      await this.persist();
    }
  }

  /**
   * A chat was stopped — interrupted, its agent stopped, or its tab closed — and the delegate stop
   * cascade is about to interrupt the chats it delegated to (`links`: every delegate link of the
   * stopped tree, the root's own and those below). Called BEFORE those interrupts are posted. Every
   * record is marked in ONE synchronous step (before this method's first await), and the queue
   * asks {@link postVeto} right before each post of its own, so nothing in flight slips through:
   * - an open subscription along a link: a message of it still queued for the child is taken back
   *   (ended `stopped`); a posted one is marked `stopHold` — its turn's reply, if the turn
   *   completes, is held for the user, an interrupted or failed turn ends it `stopped` with nothing
   *   delivered; a live waiter returns at once;
   * - a subscription whose reply a waiter took is marked `stopHold` too: the stopped call may never
   *   hand it to the provider, and its release then re-delivers it under the same rule;
   * - a delivery already waiting for the stopped chat is not posted: a notice (an interrupted,
   *   failed or closed turn) is dropped, a real reply is held for the user (Deliver now / Discard);
   * - an attention notice waiting for it is dropped.
   * The children's own transcripts keep everything (`read_transcript`).
   */
  async delegatesStopped(links: readonly StoppedDelegateLink[]): Promise<void> {
    if (links.length === 0) return;
    const linked = (from: string, to: string): boolean => links.some((link) => link.parentId === from && link.childId === to);
    // --- one synchronous step: every mark lands before anything can post ---
    const waiters: { sub: Sub; waiter: Waiter }[] = [];
    const unposted: string[] = [];
    const settling = new Set<string>();
    for (const sub of this.subs()) {
      if (!linked(sub.fromThreadId, sub.toThreadId)) continue;
      if (sub.state === "claimed-by-waiter" || (sub.state === "done" && sub.ended === "waiter")) {
        // The stop may end the call that took the reply: released afterwards, it is held.
        sub.stopHold = true;
        continue;
      }
      if (sub.state !== "waiting" && sub.state !== "notify") continue;
      const waiter = this.waiters.get(sub.id);
      if (waiter?.live) waiters.push({ sub, waiter });
      if (!sub.posted) {
        // Never ran: taken back, and nothing will come of it.
        unposted.push(sub.queueEntryId ?? sub.commandId);
        this.finish(sub, "stopped");
        continue;
      }
      sub.stopHold = true;
      sub.updatedAt = this.stamp();
      settling.add(sub.toThreadId);
    }
    const queuedHeld: string[] = [];
    const queuedDropped: string[] = [];
    for (const delivery of this.outbox.deliveries as Delivery[]) {
      if ((delivery.state !== "pending" && delivery.state !== "queued") || delivery.held || !linked(delivery.toThreadId, delivery.fromThreadId)) continue;
      const entryId = delivery.queueEntryId ?? delivery.id;
      if (REPLY_OUTCOMES.has(delivery.outcome)) {
        delivery.held = true;
        if (delivery.state === "queued") queuedHeld.push(entryId);
      } else {
        if (delivery.state === "queued") queuedDropped.push(entryId);
        delivery.state = "dropped";
        delivery.stopped = true;
      }
    }
    for (const notice of this.notices()) {
      if ((notice.state !== "pending" && notice.state !== "queued") || !linked(notice.toThreadId, notice.fromThreadId)) continue;
      if (notice.state === "queued") queuedDropped.push(notice.commandId);
      notice.state = "dropped";
      notice.updatedAt = this.stamp();
    }
    // --- then the effects ---
    await this.persist();
    for (const { sub, waiter } of waiters) waiter.resolve({ kind: "notice", text: this.noticeText("stop-wait", sub) });
    for (const entryId of unposted) await this.opts.queue.drop(entryId);
    for (const entryId of queuedHeld) await this.opts.queue.hold(entryId, HELD_AFTER_STOP_TEXT);
    for (const entryId of queuedDropped) await this.opts.queue.drop(entryId);
    // A child that finished before the stop: its reply is claimed (and held) now, not lost.
    for (const childId of settling) void this.evaluate(childId);
  }

  /**
   * {@link DeliveryListener.postVeto}: right before the queue posts a `reply` entry on its own,
   * the record decides — held after a stop (kept for the user), dropped after a stop (taken off the
   * queue), or deferred while a stop of its receiver is on its way to the host.
   */
  postVeto(entry: MergeOutboxEntry): PostVeto {
    if (entry.kind !== "reply") return null;
    const delivery = (this.outbox.deliveries as Delivery[]).find((d) => (d.queueEntryId ?? d.id) === entry.mergeId);
    if (delivery?.held) return { action: "hold", reason: HELD_AFTER_STOP_TEXT };
    if (delivery?.state === "dropped") return { action: "drop" };
    const notice = this.notices().find((n) => n.commandId === entry.mergeId);
    if (notice?.state === "dropped") return { action: "drop" };
    if (this.stopping.has(entry.parentSessionId)) return { action: "defer" };
    return null;
  }

  /**
   * A stop of `sessionId` is on its way to the host (the command route, before it forwards): until
   * {@link stopResolved}, no reply is posted to it on the queue's own — a turn the stop settles
   * cannot be woken in the moment before the stop's own marks land.
   */
  stopRequested(sessionId: string): void {
    this.stopping.set(sessionId, (this.stopping.get(sessionId) ?? 0) + 1);
  }

  /** The host answered that stop (its marks, when it took it, already made): replies may flow again. */
  stopResolved(sessionId: string): void {
    const left = (this.stopping.get(sessionId) ?? 1) - 1;
    if (left > 0) {
      this.stopping.set(sessionId, left);
      return;
    }
    this.stopping.delete(sessionId);
    this.opts.queue.kick(sessionId);
  }

  // --- helpers ----------------------------------------------------------------

  private subs(): Sub[] {
    return this.outbox.subscriptions as Sub[];
  }

  private openSubs(): Sub[] {
    return this.subs().filter((sub) => sub.state !== "done");
  }

  /** A tab missing from the records, once they are known to have loaded. */
  private isClosed(sessionId: string): boolean {
    return (this.opts.sessionsLoaded?.() ?? true) && this.opts.sessions.get(sessionId) === undefined;
  }

  private finish(sub: Sub, ended: ReplySubscriptionEnding): void {
    this.historyBackoff.delete(sub.id);
    sub.state = "done";
    sub.ended = ended;
    sub.updatedAt = this.stamp();
  }

  private titleOf(sub: Sub): string {
    return this.opts.sessions.get(sub.toThreadId)?.title ?? sub.toTitle ?? sub.toThreadId;
  }

  /** A taken reply whose target closed and which can no longer be read (a wait's `error`). */
  private closedAfterReplyText(sub: Sub): string {
    return replyNoticeText("closed-after-reply", { title: this.titleOf(sub), sessionId: sub.toThreadId });
  }

  /** The sentence a requester reads when no reply will come (`ReplyResult` kind `notice`). */
  private noticeText(kind: "discarded" | "lost" | "expired" | "stopped" | "stop-wait" | "stop-held", sub: Sub): string {
    const title = oneLine(this.titleOf(sub)) || "Untitled";
    const look = `Read what it did with read_transcript {sessionId: "${sub.toThreadId}"}.`;
    switch (kind) {
      case "discarded":
        return `Your message to "${title}" was discarded from its queue before it ran, so no reply will come.`;
      case "lost":
        return `Orquester lost track of the turn your message to "${title}" started (it was rewound, or could not be identified), so no reply will come. ${look}`;
      case "stop-held":
        return `You were stopped after asking "${title}", so its reply is not delivered as a message: when it comes, it is held for the user to deliver or discard. ${look}`;
      case "stop-wait":
        return `You were stopped while waiting for "${title}". Its reply, if one comes, is held for the user and not delivered on its own. ${look}`;
      case "stopped":
        return `"${title}" was stopped together with the chat that asked, so no reply will come. ${look}`;
      case "expired":
        return `No reply from "${title}" came within ${Math.round(MAX_SUBSCRIPTION_AGE_MS / 86_400_000)} days; Orquester stopped waiting for it. ${look}`;
    }
  }

  private ageMs(iso: string): number {
    const at = Date.parse(iso);
    return Number.isNaN(at) ? 0 : this.now().getTime() - at;
  }

  private now(): Date {
    return this.opts.now?.() ?? new Date();
  }

  private stamp(): string {
    return this.now().toISOString();
  }

  private newId(): string {
    return (this.opts.newId ?? randomUUID)();
  }

  private armRecheck(): void {
    const ms = this.opts.recheckMs ?? DEFAULT_RECHECK_MS;
    if (ms <= 0 || this.stopped || this.recheck) return;
    this.recheck = setInterval(() => this.track(this.recheckNow()), ms);
    this.recheck.unref?.();
  }

  /** The safety re-check's pass (run by its timer; tests call it directly instead of waiting). */
  async recheckNow(): Promise<void> {
    if (this.stopped) return;
    const work: Promise<unknown>[] = [];
    for (const delivery of this.outbox.deliveries) if (delivery.state === "pending") work.push(this.hand(delivery));
    for (const sub of this.openSubs()) if (sub.state === "claimed-by-router") work.push(this.resumeClaimed(sub));
    for (const sub of this.pendingRedeliveries()) work.push(this.redeliver(sub));
    for (const notice of this.notices()) if (notice.state === "pending") work.push(this.handNotice(notice));
    for (const id of this.attentionCandidates()) work.push(this.scanAttention(id));
    // Closures no bus event reported (tabs closed before the records loaded) are found here too.
    for (const id of new Set(this.openSubs().map((sub) => sub.fromThreadId))) work.push(this.requesterClosed(id));
    for (const id of new Set(this.openSubs().map((sub) => sub.toThreadId))) work.push(this.evaluate(id));
    await Promise.all(work.map((p) => p.catch(() => undefined)));
  }

  /** Done records beyond {@link DONE_MEMORY} leave the file, oldest first; open ones never do. */
  private prune(): void {
    const done = this.subs().filter((sub) => sub.state === "done");
    if (done.length > DONE_MEMORY) {
      const drop = new Set(done.slice(0, done.length - DONE_MEMORY));
      this.outbox.subscriptions = this.outbox.subscriptions.filter((sub) => !drop.has(sub as Sub));
    }
    const final = this.outbox.deliveries.filter((d) => d.state === "delivered" || d.state === "dropped");
    if (final.length > DONE_MEMORY) {
      const drop = new Set(final.slice(0, final.length - DONE_MEMORY));
      this.outbox.deliveries = this.outbox.deliveries.filter((d) => !drop.has(d));
    }
    const settledNotices = this.notices().filter((notice) => notice.state === "delivered" || notice.state === "dropped");
    if (settledNotices.length > DONE_MEMORY) {
      const drop = new Set(settledNotices.slice(0, settledNotices.length - DONE_MEMORY));
      this.outbox.attentionNotices = this.notices().filter((notice) => !drop.has(notice));
    }
  }

  /**
   * Written in order, the latest state each time; unreadable entries and unknown top-level keys go
   * back as they came. Resolves false when the write failed (or the outbox is read-only this run).
   */
  private persist(): Promise<boolean> {
    if (this.readOnly !== null) return Promise.resolve(false);
    this.prune();
    const snapshot = serializeReplyOutbox(this.outbox);
    const attempt = this.writes.then(() =>
      atomicWriteFile(this.opts.outboxFile, snapshot).then(
        () => true,
        (error: unknown) => {
          this.opts.logger?.warn?.("[replies] could not write the reply outbox", error);
          return false;
        }
      )
    );
    this.pendingWrites += 1;
    this.writes = attempt.then(() => {
      this.pendingWrites -= 1;
    });
    return attempt;
  }
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

function record(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : {};
}

/** A short, stable hash of a message text (the binding fallback compares texts by it). */
function hashText(text: string): string {
  return createHash("sha256").update(text).digest("hex").slice(0, 32);
}

/** Context chips as the queue entry stores them (its schema keeps unknown chip fields). */
function queueContext(chips: ComposerContextRecord[]): NonNullable<MergeOutboxEntry["context"]> {
  return chips as unknown as NonNullable<MergeOutboxEntry["context"]>;
}

/**
 * A chip of the request, its unknown fields kept. One without a kind and a label is refused here in
 * the words the host would refuse the whole message with; a `ref` that is no string is left out, as
 * the host does.
 */
function givenChip(index: number, chip: unknown): NonNullable<MergeOutboxEntry["context"]>[number] {
  const { kind, label, ref, ...rest } = record(chip);
  if (typeof kind !== "string" || typeof label !== "string") {
    throw new ReplyError(`context[${index}] must carry a kind and a label.`, "INVALID_COMMAND");
  }
  return { kind, label, ...(typeof ref === "string" ? { ref } : {}), ...rest };
}

/** Ended before its message ran, and its chat was sent nothing about it. */
function endedUnsent(sub: Sub): boolean {
  return sub.state === "done" && !sub.posted && sub.ended !== undefined && sub.ended !== "delivered" && sub.ended !== "closed";
}

/** `workspace/project` of a project path, as a header names it. */
export function projectLabel(projectPath: string): string {
  const project = basename(projectPath);
  const workspace = basename(dirname(projectPath));
  return workspace && workspace !== project ? `${workspace}/${project}` : project;
}

/** A reply that fits a turn, cut with a pointer to the rest. */
function cutReply(reply: string, sessionId: string): string {
  if (reply.length <= REPLY_DELIVERY_MAX_TEXT_CHARS) return reply;
  return `${reply.slice(0, REPLY_DELIVERY_MAX_TEXT_CHARS)}\n\n[… cut here: read the whole reply with read_transcript {sessionId: "${sessionId}"}.]`;
}

/** Never forward text that preceded a steer, even if its message has fallen out of the window. */
function replyText(items: ThreadSnapshotPayload["items"], turnId: string, steerMessageId?: string): string {
  if (steerMessageId === undefined) return assistantTextForTurn(items, turnId).trim();
  const index = items.findIndex((item) => item.id === steerMessageId);
  return index < 0 ? "" : assistantTextForTurn(items.slice(index + 1), turnId).trim();
}

/** A settled bound turn's result. */
export function resultOf(snap: ThreadSnapshotPayload, turn: Turn, steerMessageId?: string): ReplyResult {
  const state = turn.state === "completed" ? "completed" : turn.state === "failed" ? "failed" : "interrupted";
  const reply = turn.turnId === null ? "" : replyText(snap.items, turn.turnId, steerMessageId);
  const error = turn.errorMessage ?? (state === "failed" ? (snap.head.session.lastError ?? undefined) : undefined);
  return {
    kind: "turn",
    turnId: turn.turnId,
    state,
    reply,
    ...(error ? { error } : {})
  };
}

/** A completed turn's reply: held after a stop of the requester, where any other end stays unsaid. */
function completed(result: ReplyResult): boolean {
  return result.kind === "turn" && result.state === "completed";
}

/** What a waiter answers for a result (an empty reply is `emptyReply`, no `reply`). */
function waitResponseOf(result: ReplyResult): ReplyWaitResponse {
  // It replied, then closed: never `closed` (read as "closed before replying"); a failed answer
  // with the reason, which every reader of this response already shows.
  if (result.kind === "closed" && result.afterReply) {
    return { outcome: "replied", turnId: null, state: "failed", error: "That chat replied, then was closed before its reply could be handed out again; the reply can no longer be read." };
  }
  if (result.kind === "closed") return { outcome: "closed" };
  if (result.kind === "notice") return { outcome: "replied", turnId: null, state: "failed", error: result.text };
  return {
    outcome: "replied",
    turnId: result.turnId,
    state: result.state,
    ...(result.reply.length > 0 ? { reply: result.reply } : result.state === "completed" ? { emptyReply: true as const } : {}),
    ...(result.error ? { error: result.error } : {})
  };
}

/** The thread's head (`threadHeadOf`), with the turns `query` looks up. */
async function readThreadHead(api: DaemonApi, sessionId: string, query: ThreadHeadQuery): Promise<ThreadHeadResponse> {
  const params = threadHeadQueryParams(query);
  const res = await api.request("GET", agentChatRoutes.threadHead(sessionId), Object.keys(params).length ? { query: params } : undefined);
  const body = res.body as ThreadHeadResponse | null;
  if (res.status >= 400 || body === null || typeof body !== "object" || !body.head) throw new Error("thread head unreadable");
  return body;
}

async function readThread(api: DaemonApi, sessionId: string): Promise<ThreadSnapshotPayload> {
  const res = await api.request("GET", agentChatRoutes.thread(sessionId));
  const body = res.body as ThreadReadResponse | null;
  if (res.status >= 400 || body?.kind !== "snapshot") throw new Error("thread unreadable");
  return body.thread;
}
