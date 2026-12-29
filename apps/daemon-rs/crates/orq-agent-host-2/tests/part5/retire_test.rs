//! Port of apps/daemon/src/agent-host/orchestration/retire.test.ts
//!
//! Host updates, the host side: a retiring host keeps only the threads with live work and releases each one at its first idle
//! moment; a host that boots beside it never touches those threads until it adopts them, and adopts each one exactly as a boot takes in a thread from a
//! stopped host. Fake adapters and the in-memory store; every wait is a drain.
use crate::kit::{always, assert_code, calls, command, continuation_sends, host_event, immediate, log_of, only, runtime, sink, turn};
use indexmap::IndexSet;
use orq_agent_host_2::agent_host::orchestration::testing::scripted_adapter::default_scripted_capabilities;
use orq_agent_host_2::agent_host::orchestration::testing::{
    FakeThreadStore, ScriptedAdapter, ScriptedAdapterOptions, ScriptedCallKind, ScriptedFailure, TestHost, TestHostOptions, TestThreadInput,
    create_recording_logger, create_scripted_adapter, create_test_host,
};
use orq_agent_host_boxes_1::agent_host::adapter::{AgentAdapter, ForkConversationResult, GoalCommandResult, HostGoalCommand, StopSessionOptions};
use orq_agent_host_index_1::agent_host::index::{ThreadIndexOptions, create_thread_index};
use orq_agent_host_ingestion_1::agent_host::ingestion::activities::{RuntimeEventToActivitiesOptions, runtime_event_to_activities};
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::{Orchestrator, ThreadReadOptions, ThreadSubscription};
use orq_agent_host_store_1::agent_host::orchestration::ownership::{EnterThreadOptions, ThreadOwnership, ThreadOwnershipInput, create_thread_ownership};
use orq_agent_host_support_1::agent_host::host_protocol::{ForkHostThreadRequest, HostThreadCreateFields};
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineExceededError};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, AdapterCapabilities, AgentAdapterId, AgentChatCommandName, DomainEvent, RuntimeEvent, ThreadReadResponse, ThreadSessionStatus,
    TurnState,
};
use rt::testing::temp_dir;
use rt::{Deferred, Promise, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

thread_local!(static EVENTS: Cell<i64> = const { Cell::new(0) });
fn next_event() -> i64 {
    EVENTS.set(EVENTS.get() + 1);
    EVENTS.get()
}

type Live = Rc<RefCell<IndexSet<String>>>;

/// A Claude stand-in that wakes the agent for finished background work and knows what still runs.
fn claude() -> (Rc<ScriptedAdapter>, Live) {
    let adapter = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Claude),
        capabilities: Some(AdapterCapabilities {
            wakes_on_background_completion: Some(true),
            supports_task_stop: Some(true),
            ..default_scripted_capabilities()
        }),
        ..Default::default()
    });
    let live = Live::default();
    let running = live.clone();
    adapter.overrides.background_task_live.set(Rc::new(move |_, task_id| Some(running.borrow().contains(task_id))));
    (adapter, live)
}

fn session_payload(status: &str, active_turn_id: Option<&str>) -> Value {
    json!({ "session": { "status": status, "activeTurnId": active_turn_id } })
}

/// The rows a runtime event makes, as ingestion appends them.
fn rows_of(event: &RuntimeEvent, event_id: &str, occurred_at: &str) -> Vec<DomainEvent> {
    let rows = runtime_event_to_activities(event, RuntimeEventToActivitiesOptions::default());
    let append = |row| host_event(event_id, &event.thread_id, "thread.activity-appended", json!({ "activity": json::to_value(&row) }), occurred_at);
    rows.into_iter().map(append).collect()
}

/// The ingestion the real host runs, for the shapes these tests emit.
fn translate(host: &TestHost) {
    host.ingestion.translate.set(Rc::new(|event: &RuntimeEvent| {
        let event_id = format!("ingest-{}", event.event_id);
        let session = |payload| vec![host_event(&event_id, &event.thread_id, "thread.session-set", payload, &event.created_at)];
        match event.event_type().as_str() {
            "turn.started" => session(session_payload("running", event.turn_id.as_deref())),
            "turn.completed" => session(session_payload("ready", None)),
            _ => rows_of(event, &event_id, &event.created_at),
        }
    }));
}

/// One `stopSession`: whether the thread was still owned then.
#[derive(Clone, Debug, PartialEq)]
struct Stop {
    thread_id: String,
    owned_then: bool,
    ended_by_user: bool,
}

struct Scene {
    host: TestHost,
    adapter: Rc<ScriptedAdapter>,
    live: Live,
    consumed: Promise<()>,
    stops: Rc<RefCell<Vec<Stop>>>,
    released: Rc<RefCell<Vec<String>>>,
}

fn emit(host: &TestHost, thread_id: &str, r#type: &str, payload: Value, turn_id: Option<&str>) {
    let mut event = json!({
        "eventId": format!("ev-{}", next_event()), "threadId": thread_id, "createdAt": host.clock.now_iso(), "type": r#type, "payload": payload
    });
    if let Some(turn_id) = turn_id {
        event["turnId"] = json!(turn_id);
    }
    host.adapter.emit(runtime(event));
}

