//! History pages: turns older than the retained window, planned over the index and folded from exactly the log bytes they span
//! (orchestrator.ts 6022–6318, 9922–10519).
use super::reads::{index_unavailable, slim_items_for_read};
use super::state::*;
use super::*;
use indexmap::IndexSet;
use orq_agent_host_1::agent_host::services::EventByteRange;
use orq_agent_host_index_1::agent_host::index::turn_reference::referenced_turn_id;
use orq_agent_host_index_1::agent_host::index::{ActivitySeqBeforeInput, IndexedItemPosition, IndexedTurn, SeqRange};
use orq_agent_host_orchestration_3::agent_host::orchestration::fold_ops::apply_events_chunked;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ACTIVITY_RETENTION_LIMIT, AGENT_ACTIVITY_RETENTION_LIMIT, AGENT_ACTIVITY_TOTAL_LIMIT, DomainEvent, DomainEventBody, HistoryCursor,
    THREAD_HISTORY_DEFAULT_TURNS, THREAD_HISTORY_MAX_TURNS, ThreadActivityItem, ThreadFoldState, ThreadHistoryPageBounds, ThreadHistoryTurn,
    ThreadMessageRole, create_empty_thread_state, decode_history_cursor, encode_history_cursor,
};
use rt::str16;
use serde_json::json;

/// Activities per history block, below the fold's 500-row window, so folding a block never evicts one of its rows.
pub(crate) const HISTORY_PAGE_ACTIVITIES: i64 = 400;

/// Where a history block ends: the first line it does not hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlockEnd {
    pub seq: i64,
    pub byte_offset: i64,
}

/// Where the retained window begins ([`window_boundary`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowBoundary {
    pub end: BlockEnd,
    /// Whether a cursor may name it. False past a revert ([`past_latest_revert`]): it may be the index's end, where no line is yet, and a line a cursor
    /// names that the index no longer positions ends a block before the cut. A client given no cursor asks without one, and the host places the boundary
    /// again.
    pub named: bool,
}

/// One planned history block ([`plan_history_block`]).
#[derive(Clone, Debug)]
pub(crate) struct HistoryBlock {
    pub from_byte: i64,
    pub to_byte: i64,
    /// The seq of the line at `from_byte`; 0 for a block from the log's first byte.
    pub start_seq: i64,
    /// The seq of the line at `to_byte`: the first line the block does not hold.
    pub end_seq: i64,
    /// The turns whose ranges meet the block, in ordinal order.
    pub turns: Vec<IndexedTurn>,
    /// What of the block lies before it is the thread's preamble, not a revert's cut ([`first_turn_seq_of`]).
    pub first_turn_seq: Option<i64>,
    pub before_cursor: Option<String>,
}

/// A history block's events, by what the block folds of them ([`history_block_events`]).
#[derive(Clone, Debug, Default)]
pub(crate) struct HistoryBlockEvents {
    /// Every event the block folds, in log order: `in_range` and the gap rows.
    pub events: Vec<Rc<DomainEvent>>,
    /// Only the events inside some turn's range or before the first turn.
    pub in_range: Vec<Rc<DomainEvent>>,
    /// Every activity a gap line writes, by id, with the seq of its newest gap line: what the page counts against its activities
    /// ([`indexed_activity_budget`]).
    pub gap_activities: IndexMap<String, i64>,
    /// Every message a gap line writes, by id. A page counts activities, never messages, so these only arm the lossless check: a page whose fold evicts a
    /// message beside them is served without its gap rows.
    pub gap_messages: IndexSet<String>,
    /// The kept turns the gap rows belong to.
    pub gap_turns: Vec<IndexedTurn>,
}

/// What decides which lines of a gap a block folds ([`history_block_events`]). Its reads are memoised per page ([`asked_once`]).
pub(crate) struct GapRules<'a> {
    /// The seq of the thread's latest `thread.reverted`; 0 for a thread never rewound.
    pub latest_revert_seq: i64,
    /// The index's turn by id.
    pub turn_of: Box<dyn Fn(&str) -> Option<IndexedTurn> + 'a>,
    /// The index's turn that names a message as its opening prompt.
    pub turn_of_prompt: Box<dyn Fn(&str) -> Option<IndexedTurn> + 'a>,
    /// Whether the thread still holds a user message: the revert rule the index applied to it, the fold's own (`ThreadIndex::keeps_user_message`).
    pub keeps_user_message: Box<dyn Fn(&str) -> bool + 'a>,
}

