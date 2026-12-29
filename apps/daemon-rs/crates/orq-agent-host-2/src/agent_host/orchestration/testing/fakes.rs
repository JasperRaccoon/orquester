//! Port of apps/daemon/src/agent-host/orchestration/testing/fakes.ts
//!
//! Agent host: in-memory fakes of the `services` seams.
//!
//! Every package under the host codes against `ThreadStore`, `Ingestion` and `CheckpointService`; these are the doubles that let one be built and
//! tested before its neighbour exists. They implement the interfaces honestly (the store assigns a per-thread monotonic `seq` and writes the receipt
//! in the same step that appends the events, so a receipt never exists for events that did not land) and they never sleep.
use super::harness::domain_event;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_1::agent_host::services::{
    AppendInput, AppendResult, AppendableDomainEvent, AttachmentPutInput, CaptureBaselineInput, CaptureResult, CaptureTurnEndInput, CheckpointService,
    DeleteThreadRefsInput, EventByteRange, EventCursor, EventPosition, EventRangeResult, EventsFromResult, ForeignThreadRead, Ingestion, IngestionDrainOptions,
    LoadHeadOptions, PruneAboveInput, PruneAttachmentsInput, ReadTurnDiffInput, SaveFoldSnapshotInput, ThreadStore, ThreadTail, TurnDiffSummary,
    UpsertSessionBindingInput,
};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, Clock, IdGen, LogDetail};
use orq_agent_host_ingestion_1::agent_host::ingestion::activities::{RuntimeEventToActivitiesOptions, runtime_event_to_activities};
use orq_agent_host_ingestion_2::agent_host::ingestion::IngestionSink;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::{LaunchConfigStore, ThreadLaunchConfig};
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::HostThreadStore;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, AttachmentRef, CheckpointStatus, CommandReceipt, DomainEvent, DomainEventBody, FOLD_SNAPSHOT_VERSION, FileAttachmentRef, FileType,
    FoldSnapshotFile, ProviderSessionBinding, RuntimeEvent, RuntimeEventBody, RuntimeTurnState, ThreadHead, ThreadItem, ThreadItemOutputResponse,
    ThreadItemOutputWindowQuery, ThreadItemOutputWindowResponse, parse_fold_snapshot_file, serialize_fold_state,
};
use orq_agent_host_store_1::agent_host::store::binding::{MergeSessionBindingInput, merge_session_binding};
use orq_agent_host_store_1::agent_host::store::tool_output::{join_tool_output, tool_output_window};
use rt::date::Date;
use rt::{Error, Promise, Result, json};
use serde_json::{Value, json};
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

/// Positions are synthetic: every event "occupies" this many bytes, so the line at log index `i` sits at `i * FAKE_LINE_BYTES`. Only the relations
/// between positions are the real store's contract (contiguous, starting where the last append ended), and those hold here too. Derived from the
/// index at read time, so a test that pushes onto `logs` directly stays consistent.
const FAKE_LINE_BYTES: i64 = 1000;

fn position_at(index: usize, seq: i64) -> EventPosition {
    EventPosition { seq, byte_offset: index as i64 * FAKE_LINE_BYTES, byte_length: FAKE_LINE_BYTES }
}

fn is_cursor_count(value: i64) -> bool {
    (0..=rt::num::MAX_SAFE_INTEGER).contains(&value)
}

/// `new Date(0).toISOString()`.
const EPOCH_ISO: &str = "1970-01-01T00:00:00.000Z";

/// The in-memory store, used as `Rc<FakeThreadStore>`. Its maps survive a test host's restart when the store is handed to the next one. No borrow
/// of them outlives a call.
#[derive(Default)]
pub struct FakeThreadStore {
    /// Every event ever appended, per thread. A test may push onto it.
    pub logs: Rc<RefCell<IndexMap<String, Vec<Rc<DomainEvent>>>>>,
    pub heads: Rc<RefCell<IndexMap<String, ThreadHead>>>,
    /// `binding.json`, per thread.
    pub bindings: Rc<RefCell<IndexMap<String, ProviderSessionBinding>>>,
    pub receipts: Rc<RefCell<IndexMap<String, CommandReceipt>>>,
    /// `state.json` per thread, as `save_fold_snapshot` wrote it. Plant a stale or broken snapshot here to drive the fallback:
    /// `load_fold_snapshot` validates it exactly as the real store validates the file.
    pub snapshots: Rc<RefCell<IndexMap<String, Value>>>,
    pub overrides: FakeThreadStoreOverrides,
    /// Attachment id → its source path.
    attachments: Rc<RefCell<IndexMap<String, String>>>,
    /// [`Self::truncate_at`], per thread.
    truncated: Rc<RefCell<IndexMap<String, usize>>>,
}

