/**
 * Re-emitted assistant copies in an old Claude log — one rule for
 * every reader that shows a thread's messages.
 *
 * Hosts before the pre-turn-stream fix wrote a CLI-started Claude turn's
 * opening paragraph a SECOND time at `result`, and `events.ndjson` is never
 * rewritten, so those logs keep the copy. The GUI's timeline, the Orquester
 * MCP (`lastReply`, `reply`, the transcript's rows) and the workflow agent
 * block's final text leave it out, in the parent view only: a drill-in shows
 * its subagent's messages as they are. Each asks
 * {@link repairsReEmittedAssistantCopies} whether a thread gets the repair, and
 * {@link reEmittedAssistantCopies} which messages it drops.
 */

import type { AgentAdapterId } from "./adapter-types.ts";
import type { ThreadItem, ThreadMessageItem } from "./thread.ts";

/**
 * Whether a thread of this adapter gets the {@link reEmittedAssistantCopies}
 * repair: exactly a Claude thread. Only a Claude log can hold a re-emitted copy; Codex narration
 * may legitimately repeat itself, and nothing ever re-emitted a Codex,
 * OpenCode or Grok message. The one place that decision lives.
 */
export function repairsReEmittedAssistantCopies(adapter: AgentAdapterId | string | undefined): boolean {
  return adapter === "claude";
}

/**
 * The ids of the re-emitted assistant copies in one view: `ownerAgentId`'s
 * messages, so one author's (absent is the parent's view). Per turn, its LAST
 * assistant message when it is finished and repeats the turn's FIRST finished
 * one word for word: exactly where the copy sits and what it copies. Nothing
 * else is dropped, because a long Claude turn (a goal run is ONE turn of many
 * rounds) may well repeat itself, or end two rounds on the same words:
 * dropping the later one would take the turn's real answer. Counted in the
 * view the caller hands in: a view that starts mid-turn (retention, a history
 * page) compares with its own first message.
 *
 * "Finished" is the message's raw `streaming` flag as the log left it, never
 * its read-side liveness (`isMessageStreaming`), on purpose: the rule can then
 * fail to drop a copy, never drop a message that might still be live.
 */
export function reEmittedAssistantCopies(items: readonly ThreadItem[], ownerAgentId?: string): Set<string> {
  const firstFinished = new Map<string, ThreadMessageItem>();
  const last = new Map<string, ThreadMessageItem>();
  for (const item of items) {
    if (item.kind !== "message" || item.role !== "assistant" || item.turnId === null) {
      continue;
    }
    const owner = item.agentId !== undefined && item.agentId.length > 0 ? item.agentId : undefined;
    if (owner !== ownerAgentId) {
      continue;
    }
    last.set(item.turnId, item);
    if (!item.streaming && item.text.trim().length > 0 && !firstFinished.has(item.turnId)) {
      firstFinished.set(item.turnId, item);
    }
  }
  const copies = new Set<string>();
  for (const [turnId, message] of last) {
    const opening = firstFinished.get(turnId);
    if (
      opening !== undefined &&
      !message.streaming &&
      message.id !== opening.id &&
      message.text === opening.text
    ) {
      copies.add(message.id);
    }
  }
  return copies;
}
