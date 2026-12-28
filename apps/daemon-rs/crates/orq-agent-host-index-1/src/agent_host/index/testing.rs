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
    AccountHomeKind, AgentAdapterId, CheckpointStatus, CompactionMarkerState, DomainEvent, DomainEventBase, DomainEventBody, DomainEventMetadata,
    InteractionMode, ModelSelection, RuntimeMode, ThreadActivityAppendedPayload, ThreadActivityItem, ThreadActivityTone, ThreadCreatedPayload,
    ThreadDeletedPayload, ThreadMessageRole, ThreadMessageSentPayload, ThreadRevertedPayload, ThreadSearchHit, ThreadSessionSetPayload,
    ThreadSessionSetTurn, ThreadSessionState, ThreadSessionStatus, ThreadTurnDiffCompletedPayload, ThreadTurnStartRequestedPayload,
    ThreadTurnStartSettled, TurnState,
};
use rt::{Promise, Result, date, json};
use serde_json::{Map, Value, json};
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
    date::iso(date::utc(2026, 0, 1, 0, 0, 0, 0) + seconds * 1000)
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
        let mut batch = AppendedBatch::default();
        for draft in drafts {
            let seq = self.seq.get() + 1;
            self.seq.set(seq);
            let event = Rc::new(DomainEvent {
                base: DomainEventBase {
                    seq,
                    event_id: format!("e{seq}"),
                    thread_id: self.thread_id.clone(),
                    occurred_at: draft.occurred_at.unwrap_or_else(|| stamp_at(seq)),
                    command_id: None,
                    causation_event_id: None,
                    metadata: DomainEventMetadata::default(),
                    origin: rt::Origin::new(),
                },
                body: draft.body,
            });
            let line = format!("{}\n", json::stringify(&*event));
            let position = EventPosition {
                seq,
                byte_offset: self.bytes.get(),
                byte_length: line.len() as i64,
            };
            self.bytes.set(self.bytes.get() + position.byte_length);
            self.lines.borrow_mut().push(LogLine { event: event.clone(), position });
            batch.events.push(event);
            batch.positions.push(position);
        }
        batch
    }
    /// The line holding `seq`; panics when there is none.
    #[track_caller]
    pub fn at(&self, seq: i64) -> EventPosition {
        let found = self.lines.borrow().iter().map(|line| line.position).find(|position| position.seq == seq);
        found.unwrap_or_else(|| panic!("no line for seq {seq}"))
    }
    /// Where the line after `seq` starts.
    #[track_caller]
    pub fn end_of(&self, seq: i64) -> i64 {
        let position = self.at(seq);
        position.byte_offset + position.byte_length
    }
    /// The events a history page reads: every line inside `[from_byte, to_byte)`.
    pub fn slice(&self, from_byte: i64, to_byte: i64) -> Vec<Rc<DomainEvent>> {
        let lines = self.lines.borrow();
        let inside = lines
            .iter()
            .filter(|line| line.position.byte_offset >= from_byte && line.position.byte_offset + line.position.byte_length <= to_byte);
        inside.map(|line| line.event.clone()).collect()
    }
    pub fn all(&self) -> AppendedBatch {
        let lines = self.lines.borrow();
        AppendedBatch {
            events: lines.iter().map(|line| line.event.clone()).collect(),
            positions: lines.iter().map(|line| line.position).collect(),
        }
    }
    /// The store's `read_events_from`, over this log.
    pub fn read_events_from(&self, input: EventCursor) -> EventsFromResult {
        let stale = EventsFromResult {
            events: Vec::new(),
            positions: Vec::new(),
            truncated: false,
            seq: input.after_seq,
            log_bytes: input.byte_offset,
            mismatch: true,
        };
        if input.byte_offset > self.bytes.get() {
            return stale;
        }
        let lines = self.lines.borrow();
        let tail: Vec<&LogLine> = lines.iter().filter(|line| line.position.byte_offset >= input.byte_offset).collect();
        if let Some(first) = tail.first()
            && (first.position.byte_offset != input.byte_offset || first.event.seq != input.after_seq + 1)
        {
            return stale;
        }
        EventsFromResult {
            events: tail.iter().map(|line| line.event.clone()).collect(),
            positions: tail.iter().map(|line| line.position).collect(),
            truncated: false,
            seq: tail.last().map_or(input.after_seq, |line| line.event.seq),
            log_bytes: if tail.is_empty() { input.byte_offset } else { self.bytes.get() },
            mismatch: false,
        }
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
    Draft::new(ThreadCreatedPayload {
        project_path: project_path.to_owned(),
        cwd: project_path.to_owned(),
        title: title.to_owned(),
        adapter: AgentAdapterId::Claude,
        ref_id: "claude".to_owned(),
        account_id: String::new(),
        home: AccountHomeKind::System,
        model_selection: ModelSelection {
            instance_id: None,
            model: "sonnet".to_owned(),
            options: None,
            origin: rt::Origin::new(),
        },
        runtime_mode: RuntimeMode::ApprovalRequired,
        lineage: None,
        profile_id: None,
        profile_revision: None,
        origin: rt::Origin::new(),
    })
}

