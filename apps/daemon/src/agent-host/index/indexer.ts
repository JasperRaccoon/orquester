/**
 * Agent host — the thread index's
 * writer: domain events → rows.
 *
 * Per thread it keeps a tiny TURN fold (`applyTurnEvent`, the turn half of
 * the shared fold — so turn rows and their ordinals can never disagree with
 * what the host's own fold and `/revert` count) plus the byte range each
 * started turn owns in `events.ndjson`. Everything a batch changes is written
 * in ONE transaction together with the thread's cursor, so the rows are
 * always exactly "the log up to `threads.last_seq`".
 *
 * **Byte ranges tile the log.** A started turn owns everything from its
 * opening prompt up to the first event of the next started turn; the latest
 * one grows with every event. Two rules make that true on real logs:
 * - a turn STARTS at the user message that opened it (`Turn.userMessageId`),
 *   which the orchestrator appends just BEFORE `thread.turn-start-requested`
 *   — and which a replayed history turn emits long before its row, since that
 *   row is only minted at the turn's end. Anchoring at the creating event
 *   instead cut every page's first prompt, and all of a replayed turn;
 * - a turn does NOT stop at its settling `thread.session-set`: the turn-end
 *   checkpoint, its capture outcome and the post-turn context reading are
 *   appended after it, and belong to it. A turn that never started (a send
 *   the provider refused) leaves its rows with the turn before it.
 * So a page of consecutive turns is one contiguous read, and consecutive
 * pages meet. One exception makes neighbours OVERLAP: an event that names an
 * earlier turn after the next one began — a slow turn-end capture, say —
 * still extends that turn's range, so its page holds its own diff card (the
 * reader dedupes by item id). A `thread.reverted` closes every range: the
 * surviving turns keep the bytes they had before the next removed turn's
 * first line — a range a late event stretched over the removed turns is
 * clipped there (`clipAtCut`) — and are sealed: nothing, not even a late
 * event naming them, extends a range across a revert, because folding a
 * slice that holds the revert re-applies it against the slice's own, shorter
 * turn list. The reverted turns' bytes and the revert itself belong to
 * nobody, and nothing grows until the next turn starts. Their rows are
 * truncated from the first removed turn's first line on, a surviving turn's
 * own range excepted (`truncatedRanges`) — but the user messages, which a
 * revert judges by the fold's own rule instead (`dropRevertedUserMessages`),
 * so the prompt list drops what the timeline drops.
 *
 * Messages are indexed when they finish (`streaming: false`), with the fold's
 * own text rule; activities on every write (last write wins, like
 * `readItem`), and a compaction marker of the conversation itself also leaves
 * a `markers` row, its kind the marker's phase — by the rule the UI and the
 * MCP share (`@orquester/api` `compaction.ts`): a `context-compaction` row or
 * the legacy `thread.state.changed {state: "compacted"}`, never a subagent's
 * own.
 *
 * **What survives losing the memory.** A thread's memory is dropped by a host
 * restart, by a driver error (the batch rolled back; the thread reloads from
 * its rows and a catch-up re-feeds the rest from the cursor) and by the LRU
 * ({@link MAX_RESIDENT_THREADS}; quiet threads only, `isQuiescent`). So
 * everything a LATER event can still need is persisted with the cursor, in
 * the same transaction — the reload then continues exactly where the rows
 * say the log was:
 * - started turns are their `turns` rows; the open turn and the revert seal
 *   are `threads.open_turn_id` and `threads.revert_seq`;
 * - a turn requested but not started yet has no provider id, so no `turns`
 *   row can hold it (`turn_id` is NOT NULL): it rides `threads.inflight` with
 *   its position among the started turns and the range anchored at its
 *   prompt, together with every prompt no turn has claimed yet. Without them
 *   the `thread.session-set {running}` that adopts it after a loss found no
 *   pending row, the fold minted a new turn AT the adoption — no prompt, its
 *   range opening at the session-set line — and the previous turn's range
 *   swallowed the prompt. A turn that settled without ever starting is not
 *   kept: the fold never adopts it, and ordinals and ranges count started
 *   turns only, so dropping it moves neither.
 *
 * Not persisted: a message's streamed text (`streams`). Its `message_docs`
 * row — its span — is written at its first chunk, so a message streaming
 * across a loss keeps its span; but the text accumulated before the loss is
 * missing from its search row — a known gap of a disposable cache, which a
 * rebuild from the log repairs. The LRU never drops a thread mid-stream; only
 * a restart or a failed write does. Nor a row's `lastReference` (see there).
 */

import type { DomainEvent, Turn } from "@orquester/api/agent-chat";
import {
  GOAL_ACTIVITY_KIND,
  applyTurnEvent,
  compactionMarkerState,
  isConversationCompactionActivity,
  isHiddenGoalChange,
  parseGoalUpdatedPayload,
  startedTurns
} from "@orquester/api/agent-chat";

import type { AdapterLogger, Clock } from "../adapter.ts";
import type { EventPosition } from "../services.ts";
import type { IndexedThreadMeta } from "./index.ts";
import type { IndexedMarkerKind } from "./schema.ts";
import { describeError, type SqliteDatabase } from "./sqlite.ts";
import { referencedTurnId } from "./turn-reference.ts";

/** The longest text one FTS row indexes; a longer body is indexed by its head. */
export const MAX_INDEXED_TEXT_CHARS = 131_072;
/** Prompts remembered per thread until a turn claims them (a steer never is). */
const MAX_UNCLAIMED_PROMPTS = 64;
/** Messages streaming at once per thread; the oldest accumulation is dropped past it. */
const MAX_OPEN_STREAMS = 256;
/**
 * How far past the NEXT turn's first byte a late event naming an earlier turn
 * may still extend it. A turn-end capture lands within moments; a background
 * task naming its launching turn for an hour must not turn that turn's page
 * into a read of everything since.
 */
const MAX_LATE_REFERENCE_BYTES = 2 * 1024 * 1024;
/**
 * Threads whose turn fold stays in memory. The index grows with the log ON
 * DISK: a quiet thread beyond this is dropped, least recently
 * used first, and reloaded from its rows on its next batch. A thread holding
 * something not persisted — a message mid-stream, the open turn's
 * `lastReference` while the next turn is pending — is never dropped by count
 * (`isQuiescent`).
 */
const MAX_RESIDENT_THREADS = 16;

interface Position {
  seq: number;
  byteOffset: number;
}

/** `[firstByte, endByte)` of `events.ndjson`, and the seqs of its first and last line. */
interface Span {
  firstSeq: number;
  firstByte: number;
  lastSeq: number;
  endByte: number;
}

/** Aligned by index with `ThreadMemory.turns`. */
interface RowState {
  span: Span;
  /** The ordinal the stored row carries; null while it was never written. */
  storedOrdinal: number | null;
  /** Something the stored row holds has moved. */
  dirty: boolean;
  /**
   * The latest event that NAMED this turn (`referencedTurnId`). When the next
   * turn starts, the range is cut back to that turn's prompt — but never
   * below this: a capture that landed between the next prompt and the next
   * turn's start is still this turn's. In memory only; a restart in that
   * window of seconds merely loses the overlap.
   */
  lastReference: { seq: number; end: number } | null;
}

interface StreamState {
  /** The message's `message_docs` rowid — its FTS row's rowid too. */
  doc: number;
  text: string;
  role: string;
  at: string;
}

