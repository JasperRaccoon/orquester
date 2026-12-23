/**
 * Claude adapter — forking a conversation into ANOTHER thread (thread lineage,
 * spec 2026-10-14 §6).
 *
 * Native: the SDK's `forkSession(sessionId, {upToMessageId})` copies the
 * source transcript, sliced inclusively at a message uuid, into a NEW session
 * file in the same config dir (`sdk.d.ts` `ForkSessionOptions`) — the very
 * call a rewind makes (`history.ts`, fixtures/claude README observation 8).
 * Unlike a rewind, nothing about the source changes: no session is stopped,
 * no cursor moves, and the fork is a different session id the child resumes
 * through its minimal `{threadId, resume}` cursor, whose history the host then
 * replays into the child's timeline (§4.1 `projectHistory`).
 *
 * The cut is resolved by turn ID through the rewind planner
 * (`planClaudeRollbackById`): the boundary pairs the source's cursor carries,
 * merged with the transcript's own human turn starts — so a projected history
 * turn and a live one resolve alike — and a cut a later compaction made
 * unreachable refuses before any file is written.
 */

import type { ClaudeHistoryReader } from "./history.ts";
import {
  buildClaudeResumeCursor,
  claudeTurnBoundariesFromCursor,
  type ClaudeResumeCursor,
  type ClaudeTurnBoundary
} from "./cursor.ts";
import {
  planClaudeRollbackById,
  remapClaudeForkTurnBoundaries,
  ROLLBACK_BOUNDARY_UNAVAILABLE,
  ROLLBACK_FORK_MISALIGNED,
  type ClaudeHistoryMessage
} from "./rollback.ts";

export const CLAUDE_FORK_EMPTY_HISTORY =
  "Claude has no saved conversation for this thread yet, so there is nothing to fork.";

/**
 * The transcript as the source cursor sees it: a cursor that resumes AT a
 * message (`resumeSessionAt`) ends its conversation there, whatever was
 * written after it.
 */
function visibleMessages(
  messages: readonly ClaudeHistoryMessage[],
  cursor: Pick<ClaudeResumeCursor, "resumeSessionAt">
): readonly ClaudeHistoryMessage[] {
  if (cursor.resumeSessionAt === undefined) return messages;
  const index = messages.findIndex((message) => message.uuid === cursor.resumeSessionAt);
  if (index === -1) throw new Error(ROLLBACK_BOUNDARY_UNAVAILABLE);
  return messages.slice(0, index + 1);
}

/**
 * Fork `cursor`'s session through the turns before `firstRemovedTurnId` (the
 * whole conversation when null) and answer the child's cursor. Throws the
 * rewind planner's own refusals for a cut the transcript cannot place.
 */
export async function forkClaudeConversation(input: {
  history: ClaudeHistoryReader;
  cursor: ClaudeResumeCursor;
  /** The CHILD thread the returned cursor belongs to. */
  threadId: string;
  cwd: string;
  firstRemovedTurnId: string | null;
  /** The live source session's compaction record, when one is live; else undefined. */
  preservedUuids?: readonly string[] | undefined;
}): Promise<ClaudeResumeCursor> {
  const fork = await forkClaudeAtTurn(input.history, {
    sessionId: input.cursor.resume,
    cwd: input.cwd,
    resumeSessionAt: input.cursor.resumeSessionAt,
    boundaries: claudeTurnBoundariesFromCursor(input.cursor),
    firstRemovedTurnId: input.firstRemovedTurnId,
    preservedUuids: input.preservedUuids
  });
  if (fork.sessionId === null) throw new Error(CLAUDE_FORK_EMPTY_HISTORY);
  // A new child projects its own turn ids on resume. A rewind needs the pairs below.
  return { threadId: input.threadId, resume: fork.sessionId };
}

export interface ClaudeForkRequest {
  sessionId: string;
  cwd: string;
  resumeSessionAt?: string;
  boundaries: readonly ClaudeTurnBoundary[];
  firstRemovedTurnId: string | null;
  preservedUuids?: readonly string[];
}

export interface ClaudeForkResult {
  /** Explicitly null only for a rewind that removed every turn. */
  sessionId: string | null;
  retained: ClaudeTurnBoundary[];
  droppedTurnIds: string[];
}

/** A rewind preserves the host's ids across the fork, including on a cold start. */
export function claudeRewindCursor(threadId: string, fork: ClaudeForkResult): ClaudeResumeCursor | undefined {
  if (fork.sessionId === null) return undefined;
  return buildClaudeResumeCursor({
    threadId,
    sessionId: fork.sessionId,
    turnStartMessageIds: fork.retained.map((boundary) => boundary.uuid),
    turnBoundaries: fork.retained
  });
}

/**
 * The same cut and validation for a rewind and a child tab. Run beside the
 * transcript when possible so only the turn ids go through the worker pipe.
 */
export async function forkClaudeAtTurn(
  history: ClaudeHistoryReader,
  input: ClaudeForkRequest
): Promise<ClaudeForkResult> {
  const local = await history.forkAtTurn?.(input);
  if (local !== undefined) return local;
  const { sessionId, cwd, firstRemovedTurnId } = input;
  const messages = visibleMessages(await history.readMessages({ sessionId, cwd }), input);
  if (messages.length === 0) throw new Error(CLAUDE_FORK_EMPTY_HISTORY);
  const plan = firstRemovedTurnId === null
    ? undefined
    : planClaudeRollbackById({
        messages,
        boundaries: input.boundaries,
        firstRemovedTurnId,
        preservedUuids: input.preservedUuids
      });
  const droppedTurnIds = plan?.dropped.map((boundary) => boundary.turnId) ?? [];
  const upToMessageId = plan === undefined ? messages.at(-1)!.uuid : plan.rollbackAt;
  if (upToMessageId === undefined) return { sessionId: null, retained: [], droppedTurnIds };

  const fork = await history.fork({ sessionId, upToMessageId, cwd });
  const retained = plan?.retained ?? [];
  const remapped = remapClaudeForkTurnBoundaries(
    messages,
    await history.readMessages({ sessionId: fork.sessionId, cwd }),
    plan?.firstRemoved ?? messages.length,
    retained.map((boundary) => boundary.uuid)
  );
  if (!remapped) throw new Error(ROLLBACK_FORK_MISALIGNED);
  return {
    sessionId: fork.sessionId,
    retained: retained.map(({ turnId }, index) => ({ turnId, uuid: remapped[index]! })),
    droppedTurnIds
  };
}