impl Scene {
    fn owned(&self) -> Option<Vec<String>> {
        self.host.orchestrator.owned_thread_ids()
    }
    fn released(&self) -> Vec<String> {
        self.released.borrow().clone()
    }
    /// A turn the provider is running on the thread.
    async fn turn_on(&self, thread_id: &str) -> String {
        turn(&self.host, thread_id, "work").await;
        let turn_id = self.adapter.turn_ids.borrow().last().cloned().unwrap();
        emit(&self.host, thread_id, "turn.started", json!({}), Some(&turn_id));
        self.host.settle().await.unwrap();
        turn_id
    }
    async fn end(&self, thread_id: &str, turn_id: &str) {
        emit(&self.host, thread_id, "turn.completed", json!({ "state": "completed" }), Some(turn_id));
        self.host.settle().await.unwrap();
    }
    async fn finish(&self) {
        self.adapter.close();
        self.consumed.clone().await;
        self.host.stop().await.unwrap();
    }
}

/// Four threads, as a retire finds them: `busy` mid-turn, `fleet` idle while its subagent works on, `waking` idle with a finished subagent the provider
/// has not woken the agent for yet, and `idle` with a live provider session and nothing running.
async fn scene() -> Scene {
    let (adapter, live) = claude();
    let released: Rc<RefCell<Vec<String>>> = Rc::default();
    let told = released.clone();
    let host = create_test_host(TestHostOptions {
        ownership: Some(create_thread_ownership(ThreadOwnershipInput::default())),
        adapters: only(&adapter),
        on_thread_released: Some(Rc::new(move |thread_id| {
            told.borrow_mut().push(thread_id.to_owned());
            Ok(())
        })),
        ..Default::default()
    });
    translate(&host);
    let consumed = host.orchestrator.consume(adapter.clone());
    let stops: Rc<RefCell<Vec<Stop>>> = Rc::default();
    let (seen, original, orchestrator) = (stops.clone(), adapter.original(), Rc::downgrade(&host.orchestrator));
    adapter.overrides.stop_session.set(Rc::new(move |thread_id, options: StopSessionOptions| {
        let owned = orchestrator.upgrade().and_then(|orchestrator| orchestrator.owned_thread_ids());
        seen.borrow_mut().push(Stop {
            thread_id: thread_id.to_owned(),
            owned_then: owned.is_none_or(|owned| owned.iter().any(|id| id == thread_id)),
            ended_by_user: options.ended_by_user == Some(true),
        });
        original.stop_session(thread_id, options)
    }));
    let s = Scene { host, adapter, live, consumed, stops, released };
    for thread_id in ["busy", "fleet", "waking", "idle"] {
        create(&s.host, thread_id, "claude").await;
    }
    s.turn_on("busy").await;
    let fleet_turn = s.turn_on("fleet").await;
    s.live.borrow_mut().insert("agent-fleet".to_owned());
    let launched = |id: &str, title: &str| json!({ "taskId": format!("agent-{id}"), "taskType": "local_agent", "title": title, "toolUseId": format!("toolu_{id}") });
    emit(&s.host, "fleet", "task.started", launched("fleet", "Port the parser"), None);
    s.end("fleet", &fleet_turn).await;
    let waking_turn = s.turn_on("waking").await;
    s.live.borrow_mut().insert("agent-waking".to_owned());
    emit(&s.host, "waking", "task.started", launched("waking", "Write the docs"), None);
    s.end("waking", &waking_turn).await;
    // Its subagent ends later, while no turn runs: a wake the provider owes the agent.
    s.host.clock.advance(60_000);
    s.live.borrow_mut().shift_remove("agent-waking");
    emit(&s.host, "waking", "task.completed", task_completed("waking", "Write the docs", "Done."), None);
    s.host.settle().await.unwrap();
    let idle_turn = s.turn_on("idle").await;
    s.end("idle", &idle_turn).await;
    let waiting: Vec<String> = s.host.orchestrator.pending_wakes().into_iter().map(|wake| wake.thread_id).collect();
    assert_eq!(waiting, ["waking"]);
    s
}

fn task_completed(id: &str, title: &str, summary: &str) -> Value {
    json!({ "taskId": format!("agent-{id}"), "taskType": "local_agent", "title": title, "status": "completed", "summary": summary })
}

async fn create(host: &TestHost, thread_id: &str, ref_id: &str) -> String {
    let input = TestThreadInput { thread_id: Some(thread_id.to_owned()), ref_id: Some(ref_id.to_owned()), ..Default::default() };
    host.create_thread(input).await.unwrap()
}

fn session_status(host: &TestHost, thread_id: &str) -> Option<ThreadSessionStatus> {
    host.store.heads.borrow().get(thread_id).map(|head| head.session.status)
}

fn held_for_handover(host: &TestHost, thread_id: &str) -> bool {
    host.store.heads.borrow()[thread_id].goal_held_for_handover
}

