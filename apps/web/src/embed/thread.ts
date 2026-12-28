/**
 * The embed's one thread: the frames it was handed, folded by the app's own
 * reducer, and the rows the app's own projection makes of them.
 *
 * The app's thread store (`lib/agent-chat/store.ts`) owns a transport, a
 * queue, drafts and a registry; none of that exists here, so this holds only
 * what the timeline renders from: the reducer state (`reducer.logic.ts`), the
 * projection's layers (`projection.logic.ts`), and the "load older" chain
 * (`history-load.logic.ts`), asking the host's loader instead of a transport.
 *
 * No React here; the element reads it through `subscribe`/`getView`.
 */

import type { AgentChatStreamFrame, ThreadHistoryPage } from "@orquester/api/agent-chat";

import type {
  AgentChatHistoryState,
  AgentChatThreadSlice,
  AgentChatTimelineRow,
  DisclosureState
} from "../../../../packages/ui/src/lib/agent-chat/contracts";
import { loadHistoryPageChain } from "../../../../packages/ui/src/lib/agent-chat/history-load.logic";
import {
  canLoadOlderHistory,
  HISTORY_PAGES_PER_LOAD,
  historyWithinCap
} from "../../../../packages/ui/src/lib/agent-chat/history.logic";
import {
  EMPTY_TIMELINE_LAYERS,
  projectTimeline,
  type TimelineLayers
} from "../../../../packages/ui/src/lib/agent-chat/projection.logic";
import {
  applyFrame,
  createReducerState,
  needsResync,
  patchSlice,
  type AgentChatReducerState
} from "../../../../packages/ui/src/lib/agent-chat/reducer.logic";

import type { EmbedLoaders, EmbedPendingRequest } from "./types";

/** What the element renders: replaced whole on every change, kept otherwise. */
export interface EmbedThreadView {
  /** The thread the frames describe; null until one named it. */
  sessionId: string | null;
  slice: AgentChatThreadSlice;
  rows: readonly AgentChatTimelineRow[];
  retentionDropped: boolean;
  /** The open questions and approvals, in the dock's order. */
  pending: readonly EmbedPendingRequest[];
  /** Why the host could not deliver the last answer (`respondFailed`), by request. */
  failure: { requestId: string; message: string } | null;
}

/** The app's own projection; no "rewind to here" and no queue in the embed. */
const project = (reducer: AgentChatReducerState, layers: TimelineLayers): TimelineLayers =>
  projectTimeline(reducer, layers, { supportsConversationRollback: false });

// ---------------------------------------------------------------------------
// Frames from the host
// ---------------------------------------------------------------------------

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

/**
 * A frame this bundle knows, by the fields `applyFrame` reads first — or
 * false: a newer kind, a stream `{ kind: "error" }` line, or anything else a
 * host relayed by mistake. `applyFrame` has no default branch, so only these
 * may reach it.
 */
function isKnownFrame(value: unknown): value is AgentChatStreamFrame {
  if (!isRecord(value)) return false;
  switch (value.kind) {
    case "snapshot": {
      const thread = value.thread;
      return isRecord(thread) && isRecord(thread.head) && Array.isArray(thread.items) && typeof thread.seq === "number";
    }
    case "event":
      return typeof value.seq === "number" && isRecord(value.event) && typeof value.event.type === "string";
    case "synchronized":
      return typeof value.hostInstanceId === "string";
    case "history-import":
      return isRecord(value.progress);
    case "agent-rows":
      return typeof value.seq === "number" && Array.isArray(value.agentIds);
    default:
      return false;
  }
}

/** The thread a frame names, where it names one. */
function threadIdOf(frame: AgentChatStreamFrame): string | null {
  const id = frame.kind === "snapshot" ? frame.thread.head.id : frame.kind === "event" ? frame.event.threadId : null;
  return typeof id === "string" && id.length > 0 ? id : null;
}

const describe = (value: unknown): string =>
  isRecord(value) && typeof value.kind === "string" ? `kind "${value.kind}"` : typeof value;

// ---------------------------------------------------------------------------
// The thread
// ---------------------------------------------------------------------------

/** What one `push` asks of the element. */
export interface PushOutcome {
  /** A `synchronized` frame named another host instance (`needsResync`). */
  resync: boolean;
}