/// A `thread.reverted` a block holds: its seq and the started turns it kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RevertLine {
    pub seq: i64,
    pub turn_count: i64,
}

impl Core {
    /// A page never folds more rows than a lossless one: a block whose revert gaps hold rows the fold keeps is planned again with that many fewer of the
    /// index's activities, and served without them when folding them would evict a row.
    pub(crate) fn read_history(self: &Rc<Self>, thread_id: &str, query: ThreadHistoryQuery) -> Promise<Result<ThreadHistoryPage>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            core.require_head(&runtime)?;
            let Some(index) = core.index().filter(|index| index.available()) else {
                return Err(index_unavailable().into());
            };
            let seq = runtime.state.borrow().seq;
            let empty = ThreadHistoryPage {
                thread_id: thread_id.clone(),
                turns: Vec::new(),
                items: Vec::new(),
                checkpoints: Vec::new(),
                page: ThreadHistoryPageBounds::default(),
                seq,
            };
            let failures = index.read_failures();
            // A failed read, or an index closed meanwhile, answers like "nothing there": never a page.
            let assert_read = || {
                if index.available() && index.read_failures() == failures { Ok(()) } else { Err(index_unavailable()) }
            };
            let planned = core
                .history_block_end(&runtime, &index, &query)
                .and_then(|end| Some((end, plan_history_block(&*index, &thread_id, end, query.turns, HISTORY_PAGE_ACTIVITIES)?)));
            assert_read()?;
            let Some((end, plan)) = planned else { return Ok(empty) };
            let range = core.store.read_event_range(&thread_id, EventByteRange { from_byte: plan.from_byte, to_byte: plan.to_byte }).await?;
            if range.truncated {
                // Positions the log no longer honours: an index behind a rewritten log, or a line that does not decode. Refused rather than served with a
                // hole in it, or as an empty page, which reads as the end of the history; the catch-up re-derives the positions.
                core.logger.warn(
                    "agent-host: a history block does not read back whole",
                    Some(json!({ "threadId": thread_id, "fromByte": plan.from_byte, "toByte": plan.to_byte }).into()),
                );
                return Err(index_unavailable().into());
            }
            let rules = GapRules {
                latest_revert_seq: index.latest_revert_seq(&thread_id),
                turn_of: asked_once(|turn_id| index.turn_by_id(&thread_id, turn_id)),
                turn_of_prompt: asked_once(|message_id| index.turn_by_prompt(&thread_id, message_id)),
                keeps_user_message: asked_once(|message_id| index.keeps_user_message(&thread_id, message_id)),
            };
            let whole = history_block_events(&range.events, &plan.turns, plan.first_turn_seq, &rules);
            let mut narrowed: Option<(HistoryBlock, HistoryBlockEvents)> = None;
            if !whole.gap_activities.is_empty() {
                let count = indexed_activity_budget(&*index, &thread_id, end, &whole.gap_activities);
                let narrower =
                    if count < HISTORY_PAGE_ACTIVITIES { plan_history_block(&*index, &thread_id, end, query.turns, count) } else { None };
                // The same end, fewer activities: a tail of the block already read.
                if let Some(narrower) = narrower.filter(|narrower| narrower.from_byte > plan.from_byte) {
                    let tail: Vec<_> = range.events.iter().filter(|event| event.seq >= narrower.start_seq).cloned().collect();
                    let block = history_block_events(&tail, &narrower.turns, narrower.first_turn_seq, &rules);
                    narrowed = Some((narrower, block));
                }
            }
            let (mut served, block) = narrowed.as_ref().map_or((&plan, &whole), |(narrower, block)| (narrower, block));
            let mut state = apply_events_chunked(create_empty_thread_state(), &block.events).await;
            let mut gap_turns = block.gap_turns.as_slice();
            let evicted = state.evicted.as_ref();
            if (!block.gap_activities.is_empty() && evicted.is_some_and(|evicted| evicted.activities))
                || (!block.gap_messages.is_empty() && evicted.is_some_and(|evicted| evicted.messages))
            {
                core.logger.warn(
                    "agent-host: a history page cannot fold its gap rows whole; serving it without them",
                    Some(json!({ "threadId": thread_id, "gapRows": block.gap_activities.len() + block.gap_messages.len() }).into()),
                );
                served = &plan;
                gap_turns = &[];
                state = apply_events_chunked(create_empty_thread_state(), &whole.in_range).await;
            }
            let turns = with_gap_turns(served.turns.clone(), gap_turns);
            let page = ThreadHistoryPage {
                turns: turns.iter().map(|turn| history_turn_of(&*index, &thread_id, turn)).collect(),
                items: slim_items_for_read(&state.items),
                checkpoints: state.checkpoints.to_vec(),
                page: ThreadHistoryPageBounds {
                    before_cursor: served.before_cursor.clone(),
                    end_item_id: Some(core.row_at_seq(&thread_id, &index, served.end_seq).await?),
                },
                thread_id: thread_id.clone(),
                seq,
            };
            assert_read()?;
            Ok(page)
        })
    }

    /// The id of the row the log line at `seq` writes.
    pub(crate) async fn row_at_seq(self: &Rc<Self>, thread_id: &str, index: &Rc<dyn ThreadIndex>, seq: i64) -> Result<Option<String>> {
        let Some(position) = index.event_position_by_seq(thread_id, seq) else {
            return Ok(None);
        };
        let range = EventByteRange { from_byte: position.byte_offset, to_byte: position.byte_offset + position.byte_length };
        let line = self.store.read_event_range(thread_id, range).await?;
        let Some(event) = line.events.first().filter(|event| !line.truncated && event.seq == seq) else {
            return Ok(None);
        };
        Ok(match &event.body {
            DomainEventBody::ThreadActivityAppended(payload) => Some(payload.activity.id.clone()),
            DomainEventBody::ThreadMessageSent(payload) => Some(payload.message_id.clone()),
            _ => None,
        })
    }

    /// Where the asked block ends: its cursor's, else the window's boundary (at or above the client's `window_cut`), moved back past any message it would
    /// split. `None`: nothing older.
    pub(crate) fn history_block_end(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        index: &Rc<dyn ThreadIndex>,
        query: &ThreadHistoryQuery,
    ) -> Option<BlockEnd> {
        let (thread_id, index) = (runtime.id.as_str(), &**index);
        let end_of = |encoded: &Option<String>| {
            let encoded = encoded.as_deref().filter(|encoded| !encoded.is_empty())?;
            end_of_cursor(index, thread_id, &decode_history_cursor(encoded, thread_id)?)
        };
        // A malformed, foreign or no-longer-known cursor is a first-page request.
        let mut end = end_of(&query.before);
        if end.is_none() {
            end = window_boundary(&runtime.state.borrow(), index, thread_id).map(|boundary| boundary.end);
            // Never below the cut the client's window was bounded at: a page ending lower would leave the rows that snapshot left out above it unserved.
            // Only for a client that says so; any other asks for the block just below the window as the host holds it, as always.
            if let Some(cut) = end_of(&query.window_cut)
                && end.is_none_or(|end| cut.seq > end.seq)
            {
                end = Some(cut);
            }
        }
        let end = end?;
        // An end inside a streamed message moves to where the message began: the block above, or the window, holds it whole, so none of its chunks belong
        // here.
        let end_seq = outside_messages(index, thread_id, end.seq);
        if end_seq == end.seq {
            return Some(end);
        }
        let moved = index.event_position_by_seq(thread_id, end_seq)?;
        Some(BlockEnd { seq: end_seq, byte_offset: moved.byte_offset })
    }
}