fn foreign(thread_id: &str) -> Option<Rc<ThreadOwnership>> {
    Some(create_thread_ownership(ThreadOwnershipInput { foreign_thread_ids: vec![thread_id.to_owned()] }))
}

async fn read(host: &TestHost, thread_id: &str) -> rt::Result<ThreadReadResponse> {
    host.orchestrator.read_thread(thread_id, None, ThreadReadOptions::default()).await
}

fn enter(host: &TestHost, thread_id: &str) -> Promise<rt::Result<Rc<dyn Fn()>>> {
    host.orchestrator.enter_thread(thread_id, EnterThreadOptions::default())
}

async fn send(host: &TestHost, thread_id: &str, input: &str) -> rt::Result<()> {
    command(host, thread_id, AgentChatCommandName::Turn, json!({ "input": input })).await
}

// POST /retire: the owned set

/// "keeps the threads with a turn, background work or a pending wake, and releases the idle one"
#[rt::test]
async fn keeps_the_threads_with_work_and_releases_the_idle_one() {
    let s = scene().await;
    let host = &s.host;

    assert_eq!(host.orchestrator.retire().await.unwrap(), ["busy", "fleet", "waking"]);
    assert_eq!(s.owned().unwrap(), ["busy", "fleet", "waking"]);
    assert_eq!(host.orchestrator.retire().await.unwrap(), ["busy", "fleet", "waking"], "a second retire answers the same set");

    // The idle thread's session was closed as a restart closes it (cursor kept)
    // while it was still owned, and its session reads stopped before it left.
    assert_eq!(*s.stops.borrow(), [Stop { thread_id: "idle".to_owned(), owned_then: true, ended_by_user: false }]);
    assert_eq!(session_status(host, "idle"), Some(ThreadSessionStatus::Stopped));
    assert_eq!(host.store.bindings.borrow()["idle"].resume_cursor, json!({ "cursor": "turn-4" }), "the cursor stays for the adopter");
    assert_eq!(s.released(), ["idle"]);

    // From now on this host never writes it, and every request for it is refused.
    let log_length = log_of(&host.store, "idle").len();
    assert_code(send(host, "idle", "more").await, "THREAD_NOT_OWNED");
    assert_code(read(host, "idle").await, "THREAD_NOT_OWNED");
    assert_code(enter(host, "idle").await, "THREAD_NOT_OWNED");
    assert_eq!(log_of(&host.store, "idle").len(), log_length, "nothing was appended to the released thread");
    // …nor takes a new thread; a thread it still owns answers as ever.
    let fresh = TestThreadInput { thread_id: Some("fresh".to_owned()), ref_id: Some("claude".to_owned()), ..Default::default() };
    assert_code(host.create_thread(fresh).await, "HOST_RETIRING");
    assert!(matches!(read(host, "busy").await.unwrap(), ThreadReadResponse::Snapshot { .. }));
    s.finish().await;
}

/// "keeps a thread a request is in flight for, and releases it once that request is answered"
#[rt::test]
async fn keeps_a_thread_a_request_is_in_flight_for() {
    let s = scene().await;
    let leave = enter(&s.host, "idle").await.unwrap();
    assert_eq!(s.host.orchestrator.retire().await.unwrap(), ["busy", "fleet", "idle", "waking"]);
    assert_eq!(*s.stops.borrow(), []);
    leave();
    s.host.settle().await.unwrap();
    assert_eq!(s.owned().unwrap(), ["busy", "fleet", "waking"]);
    assert_eq!(s.released(), ["idle"]);
    s.finish().await;
}

// a retiring host releases each thread at its first idle moment

/// "the turn's end, the subagent's end and the wake's turn each release their thread, session closed first"
#[rt::test]
async fn each_end_of_work_releases_its_thread() {
    let s = scene().await;
    let host = &s.host;
    host.orchestrator.retire().await.unwrap();

    s.end("busy", "turn-1").await;
    assert_eq!(s.owned().unwrap(), ["fleet", "waking"], "the turn's end released it");

    // The subagent ends while no turn runs: that is a pending wake, still live work.
    s.live.borrow_mut().shift_remove("agent-fleet");
    emit(host, "fleet", "task.completed", task_completed("fleet", "Port the parser", "Ported."), None);
    host.settle().await.unwrap();
    assert_eq!(s.owned().unwrap(), ["fleet", "waking"], "a wake is owed: the thread stays");

    // The provider's wake turn hands the agent the result, and its end releases the thread.
    for thread_id in ["fleet", "waking"] {
        let wake_turn = format!("wake-{thread_id}");
        emit(host, thread_id, "turn.started", json!({}), Some(&wake_turn));
        host.settle().await.unwrap();
        assert!(s.owned().unwrap().iter().any(|id| id == thread_id), "the wake turn runs here");
        s.end(thread_id, &wake_turn).await;
    }
    assert!(s.owned().unwrap().is_empty());
    assert_eq!(s.released(), ["idle", "busy", "fleet", "waking"]);
    assert!(s.stops.borrow().iter().all(|stop| stop.owned_then && !stop.ended_by_user), "every session closed while still owned, as a restart");
    for thread_id in ["busy", "fleet", "waking"] {
        assert_eq!(session_status(host, thread_id), Some(ThreadSessionStatus::Stopped), "{thread_id}: closed before it was released");
    }
    s.finish().await;
}

