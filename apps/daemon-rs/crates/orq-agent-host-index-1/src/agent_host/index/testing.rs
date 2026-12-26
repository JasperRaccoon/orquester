//! Port of apps/daemon/src/agent-host/index/testing.ts
//!
//! Test scaffolding for the thread index: an in-memory `events.ndjson` whose positions are the real byte positions of the JSON lines
//! (multi-byte text included), a `read_events_from` with the store's mismatch semantics, and a few event builders. Not used by production
//! code. [`OverriddenThreadIndex`] is what TS spells `{ ...index, coverage }`, `index.observe = …` or a `Proxy`.
use super::{
    ActivitySeqBeforeInput, CatchUpInput, CatchUpSweep, IndexCoverage, IndexCursor, IndexedItemPosition, IndexedPromptLookup, IndexedPromptsPage,
    IndexedTurn, LatestSeqs, LatestSeqsQuery, ObserveInput, PromptsInput, ReadEventsFrom, SearchInput, SeqRange, SpanningMessage, ThreadIndex,
    TurnsBeforeInput,
};
use orq_agent_host_1::agent_host::services::{EventCursor, EventPosition, EventsFromResult};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, LogDetail};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CompactionMarkerState, DomainEvent, DomainEventBody, ThreadMessageRole, ThreadSearchHit, ThreadSessionStatus,
};
use rt::{Promise, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// An event before the log stamps it.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    /// `type` and `payload`.
    pub body: DomainEventBody,
    /// `None`: a clock that ticks one second per event.
    pub occurred_at: Option<String>,
}
impl Draft {
    /// `{ type, payload }`.
    pub fn new(payload: impl Into<DomainEventBody>) -> Self {
        Self {
            body: payload.into(),
            occurred_at: None,
        }
    }
}

/// 2026-01-01T00:00:00.000Z plus that many seconds, as ISO.
pub fn stamp_at(seconds: i64) -> String {
    todo!()
}

/// What [`TestLog::append`] and [`TestLog::all`] answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppendedBatch {
    pub events: Vec<Rc<DomainEvent>>,
    pub positions: Vec<EventPosition>,
}

struct LogLine {
    event: Rc<DomainEvent>,
    position: EventPosition,
}

/// One thread's in-memory log.
pub struct TestLog {
    pub thread_id: String,
    lines: RefCell<Vec<LogLine>>,
    bytes: Cell<i64>,
    seq: Cell<i64>,
}
impl TestLog {
    /// An empty log of `thread_id` (TS's default: [`TestLog::default`]).
    pub fn new(thread_id: &str) -> Self {
        Self {
            thread_id: thread_id.to_owned(),
            lines: RefCell::default(),
            bytes: Cell::new(0),
            seq: Cell::new(0),
        }
    }
    pub fn last_seq(&self) -> i64 {
        self.seq.get()
    }
    pub fn size(&self) -> i64 {
        self.bytes.get()
    }
    /// Stamps and appends the drafts, one line each.
    pub fn append(&self, drafts: impl IntoIterator<Item = Draft>) -> AppendedBatch {
        todo!()
    }
    /// The line holding `seq`; panics when there is none.
    pub fn at(&self, seq: i64) -> EventPosition {
        todo!()
    }
    /// Where the line after `seq` starts.
    pub fn end_of(&self, seq: i64) -> i64 {
        let position = self.at(seq);
        position.byte_offset + position.byte_length
    }
    /// The events a history page reads: every line inside `[from_byte, to_byte)`.
    pub fn slice(&self, from_byte: i64, to_byte: i64) -> Vec<Rc<DomainEvent>> {
        todo!()
    }
    pub fn all(&self) -> AppendedBatch {
        todo!()
    }
    /// The store's `read_events_from`, over this log.
    pub fn read_events_from(&self, input: EventCursor) -> EventsFromResult {
        todo!()
    }
    /// [`Self::read_events_from`] as a catch-up takes it.
    pub fn reader(self: &Rc<Self>) -> ReadEventsFrom {
        let log = self.clone();
        Rc::new(move |cursor| {
            let log = log.clone();
            Box::pin(async move { Ok(log.read_events_from(cursor)) })
        })
    }
}
impl Default for TestLog {
    fn default() -> Self {
        Self::new("thread-1")
    }
}

// Builders

/// `thread.created` of a Claude thread `New thread` in `/w/p`.
pub fn created() -> Draft {
    created_in("/w/p", "New thread")
}

/// `created(project_path, title)`.
pub fn created_in(project_path: &str, title: &str) -> Draft {
    todo!()
}

/// A whole user message.
pub fn user_message(message_id: &str, text: &str, turn_id: Option<&str>) -> Draft {
    user_message_of(message_id, text, turn_id, None)
}