/// The block of at most `count` activities and `turns` turns that ends at `end`; `None` when there is nothing below it.
pub(crate) fn plan_history_block(index: &dyn ThreadIndex, thread_id: &str, end: BlockEnd, turns: Option<i64>, count: i64) -> Option<HistoryBlock> {
    // The START: `count` activities back...
    let mut start_seq = index.activity_seq_before(thread_id, ActivitySeqBeforeInput { before_seq: end.seq, count })?;
    // ...but, as a soft cap, never before the start of the `turns`-th turn back, and never past the newest activity below the end: every block carries at
    // least one activity, or paging could stall.
    if turns.is_some()
        && let Some(cap) = cap_turn_of(index, thread_id, end.seq, clamp_history_turns(turns))
        && cap.first_seq > start_seq
    {
        let newest = index.activity_seq_before(thread_id, ActivitySeqBeforeInput { before_seq: end.seq, count: 1 });
        start_seq = newest.map_or(cap.first_seq, |newest| newest.min(cap.first_seq));
    }
    // ...and never inside a streamed message: the block takes it whole.
    start_seq = outside_messages(index, thread_id, start_seq);

    // Bytes. The oldest block reaches back to the log's first byte, so the first prompt and anything before the first activity are served too.
    let older = index.has_items_before(thread_id, start_seq);
    let from_byte = if older { index.event_position_by_seq(thread_id, start_seq)?.byte_offset } else { 0 };
    if end.byte_offset <= from_byte {
        return None;
    }

    let anchor = if older { anchor_turn_of(index, thread_id, start_seq) } else { None };
    let from_seq = if older { start_seq } else { 0 };
    let turns = index.turns_in_seq_range(thread_id, SeqRange { from_seq, to_seq: end.seq });
    Some(HistoryBlock {
        from_byte,
        to_byte: end.byte_offset,
        start_seq: from_seq,
        end_seq: end.seq,
        first_turn_seq: first_turn_seq_of(index, thread_id, &turns, from_seq, end.seq),
        turns,
        before_cursor: anchor.map(|anchor| encode_history_cursor(&block_cursor(thread_id, &anchor, start_seq))),
    })
}