/// "a request that arrives during a release waits for it, then is refused"
#[rt::test]
async fn a_request_during_a_release_waits_for_it() {
    let s = scene().await;
    s.host.orchestrator.retire().await.unwrap();
    // Hold the release inside its session close.
    let (close_session, reached) = (Deferred::<()>::new(), Deferred::<()>::new());
    let in_close = reached.promise();
    let stop_session = s.adapter.overrides.stop_session.get().unwrap();
    let closing = close_session.promise();
    s.adapter.overrides.stop_session.set(Rc::new(move |thread_id, options| {
        reached.resolve(());
        let (thread_id, closing, stop_session) = (thread_id.to_owned(), closing.clone(), stop_session.clone());
        rt::spawn(async move {
            closing.await;
            stop_session(&thread_id, options).await
        })
    }));
    emit(&s.host, "busy", "turn.completed", json!({ "state": "completed" }), Some("turn-1"));
    // The release has begun and sits in the session close.
    in_close.await;
    let entering = enter(&s.host, "busy");
    immediate().await;
    assert!(!entering.is_settled(), "the request waits for the release in flight");
    close_session.resolve(());
    assert_code(entering.await, "THREAD_NOT_OWNED");
    s.finish().await;
}

/// "an unretire takes every released thread back"
#[rt::test]
async fn an_unretire_takes_every_released_thread_back() {
    let s = scene().await;
    s.host.orchestrator.retire().await.unwrap();
    assert_eq!(s.host.orchestrator.unretire().await.unwrap(), ["busy", "fleet", "idle", "waking"]);
    assert!(!s.host.orchestrator.is_retiring());
    assert_eq!(s.owned(), None);
    let idle_sends = || calls(&s.adapter, ScriptedCallKind::SendTurn).iter().filter(|call| call.thread_id.as_deref() == Some("idle")).count();
    let sent_before = idle_sends();
    let turn_id = s.turn_on("idle").await;
    s.end("idle", &turn_id).await;
    assert_eq!(idle_sends(), sent_before + 1);
    assert_eq!(create(&s.host, "fresh", "claude").await, "fresh", "creation is back");
    s.finish().await;
}

// A continuing goal (hold, reused)

type HostSlot = Rc<RefCell<Option<Weak<dyn Orchestrator>>>>;

fn goal_updated(objective: &str, status: &str, change: &str) -> Value {
    json!({ "goal": { "objective": objective, "status": status }, "change": change })
}

async fn push_goal(orchestrator: &Rc<dyn Orchestrator>, thread_id: &str, payload: Value) {
    let (n, at) = (next_event(), "2023-11-14T22:13:20.000Z");
    let event = runtime(json!({
        "eventId": format!("retire-goal-{n}"), "threadId": thread_id, "createdAt": at, "type": "thread.goal.updated", "payload": payload
    }));
    orchestrator.ingestion_sink(thread_id, rows_of(&event, &format!("ingest-retire-goal-{n}"), at)).await.unwrap();
}

async fn session_set(host: &TestHost, thread_id: &str, status: &str, active_turn_id: Option<&str>, turn_id: Option<&str>) {
    let mut payload = session_payload(status, active_turn_id);
    if let Some(turn_id) = turn_id {
        payload["turn"] = json!({ "turnId": turn_id });
    }
    let event = host_event(&format!("retire-session-{}", next_event()), thread_id, "thread.session-set", payload, &host.clock.now_iso());
    sink(host, thread_id, vec![event]).await;
    host.settle().await.unwrap();
}

/// A Codex stand-in whose pause and resume land in the fold, as Codex's own goal update does. A pause waits for `land_pause` first, when there is one.
fn codex_host(options: TestHostOptions, land_pause: Option<Promise<()>>) -> TestHost {
    let slot: HostSlot = Rc::default();
    let late = slot.clone();
    let adapter = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Codex),
        capabilities: Some(AdapterCapabilities {
            goals: serde_json::from_value(json!({ "command": "host", "actions": ["pause", "resume", "clear"], "continuesAcrossTurns": true })).unwrap(),
            ..default_scripted_capabilities()
        }),
        goal_command: Some(Rc::new(move |thread_id: &str, command, _| {
            let (late, thread_id, land_pause) = (late.clone(), thread_id.to_owned(), land_pause.clone());
            Box::pin(async move {
                if let (HostGoalCommand::Pause, Some(land_pause)) = (&command, land_pause) {
                    land_pause.await;
                }
                let orchestrator = late.borrow().as_ref().and_then(Weak::upgrade);
                if let Some(orchestrator) = orchestrator
                    && let Some(goal) = orchestrator.summary(&thread_id).map(|summary| json::to_value(&summary)["goal"].clone()).filter(|goal| !goal.is_null())
                {
                    let objective = goal["objective"].as_str().unwrap();
                    if command == HostGoalCommand::Pause {
                        push_goal(&orchestrator, &thread_id, goal_updated(objective, "paused", "paused")).await;
                    } else if command == HostGoalCommand::Resume && goal["status"] == "paused" {
                        push_goal(&orchestrator, &thread_id, goal_updated(objective, "active", "resumed")).await;
                    }
                }
                Ok(GoalCommandResult::default())
            })
        })),
        ..Default::default()
    });
    let host = create_test_host(TestHostOptions { adapters: only(&adapter), ..options });
    *slot.borrow_mut() = Some(Rc::downgrade(&host.orchestrator));
    host
}

