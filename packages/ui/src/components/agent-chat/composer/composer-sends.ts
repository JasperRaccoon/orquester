/**
 * Which threads have a composer send in flight. Module-level, because a post
 * outlives both the composer that made it (a project switch unmounts it) and
 * the thread store's generation (torn down 2 s after the unmount), while its
 * retries go on: a remounted composer must still read "Sending", or the user
 * sends the message again under a second `commandId`, which no receipt dedupes.
 *
 * A send registers under the thread it left FROM, and nothing clears an entry
 * but its own settle — not an unmount, not a tab close. In memory only: a
 * reload goes through the tab's outbox (`composer-outbox.ts`), and the thread
 * store that re-posts a send from it opens an entry here again.
 *
 * {@link beginQueuedSend} is the same kind of marker for QUEUED sends.
 */

/**
 * One token per send, per thread: a thread counts while any of its tokens is
 * open, and each settle closes its own token only, once.
 */
function perThreadTokens(onChange: (sessionId: string) => void) {
  const open = new Map<string, Set<symbol>>();
  return {
    begin(sessionId: string): () => void {
      const token = Symbol(sessionId);
      let tokens = open.get(sessionId);
      if (!tokens) {
        tokens = new Set();
        open.set(sessionId, tokens);
      }
      tokens.add(token);
      onChange(sessionId);
      let settled = false;
      return () => {
        if (settled) return;
        settled = true;
        const current = open.get(sessionId);
        if (!current || !current.delete(token)) return;
        if (current.size === 0) open.delete(sessionId);
        onChange(sessionId);
      };
    },
    has(sessionId: string): boolean {
      return (open.get(sessionId)?.size ?? 0) > 0;
    }
  };
}

type Listener = () => void;

const listeners = new Set<Listener>();
const composerSends = perThreadTokens(() => {
  for (const listener of [...listeners]) listener();
});

/**
 * Open one send from `sessionId`. Returns its settle: idempotent, and it
 * closes exactly this send's entry, so two overlapping sends on one thread
 * each close their own.
 */
export function beginComposerSend(sessionId: string): () => void {
  return composerSends.begin(sessionId);
}

/** True while any send from this thread is in flight. */
export function isComposerSending(sessionId: string): boolean {
  return composerSends.has(sessionId);
}

/** Hear about every change. Returns the unsubscribe. */
export function subscribeComposerSends(listener: Listener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

// ---------------------------------------------------------------------------
// The queue's send in flight
// ---------------------------------------------------------------------------

type QueuedListener = (sessionId: string) => void;

const queuedListeners = new Set<QueuedListener>();
const queuedSends = perThreadTokens((sessionId) => {
  for (const listener of [...queuedListeners]) listener(sessionId);
});

/**
 * Open one QUEUED send of `sessionId` — a queued message on its way out, from
 * whichever generation of the thread's store took it. Until every one of them
 * settles, no generation of the thread sends the next queued message: the
 * generation a project switch tore down may still be posting the head of the
 * queue when the thread's next generation — seeded without it, the head had
 * already left the queue — reaches a boundary, and sending the next one then
 * could land it first, or overtake the head outright when that fails and is
 * held at the front. When the last one settles the queue proceeds, in order:
 * a delivered one lets the next go; a failed one is back at the front, held,
 * before its settle is heard.
 *
 * Not a composer send: a queued message never makes the thread read
 * "Sending", as it never did.
 */
export function beginQueuedSend(sessionId: string): () => void {
  return queuedSends.begin(sessionId);
}

/** True while a queued send of this thread is in flight, from any generation. */
export function isQueuedSendInFlight(sessionId: string): boolean {
  return queuedSends.has(sessionId);
}

const queuedStops = new Map<string, number>();

/**
 * Stop, for the queued sends of this thread already on their way, from any
 * generation: one that fails after this goes back to the composer instead of
 * being posted again, which would start a new turn behind the Stop.
 */
export function stopQueuedSends(sessionId: string): void {
  queuedStops.set(sessionId, queuedSendStops(sessionId) + 1);
}

/**
 * How many Stops this thread's queued sends have seen. A send compares it with
 * the count it left the queue under.
 */
export function queuedSendStops(sessionId: string): number {
  return queuedStops.get(sessionId) ?? 0;
}

/** Hear which thread's queued send opened or settled. Returns the unsubscribe. */
export function subscribeQueuedSends(listener: QueuedListener): () => void {
  queuedListeners.add(listener);
  return () => {
    queuedListeners.delete(listener);
  };
}