/// An indexed turn as the page lists it.
pub(crate) fn history_turn_of(index: &dyn ThreadIndex, thread_id: &str, turn: &IndexedTurn) -> ThreadHistoryTurn {
    ThreadHistoryTurn {
        turn_id: turn.turn_id.clone(),
        ordinal: turn.ordinal,
        user_message_id: turn.user_message_id.clone(),
        requested_at: turn.requested_at.clone(),
        started_at: turn.started_at.clone(),
        completed_at: turn.completed_at.clone(),
        rewindable: index.rewindable(thread_id, turn),
    }
}

/// The activity the retained window begins at, where the history below it starts, as the index positions it; `None` when the index knows none.
///
/// Not simply the oldest activity the fold holds: retention keeps a few rows out of age order and evicts per class (the parent timeline's 500 rows, each
/// agent's own 200, 2 000 across agents). So each FULL class's window is found where retention would find it (its last `limit` rows) and the boundary is
/// the newest of their first rows: everything evicted lies below it. Only once the fold has evicted an activity at all (`state.evicted`); with nothing
/// evicted, the oldest activity the index knows is the boundary. A class may hold up to its slack past its limit, so the first page may repeat a few of
/// the window's oldest rows, which the client renders once.
///
/// A rewind breaks both rules, so once a thread has been rewound and retention has dropped an activity, the boundary never lies before the first line past
/// the latest revert ([`past_latest_revert`]).
pub(crate) fn window_boundary(state: &ThreadFoldState, index: &dyn ThreadIndex, thread_id: &str) -> Option<WindowBoundary> {
    let evicted = state.evicted.as_ref().is_some_and(|evicted| evicted.activities);
    let mut windows: Vec<Vec<&Rc<ThreadActivityItem>>> = Vec::new();
    if evicted {
        let mut parent_rows = Vec::new();
        let mut agent_rows = Vec::new();
        let mut rows_by_agent: IndexMap<&str, Vec<&Rc<ThreadActivityItem>>> = IndexMap::new();
        for activity in state.activities.iter() {
            let Some(owner) = activity.agent_id.as_deref().filter(|owner| !owner.is_empty()) else {
                parent_rows.push(activity);
                continue;
            };
            agent_rows.push(activity);
            rows_by_agent.entry(owner).or_default().push(activity);
        }
        let mut add_window = |mut rows: Vec<_>, limit: usize| {
            if rows.len() >= limit {
                windows.push(rows.split_off(rows.len() - limit));
            }
        };
        add_window(parent_rows, ACTIVITY_RETENTION_LIMIT);
        for rows in rows_by_agent.into_values() {
            add_window(rows, AGENT_ACTIVITY_RETENTION_LIMIT);
        }
        // The ceiling across every agent keeps the newest rows by time, compared as plain strings, exactly as the fold's trim orders them.
        agent_rows.sort_by(|left, right| str16::compare(&left.created_at, &right.created_at));
        add_window(agent_rows, AGENT_ACTIVITY_TOTAL_LIMIT);
    }

    let position_of = |activity: &Rc<ThreadActivityItem>| index.item_position(thread_id, &activity.id);
    let boundary = if windows.is_empty() {
        state.activities.iter().find_map(position_of)
    } else {
        let mut newest: Option<IndexedItemPosition> = None;
        for window in windows {
            if let Some(position) = window.into_iter().find_map(position_of)
                && newest.is_none_or(|newest| position.seq > newest.seq)
            {
                newest = Some(position);
            }
        }
        newest
    };
    let named = boundary.map(|at| WindowBoundary { end: BlockEnd { seq: at.seq, byte_offset: at.byte_offset }, named: true });
    if !evicted {
        return named;
    }
    match past_latest_revert(index, thread_id) {
        Some(end) if named.is_none_or(|named| end.seq > named.end.seq) => Some(WindowBoundary { end, named: false }),
        _ => named,
    }
}