/// Every goal command the adapter took, by kind.
fn goal_calls(host: &TestHost) -> Vec<String> {
    let kind = |detail: Option<Value>| detail.unwrap()["kind"].as_str().unwrap().to_owned();
    calls(&host.adapter, ScriptedCallKind::GoalCommand).into_iter().map(|call| kind(call.detail)).collect()
}

async fn goal_thread(host: &TestHost, thread_id: &str) -> String {
    let created = host.create_thread(TestThreadInput {
        thread_id: Some(thread_id.to_owned()),
        ref_id: Some("codex".to_owned()),
        home_path: Some("/homes/acc1".to_owned()),
        ..Default::default()
    });
    let thread_id = created.await.unwrap();
    turn(host, &thread_id, "work").await;
    push_goal(&host.orchestrator, &thread_id, goal_updated("ship it", "active", "set")).await;
    thread_id
}

// a retiring host hands a continuing goal over held

/// "an unretire during the release waits for it, and resumes the held goal here"
#[rt::test]
async fn an_unretire_during_the_release_resumes_the_held_goal() {
    let host = codex_host(TestHostOptions::default(), None);
    let thread_id = goal_thread(&host, "goal").await;
    host.orchestrator.retire().await.unwrap();
    host.settle().await.unwrap();

    let (close_session, reached) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (in_close, closing) = (reached.promise(), close_session.promise());
    let original = host.adapter.original();
    host.adapter.overrides.stop_session.set(Rc::new(move |thread_id, options| {
        reached.resolve(());
        let (thread_id, closing, original) = (thread_id.to_owned(), closing.clone(), original.clone());
        rt::spawn(async move {
            closing.await;
            original.stop_session(&thread_id, options).await
        })
    }));
    let ended = {
        let (host, thread_id) = (host.clone(), thread_id.clone());
        rt::spawn(async move { session_set(&host, &thread_id, "ready", None, None).await })
    };
    in_close.await;
    let unretired = host.orchestrator.unretire();
    close_session.resolve(());
    assert_eq!(unretired.await.unwrap(), ["goal"]);
    ended.await;
    host.settle().await.unwrap();
    assert_eq!(goal_calls(&host), ["pause", "resume"]);
    assert!(!held_for_handover(&host, &thread_id), "the mark is consumed");
    host.stop().await.unwrap();
}

/// "holds the goal at once, releases the thread at the turn's end, and the adopter resumes it"
#[rt::test]
async fn holds_the_goal_and_the_adopter_resumes_it() {
    let host = codex_host(TestHostOptions::default(), None);
    let thread_id = goal_thread(&host, "goal").await;

    assert_eq!(host.orchestrator.retire().await.unwrap(), ["goal"]);
    host.settle().await.unwrap();
    assert_eq!(goal_calls(&host), ["pause"], "held between its turns: the turn running finishes");
    assert!(held_for_handover(&host, &thread_id), "marked for the next host");
    assert_eq!(host.orchestrator.owned_thread_ids().unwrap(), ["goal"], "its turn still runs here");

    session_set(&host, &thread_id, "ready", None, None).await;
    assert!(host.orchestrator.owned_thread_ids().unwrap().is_empty(), "released at the turn boundary");
    assert!(held_for_handover(&host, &thread_id), "the mark went with it");
    host.stop().await.unwrap();

    // The new host booted beside it with the thread foreign: nothing of it is touched…
    let next = codex_host(TestHostOptions { store: Some(host.store.clone()), ownership: foreign(&thread_id), ..Default::default() }, None);
    next.orchestrator.reconcile().await;
    next.settle().await.unwrap();
    assert_eq!(next.adapter.calls.borrow().len(), 0, "the boot reconcile skipped it");
    // …until it adopts it: the held goal's session comes back and the goal is resumed.
    assert!(next.orchestrator.adopt_thread(&thread_id).await.unwrap());
    next.settle().await.unwrap();
    assert_eq!(goal_calls(&next), ["resume"]);
    assert!(!held_for_handover(&next, &thread_id), "the mark is consumed");
    assert!(!next.orchestrator.adopt_thread(&thread_id).await.unwrap(), "a second adopt is a no-op");
    next.stop().await.unwrap();
}

// The host that boots beside a retiring one

