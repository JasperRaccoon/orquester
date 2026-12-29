/**
 * Agent chat — the "load older" chain, for the thread store and the embed's
 * thread alike. Each keeps its own in-flight latch and passes how it reads a
 * page and patches its history.
 *
 * No React import.
 */

import {
  THREAD_HISTORY_DEFAULT_TURNS,
  type ThreadHistoryPage,
  type ThreadHistoryQuery
} from "@orquester/api/agent-chat";

import type { AgentChatHistoryState, AgentChatThreadSlice, AgentChatTimelineRow } from "./contracts";
import {
  canLoadOlderHistory,
  historyErrorMessage,
  historyWithPage,
  nextHistoryCursor,
  nextHistoryWindowCut,
  showsNewRow,
  withoutOrphanBridge
} from "./history.logic";

export interface HistoryPageChain {
  /** One `GET …/history` page. */
  readPage(query: ThreadHistoryQuery): Promise<ThreadHistoryPage>;
  /** The thread as it is right now: its slice, and the rows its timeline shows. */
  shown(): { slice: AgentChatThreadSlice; rows: readonly AgentChatTimelineRow[] };
  patchHistory(mutate: (history: AgentChatHistoryState) => AgentChatHistoryState): void;
  /** The thread this chain loads for is gone: nothing may be written any more. */
  closed(): boolean;
}

/**
 * Up to `pages` older pages one after the other: past a page only while it
 * showed no row the timeline did not already show (`showsNewRow` — right after
 * a rewind the first pages repeat what the window holds) and something older is
 * left. `loading` holds from the first request to the end of the chain. Never
 * rejects over a page: a failed read is the history's `error`.
 */
export async function loadHistoryPageChain(chain: HistoryPageChain, pages: number): Promise<void> {
  const { patchHistory, closed } = chain;
  const history = (): AgentChatHistoryState => chain.shown().slice.history;
  // From here until the chain ends, what the window evicts goes onto the
  // bridge (`historyAfterEvent` reads `loading`): the first page ends
  // where the window stood when it was asked for.
  patchHistory((current) => (current.loading ? current : { ...current, loading: true }));
  for (let loaded = 0; loaded < pages; loaded += 1) {
    const asked = history();
    if (loaded > 0 && !canLoadOlderHistory(asked)) {
      break;
    }
    // Without a cursor once the window has evicted since its snapshot
    // (`windowEvicted`): that snapshot's cursor no longer meets it.
    const before = nextHistoryCursor(asked);
    // And then the cut of the bounded snapshot the window came from, so the page
    // never ends below a row that snapshot left out.
    const windowCut = nextHistoryWindowCut(asked);
    // What the page is asked against. A snapshot (or a rewind into a
    // page or the bridge, or the cap) replaces `pages` with a fresh
    // array and a snapshot mints new bounds, so a page that lands after
    // either belongs to a log this thread no longer shows as it did: it
    // is dropped, never merged — and a bridge begun for it, with nothing
    // loaded to join, goes too (`withoutOrphanBridge`).
    const superseded = (current: AgentChatHistoryState): boolean =>
      current.pages !== asked.pages || current.bounds !== asked.bounds;
    let page: ThreadHistoryPage;
    try {
      page = await chain.readPage({
        ...(before === undefined ? {} : { before }),
        ...(windowCut === undefined ? {} : { windowCut }),
        turns: THREAD_HISTORY_DEFAULT_TURNS
      });
    } catch (error) {
      if (closed()) {
        return;
      }
      // Recorded in words on the history row — never the thread's error
      // banner: the live thread is fine, only the index is not. What
      // landed before it stays.
      patchHistory((current) =>
        withoutOrphanBridge(
          superseded(current)
            ? { ...current, loading: false }
            : { ...current, loading: false, error: historyErrorMessage(error) }
        )
      );
      return;
    }
    if (closed()) {
      return;
    }
    if (superseded(history())) {
      patchHistory((current) => withoutOrphanBridge({ ...current, loading: false }));
      return;
    }
    // The page's end cuts the window where it lies, so the window's rows
    // below it render with the history, in their place.
    const { slice, rows } = chain.shown();
    patchHistory((current) => ({ ...historyWithPage(current, page, slice.entries), error: null }));
    if (showsNewRow(rows, chain.shown().rows)) {
      break;
    }
  }
  // Checked again: a listener of the last patch may have closed the thread.
  if (!closed()) {
    patchHistory((current) => (current.loading ? { ...current, loading: false } : current));
  }
}
