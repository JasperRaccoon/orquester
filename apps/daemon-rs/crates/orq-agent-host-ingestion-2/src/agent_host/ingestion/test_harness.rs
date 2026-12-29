//! Port of apps/daemon/src/agent-host/ingestion/test-harness.ts
//!
//! Deterministic seams for the ingestion tests (wait on events, never on sleeps). Nothing here is used at runtime: it exists so every
//! batching threshold, every coalescing window and every flush point is asserted against controlled timestamps and a paused clock.
use super::{IngestionOptions, IngestionSink, create_ingestion};
use orq_agent_host_1::agent_host::services::{AppendableDomainEvent, IngestionDrainOptions, LiveBackgroundTask, LivenessRegistry, TaskLivenessProbe};
use orq_agent_host_boxes_1::agent_host::adapter::{Clock, IdGen};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    BackgroundLiveness, DomainEvent, DomainEventBase, DomainEventOf, ProviderRefs, RuntimeEvent, RuntimeEventBase, RuntimeEventBody, RuntimeEventRaw,
    ThreadActivityAppendedPayload, ThreadFoldState, ThreadMessageSentPayload, apply_domain_event, create_empty_thread_state,
};
use rt::date::Date;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

/// A clock that moves only with [`Self::advance`]. The timers have their own: a test advances both.
#[derive(Debug)]
pub struct FakeClock {
    ms: Cell<f64>,
}
impl FakeClock {
    /// `None` is `2026-09-21T10:00:00.000Z`.
    pub fn new(start_iso: Option<&str>) -> Rc<Self> {
        Rc::new(Self { ms: Cell::new(rt::date::parse(start_iso.unwrap_or("2026-09-21T10:00:00.000Z"))) })
    }
    pub fn advance(&self, ms: i64) {
        self.ms.set(self.ms.get() + ms as f64);
    }
}
impl Clock for FakeClock {
    fn now(&self) -> Date {
        Date::new(self.ms.get())
    }
    fn now_iso(&self) -> String {
        // An unparsable start is a mistake of the test, which TS answers with a RangeError.
        self.now().to_iso_string().expect("FakeClock: an invalid start")
    }
}

struct CounterIdGen {
    prefix: String,
    n: Cell<i64>,
}
impl CounterIdGen {
    fn next(&self) -> i64 {
        self.n.set(self.n.get() + 1);
        self.n.get()
    }
}
impl IdGen for CounterIdGen {
    fn event_id(&self) -> String {
        format!("{}{}", self.prefix, self.next())
    }
    fn message_id(&self, prefix: &str) -> String {
        format!("{prefix}{}", self.next())
    }
    fn uuid(&self) -> String {
        format!("{}-uuid-{}", self.prefix, self.next())
    }
}

/// `e1`, `e2`, …, one counter for the three kinds of id. `None` is `e`.
pub fn counter_id_gen(prefix: Option<&str>) -> Rc<dyn IdGen> {
    Rc::new(CounterIdGen { prefix: prefix.unwrap_or("e").to_owned(), n: Cell::new(0) })
}

/// One sink call.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedBatch {
    pub thread_id: String,
    pub events: Vec<AppendableDomainEvent>,
}

/// One recorded event of a known type, owned: TS's `Extract<AppendableDomainEvent, { type: … }>`. Derefs to the envelope.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedEvent<P> {
    pub base: DomainEventBase,
    pub payload: P,
}
impl<P> Deref for RecordedEvent<P> {
    type Target = DomainEventBase;
    fn deref(&self) -> &DomainEventBase {
        &self.base
    }
}

/// A sink that records batches and preserves the order it was called in.
#[derive(Debug, Default)]
pub struct RecordingSink {
    pub batches: RefCell<Vec<RecordedBatch>>,
}
impl RecordingSink {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }
    /// The sink to hand to `IngestionOptions::sink`: it has recorded when the call returns.
    pub fn sink(self: &Rc<Self>) -> IngestionSink {
        let me = self.clone();
        Rc::new(move |thread_id, events| {
            me.batches.borrow_mut().push(RecordedBatch { thread_id: thread_id.to_owned(), events });
            Box::pin(async { Ok(()) })
        })
    }
    /// Every event, across the batches.
    pub fn events(&self) -> Vec<AppendableDomainEvent> {
        self.batches.borrow().iter().flat_map(|batch| batch.events.iter().cloned()).collect()
    }
    /// The `type` of each.
    pub fn types(&self) -> Vec<String> {
        self.events().iter().map(|event| event.type_name().to_owned()).collect()
    }
    /// The events of one type, named by its accessor: `sink.of_type(DomainEvent::as_session_set)`.
    pub fn of_type<P: Clone>(&self, view: impl for<'a> Fn(&'a DomainEvent) -> Option<DomainEventOf<'a, P>>) -> Vec<RecordedEvent<P>> {
        self.events()
            .iter()
            .filter_map(|event| view(event).map(|event| RecordedEvent { base: event.base.clone(), payload: event.payload.clone() }))
            .collect()
    }
    /// The `thread.activity-appended` events.
    pub fn activities(&self) -> Vec<RecordedEvent<ThreadActivityAppendedPayload>> {
        self.of_type(DomainEvent::as_activity_appended)
    }
    /// The `activityKind` of each.
    pub fn activity_kinds(&self) -> Vec<String> {
        self.activities().iter().map(|event| event.payload.activity.activity_kind.to_string()).collect()
    }
    /// The `thread.message-sent` events.
    pub fn messages(&self) -> Vec<RecordedEvent<ThreadMessageSentPayload>> {
        self.of_type(DomainEvent::as_message_sent)
    }
    /// Forgets every batch.
    pub fn reset(&self) {
        self.batches.borrow_mut().clear();
    }
}