/// A thread mid-turn when its host died (no marker): the crash path's input.
async fn crashed_mid_turn(thread_id: &str) -> Rc<FakeThreadStore> {
    let first = create_test_host(TestHostOptions::default());
    create(&first, thread_id, "claude").await;
    turn(&first, thread_id, "long job").await;
    assert_eq!(session_status(&first, thread_id), Some(ThreadSessionStatus::Running));
    first.store.clone()
}

fn fork_request(thread_id: &str) -> ForkHostThreadRequest {
    ForkHostThreadRequest {
        fields: HostThreadCreateFields {
            thread_id: thread_id.to_owned(),
            project_path: "/work/project".to_owned(),
            cwd: "/work/project".to_owned(),
            title: "Test thread (fork)".to_owned(),
            ref_id: "claude".to_owned(),
            account_id: "acc1".to_owned(),
            home: Some(AccountHomeKind::Account),
            ..Default::default()
        },
        ..Default::default()
    }
}

// nothing that is still on its way is released

/// "a continuation waiting to retry its start keeps its thread, and its retry runs here"
#[rt::test(paused)]
async fn a_continuation_waiting_to_retry_keeps_its_thread() {
    let store = crashed_mid_turn("retrying").await;
    let host = create_test_host(TestHostOptions { store: Some(store), continuation_enabled: always(true), ..Default::default() });
    host.adapter.fail_next(ScriptedFailure::StartSession, DeadlineExceededError::new("session-open:claude", 30_000).into());
    host.orchestrator.reconcile().await;
    host.settle().await.unwrap();
    assert_eq!(continuation_sends(&host), 0, "the first start timed out; a retry is armed");
    // The failed start's own end reads as a stopped session: nothing else says work is coming.
    session_set(&host, "retrying", "stopped", None, None).await;

    assert_eq!(host.orchestrator.retire().await.unwrap(), ["retrying"], "the retry is a turn on its way");
    rt::time::advance(30_000).await;
    host.settle().await.unwrap();
    assert_eq!(continuation_sends(&host), 1, "retried on the host that owns it");
    assert_eq!(host.orchestrator.owned_thread_ids().unwrap(), ["retrying"]);
    host.stop().await.unwrap();
}

/// "a goal pause that outlived its deadline keeps its thread until it lands, and then the mark goes with it"
#[rt::test(paused)]
async fn a_late_goal_pause_keeps_its_thread_until_it_lands() {
    let land_pause = Deferred::<()>::new();
    let host = codex_host(TestHostOptions::default(), Some(land_pause.promise()));
    let thread_id = goal_thread(&host, "late").await;
    session_set(&host, &thread_id, "ready", None, None).await;

    let retired = host.orchestrator.retire();
    // The hold's pause is asked for, and runs out of time…
    while goal_calls(&host).is_empty() {
        rt::promise::tick().await;
    }
    rt::time::advance(AGENT_HOST_DEADLINES.goal_pause_ms as u64).await;
    assert_eq!(retired.await.unwrap(), ["late"]);
    host.settle().await.unwrap();
    assert_eq!(host.orchestrator.owned_thread_ids().unwrap(), ["late"], "its pause may land yet: the thread stays");
    // …and lands after all: marked, then released with the mark.
    land_pause.resolve(());
    while !host.logger.entries.borrow().iter().any(|entry| entry.message.contains("late pause landed")) {
        rt::promise::tick().await;
    }
    host.settle().await.unwrap();
    assert!(host.orchestrator.owned_thread_ids().unwrap().is_empty());
    assert!(held_for_handover(&host, &thread_id), "the adopter resumes it");
    host.stop().await.unwrap();
}

/// "a thread the boot left unsettled is still settled on its first load after an unretire"
#[rt::test]
async fn an_unsettled_thread_is_settled_on_its_first_load_after_an_unretire() {
    let first = create_test_host(TestHostOptions::default());
    let thread_id = create(&first, "stranded", "claude").await;
    first.stop().await.unwrap();
    // A message whose send never happened: the boot leaves its settle to the first load.
    let at = first.clock.now_iso();
    let strand = |r#type: &str, payload: Value| {
        let mut logs = first.store.logs.borrow_mut();
        let log = logs.get_mut(&thread_id).unwrap();
        let seq = log.len() as i64 + 1;
        let mut line = host_event(&format!("stranded-{seq}"), &thread_id, r#type, payload, &at);
        line.seq = seq;
        log.push(Rc::new(line));
    };
    strand("thread.message-sent", json!({ "messageId": "user:stranded", "role": "user", "text": "never sent", "streaming": false, "turnId": null }));
    strand("thread.turn-start-requested", json!({ "turnId": null, "messageId": "user:stranded", "interactionMode": "default" }));

    let next = create_test_host(TestHostOptions { store: Some(first.store.clone()), ..Default::default() });
    next.clock.advance(10 * 60_000);
    next.orchestrator.reconcile().await;
    next.settle().await.unwrap();
    assert!(next.orchestrator.retire().await.unwrap().is_empty(), "never loaded: foreign at once");
    next.orchestrator.unretire().await.unwrap();
    let ThreadReadResponse::Snapshot { thread } = read(&next, &thread_id).await.unwrap() else { panic!("a snapshot") };
    assert_eq!(thread.turns.last().map(|turn| turn.state), Some(TurnState::Interrupted), "the settle it was owed ran");
    next.stop().await.unwrap();
}