/// [`user_message`] with the owning subagent, stamped on the message as ingestion stamps one.
pub fn user_message_of(message_id: &str, text: &str, turn_id: Option<&str>, agent_id: Option<&str>) -> Draft {
    todo!()
}

/// One streamed chunk; TS's default role is `assistant`.
pub fn delta(message_id: &str, text: &str, turn_id: Option<&str>, role: ThreadMessageRole) -> Draft {
    todo!()
}

/// A message's final line; TS's defaults are no text and `assistant`.
pub fn done(message_id: &str, turn_id: Option<&str>, text: &str, role: ThreadMessageRole) -> Draft {
    todo!()
}

/// `thread.turn-start-requested`.
pub fn turn_start(message_id: &str, turn_id: Option<&str>) -> Draft {
    todo!()
}

/// A turn replayed from the provider's transcript: minted at its END, already settled.
pub fn replayed_turn(message_id: &str, turn_id: &str, completed_at: &str) -> Draft {
    todo!()
}

/// `thread.session-set`; `settles` is the turn it ends.
pub fn session(status: ThreadSessionStatus, active_turn_id: Option<&str>, settles: Option<&str>) -> Draft {
    todo!()
}

/// What [`activity`] may set.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ActivityInput {
    /// `None`: the activity's kind.
    pub summary: Option<String>,
    /// `None`: `{}`.
    pub payload: Option<Value>,
    pub turn_id: Option<String>,
    /// `None`: `stamp_at(0)`.
    pub created_at: Option<String>,
    /// The owning subagent, stamped on the row itself.
    pub agent_id: Option<String>,
}

/// `thread.activity-appended`.
pub fn activity(id: &str, activity_kind: &str, input: ActivityInput) -> Draft {
    todo!()
}

/// A `context-compaction` row; TS's default state is `compacted`.
pub fn compaction(id: &str, turn_id: Option<&str>, state: CompactionMarkerState) -> Draft {
    todo!()
}

/// The settled marker as an older log spelled it: `thread.state.changed {state: "compacted"}`.
pub fn legacy_compaction(id: &str, turn_id: Option<&str>) -> Draft {
    todo!()
}

/// Where [`subagent_compaction`] names its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionOwnerOn {
    Row,
    Payload,
}

/// A subagent's own settled compaction, named on the row or on its payload.
pub fn subagent_compaction(id: &str, turn_id: Option<&str>, agent_id: &str, on: CompactionOwnerOn) -> Draft {
    todo!()
}

/// `thread.turn-diff-completed`.
pub fn checkpoint(turn_id: &str, turn_count: i64) -> Draft {
    todo!()
}

/// `thread.reverted`.
pub fn reverted(turn_count: i64) -> Draft {
    todo!()
}

/// `thread.deleted`.
pub fn deleted() -> Draft {
    todo!()
}

/// What [`live_turn`] writes: `u<n>`, `a<n>`, `t<n>`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveTurnInput {
    pub n: i64,
    pub prompt: String,
    /// The answer's two chunks.
    pub answer: Option<[String; 2]>,
    /// Between the answer and its final line.
    pub extra: Vec<Draft>,
    /// `Some(false)`: no turn-end checkpoint.
    pub checkpoint: Option<bool>,
}

/// One complete live turn as the orchestrator and ingestion write it: the prompt and its turn row in one append, the provider's turn id
/// adopted by `running`, an answer streamed in two chunks, the settle, and the turn-end checkpoint the capture appends after it.
pub fn live_turn(input: LiveTurnInput) -> Vec<Draft> {
    todo!()
}

// Logger