impl FakeThreadStore {
    /// Cut the log at `index`, as a malformed line would.
    pub fn truncate_at(&self, thread_id: &str, index: usize) {
        self.truncated.borrow_mut().insert(thread_id.to_owned(), index);
    }
    /// The same store without this one's overrides: what a replacement calls to reach the replaced method. It shares every map.
    pub fn original(&self) -> Rc<FakeThreadStore> {
        Rc::new(Self {
            logs: self.logs.clone(),
            heads: self.heads.clone(),
            bindings: self.bindings.clone(),
            receipts: self.receipts.clone(),
            snapshots: self.snapshots.clone(),
            overrides: FakeThreadStoreOverrides::default(),
            attachments: self.attachments.clone(),
            truncated: self.truncated.clone(),
        })
    }
    /// The thread's log as it stands.
    pub fn log(&self, thread_id: &str) -> Vec<Rc<DomainEvent>> {
        self.logs.borrow().get(thread_id).cloned().unwrap_or_default()
    }
    /// The thread's saved head, which must be there.
    #[track_caller]
    pub fn head(&self, thread_id: &str) -> ThreadHead {
        self.heads.borrow().get(thread_id).cloned().expect("the thread has a head")
    }
    fn last_seq_of(&self, thread_id: &str) -> i64 {
        self.logs.borrow().get(thread_id).and_then(|log| log.last()).map_or(0, |event| event.seq)
    }
    fn log_bytes_of(&self, thread_id: &str) -> i64 {
        self.logs.borrow().get(thread_id).map_or(0, Vec::len) as i64 * FAKE_LINE_BYTES
    }
    /// Where a read stops: the cut, or the log's end.
    fn cut_of(&self, thread_id: &str, log_length: usize) -> usize {
        self.truncated.borrow().get(thread_id).map_or(log_length, |cut| (*cut).min(log_length))
    }
}

