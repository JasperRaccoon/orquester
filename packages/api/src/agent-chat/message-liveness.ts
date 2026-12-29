/**
 * Whether a message is still being written — one rule for
 * every reader that shows it.
 *
 * A message's `streaming` flag is the log's last word on it, and the log can
 * say `true` for good:
 *
 * - a subagent's words that rode no turn were never closed until ingestion
 *   learned to settle them on their own completion (`handleTurnlessCompletion`);
 * - a host that is killed closes nothing it was streaming, and the next host's
 *   first load does not close it either (`leftover-work.ts`): every
 *   `thread.message-sent` moves the message's span in the thread index to its
 *   line, so a settle appended at the end of the log would stretch an old
 *   message over everything after it.
 *
 * So the flag is never read on its own: what renders or reports liveness goes
 * through {@link isMessageStreaming}. Pure and read-side; the fold keeps the
 * flag as the log wrote it, and what merges a stream keeps reading it: the
 * fold, ingestion, the index, and the GUI's streamed-text fast path
 * (`isStreamingMessageTextUpdate`).
 */

import { isSessionLive } from "./fold.ts";
import {
  ACTIVE_SUBAGENT_STATUSES,
  type RuntimeSubagent,
  type ThreadMessageItem,
  type ThreadSessionState
} from "./thread.ts";

/** What decides whether a flagged message can still be streaming. */
export interface MessageStreamingContext {
  /** A provider process is attached: `starting`, `ready` or `running` ({@link isSessionLive}). */
  readonly sessionLive: boolean;
  /** The turn the session is running — the head's `session.activeTurnId` — or null. */
  readonly activeTurnId: string | null;
  /** The roster's agents still at work: `pending`, `running` or `waiting` ({@link ACTIVE_SUBAGENT_STATUSES}). */
  readonly activeAgentIds: ReadonlySet<string>;
}

/**
 * The context with no live session: nothing reads as streaming. What a reader
 * falls back to when it was handed no thread to ask — a caller that names no
 * live session has no stream to show.
 */
export const NOTHING_STREAMS: MessageStreamingContext = {
  sessionLive: false,
  activeTurnId: null,
  activeAgentIds: new Set()
};

/** What the context is read from: a fold state, a snapshot and the GUI's thread slice all are one. */
export interface MessageStreamingSource {
  readonly head: { readonly session: Pick<ThreadSessionState, "status" | "activeTurnId"> } | null;
  readonly roster: readonly Pick<RuntimeSubagent, "id" | "status">[];
}

/**
 * The last context built over each roster array. The roster is immutable, and
 * the fold keeps it by identity until it re-derives it — on a task row, a
 * change of session liveness or a retention drop (`commit` in `fold.ts`) — or
 * a snapshot replaces it, so a streamed token finds its context here and a
 * derivation that compares the context by identity keeps its fast path. A
 * cache, never state: a context is a function of the roster and two session
 * fields alone.
 */
const contextByRoster = new WeakMap<object, MessageStreamingContext>();

/**
 * The context of a thread as `state` has it. The same roster array and the
 * same session answer the same object.
 */
export function messageStreamingContext(state: MessageStreamingSource): MessageStreamingContext {
  const session = state.head?.session;
  const sessionLive = isSessionLive(session?.status);
  const activeTurnId = session?.activeTurnId ?? null;
  const cached = contextByRoster.get(state.roster);
  if (cached !== undefined && cached.sessionLive === sessionLive && cached.activeTurnId === activeTurnId) {
    return cached;
  }
  const context: MessageStreamingContext = {
    sessionLive,
    activeTurnId,
    activeAgentIds: cached?.activeAgentIds ?? activeAgentIdsOf(state.roster)
  };
  contextByRoster.set(state.roster, context);
  return context;
}

function activeAgentIdsOf(roster: MessageStreamingSource["roster"]): ReadonlySet<string> {
  const ids = new Set<string>();
  for (const agent of roster) {
    if (ACTIVE_SUBAGENT_STATUSES.has(agent.status)) {
      ids.add(agent.id);
    }
  }
  return ids;
}

/**
 * Whether `message` reads as streaming: its flag says so, the session is live,
 * and it belongs to the running turn or to an agent still at work. Everything
 * else — a stream a dead host left, an agent's words after it settled, a turn
 * that ended without closing its answer — reads as settled.
 */
export function isMessageStreaming(
  message: Pick<ThreadMessageItem, "streaming" | "turnId" | "agentId">,
  context: MessageStreamingContext
): boolean {
  if (!message.streaming || !context.sessionLive) {
    return false;
  }
  if (message.turnId !== null && message.turnId === context.activeTurnId) {
    return true;
  }
  return message.agentId !== undefined && context.activeAgentIds.has(message.agentId);
}