struct TestLogger;
impl AdapterLogger for TestLogger {
    fn debug(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn info(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn warn(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn error(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
}

/// A logger that says nothing.
pub fn test_logger() -> Rc<dyn AdapterLogger> {
    Rc::new(TestLogger)
}

// An index with some methods replaced

/// `target` with the methods a test replaced; every other call reaches `target`.
pub struct OverriddenThreadIndex {
    pub target: Rc<dyn ThreadIndex>,
    pub available: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    pub observe: RefCell<Option<Rc<dyn Fn(ObserveInput)>>>,
    /// `(thread_id, log_seq)`.
    pub coverage: RefCell<Option<Rc<dyn Fn(&str, i64) -> Promise<IndexCoverage>>>>,
}
impl OverriddenThreadIndex {
    /// `target`, nothing replaced yet.
    pub fn new(target: Rc<dyn ThreadIndex>) -> Rc<Self> {
        Rc::new(Self {
            target,
            available: RefCell::default(),
            observe: RefCell::default(),
            coverage: RefCell::default(),
        })
    }
}
impl ThreadIndex for OverriddenThreadIndex {
    fn available(&self) -> bool {
        let set = self.available.borrow().clone();
        match set {
            Some(set) => set(),
            None => self.target.available(),
        }
    }
    fn observe(&self, input: ObserveInput) {
        let set = self.observe.borrow().clone();
        match set {
            Some(set) => set(input),
            None => self.target.observe(input),
        }
    }
    fn drain(&self) -> Promise<()> {
        self.target.drain()
    }
    fn catch_up(&self, input: CatchUpInput) -> Promise<()> {
        self.target.catch_up(input)
    }
    fn delete_thread(&self, thread_id: &str) {
        self.target.delete_thread(thread_id);
    }
    fn cursor(&self, thread_id: &str) -> Option<IndexCursor> {
        self.target.cursor(thread_id)
    }
    fn turn_by_ordinal(&self, thread_id: &str, ordinal: i64) -> Option<IndexedTurn> {
        self.target.turn_by_ordinal(thread_id, ordinal)
    }
    fn turn_by_id(&self, thread_id: &str, turn_id: &str) -> Option<IndexedTurn> {
        self.target.turn_by_id(thread_id, turn_id)
    }
    fn total_turns(&self, thread_id: &str) -> i64 {
        self.target.total_turns(thread_id)
    }
    fn turns_before(&self, thread_id: &str, input: TurnsBeforeInput) -> Vec<IndexedTurn> {
        self.target.turns_before(thread_id, input)
    }
    fn rewindable(&self, thread_id: &str, turn: &IndexedTurn) -> bool {
        self.target.rewindable(thread_id, turn)
    }
    fn item_position(&self, thread_id: &str, item_id: &str) -> Option<IndexedItemPosition> {
        self.target.item_position(thread_id, item_id)
    }
    fn item_position_by_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition> {
        self.target.item_position_by_seq(thread_id, seq)
    }
    fn has_items_before(&self, thread_id: &str, seq: i64) -> bool {
        self.target.has_items_before(thread_id, seq)
    }
    fn activity_seq_before(&self, thread_id: &str, input: ActivitySeqBeforeInput) -> Option<i64> {
        self.target.activity_seq_before(thread_id, input)
    }
    fn turns_in_seq_range(&self, thread_id: &str, input: SeqRange) -> Vec<IndexedTurn> {
        self.target.turns_in_seq_range(thread_id, input)
    }
    fn turn_of_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedTurn> {
        self.target.turn_of_seq(thread_id, seq)
    }
    fn event_position_by_seq(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition> {
        self.target.event_position_by_seq(thread_id, seq)
    }
    fn messages_spanning(&self, thread_id: &str, seq: i64) -> Vec<SpanningMessage> {
        self.target.messages_spanning(thread_id, seq)
    }
    fn latest_seqs(&self, thread_id: &str, ids: &LatestSeqsQuery) -> LatestSeqs {
        self.target.latest_seqs(thread_id, ids)
    }
    fn first_boundary_after(&self, thread_id: &str, seq: i64) -> Option<IndexedItemPosition> {
        self.target.first_boundary_after(thread_id, seq)
    }
    fn latest_revert_seq(&self, thread_id: &str) -> i64 {
        self.target.latest_revert_seq(thread_id)
    }
    fn turn_by_prompt(&self, thread_id: &str, message_id: &str) -> Option<IndexedTurn> {
        self.target.turn_by_prompt(thread_id, message_id)
    }
    fn keeps_user_message(&self, thread_id: &str, message_id: &str) -> bool {
        self.target.keeps_user_message(thread_id, message_id)
    }
    fn search(&self, input: SearchInput) -> Vec<ThreadSearchHit> {
        self.target.search(input)
    }
    fn coverage(&self, thread_id: &str, log_seq: i64) -> Promise<IndexCoverage> {
        let set = self.coverage.borrow().clone();
        match set {
            Some(set) => set(thread_id, log_seq),
            None => self.target.coverage(thread_id, log_seq),
        }
    }
    fn begin_catch_up_sweep(&self) -> CatchUpSweep {
        self.target.begin_catch_up_sweep()
    }
    fn prompts(&self, thread_id: &str, input: PromptsInput) -> Option<IndexedPromptsPage> {
        self.target.prompts(thread_id, input)
    }
    fn prompt(&self, thread_id: &str, message_id: &str) -> IndexedPromptLookup {
        self.target.prompt(thread_id, message_id)
    }
    fn stop(&self) -> Promise<()> {
        self.target.stop()
    }
    fn close(&self) {
        self.target.close();
    }
}
