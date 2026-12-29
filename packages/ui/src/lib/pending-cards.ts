/**
 * The cards a chat waits on the user with (secret requests, tool approvals), by session.
 *
 * The daemon holds the cards; a copy converges on it by a load and by the bus events of every open
 * and close. No React import.
 */

import { createStore, type StoreApi } from "zustand/vanilla";

export interface PendingCardsState<T> {
  /** Pending cards by session id, in the kind's order. */
  bySession: Readonly<Record<string, readonly T[]>>;
}

export interface PendingCards<T> {
  store: StoreApi<PendingCardsState<T>>;
  cardsFor(state: PendingCardsState<T>, sessionId: string): readonly T[];
  /** Add or replace a card; one already closed stays closed. */
  upsert(card: T): void;
  /** Close a card: no load or late event brings its id back. */
  remove(sessionId: string, id: string): void;
  /**
   * Replace one session's cards with the list `read` gives. A card an event opened while the load
   * was in flight is kept; one closed meanwhile stays closed. A failure leaves the copy as it was.
   */
  load(sessionId: string, read: () => Promise<unknown>, signal?: AbortSignal): Promise<void>;
  /** Forget everything: it belonged to the previous connection's daemon. */
  reset(): void;
}

/** Enough to outlive any load in flight; the oldest id goes first past it. */
const CLOSED_IDS_KEPT = 1024;

export function createPendingCards<T>(kind: {
  idOf(card: T): string;
  sessionOf(card: T): string;
  compare(a: T, b: T): number;
  /** One card off the wire, or null when it is not one. */
  parse(value: unknown): T | null;
}): PendingCards<T> {
  const { idOf, sessionOf, compare, parse } = kind;
  const store = createStore<PendingCardsState<T>>(() => ({ bySession: {} }));
  /** Closed card ids: a load that started before the close never revives one. */
  const closed = new Set<string>();
  /** Bumped by a reset: a load answered for the previous connection is dropped. */
  let generation = 0;
  const none: readonly T[] = [];

  const cardsFor = (state: PendingCardsState<T>, sessionId: string): readonly T[] => state.bySession[sessionId] ?? none;
  const current = (sessionId: string): readonly T[] => cardsFor(store.getState(), sessionId);

  const setSession = (sessionId: string, cards: T[]): void => {
    store.setState((state) => {
      const bySession = { ...state.bySession };
      if (cards.length === 0) delete bySession[sessionId];
      else bySession[sessionId] = cards.sort(compare);
      return { bySession };
    });
  };

  return {
    store,
    cardsFor,

    upsert(card) {
      const id = idOf(card);
      if (closed.has(id)) return;
      const sessionId = sessionOf(card);
      setSession(sessionId, [...current(sessionId).filter((entry) => idOf(entry) !== id), card]);
    },

    remove(sessionId, id) {
      closed.add(id);
      if (closed.size > CLOSED_IDS_KEPT) {
        const oldest = closed.values().next().value;
        if (oldest !== undefined) closed.delete(oldest);
      }
      const cards = current(sessionId);
      if (cards.some((entry) => idOf(entry) === id)) {
        setSession(sessionId, cards.filter((entry) => idOf(entry) !== id));
      }
    },

    async load(sessionId, read, signal) {
      const startedIn = generation;
      const before = new Set(current(sessionId).map(idOf));
      let raw: unknown;
      try {
        raw = await read();
      } catch {
        return;
      }
      if (startedIn !== generation || signal?.aborted) return;
      const listed = (Array.isArray(raw) ? raw : [])
        .map(parse)
        .filter((entry): entry is T => entry !== null && sessionOf(entry) === sessionId && !closed.has(idOf(entry)));
      const listedIds = new Set(listed.map(idOf));
      // Opened by an event during the load: the list may predate it.
      const openedMeanwhile = current(sessionId).filter((entry) => !before.has(idOf(entry)) && !listedIds.has(idOf(entry)));
      setSession(sessionId, [...listed, ...openedMeanwhile]);
    },

    reset() {
      generation += 1;
      closed.clear();
      store.setState({ bySession: {} });
    }
  };
}
