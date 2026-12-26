//! Port of apps/daemon/src/agent-host/orchestration/testing/fakes.ts
//!
//! Agent host: in-memory fakes of the `services` seams (spec §9).
//!
//! Every package under the host codes against `ThreadStore`, `Ingestion` and `CheckpointService`; these are the doubles that let one be built and
//! tested before its neighbour exists. They implement the interfaces honestly (the store assigns a per-thread monotonic `seq` and writes the receipt
//! in the same step that appends the events, so a receipt never exists for events that did not land, §5.1) and they never sleep.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_1::agent_host::services::{
    AppendInput, AppendResult, AppendableDomainEvent, AttachmentPutInput, CaptureBaselineInput, CaptureResult, CaptureTurnEndInput, CheckpointService,
    DeleteThreadRefsInput, EventByteRange, EventCursor, EventRangeResult, EventsFromResult, ForeignThreadRead, Ingestion, IngestionDrainOptions,
    LoadHeadOptions, PruneAboveInput, PruneAttachmentsInput, ReadTurnDiffInput, SaveFoldSnapshotInput, ThreadStore, ThreadTail, TurnDiffSummary,
    UpsertSessionBindingInput,
};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, Clock, IdGen, LogDetail};
use orq_agent_host_ingestion_2::agent_host::ingestion::IngestionSink;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::{LaunchConfigStore, ThreadLaunchConfig};
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::HostThreadStore;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AttachmentRef, CommandReceipt, DomainEvent, FoldSnapshotFile, ProviderSessionBinding, RuntimeEvent, ThreadHead,
};
use rt::date::Date;
use rt::{Promise, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A method of a double a test may replace: what TS writes as `double.method = fn`. `F` is the replacement's `dyn Fn`.
pub struct Override<F: ?Sized>(RefCell<Option<Rc<F>>>);
impl<F: ?Sized> Default for Override<F> {
    fn default() -> Self {
        Self(RefCell::new(None))
    }
}
impl<F: ?Sized> Override<F> {
    /// The method is `replacement` from now on.
    pub fn set(&self, replacement: Rc<F>) {
        *self.0.borrow_mut() = Some(replacement);
    }
    /// The double's own method again.
    pub fn clear(&self) {
        *self.0.borrow_mut() = None;
    }
    /// The replacement, if any. Call it after this returns: it may replace itself.
    pub fn get(&self) -> Option<Rc<F>> {
        self.0.borrow().clone()
    }
}

// ThreadStore

/// The [`FakeThreadStore`] methods a test may replace.
#[derive(Default)]
pub struct FakeThreadStoreOverrides {
    pub append: Override<dyn Fn(AppendInput) -> Promise<Result<AppendResult>>>,
    pub read_tail: Override<dyn Fn(&str, i64) -> Promise<Result<Option<ThreadTail>>>>,
    pub read_all: Override<dyn Fn(&str) -> Promise<Result<ThreadTail>>>,
    pub read_events_from: Override<dyn Fn(&str, EventCursor) -> Promise<Result<EventsFromResult>>>,
    pub save_fold_snapshot: Override<dyn Fn(SaveFoldSnapshotInput<'_>) -> Promise<Result<()>>>,
    pub load_binding: Override<dyn Fn(&str) -> Promise<Result<Option<ProviderSessionBinding>>>>,
    pub list_threads: Override<dyn Fn() -> Promise<Result<Vec<String>>>>,
    pub put_attachment: Override<dyn Fn(AttachmentPutInput) -> Promise<Result<AttachmentRef>>>,
}

/// The in-memory store, used as `Rc<FakeThreadStore>`. Its maps survive a test host's restart when the store is handed to the next one. No borrow
/// of them outlives a call.
#[derive(Default)]
pub struct FakeThreadStore {
    /// Every event ever appended, per thread. A test may push onto it.
    pub logs: Rc<RefCell<IndexMap<String, Vec<Rc<DomainEvent>>>>>,
    pub heads: Rc<RefCell<IndexMap<String, ThreadHead>>>,
    /// `binding.json`, per thread (§3.3).
    pub bindings: Rc<RefCell<IndexMap<String, ProviderSessionBinding>>>,
    pub receipts: Rc<RefCell<IndexMap<String, CommandReceipt>>>,
    /// `state.json` per thread, as `save_fold_snapshot` wrote it (A2). Plant a stale or broken snapshot here to drive the fallback:
    /// `load_fold_snapshot` validates it exactly as the real store validates the file.
    pub snapshots: Rc<RefCell<IndexMap<String, Value>>>,
    pub overrides: FakeThreadStoreOverrides,
}

impl FakeThreadStore {
    /// Cut the log at `index`, as a malformed line would (§5.1).
    pub fn truncate_at(&self, _thread_id: &str, _index: usize) {
        todo!()
    }
    /// The same store without this one's overrides: what a replacement calls to reach the replaced method. It shares every map.
    pub fn original(&self) -> Rc<FakeThreadStore> {
        todo!()
    }
}

impl ThreadStore for FakeThreadStore {
    fn append(&self, _input: AppendInput) -> Promise<Result<AppendResult>> {
        todo!()
    }
    fn read_tail(&self, _thread_id: &str, _after_seq: i64) -> Promise<Result<Option<ThreadTail>>> {
        todo!()
    }
    fn read_all(&self, _thread_id: &str) -> Promise<Result<ThreadTail>> {
        todo!()
    }
    fn read_events_from(&self, _thread_id: &str, _input: EventCursor) -> Promise<Result<EventsFromResult>> {
        todo!()
    }
    fn read_event_range(&self, _thread_id: &str, _input: EventByteRange) -> Promise<Result<EventRangeResult>> {
        todo!()
    }
    fn last_seq(&self, _thread_id: &str) -> Promise<Result<i64>> {
        todo!()
    }
    fn log_length(&self, _thread_id: &str) -> Promise<Result<i64>> {
        todo!()
    }
    fn load_fold_snapshot(&self, _thread_id: &str) -> Promise<Result<Option<FoldSnapshotFile>>> {
        todo!()
    }
    fn save_fold_snapshot(&self, _input: SaveFoldSnapshotInput<'_>) -> Promise<Result<()>> {
        todo!()
    }
    fn load_head(&self, _thread_id: &str, _options: LoadHeadOptions) -> Promise<Result<Option<ThreadHead>>> {
        todo!()
    }
    fn save_head(&self, _head: &ThreadHead) -> Promise<Result<()>> {
        todo!()
    }
    fn load_binding(&self, _thread_id: &str) -> Promise<Result<Option<ProviderSessionBinding>>> {
        todo!()
    }
    fn upsert_session_binding(&self, _input: UpsertSessionBindingInput) -> Promise<Result<ProviderSessionBinding>> {
        todo!()
    }
    fn list_threads(&self) -> Promise<Result<Vec<String>>> {
        todo!()
    }
    fn delete_thread(&self, _thread_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    fn get_receipt(&self, _command_id: &str) -> Promise<Result<Option<CommandReceipt>>> {
        todo!()
    }
    fn put_receipt(&self, _receipt: CommandReceipt) -> Promise<Result<()>> {
        todo!()
    }
    fn put_attachment(&self, _input: AttachmentPutInput) -> Promise<Result<AttachmentRef>> {
        todo!()
    }
    fn resolve_attachment(&self, _thread_id: &str, _attachment_id: &str) -> Promise<Result<String>> {
        todo!()
    }
    fn prune_attachments(&self, _input: PruneAttachmentsInput) -> Promise<Result<()>> {
        Promise::resolved(Ok(()))
    }
    fn log_raw_frame(&self, _thread_id: &str, _frame: &Value) {}
    fn drain(&self) -> Promise<Result<()>> {
        Promise::resolved(Ok(()))
    }
}

impl HostThreadStore for FakeThreadStore {
    /// Host updates (P2.3 R16): another host's thread, read with no write.
    fn read_thread_read_only(&self, _thread_id: &str) -> Promise<Result<Option<ForeignThreadRead>>> {
        todo!()
    }
}

/// An empty [`FakeThreadStore`].
pub fn create_fake_thread_store() -> Rc<FakeThreadStore> {
    Rc::new(FakeThreadStore::default())
}

// Ingestion

/// What to append for a runtime event ([`FakeIngestion::translate`]).
pub type TranslateRuntimeEvent = dyn Fn(&RuntimeEvent) -> Vec<AppendableDomainEvent>;

/// Records what it is handed and appends what [`Self::translate`] says.
#[derive(Default)]
pub struct FakeIngestion {
    pub ingested: RefCell<Vec<Rc<RuntimeEvent>>>,
    /// What to append for a given runtime event, if anything.
    pub translate: Override<TranslateRuntimeEvent>,
    /// TS's `Object.assign(ingestion, createIngestion(…))`: every method is this ingestion's from then on.
    pub replacement: RefCell<Option<Rc<dyn Ingestion>>>,
    /// Replaces `drain` alone (it wins over [`Self::replacement`]).
    pub drain: Override<dyn Fn(IngestionDrainOptions) -> Promise<Result<()>>>,
    /// Where the translated events go.
    pub sink: Option<IngestionSink>,
}

impl Ingestion for FakeIngestion {
    fn ingest(&self, _event: Rc<RuntimeEvent>) -> Promise<Result<()>> {
        todo!()
    }
    fn flush_turn(&self, _thread_id: &str, _turn_id: Option<&str>) -> Promise<Result<()>> {
        todo!()
    }
    fn finalize_reasoning(&self, _thread_id: &str, _turn_id: Option<&str>) -> Promise<Result<()>> {
        todo!()
    }
    fn flush_thread(&self, _thread_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    fn forget(&self, _thread_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    fn drain(&self, _options: IngestionDrainOptions) -> Promise<Result<()>> {
        todo!()
    }
}

/// A [`FakeIngestion`] delivering to `sink`.
pub fn create_fake_ingestion(sink: Option<IngestionSink>) -> Rc<FakeIngestion> {
    Rc::new(FakeIngestion { sink, ..Default::default() })
}

// CheckpointService

/// One `prune_above` ([`FakeCheckpointService::pruned`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrunedCheckpoints {
    pub thread_id: String,
    pub target_turn_count: i64,
    /// Empty when none was named.
    pub dropped_turn_counts: Vec<i64>,
}

/// One `capture_turn_end` ([`FakeCheckpointService::turn_end_requests`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnEndRequest {
    pub thread_id: String,
    pub turn_id: Option<String>,
    pub turn_count: Option<i64>,
}

/// One `read_turn_diff` ([`FakeCheckpointService::diff_requests`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnDiffRequest {
    pub thread_id: String,
    pub from_turn_count: i64,
    pub to_turn_count: i64,
    pub ignore_whitespace: Option<bool>,
}

/// A checkpoint service that captures nothing and records what it is asked.
#[derive(Default)]
pub struct FakeCheckpointService {
    /// Every `prune_above`, in order.
    pub pruned: RefCell<Vec<PrunedCheckpoints>>,
    /// Every `capture_turn_end` request, in order, with the ordinal the host named.
    pub turn_end_requests: RefCell<Vec<TurnEndRequest>>,
    /// Every `read_turn_diff` request, in order, as the host made it.
    pub diff_requests: RefCell<Vec<TurnDiffRequest>>,
    /// What `read_turn_diff` answers.
    pub diff: RefCell<String>,
    /// The derived counter: what a capture falls back to when the host names no `turn_count`. A named count wins and advances this to at least
    /// itself, the way the real service's "highest existing + 1" would.
    pub turn_count: Cell<i64>,
    /// TS's `Object.assign(checkpoints, createCheckpointService(…))`: every method is this service's from then on.
    pub replacement: RefCell<Option<Rc<dyn CheckpointService>>>,
    /// Replaces `capture_baseline` alone (it wins over [`Self::replacement`]).
    pub capture_baseline: Override<dyn Fn(CaptureBaselineInput) -> Promise<Result<Option<CaptureResult>>>>,
}

impl CheckpointService for FakeCheckpointService {
    fn capture_baseline(&self, _input: CaptureBaselineInput) -> Promise<Result<Option<CaptureResult>>> {
        todo!()
    }
    fn capture_turn_end(&self, _input: CaptureTurnEndInput) -> Promise<Result<Option<TurnDiffSummary>>> {
        todo!()
    }
    fn read_turn_diff(&self, _input: ReadTurnDiffInput) -> Promise<Result<String>> {
        todo!()
    }
    fn prune_above(&self, _input: PruneAboveInput) -> Promise<Result<()>> {
        todo!()
    }
    fn delete_thread_refs(&self, _input: DeleteThreadRefsInput) -> Promise<Result<()>> {
        todo!()
    }
    fn assert_rollback_supported(&self, _adapter: AgentAdapterId) -> Result<()> {
        todo!()
    }
}

/// A [`FakeCheckpointService`] with nothing recorded.
pub fn create_fake_checkpoint_service() -> Rc<FakeCheckpointService> {
    Rc::new(FakeCheckpointService::default())
}

// Logger

/// One line a [`RecordingLogger`] was given.
#[derive(Clone, Debug, PartialEq)]
pub struct LogEntry {
    /// `debug`, `info`, `warn` or `error`.
    pub level: &'static str,
    pub message: String,
    /// The detail; one with an error in it as the text the console would print.
    pub detail: Option<Value>,
}

/// A logger that keeps every line.
#[derive(Default)]
pub struct RecordingLogger {
    pub entries: RefCell<Vec<LogEntry>>,
}
impl RecordingLogger {
    fn push(&self, level: &'static str, message: &str, detail: Option<LogDetail<'_>>) {
        let detail = detail.map(|detail| match detail {
            LogDetail::Value(value) => value,
            other => Value::String(other.text()),
        });
        self.entries.borrow_mut().push(LogEntry { level, message: message.to_owned(), detail });
    }
}
impl AdapterLogger for RecordingLogger {
    fn debug(&self, message: &str, detail: Option<LogDetail<'_>>) {
        self.push("debug", message, detail);
    }
    fn info(&self, message: &str, detail: Option<LogDetail<'_>>) {
        self.push("info", message, detail);
    }
    fn warn(&self, message: &str, detail: Option<LogDetail<'_>>) {
        self.push("warn", message, detail);
    }
    fn error(&self, message: &str, detail: Option<LogDetail<'_>>) {
        self.push("error", message, detail);
    }
}

/// A [`RecordingLogger`] with no lines.
pub fn create_recording_logger() -> Rc<RecordingLogger> {
    Rc::new(RecordingLogger::default())
}

// Deterministic clock and ids

/// A clock that moves only when told. The timers have their own (the runtime's paused clock).
#[derive(Debug)]
pub struct TestClock {
    current: Cell<i64>,
}
impl TestClock {
    pub fn now(&self) -> Date {
        Date::new(self.current.get() as f64)
    }
    pub fn now_iso(&self) -> String {
        self.now().to_iso_string().expect("TestClock: a time out of range")
    }
    pub fn advance(&self, ms: i64) {
        self.current.set(self.current.get() + ms);
    }
    pub fn set(&self, ms: i64) {
        self.current.set(ms);
    }
}
impl Clock for TestClock {
    fn now(&self) -> Date {
        TestClock::now(self)
    }
    fn now_iso(&self) -> String {
        TestClock::now_iso(self)
    }
}

/// A [`TestClock`] at `start_ms` (TS's default: 0).
pub fn create_test_clock(start_ms: i64) -> Rc<TestClock> {
    Rc::new(TestClock { current: Cell::new(start_ms) })
}

/// Ids off one counter: `evt-1`, `<prefix>2`, `uuid-3`.
#[derive(Debug, Default)]
pub struct TestIdGen {
    counter: Cell<i64>,
}
impl TestIdGen {
    fn next(&self) -> i64 {
        self.counter.set(self.counter.get() + 1);
        self.counter.get()
    }
}
impl IdGen for TestIdGen {
    fn event_id(&self) -> String {
        format!("evt-{}", self.next())
    }
    fn message_id(&self, prefix: &str) -> String {
        format!("{prefix}{}", self.next())
    }
    fn uuid(&self) -> String {
        format!("uuid-{}", self.next())
    }
}

/// A [`TestIdGen`] at 0.
pub fn create_test_id_gen() -> Rc<TestIdGen> {
    Rc::new(TestIdGen::default())
}

/// The in-memory launch-config store.
#[derive(Default)]
pub struct MemoryLaunchConfigStore {
    pub entries: RefCell<IndexMap<String, ThreadLaunchConfig>>,
}
#[async_trait(?Send)]
impl LaunchConfigStore for MemoryLaunchConfigStore {
    async fn load(&self, thread_id: &str) -> Result<Option<ThreadLaunchConfig>> {
        Ok(self.entries.borrow().get(thread_id).cloned())
    }
    async fn save(&self, thread_id: &str, config: &ThreadLaunchConfig) -> Result<()> {
        self.entries.borrow_mut().insert(thread_id.to_owned(), config.clone());
        Ok(())
    }
}

/// The in-memory double every host test uses.
pub fn create_memory_launch_config_store() -> Rc<MemoryLaunchConfigStore> {
    Rc::new(MemoryLaunchConfigStore::default())
}