/// A whole user message.
pub fn user_message(message_id: &str, text: &str, turn_id: Option<&str>) -> Draft {
    user_message_of(message_id, text, turn_id, None)
}

/// [`user_message`] with the owning subagent, stamped on the message as ingestion stamps one.
pub fn user_message_of(message_id: &str, text: &str, turn_id: Option<&str>, agent_id: Option<&str>) -> Draft {
    Draft::new(ThreadMessageSentPayload {
        turn_id: turn_id.map(str::to_owned),
        agent_id: agent_id.map(str::to_owned),
        ..ThreadMessageSentPayload::new(message_id, ThreadMessageRole::User, text)
    })
}

/// One streamed chunk; TS's default role is `assistant`.
pub fn delta(message_id: &str, text: &str, turn_id: Option<&str>, role: ThreadMessageRole) -> Draft {
    Draft::new(ThreadMessageSentPayload {
        streaming: true,
        turn_id: turn_id.map(str::to_owned),
        ..ThreadMessageSentPayload::new(message_id, role, text)
    })
}

/// A message's final line; TS's defaults are no text and `assistant`.
pub fn done(message_id: &str, turn_id: Option<&str>, text: &str, role: ThreadMessageRole) -> Draft {
    Draft::new(ThreadMessageSentPayload {
        turn_id: turn_id.map(str::to_owned),
        ..ThreadMessageSentPayload::new(message_id, role, text)
    })
}

/// `thread.turn-start-requested`.
pub fn turn_start(message_id: &str, turn_id: Option<&str>) -> Draft {
    Draft::new(ThreadTurnStartRequestedPayload::new(turn_id.map(str::to_owned), message_id, InteractionMode::Default))
}

/// A turn replayed from the provider's transcript: minted at its END, already settled.
pub fn replayed_turn(message_id: &str, turn_id: &str, completed_at: &str) -> Draft {
    Draft::new(ThreadTurnStartRequestedPayload {
        settled: Some(ThreadTurnStartSettled {
            state: TurnState::Completed,
            token_usage: None,
            completed_at: completed_at.to_owned(),
            assistant_message_id: None,
            origin: rt::Origin::new(),
        }),
        ..ThreadTurnStartRequestedPayload::new(Some(turn_id.to_owned()), message_id, InteractionMode::Default)
    })
}

/// `thread.session-set`; `settles` is the turn it ends.
pub fn session(status: ThreadSessionStatus, active_turn_id: Option<&str>, settles: Option<&str>) -> Draft {
    Draft::new(ThreadSessionSetPayload {
        session: ThreadSessionState {
            active_turn_id: active_turn_id.map(str::to_owned),
            ..ThreadSessionState::new(status)
        },
        turn: settles.map(|turn_id| ThreadSessionSetTurn {
            turn_id: turn_id.to_owned(),
            ..ThreadSessionSetTurn::default()
        }),
        origin: rt::Origin::new(),
    })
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
    let ActivityInput {
        summary,
        payload,
        turn_id,
        created_at,
        agent_id,
    } = input;
    let mut row = ThreadActivityItem::new(
        id,
        ThreadActivityTone::Info,
        activity_kind,
        payload.unwrap_or_else(|| Value::Object(Map::new())),
        created_at.unwrap_or_else(|| stamp_at(0)),
    );
    if let Some(summary) = summary {
        row.summary = summary;
    }
    row.turn_id = turn_id;
    row.agent_id = agent_id;
    Draft::new(ThreadActivityAppendedPayload { activity: Rc::new(row), origin: rt::Origin::new() })
}