interface ThreadMemory {
  threadId: string;
  turns: Turn[];
  rows: RowState[];
  /** The started turn whose range grows with every event; null after a revert. */
  openTurnId: string | null;
  /** Seq of the latest `thread.reverted`; a range that began before it is sealed. */
  revertSeq: number;
  lastSeq: number;
  lastByte: number;
  /** User messages not yet claimed by a turn, by message id. */
  prompts: Map<string, Position>;
  /** Streamed text per message id, until its `streaming: false`. */
  streams: Map<string, StreamState>;
  gapLogged: boolean;
  /** `threads.inflight` for the pending turns and prompts above (`serializeInflight`). */
  inflight: string;
  /** A pending turn or a prompt moved since `inflight` was serialized. */
  inflightStale: boolean;
}

/**
 * A turn requested but not started — `turnId: null`, state `pending` — as
 * `threads.inflight` keeps it (see the module header).
 */
interface InflightTurn {
  /**
   * How many started turns precede it in the turn fold, i.e. where it goes
   * back. Usually all of them — but a resumed thread's first prompt can be
   * requested BEFORE the provider's history is replayed, so its row precedes
   * every replayed turn, and after the adoption the fold numbers it FIRST.
   * Appending it after them instead would renumber every turn of the thread.
   */
  startedBefore: number;
  requestedAt: string;
  userMessageId?: string;
  /** Its row's range: from its prompt (or its own line) to its own line. */
  span: Span;
}

/** A prompt no turn has claimed yet, as `threads.inflight` keeps it. */
interface InflightPrompt {
  messageId: string;
  seq: number;
  byteOffset: number;
}

interface InflightState {
  pending: InflightTurn[];
  prompts: InflightPrompt[];
}

interface BatchState {
  /** The turn list changed shape or content: every started row is re-checked. */
  structural: boolean;
}

export interface ThreadIndexer {
  /**
   * Apply one batch in one transaction. Throws on a driver error, after which
   * nothing of the batch is stored and the thread is reloaded from its rows.
   */
  applyBatch(
    meta: IndexedThreadMeta,
    events: readonly DomainEvent[],
    positions: readonly EventPosition[]
  ): void;
  cursor(threadId: string): { lastSeq: number; lastByte: number } | null;
  /** Delete every row of the thread and forget its memory. */
  resetThread(threadId: string): void;
}

