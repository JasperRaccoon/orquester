//! What these files share: commands as JSON bodies, events as ingestion delivers them, and readings of a test host.
pub use indexmap::IndexMap;
pub use orq_agent_host_2::agent_host::orchestration::testing::scripted_adapter::default_scripted_capabilities;
pub use orq_agent_host_2::agent_host::orchestration::testing::{
    ScriptedAdapter, ScriptedAdapterOptions, ScriptedCallKind, ScriptedFailure, TestHost, TestHostOptions, TestThreadInput, create_scripted_adapter,
    create_test_host, create_test_host_on,
};
pub use orq_agent_host_boxes_1::agent_host::adapter::{AgentAdapter, GoalCommandOptions, GoalCommandResult, HostGoalCommand, StopSessionOptions};
pub use orq_agent_host_ingestion_1::agent_host::ingestion::activities::{RuntimeEventToActivitiesOptions, runtime_event_to_activities};
pub use orq_agent_host_orchestration_1::agent_host::orchestration::errors::AgentChatCommandError;
pub use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::HostThreadStore;
pub use orq_agent_host_support_1::agent_host::host_protocol::{SetThreadIdentityRequest, SetThreadIdentityResponse};
pub use orq_api_agent_chat_13::api_pkg::agent_chat::*;
pub use rt::{Deferred, Error, Promise, Result, json::to_value};
pub use serde_json::{Value, json};
pub use std::cell::{Cell, RefCell};
pub use std::rc::Rc;

/// The thread a test makes when it names none.
pub const THREAD: &str = "thread-1";

thread_local!(static SEQ: Cell<i64> = const { Cell::new(0) });
fn next() -> i64 {
    SEQ.set(SEQ.get() + 1);
    SEQ.get()
}
/// A command id nothing used yet.
pub fn cmd() -> String {
    format!("cmd-{}", next())
}
/// An event id nothing used yet.
pub fn event_id() -> String {
    format!("ev-{}", next())
}

fn with_command_id(mut body: Value) -> Value {
    if body.get("commandId").is_none() {
        body["commandId"] = json!(cmd());
    }
    body
}

/// One command, with a fresh `commandId` unless the body has its own. Started at once; nothing is settled after it.
pub fn command<S: ?Sized>(host: &TestHost<S>, thread_id: &str, name: &str, body: Value) -> Promise<Result<orq_api_agent_chat_13::api_pkg::agent_chat::CommandReceiptResponse>> {
    host.orchestrator.command(thread_id, AgentChatCommandName::from_name(name).unwrap(), with_command_id(body))
}
/// One accepted command, then a drain.
pub async fn run<S: ?Sized>(host: &TestHost<S>, thread_id: &str, name: &str, body: Value) {
    command(host, thread_id, name, body).await.unwrap();
    host.settle().await.unwrap();
}
/// One accepted `/turn`, then a drain.
pub async fn say<S: ?Sized>(host: &TestHost<S>, thread_id: &str, input: &str) {
    run(host, thread_id, "turn", json!({ "input": input })).await;
}
/// One account switch.
pub fn set_identity<S: ?Sized>(host: &TestHost<S>, thread_id: &str, request: Value) -> Promise<Result<SetThreadIdentityResponse>> {
    host.orchestrator.set_identity(thread_id, serde_json::from_value(with_command_id(request)).unwrap())
}
pub fn to_acc2() -> Value {
    json!({ "accountId": "acc2", "home": "account", "homePath": "/homes/acc2" })
}