const pendingOf = (slice: AgentChatThreadSlice): EmbedPendingRequest[] => [
  ...slice.pending.approvals.map((approval) => ({ requestId: approval.requestId, kind: "approval" as const })),
  ...slice.pending.userInputs.map((input) => ({ requestId: input.requestId, kind: "question" as const }))
];

const samePending = (left: readonly EmbedPendingRequest[], right: readonly EmbedPendingRequest[]): boolean =>
  left.length === right.length &&
  left.every((entry, index) => entry.requestId === right[index]!.requestId && entry.kind === right[index]!.kind);

export class EmbedThread {
  private reducer: AgentChatReducerState = createReducerState("");
  private projection: TimelineLayers = EMPTY_TIMELINE_LAYERS;
  /** Bumped by `reset`: a read started before it lands on nothing. */
  private generation = 0;
  /** The one "load older" chain in flight; overlapping loads share it. */
  private historyInFlight: Promise<void> | null = null;
  private historyAbort: AbortController | null = null;
  /** The command in flight per request: what `respondFailed` names. */
  private commands = new Map<string, string>();
  private failure: EmbedThreadView["failure"] = null;
  private view: EmbedThreadView;
  private readonly listeners = new Set<() => void>();

  constructor(private readonly readLoaders: () => EmbedLoaders) {
    this.view = this.makeView(null);
  }

  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  readonly getView = (): EmbedThreadView => this.view;

  /**
   * Apply frames in order. One the bundle does not know is skipped with a
   * warning and changes nothing; so is an event of another thread, and a
   * frame the reducer throws on.
   */
  push(frames: readonly unknown[]): PushOutcome {
    let reducer = this.reducer;
    let resync = false;
    for (const frame of frames) {
      if (!isKnownFrame(frame)) {
        console.warn(`[orquester-agent-chat] Ignored a frame of ${describe(frame)}: not a frame this bundle knows.`);
        continue;
      }
      const threadId = threadIdOf(frame);
      const current = reducer.slice.sessionId;
      if (threadId !== null && current !== "" && threadId !== current && frame.kind === "event") {
        console.warn(`[orquester-agent-chat] Ignored an event of thread ${threadId}: this element shows ${current}. Call reset() first.`);
        continue;
      }
      try {
        const next = applyFrame(reducer, frame);
        resync ||= needsResync(reducer.hostInstanceId, frame);
        reducer =
          threadId !== null && next.slice.sessionId !== threadId
            ? { ...next, slice: { ...next.slice, sessionId: threadId } }
            : next;
      } catch (error) {
        console.warn(`[orquester-agent-chat] Ignored a frame of ${describe(frame)}: it could not be applied.`, error);
      }
    }
    if (reducer === this.reducer) return { resync };
    // The bridge is the one part of the history that grows on its own, so it
    // is held to its cap here, as the store does after every batch.
    const history = reducer.slice.history;
    if (history.bridge.length > this.reducer.slice.history.bridge.length) {
      const capped = historyWithinCap(history);
      if (capped.history !== history) reducer = patchSlice(reducer, { history: capped.history });
    }
    // A snapshot replaces loaded history: every layer cached against the old
    // one goes (the store's epoch rule).
    if (reducer.historyEpoch !== this.reducer.historyEpoch) this.projection = EMPTY_TIMELINE_LAYERS;
    this.commit(reducer);
    return { resync };
  }

  /** Empty the thread, dropping any read in flight. */
  reset(): void {
    this.generation += 1;
    this.historyAbort?.abort();
    this.historyAbort = null;
    this.historyInFlight = null;
    this.commands.clear();
    this.failure = null;
    this.projection = EMPTY_TIMELINE_LAYERS;
    this.commit(createReducerState(""));
  }

  setFollow(follow: boolean): void {
    this.commit(patchSlice(this.reducer, { follow }));
  }

  setDisclosure(patch: Partial<DisclosureState>): void {
    this.commit(patchSlice(this.reducer, { disclosures: { ...this.reducer.slice.disclosures, ...patch } }));
  }

  /** Whether "load older" can be offered: a loader, and something older to ask for. */
  canLoadOlder(): boolean {
    return this.readLoaders().history !== undefined && canLoadOlderHistory(this.reducer.slice.history);
  }