/// "a thread created or forked while the host retires stays until its creation is done"
#[rt::test]
async fn a_thread_being_forked_while_the_host_retires_stays() {
    let release_fork = Deferred::<()>::new();
    let forked = release_fork.promise();
    let adapter = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Claude),
        fork_conversation: Some(Rc::new(move |_| {
            let forked = forked.clone();
            Box::pin(async move {
                forked.await;
                Ok(ForkConversationResult { resume_cursor: json!({ "cursor": "forked" }) })
            })
        })),
        ..Default::default()
    });
    let host = create_test_host(TestHostOptions { adapters: only(&adapter), ..Default::default() });
    create(&host, "parent", "claude").await;
    turn(&host, "parent", "the question").await;
    session_set(&host, "parent", "ready", None, None).await;

    let forking = host.orchestrator.fork_thread("parent", fork_request("child"));
    // The provider is forking: the child's runtime is loaded, still headless.
    while calls(&adapter, ScriptedCallKind::ForkConversation).is_empty() {
        rt::promise::tick().await;
    }
    assert!(host.orchestrator.retire().await.unwrap().iter().any(|id| id == "child"), "the child being created stays");
    release_fork.resolve(());
    let fork = forking.await.unwrap();
    assert_eq!(fork.head.id, "child", "the fork completed on the host that made it");
    host.stop().await.unwrap();
}

// foreign threads are untouchable until adopted

/// Everything the store holds of a thread, as the bytes it would be.
fn stored(store: &FakeThreadStore, thread_id: &str) -> String {
    json::stringify(&json!({
        "log": json::to_value(&log_of(store, thread_id)),
        "head": json::to_value(&store.heads.borrow().get(thread_id)),
        "binding": json::to_value(&store.bindings.borrow().get(thread_id)),
        "snapshot": store.snapshots.borrow().get(thread_id)
    }))
}

/// "the boot neither reconciles, marks nor starts anything for a foreign thread, and every route refuses it"
#[rt::test]
async fn the_boot_touches_nothing_of_a_foreign_thread() {
    let store = crashed_mid_turn("theirs").await;
    let before = stored(&store, "theirs");
    let host = create_test_host(TestHostOptions {
        store: Some(store.clone()),
        continuation_enabled: always(true),
        ownership: foreign("theirs"),
        ..Default::default()
    });
    host.orchestrator.reconcile().await;
    host.settle().await.unwrap();
    assert!(host.orchestrator.mark_threads_for_continuation().await.unwrap().is_empty(), "a stop marks only its own threads");
    assert_code(read(&host, "theirs").await, "THREAD_NOT_OWNED");
    assert_code(command(&host, "theirs", AgentChatCommandName::Interrupt, json!({})).await, "THREAD_NOT_OWNED");
    assert_code(host.orchestrator.subscribe("theirs", ThreadSubscription::new(Rc::new(|_| {}))).await, "THREAD_NOT_OWNED");
    assert_eq!(host.adapter.calls.borrow().len(), 0, "no session started, stopped or swept for it");
    assert_eq!(stored(&store, "theirs"), before, "not a byte written");
    host.stop().await.unwrap();
}

/// "an adopted crash orphan is resumed as a boot resumes one, once"
#[rt::test]
async fn an_adopted_crash_orphan_is_resumed_once() {
    let store = crashed_mid_turn("crashed").await;
    let (adapter, order) = (create_scripted_adapter(ScriptedAdapterOptions::default()), Rc::new(RefCell::new(Vec::<String>::new())));
    let (swept, watched) = (order.clone(), adapter.clone());
    let host = create_test_host(TestHostOptions {
        store: Some(store),
        adapters: only(&adapter),
        continuation_enabled: always(true),
        ownership: foreign("crashed"),
        stop_foreign_provider_processes: Some(Rc::new(move |thread_id| {
            swept.borrow_mut().push(format!("sweep:{thread_id}:{}", watched.calls.borrow().len()));
            Box::pin(async { Ok(()) })
        })),
        ..Default::default()
    });
    host.orchestrator.reconcile().await;
    host.settle().await.unwrap();
    assert_eq!(continuation_sends(&host), 0);
    assert!(order.borrow().is_empty(), "nothing of a foreign thread is swept at boot");
    assert!(host.orchestrator.adopt_thread("crashed").await.unwrap());
    host.settle().await.unwrap();
    assert_eq!(continuation_sends(&host), 1, "the crash path continued it");
    assert_eq!(*order.borrow(), ["sweep:crashed:0"], "the old owner's processes were stopped before any session started");
    assert_eq!(session_status(&host, "crashed"), Some(ThreadSessionStatus::Running));
    assert!(!host.orchestrator.adopt_thread("crashed").await.unwrap());
    host.settle().await.unwrap();
    assert_eq!(continuation_sends(&host), 1, "idempotent");
    host.stop().await.unwrap();
}