/// Where a page may end just past the thread's latest revert: the first line after it the index positions, else the end of what the index holds, where no
/// line is yet. `None` for a thread never rewound.
pub(crate) fn past_latest_revert(index: &dyn ThreadIndex, thread_id: &str) -> Option<BlockEnd> {
    let revert_seq = index.latest_revert_seq(thread_id);
    if revert_seq <= 0 {
        return None;
    }
    if let Some(next) = index.first_boundary_after(thread_id, revert_seq) {
        return Some(BlockEnd { seq: next.seq, byte_offset: next.byte_offset });
    }
    let cursor = index.cursor(thread_id).filter(|cursor| cursor.last_seq >= revert_seq)?;
    Some(BlockEnd { seq: cursor.last_seq + 1, byte_offset: cursor.last_byte })
}

/// Where the thread's turns begin in the LOG, as far as a block of `[start_seq, end_seq)` holding `turns` can tell: the start of a turn that began by
/// `start_seq`, else of the block's own earliest, else the block's end. Ordinal 1 is not it: a resumed thread's first live turn is numbered before the
/// turns its history replayed, and lies after them. `None` for a thread with no turn.
fn first_turn_seq_of(index: &dyn ThreadIndex, thread_id: &str, turns: &[IndexedTurn], start_seq: i64, end_seq: i64) -> Option<i64> {
    index.turn_by_ordinal(thread_id, 1)?;
    let begun = index.turn_of_seq(thread_id, start_seq);
    Some(begun.map_or_else(|| turns.iter().map(|turn| turn.first_seq).fold(end_seq, i64::min), |turn| turn.first_seq))
}

/// The turn a block boundary is named after in a cursor: the one whose range holds `seq`, or the first turn for a row older than every turn.
pub(crate) fn anchor_turn_of(index: &dyn ThreadIndex, thread_id: &str, seq: i64) -> Option<IndexedTurn> {
    index.turn_of_seq(thread_id, seq).or_else(|| index.turn_by_ordinal(thread_id, 1))
}

/// Where a block that leaves a turn whole above it ends: the turn's first line a boundary may sit on, moved back past any message a boundary there would
/// split. `None` when the index cannot place it.
pub(crate) fn turn_cut_of(index: &dyn ThreadIndex, thread_id: &str, turn_id: &str) -> Option<BlockEnd> {
    let turn = index.turn_by_id(thread_id, turn_id)?;
    let first =
        index.event_position_by_seq(thread_id, turn.first_seq).or_else(|| index.first_boundary_after(thread_id, turn.first_seq))?;
    let seq = outside_messages(index, thread_id, first.seq);
    let position = if seq == first.seq { first } else { index.event_position_by_seq(thread_id, seq)? };
    Some(BlockEnd { seq, byte_offset: position.byte_offset })
}