impl ThreadStore for FakeThreadStore {
    fn append(&self, input: AppendInput) -> Promise<Result<AppendResult>> {
        if let Some(append) = self.overrides.append.get() {
            return append(input);
        }
        let mut logs = self.logs.borrow_mut();
        let log = logs.entry(input.thread_id).or_default();
        let (mut stamped, mut positions) = (vec![], vec![]);
        for mut event in input.events {
            let seq = log.len() as i64 + 1;
            event.base.seq = seq;
            let persisted = Rc::new(event);
            positions.push(position_at(log.len(), seq));
            log.push(persisted.clone());
            stamped.push(persisted);
        }
        let seq = log.len() as i64;
        if let Some(receipt) = input.receipt {
            // Written in the same step as the events.
            self.receipts.borrow_mut().insert(receipt.command_id.clone(), receipt.with_seq(seq));
        }
        Promise::resolved(Ok(AppendResult { seq, events: stamped, positions, log_bytes: seq * FAKE_LINE_BYTES }))
    }
    fn read_tail(&self, thread_id: &str, after_seq: i64) -> Promise<Result<Option<ThreadTail>>> {
        if let Some(read_tail) = self.overrides.read_tail.get() {
            return read_tail(thread_id, after_seq);
        }
        let log = self.log(thread_id);
        let cut = self.truncated.borrow().get(thread_id).copied();
        let seq = log.len() as i64;
        let events = log.into_iter().take(cut.unwrap_or(usize::MAX)).filter(|event| event.seq > after_seq).collect();
        Promise::resolved(Ok(Some(ThreadTail { events, seq, truncated: cut.is_some() })))
    }
    fn read_all(&self, thread_id: &str) -> Promise<Result<ThreadTail>> {
        if let Some(read_all) = self.overrides.read_all.get() {
            return read_all(thread_id);
        }
        let tail = self.read_tail(thread_id, 0);
        rt::spawn(async move { Ok(tail.await?.unwrap_or_default()) })
    }
    /// The real store's cursor rules over the synthetic positions: an offset that is not a line boundary, past the end, or whose line does not
    /// carry `after_seq + 1` is a mismatch. A [`FakeThreadStore::truncate_at`] cut is the malformed line: a read stops before it (`truncated`), and a
    /// cursor at or past it is stale.
    fn read_events_from(&self, thread_id: &str, input: EventCursor) -> Promise<Result<EventsFromResult>> {
        if let Some(read_events_from) = self.overrides.read_events_from.get() {
            return read_events_from(thread_id, input);
        }
        let log = self.log(thread_id);
        let cut = self.cut_of(thread_id, log.len());
        let EventCursor { byte_offset, after_seq } = input;
        let stale = EventsFromResult { events: vec![], positions: vec![], truncated: false, seq: after_seq, log_bytes: byte_offset, mismatch: true };
        if !is_cursor_count(byte_offset)
            || !is_cursor_count(after_seq)
            || byte_offset % FAKE_LINE_BYTES != 0
            || byte_offset / FAKE_LINE_BYTES > log.len() as i64
        {
            return Promise::resolved(Ok(stale));
        }
        let start = (byte_offset / FAKE_LINE_BYTES) as usize;
        if start == log.len() {
            return Promise::resolved(Ok(EventsFromResult { mismatch: false, ..stale }));
        }
        if start >= cut || log[start].seq != after_seq + 1 {
            return Promise::resolved(Ok(stale));
        }
        let events = log[start..cut].to_vec();
        Promise::resolved(Ok(EventsFromResult {
            positions: events.iter().enumerate().map(|(index, event)| position_at(start + index, event.seq)).collect(),
            truncated: cut < log.len(),
            seq: events.last().map_or(0, |event| event.seq),
            log_bytes: cut as i64 * FAKE_LINE_BYTES,
            mismatch: false,
            events,
        }))
    }
    fn read_event_range(&self, thread_id: &str, input: EventByteRange) -> Promise<Result<EventRangeResult>> {
        let EventByteRange { from_byte, to_byte } = input;
        if !is_cursor_count(from_byte) || !is_cursor_count(to_byte) || to_byte < from_byte {
            return Promise::resolved(Err(Error::range_error(format!("agent-chat: unusable byte range [{from_byte}, {to_byte})"))));
        }
        if from_byte == to_byte {
            return Promise::resolved(Ok(EventRangeResult::default()));
        }
        if from_byte % FAKE_LINE_BYTES != 0 {
            // Starts inside a line: nothing decodes.
            return Promise::resolved(Ok(EventRangeResult { events: vec![], truncated: true }));
        }
        let log = self.log(thread_id);
        let cut = self.cut_of(thread_id, log.len()) as i64;
        let start = from_byte / FAKE_LINE_BYTES;
        // Only lines whose newline falls inside the window are complete.
        let end = to_byte / FAKE_LINE_BYTES;
        let stop = end.min(cut);
        let events = if start < stop { log[start as usize..stop as usize].to_vec() } else { vec![] };
        Promise::resolved(Ok(EventRangeResult { events, truncated: to_byte % FAKE_LINE_BYTES != 0 || end > cut }))
    }
    fn last_seq(&self, thread_id: &str) -> Promise<Result<i64>> {
        Promise::resolved(Ok(self.last_seq_of(thread_id)))
    }
    /// The real store's rules: validated through `parse_fold_snapshot_file`, and refused when it claims more of the log than there is. Never fails.
    fn load_fold_snapshot(&self, thread_id: &str) -> Promise<Result<Option<FoldSnapshotFile>>> {
        let stored = self.snapshots.borrow().get(thread_id).cloned();
        let snapshot = stored
            .and_then(|stored| parse_fold_snapshot_file(stored, thread_id))
            .filter(|snapshot| snapshot.seq <= self.last_seq_of(thread_id) && snapshot.log_bytes <= self.log_bytes_of(thread_id));
        Promise::resolved(Ok(snapshot))
    }
    /// Stored synchronously, as a copy taken at call time (the real store serialises before it queues). Refuses a state not folded to `seq`, and
    /// drops a save the log cannot honour, exactly like the real store.
    fn save_fold_snapshot(&self, input: SaveFoldSnapshotInput<'_>) -> Promise<Result<()>> {
        if let Some(save_fold_snapshot) = self.overrides.save_fold_snapshot.get() {
            return save_fold_snapshot(input);
        }
        let SaveFoldSnapshotInput { thread_id, seq, log_bytes, state, extras } = input;
        if state.seq != seq {
            return Promise::resolved(Err(Error::new(format!(
                "agent-chat: fold snapshot seq {seq} does not match its state's seq {}",
                state.seq
            ))));
        }
        let length = self.log_bytes_of(thread_id);
        if length == 0 || seq > self.last_seq_of(thread_id) || log_bytes > length {
            return Promise::resolved(Ok(()));
        }
        let file = FoldSnapshotFile {
            version: FOLD_SNAPSHOT_VERSION,
            thread_id: thread_id.to_owned(),
            seq,
            log_bytes,
            written_at: EPOCH_ISO.to_owned(),
            state: serialize_fold_state(state),
            extras,
        };
        self.snapshots.borrow_mut().insert(thread_id.to_owned(), rt::json::to_value(&file));
        Promise::resolved(Ok(()))
    }
    fn load_head(&self, thread_id: &str, _options: LoadHeadOptions) -> Promise<Result<Option<ThreadHead>>> {
        Promise::resolved(Ok(self.heads.borrow().get(thread_id).cloned()))
    }
    fn save_head(&self, head: &ThreadHead) -> Promise<Result<()>> {
        self.heads.borrow_mut().insert(head.id.clone(), head.clone());
        Promise::resolved(Ok(()))
    }
    fn load_binding(&self, thread_id: &str) -> Promise<Result<Option<ProviderSessionBinding>>> {
        if let Some(load_binding) = self.overrides.load_binding.get() {
            return load_binding(thread_id);
        }
        Promise::resolved(Ok(self.bindings.borrow().get(thread_id).cloned()))
    }
    fn upsert_session_binding(&self, input: UpsertSessionBindingInput) -> Promise<Result<ProviderSessionBinding>> {
        let mut bindings = self.bindings.borrow_mut();
        let merged = merge_session_binding(MergeSessionBindingInput {
            thread_id: &input.thread_id,
            existing: bindings.get(&input.thread_id),
            patch: &input.patch,
            fallback_adapter: input.adapter,
            now: EPOCH_ISO,
        });
        bindings.insert(input.thread_id, merged.clone());
        Promise::resolved(Ok(merged))
    }
    fn list_threads(&self) -> Promise<Result<Vec<String>>> {
        if let Some(list_threads) = self.overrides.list_threads.get() {
            return list_threads();
        }
        let ids: IndexSet<String> = self.logs.borrow().keys().chain(self.heads.borrow().keys()).cloned().collect();
        Promise::resolved(Ok(ids.into_iter().collect()))
    }
    fn delete_thread(&self, thread_id: &str) -> Promise<Result<()>> {
        self.logs.borrow_mut().shift_remove(thread_id);
        self.heads.borrow_mut().shift_remove(thread_id);
        self.bindings.borrow_mut().shift_remove(thread_id);
        self.truncated.borrow_mut().shift_remove(thread_id);
        self.snapshots.borrow_mut().shift_remove(thread_id);
        self.receipts.borrow_mut().retain(|_, receipt| receipt.thread_id != thread_id);
        Promise::resolved(Ok(()))
    }
    fn get_receipt(&self, command_id: &str) -> Promise<Result<Option<CommandReceipt>>> {
        Promise::resolved(Ok(self.receipts.borrow().get(command_id).cloned()))
    }
    fn put_receipt(&self, receipt: CommandReceipt) -> Promise<Result<()>> {
        self.receipts.borrow_mut().insert(receipt.command_id.clone(), receipt);
        Promise::resolved(Ok(()))
    }
    fn put_attachment(&self, input: AttachmentPutInput) -> Promise<Result<AttachmentRef>> {
        if let Some(put_attachment) = self.overrides.put_attachment.get() {
            return put_attachment(input);
        }
        let mut attachments = self.attachments.borrow_mut();
        let id = format!("{}-{}", input.thread_id, attachments.len() + 1);
        attachments.insert(id.clone(), input.source_path.clone());
        Promise::resolved(Ok(AttachmentRef::File(FileAttachmentRef {
            r#type: FileType::Is,
            id,
            name: input.name,
            mime_type: input.mime_type,
            size_bytes: 0,
            // Mirrors the real store: the upload reply names the absolute path.
            path: Some(input.source_path),
            origin: rt::Origin::new(),
        })))
    }
    fn resolve_attachment(&self, thread_id: &str, attachment_id: &str) -> Promise<Result<String>> {
        let path = self.attachments.borrow().get(attachment_id).filter(|path| !path.is_empty()).cloned();
        Promise::resolved(path.ok_or_else(|| Error::new(format!("Unknown attachment '{attachment_id}' on thread '{thread_id}'."))))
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
    /// An activity's newest write. A message is not looked for: the fold holds those here.
    fn read_item(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItem>>> {
        let (reading, item_id) = (self.read_all(thread_id), item_id.to_owned());
        rt::spawn(async move {
            Ok(reading.await?.events.iter().rev().find_map(|event| match &event.body {
                DomainEventBody::ThreadActivityAppended(payload) if payload.activity.id == item_id => {
                    Some(ThreadItem::Activity(payload.activity.clone()))
                }
                _ => None,
            }))
        })
    }
    fn read_tool_output(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItemOutputResponse>>> {
        let (reading, item_id) = (self.read_all(thread_id), item_id.to_owned());
        rt::spawn(async move { Ok(join_tool_output(&reading.await?.events, &item_id)) })
    }
    fn read_tool_output_window(
        &self,
        thread_id: &str,
        item_id: &str,
        window: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>> {
        let reading = self.read_tool_output(thread_id, item_id);
        rt::spawn(async move { Ok(reading.await?.map(|joined| tool_output_window(&joined, window))) })
    }
    /// Host updates: another host's thread, read with no write.
    fn read_thread_read_only(&self, thread_id: &str) -> Promise<Result<Option<ForeignThreadRead>>> {
        let head = self.heads.borrow().get(thread_id).cloned();
        if head.is_none() && !self.logs.borrow().contains_key(thread_id) {
            return Promise::resolved(Ok(None));
        }
        let binding = self.bindings.borrow().get(thread_id).cloned();
        Promise::resolved(Ok(Some(ForeignThreadRead { head, binding, events: self.log(thread_id), truncated: false })))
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

/// Appends what the real ingestion does for the events an adapter emits: a turn's start and end and the session's own state as
/// `thread.session-set`, the rest as activity rows.
pub fn translate_turns(ingestion: &FakeIngestion) {
    ingestion.translate.set(Rc::new(|event| {
        let append = |kind: &str, payload: Value| -> AppendableDomainEvent {
            domain_event(&format!("ingest-{}", event.event_id), &event.thread_id, &event.created_at, kind, payload)
        };
        let session = |status: &str, active: Option<&str>| json!({ "session": { "status": status, "activeTurnId": active } });
        let payload = match &event.body {
            RuntimeEventBody::TurnStarted(_) => session("running", event.turn_id.as_deref()),
            RuntimeEventBody::TurnCompleted(payload) => {
                let mut settled = session(if payload.state == RuntimeTurnState::Interrupted { "stopped" } else { "ready" }, None);
                settled["turn"] = json!({ "turnId": event.turn_id });
                settled
            }
            RuntimeEventBody::SessionStateChanged(_) => session("running", None),
            RuntimeEventBody::SessionExited(_) => session("stopped", None),
            _ => {
                let rows = runtime_event_to_activities(event, RuntimeEventToActivitiesOptions::default());
                return rows.iter().map(|row| append("thread.activity-appended", json!({ "activity": json::to_value(row) }))).collect();
            }
        };
        vec![append("thread.session-set", payload)]
    }));
}

impl FakeIngestion {
    /// [`Self::replacement`]'s answer to a method, or this double's own: nothing to do.
    fn hand_over(&self, method: impl FnOnce(Rc<dyn Ingestion>) -> Promise<Result<()>>) -> Promise<Result<()>> {
        let replacement = self.replacement.borrow().clone();
        replacement.map_or_else(|| Promise::resolved(Ok(())), method)
    }
}

impl Ingestion for FakeIngestion {
    fn ingest(&self, event: Rc<RuntimeEvent>) -> Promise<Result<()>> {
        let replacement = self.replacement.borrow().clone();
        if let Some(replacement) = replacement {
            return replacement.ingest(event);
        }
        self.ingested.borrow_mut().push(event.clone());
        let events = self.translate.get().map(|translate| translate(&event)).unwrap_or_default();
        match &self.sink {
            Some(sink) if !events.is_empty() => rt::spawn(sink(&event.thread_id, events)),
            _ => Promise::resolved(Ok(())),
        }
    }
    fn flush_thread(&self, thread_id: &str) -> Promise<Result<()>> {
        self.hand_over(|replacement| replacement.flush_thread(thread_id))
    }
    fn forget(&self, thread_id: &str) -> Promise<Result<()>> {
        self.hand_over(|replacement| replacement.forget(thread_id))
    }
    fn drain(&self, options: IngestionDrainOptions) -> Promise<Result<()>> {
        match self.drain.get() {
            Some(drain) => drain(options),
            None => self.hand_over(|replacement| replacement.drain(options)),
        }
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
    /// Run before `capture_turn_end` answers.
    pub turn_end_gate: Override<dyn Fn() -> Promise<()>>,
    /// Replaces `delete_thread_refs` alone.
    pub delete_thread_refs: Override<dyn Fn(DeleteThreadRefsInput) -> Promise<Result<()>>>,
}

impl FakeCheckpointService {
    fn replacement(&self) -> Option<Rc<dyn CheckpointService>> {
        self.replacement.borrow().clone()
    }
}

/// A clean capture of `turn_count`.
fn capture_of(thread_id: &str, turn_count: i64) -> CaptureResult {
    CaptureResult {
        turn_count,
        r#ref: format!("refs/orquester/checkpoints/{thread_id}/turn/{turn_count}"),
        status: CheckpointStatus::Ready,
        detail: None,
    }
}

impl CheckpointService for FakeCheckpointService {
    fn capture_baseline(&self, input: CaptureBaselineInput) -> Promise<Result<Option<CaptureResult>>> {
        if let Some(capture_baseline) = self.capture_baseline.get() {
            return capture_baseline(input);
        }
        if let Some(replacement) = self.replacement() {
            return replacement.capture_baseline(input);
        }
        let turn_count = input.turn_count.unwrap_or(self.turn_count.get());
        Promise::resolved(Ok(Some(capture_of(&input.thread_id, turn_count))))
    }
    fn capture_turn_end(&self, input: CaptureTurnEndInput) -> Promise<Result<Option<TurnDiffSummary>>> {
        if let Some(replacement) = self.replacement() {
            return replacement.capture_turn_end(input);
        }
        self.turn_end_requests.borrow_mut().push(TurnEndRequest {
            thread_id: input.thread_id.clone(),
            turn_id: input.turn_id.clone(),
            turn_count: input.turn_count,
        });
        // The turn's ordinal when the host names it; the counter otherwise.
        let turn_count = input.turn_count.unwrap_or(self.turn_count.get() + 1);
        self.turn_count.set(self.turn_count.get().max(turn_count));
        let summary = TurnDiffSummary {
            capture: capture_of(&input.thread_id, turn_count),
            turn_id: input.turn_id,
            files: vec![],
            assistant_message_id: input.assistant_message_id,
            completed_at: EPOCH_ISO.to_owned(),
        };
        match self.turn_end_gate.get() {
            Some(gate) => rt::spawn(async move {
                gate().await;
                Ok(Some(summary))
            }),
            None => Promise::resolved(Ok(Some(summary))),
        }
    }
    fn read_turn_diff(&self, input: ReadTurnDiffInput) -> Promise<Result<String>> {
        if let Some(replacement) = self.replacement() {
            return replacement.read_turn_diff(input);
        }
        self.diff_requests.borrow_mut().push(TurnDiffRequest {
            thread_id: input.thread_id,
            from_turn_count: input.from_turn_count,
            to_turn_count: input.to_turn_count,
            ignore_whitespace: input.ignore_whitespace,
        });
        Promise::resolved(Ok(self.diff.borrow().clone()))
    }
    fn prune_above(&self, input: PruneAboveInput) -> Promise<Result<()>> {
        if let Some(replacement) = self.replacement() {
            return replacement.prune_above(input);
        }
        self.pruned.borrow_mut().push(PrunedCheckpoints {
            thread_id: input.thread_id,
            target_turn_count: input.target_turn_count,
            dropped_turn_counts: input.dropped_turn_counts.unwrap_or_default(),
        });
        Promise::resolved(Ok(()))
    }
    fn delete_thread_refs(&self, input: DeleteThreadRefsInput) -> Promise<Result<()>> {
        if let Some(delete_thread_refs) = self.delete_thread_refs.get() {
            return delete_thread_refs(input);
        }
        if let Some(replacement) = self.replacement() {
            return replacement.delete_thread_refs(input);
        }
        Promise::resolved(Ok(()))
    }
    fn assert_rollback_supported(&self, adapter: AgentAdapterId) -> Result<()> {
        if let Some(replacement) = self.replacement() {
            return replacement.assert_rollback_supported(adapter);
        }
        if adapter == AgentAdapterId::Grok {
            return Err(Error::new(format!("{} cannot rewind a conversation.", adapter.as_str())));
        }
        Ok(())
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
    async fn remove(&self, thread_id: &str) -> Result<()> {
        self.entries.borrow_mut().shift_remove(thread_id);
        Ok(())
    }
}

/// The in-memory double every host test uses.
pub fn create_memory_launch_config_store() -> Rc<MemoryLaunchConfigStore> {
    Rc::new(MemoryLaunchConfigStore::default())
}
