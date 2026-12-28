/**
 * Agent chat — the timeline's projection: a thread's reducer state in, its
 * memoised layers and rows out. The app's thread store and the embed's thread
 * both build their rows here, so a thread reads the same in either.
 *
 * No React import, and nothing of the store.
 */

import {
  messageStreamingContext,
  repairsReEmittedAssistantCopies,
  type RuntimeSubagent
} from "@orquester/api/agent-chat";

import type { AgentChatTimelineRow, DisclosureState, QueuedComposerMessage } from "./contracts";
import {
  deriveTimelineEntriesFromItems,
  EMPTY_TIMELINE_PROJECTION,
  type ThreadTimelineProjection
} from "./entries.logic";
import {
  collectHistoryItems,
  EMPTY_HISTORY_ITEMS,
  EMPTY_HISTORY_ROWS,
  EMPTY_LIVE_SPLIT,
  hasSettledCompaction,
  mergeTimelineRows,
  projectHistoryRows,
  splitLiveItems,
  windowHasDropped,
  type HistoryItemsState,
  type HistoryRowsState,
  type LiveSplit
} from "./history.logic";
import type { AgentChatReducerState } from "./reducer.logic";
import { liveAgentTaskIds } from "./roster.logic";
import {
  computeStableRows,
  deriveTimelineRowsWithState,
  deriveUnsettledTurnId,
  EMPTY_STABLE_ROWS,
  type StableRowsState,
  type TimelineRowsProjection
} from "./rows.logic";
import { isCompactingThread } from "./status.logic";
import { disclosureSets } from "./timeline-position";

/** The projection's layers, each kept so the next one can take its fast path. */
export interface TimelineLayers {
  timeline: ThreadTimelineProjection;
  rowsProjection: TimelineRowsProjection | null;
  stableRows: StableRowsState;
  /**
   * Every loaded history page's items and the bridge as one list, memoised
   * by the `pages` and `bridge` arrays.
   */
  historyItems: HistoryItemsState;
  /**
   * The window's items split against the history: an item a page or the
   * bridge also holds renders at the HISTORY's position with the window's
   * content, and so does every window item before the window cut; all of
   * them leave the window's own rows. Untouched while nothing is loaded.
   */
  liveSplit: LiveSplit;
  /**
   * The layer-1 projection the window's ROWS are built from: `timeline`
   * itself while the window shares nothing with a page, else the same
   * projection over `liveSplit.rowItems`. Everything else the window derives
   * (the context meter, plans, the compaction phase, the queue's boundary)
   * still reads the whole `timeline`.
   */
  rowTimeline: ThreadTimelineProjection;
  /**
   * The loaded history's rows, projected together and memoised.
   * Kept beside the window's own layers rather than
   * inside them, so the window's streaming fast path is exactly what it is
   * without history.
   */
  historyRows: HistoryRowsState;
  /**
   * What `rows` was merged from. The merge is redone only when either side
   * moved, so an update that touches neither (a flag, a draft) never hands
   * the timeline a new array.
   */
  rowsSource: { history: HistoryRowsState; live: readonly AgentChatTimelineRow[] };
  /**
   * The three `Set`-valued row inputs, cached against the arrays they are
   * built from.
   *
   * `shallowEqualInput` compares them by **reference**, so rebuilding them on
   * every projection made the layer-2 fast path unreachable — a single
   * streamed token re-ran the whole grouping and folding pass and allocated a
   * new row array, on a provider that emits hundreds of delta frames per turn.
   * Recomputing only when the source identity moves is what
   * makes `replaceStreamingMessageRows` reachable at all.
   */
  derivedSets: {
    disclosures: DisclosureState;
    roster: readonly RuntimeSubagent[];
    expandedTurnIds: ReadonlySet<string>;
    expandedGroupIds: ReadonlySet<string>;
    liveAgentTaskIds: ReadonlySet<string>;
  } | null;
  /** The timeline's rows: loaded history merged above the window's own. */
  rows: AgentChatTimelineRow[];
  /** The provider is rewriting the conversation right now. */
  isCompacting: boolean;
  /** The thread's retained window has dropped rows ({@link windowHasDropped}). */
  retentionDropped: boolean;
}