/// The cursor of the block that ends just below the activity line at `seq`.
pub(crate) fn block_cursor(thread_id: &str, turn: &IndexedTurn, seq: i64) -> HistoryCursor {
    HistoryCursor {
        thread_id: thread_id.to_owned(),
        before_anchor_at: turn.requested_at.clone(),
        before_turn_id: turn.turn_id.clone(),
        before_seq: Some(seq),
    }
}

/// Where a cursor's block ends: just below the line it names, or at the start of the turn it names. `None` when the cursor names nothing the index still
/// knows: a first-page request, then. A `before_seq` whose activity was rewritten ends just past the activity below it: never an activity unserved, and
/// never a row twice.
pub(crate) fn end_of_cursor(index: &dyn ThreadIndex, thread_id: &str, cursor: &HistoryCursor) -> Option<BlockEnd> {
    if let Some(before_seq) = cursor.before_seq {
        if let Some(position) = index.event_position_by_seq(thread_id, before_seq) {
            return Some(BlockEnd { seq: position.seq, byte_offset: position.byte_offset });
        }
        let below = index.activity_seq_before(thread_id, ActivitySeqBeforeInput { before_seq, count: 1 });
        let below_at = below.and_then(|below| index.item_position_by_seq(thread_id, below));
        // Nothing below it at all: the block is empty, not the first page again.
        return Some(BlockEnd { seq: before_seq, byte_offset: below_at.map_or(0, |at| at.byte_offset + at.byte_length) });
    }
    let turn = index.turn_by_id(thread_id, &cursor.before_turn_id)?;
    Some(BlockEnd { seq: turn.first_seq, byte_offset: turn.first_byte })
}

/// `seq`, moved back past every streamed message it would split: a message whose first chunk lies below `seq` and whose later chunks do not.
pub(crate) fn outside_messages(index: &dyn ThreadIndex, thread_id: &str, seq: i64) -> i64 {
    // Moving to such a message's first chunk may land inside an older one, so it repeats: bounded, since each step only moves back.
    let mut bound = seq;
    for _ in 0..8 {
        let spanning = index.messages_spanning(thread_id, bound);
        match spanning.iter().map(|message| message.first_seq).min() {
            Some(earliest) if earliest < bound => bound = earliest,
            _ => return bound,
        }
    }
    bound
}

/// The `turns` soft cap: the turn a block ending at `end_seq` may reach back to, counting the end's own turn when the end falls inside it. `None` when the
/// thread has fewer turns than that.
pub(crate) fn cap_turn_of(index: &dyn ThreadIndex, thread_id: &str, end_seq: i64, turns: i64) -> Option<IndexedTurn> {
    let end_turn = index.turn_of_seq(thread_id, end_seq)?;
    let ordinal = end_turn.ordinal - turns + i64::from(end_seq > end_turn.first_seq);
    if ordinal >= 1 { index.turn_by_ordinal(thread_id, ordinal) } else { None }
}

