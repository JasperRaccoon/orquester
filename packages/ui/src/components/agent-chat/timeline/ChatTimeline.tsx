import React from "react";
import { TriangleAlert, X } from "lucide-react";

import { cn } from "../../../lib/cn";
import type { AgentChatActions, AgentChatTimelineRow, DisclosureState } from "../../../lib/agent-chat/contracts";
import { isActiveChatTab } from "../../../lib/agent-chat-active-tab";
import { insideKeyboardSurface } from "../../../lib/keyboard-surfaces";
import { resolveChatShortcut } from "../../../lib/agent-chat/keybindings.logic";
import { isLoopOrGoalRow } from "../../../lib/agent-chat/roster.logic";
import type { ChatTimelineProps, TimelineScrollPosition } from "../contracts";
import { useChatHost, type ChatHost } from "../chat-host";
import { ChatIconButton } from "../primitives";
import { thinScrollbarWidth } from "../primitives/scrollbar";
import {
  readPlanWithoutStore,
  TimelineRosterContext,
  TimelineRowContext,
  type TimelineRowContextValue
} from "./context";
import { drillInEmptyNotice, timelineChildren, type EmptyNotice } from "./empty-notice";
import { ConversationSkeleton } from "./ConversationSkeleton";
import { JumpControls } from "./JumpControls";
import { isCompactCommandMessage } from "./row-chrome";
import { TimelineRow } from "./TimelineRow";
import { QuoteSelectionToolbar } from "./QuoteSelectionToolbar";
import { LoadOlderRow } from "./rows/LoadOlderRow";
import { nextRowEnterState, rowEnters, type RowEnterState } from "./row-enter";

import {
  findFirstVisibleIndex,
  findRowElement,
  offsetWithinRow,
  promptIdOfTurn,
  restoreTurnOf,
  scrollRowTo,
  type RememberedScroll,
  type RowMetric
} from "./anchor";
import {
  armSettleLatch,
  isSettling,
  nextFollowState,
  shouldAnimateFollow,
  tickSettleLatch,
  timelineIsWorking,
  timelineListIdentity,
  type TimelineSettleLatch
} from "./follow";

/**
 * How long a scroll settles before its position is written into the §7.2 LRU.
 *
 * Long enough that a flick is one write instead of sixty, short enough that a
 * tab switch a moment after scrolling still records where the user was — and
 * the pending write is flushed on unmount regardless, so nothing is lost.
 */
const REMEMBER_SCROLL_DEBOUNCE_MS = 200;

/**
 * How long after the user opens or closes a row the list stays where it is.
 * Longer than the row's own unfolding (`.ac-unfold-grow`), so the whole of it
 * grows downwards from the row they pressed.
 */
const DISCLOSURE_HOLD_MS = 320;

/**
 * Breathing room left above a revealed row, so the command palette's hit
 * lands just under the top edge instead of flush against the fade.
 */
const REVEAL_TOP_MARGIN_PX = 16;

/**
 * The timeline (spec §7.3).
 *
 * **A plain scroll container, not a virtualiser.** T3 virtualises with
 * LegendList (`recycleItems` deliberately off on the main list); with threads
 * bounded at one tab's history and no recycling benefit to reclaim, we start
 * plain and adopt a virtualiser only on evidence. `content-visibility: auto` on
 * the rows (D's `ac-rows`) gives the browser the same "skip what is off-screen"
 * hint without any of the measurement machinery.
 *
 * Three behaviours carry the feel and are easy to get subtly wrong:
 *
 *  1. **Live-follow is a render-visible flag, never a ref**, re-armed only
 *     inside a 40 px band at the bottom of the content (`follow.ts`). It re-pins
 *     on new rows, row growth and layout — but *explicitly not on footer
 *     layout*, so the composer growing never moves the messages being read.
 *  2. **The thread-level error is an overlay, not a row.** It must not change
 *     the list's content height, or an error arriving mid-read would shove the
 *     page under the pointer.
 *  3. **Rows are `memo`ised on W11's stable row identity** and read everything
 *     else from a context, so one streamed token re-renders one row.
 *
 * **It renders exactly the rows it is given**, in both of its surfaces: the
 * thread's own, and the subagent drill-in (§7.6), which projects its agent's
 * rows itself (`AgentDrillIn`, through `useAgentChatDrillIn`) and sets
 * `agentId`, which makes the surface read-only. A second projection in here
 * once rendered its own rows whenever it had any — two projections per token,
 * and a background shell's one-row projection thrown away.
 */