export function createThreadIndexer(input: {
  db: SqliteDatabase;
  logger: AdapterLogger;
  clock: Clock;
}): ThreadIndexer {
  const { db, logger, clock } = input;

  const sql = {
    selectThread: db.prepare(
      `SELECT last_seq, last_byte, open_turn_id, revert_seq, inflight
       FROM threads WHERE thread_id = ?`
    ),
    upsertThread: db.prepare(
      `INSERT INTO threads (thread_id, project_path, title, last_seq, last_byte, updated_at,
                            open_turn_id, revert_seq, inflight)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT (thread_id) DO UPDATE SET
         project_path = excluded.project_path,
         title = excluded.title,
         last_seq = excluded.last_seq,
         last_byte = excluded.last_byte,
         updated_at = excluded.updated_at,
         open_turn_id = excluded.open_turn_id,
         revert_seq = excluded.revert_seq,
         inflight = excluded.inflight`
    ),
    selectTurns: db.prepare(
      `SELECT turn_id, ordinal, user_message_id, requested_at, started_at, completed_at,
              first_seq, last_seq, first_byte, end_byte
       FROM turns WHERE thread_id = ? ORDER BY ordinal`
    ),
    upsertTurn: db.prepare(
      `INSERT INTO turns (thread_id, turn_id, ordinal, user_message_id, requested_at, started_at,
                          completed_at, first_seq, last_seq, first_byte, end_byte)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT (thread_id, turn_id) DO UPDATE SET
         ordinal = excluded.ordinal,
         user_message_id = excluded.user_message_id,
         requested_at = excluded.requested_at,
         started_at = excluded.started_at,
         completed_at = excluded.completed_at,
         first_seq = excluded.first_seq,
         last_seq = excluded.last_seq,
         first_byte = excluded.first_byte,
         end_byte = excluded.end_byte`
    ),
    deleteTurn: db.prepare("DELETE FROM turns WHERE thread_id = ? AND turn_id = ?"),

    selectMessageDoc: db.prepare(
      "SELECT rowid AS doc FROM message_docs WHERE thread_id = ? AND message_id = ?"
    ),
    selectMessageText: db.prepare("SELECT text, role, at FROM messages_fts WHERE rowid = ?"),
    insertMessageDoc: db.prepare(
      `INSERT INTO message_docs (thread_id, message_id, seq, first_seq, first_byte, first_length,
                                 role, agent_id, turn_id, created_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`
    ),
    updateMessageDoc: db.prepare("UPDATE message_docs SET seq = ?, turn_id = ? WHERE rowid = ?"),
    deleteMessageDoc: db.prepare("DELETE FROM message_docs WHERE rowid = ?"),
    // Every user message of the thread, whoever owns it: a revert judges them
    // all, as the fold's `retainMessagesAfterRevert` does.
    selectUserMessages: db.prepare(
      `SELECT rowid AS doc, message_id, turn_id, created_at FROM message_docs
       WHERE thread_id = ? AND role = 'user'`
    ),
    deleteMessageFts: db.prepare("DELETE FROM messages_fts WHERE rowid = ?"),
    insertMessageFts: db.prepare(
      `INSERT INTO messages_fts (rowid, text, thread_id, message_id, turn_id, role, seq, at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?)`
    ),

    selectItem: db.prepare(
      "SELECT rowid AS doc, seq FROM items WHERE thread_id = ? AND item_id = ?"
    ),
    insertItem: db.prepare(
      "INSERT INTO items (thread_id, item_id, seq, byte_offset, byte_length) VALUES (?, ?, ?, ?, ?)"
    ),
    updateItem: db.prepare(
      "UPDATE items SET seq = ?, byte_offset = ?, byte_length = ? WHERE rowid = ?"
    ),
    deleteActivityFts: db.prepare("DELETE FROM activities_fts WHERE rowid = ?"),
    insertActivityFts: db.prepare(
      `INSERT INTO activities_fts (rowid, text, thread_id, activity_id, turn_id, kind, seq, at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?)`
    ),
    insertMarker: db.prepare(
      "INSERT OR REPLACE INTO markers (thread_id, seq, kind) VALUES (?, ?, ?)"
    ),
    deleteMarkerAt: db.prepare("DELETE FROM markers WHERE thread_id = ? AND seq = ?"),

    // A revert: one range of the lines it takes back (`truncatedRanges`) —
    // but a user message, which the fold's own rule decides by turn and claim
    // (`dropRevertedUserMessages`), never by position.
    truncateMessageFts: db.prepare(
      `DELETE FROM messages_fts WHERE rowid IN
         (SELECT rowid FROM message_docs WHERE thread_id = ? AND seq >= ? AND seq < ? AND role <> 'user')`
    ),
    truncateMessageDocs: db.prepare(
      "DELETE FROM message_docs WHERE thread_id = ? AND seq >= ? AND seq < ? AND role <> 'user'"
    ),
    truncateActivityFts: db.prepare(
      `DELETE FROM activities_fts WHERE rowid IN
         (SELECT rowid FROM items WHERE thread_id = ? AND seq >= ? AND seq < ?)`
    ),
    truncateItems: db.prepare("DELETE FROM items WHERE thread_id = ? AND seq >= ? AND seq < ?"),
    truncateMarkers: db.prepare(
      "DELETE FROM markers WHERE thread_id = ? AND seq >= ? AND seq < ?"
    ),

    // The whole thread.
    dropMessageFts: db.prepare(
      "DELETE FROM messages_fts WHERE rowid IN (SELECT rowid FROM message_docs WHERE thread_id = ?)"
    ),
    dropMessageDocs: db.prepare("DELETE FROM message_docs WHERE thread_id = ?"),
    dropActivityFts: db.prepare(
      "DELETE FROM activities_fts WHERE rowid IN (SELECT rowid FROM items WHERE thread_id = ?)"
    ),
    dropItems: db.prepare("DELETE FROM items WHERE thread_id = ?"),
    dropMarkers: db.prepare("DELETE FROM markers WHERE thread_id = ?"),
    dropTurns: db.prepare("DELETE FROM turns WHERE thread_id = ?"),
    dropThread: db.prepare("DELETE FROM threads WHERE thread_id = ?")
  };

  /** Most recently used last (Map insertion order). */
  const resident = new Map<string, ThreadMemory>();
  // Most appends keep the same turn array and open turn. Do not walk every
  // historical turn for each streamed chunk just to extend its latest row.
  // The array identity invalidates the cached FIRST match after any fold
  // change, including duplicate ids and reverts; weak keys retain no old fold.
  const openPositions = new WeakMap<readonly Turn[], { turnId: string; index: number }>();

  // -------------------------------------------------------------------------
  // Memory
  // -------------------------------------------------------------------------

  function load(threadId: string): ThreadMemory {
    const existing = resident.get(threadId);
    if (existing !== undefined) {
      resident.delete(threadId);
      resident.set(threadId, existing);
      return existing;
    }
    const memory: ThreadMemory = {
      threadId,
      turns: [],
      rows: [],
      openTurnId: null,
      revertSeq: 0,
      lastSeq: 0,
      lastByte: 0,
      prompts: new Map(),
      streams: new Map(),
      gapLogged: false,
      inflight: "",
      inflightStale: false
    };
    const thread = asRecord(sql.selectThread.get(threadId));
    if (thread !== null) {
      memory.lastSeq = toCount(thread.last_seq);
      memory.lastByte = toCount(thread.last_byte);
      memory.openTurnId = toStringOrNull(thread.open_turn_id);
      memory.revertSeq = toCount(thread.revert_seq);
      // Rebuilt in `Turn` shape for the turn fold. What the rows cannot carry
      // (the exact settled state, the assistant anchor, the checkpoint count)
      // does not change any turn id, ordinal or range the fold derives.
      for (const raw of sql.selectTurns.all(threadId)) {
        const row = asRecord(raw);
        const turnId = toStringOrNull(row?.turn_id);
        if (row === null || turnId === null) {
          continue;
        }
        const startedAt = toStringOrNull(row.started_at);
        const completedAt = toStringOrNull(row.completed_at);
        const userMessageId = toStringOrNull(row.user_message_id);
        memory.turns.push({
          turnId,
          state: completedAt !== null ? "completed" : startedAt !== null ? "running" : "pending",
          turnCount: null,
          requestedAt: toStringOrNull(row.requested_at) ?? "",
          startedAt,
          completedAt,
          assistantMessageId: null,
          ...(userMessageId !== null ? { userMessageId } : {})
        });
        memory.rows.push({
          span: {
            firstSeq: toCount(row.first_seq),
            firstByte: toCount(row.first_byte),
            lastSeq: toCount(row.last_seq),
            endByte: toCount(row.end_byte)
          },
          storedOrdinal: toCount(row.ordinal),
          dirty: false,
          lastReference: null
        });
      }
      if (
        memory.openTurnId !== null &&
        !memory.turns.some((turn) => turn.turnId === memory.openTurnId)
      ) {
        memory.openTurnId = null;
      }
      restoreInflight(memory, thread.inflight);
    }
    resident.set(threadId, memory);
    return memory;
  }

  /**
   * Put back what `threads.inflight` kept: each pending turn at its place
   * among the started turns just rebuilt, with its row as it was, and the
   * unclaimed prompts in the order they arrived. A blob that does not read
   * back whole is dropped whole — an empty in-flight state, which is what
   * this index had before the column existed — rather than half-restored:
   * one lost pending turn out of two would let the adoption take the other.
   */
  function restoreInflight(memory: ThreadMemory, raw: unknown): void {
    const parsed = parseInflight(raw, { lastSeq: memory.lastSeq, lastByte: memory.lastByte });
    if ("error" in parsed) {
      logger.debug("agent-host: thread index ignored an unreadable in-flight state", {
        threadId: memory.threadId,
        reason: parsed.error
      });
      return;
    }
    const { pending, prompts } = parsed.state;
    if (pending.length > 0) {
      const started = memory.turns;
      const startedRows = memory.rows;
      const turns: Turn[] = [];
      const rows: RowState[] = [];
      let next = 0;
      for (let index = 0; index <= started.length; index += 1) {
        // `startedBefore` never decreases (`parseInflight`), and one past the
        // rebuilt list means "after all of them".
        while (
          next < pending.length &&
          Math.min(pending[next]!.startedBefore, started.length) === index
        ) {
          const entry = pending[next]!;
          turns.push({
            turnId: null,
            state: "pending",
            turnCount: null,
            requestedAt: entry.requestedAt,
            startedAt: null,
            completedAt: null,
            assistantMessageId: null,
            ...(entry.userMessageId !== undefined ? { userMessageId: entry.userMessageId } : {})
          });
          rows.push({
            span: { ...entry.span },
            storedOrdinal: null,
            dirty: false,
            lastReference: null
          });
          next += 1;
        }
        if (index < started.length) {
          turns.push(started[index]!);
          rows.push(startedRows[index]!);
        }
      }
      memory.turns = turns;
      memory.rows = rows;
    }
    for (const prompt of prompts) {
      if (!memory.prompts.has(prompt.messageId)) {
        memory.prompts.set(prompt.messageId, { seq: prompt.seq, byteOffset: prompt.byteOffset });
      }
    }
    trimPrompts(memory);
    // Re-serialized by the next batch, so a blob this build would not have
    // written is replaced by one it would.
    memory.inflightStale = true;
  }

  /** The in-flight state `restoreInflight` reads back, as of this batch. */
  function serializeInflight(memory: ThreadMemory): string {
    const pending: InflightTurn[] = [];
    const started = new Set<string>();
    memory.turns.forEach((turn, index) => {
      if (turn.turnId !== null) {
        started.add(turn.turnId);
        return;
      }
      // A row that settled without ever starting is never adopted — the fold
      // adopts only a `pending` one — and holds no ordinal and no range any
      // other row reads, so it is not kept.
      const row = memory.rows[index];
      if (turn.state !== "pending" || row === undefined) {
        return;
      }
      pending.push({
        startedBefore: started.size,
        requestedAt: typeof turn.requestedAt === "string" ? turn.requestedAt : "",
        ...(typeof turn.userMessageId === "string" && turn.userMessageId.length > 0
          ? { userMessageId: turn.userMessageId }
          : {}),
        span: { ...row.span }
      });
    });
    const prompts: InflightPrompt[] = [];
    for (const [messageId, position] of memory.prompts) {
      prompts.push({ messageId, seq: position.seq, byteOffset: position.byteOffset });
    }
    if (pending.length === 0 && prompts.length === 0) {
      return "";
    }
    const state: InflightState = { pending, prompts };
    return JSON.stringify(state);
  }

  /**
   * False when dropping it would lose something not persisted: streamed text,
   * or, while a turn is pending, the open turn's `lastReference`.
   */
  function isQuiescent(memory: ThreadMemory): boolean {
    return (
      memory.streams.size === 0 &&
      !memory.turns.some((turn) => turn.turnId === null && turn.state === "pending")
    );
  }

  function evictIdle(keep: string): void {
    if (resident.size <= MAX_RESIDENT_THREADS) {
      return;
    }
    for (const [threadId, memory] of resident) {
      if (resident.size <= MAX_RESIDENT_THREADS) {
        break;
      }
      if (threadId !== keep && isQuiescent(memory)) {
        resident.delete(threadId);
      }
    }
  }

  // -------------------------------------------------------------------------
  // Turns and their ranges
  // -------------------------------------------------------------------------

  /** Index of the open turn's (first) row, or -1. */
  function openIndex(memory: ThreadMemory): number {
    if (memory.openTurnId === null) {
      return -1;
    }
    const cached = openPositions.get(memory.turns);
    if (cached?.turnId === memory.openTurnId) {
      return cached.index;
    }
    const index = memory.turns.findIndex((turn) => turn.turnId === memory.openTurnId);
    openPositions.set(memory.turns, { turnId: memory.openTurnId, index });
    return index;
  }

  function extendOpen(memory: ThreadMemory, seq: number, end: number): void {
    const index = openIndex(memory);
    if (index === -1) {
      memory.openTurnId = null;
      return;
    }
    const row = memory.rows[index]!;
    if (row.span.lastSeq < seq) {
      row.span.lastSeq = seq;
      row.span.endByte = end;
      row.dirty = true;
    }
  }

  /**
   * An event naming a turn belongs to that turn. For the open turn that only
   * needs remembering (see `RowState.lastReference`); a turn that is no
   * longer open — the turn-end capture of turn N landing after turn N+1
   * began — has its range grown over the event, overlapping the next turn's.
   * Never for a turn sealed by a revert, and never further than
   * {@link MAX_LATE_REFERENCE_BYTES} past the next turn's start. Returns
   * whether a closed row moved.
   */
  function extendReferenced(
    memory: ThreadMemory,
    event: DomainEvent,
    end: number
  ): boolean {
    const turnId = referencedTurnId(event);
    if (turnId === null) {
      return false;
    }
    if (turnId === memory.openTurnId) {
      const open = memory.rows[openIndex(memory)];
      if (open !== undefined) {
        open.lastReference = { seq: event.seq, end };
      }
      return false;
    }
    const index = memory.turns.findIndex((turn) => turn.turnId === turnId);
    const row = index === -1 ? undefined : memory.rows[index];
    if (row === undefined || row.span.firstSeq < memory.revertSeq || row.span.lastSeq >= event.seq) {
      return false;
    }
    const nextIndex = memory.turns.findIndex(
      (turn, position) => position > index && turn.turnId !== null
    );
    const next = nextIndex === -1 ? undefined : memory.rows[nextIndex];
    if (next !== undefined && end - next.span.firstByte > MAX_LATE_REFERENCE_BYTES) {
      return false;
    }
    row.span.lastSeq = event.seq;
    row.span.endByte = end;
    row.dirty = true;
    row.lastReference = { seq: event.seq, end };
    return true;
  }

  /** A user message remembered for the turn that will name it as its prompt. */
  function claimPrompt(memory: ThreadMemory, messageId: string | undefined): Position | null {
    if (messageId === undefined) {
      return null;
    }
    const prompt = memory.prompts.get(messageId);
    if (prompt === undefined) {
      return null;
    }
    memory.prompts.delete(messageId);
    memory.inflightStale = true;
    return prompt;
  }

  function freshRow(anchor: Position, here: Position, end: number): RowState {
    return {
      span: {
        firstSeq: anchor.seq,
        firstByte: anchor.byteOffset,
        lastSeq: here.seq,
        endByte: end
      },
      storedOrdinal: null,
      dirty: true,
      lastReference: null
    };
  }

  /**
   * Row states for `next`, carried from `prev`. Every turn reducer but the
   * revert appends or replaces in place, so rows keep their index; anything
   * else (a revert, or a list that no longer lines up) is matched by identity,
   * then by turn id. A row with no predecessor is new: it starts at its
   * prompt when one is remembered, at this event otherwise.
   */
  function carryRows(
    memory: ThreadMemory,
    prev: readonly Turn[],
    next: readonly Turn[],
    here: Position,
    end: number
  ): RowState[] {
    const aligned =
      next.length >= prev.length &&
      prev.every((turn, index) => {
        const successor = next[index]!;
        return (
          successor === turn ||
          turn.turnId === null ||
          successor.turnId === turn.turnId
        );
      });
    if (aligned) {
      const rows = memory.rows.slice(0, prev.length);
      for (let index = 0; index < prev.length; index += 1) {
        if (next[index] !== prev[index]) {
          rows[index]!.dirty = true;
        }
      }
      for (let index = prev.length; index < next.length; index += 1) {
        const anchor = claimPrompt(memory, next[index]!.userMessageId) ?? here;
        rows.push(freshRow(anchor, here, end));
      }
      return rows;
    }

    const byTurn = new Map<Turn, RowState>();
    const byId = new Map<string, RowState>();
    prev.forEach((turn, index) => {
      const row = memory.rows[index]!;
      byTurn.set(turn, row);
      if (turn.turnId !== null && !byId.has(turn.turnId)) {
        byId.set(turn.turnId, row);
      }
    });
    const used = new Set<RowState>();
    return next.map((turn) => {
      const same = byTurn.get(turn);
      const found = same ?? (turn.turnId !== null ? byId.get(turn.turnId) : undefined);
      if (found !== undefined && !used.has(found)) {
        used.add(found);
        if (same === undefined) {
          found.dirty = true;
        }
        return found;
      }
      const anchor = claimPrompt(memory, turn.userMessageId) ?? here;
      return freshRow(anchor, here, end);
    });
  }

  /**
   * `row` just got its provider turn id: it becomes the open turn. The turn
   * that was open ends where this one begins — or at the last event that
   * named it, if that came later (the two ranges then overlap). A start that
   * would precede the open turn's own (it cannot, on a log this host wrote)
   * begins at this event instead.
   */
  function openTurn(
    memory: ThreadMemory,
    index: number,
    here: Position,
    end: number
  ): void {
    const row = memory.rows[index]!;
    const openAt = openIndex(memory);
    if (openAt !== -1 && openAt !== index) {
      const open = memory.rows[openAt]!;
      if (row.span.firstByte <= open.span.firstByte) {
        row.span.firstSeq = here.seq;
        row.span.firstByte = here.byteOffset;
      }
      if (open.span.endByte > row.span.firstByte) {
        const reference = open.lastReference;
        if (
          reference !== null &&
          reference.end > row.span.firstByte &&
          reference.end - row.span.firstByte <= MAX_LATE_REFERENCE_BYTES
        ) {
          open.span.endByte = reference.end;
          open.span.lastSeq = reference.seq;
        } else {
          open.span.endByte = row.span.firstByte;
          open.span.lastSeq = Math.max(open.span.firstSeq, row.span.firstSeq - 1);
        }
        open.dirty = true;
      }
    }
    row.span.lastSeq = here.seq;
    row.span.endByte = end;
    row.dirty = true;
    memory.openTurnId = memory.turns[index]!.turnId;
  }

  function foldTurns(memory: ThreadMemory, event: DomainEvent): Turn[] {
    try {
      return applyTurnEvent(memory.turns, event);
    } catch (error) {
      // The shared reducer and this build disagree about the event's shape;
      // the host's own fold has the same problem, so the row simply stays.
      logger.debug("agent-host: thread index could not fold a turn event", {
        threadId: memory.threadId,
        seq: event.seq,
        error: describeError(error)
      });
      return memory.turns;
    }
  }

  function advanceTurns(
    memory: ThreadMemory,
    event: DomainEvent,
    here: Position,
    end: number,
    batch: BatchState
  ): void {
    const prev = memory.turns;
    const next = foldTurns(memory, event);

    if (event.type === "thread.reverted") {
      applyRevert(memory, prev, next, here, end, event.payload.turnCount);
      batch.structural = true;
      return;
    }

    if (next === prev || sameTurns(prev, next)) {
      extendOpen(memory, event.seq, end);
      return;
    }

    batch.structural = true;
    const before = new Set(startedTurns(prev).map((turn) => turn.turnId));
    memory.rows = carryRows(memory, prev, next, here, end);
    memory.turns = next;
    memory.inflightStale = true;
    for (const turn of startedTurns(next)) {
      if (!before.has(turn.turnId)) {
        openTurn(memory, next.indexOf(turn), here, end);
      }
    }
    extendOpen(memory, event.seq, end);
  }

  /**
   * By turn ORDER: the turn fold keeps the first `turnCount` started
   * turns, and every row from the first removed turn's first line on goes —
   * its turn rows, its text, its item positions, its markers — except inside
   * a surviving turn's own range, which can lie past it: a resumed thread's
   * first live turn is numbered before the replayed history and written after
   * it. A surviving range loses what it holds of the next removed turn
   * (`clipAtCut`). User messages alone are decided the fold's way instead, by
   * turn and by claim (`dropRevertedUserMessages`): position is not what the
   * fold goes by, and a prompt can sit before the cut — an idle `/goal` no
   * turn claims, a resumed thread's first live prompt, whose turn's range
   * `openTurn` began after the replay — while the fold drops it.
   */
  function applyRevert(
    memory: ThreadMemory,
    prev: Turn[],
    next: Turn[],
    here: Position,
    end: number,
    turnCount: number
  ): void {
    const kept = new Set(startedTurns(next).map((turn) => turn.turnId));
    const seen = new Set<string>();
    const removed: string[] = [];
    // Each removed turn's first line: its seq, and where it starts.
    const cuts: Position[] = [];
    for (let index = 0; index < prev.length; index += 1) {
      const turnId = prev[index]!.turnId;
      if (turnId === null || seen.has(turnId)) {
        continue;
      }
      seen.add(turnId);
      if (kept.has(turnId)) {
        continue;
      }
      removed.push(turnId);
      const span = memory.rows[index]!.span;
      cuts.push({ seq: span.firstSeq, byteOffset: span.firstByte });
    }
    // The fold's claims (`reduceReverted`): only a STARTED turn's prompt is
    // judged — kept with a retained turn, dropped with a removed one.
    const retainedPrompts = new Set<string>();
    const droppedPrompts = new Set<string>();
    for (const turn of prev) {
      if (turn.turnId === null || turn.userMessageId === undefined) {
        continue;
      }
      (kept.has(turn.turnId) ? retainedPrompts : droppedPrompts).add(turn.userMessageId);
    }

    memory.rows = carryRows(memory, prev, next, here, end);
    memory.turns = next;
    memory.inflightStale = true;
    // Nothing grows past a revert: the surviving turns keep the bytes they
    // had, and folding a range that holds this event would re-apply the
    // revert against a slice's own, shorter turn list.
    memory.openTurnId = null;
    memory.revertSeq = here.seq;
    clipAtCut(memory, cuts);

    const threadId = memory.threadId;
    for (const turnId of removed) {
      sql.deleteTurn.run(threadId, turnId);
    }
    // Whatever the cut: the fold judges the user messages on every revert.
    dropRevertedUserMessages(memory, kept, {
      retained: retainedPrompts,
      dropped: droppedPrompts,
      turnCount
    });
    if (cuts.length > 0) {
      // A stream's doc row may be among the deleted; none runs across an
      // idle-only revert anyway.
      memory.streams.clear();
      for (const { from, to } of truncatedRanges(memory, cuts)) {
        sql.truncateMessageFts.run(threadId, from, to);
        sql.truncateMessageDocs.run(threadId, from, to);
        sql.truncateActivityFts.run(threadId, from, to);
        sql.truncateItems.run(threadId, from, to);
        sql.truncateMarkers.run(threadId, from, to);
      }
    }
  }

  /**
   * The seq ranges, `[from, to)`, a revert takes back: from the first removed
   * turn's first line on, all but the surviving turns' ranges (clipped already).
   */
  function truncatedRanges(
    memory: ThreadMemory,
    cuts: readonly Position[]
  ): Array<{ from: number; to: number }> {
    const ranges: Array<{ from: number; to: number }> = [];
    let from = Math.min(...cuts.map((cut) => cut.seq));
    const spans = memory.rows
      .filter((_row, index) => memory.turns[index]!.turnId !== null)
      .map((row) => row.span)
      .sort((left, right) => left.firstSeq - right.firstSeq);
    for (const span of spans) {
      if (span.lastSeq < from) {
        continue;
      }
      if (span.firstSeq > from) {
        ranges.push({ from, to: span.firstSeq });
      }
      from = span.lastSeq + 1;
    }
    ranges.push({ from, to: Number.MAX_SAFE_INTEGER });
    return ranges;
  }

  /**
   * A surviving turn's range ends where the next removed turn began. A late
   * event (`extendReferenced`) may have grown it into the removed turns, and
   * history planning folds whatever a range holds (`historyBlockEvents` in
   * `orchestrator.ts`). Its late rows lose their index positions with the rest
   * of the cut; `keptOutOfGap` there folds them back. `revertSeq` seals the
   * range from here on.
   */
  function clipAtCut(memory: ThreadMemory, cuts: readonly Position[]): void {
    memory.turns.forEach((turn, index) => {
      const row = memory.rows[index];
      if (turn.turnId === null || row === undefined) {
        return;
      }
      const { span } = row;
      let next: Position | null = null;
      for (const cut of cuts) {
        if (cut.seq > span.firstSeq && (next === null || cut.seq < next.seq)) {
          next = cut;
        }
      }
      if (next !== null && span.lastSeq >= next.seq) {
        span.lastSeq = next.seq - 1;
        span.endByte = next.byteOffset;
        row.dirty = true;
        row.lastReference = null;
      }
    });
  }

  /**
   * The user messages a revert keeps, decided exactly as the fold's
   * `retainMessagesAfterRevert` decides them for the user role (`fold.ts`,
   * T3's `retainThreadMessagesAfterRevert`), over every user message the
   * index holds for the thread: a message naming a turn stays with that turn;
   * a turn-less one stays when a retained turn claims it as its prompt; then,
   * so the thread never shows fewer prompts than turns it reverted to, up to
   * `turnCount` of the rest — turn-less, claimed by no removed turn — come
   * back, oldest first. Everything else goes, text and span alike.
   *
   * Parity is with a fold of the WHOLE log. The live fold counts that last
   * pass over its retained window, so on a thread longer than the window
   * whose retained turns lack prompts (turns the provider started) the two
   * can restore different turn-less messages; and a log with no started turn
   * at all — numbered by checkpoints, before turns were recorded — keeps
   * none here, having no checkpoints to count by.
   */
  function dropRevertedUserMessages(
    memory: ThreadMemory,
    retainedTurnIds: ReadonlySet<string>,
    claims: { retained: ReadonlySet<string>; dropped: ReadonlySet<string>; turnCount: number }
  ): void {
    const messages = sql.selectUserMessages
      .all(memory.threadId)
      .map(toUserMessageRow)
      .filter((row): row is UserMessageRow => row !== null);
    const retained = new Set<number>();
    for (const message of messages) {
      if (
        message.turnId !== null
          ? retainedTurnIds.has(message.turnId)
          : claims.retained.has(message.messageId)
      ) {
        retained.add(message.doc);
      }
    }
    // The fold's own arithmetic, a NaN count included: it restores nothing.
    const missing = Math.max(0, claims.turnCount - retained.size);
    if (missing !== 0) {
      const fallback = messages
        .filter(
          (message) =>
            message.turnId === null &&
            !retained.has(message.doc) &&
            !claims.dropped.has(message.messageId)
        )
        .sort(
          (left, right) =>
            left.createdAt.localeCompare(right.createdAt) ||
            left.messageId.localeCompare(right.messageId)
        )
        .slice(0, missing);
      for (const message of fallback) {
        retained.add(message.doc);
      }
    }
    for (const message of messages) {
      if (retained.has(message.doc)) {
        continue;
      }
      sql.deleteMessageFts.run(message.doc);
      sql.deleteMessageDoc.run(message.doc);
      // Gone from the conversation: no turn may claim it after this.
      if (memory.prompts.delete(message.messageId)) {
        memory.inflightStale = true;
      }
    }
  }

  /** Write every started turn whose stored row is stale. */
  function flushTurnRows(memory: ThreadMemory, batch: BatchState): void {
    const threadId = memory.threadId;
    const write = (turn: Turn, row: RowState, ordinal: number): void => {
      sql.upsertTurn.run(
        threadId,
        turn.turnId,
        ordinal,
        turn.userMessageId ?? null,
        typeof turn.requestedAt === "string" ? turn.requestedAt : "",
        toStringOrNull(turn.startedAt),
        toStringOrNull(turn.completedAt),
        row.span.firstSeq,
        row.span.lastSeq,
        row.span.firstByte,
        row.span.endByte
      );
      row.dirty = false;
      row.storedOrdinal = ordinal;
    };

    if (!batch.structural) {
      // Only the open turn's range can have moved.
      const index = openIndex(memory);
      const row = index === -1 ? undefined : memory.rows[index];
      if (row === undefined || !row.dirty) {
        return;
      }
      if (row.storedOrdinal !== null) {
        write(memory.turns[index]!, row, row.storedOrdinal);
        return;
      }
    }

    const firstIndex = new Map<string, number>();
    memory.turns.forEach((turn, index) => {
      if (turn.turnId !== null && !firstIndex.has(turn.turnId)) {
        firstIndex.set(turn.turnId, index);
      }
    });
    startedTurns(memory.turns).forEach((turn, position) => {
      const index = firstIndex.get(turn.turnId)!;
      const row = memory.rows[index]!;
      const ordinal = position + 1;
      if (row.dirty || row.storedOrdinal !== ordinal) {
        write(turn, row, ordinal);
      }
    });
  }

  // -------------------------------------------------------------------------
  // Text
  // -------------------------------------------------------------------------

  function rememberPrompt(
    memory: ThreadMemory,
    event: Extract<DomainEvent, { type: "thread.message-sent" }>,
    here: Position
  ): void {
    const { role, messageId } = event.payload;
    if (role !== "user" || typeof messageId !== "string" || messageId.length === 0) {
      return;
    }
    if (memory.prompts.has(messageId)) {
      return;
    }
    memory.prompts.set(messageId, here);
    trimPrompts(memory);
    memory.inflightStale = true;
  }

  /** Oldest first: a steer is never claimed, so the map would only grow. */
  function trimPrompts(memory: ThreadMemory): void {
    for (const oldest of memory.prompts.keys()) {
      if (memory.prompts.size <= MAX_UNCLAIMED_PROMPTS) {
        break;
      }
      memory.prompts.delete(oldest);
    }
  }

  /**
   * Every `thread.message-sent` moves the message's span: the first line that
   * names it creates its `message_docs` row — with its author, `role` and the
   * owning subagent, and its stamp, which no later line changes (the fold's
   * rule: the merged row keeps its first event's) — and every later one
   * advances `seq` and re-states `turn_id`, which the fold takes from the
   * latest line.
   * Text follows the fold's rule: a `streaming: true` row appends; a
   * `streaming: false` row with text replaces the body, with empty text keeps
   * it. A message streaming again after it finished continues from the text
   * already indexed for it, as the fold continues from the item.
   */
  function indexMessage(
    memory: ThreadMemory,
    event: Extract<DomainEvent, { type: "thread.message-sent" }>,
    position: EventPosition
  ): void {
    const payload = event.payload;
    const messageId = payload.messageId;
    if (typeof messageId !== "string" || messageId.length === 0) {
      return;
    }
    const chunk = typeof payload.text === "string" ? payload.text : "";
    const threadId = memory.threadId;
    // Every line re-states the message's turn, and the fold keeps the latest.
    const turnId = toStringOrNull(payload.turnId);

    let stream = memory.streams.get(messageId);
    let rowid: number;
    let fresh = false;
    if (stream !== undefined) {
      rowid = stream.doc;
      sql.updateMessageDoc.run(event.seq, turnId, rowid);
    } else {
      const doc = asRecord(sql.selectMessageDoc.get(threadId, messageId))?.doc;
      if (doc !== undefined) {
        rowid = Number(doc);
        sql.updateMessageDoc.run(event.seq, turnId, rowid);
      } else {
        fresh = true;
        rowid = Number(
          sql.insertMessageDoc.run(
            threadId,
            messageId,
            event.seq,
            event.seq,
            position.byteOffset,
            position.byteLength,
            typeof payload.role === "string" ? payload.role : "",
            messageOwner(payload.agentId),
            turnId,
            typeof event.occurredAt === "string" ? event.occurredAt : ""
          ).lastInsertRowid
        );
      }
    }

    if (payload.streaming === true) {
      if (stream === undefined) {
        const indexed = fresh ? null : indexedText(rowid);
        stream = {
          doc: rowid,
          text: indexed?.text ?? "",
          role: indexed?.role ?? String(payload.role),
          at: indexed?.at ?? event.occurredAt
        };
        memory.streams.set(messageId, stream);
        for (const stale of memory.streams.keys()) {
          if (memory.streams.size <= MAX_OPEN_STREAMS) {
            break;
          }
          memory.streams.delete(stale);
        }
      }
      // Kept to ONE unit past the cap, and no further: the final cut
      // (`capText`) must see the unit after the cap to know whether the cap
      // splits a surrogate pair. Kept at exactly the cap, a pair a chunk
      // boundary split there left its high half as the indexed body's last
      // unit, with the low half never appended.
      if (stream.text.length <= MAX_INDEXED_TEXT_CHARS) {
        const joined = stream.text + chunk;
        stream.text =
          joined.length > MAX_INDEXED_TEXT_CHARS + 1
            ? joined.slice(0, MAX_INDEXED_TEXT_CHARS + 1)
            : joined;
      }
      return;
    }

    memory.streams.delete(messageId);
    const text = chunk.length > 0 ? chunk : (stream?.text ?? "");
    if (text.trim().length === 0) {
      return;
    }
    // A message finished again without streaming keeps where and when it began.
    const previous = stream ?? (fresh ? null : indexedText(rowid));
    sql.deleteMessageFts.run(rowid);
    sql.insertMessageFts.run(
      rowid,
      capText(text),
      threadId,
      messageId,
      toStringOrNull(payload.turnId),
      previous?.role ?? String(payload.role),
      event.seq,
      previous?.at || event.occurredAt
    );
  }

  /** The text, role and first stamp already indexed under a message's rowid. */
  function indexedText(rowid: number): Omit<StreamState, "doc"> | null {
    const row = asRecord(sql.selectMessageText.get(rowid));
    if (row === null || typeof row.text !== "string") {
      return null;
    }
    return {
      text: row.text,
      role: typeof row.role === "string" ? row.role : "assistant",
      at: typeof row.at === "string" ? row.at : ""
    };
  }

  function indexActivity(
    memory: ThreadMemory,
    event: Extract<DomainEvent, { type: "thread.activity-appended" }>,
    position: EventPosition
  ): void {
    const activity = asRecord(event.payload?.activity);
    const activityId = toStringOrNull(activity?.id);
    if (activity === null || activityId === null || activityId.length === 0) {
      return;
    }
    const threadId = memory.threadId;
    const existing = asRecord(sql.selectItem.get(threadId, activityId));
    let rowid: number;
    if (existing !== null) {
      rowid = Number(existing.doc);
      sql.deleteActivityFts.run(rowid);
      sql.deleteMarkerAt.run(threadId, toCount(existing.seq));
      sql.updateItem.run(event.seq, position.byteOffset, position.byteLength, rowid);
    } else {
      rowid = Number(
        sql.insertItem.run(
          threadId,
          activityId,
          event.seq,
          position.byteOffset,
          position.byteLength
        ).lastInsertRowid
      );
    }

    const kind = toStringOrNull(activity.activityKind) ?? "";
    // Its position above is indexed like any row's; its text only when anyone
    // could be looking for it.
    const text = isHiddenGoalRow(kind, activity.payload) ? "" : activityText(activity);
    if (text.length > 0) {
      sql.insertActivityFts.run(
        rowid,
        text,
        threadId,
        activityId,
        toStringOrNull(activity.turnId),
        kind,
        event.seq,
        toStringOrNull(activity.createdAt) ?? event.occurredAt
      );
    }
    // The same object as `activity`, checked above to be one; the shared rule
    // reads each of its fields defensively. A marker row for the compaction
    // markers the parent timeline shows — either spelling, never a subagent's
    // own — so `rewindable` agrees with the window and the MCP.
    const row = event.payload.activity;
    if (isConversationCompactionActivity(row)) {
      const markerKind: IndexedMarkerKind = compactionMarkerState(row);
      sql.insertMarker.run(threadId, event.seq, markerKind);
    }
  }

  // -------------------------------------------------------------------------
  // The batch
  // -------------------------------------------------------------------------

  function applyEvent(
    memory: ThreadMemory,
    event: DomainEvent,
    position: EventPosition,
    batch: BatchState
  ): boolean {
    const here: Position = { seq: event.seq, byteOffset: position.byteOffset };
    const end = position.byteOffset + position.byteLength;

    // A line of another thread's log is not this thread's (the fold agrees);
    // it still occupies its bytes, so the cursor moves past it.
    if (event.threadId === memory.threadId) {
      if (event.type === "thread.deleted") {
        deleteThreadRows(memory.threadId);
        resident.delete(memory.threadId);
        return false;
      }
      // Remembered before the turn fold: the turn that claims this prompt is
      // created by a LATER event of the same append.
      if (event.type === "thread.message-sent") {
        rememberPrompt(memory, event, here);
      }
      advanceTurns(memory, event, here, end, batch);
      if (extendReferenced(memory, event, end)) {
        // A closed row moved: the flush re-checks every started row.
        batch.structural = true;
      }
      if (event.type === "thread.message-sent") {
        indexMessage(memory, event, position);
      } else if (event.type === "thread.activity-appended") {
        indexActivity(memory, event, position);
      }
    }

    memory.lastSeq = event.seq;
    memory.lastByte = end;
    return true;
  }

  function deleteThreadRows(threadId: string): void {
    sql.dropMessageFts.run(threadId);
    sql.dropMessageDocs.run(threadId);
    sql.dropActivityFts.run(threadId);
    sql.dropItems.run(threadId);
    sql.dropMarkers.run(threadId);
    sql.dropTurns.run(threadId);
    sql.dropThread.run(threadId);
  }

  /**
   * Applying past a hole would leave it unindexed for good — the cursor would
   * already be beyond it when the catch-up comes — so the batch stops there.
   * Said once per hole: the index stays behind until a catch-up.
   */
  function noteGap(memory: ThreadMemory, nextSeq: number): void {
    if (memory.gapLogged) {
      return;
    }
    memory.gapLogged = true;
    logger.info("agent-host: thread index is behind this thread's log; waiting for catch-up", {
      threadId: memory.threadId,
      indexedSeq: memory.lastSeq,
      nextSeq
    });
  }

  const resetThreadRows = (threadId: string): void =>
    db.transaction(() => deleteThreadRows(threadId))();

  /** `applyBatch` on the thread's loaded memory. */
  function applyLoaded(
    memory: ThreadMemory,
    meta: IndexedThreadMeta,
    events: readonly DomainEvent[],
    positions: readonly EventPosition[]
  ): void {
    const threadId = memory.threadId;
    let start = 0;
    while (start < events.length && events[start]!.seq <= memory.lastSeq) {
      start += 1;
    }
    if (start === events.length) {
      return;
    }
    if (events[start]!.seq !== memory.lastSeq + 1) {
      noteGap(memory, events[start]!.seq);
      return;
    }

    let stoppedAtGap = false;
    try {
      db.transaction(() => {
        const batch: BatchState = { structural: false };
        for (let index = start; index < events.length; index += 1) {
          const event = events[index]!;
          const position = positions[index]!;
          if (event.seq !== memory.lastSeq + 1) {
            // A hole INSIDE the batch — observes coalesced around one that
            // never came: the prefix before it is still good.
            noteGap(memory, event.seq);
            stoppedAtGap = true;
            break;
          }
          if (!isUsablePosition(position, event.seq)) {
            logger.warn("agent-host: thread index stopped at an unusable position", {
              threadId,
              seq: event.seq,
              indexedSeq: memory.lastSeq
            });
            break;
          }
          if (!applyEvent(memory, event, position, batch)) {
            return;
          }
        }
        flushTurnRows(memory, batch);
        if (memory.inflightStale) {
          memory.inflight = serializeInflight(memory);
          memory.inflightStale = false;
        }
        sql.upsertThread.run(
          threadId,
          typeof meta.projectPath === "string" ? meta.projectPath : "",
          typeof meta.title === "string" ? meta.title : "",
          memory.lastSeq,
          memory.lastByte,
          clock.nowIso(),
          memory.openTurnId,
          memory.revertSeq,
          memory.inflight
        );
      })();
    } catch (error) {
      // The rows rolled back; the memory did not. Reload it from the rows —
      // and from `threads.inflight`, which rolled back with them.
      resident.delete(threadId);
      throw error;
    }
    if (!stoppedAtGap) {
      memory.gapLogged = false;
    }
  }

  return {
    applyBatch(meta, events, positions) {
      if (events.length !== positions.length) {
        throw new Error(
          `thread index: ${events.length} events but ${positions.length} positions`
        );
      }
      const threadId = meta.threadId;
      // A throw has already dropped the thread's memory: nothing to evict.
      applyLoaded(load(threadId), meta, events, positions);
      // Even an already-indexed batch or a gap loads the thread, so enforce
      // the memory bound after either one.
      evictIdle(threadId);
    },

    cursor(threadId) {
      const memory = resident.get(threadId);
      if (memory !== undefined) {
        return memory.lastSeq > 0 || memory.lastByte > 0
          ? { lastSeq: memory.lastSeq, lastByte: memory.lastByte }
          : null;
      }
      const row = asRecord(sql.selectThread.get(threadId));
      return row === null
        ? null
        : { lastSeq: toCount(row.last_seq), lastByte: toCount(row.last_byte) };
    },

    resetThread(threadId) {
      resident.delete(threadId);
      resetThreadRows(threadId);
    }
  };
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/**
 * `message_docs.agent_id`: the subagent a message belongs to, or null for the
 * parent conversation's own — an empty id included, as the client's
 * `splitThreadItems` and ingestion's `ownedBaseKey` both read one.
 */
function messageOwner(agentId: unknown): string | null {
  return typeof agentId === "string" && agentId.length > 0 ? agentId : null;
}

/** A user message as a revert judges it (`dropRevertedUserMessages`). */
interface UserMessageRow {
  doc: number;
  messageId: string;
  turnId: string | null;
  createdAt: string;
}

function toUserMessageRow(value: unknown): UserMessageRow | null {
  const row = asRecord(value);
  const doc = row?.doc;
  if (
    row === null ||
    typeof row.message_id !== "string" ||
    (typeof doc !== "number" && typeof doc !== "bigint")
  ) {
    return null;
  }
  return {
    doc: Number(doc),
    messageId: row.message_id,
    turnId: toStringOrNull(row.turn_id),
    createdAt: typeof row.created_at === "string" ? row.created_at : ""
  };
}

/** Same rows, same order — the reducer merely returned a fresh array. */
function sameTurns(prev: readonly Turn[], next: readonly Turn[]): boolean {
  return prev.length === next.length && prev.every((turn, index) => next[index] === turn);
}

function isUsablePosition(position: EventPosition | undefined, seq: number): boolean {
  return (
    position !== undefined &&
    Number.isSafeInteger(position.byteOffset) &&
    position.byteOffset >= 0 &&
    Number.isSafeInteger(position.byteLength) &&
    position.byteLength > 0 &&
    (position.seq === undefined || position.seq === seq)
  );
}

/** What a search can find an activity by: its label plus the payload's title and detail. */
function activityText(activity: Record<string, unknown>): string {
  const payload = asRecord(activity.payload);
  const parts: string[] = [];
  for (const candidate of [activity.summary, payload?.title, payload?.detail]) {
    if (typeof candidate !== "string") {
      continue;
    }
    const trimmed = candidate.trim();
    if (trimmed.length > 0 && !parts.includes(trimmed)) {
      parts.push(trimmed);
    }
  }
  return capText(parts.join("\n"));
}

/**
 * A `goal.updated` row the timeline hides (a `progress` tick). It
 * reads "Goal progress" every time, so full-text indexing it only flooded the
 * palette's search; its position is still indexed, as every row's is. A goal
 * row whose payload does not parse is kept searchable, like any other row.
 */
function isHiddenGoalRow(kind: string, payload: unknown): boolean {
  if (kind !== GOAL_ACTIVITY_KIND) {
    return false;
  }
  const goalRow = parseGoalUpdatedPayload(payload);
  return goalRow !== null && isHiddenGoalChange(goalRow.change);
}

/**
 * The head of `text` an FTS row indexes: {@link MAX_INDEXED_TEXT_CHARS} UTF-16
 * code units — one fewer when the cut would leave the high half of a
 * surrogate pair as the last unit. A lone surrogate is not text: SQLite's
 * UTF-8 stores it as replacement characters, which a snippet then shows. Only
 * the unit at the cut is looked at, never the whole body (no `Array.from`
 * over 128 K code units to find a boundary one comparison finds).
 */
function capText(text: string): string {
  if (text.length <= MAX_INDEXED_TEXT_CHARS) {
    return text;
  }
  const last = text.charCodeAt(MAX_INDEXED_TEXT_CHARS - 1);
  const splitsPair = last >= 0xd800 && last <= 0xdbff;
  return text.slice(0, splitsPair ? MAX_INDEXED_TEXT_CHARS - 1 : MAX_INDEXED_TEXT_CHARS);
}

// ---------------------------------------------------------------------------
// `threads.inflight`
// ---------------------------------------------------------------------------

interface Cursor {
  lastSeq: number;
  lastByte: number;
}

type InflightParse = { state: InflightState } | { error: string };

/**
 * `threads.inflight` read back field by field: the file is a cache another
 * build may have written, so nothing `JSON.parse` returns is trusted. `''` is
 * the writer's own "nothing in flight"; anything else must be exactly what
 * `serializeInflight` writes, inside the cursor it was written with — or it
 * is an error, and the caller drops it whole.
 */
function parseInflight(raw: unknown, cursor: Cursor): InflightParse {
  if (raw === "") {
    return { state: { pending: [], prompts: [] } };
  }
  if (typeof raw !== "string") {
    return { error: "not text" };
  }
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    return { error: "not JSON" };
  }
  const record = asRecord(value);
  if (record === null || !Array.isArray(record.pending) || !Array.isArray(record.prompts)) {
    return { error: "not an in-flight state" };
  }
  const pending: InflightTurn[] = [];
  for (const entry of record.pending as unknown[]) {
    const turn = toInflightTurn(entry, cursor);
    if (turn === null) {
      return { error: "a pending turn does not read back" };
    }
    const previous = pending[pending.length - 1];
    if (previous !== undefined && turn.startedBefore < previous.startedBefore) {
      return { error: "pending turns out of order" };
    }
    pending.push(turn);
  }
  const prompts: InflightPrompt[] = [];
  for (const entry of record.prompts as unknown[]) {
    const prompt = toInflightPrompt(entry, cursor);
    if (prompt === null) {
      return { error: "a prompt does not read back" };
    }
    prompts.push(prompt);
  }
  return { state: { pending, prompts } };
}