/// "the index catches an adopted thread up from its cursor, never before"
#[rt::test]
async fn the_index_catches_an_adopted_thread_up() {
    let store = crashed_mid_turn("indexed").await;
    let dir = temp_dir("orq-retire-index-");
    let index = create_thread_index(ThreadIndexOptions { file_path: dir.join("index.sqlite"), logger: create_recording_logger(), clock: None });
    let host = create_test_host(TestHostOptions {
        store: Some(store.clone()),
        index: Some(index.clone()),
        ownership: foreign("indexed"),
        ..Default::default()
    });
    host.orchestrator.reconcile().await;
    host.settle().await.unwrap();
    index.drain().await;
    assert!(index.available() && index.cursor("indexed").is_none(), "nothing of a foreign thread is indexed");
    assert!(host.orchestrator.adopt_thread("indexed").await.unwrap());
    host.settle().await.unwrap();
    index.drain().await;
    let last_seq = log_of(&store, "indexed").last().map(|event| event.seq);
    assert_eq!(index.cursor("indexed").map(|cursor| cursor.last_seq), last_seq, "caught up to the log");
    host.stop().await.unwrap();
    index.close();
}

/// "adopting a thread that is gone answers THREAD_NOT_FOUND, never a fresh thread"
#[rt::test]
async fn adopting_a_thread_that_is_gone_answers_not_found() {
    let host = create_test_host(TestHostOptions { ownership: foreign("gone"), ..Default::default() });
    assert_code(host.orchestrator.adopt_thread("gone").await, "THREAD_NOT_FOUND");
    assert!(!host.store.heads.borrow().contains_key("gone"));
    host.stop().await.unwrap();
}

/// "an adopted thread whose old host's stop marked its turn is continued from the marker"
#[rt::test]
async fn an_adopted_marked_turn_is_continued_from_the_marker() {
    let first = create_test_host(TestHostOptions { continuation_enabled: always(true), ..Default::default() });
    create(&first, "handed", "claude").await;
    turn(&first, "handed", "long job").await;
    assert_eq!(first.orchestrator.mark_threads_for_continuation().await.unwrap(), ["handed"]);
    // The teardown's rows: the turn interrupted, the session stopped.
    session_set(&first, "handed", "stopped", None, Some("turn-1")).await;
    first.stop().await.unwrap();
    let host = create_test_host(TestHostOptions {
        store: Some(first.store.clone()),
        continuation_enabled: always(false),
        ownership: foreign("handed"),
        ..Default::default()
    });
    host.orchestrator.reconcile().await;
    assert!(host.orchestrator.adopt_thread("handed").await.unwrap());
    host.settle().await.unwrap();
    assert_eq!(continuation_sends(&host), 1, "the marker alone decides, as at boot");
    assert_eq!(host.store.heads.borrow()["handed"].continue_after_restart, None);
    host.stop().await.unwrap();
}

/// "an adopted thread with a wake its old host left undelivered gets the wake"
#[rt::test]
async fn an_adopted_thread_gets_its_undelivered_wake() {
    let s = scene().await;
    s.finish().await;
    let (adapter, _) = claude();
    let host = create_test_host(TestHostOptions {
        store: Some(s.host.store.clone()),
        continuation_enabled: always(true),
        ownership: foreign("waking"),
        adapters: only(&adapter),
        ..Default::default()
    });
    host.orchestrator.reconcile().await;
    host.settle().await.unwrap();
    let wake_sends = || calls(&adapter, ScriptedCallKind::SendTurn).iter().filter(|call| call.thread_id.as_deref() == Some("waking")).count();
    assert_eq!(wake_sends(), 0);
    assert!(host.orchestrator.adopt_thread("waking").await.unwrap());
    host.settle().await.unwrap();
    assert_eq!(wake_sends(), 1, "the wake is delivered by the adopter");
    host.stop().await.unwrap();
}

/// "forks a foreign parent by reading it in place, and writes only the child"
#[rt::test]
async fn forks_a_foreign_parent_by_reading_it_in_place() {
    let first = create_test_host(TestHostOptions::default());
    create(&first, "parent", "claude").await;
    turn(&first, "parent", "the parent's question").await;
    session_set(&first, "parent", "ready", None, None).await;
    first.stop().await.unwrap();
    let store = first.store.clone();
    let before = stored(&store, "parent");
    let host = create_test_host(TestHostOptions { store: Some(store.clone()), ownership: foreign("parent"), ..Default::default() });
    let fork = host.orchestrator.fork_thread("parent", fork_request("child")).await.unwrap();
    assert_eq!(fork.head.id, "child");
    assert_eq!(fork.lineage.parent_thread_id, "parent");
    assert!(matches!(read(&host, "child").await.unwrap(), ThreadReadResponse::Snapshot { .. }), "the child is this host's");
    assert_eq!(stored(&store, "parent"), before, "the parent was read, never written");
    // And stays foreign.
    assert_code(read(&host, "parent").await, "THREAD_NOT_OWNED");
    host.stop().await.unwrap();
}