/// A `context-compaction` row; TS's default state is `compacted`.
pub fn compaction(id: &str, turn_id: Option<&str>, state: CompactionMarkerState) -> Draft {
    let summary = if state == CompactionMarkerState::Compacted { "Context compacted" } else { "Compacting context" };
    activity(
        id,
        "context-compaction",
        ActivityInput {
            summary: Some(summary.to_owned()),
            payload: Some(json!({ "state": state.as_str() })),
            turn_id: turn_id.map(str::to_owned),
            ..ActivityInput::default()
        },
    )
}

/// The settled marker as an older log spelled it: `thread.state.changed {state: "compacted"}`.
pub fn legacy_compaction(id: &str, turn_id: Option<&str>) -> Draft {
    activity(
        id,
        "thread.state.changed",
        ActivityInput {
            summary: Some("Context compacted".to_owned()),
            payload: Some(json!({ "state": "compacted" })),
            turn_id: turn_id.map(str::to_owned),
            ..ActivityInput::default()
        },
    )
}

/// Where [`subagent_compaction`] names its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionOwnerOn {
    Row,
    Payload,
}

/// A subagent's own settled compaction, named on the row or on its payload.
pub fn subagent_compaction(id: &str, turn_id: Option<&str>, agent_id: &str, on: CompactionOwnerOn) -> Draft {
    let mut payload = json!({ "state": "compacted" });
    if on == CompactionOwnerOn::Payload {
        payload["agentId"] = agent_id.into();
    }
    activity(
        id,
        "context-compaction",
        ActivityInput {
            summary: Some("Context compacted".to_owned()),
            payload: Some(payload),
            turn_id: turn_id.map(str::to_owned),
            agent_id: (on == CompactionOwnerOn::Row).then(|| agent_id.to_owned()),
            ..ActivityInput::default()
        },
    )
}

/// `thread.turn-diff-completed`.
pub fn checkpoint(turn_id: &str, turn_count: i64) -> Draft {
    Draft::new(ThreadTurnDiffCompletedPayload {
        turn_count,
        turn_id: Some(turn_id.to_owned()),
        r#ref: format!("turn/{turn_count}"),
        status: CheckpointStatus::Ready,
        files: Vec::new(),
        assistant_message_id: None,
        completed_at: stamp_at(0),
        origin: rt::Origin::new(),
    })
}

/// `thread.reverted`.
pub fn reverted(turn_count: i64) -> Draft {
    Draft::new(ThreadRevertedPayload { turn_count, origin: rt::Origin::new() })
}

/// `thread.deleted`.
pub fn deleted() -> Draft {
    Draft::new(ThreadDeletedPayload { deleted_at: stamp_at(0), origin: rt::Origin::new() })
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
    let LiveTurnInput {
        n,
        prompt,
        answer,
        extra,
        checkpoint: captured,
    } = input;
    let (turn_id, user_id, answer_id) = (format!("t{n}"), format!("u{n}"), format!("a{n}"));
    let turn = Some(turn_id.as_str());
    let [head, tail] = answer.unwrap_or_else(|| ["Answer ".to_owned(), format!("number {n}.")]);
    let mut drafts = vec![
        user_message(&user_id, &prompt, None),
        turn_start(&user_id, None),
        session(ThreadSessionStatus::Running, turn, None),
        delta(&answer_id, &head, turn, ThreadMessageRole::Assistant),
        delta(&answer_id, &tail, turn, ThreadMessageRole::Assistant),
    ];
    drafts.extend(extra);
    drafts.push(done(&answer_id, turn, "", ThreadMessageRole::Assistant));
    drafts.push(session(ThreadSessionStatus::Ready, None, turn));
    if captured != Some(false) {
        drafts.push(checkpoint(&turn_id, n));
    }
    drafts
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

/// A method a test may replace.
pub type Replaced<F> = RefCell<Option<Rc<F>>>;
/// [`ThreadIndex::coverage`].
pub type CoverageMethod = dyn Fn(&str, i64) -> Promise<IndexCoverage>;

/// `target` with the methods a test replaced; every other call reaches `target`.
pub struct OverriddenThreadIndex {
    pub target: Rc<dyn ThreadIndex>,
    pub available: Replaced<dyn Fn() -> bool>,
    pub observe: Replaced<dyn Fn(ObserveInput)>,
    /// `(thread_id, log_seq)`.
    pub coverage: Replaced<CoverageMethod>,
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
    fn read_failures(&self) -> u64 {
        self.target.read_failures()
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