/// What a history block folds. The index's turn ranges tile the log except where a revert removed turns. Every event inside some turn's range, or before
/// the first turn, is folded, but a row before it naming a turn a revert removed; out of a gap, exactly the rows the fold keeps ([`kept_out_of_gap`]). A turn-less user message written before the latest
/// revert is judged by that revert's own rule wherever it lies ([`dropped_by_revert`]). A line lies in exactly one block, so each gap row is on one page.
/// `turns` are the block's own, in any order: ordinals are not log order in a resumed thread, whose first live turn precedes the replayed ones.
pub(crate) fn history_block_events(
    events: &[Rc<DomainEvent>],
    turns: &[IndexedTurn],
    first_turn_seq: Option<i64>,
    rules: &GapRules<'_>,
) -> HistoryBlockEvents {
    let Some(first_turn_seq) = first_turn_seq else {
        // No started turn at all: a legacy log, numbered by checkpoints. The block folds its reverts itself, and the index judged no user message of it.
        return HistoryBlockEvents { events: events.to_vec(), in_range: events.to_vec(), ..Default::default() };
    };
    // A turnless capture is judged by the reverts after it, which the block holds whole when it holds the latest.
    let mut reverts = Vec::new();
    for event in events {
        if let DomainEventBody::ThreadReverted(payload) = &event.body {
            reverts.push(RevertLine { seq: event.seq, turn_count: payload.turn_count });
        }
    }
    let holds_latest = reverts.iter().any(|revert| revert.seq == rules.latest_revert_seq);
    let after = |seq: i64| reverts.iter().filter(|revert| revert.seq > seq).copied().collect::<Vec<_>>();
    let reverts_after: Option<&dyn Fn(i64) -> Vec<RevertLine>> = if holds_latest { Some(&after) } else { None };
    let mut block = HistoryBlockEvents::default();
    let mut gap_turns: IndexMap<String, IndexedTurn> = IndexMap::new();
    let mut turns: Vec<&IndexedTurn> = turns.iter().collect();
    turns.sort_by_key(|turn| turn.first_seq);
    let mut turns = turns.into_iter().peekable();
    for event in events {
        if dropped_by_revert(event, rules) {
            continue;
        }
        let mut inside = event.seq < first_turn_seq;
        // A resumed thread's kept turns can all begin after the replayed ones a revert removed.
        if inside
            && event.seq < rules.latest_revert_seq
            && referenced_turn_id(event).is_some_and(|turn_id| (rules.turn_of)(turn_id).is_none())
        {
            continue;
        }
        if !inside {
            while turns.next_if(|turn| event.seq > turn.last_seq).is_some() {}
            inside = turns.peek().is_some_and(|turn| event.seq >= turn.first_seq);
        }
        if inside {
            block.events.push(event.clone());
            block.in_range.push(event.clone());
            continue;
        }
        let Some(kept) = kept_out_of_gap(event, rules, reverts_after) else {
            continue;
        };
        block.events.push(event.clone());
        if let Some(turn) = kept {
            gap_turns.insert(turn.turn_id.clone(), turn);
        }
        match &event.body {
            DomainEventBody::ThreadActivityAppended(payload) => {
                block.gap_activities.insert(payload.activity.id.clone(), event.seq);
            }
            DomainEventBody::ThreadMessageSent(payload) => {
                block.gap_messages.insert(payload.message_id.clone());
            }
            _ => {}
        }
    }
    block.gap_turns = gap_turns.into_values().collect();
    block
}

/// A turn-less user message written before the latest revert that the thread no longer holds.
pub(crate) fn dropped_by_revert(event: &DomainEvent, rules: &GapRules<'_>) -> bool {
    // Never a line written after the latest revert, which no revert has judged, nor a message naming a turn, which follows its turn.
    let DomainEventBody::ThreadMessageSent(payload) = &event.body else {
        return false;
    };
    payload.role == ThreadMessageRole::User
        && event.seq < rules.latest_revert_seq
        && referenced_turn_id(event).is_none()
        && !(rules.keeps_user_message)(&payload.message_id)
}

/// Whether the fold keeps a gap line (`Some`) and the kept turn it belongs to, if it names one. Exactly the fold's revert arms, as every revert after the
/// line applies them. `reverts_after`: the reverts the block holds after a seq, when it holds them.
pub(crate) fn kept_out_of_gap(
    event: &DomainEvent,
    rules: &GapRules<'_>,
    reverts_after: Option<&dyn Fn(i64) -> Vec<RevertLine>>,
) -> Option<Option<IndexedTurn>> {
    // Anything but a row (a session change, a turn request, the revert) is never kept.
    let message = match &event.body {
        DomainEventBody::ThreadMessageSent(payload) => Some(payload),
        DomainEventBody::ThreadActivityAppended(_) | DomainEventBody::ThreadTurnDiffCompleted(_) => None,
        _ => return None,
    };
    let turn_id = referenced_turn_id(event);
    // A turn the index has that began after the line is an id minted again, and the row was another turn's.
    let owner = turn_id.and_then(|turn_id| (rules.turn_of)(turn_id)).filter(|named| named.first_seq < event.seq);
    let prompt = message.filter(|_| turn_id.is_none()).and_then(|message| (rules.turn_of_prompt)(&message.message_id));
    // Written after the latest revert: no revert has judged it, and the fold keeps it whatever it names.
    if event.seq > rules.latest_revert_seq {
        return Some(owner.or(prompt));
    }
    // A row naming a turn is kept while the turn is.
    if turn_id.is_some() {
        return owner.map(Some);
    }
    match &event.body {
        // Every revert keeps a turnless activity.
        DomainEventBody::ThreadActivityAppended(_) => Some(None),
        // A turnless user message still here was kept by every revert since (`dropped_by_revert` let through only those); any other turnless message is
        // none of the parent's prompts, and the fold keeps it only by a fallback count over the whole thread no block can replay.
        DomainEventBody::ThreadMessageSent(payload) => (payload.role == ThreadMessageRole::User).then_some(prompt),
        // A turnless checkpoint: while its count is within every later revert's, known only when the block holds them.
        DomainEventBody::ThreadTurnDiffCompleted(payload) => {
            let later = reverts_after?(event.seq);
            later.iter().all(|revert| payload.turn_count <= revert.turn_count).then_some(None)
        }
        _ => None,
    }
}