  /**
   * "Load older turns": {@link loadHistoryPageChain} over the host's `history`
   * loader, up to {@link HISTORY_PAGES_PER_LOAD} pages.
   */
  loadOlder(): Promise<void> {
    if (this.historyInFlight !== null) return this.historyInFlight;
    const loader = this.readLoaders().history;
    const sessionId = this.reducer.slice.sessionId;
    if (loader === undefined || sessionId === "" || !canLoadOlderHistory(this.reducer.slice.history)) {
      return Promise.resolve();
    }
    const generation = this.generation;
    const controller = new AbortController();
    this.historyAbort = controller;
    const run = loadHistoryPageChain(
      {
        readPage: async (query) => {
          const page = await loader({ sessionId, ...query }, controller.signal);
          if (!isHistoryPage(page)) throw new Error("Couldn't load older turns.");
          return page;
        },
        shown: () => ({ slice: this.reducer.slice, rows: this.projection.rows }),
        patchHistory: (mutate) => this.patchHistory(mutate),
        closed: () => generation !== this.generation
      },
      HISTORY_PAGES_PER_LOAD
    ).finally(() => {
      if (this.historyInFlight === run) this.historyInFlight = null;
      if (this.historyAbort === controller) this.historyAbort = null;
    });
    this.historyInFlight = run;
    return run;
  }

  /** An answer or decision for `requestId` went to the host under `commandId`. */
  beginResponding(requestId: string, commandId: string): void {
    this.commands.set(requestId, commandId);
    if (this.failure?.requestId === requestId) this.failure = null;
    const ids = this.reducer.slice.respondingRequestIds;
    this.commit(
      ids.includes(requestId) ? this.reducer : patchSlice(this.reducer, { respondingRequestIds: [...ids, requestId] }),
      true
    );
  }

  /** The host could not deliver `commandId`: its card takes input again. */
  respondFailed(commandId: string, message?: string): void {
    const requestId = [...this.commands].find(([, id]) => id === commandId)?.[0];
    if (requestId === undefined) return;
    this.commands.delete(requestId);
    this.failure = {
      requestId,
      message: typeof message === "string" && message.trim().length > 0 ? message.trim() : "Your answer could not be sent. Try again."
    };
    const ids = this.reducer.slice.respondingRequestIds.filter((id) => id !== requestId);
    this.commit(patchSlice(this.reducer, { respondingRequestIds: ids }), true);
  }

  private patchHistory(mutate: (history: AgentChatHistoryState) => AgentChatHistoryState): void {
    const history = mutate(this.reducer.slice.history);
    if (history !== this.reducer.slice.history) this.commit(patchSlice(this.reducer, { history }));
  }

  /**
   * Adopt a reducer state: a request that left the pending set has settled,
   * so its card's in-flight marker goes; re-project; tell the listeners.
   */
  private commit(reducer: AgentChatReducerState, force = false): void {
    if (reducer === this.reducer && !force) return;
    const open = new Set(pendingOf(reducer.slice).map((entry) => entry.requestId));
    const settled = reducer.slice.respondingRequestIds.filter((id) => !open.has(id));
    if (settled.length > 0) {
      for (const id of settled) this.commands.delete(id);
      reducer = patchSlice(reducer, {
        respondingRequestIds: reducer.slice.respondingRequestIds.filter((id) => open.has(id))
      });
    }
    if (this.failure !== null && !open.has(this.failure.requestId)) this.failure = null;
    this.reducer = reducer;
    this.projection = project(reducer, this.projection);
    this.view = this.makeView(this.view);
    for (const listener of [...this.listeners]) listener();
  }

  private makeView(previous: EmbedThreadView | null): EmbedThreadView {
    const slice = this.reducer.slice;
    const pending = pendingOf(slice);
    return {
      sessionId: slice.sessionId === "" ? null : slice.sessionId,
      slice,
      rows: this.projection.rows,
      retentionDropped: this.projection.retentionDropped,
      pending: previous !== null && samePending(previous.pending, pending) ? previous.pending : pending,
      failure: this.failure
    };
  }
}

/** A `GET …/history` answer, by the fields the history reads. */
function isHistoryPage(value: unknown): value is ThreadHistoryPage {
  return (
    isRecord(value) &&
    Array.isArray(value.items) &&
    Array.isArray(value.turns) &&
    Array.isArray(value.checkpoints) &&
    isRecord(value.page) &&
    (value.page.beforeCursor === null || typeof value.page.beforeCursor === "string")
  );
}
