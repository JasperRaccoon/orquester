//! What several TS tests of this group each declare for themselves: events written and read as the JSON they are, a thread's rows and heads in the
//! fake store, and the parts of an adapter's context a test only counts or silences.
use orq_agent_host_1::agent_host::services::AppendableDomainEvent;
use orq_agent_host_2::agent_host::orchestration::testing::{FakeThreadStore, ScriptedAdapter, ScriptedAdapterOptions, ScriptedCallKind, TestHost};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AdapterLogger, AgentAdapter, Clock, IdGen, LogDetail, SendTurnInput};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, AgentChatCommandName, DomainEvent, InteractionMode, ModelSelection, RuntimeEvent, ThreadHead,
};
use rt::date::Date;
use rt::abort::AbortSignal;
use rt::{Deferred, Env, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `assert.match(text, pattern)`.
#[macro_export]
macro_rules! assert_matches_re {
    ($text:expr, $pattern:expr) => {
        match &$text {
            text => {
                let text: &str = text.as_ref();
                assert!(rt::re!($pattern).test(text), "{} does not match {text}", $pattern);
            }
        }
    };
}

// Events

/// The runtime event this JSON spells.
pub fn runtime_event(event: Value) -> RuntimeEvent {
    serde_json::from_value(event.clone()).unwrap_or_else(|error| panic!("{error}: {event}"))
}

/// A host-originated domain event, not yet stamped with its `seq`. A payload its type cannot hold is a mistake of the test.
pub fn domain_event(event_id: &str, thread_id: &str, at: &str, r#type: &str, payload: Value) -> AppendableDomainEvent {
    let event = json!({
        "seq": 0, "eventId": event_id, "threadId": thread_id, "type": r#type, "payload": payload, "occurredAt": at,
        "commandId": null, "causationEventId": null, "metadata": {}
    });
    let read: DomainEvent = serde_json::from_value(event).unwrap();
    assert!(read.event_type().is_some(), "{type}: {}", json::stringify(&read));
    read
}

/// One event through the orchestrator's ingestion sink, as ingestion delivers it.
pub async fn ingest<S: ?Sized>(host: &TestHost<S>, thread_id: &str, event_id: &str, r#type: &str, payload: Value) {
    let event = domain_event(event_id, thread_id, &host.clock.now_iso(), r#type, payload);
    host.orchestrator.ingestion_sink(thread_id, vec![event]).await.unwrap();
}

/// `orchestrator.command(threadId, name, body)`.
pub async fn command<S: ?Sized>(host: &TestHost<S>, thread_id: &str, name: AgentChatCommandName, body: Value) {
    host.orchestrator.command(thread_id, name, body).await.unwrap();
}

// The fake store

/// The thread's rows, as JSON, in log order.
pub fn activities(store: &FakeThreadStore, thread_id: &str) -> Vec<Value> {
    let logs = store.logs.borrow();
    let log = logs.get(thread_id).into_iter().flatten();
    log.filter_map(|event| event.as_activity_appended().map(|event| json::to_value(&event.payload.activity))).collect()
}

/// The thread's saved head.
pub fn head_of(store: &FakeThreadStore, thread_id: &str) -> ThreadHead {
    store.heads.borrow().get(thread_id).cloned().expect("the thread has a head")
}

// The scripted adapter

/// A scripted adapter whose next turn id is `turn-<first_turn>`: a provider never reuses an id, so the ones an earlier host handed out are burned, on
/// a thread no test reads.
pub fn adapter_from(first_turn: usize, options: ScriptedAdapterOptions) -> Rc<ScriptedAdapter> {
    let adapter = orq_agent_host_2::agent_host::orchestration::testing::create_scripted_adapter(options);
    for _ in 1..first_turn {
        adapter.send_turn(turn_input("burn", "")).detach();
    }
    adapter
}

pub fn count_calls(adapter: &ScriptedAdapter, kind: ScriptedCallKind) -> usize {
    adapter.calls.borrow().iter().filter(|call| call.kind == kind).count()
}

/// The details of the thread's `sendTurn` calls.
pub fn sends_of(adapter: &ScriptedAdapter, thread_id: &str) -> Vec<Value> {
    let calls = adapter.calls.borrow();
    let sends = calls.iter().filter(|call| call.kind == ScriptedCallKind::SendTurn && call.thread_id.as_deref() == Some(thread_id));
    sends.map(|call| call.detail.clone().unwrap_or_default()).collect()
}

/// `{ threadId, input, attachments: [], interactionMode: "default" }`.
pub fn turn_input(thread_id: &str, input: &str) -> SendTurnInput {
    SendTurnInput {
        thread_id: thread_id.to_owned(),
        input: input.to_owned(),
        attachments: vec![],
        model_selection: None,
        interaction_mode: InteractionMode::Default,
        continuation: None,
    }
}

// An adapter's context

pub fn path_env() -> String {
    rt::env::get("PATH").unwrap_or_default()
}

/// A clock that stands still, its ISO stamp told apart from its epoch time.
pub struct FixedClock(pub &'static str);
impl Clock for FixedClock {
    fn now(&self) -> Date {
        Date::new(0.0)
    }
    fn now_iso(&self) -> String {
        self.0.to_owned()
    }
}

/// `new Date()`.
pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> Date {
        Date::new(rt::time::now_ms() as f64)
    }
    fn now_iso(&self) -> String {
        self.now().to_iso_string().unwrap()
    }
}

/// `e1`, `<prefix>-2`, `u3`.
#[derive(Default)]
pub struct CountedIds(Cell<i64>);
impl CountedIds {
    fn next(&self) -> i64 {
        self.0.set(self.0.get() + 1);
        self.0.get()
    }
}
impl IdGen for CountedIds {
    fn event_id(&self) -> String {
        format!("e{}", self.next())
    }
    fn message_id(&self, prefix: &str) -> String {
        format!("{prefix}-{}", self.next())
    }
    fn uuid(&self) -> String {
        format!("u{}", self.next())
    }
}

/// Every message logged, at any level.
#[derive(Default)]
pub struct LoggedMessages {
    messages: RefCell<Vec<String>>,
    grew: Grew,
}
impl LoggedMessages {
    fn push(&self, message: &str) {
        self.messages.borrow_mut().push(message.to_owned());
        self.grew.tell();
    }
    /// Resolves when a message matching `pattern` is, or was, logged.
    pub async fn logged(&self, pattern: &rt::Regex) {
        while !self.messages.borrow().iter().any(|message| pattern.test(message)) {
            self.grew.wait().await;
        }
    }
}
impl AdapterLogger for LoggedMessages {
    fn debug(&self, message: &str, _: Option<LogDetail<'_>>) {
        self.push(message);
    }
    fn info(&self, message: &str, _: Option<LogDetail<'_>>) {
        self.push(message);
    }
    fn warn(&self, message: &str, _: Option<LogDetail<'_>>) {
        self.push(message);
    }
    fn error(&self, message: &str, _: Option<LogDetail<'_>>) {
        self.push(message);
    }
}

/// Wakes whoever waits for a recorder to hold more.
#[derive(Default)]
struct Grew(RefCell<Vec<Deferred<()>>>);
impl Grew {
    fn tell(&self) {
        for waiter in self.0.take() {
            waiter.resolve(());
        }
    }
    async fn wait(&self) {
        let waiter = Deferred::new();
        self.0.borrow_mut().push(waiter.clone());
        waiter.promise().await;
    }
}

/// JSON recorded in order: an adapter's events, or its raw frames.
#[derive(Default)]
pub struct Recorded {
    rows: RefCell<Vec<Value>>,
    grew: Grew,
}
impl Recorded {
    pub fn push(&self, row: Value) {
        self.rows.borrow_mut().push(row);
        self.grew.tell();
    }
    pub fn all(&self) -> Vec<Value> {
        self.rows.borrow().clone()
    }
    pub fn len(&self) -> usize {
        self.rows.borrow().len()
    }
    /// The rows of one `type`.
    pub fn of(&self, r#type: &str) -> Vec<Value> {
        of(&self.rows.borrow(), r#type)
    }
    pub fn has(&self, predicate: impl Fn(&Value) -> bool) -> bool {
        self.rows.borrow().iter().any(predicate)
    }
    /// The `n`th row (1-based) that `predicate` takes, waiting for it. The bound only tells a hang from a slow machine.
    pub async fn nth(&self, n: usize, predicate: impl Fn(&Value) -> bool, label: &str) -> Value {
        let found = async {
            loop {
                let hit = self.rows.borrow().iter().filter(|row| predicate(row)).nth(n - 1).cloned();
                if let Some(hit) = hit {
                    return hit;
                }
                self.grew.wait().await;
            }
        };
        let found = rt::time::timeout(90_000, found).await;
        found.unwrap_or_else(|| panic!("timed out waiting for {label}; got {}", json::stringify(&self.all())))
    }
    pub async fn wait_for(&self, predicate: impl Fn(&Value) -> bool, label: &str) -> Value {
        self.nth(1, predicate, label).await
    }
    /// The first row of this `type`, waiting for it.
    pub async fn first(&self, r#type: &'static str) -> Value {
        self.wait_for(is(r#type), r#type).await
    }
    /// Records everything `adapter` emits from now on, as the host's one consumer of its stream does; settles at the stream's end.
    pub fn consume(self: &Rc<Self>, adapter: &Rc<dyn AgentAdapter>) -> rt::Promise<()> {
        let (stream, recorded) = (adapter.events(), self.clone());
        rt::spawn(async move {
            while let Some(event) = stream.next().await.unwrap() {
                recorded.push(json::to_value(&event));
            }
        })
    }
    /// Lets the consumer catch up, so this reflects what was emitted.
    pub async fn drain(&self) {
        rt::promise::after_microtasks(50).await;
        rt::promise::tick().await;
        rt::promise::tick().await;
    }
}

/// `event.type === type`.
pub fn is(r#type: &'static str) -> impl Fn(&Value) -> bool + Copy {
    move |event| event["type"] == r#type
}
pub fn of(events: &[Value], r#type: &str) -> Vec<Value> {
    events.iter().filter(|event| event["type"] == r#type).cloned().collect()
}
/// `events.indexOf(event)`: by the event's own id.
pub fn index_of(events: &[Value], event: &Value) -> usize {
    events.iter().position(|other| other["eventId"] == event["eventId"]).expect("the event is one of them")
}
pub fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
/// The field was never there: TS's `=== undefined`.
pub fn absent(value: &Value, field: &str) -> bool {
    value.get(field).is_none()
}

/// `Date.parse(event.createdAt)`.
pub fn created_ms(event: &Value) -> i64 {
    rt::date::parse(text(&event["createdAt"])) as i64
}
/// `${message} ${JSON.stringify(detail ?? null)}` of each warning.
pub fn warnings(events: &[Value]) -> Vec<String> {
    let rows = of(events, "runtime.warning");
    rows.iter().map(|event| format!("{} {}", text(&event["payload"]["message"]), json::stringify(&event["payload"]["detail"]))).collect()
}
/// The rows of one task's roster entry.
pub fn task_rows(events: &[Value], task_id: &str) -> Vec<Value> {
    let of_task = |event: &&Value| text(&event["type"]).starts_with("task.") && event["payload"]["taskId"] == task_id;
    events.iter().filter(of_task).cloned().collect()
}

/// The parts of an [`AdapterContext`] these tests give the same answer to: a fixed clock, counted ids, nothing registered beside the adapter, and `dir`
/// as every directory it asks for.
pub fn adapter_context(dir: &str, bin: Option<String>, env: Env, signal: AbortSignal) -> AdapterContext {
    let (attachments, tmp) = (dir.to_owned(), dir.to_owned());
    AdapterContext {
        logger: Rc::new(LoggedMessages::default()),
        clock: Rc::new(FixedClock("2026-09-21T00:00:00.000Z")),
        ids: Rc::new(CountedIds::default()),
        resolve_attachment_path: {
            let dir = dir.to_owned();
            Rc::new(move |_, _| {
                let path = dir.clone();
                Box::pin(async move { Ok(path) })
            })
        },
        attachments_dir: Rc::new(move |_| attachments.clone()),
        store_attachment: None,
        log_raw_frame: Rc::new(|_, _| {}),
        build_env: Rc::new(move |_| Ok(env.clone())),
        resolve_bin: Rc::new(move |_| {
            let bin = bin.clone();
            Box::pin(async move { Ok(bin) })
        }),
        session_path: Rc::new(path_env),
        tmp_dir: Rc::new(move || tmp.clone()),
        leftover_work_path: None,
        signal,
        session_tools: None,
        boxes: None,
        idle_compaction_mode: None,
        auto_compact_limits: None,
    }
}

/// `{ kind: "system", path }`.
pub fn system_home(path: &str) -> AccountHome {
    AccountHome { kind: AccountHomeKind::System, account_id: None, path: path.to_owned() }
}
pub fn model(model: &str) -> ModelSelection {
    ModelSelection { model: model.to_owned(), ..Default::default() }
}
