// Ported from T3 Code (MIT): apps/web/src/components/ChatView.logic.ts:374-405
/**
 * The thread-switch paint hold.
 *
 * > the outgoing thread's rows keep painting until the next thread's snapshot
 * > lands, so a tab switch never flashes an empty timeline. While that hold is
 * > in effect every row callback is a no-op, so a click lands on the thread the
 * > user is actually looking at.
 *
 * Pure, so the rule is testable without a renderer. `AgentChatView` keeps the
 * last non-empty projection in a ref and feeds it back in as `held`.
 */

/** The last non-empty projection this view painted, and whose thread it was. */
export interface HeldTimeline<TRow> {
  sessionId: string;
  rows: readonly TRow[];
}

export interface ThreadSwitchTimeline<TRow> {
  rows: readonly TRow[];
  /**
   * True only while the rows on screen belong to a **different** thread than
   * the one the props name. Every callback must be neutralised and every live
   * flag (`isWorking`, follow, pending counts) forced off while it holds.
   */
  paintOnly: boolean;
  /** Whose rows are actually on screen — the held thread while `paintOnly`. */
  displaySessionId: string;
}

/**
 * {@link resolveThreadSwitchTimeline}'s `paintOnly` without the rows, given
 * only whether the named thread has any: the chat view reads this, so it never
 * subscribes to the rows a streamed delta replaces.
 */
export function threadSwitchPaintOnly<TRow>(input: {
  sessionId: string;
  hasRows: boolean;
  loading: boolean;
  held: HeldTimeline<TRow> | null;
}): boolean {
  const { sessionId, hasRows, loading, held } = input;
  return !hasRows && loading && held !== null && held.rows.length > 0 && held.sessionId !== sessionId;
}

export function resolveThreadSwitchTimeline<TRow>(input: {
  sessionId: string;
  rows: readonly TRow[];
  /** The named thread has no usable projection yet (no snapshot, or reconnecting). */
  loading: boolean;
  held: HeldTimeline<TRow> | null;
}): ThreadSwitchTimeline<TRow> {
  const { sessionId, rows, loading, held } = input;
  // Anything to show for the named thread wins outright.
  if (rows.length > 0) {
    return { rows, paintOnly: false, displaySessionId: sessionId };
  }
  // Reuse the last visible rows while loading; rows from another thread stay inert.
  if (loading && held && held.rows.length > 0) {
    return {
      rows: held.rows,
      paintOnly: held.sessionId !== sessionId,
      displaySessionId: held.sessionId
    };
  }
  // An empty thread renders its own empty state.
  return { rows, paintOnly: false, displaySessionId: sessionId };
}

/**
 * The next value of the held projection. Only a **settled, non-empty** paint of
 * the named thread is remembered: holding an empty or paint-only result would
 * make the hold self-perpetuating.
 */
export function nextHeldTimeline<TRow>(
  current: HeldTimeline<TRow> | null,
  resolved: ThreadSwitchTimeline<TRow>
): HeldTimeline<TRow> | null {
  if (resolved.paintOnly || resolved.rows.length === 0) {
    return current;
  }
  if (current && current.sessionId === resolved.displaySessionId && current.rows === resolved.rows) {
    return current;
  }
  return { sessionId: resolved.displaySessionId, rows: resolved.rows };
}