/// An event as ingestion hands it over.
pub fn domain_event<S: ?Sized>(host: &TestHost<S>, thread_id: &str, r#type: &str, payload: Value) -> DomainEvent {
    serde_json::from_value(json!({
        "seq": 0, "eventId": event_id(), "threadId": thread_id, "type": r#type, "payload": payload,
        "occurredAt": host.clock.now_iso(), "commandId": null, "causationEventId": null, "metadata": {},
    }))
    .unwrap()
}
/// One event through the sink. Nothing is settled after it.
pub async fn sink<S: ?Sized>(host: &TestHost<S>, thread_id: &str, r#type: &str, payload: Value) {
    host.orchestrator.ingestion_sink(thread_id, vec![domain_event(host, thread_id, r#type, payload)]).await.unwrap();
}
/// `thread.session-set`: a session leaving `running` settles its turn (§5.1).
pub async fn session_set<S: ?Sized>(host: &TestHost<S>, thread_id: &str, session: Value) {
    sink(host, thread_id, "thread.session-set", json!({ "session": session })).await;
}
/// The provider finished its turn; the child stays live. Then a drain.
pub async fn complete_turn<S: ?Sized>(host: &TestHost<S>, thread_id: &str) {
    session_set(host, thread_id, json!({ "status": "ready", "activeTurnId": null })).await;
    host.settle().await.unwrap();
}
/// One activity through the sink: `fields` over an info row of no turn made now.
pub async fn activity<S: ?Sized>(host: &TestHost<S>, thread_id: &str, fields: Value) {
    sink(host, thread_id, "thread.activity-appended", json!({ "activity": activity_row(host, fields) })).await;
}
pub fn activity_row<S: ?Sized>(host: &TestHost<S>, fields: Value) -> Value {
    let now = host.clock.now_iso();
    let mut row = json!({ "kind": "activity", "tone": "info", "payload": null, "turnId": null, "createdAt": now, "updatedAt": now });
    for (key, value) in fields.as_object().unwrap() {
        row[key] = value.clone();
    }
    row
}
/// An approval card, parked the way ingestion parks one.
pub async fn open_approval<S: ?Sized>(host: &TestHost<S>, thread_id: &str, request_id: &str) {
    activity(
        host,
        thread_id,
        json!({
            "id": format!("approval:{request_id}"), "tone": "approval", "activityKind": "approval.requested", "summary": "Run a command?",
            "payload": { "requestId": request_id, "requestKind": "command" },
        }),
    )
    .await;
}

/// The thread's log.
pub fn log(host: &TestHost, thread_id: &str) -> Vec<Rc<DomainEvent>> {
    host.store.logs.borrow().get(thread_id).cloned().unwrap_or_default()
}
/// Every activity the log holds.
pub fn activities(host: &TestHost, thread_id: &str) -> Vec<Rc<ThreadActivityItem>> {
    log(host, thread_id).iter().filter_map(|event| Some(event.as_activity_appended()?.payload.activity.clone())).collect()
}
/// Every message event the log holds.
pub fn messages(host: &TestHost, thread_id: &str) -> Vec<ThreadMessageSentPayload> {
    log(host, thread_id).iter().filter_map(|event| Some(event.as_message_sent()?.payload.clone())).collect()
}
/// `heads.get(id)`.
pub fn head(host: &TestHost, thread_id: &str) -> ThreadHead {
    host.store.heads.borrow().get(thread_id).cloned().unwrap()
}
/// The thread's snapshot.
pub async fn snapshot<S: ?Sized>(host: &TestHost<S>, thread_id: &str) -> Rc<ThreadSnapshotPayload> {
    match host.orchestrator.read_thread(thread_id, None, Default::default()).await.unwrap() {
        ThreadReadResponse::Snapshot { thread } => thread,
        other => panic!("not a snapshot: {other:?}"),
    }
}
/// The host summary as the wire has it.
pub fn summary<S: ?Sized>(host: &TestHost<S>, thread_id: &str) -> Value {
    host.orchestrator.summary(thread_id).map_or(Value::Null, |summary| to_value(&summary))
}

/// The details of every call of that kind; `null` where none was recorded.
pub fn calls_of(adapter: &ScriptedAdapter, kind: ScriptedCallKind) -> Vec<Value> {
    adapter.calls.borrow().iter().filter(|call| call.kind == kind).map(|call| call.detail.clone().unwrap_or(Value::Null)).collect()
}
/// The kinds called, of those listed, in order.
pub fn call_order(adapter: &ScriptedAdapter, of: &[ScriptedCallKind]) -> Vec<String> {
    let calls = adapter.calls.borrow();
    let named = calls.iter().filter(|call| of.contains(&call.kind)).map(|call| match call.kind {
        ScriptedCallKind::GoalCommand => format!("goalCommand:{}", call.detail.as_ref().unwrap()["kind"].as_str().unwrap()),
        kind => kind.as_str().to_owned(),
    });
    named.collect()
}
/// The goal commands the provider was sent, in order.
pub fn goal_calls(adapter: &ScriptedAdapter) -> Vec<String> {
    calls_of(adapter, ScriptedCallKind::GoalCommand).iter().map(|command| command["kind"].as_str().unwrap().to_owned()).collect()
}

/// The refusal a command failed with.
#[track_caller]
pub fn refusal<T: std::fmt::Debug>(result: Result<T>) -> AgentChatCommandError {
    let error = result.expect_err("the command was accepted");
    error.downcast_ref::<AgentChatCommandError>().unwrap_or_else(|| panic!("not a command error: {error:?}")).clone()
}
/// Its code, as the wire has it.
#[track_caller]
pub fn refused<T: std::fmt::Debug>(result: Result<T>) -> &'static str {
    refusal(result).code.as_str()
}

/// `setImmediate`: everything already settled has run its course.
pub async fn immediate() {
    for _ in 0..20 {
        rt::promise::tick().await;
    }
}
/// Yield until `done()` holds: never a timed sleep (§9).
#[track_caller]
pub fn until(done: impl Fn() -> bool) -> impl Future<Output = ()> {
    let caller = std::panic::Location::caller();
    async move {
        for _ in 0..100 {
            if done() {
                return;
            }
            immediate().await;
        }
        panic!("the condition never held ({caller})");
    }
}

/// Moves the timers and the event clock together, to so many ms after it was made.
pub struct ClockFrom {
    host: TestHost,
    start: i64,
    elapsed: Cell<i64>,
}
pub fn clock_from(host: &TestHost) -> ClockFrom {
    ClockFrom { host: host.clone(), start: now_ms(host), elapsed: Cell::new(0) }
}
impl ClockFrom {
    pub async fn at(&self, ms: i64) {
        self.host.clock.set(self.start + ms);
        rt::time::advance((ms - self.elapsed.replace(ms)) as u64).await;
        self.host.settle().await.unwrap();
    }
}
/// The event clock.
pub fn now_ms<S: ?Sized>(host: &TestHost<S>) -> i64 {
    host.clock.now().ms().unwrap()
}

/// A replaced adapter method held open: the test sees it reached, then lets it go on.
#[derive(Clone, Default)]
pub struct Gate {
    open: Deferred<()>,
    reached: Rc<Cell<bool>>,
}
impl Gate {
    pub fn release(&self) {
        self.open.resolve(());
    }
    pub fn reached(&self) -> bool {
        self.reached.get()
    }
    /// Marks it reached; what it answers settles on [`Self::release`].
    pub fn pass(&self) -> Promise<()> {
        self.reached.set(true);
        self.open.promise()
    }
}
/// Holds every `start_session` open.
pub fn gate_start(host: &TestHost) -> Gate {
    let (gate, original) = (Gate::default(), host.adapter.original());
    let held = gate.clone();
    host.adapter.overrides.start_session.set(Rc::new(move |input| {
        let (passed, original) = (held.pass(), original.clone());
        rt::spawn(async move {
            passed.await;
            original.start_session(input).await
        })
    }));
    gate
}
/// Holds every `send_turn` of `thread_id` open.
pub fn gate_send(host: &TestHost, thread_id: &str) -> Gate {
    let (gate, original, thread_id) = (Gate::default(), host.adapter.original(), thread_id.to_owned());
    let held = gate.clone();
    host.adapter.overrides.send_turn.set(Rc::new(move |input| {
        if input.thread_id != thread_id {
            return original.send_turn(input);
        }
        let (passed, original) = (held.pass(), original.clone());
        rt::spawn(async move {
            passed.await;
            original.send_turn(input).await
        })
    }));
    gate
}
/// Holds every `compact` open.
pub fn gate_compact(host: &TestHost) -> Gate {
    let (gate, original) = (Gate::default(), host.adapter.original());
    let held = gate.clone();
    host.adapter.overrides.compact.set(Rc::new(move |thread_id| {
        let (passed, original, thread_id) = (held.pass(), original.clone(), thread_id.to_owned());
        rt::spawn(async move {
            passed.await;
            original.compact(&thread_id).await
        })
    }));
    gate
}

/// Codex's capability (goals §4.5).
pub fn host_goals() -> AdapterGoalSupport {
    support(json!({ "command": "host", "actions": ["pause", "resume", "clear"], "continuesAcrossTurns": true }))
}
/// Claude's capability: `/goal` is the CLI's to parse, and its goal runs inside one turn.
pub fn provider_goals() -> AdapterGoalSupport {
    support(json!({ "command": "provider", "actions": ["continue", "clear"], "continuesAcrossTurns": false }))
}
fn support(value: Value) -> AdapterGoalSupport {
    serde_json::from_value(value).unwrap()
}
/// A scripted adapter with these goals.
pub fn goal_adapter(id: AgentAdapterId, goals: Option<AdapterGoalSupport>, options: ScriptedAdapterOptions) -> Rc<ScriptedAdapter> {
    let capabilities = Some(AdapterCapabilities { goals, ..default_scripted_capabilities() });
    create_scripted_adapter(ScriptedAdapterOptions { id: Some(id), capabilities, ..options })
}
/// A goal command that answers so.
pub fn answers(result: impl Fn(&HostGoalCommand) -> Result<GoalCommandResult> + 'static) -> Option<orq_agent_host_2::agent_host::orchestration::testing::scripted_adapter::ScriptedGoalCommand> {
    Some(Rc::new(move |_, command, _| {
        let result = result(&command);
        Box::pin(async move { result })
    }))
}
/// These adapters, the first being the host's.
pub fn adapters(adapters: &[&Rc<ScriptedAdapter>]) -> IndexMap<AgentAdapterId, Rc<ScriptedAdapter>> {
    adapters.iter().map(|adapter| (adapter.id(), (*adapter).clone())).collect()
}
/// A thread on this registry entry, otherwise the kit's.
pub fn on(ref_id: &str) -> TestThreadInput {
    TestThreadInput { ref_id: Some(ref_id.to_owned()), ..Default::default() }
}
/// The same, by this id.
pub fn named(thread_id: &str, ref_id: &str) -> TestThreadInput {
    TestThreadInput { thread_id: Some(thread_id.to_owned()), ..on(ref_id) }
}

/// A runtime event from its JSON.
pub fn runtime_event(value: Value) -> RuntimeEvent {
    serde_json::from_value(value).unwrap_or_else(|error| panic!("{error}"))
}
/// An adapter's `thread.goal.updated`, through the real ingestion mapping (goals §4.3).
pub async fn push_goal(host: &TestHost, thread_id: &str, payload: Value) {
    let event = runtime_event(json!({
        "eventId": event_id(), "threadId": thread_id, "createdAt": host.clock.now_iso(), "type": "thread.goal.updated", "payload": payload,
    }));
    let rows = runtime_event_to_activities(&event, RuntimeEventToActivitiesOptions::default());
    let events = rows.iter().map(|row| domain_event(host, thread_id, "thread.activity-appended", json!({ "activity": row }))).collect();
    host.orchestrator.ingestion_sink(thread_id, events).await.unwrap();
}
/// The summary's goal: `null` when it names none.
pub fn goal_of(host: &TestHost, thread_id: &str) -> Value {
    summary(host, thread_id)["goal"].clone()
}
/// `summary.goal.continuing`, when there is a goal.
pub fn continuing(host: &TestHost, thread_id: &str) -> Option<bool> {
    goal_of(host, thread_id)["continuing"].as_bool()
}
/// A goal "ship it" as the summary names it.
pub fn ship_it(status: &str, continuing: bool) -> Value {
    json!({ "objective": "ship it", "status": status, "continuing": continuing })
}
/// The payload that moves "ship it" to a status.
pub fn goal_set(status: &str, change: &str) -> Value {
    json!({ "goal": { "objective": "ship it", "status": status }, "change": change })
}
/// The payload that ends "ship it".
pub fn goal_ended(change: &str, status: &str) -> Value {
    json!({ "goal": null, "change": change, "previous": { "objective": "ship it", "status": status } })
}