/// `read`, asked once per key for one page: a turn's rows name its id, and a streamed message's chunks its message id, line after line.
pub(crate) fn asked_once<'a, T: Clone + 'a>(read: impl Fn(&str) -> T + 'a) -> Box<dyn Fn(&str) -> T + 'a> {
    let known: RefCell<IndexMap<String, T>> = RefCell::default();
    Box::new(move |key| {
        if let Some(value) = known.borrow().get(key) {
            return value.clone();
        }
        let value = read(key);
        known.borrow_mut().insert(key.to_owned(), value.clone());
        value
    })
}

/// How many of the index's own activities a page may still plan once the `late` rows of its gaps are counted against [`HISTORY_PAGE_ACTIVITIES`].
pub(crate) fn indexed_activity_budget(index: &dyn ThreadIndex, thread_id: &str, end: BlockEnd, late: &IndexMap<String, i64>) -> i64 {
    // A gap row counts where its newest gap line lies, unless that line is the one the index positions it at: the index counts that row already.
    let positioned_at = |activity_id: &str| index.item_position(thread_id, activity_id).map(|position| position.seq);
    let late_seqs: Vec<i64> = late.iter().filter(|(id, seq)| positioned_at(id) != Some(**seq)).map(|(_, seq)| *seq).collect();
    if late_seqs.is_empty() {
        return HISTORY_PAGE_ACTIVITIES;
    }
    let late_from = |start: i64| {
        let counted = if index.has_items_before(thread_id, start) {
            late_seqs.iter().filter(|seq| **seq >= start).count()
        } else {
            late_seqs.len()
        };
        counted as i64
    };
    // At least 1, so paging always moves.
    let (mut budget, mut low, mut high) = (1, 1, HISTORY_PAGE_ACTIVITIES);
    // Moving the start back never drops a late row: `count + late_from` only grows with `count`, so the largest count that fits is found by halving.
    while low <= high {
        let count = (low + high) / 2;
        let start = index.activity_seq_before(thread_id, ActivitySeqBeforeInput { before_seq: end.seq, count });
        if start.is_some_and(|start| count + late_from(start) <= HISTORY_PAGE_ACTIVITIES) {
            budget = count;
            low = count + 1;
        } else {
            high = count - 1;
        }
    }
    budget
}

/// The page's turns, plus the newest kept turn its gap rows belong to when it lists no later one.
pub(crate) fn with_gap_turns(turns: Vec<IndexedTurn>, gap: &[IndexedTurn]) -> Vec<IndexedTurn> {
    let mut newest: Option<&IndexedTurn> = None;
    for turn in gap {
        if newest.is_none_or(|newest| turn.ordinal > newest.ordinal) {
            newest = Some(turn);
        }
    }
    let mut turns = turns;
    if let Some(newest) = newest
        && !turns.iter().any(|turn| turn.ordinal >= newest.ordinal)
    {
        turns.push(newest.clone());
        turns.sort_by_key(|turn| turn.ordinal);
    }
    turns
}

/// Turns per page, clamped to `[1, THREAD_HISTORY_MAX_TURNS]`.
pub(crate) fn clamp_history_turns(turns: Option<i64>) -> i64 {
    turns.map_or(THREAD_HISTORY_DEFAULT_TURNS, |turns| turns.clamp(1, THREAD_HISTORY_MAX_TURNS))
}