/// Minimal registry for tests that do not observe background work.
#[derive(Clone, Copy, Debug, Default)]
pub struct RecordingLiveness;
impl LivenessRegistry for RecordingLiveness {
    fn observe(&self, _event: &RuntimeEvent) {}
    fn liveness(&self, _thread_id: &str) -> Option<BackgroundLiveness> {
        None
    }
    fn live_tasks(&self, _thread_id: &str) -> Vec<LiveBackgroundTask> {
        Vec::new()
    }
    fn set_probe(&self, _probe: Option<TaskLivenessProbe>) {}
    fn clear(&self, _thread_id: &str) {}
}

/// What [`runtime_event`] sets on the envelope. `None` keeps the default: `re<n>`, `t1`, `2026-09-21T10:00:00.000Z`, the rest absent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuntimeEventOverrides {
    pub event_id: Option<String>,
    pub thread_id: Option<String>,
    pub created_at: Option<String>,
    pub turn_id: Option<String>,
    pub item_id: Option<String>,
    pub request_id: Option<String>,
    pub agent_id: Option<String>,
    pub provider_refs: Option<ProviderRefs>,
    pub raw: Option<RuntimeEventRaw>,
}

thread_local!(static EVENT_COUNTER: Cell<i64> = const { Cell::new(0) });

/// Build a runtime event with sane defaults; every test overrides what it cares about.
pub fn runtime_event(body: RuntimeEventBody, overrides: RuntimeEventOverrides) -> Rc<RuntimeEvent> {
    let n = EVENT_COUNTER.get() + 1;
    EVENT_COUNTER.set(n);
    let RuntimeEventOverrides { event_id, thread_id, created_at, turn_id, item_id, request_id, agent_id, provider_refs, raw } = overrides;
    let base = RuntimeEventBase {
        event_id: event_id.unwrap_or_else(|| format!("re{n}")),
        thread_id: thread_id.unwrap_or_else(|| "t1".to_owned()),
        created_at: created_at.unwrap_or_else(|| "2026-09-21T10:00:00.000Z".to_owned()),
        turn_id,
        item_id,
        request_id,
        agent_id,
        provider_refs,
        raw,
    };
    Rc::new(RuntimeEvent::new(base, body))
}

/// [`runtime_event`] with the `type` and `payload` as TS writes them. A payload its type cannot hold is a mistake of the test: it panics.
pub fn runtime_event_json(r#type: &str, payload: serde_json::Value, overrides: RuntimeEventOverrides) -> Rc<RuntimeEvent> {
    let body = serde_json::from_value(serde_json::json!({ "type": r#type, "payload": payload }));
    runtime_event(body.unwrap_or_else(|error| panic!("{type}: {error}")), overrides)
}

/// An `item.*` payload of an `agentMessage` whose phase is as Codex's live normaliser reports it: in `detail` AND in `data.phase`.
pub fn codex_phase(phase: &str) -> serde_json::Value {
    let data = serde_json::json!({ "phase": phase, "delivery": null, "questions": null });
    serde_json::json!({ "itemType": "assistant_message", "detail": phase, "data": data })
}

/// What a fresh ingestion appends for `events`, once drained.
pub async fn ingested(events: impl IntoIterator<Item = Rc<RuntimeEvent>>) -> Vec<AppendableDomainEvent> {
    let sink = RecordingSink::new();
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(FakeClock::new(None)),
        id_gen: Some(counter_id_gen(None)),
        ..IngestionOptions::new(sink.sink(), Rc::new(RecordingLiveness))
    });
    for event in events {
        ingestion.ingest(event).await.expect("ingest");
    }
    ingestion.drain(IngestionDrainOptions::default()).await.expect("drain");
    sink.events()
}

/// The log these appended events make, sequenced the way the store does. `thread.created` is the host's, not ingestion's, so it is prepended
/// here: ingestion only ever runs on a thread that already exists.
pub fn appended_log(events: &[AppendableDomainEvent]) -> Vec<DomainEvent> {
    let thread_id = events.first().map_or("t1", |event| event.thread_id.as_str());
    let created: DomainEvent = serde_json::from_value(serde_json::json!({
        "seq": 1, "eventId": "created", "threadId": thread_id, "occurredAt": "2026-09-21T09:59:00.000Z", "commandId": null,
        "causationEventId": null, "metadata": {}, "type": "thread.created",
        "payload": {
            "projectPath": "/w/p", "cwd": "/w/p", "title": "New thread", "adapter": "claude", "refId": "claude", "accountId": "acc1",
            "home": "system", "modelSelection": { "model": "sonnet" }, "runtimeMode": "approval-required",
        },
    }))
    .expect("thread.created");
    let mut log = vec![created];
    for (mut event, seq) in events.iter().cloned().zip(2..) {
        event.seq = seq;
        log.push(event);
    }
    log
}

/// The thread [`appended_log`] folds to, by the real fold.
pub fn fold_appended(events: &[AppendableDomainEvent]) -> ThreadFoldState {
    appended_log(events).iter().fold(create_empty_thread_state(), apply_domain_event)
}

/// The next [`runtime_event`] is `re1` again.
pub fn reset_runtime_event_counter() {
    EVENT_COUNTER.set(0);
}

/// Let the per-thread sink chain run: a batch timer fires synchronously, but the sink call it triggers is a later task. TS's `setImmediate`:
/// everything ready runs first. It moves no clock.
pub async fn settle() {
    rt::promise::after_microtasks(200).await;
}