export function ChatTimeline(props: ChatTimelineProps): React.ReactElement {
  const {
    sessionId,
    rows,
    follow,
    onFollowChange,
    disclosures,
    onDisclosureChange,
    bottomInset,
    canRevert,
    onRevert,
    onFork,
    onContinueIn,
    revertBusy = false,
    startedTurnCount = 0,
    onOpenTurnDiff,
    onOpenFile,
    onLoadFullOutput,
    onOpenAgent,
    onSendQueuedNow,
    onReturnQueuedToComposer,
    canBackgroundTasks = false,
    onBackgroundTool,
    errorBanner,
    onDismissErrorBanner,
    agentId,
    threadReady = false,
    emptyThreadPanel,
    readOnly,
    retentionDropped = false,
    drilledAgent,
    drilledAgentRemembered = false,
    backgroundShell: backgroundShellProp,
    roster,
    skills,
    projectPath,
    scroll,
    onScrollPositionChange,
    historyHasOlder = false,
    historyLoading = false,
    historyError = null,
    onLoadOlderHistory,
    revealRequest = null,
    onRevealHandled
  } = props;
  const host = useChatHost();
  const { peekThread } = host;
  /**
   * "Load older turns" (design 2026-09-23 §C): only on the thread's own,
   * writable timeline — the drill-in and a read-only surface page nothing.
   */
  const showLoadOlder =
    historyHasOlder &&
    onLoadOlderHistory !== undefined &&
    agentId === undefined &&
    readOnly !== true;
  // A window that retention emptied is not an empty thread: with older
  // history on offer it shows the load row, never the resumable-conversations
  // panel or "No messages yet.".
  const showEmptyPanel =
    threadReady &&
    rows.length === 0 &&
    agentId === undefined &&
    !readOnly &&
    !showLoadOlder &&
    emptyThreadPanel !== undefined &&
    emptyThreadPanel !== null;

  /**
   * The thread has no rows because it is still being read. Only for a view
   * that has a panel for a thread known to be empty: elsewhere `threadReady`
   * is not a promise that rows are coming.
   */
  const opening =
    !threadReady &&
    rows.length === 0 &&
    agentId === undefined &&
    !showLoadOlder &&
    emptyThreadPanel !== undefined &&
    emptyThreadPanel !== null;

  /**
   * This surface is a **background shell's** drill-in (§7.6).
   *
   * The drill-in hands over its row and its kind (`drilledAgent`,
   * `backgroundShell`): the roster may no longer have the row — it keeps 100
   * rows and evicts the oldest settled ones first — and a shell with no row at
   * all is known by its items. Without them, the roster's own row, the kind of
   * a row being the roster's fact. It changes two things — the empty copy (a
   * shell prints output, it does not "report"), and the shell variant of a
   * tool row's output pane, which is the whole content of this view rather
   * than a detail hidden under a label.
   */
  const drilledRow =
    agentId === undefined
      ? undefined
      : drilledAgent !== undefined
        ? (drilledAgent ?? undefined)
        : (roster ?? []).find((candidate) => candidate.id === agentId);
  // A loop and a goal are background rows too, and never shells: they print
  // nothing — their work is rows of its own, which the empty copy points at.
  const drivesWork = drilledRow !== undefined && isLoopOrGoalRow(drilledRow);
  const backgroundShell =
    backgroundShellProp ?? (drilledRow !== undefined && drilledRow.agentKind === "background" && !drivesWork);

  /**
   * What an empty list says, and before which row. The thread's: "No messages
   * yet." once nothing else takes the space. A drill-in's is judged on the
   * agent's own rows — its launch prompts and the live placeholders aside —
   * in three tiers: a live agent has not reported anything yet, a settled
   * one's rows have left the window only with evidence, else a neutral line
   * (`drillInEmptyNotice`).
   */
  const notice = React.useMemo<EmptyNotice | null>(
    () =>
      agentId !== undefined
        ? drillInEmptyNotice({
            rows,
            agent: drilledRow,
            retentionDropped,
            backgroundShell,
            agentRemembered: drilledAgentRemembered
          })
        : rows.length === 0 && !showLoadOlder && !showEmptyPanel && !opening
          ? { text: "No messages yet.", at: 0 }
          : null,
    [agentId, backgroundShell, drilledAgentRemembered, drilledRow, opening, retentionDropped, rows, showEmptyPanel, showLoadOlder]
  );

  const scrollerRef = React.useRef<HTMLDivElement>(null);
  const contentRef = React.useRef<HTMLDivElement>(null);
  /**
   * Until when a scroll event is **ours**, not the user's.
   *
   * This is load-bearing for the smooth follow: a `behavior: "smooth"` scroll
   * fires scroll events for its whole animation, and every intermediate frame
   * is outside the 40 px band — so without this window, animating the follow
   * would disarm the follow. A real gesture (wheel, touch, a key in the
   * scroller) clears the window immediately, so the user always wins.
   */
  const ignoreScrollUntilRef = React.useRef(0);
  const firstPaintRef = React.useRef(true);
  /**
   * `follow` as of this render, readable from observers created in an earlier
   * one. A reveal disarms follow before the store has re-rendered us, and a
   * resize callback still holding the old value would yank the page straight
   * back to the end.
   */
  const followRef = React.useRef(follow);
  followRef.current = follow;
  /**
   * The row at the top of the viewport and how far into it the edge sits
   * (negative: the row starts below the edge), as of the last scroll
   * measurement. A history page landing above — or the load row changing —
   * moves everything under the user; putting this row back is the anchoring.
   */
  const readingAnchorRef = React.useRef<{ rowId: string; offset: number } | null>(null);
  /**
   * Everything that can change ABOVE the reading position: the first row (a
   * history page landing, or pages dropped by a snapshot) and the load row's
   * own state (a spinner, an error line, the row going away at turn 1).
   */
  const headKey = `${rows[0]?.id ?? ""}\u0000${
    showLoadOlder ? `${historyLoading ? "loading" : "idle"}:${historyError ?? ""}` : "none"
  }`;
  const headKeyRef = React.useRef(headKey);

  // The drill-in dispatches no commands, whether or not the caller says so.
  const effectiveReadOnly = readOnly === true || agentId !== undefined;

  // The scroller as state, for the selection toolbar's listeners: it is
  // mounted for this component's whole life, so this is set once.
  const [scroller, setScroller] = React.useState<HTMLDivElement | null>(null);
  React.useLayoutEffect(() => setScroller(scrollerRef.current), []);

  // A turn — or a drill-in's live agent — is live exactly when the projection
  // says so; nothing here re-derives turn state from items (§7.2: the UI
  // renders, it does not fold).
  const working = React.useMemo(() => timelineIsWorking(rows), [rows]);

  const reducedMotion = usePrefersReducedMotion();
  // The drill-in counts as its own list (session and agent): another agent's
  // rows are a list just opened, not rows that arrived.
  const listIdentity = timelineListIdentity(sessionId, agentId);
  // Only the thread's own list is primed by a ready, empty render.
  const enterFlag = useRowEnterFlags(rows, listIdentity, agentId === undefined && threadReady);

  // -------------------------------------------------------------------------
  // Disclosure plumbing
  // -------------------------------------------------------------------------

  const disclosureSets = React.useMemo(
    () => ({
      groups: new Set(disclosures.expandedGroupIds),
      reasoning: new Set(disclosures.expandedReasoningIds),
      turns: new Set(disclosures.expandedTurnIds),
      agents: new Set(disclosures.expandedAgentIds)
    }),
    [disclosures]
  );

  /** The row the user last pressed in: what a disclosure change is measured against. */
  const pressedRowRef = React.useRef<Element | null>(null);
  const notePressedRow = React.useCallback((event: React.SyntheticEvent) => {
    pressedRowRef.current = (event.target as Element).closest("[data-timeline-row-id]");
  }, []);
  /**
   * Opening a row at the end of the list must not scroll the row out from under
   * the pointer: while it unfolds the end is not re-pinned. Then a row that
   * closed leaves a followed end followed, and one that opened says where it
   * left the user (still at the end, or reading) — by its own growth: `below`
   * is what stood under it, and what that grew by was streamed.
   */
  const holdPinRef = React.useRef<DisclosureHold | null>(null);
  const settleHoldRef = React.useRef<(hold: DisclosureHold) => void>(() => undefined);
  const holdPin = React.useCallback((opening: boolean) => {
    const node = scrollerRef.current;
    const previous = holdPinRef.current;
    if (previous !== null) clearTimeout(previous.timer);
    const hold: DisclosureHold = {
      opening,
      streamed: previous === null ? 0 : streamedDuring(previous, node),
      below: node ? underRow(node, pressedRowRef.current) : null,
      timer: setTimeout(() => {
        holdPinRef.current = null;
        settleHoldRef.current(hold);
      }, DISCLOSURE_HOLD_MS)
    };
    holdPinRef.current = hold;
    // The unfolding moves the scroll position by itself: only a gesture is the user's.
    ignoreScrollUntilRef.current = Math.max(ignoreScrollUntilRef.current, Date.now() + DISCLOSURE_HOLD_MS);
  }, []);
  React.useEffect(
    () => () => {
      if (holdPinRef.current !== null) clearTimeout(holdPinRef.current.timer);
      holdPinRef.current = null;
    },
    [listIdentity]
  );

  const patchList = React.useCallback(
    (key: keyof Pick<DisclosureState, "expandedGroupIds" | "expandedReasoningIds" | "expandedTurnIds" | "expandedAgentIds">, id: string, expanded: boolean) => {
      const current = disclosures[key];
      const next = expanded
        ? current.includes(id)
          ? current
          : [...current, id]
        : current.filter((value) => value !== id);
      if (next === current) return;
      holdPin(expanded);
      onDisclosureChange({ [key]: next } as Partial<DisclosureState>);
    },
    [disclosures, holdPin, onDisclosureChange]
  );

  /** A plan proposal's whole markdown, for the plan card's Copy and Download. */
  const readFullPlanMarkdown = React.useMemo(() => threadPlanReader(peekThread, sessionId), [peekThread, sessionId]);

  const context = React.useMemo<TimelineRowContextValue>(
    () => ({
      sessionId,
      workspaceRoot: projectPath,
      readOnly: effectiveReadOnly,
      canRevert,
      revertBusy,
      startedTurnCount,
      disclosures,
      skills: skills ?? [],
      // A tool row and an activity group both live in `expandedGroupIds`: their
      // ids come from disjoint id spaces (an activity item id and a group id),
      // so one set is enough and the store keeps one list to persist.
      isExpanded: (id) => disclosureSets.groups.has(id),
      setExpanded: (id, expanded) => patchList("expandedGroupIds", id, expanded),
      isReasoningExpanded: (id) => disclosureSets.reasoning.has(id),
      setReasoningExpanded: (id, expanded) => patchList("expandedReasoningIds", id, expanded),
      isTurnExpanded: (id) => disclosureSets.turns.has(id),
      setTurnExpanded: (id, expanded) => patchList("expandedTurnIds", id, expanded),
      isAgentRowExpanded: (id) => disclosureSets.agents.has(id),
      setAgentRowExpanded: (id, expanded) => patchList("expandedAgentIds", id, expanded),
      toolOutputOffset: (id) => disclosures.toolOutputOffsets[id] ?? 0,
      setToolOutputOffset: (id, offset) => {
        if ((disclosures.toolOutputOffsets[id] ?? 0) === offset) return;
        onDisclosureChange({
          toolOutputOffsets: { ...disclosures.toolOutputOffsets, [id]: offset }
        });
      },
      onRevert: effectiveReadOnly ? NOOP_REVERT : onRevert,
      onFork: effectiveReadOnly || !onFork ? null : onFork,
      onContinueIn: effectiveReadOnly || !onFork || !onContinueIn ? null : onContinueIn,
      onOpenTurnDiff,
      onOpenFile,
      onLoadFullOutput,
      readFullPlanMarkdown,
      onOpenAgent,
      onSendQueuedNow: effectiveReadOnly ? NOOP_STRING : onSendQueuedNow,
      onReturnQueuedToComposer: effectiveReadOnly ? NOOP_STRING : onReturnQueuedToComposer,
      canBackgroundTasks: !effectiveReadOnly && canBackgroundTasks && onBackgroundTool !== undefined,
      onBackgroundTool: effectiveReadOnly || !onBackgroundTool ? NOOP_STRING : onBackgroundTool,
      backgroundShell
    }),
    [
      backgroundShell,
      canBackgroundTasks,
      canRevert,
      disclosureSets,
      disclosures,
      effectiveReadOnly,
      onLoadFullOutput,
      onOpenAgent,
      onOpenFile,
      onOpenTurnDiff,
      readFullPlanMarkdown,
      onRevert,
      onFork,
      onContinueIn,
      onBackgroundTool,
      onReturnQueuedToComposer,
      onSendQueuedNow,
      patchList,
      projectPath,
      revertBusy,
      sessionId,
      skills,
      startedTurnCount
    ]
  );

  // -------------------------------------------------------------------------
  // Follow
  // -------------------------------------------------------------------------

  const scrollToEnd = React.useCallback((animate: boolean) => {
    const node = scrollerRef.current;
    if (!node) return;
    // A smooth scroll animates for a few hundred ms and fires a scroll event
    // per frame; an instant one fires exactly one, on the next tick.
    ignoreScrollUntilRef.current = Date.now() + (animate ? 700 : 80);
    node.scrollTo({ top: node.scrollHeight, behavior: animate ? "smooth" : "auto" });
  }, []);

  /** Any real gesture ends the window at once: the user outranks the follow. */
  const releaseScrollSuppression = React.useCallback(() => {
    ignoreScrollUntilRef.current = 0;
  }, []);

  const readMetrics = React.useCallback(() => {
    const node = scrollerRef.current;
    if (!node) return null;
    return {
      contentLength: node.scrollHeight,
      scroll: node.scrollTop,
      scrollLength: node.clientHeight
    };
  }, []);

  /**
   * Writes the reading position through W11's store action, debounced.
   *
   * The `onScrollPositionChange` prop is the host's: the thread view passes
   * the same store action, which writes `slice.scroll`, sets `follow` and
   * persists the §7.2 100-entry LRU entry on every published position (a
   * no-op during its §7.1 paint hold); a drill-in hands the position to the
   * view's per-agent memory (`roster/drill-in-memory.ts`). **This** is the
   * timeline's own write of the thread's LRU — for the thread's view a second
   * one, which also keeps the last position when a host passes nothing. Two
   * rules:
   *
   *  - it is debounced, so a flick is one write rather than sixty, and the
   *    pending write is flushed on unmount so leaving a tab still records where
   *    the user was;
   *  - a **drill-in never writes**. The child view reuses the parent's slice,
   *    so recording the child's scroll offset would overwrite the parent
   *    thread's remembered position with a position in a different list.
   */
  const pendingScroll = React.useRef<TimelineScrollPosition | null>(null);
  const rememberTimer = React.useRef<ReturnType<typeof setTimeout> | null>(null);

  const flushRememberScroll = React.useCallback(() => {
    if (rememberTimer.current !== null) {
      clearTimeout(rememberTimer.current);
      rememberTimer.current = null;
    }
    const position = pendingScroll.current;
    pendingScroll.current = null;
    if (position === null) return;
    // Read the thread at call time rather than subscribing: a scroll must not
    // re-render the timeline, and the actions object is stable anyway.
    peekThread?.(sessionId)?.actions.rememberScroll(position);
  }, [peekThread, sessionId]);

  const rememberScroll = React.useCallback(
    (position: TimelineScrollPosition) => {
      if (agentId !== undefined) return;
      pendingScroll.current = position;
      if (rememberTimer.current !== null) return;
      rememberTimer.current = setTimeout(() => {
        rememberTimer.current = null;
        flushRememberScroll();
      }, REMEMBER_SCROLL_DEBOUNCE_MS);
    },
    [agentId, flushRememberScroll]
  );

  // Flush on unmount and on a thread switch, so the outgoing thread's last
  // position is the one that is remembered.
  React.useEffect(() => flushRememberScroll, [flushRememberScroll]);

  /**
   * The anchor row, found by binary search over the rows container's children.
   *
   * The children are in document order and `offsetTop` is monotonic, so this
   * reads O(log rows) offsets instead of calling `getBoundingClientRect()` on
   * every row above the viewport (Q2-6). `offsetTop` is relative to a shared
   * `offsetParent`, so the container's own offset is subtracted rather than
   * assumed to be zero. The two spacers carry no row id; the walk forward past
   * them is bounded by their count, not by the row count.
   */
  const anchorAtOffset = React.useCallback(
    (
      scrollOffset: number
    ): { rowId: string | null; turnId?: string; offsetWithinRow: number; signedOffset: number } => {
      const container = contentRef.current;
      if (!container) return { rowId: null, offsetWithinRow: 0, signedOffset: 0 };
      const children = container.children;
      const base = container.offsetTop;
      const metricAt = (index: number): RowMetric => {
        const element = children[index] as HTMLElement;
        return { top: element.offsetTop - base, height: element.offsetHeight };
      };
      let index = findFirstVisibleIndex(children.length, metricAt, scrollOffset);
      if (index < 0) return { rowId: null, offsetWithinRow: 0, signedOffset: 0 };
      // Land on a real row, never on a spacer or the load-older row.
      while (index < children.length) {
        const element = children[index] as HTMLElement;
        const rowId = element.dataset["timelineRowId"];
        if (rowId !== undefined) {
          const metric = metricAt(index);
          const turnId = element.dataset["timelineTurnId"];
          return {
            rowId,
            ...(turnId !== undefined && turnId.length > 0 ? { turnId } : {}),
            offsetWithinRow: offsetWithinRow(metric, scrollOffset),
            signedOffset: scrollOffset - metric.top
          };
        }
        index += 1;
      }
      return { rowId: null, offsetWithinRow: 0, signedOffset: 0 };
    },
    []
  );

  const publishPosition = React.useCallback(
    (scrollOffset: number, atEnd: boolean) => {
      const anchor = anchorAtOffset(scrollOffset);
      if (anchor.rowId !== null) {
        readingAnchorRef.current = { rowId: anchor.rowId, offset: anchor.signedOffset };
      }
      const position: TimelineScrollPosition = {
        rowId: anchor.rowId,
        ...(anchor.turnId !== undefined ? { turnId: anchor.turnId } : {}),
        offsetWithinRow: anchor.offsetWithinRow,
        scrollOffset,
        atEnd
      };
      onScrollPositionChange?.(position);
      rememberScroll(position);
    },
    [anchorAtOffset, onScrollPositionChange, rememberScroll]
  );

  /**
   * One measurement per animation frame, never one per scroll event.
   *
   * A flick fires scroll events far faster than the compositor paints, and each
   * measurement forces a layout flush; coalescing to a frame is the difference
   * between a smooth flick and a janky one (Q2-6). The follow flag is
   * consequently decided from the frame's position, which is the one the user
   * actually sees.
   */
  const scrollFrame = React.useRef<number | null>(null);

  const measureScroll = React.useCallback(() => {
    const metrics = readMetrics();
    if (metrics === null) return;
    const next = nextFollowState(metrics);
    if (next !== follow) onFollowChange(next);
    publishPosition(metrics.scroll, next);
  }, [follow, onFollowChange, publishPosition, readMetrics]);

  const handleScroll = React.useCallback(() => {
    if (Date.now() < ignoreScrollUntilRef.current) return;
    if (scrollFrame.current !== null) return;
    scrollFrame.current = requestAnimationFrame(() => {
      scrollFrame.current = null;
      measureScroll();
    });
  }, [measureScroll]);

  React.useEffect(
    () => () => {
      if (scrollFrame.current !== null) cancelAnimationFrame(scrollFrame.current);
    },
    []
  );

  // -------------------------------------------------------------------------
  // The settle latch
  // -------------------------------------------------------------------------

  /**
   * A **named two-frame latch**, not a time window.
   *
   * While it holds, every follow scroll for this list is instant: two frames
   * covers the fresh-data layout pass and the initial end pin, which is
   * exactly the window in which something would otherwise be seen to travel.
   * It is armed on a list-identity change and on the first page of rows an
   * identity receives, and it is matched on the identity, so a latch armed for
   * the thread the user just left can never affect the one they arrived at.
   *
   * Held in a ref: the decision is read at call time inside a scroll handler,
   * and re-rendering the whole timeline twice per switch to publish a boolean
   * nothing paints would be strictly worse.
   *
   * *T3: `MessagesTimeline.tsx:555-567, :618-631` (`settlingListIdentity`).*
   */
  const settleRef = React.useRef<TimelineSettleLatch>(armSettleLatch(listIdentity));
  const settleFrames = React.useRef<number[]>([]);

  const cancelSettleFrames = React.useCallback(() => {
    for (const handle of settleFrames.current) cancelAnimationFrame(handle);
    settleFrames.current = [];
  }, []);

  const armSettling = React.useCallback(
    (identity: string) => {
      cancelSettleFrames();
      settleRef.current = armSettleLatch(identity);
      const first = requestAnimationFrame(() => {
        settleRef.current = tickSettleLatch(settleRef.current);
        const second = requestAnimationFrame(() => {
          settleRef.current = tickSettleLatch(settleRef.current);
          settleFrames.current = [];
        });
        settleFrames.current = [second];
      });
      settleFrames.current = [first];
    },
    [cancelSettleFrames]
  );

  React.useEffect(() => cancelSettleFrames, [cancelSettleFrames]);

  const animateNow = React.useCallback(
    (firstPaint: boolean) =>
      shouldAnimateFollow({
        working,
        reducedMotion,
        firstPaint,
        settling: isSettling(settleRef.current, listIdentity)
      }),
    [working, reducedMotion, listIdentity]
  );

  settleHoldRef.current = (hold) => {
    const metrics = readMetrics();
    if (metrics === null) return;
    const atEnd =
      followRef.current &&
      (!hold.opening ||
        nextFollowState({ ...metrics, contentLength: metrics.contentLength - streamedDuring(hold, scrollerRef.current) }));
    if (atEnd) scrollToEnd(animateNow(false));
    else measureScroll();
  };

  /** Whether this list has ever had rows, per identity. */
  const hadRowsRef = React.useRef(rows.length > 0);
  /**
   * A remembered reading position the mount could not restore yet: the list
   * had no rows (a cold open — a fresh stream, a reload, a device copy still
   * being read). Restored once, when the rows first land.
   */
  const pendingRestoreRef = React.useRef<RememberedScroll | null>(null);

  /**
   * Restore a remembered non-end position: its row, at its offset; else, when
   * the row's turn is gone from the list — or shows only rows kept out of it,
   * without its prompt (`restoreTurnOf`) — that turn paged back in and
   * scrolled to (`revealTurn`); else the pixel offset.
   */
  const restoreRemembered = React.useCallback(
    (node: HTMLDivElement, remembered: RememberedScroll, current: readonly AgentChatTimelineRow[]) => {
      const target = remembered.rowId === null ? null : findRowElement(node, remembered.rowId);
      if (target) {
        // `offsetWithinRow` is how far the edge sat INTO the row, so the row's
        // top goes that far above the edge (it used to be subtracted, which
        // restored the position 2 × offset too high).
        scrollRowTo(node, target, remembered.offsetWithinRow);
        return;
      }
      // A row id that cannot be found (or quoted) falls back to the pixel offset.
      node.scrollTop = remembered.scrollOffset;
      const thread = peekThread?.(sessionId) ?? null;
      const turnId = restoreTurnOf(remembered, current, agentId, (turn) =>
        promptIdOfTurn(thread?.turns ?? [], turn)
      );
      if (turnId !== null) {
        void thread?.actions.revealTurn(turnId).catch(() => false);
      }
    },
    [peekThread, sessionId, agentId]
  );

  /**
   * **The list mounts at its end.**
   *
   * A layout effect, so the pin happens after layout and *before* the browser
   * paints: a thread opens already scrolled to the bottom rather than at the
   * top and then travelling. A remembered non-end position is the only case
   * that restores an offset instead — an absent or at-end remembered position
   * goes straight to the end, because the content has grown since.
   *
   * *T3: `MessagesTimeline.tsx:1287` — `initialScrollAtEnd={… &&
   * rememberedPosition?.atEnd !== false}`, with `positionedThreadKey`
   * initialised (`:548-551`) so no restore scroll runs in that case.*
   */
  React.useLayoutEffect(() => {
    const node = scrollerRef.current;
    if (!node) return;
    ignoreScrollUntilRef.current = Date.now() + 80;
    pendingRestoreRef.current = null;
    if (!scroll || scroll.atEnd) {
      node.scrollTop = node.scrollHeight;
    } else if (scroll.rowId !== null) {
      if (rows.length > 0) {
        restoreRemembered(node, scroll, rows);
      } else {
        node.scrollTop = scroll.scrollOffset;
        pendingRestoreRef.current = scroll;
      }
    } else {
      node.scrollTop = scroll.scrollOffset;
    }
    requestAnimationFrame(() => {
      firstPaintRef.current = false;
    });
    hadRowsRef.current = rows.length > 0;
    // A different list: the previous thread's anchor names none of its rows,
    // and this commit's head change is the switch itself, not a prepend.
    readingAnchorRef.current = null;
    headKeyRef.current = headKey;
    armSettling(listIdentity);
    // Only on a thread switch: a rows change must not re-run the restore.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId, agentId]);

  // Re-pin on new rows. `bottomInset` is deliberately NOT a dependency — the
  // composer growing must never move the messages the user is reading (§7.3).
  React.useLayoutEffect(() => {
    // A cold thread's rows arrive AFTER mount (a snapshot fetch and a fold,
    // 1–3 s on a long thread) — that landing is this list's fresh-data layout
    // pass, T3's `initialScrollAtEnd` moment, so it re-arms the latch and the
    // first end pin snaps rather than gliding. (A *warm* remount already has
    // its rows at first render and was pinned by the layout effect above.)
    if (!hadRowsRef.current && rows.length > 0) {
      hadRowsRef.current = true;
      armSettling(listIdentity);
      // The remembered position the mount had no rows for, restored once they land.
      const pending = pendingRestoreRef.current;
      pendingRestoreRef.current = null;
      const node = scrollerRef.current;
      if (pending !== null && node) {
        ignoreScrollUntilRef.current = Date.now() + 80;
        restoreRemembered(node, pending, rows);
        return;
      }
    }
    if (!follow || holdPinRef.current !== null) return;
    scrollToEnd(animateNow(firstPaintRef.current));
  }, [rows, follow, scrollToEnd, animateNow, armSettling, listIdentity, restoreRemembered]);

  // Re-pin on row GROWTH and layout: a streamed paragraph grows a row that is
  // already mounted, which no render of ours observes.
  React.useEffect(() => {
    const node = contentRef.current;
    if (!node || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (!followRef.current || holdPinRef.current !== null) return;
      scrollToEnd(animateNow(false));
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, [follow, scrollToEnd, animateNow]);

  // -------------------------------------------------------------------------
  // Older history: anchoring a prepend, and the reveal
  // -------------------------------------------------------------------------

  /**
   * **Scroll anchoring on prepend.** When the head changes, the row the user
   * was reading goes back to exactly where it sat, so twenty older turns
   * landing above it never move the page under them. Only while NOT
   * following: at the end, the re-pin above owns the position. A hidden tab
   * has no position to keep.
   */
  React.useLayoutEffect(() => {
    if (headKeyRef.current === headKey) return;
    headKeyRef.current = headKey;
    if (followRef.current) return;
    const node = scrollerRef.current;
    const anchor = readingAnchorRef.current;
    if (!node || !anchor || node.offsetParent === null) return;
    const row = findRowElement(node, anchor.rowId);
    if (!row) return;
    ignoreScrollUntilRef.current = Date.now() + 80;
    scrollRowTo(node, row, anchor.offset);
  }, [headKey]);

  /** The load row's click: anchor on what is on screen NOW, then ask. */
  const loadOlder = React.useCallback(() => {
    const node = scrollerRef.current;
    if (node) {
      const anchor = anchorAtOffset(node.scrollTop);
      if (anchor.rowId !== null) {
        readingAnchorRef.current = { rowId: anchor.rowId, offset: anchor.signedOffset };
      }
    }
    onLoadOlderHistory?.();
  }, [anchorAtOffset, onLoadOlderHistory]);

  /**
   * **The reveal** — the command palette's hit. Scroll its row to just under
   * the top edge, let the follow flag say where that left us (a reveal of the
   * newest turn may well be at the end), record the position, and hand the
   * nonce back. Retried on every rows change until the row is rendered, and
   * on a resize until the tab is visible — the palette opens the tab first,
   * and a hidden scroller has no geometry to scroll.
   */
  const handledRevealRef = React.useRef<number | null>(null);
  const attemptReveal = React.useCallback(() => {
    if (revealRequest === null || agentId !== undefined) return;
    if (handledRevealRef.current === revealRequest.nonce) return;
    const node = scrollerRef.current;
    if (!node || node.offsetParent === null) return;
    const row = findRowElement(node, revealRequest.rowId);
    if (!row) return;
    handledRevealRef.current = revealRequest.nonce;
    ignoreScrollUntilRef.current = Date.now() + 80;
    scrollRowTo(node, row, -REVEAL_TOP_MARGIN_PX);
    const metrics = readMetrics();
    const nextFollow = metrics === null ? false : nextFollowState(metrics);
    followRef.current = nextFollow;
    if (nextFollow !== follow) onFollowChange(nextFollow);
    publishPosition(node.scrollTop, nextFollow);
    onRevealHandled?.(revealRequest.nonce);
  }, [
    agentId,
    follow,
    onFollowChange,
    onRevealHandled,
    publishPosition,
    readMetrics,
    revealRequest
  ]);

  React.useLayoutEffect(() => {
    attemptReveal();
  }, [attemptReveal, rows]);

  React.useEffect(() => {
    const node = scrollerRef.current;
    if (revealRequest === null || !node || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => attemptReveal());
    observer.observe(node);
    return () => observer.disconnect();
  }, [attemptReveal, revealRequest]);

  const reArmFollow = React.useCallback(() => {
    onFollowChange(true);
    scrollToEnd(false);
  }, [onFollowChange, scrollToEnd]);

  /** Up to the user's message above what is on screen; the top once there is none. */
  const hasPrompt = React.useMemo(() => rows.some(isPromptRow), [rows]);
  const goToPreviousPrompt = React.useCallback(() => {
    const node = scrollerRef.current;
    if (!node) return;
    const edge = node.getBoundingClientRect().top;
    for (let index = rows.length - 1; index >= 0; index -= 1) {
      const row = rows[index]!;
      if (!isPromptRow(row)) continue;
      const element = findRowElement(node, row.id);
      if (element && element.getBoundingClientRect().top < edge - 8) {
        scrollRowTo(node, element, 0);
        return;
      }
    }
    node.scrollTop = 0;
  }, [rows]);

  /**
   * `mod+J` — the keyboard half of the scroll-to-end pill (R7-8).
   *
   * The shared table has always resolved this chord; nothing implemented it, so
   * the composer advertised a shortcut that did nothing. It re-arms follow
   * through the same `reArmFollow` the pill uses, because §7.3 wants exactly
   * one place that scrolls the user back.
   *
   * **It acts only for the visible tab.** Every chat tab stays mounted
   * (`MainView` shows and hides), so a naive `window` listener would fire once
   * per open thread. `isActiveChatTab` is the shell's answer to "am I the one
   * on screen?", and the layout check behind it is a second discriminator: a
   * timeline with no layout box never takes the chord. The drill-in's timeline
   * shares its thread's session id, but the thread's own is UNMOUNTED while a
   * child is open (not hidden, §7.6) — the check stays as defence, so a
   * surface that did keep a hidden timeline under one session id could not
   * take the chord twice.
   */
  React.useEffect(() => {
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.defaultPrevented) return;
      if (!isActiveChatTab(sessionId)) return;
      // A key typed into the right rail's panel or a modal dialog is theirs.
      if (insideKeyboardSurface(event.target)) return;
      const command = resolveChatShortcut(event);
      if (command?.kind !== "scroll-to-end") return;
      const node = scrollerRef.current;
      if (!node || node.offsetParent === null) return;
      event.preventDefault();
      reArmFollow();
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [reArmFollow, sessionId]);

  // -------------------------------------------------------------------------

  return (
    <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
      {/* Overlaid, so an error never changes the list's content height (§7.3). */}
      {errorBanner !== null ? (
        <div className="pointer-events-none absolute inset-x-0 top-0 z-20 flex flex-col px-3 pt-2 sm:px-5">
          {/* Opaque: the conversation runs on under it. */}
          <div
            role="alert"
            className="pointer-events-auto mx-auto flex w-full max-w-[45.5rem] animate-pop-in items-start gap-2.5 rounded-lg bg-neutral-900 py-2 pe-2 ps-4 text-ui text-neutral-100 shadow-lg ring-1 ring-inset ring-danger/40 motion-reduce:animate-none"
          >
            <TriangleAlert size={14} strokeWidth={1.8} aria-hidden className="mt-[3px] shrink-0 text-danger" />
            <span className="line-clamp-3 min-w-0 flex-1 [overflow-wrap:anywhere]" title={errorBanner}>
              {errorBanner}
            </span>
            <ChatIconButton size="xs" label="Dismiss" onClick={onDismissErrorBanner} className="-my-0.5">
              <X size={14} strokeWidth={1.8} aria-hidden />
            </ChatIconButton>
          </div>
        </div>
      ) : null}

      <div
        ref={scrollerRef}
        style={{ "--ac-scrollbar": `${thinScrollbarWidth()}px` } as React.CSSProperties}
        onScroll={handleScroll}
        // A deliberate gesture ends the follow-scroll's own suppression window
        // immediately, so scrolling up mid-stream disarms follow on the very
        // first event rather than after the animation finishes.
        onWheel={releaseScrollSuppression}
        onTouchStart={releaseScrollSuppression}
        // A key that pressed a row's toggle was that, not a scroll.
        onKeyDown={(event) => {
          if (!event.defaultPrevented) releaseScrollSuppression();
        }}
        onKeyDownCapture={notePressedRow}
        onClickCapture={notePressedRow}
        data-agent-chat-timeline={sessionId}
        {...(agentId === undefined ? {} : { "data-agent-id": agentId })}
        // `select-text`: the app shell is `select-none` (a terminal UI has
        // nothing to select), so without this nothing an agent says can be
        // dragged or long-pressed and copied. Toggle rows opt back out with
        // their own `select-none`, as before.
        className={cn(
          "ac-scroll-thin ac-timeline-scroller ac-fade-top min-h-0 flex-1 select-text overflow-x-hidden",
          showEmptyPanel ? "overflow-y-hidden" : "overflow-y-auto"
        )}
      >
        {/* One provider for the whole list, not one per row: the value is
            already memoised, and a provider per row would be N context nodes
            re-rendering on every change to it. */}
        <TimelineRowContext.Provider value={context}>
          <TimelineRosterContext.Provider value={roster ?? NO_ROSTER}>
            <div
              ref={contentRef}
              // `h-full` (not `min-h-full`) when the panel shows: a min-height
              // lets the column grow with the list and the whole timeline scrolls
              // the title away; a fixed height is what makes ONLY the list scroll.
              className={cn("ac-rows flex flex-col", showEmptyPanel && "h-full")}
            >
              <div className="h-3 shrink-0 sm:h-4 short:!h-2" aria-hidden />
              {showLoadOlder ? (
                <LoadOlderRow loading={historyLoading} error={historyError} onLoad={loadOlder} />
              ) : null}
              {/* ONE keyed list, the empty notice spliced in at its place: a row
                  that crosses it never remounts, and with no notice the rows are
                  mapped directly under the same keys (`timelineChildren`). */}
              {timelineChildren(
                rows,
                notice,
                (row, key) => (
                  <TimelineRow key={key} row={row} enter={enterFlag(row.id)} />
                ),
                (shown, key) => (
                  <div
                    key={key}
                    className={cn(
                      "ac-column text-center text-ui text-neutral-500",
                      shown.at === 0 ? "py-12" : "py-4"
                    )}
                  >
                    {shown.text}
                  </div>
                )
              )}
              {showEmptyPanel
                ? // An empty thread shows the provider's resumable conversations
                  // (`EmptyThreadPanel`, built by the view). The wrapper fits the
                  // visible area so only the panel's own list scrolls.
                  emptyThreadPanel
                : null}
              {opening ? <ConversationSkeleton /> : null}
              {/* The footer spacer reserves exactly what the composer overlay hides. */}
              {showEmptyPanel ? null : <div aria-hidden style={{ height: bottomInset }} />}
              <div className="h-3 shrink-0 sm:h-4 short:!h-2" aria-hidden />
            </div>
          </TimelineRosterContext.Provider>
        </TimelineRowContext.Provider>
      </div>

      {/* The one affordance that re-arms follow. Nothing else scrolls the user back. */}
      <JumpControls
        visible={!follow}
        working={working}
        bottom={bottomInset}
        onPrevious={hasPrompt ? goToPreviousPrompt : undefined}
        onEnd={reArmFollow}
      />

      {/* Quote or copy a selection in an agent's reply — only where there is
          a composer to quote into: never the drill-in, a read-only view or a
          host without one. */}
      {effectiveReadOnly || !host.quoteToComposer ? null : (
        <QuoteSelectionToolbar
          viewport={scroller}
          sessionId={sessionId}
          bottomInset={bottomInset}
          composer={host.quoteToComposer}
        />
      )}
    </div>
  );
}

/** A message the user wrote, as they look for it: not a `/compact`, which shows as a marker. */
function isPromptRow(row: AgentChatTimelineRow): boolean {
  return row.kind === "message" && row.message.role === "user" && !isCompactCommandMessage(row.message);
}

/** While a row unfolds, or folds: see `holdPin`. */
interface DisclosureHold {
  opening: boolean;
  timer: ReturnType<typeof setTimeout>;
  /** Streamed under an earlier row whose hold this one replaced. */
  streamed: number;
  below: UnderRow | null;
}

/** The row under the pressed one (or the pressed one's own end, for the last), and the list's height from there down. */
interface UnderRow {
  element: HTMLElement;
  from: "start" | "end";
  height: number;
}

function heightFrom(scroller: HTMLElement, element: HTMLElement, from: UnderRow["from"]): number {
  return scroller.scrollHeight - element.offsetTop - (from === "end" ? element.offsetHeight : 0);
}

function underRow(scroller: HTMLElement, pressed: Element | null): UnderRow | null {
  if (!(pressed instanceof HTMLElement) || !scroller.contains(pressed)) return null;
  const next = pressed.nextElementSibling;
  const [element, from] = next instanceof HTMLElement ? ([next, "start"] as const) : ([pressed, "end"] as const);
  return { element, from, height: heightFrom(scroller, element, from) };
}

/** How much the list grew under the pressed row since the hold began. */
function streamedDuring(hold: DisclosureHold, scroller: HTMLElement | null): number {
  if (!scroller || hold.below === null || !scroller.contains(hold.below.element)) return hold.streamed;
  const { element, from, height } = hold.below;
  return hold.streamed + Math.max(0, heightFrom(scroller, element, from) - height);
}

/** A read-only surface's rewind: the drill-in dispatches no commands (§7.6). */
const NOOP_REVERT = (_input: { messageId: string; targetTurnCount: number }): void => {};
const NOOP_STRING = (): void => {};
/** No roster: one shared value, so a timeline given none never re-renders its spawn rows for it. */
const NO_ROSTER: NonNullable<ChatTimelineProps["roster"]> = [];

/**
 * The row context's plan reader for one thread: the host thread's
 * `readFullPlanMarkdown` (in the app, its thread store's). It is looked up at
 * call time, as `rememberScroll` does, because a card holds no session id,
 * and a drill-in reads through the parent's slice, whose items the plan
 * belongs to. With no such thread it answers as the context's own fallback
 * does: an intact plan as is, and only a cut one refused.
 */
function threadPlanReader(
  peekThread: ChatHost["peekThread"],
  sessionId: string
): AgentChatActions["readFullPlanMarkdown"] {
  return (plan) => {
    const thread = peekThread?.(sessionId);
    return thread ? thread.actions.readFullPlanMarkdown(plan) : readPlanWithoutStore(plan);
  };
}

/**
 * Decides, once per row id, whether that row animates in (`row-enter.ts`):
 * rows that arrive rise; a list's first rows — a thread's first snapshot,
 * another agent's drill-in — do not. `ready` primes the thread's own list on
 * an empty render too, so a brand-new thread's first message rises.
 */
function useRowEnterFlags(
  rows: readonly { id: string }[],
  listIdentity: string,
  ready: boolean
): (id: string) => boolean {
  const state = React.useRef<RowEnterState | null>(null);
  state.current = nextRowEnterState(state.current, rows, listIdentity, ready);
  return React.useCallback((id: string) => state.current !== null && rowEnters(state.current, id), []);
}

function usePrefersReducedMotion(): boolean {
  const [reduced, setReduced] = React.useState(false);
  React.useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const query = window.matchMedia("(prefers-reduced-motion: reduce)");
    setReduced(query.matches);
    const listener = (): void => setReduced(query.matches);
    query.addEventListener("change", listener);
    return () => query.removeEventListener("change", listener);
  }, []);
  return reduced;
}

export default ChatTimeline;
