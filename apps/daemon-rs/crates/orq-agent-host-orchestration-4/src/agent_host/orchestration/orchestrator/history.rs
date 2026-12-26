//! History pages (design 2026-09-23, C): turns older than the retained window, planned over the index and folded from exactly the log bytes they span
//! (orchestrator.ts 6022–6318, 9922–10519).
use super::state::*;
use super::*;
use indexmap::IndexSet;
use orq_agent_host_index_1::agent_host::index::IndexedTurn;
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, HistoryCursor, ThreadFoldState, ThreadHistoryTurn};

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
    /// The first turn's opening seq: what lies before it is the thread's preamble, not a revert's cut.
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
        todo!()
    }

    /// The id of the row the log line at `seq` writes.
    pub(crate) async fn row_at_seq(self: &Rc<Self>, thread_id: &str, index: &Rc<dyn ThreadIndex>, seq: i64) -> Result<Option<String>> {
        todo!()
    }

    /// Where the asked block ends: its cursor's, else the window's boundary (at or above the client's `window_cut`), moved back past any message it would
    /// split. `None`: nothing older.
    pub(crate) fn history_block_end(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        index: &Rc<dyn ThreadIndex>,
        query: &ThreadHistoryQuery,
    ) -> Option<BlockEnd> {
        todo!()
    }
}

/// The block of at most `count` activities and `turns` turns that ends at `end`; `None` when there is nothing below it.
pub(crate) fn plan_history_block(index: &dyn ThreadIndex, thread_id: &str, end: BlockEnd, turns: Option<i64>, count: i64) -> Option<HistoryBlock> {
    todo!()
}

/// An indexed turn as the page lists it.
pub(crate) fn history_turn_of(index: &dyn ThreadIndex, thread_id: &str, turn: &IndexedTurn) -> ThreadHistoryTurn {
    todo!()
}

/// The activity the retained window begins at, where the history below it starts, as the index positions it; `None` when the index knows none.
///
/// Not simply the oldest activity the fold holds: retention keeps a few rows out of age order and evicts per class (the parent timeline's 500 rows, each
/// agent's own 200, 2 000 across agents). So each FULL class's window is found where retention would find it (its last `limit` rows) and the boundary is
/// the newest of their first rows: everything evicted lies below it. Only once the fold has evicted an activity at all (`state.evicted`); with nothing
/// evicted, the oldest activity the index knows is the boundary.
///
/// A rewind breaks both rules, so once a thread has been rewound and retention has dropped an activity, the boundary never lies before the first line past
/// the latest revert ([`past_latest_revert`]).
pub(crate) fn window_boundary(state: &ThreadFoldState, index: &dyn ThreadIndex, thread_id: &str) -> Option<WindowBoundary> {
    todo!()
}

/// Where a page may end just past the thread's latest revert: the first line after it the index positions, else the end of what the index holds, where no
/// line is yet. `None` for a thread never rewound.
pub(crate) fn past_latest_revert(index: &dyn ThreadIndex, thread_id: &str) -> Option<BlockEnd> {
    todo!()
}

/// The turn a block boundary is named after in a cursor: the one whose range holds `seq`, or the first turn for a row older than every turn.
pub(crate) fn anchor_turn_of(index: &dyn ThreadIndex, thread_id: &str, seq: i64) -> Option<IndexedTurn> {
    todo!()
}

/// Where a block that leaves a turn whole above it ends: the turn's first line a boundary may sit on, moved back past any message a boundary there would
/// split. `None` when the index cannot place it.
pub(crate) fn turn_cut_of(index: &dyn ThreadIndex, thread_id: &str, turn_id: &str) -> Option<BlockEnd> {
    todo!()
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
    todo!()
}

/// `seq`, moved back past every streamed message it would split: a message whose first chunk lies below `seq` and whose later chunks do not.
pub(crate) fn outside_messages(index: &dyn ThreadIndex, thread_id: &str, seq: i64) -> i64 {
    todo!()
}

/// The `turns` soft cap: the turn a block ending at `end_seq` may reach back to, counting the end's own turn when the end falls inside it. `None` when the
/// thread has fewer turns than that.
pub(crate) fn cap_turn_of(index: &dyn ThreadIndex, thread_id: &str, end_seq: i64, turns: i64) -> Option<IndexedTurn> {
    todo!()
}

/// What a history block folds. The index's turn ranges tile the log except where a revert removed turns. Every event inside some turn's range, or before
/// the first turn, is folded; out of a gap, exactly the rows the fold keeps ([`kept_out_of_gap`]). A turn-less user message written before the latest
/// revert is judged by that revert's own rule wherever it lies ([`dropped_by_revert`]). A line lies in exactly one block, so each gap row is on one page.
/// `turns` are the block's own, in ordinal order.
pub(crate) fn history_block_events(
    events: &[Rc<DomainEvent>],
    turns: &[IndexedTurn],
    first_turn_seq: Option<i64>,
    rules: &GapRules<'_>,
) -> HistoryBlockEvents {
    todo!()
}

/// A turn-less user message written before the latest revert that the thread no longer holds.
pub(crate) fn dropped_by_revert(event: &DomainEvent, rules: &GapRules<'_>) -> bool {
    todo!()
}

/// Whether the fold keeps a gap line (`Some`) and the kept turn it belongs to, if it names one. Exactly the fold's revert arms, as every revert after the
/// line applies them. `reverts_after`: the reverts the block holds after a seq, when it holds them.
pub(crate) fn kept_out_of_gap(
    event: &DomainEvent,
    rules: &GapRules<'_>,
    reverts_after: Option<&dyn Fn(i64) -> Vec<RevertLine>>,
) -> Option<Option<IndexedTurn>> {
    todo!()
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
    todo!()
}

/// The page's turns, plus the newest kept turn its gap rows belong to when it lists no later one.
pub(crate) fn with_gap_turns(turns: Vec<IndexedTurn>, gap: &[IndexedTurn]) -> Vec<IndexedTurn> {
    todo!()
}

/// Turns per page, clamped to `[1, THREAD_HISTORY_MAX_TURNS]`.
pub(crate) fn clamp_history_turns(turns: Option<i64>) -> i64 {
    todo!()
}