function toInflightTurn(value: unknown, cursor: Cursor): InflightTurn | null {
  const entry = asRecord(value);
  if (entry === null) {
    return null;
  }
  const { startedBefore, requestedAt, userMessageId } = entry;
  const span = toSpan(entry.span, cursor);
  if (!isCount(startedBefore) || typeof requestedAt !== "string" || span === null) {
    return null;
  }
  if (userMessageId === undefined) {
    return { startedBefore, requestedAt, span };
  }
  // The fold never records an empty prompt id (`requestedTurn`).
  if (typeof userMessageId !== "string" || userMessageId.length === 0) {
    return null;
  }
  return { startedBefore, requestedAt, userMessageId, span };
}

/** A range this index wrote: whole lines, first to last, inside what it had indexed. */
function toSpan(value: unknown, cursor: Cursor): Span | null {
  const span = asRecord(value);
  if (span === null) {
    return null;
  }
  const { firstSeq, firstByte, lastSeq, endByte } = span;
  if (!isCount(firstSeq) || !isCount(firstByte) || !isCount(lastSeq) || !isCount(endByte)) {
    return null;
  }
  if (
    firstSeq < 1 ||
    firstSeq > lastSeq ||
    lastSeq > cursor.lastSeq ||
    firstByte >= endByte ||
    endByte > cursor.lastByte
  ) {
    return null;
  }
  return { firstSeq, firstByte, lastSeq, endByte };
}

function toInflightPrompt(value: unknown, cursor: Cursor): InflightPrompt | null {
  const entry = asRecord(value);
  if (entry === null) {
    return null;
  }
  const { messageId, seq, byteOffset } = entry;
  if (
    typeof messageId !== "string" ||
    messageId.length === 0 ||
    !isCount(seq) ||
    seq < 1 ||
    seq > cursor.lastSeq ||
    !isCount(byteOffset) ||
    byteOffset >= cursor.lastByte
  ) {
    return null;
  }
  return { messageId, seq, byteOffset };
}

function isCount(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function toStringOrNull(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function toCount(value: unknown): number {
  const number = typeof value === "bigint" ? Number(value) : value;
  return typeof number === "number" && Number.isFinite(number) ? number : 0;
}