export const EMPTY_TIMELINE_LAYERS: TimelineLayers = {
  timeline: EMPTY_TIMELINE_PROJECTION,
  rowsProjection: null,
  stableRows: EMPTY_STABLE_ROWS,
  historyItems: EMPTY_HISTORY_ITEMS,
  liveSplit: EMPTY_LIVE_SPLIT,
  rowTimeline: EMPTY_TIMELINE_PROJECTION,
  historyRows: EMPTY_HISTORY_ROWS,
  rowsSource: { history: EMPTY_HISTORY_ROWS, live: EMPTY_STABLE_ROWS.result },
  rows: [],
  isCompacting: false,
  retentionDropped: false,
  derivedSets: null
};

export interface ProjectTimelineOptions {
  /** The adapter's capability: whether "Rewind to here" can be offered. */
  supportsConversationRollback: boolean;
  /** Messages waiting behind the running turn, shown as ghost rows. */
  queuedMessages?: readonly QueuedComposerMessage[];
}

/** Project `reducer`'s thread over the `previous` layers; `previous` itself when nothing moved. */
export function projectTimeline(
  reducer: AgentChatReducerState,
  previous: TimelineLayers,
  options: ProjectTimelineOptions
): TimelineLayers {
  const slice = reducer.slice;
  // Only a Claude log can hold the re-emitted opening paragraphs older hosts
  // wrote (`reEmittedAssistantCopies`); nothing else is second-guessed, and
  // `repairsReEmittedAssistantCopies` decides it, for the MCP too. The window,
  // its row timeline and the history pages all ask the same way.
  const repair = repairsReEmittedAssistantCopies(slice.head?.adapter)
    ? ({ dropRepeatedAssistantMessages: true } as const)
    : undefined;
  const timeline = deriveTimelineEntriesFromItems(slice.entries, previous.timeline, repair);
  // Rebuilt only when their source arrays move — see `derivedSets`.
  const sets =
    previous.derivedSets &&
    previous.derivedSets.disclosures === slice.disclosures &&
    previous.derivedSets.roster === slice.roster
      ? previous.derivedSets
      : (() => {
          const fresh = disclosureSets(slice.disclosures);
          return {
            disclosures: slice.disclosures,
            roster: slice.roster,
            expandedTurnIds: fresh.expandedTurnIds,
            expandedGroupIds: fresh.expandedGroupIds,
            liveAgentTaskIds: liveAgentTaskIds(slice.roster) as ReadonlySet<string>
          };
        })();
  // An item a loaded history page or the bridge also holds renders at the
  // history's position, and so does every window
  // item before the window cut, so the window's rows are built from what the
  // window alone holds after it. With nothing loaded none of this runs: the
  // window's rows read `timeline` exactly as they always did.
  const historyItems = collectHistoryItems(
    previous.historyItems,
    slice.history.pages,
    slice.history.bridge
  );
  const liveSplit =
    historyItems.ids.size === 0
      ? EMPTY_LIVE_SPLIT
      : splitLiveItems(previous.liveSplit, slice.entries, historyItems, slice.history.windowCut);
  const rowTimeline =
    historyItems.ids.size === 0 || liveSplit.rowItems === slice.entries
      ? timeline
      : deriveTimelineEntriesFromItems(liveSplit.rowItems, previous.rowTimeline, repair);
  const runningTurnId = slice.head?.session.activeTurnId ?? null;
  // Whether a message can still be streaming: the rule, never the bare flag a
  // dead host or an unclosed agent left `true` for good. Memoised by the
  // roster and the session, so a streamed token keeps the rows' fast path.
  const messageStreaming = messageStreamingContext(slice);
  const latestTurn = slice.turns.at(-1) ?? null;
  const latestTurnSummary = latestTurn
    ? {
        turnId: latestTurn.turnId,
        state: latestTurn.state,
        startedAt: latestTurn.startedAt,
        completedAt: latestTurn.completedAt
      }
    : null;
  const isWorking =
    slice.sessionStatus === "running" ||
    slice.turnStatus === "running" ||
    slice.turnStatus === "pending";
  const activeTurnStartedAt = latestTurn?.startedAt ?? latestTurn?.requestedAt ?? null;
  const isCompacting = isCompactingThread({
    activities: timeline.activities,
    sessionStatus: slice.sessionStatus,
    turnStatus: slice.turnStatus
  });
  const retentionDropped = windowHasDropped(reducer.fold, slice.history);
  // The timeline's last prompt sits in the history — a running turn so long
  // its early rows went there — when the window's own rows hold none: the
  // turn's "Working…" header then follows that prompt up there.
  const activeTurnHeaderInHistory =
    historyItems.ids.size > 0 &&
    !liveSplit.rowsHavePrompt &&
    (historyItems.hasPrompt || liveSplit.sharedHavePrompt);
  // The loaded history pages and the bridge sit ABOVE the window:
  // projected together through the same row derivation,
  // and merged in with the window winning any id both project. With nothing
  // loaded both calls hand their input straight back. A running turn's rows
  // up there render live, exactly as the window renders that turn.
  const historyRows = projectHistoryRows(previous.historyRows, {
    history: historyItems,
    sharedLive: liveSplit.shared,
    expandedTurnIds: sets.expandedTurnIds,
    expandedWorkGroupIds: sets.expandedGroupIds,
    turns: slice.turns,
    supportsConversationRollback: options.supportsConversationRollback,
    // The window's OWN rows: a compaction marker the pages hold too is theirs
    // to gate, by position, like any other history row.
    liveCompacted: historyItems.ids.size > 0 && hasSettledCompaction(rowTimeline.workEntries),
    unsettledTurnId: deriveUnsettledTurnId(latestTurnSummary, runningTurnId),
    isWorking,
    isCompacting,
    activeTurnStartedAt,
    activeTurnHeaderHere: activeTurnHeaderInHistory,
    liveAgentTaskIds: sets.liveAgentTaskIds,
    messageStreaming,
    dropRepeatedAssistantMessages: repair !== undefined
  });
  const rowsProjection = deriveTimelineRowsWithState(
    {
      timelineEntries: rowTimeline.entries,
      latestTurn: latestTurnSummary,
      runningTurnId,
      expandedTurnIds: sets.expandedTurnIds,
      expandedWorkGroupIds: sets.expandedGroupIds,
      isWorking,
      isCompacting,
      activeTurnStartedAt,
      checkpoints: slice.checkpoints,
      // "Rewind to here" is numbered by turn order. The fold keeps this
      // array's identity across streamed tokens, so the fast path survives.
      turns: slice.turns,
      // The adapter capability, not "a head exists": stamping `revertTurnCount`
      // on a provider that cannot roll back leaves an affordance that only a
      // second gate in the view saves.
      supportsConversationRollback: options.supportsConversationRollback,
      liveAgentTaskIds: sets.liveAgentTaskIds,
      messageStreaming,
      ...(options.queuedMessages === undefined ? {} : { queuedMessages: options.queuedMessages }),
      // Split with the history above: where the running turn's header went,
      // and whether a live row up there already shows the turn working.
      activeTurnHeader: activeTurnHeaderInHistory ? "above" : "here",
      liveActivityAbove: historyRows.hasActivityRow
    },
    previous.rowsProjection
  );
  const stableRows = computeStableRows(rowsProjection.rows, previous.stableRows);
  const rowsSource =
    previous.rowsSource.history === historyRows && previous.rowsSource.live === stableRows.result
      ? previous.rowsSource
      : { history: historyRows, live: stableRows.result };
  const rows =
    rowsSource === previous.rowsSource ? previous.rows : mergeTimelineRows(historyRows, stableRows.result);
  if (
    timeline === previous.timeline &&
    rowsProjection === previous.rowsProjection &&
    stableRows === previous.stableRows &&
    historyItems === previous.historyItems &&
    liveSplit === previous.liveSplit &&
    rowTimeline === previous.rowTimeline &&
    historyRows === previous.historyRows &&
    rows === previous.rows &&
    isCompacting === previous.isCompacting &&
    retentionDropped === previous.retentionDropped &&
    sets === previous.derivedSets
  ) {
    return previous;
  }
  return {
    timeline,
    rowsProjection,
    stableRows,
    historyItems,
    liveSplit,
    rowTimeline,
    historyRows,
    rowsSource,
    rows,
    isCompacting,
    retentionDropped,
    derivedSets: sets
  };
}
