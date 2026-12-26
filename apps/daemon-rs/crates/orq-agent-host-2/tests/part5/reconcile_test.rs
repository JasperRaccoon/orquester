//! Port of apps/daemon/src/agent-host/orchestration/reconcile.test.ts
//!
//! §3.3 reconcile, asserted headlessly (spec §9: "tested headlessly, not only by restarting a real daemon"). Every restart flavour is driven through a
//! scripted adapter and a temporary in-memory store; the assertions are on the resulting head and on which continuation call the adapter received, and on
//! what a thread's first load closes of the work a dead process left open (one of those on the real store, for what reaches the disk), when a turn that
//! process was running ends (its last write, never the restart), and the launch ids a first load gives the agents an older host launched with none. The late
//! rows those closings write stretch an old turn's range in the thread index, and so does a background agent's late completion: the "Load older" walks over a
//! real index are in `history` below, a rewind that keeps such a turn among them, whose late rows past the rewind's cut stay on a page once the window evicts
//! them.
mod history;

use crate::kit::{activity_of, always, calls, command, continuation_sends, head_of, host_event, log_of, only, runtime, sink, start_session, turn};
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_1::agent_host::services::{SaveFoldSnapshotInput, ThreadStore};
use orq_agent_host_2::agent_host::orchestration::testing::scripted_adapter::default_scripted_capabilities;
use orq_agent_host_2::agent_host::orchestration::testing::{
    FakeThreadStore, ScriptedAdapter, ScriptedAdapterOptions, ScriptedCallKind, ScriptedFailure, TestHost, TestHostOptions, TestThreadInput,
    create_scripted_adapter, create_test_host, create_test_host_on,
};
use orq_agent_host_boxes_1::agent_host::adapter::AgentAdapter;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::{HostThreadStore, ThreadReadOptions};
use orq_agent_host_store_1::agent_host::store::{ThreadStoreOptions, create_thread_store};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, AgentChatCommandName, ContinueAfterRestart, DomainEvent, DomainEventBody, ProviderSessionStatus, RosterOptions,
    ThreadActivityItem, ThreadHead, ThreadItem, ThreadReadResponse, ThreadSessionStatus, ThreadSnapshotPayload, Turn, TurnState, derive_pending_requests,
    fold_subagent_activities, fold_thread, open_work_of,
};
use rt::testing::temp_dir;
use rt::{Error, Promise, date, json};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
/// When a sunk event says it happened.
const SUNK_AT: &str = "2026-09-24T10:00:00.000Z";

/// The host after `store`'s, its continuation opt-in answering `continues`.
fn host_on(store: &Rc<FakeThreadStore>, continues: Option<bool>) -> TestHost {
    create_test_host(TestHostOptions { store: Some(store.clone()), continuation_enabled: continues.and_then(always), ..Default::default() })
}

fn new_host(continues: Option<bool>) -> TestHost {
    create_test_host(TestHostOptions { continuation_enabled: continues.and_then(always), ..Default::default() })
}

async fn thread(host: &TestHost) -> String {
    host.create_thread(TestThreadInput::default()).await.unwrap()
}

async fn thread_named(host: &TestHost, thread_id: &str) -> String {
    host.create_thread(TestThreadInput { thread_id: Some(thread_id.to_owned()), ..Default::default() }).await.unwrap()
}

/// The boot reconcile, settled.
async fn boot<S: ?Sized>(host: &TestHost<S>) {
    host.orchestrator.reconcile().await;
    host.settle().await.unwrap();
}

/// Build a thread that was mid-turn when the host died.
async fn thread_in_flight() -> (Rc<FakeThreadStore>, String, TestHost) {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    turn(&first, &thread_id, "long job").await;
    // The head is persisted with `status: running` and an active turn.
    let head = head_of(&first.store, &thread_id);
    assert_eq!(head.session.status, ThreadSessionStatus::Running);
    assert_eq!(head.session.active_turn_id.as_deref(), Some("turn-1"));
    (first.store.clone(), thread_id, first)
}

fn status_of(store: &FakeThreadStore, thread_id: &str) -> ThreadSessionStatus {
    head_of(store, thread_id).session.status
}

fn marker_of(store: &FakeThreadStore, thread_id: &str) -> Option<ContinueAfterRestart> {
    head_of(store, thread_id).continue_after_restart
}

fn edit_head(store: &FakeThreadStore, thread_id: &str, edit: impl FnOnce(&mut ThreadHead)) {
    edit(store.heads.borrow_mut().get_mut(thread_id).expect("the head was persisted"));
}

fn set_marker(store: &FakeThreadStore, thread_id: &str, marker: ContinueAfterRestart) {
    edit_head(store, thread_id, |head| head.continue_after_restart = Some(marker));
}

/// A marker nobody stamped, as an older host wrote it.
fn unstamped(turn_id: &str) -> ContinueAfterRestart {
    ContinueAfterRestart { turn_id: turn_id.to_owned(), ..Default::default() }
}

fn stamped(turn_id: &str, marked_at: String) -> ContinueAfterRestart {
    ContinueAfterRestart { marked_at: Some(marked_at), ..unstamped(turn_id) }
}

fn sends(host: &TestHost) -> usize {
    calls(&host.adapter, ScriptedCallKind::SendTurn).len()
}

fn length_of(store: &FakeThreadStore, thread_id: &str) -> usize {
    log_of(store, thread_id).len()
}

/// Count every read of a thread's LOG the store serves, per thread: the cost the lazy boot (design 2026-09-23, A1) exists to avoid. Installed on the store
/// the next host is built on, before it is built.
fn count_log_reads(store: &FakeThreadStore) -> Rc<RefCell<IndexMap<String, i64>>> {
    let reads: Rc<RefCell<IndexMap<String, i64>>> = Rc::default();
    let bump = |reads: &RefCell<IndexMap<String, i64>>, thread_id: &str| *reads.borrow_mut().entry(thread_id.to_owned()).or_default() += 1;
    let (original, seen) = (store.original(), reads.clone());
    store.overrides.read_all.set(Rc::new(move |thread_id| {
        bump(&seen, thread_id);
        original.read_all(thread_id)
    }));
    let (original, seen) = (store.original(), reads.clone());
    store.overrides.read_tail.set(Rc::new(move |thread_id, after_seq| {
        bump(&seen, thread_id);
        original.read_tail(thread_id, after_seq)
    }));
    let (original, seen) = (store.original(), reads.clone());
    store.overrides.read_events_from.set(Rc::new(move |thread_id, cursor| {
        bump(&seen, thread_id);
        original.read_events_from(thread_id, cursor)
    }));
    reads
}

fn reads_of(reads: &RefCell<IndexMap<String, i64>>, thread_id: &str) -> i64 {
    reads.borrow().get(thread_id).copied().unwrap_or_default()
}

/// A persisted event at the end of the log, as a host that died mid-command left it there.
fn push_persisted(store: &FakeThreadStore, thread_id: &str, r#type: &str, payload: Value, occurred_at: &str) {
    let mut logs = store.logs.borrow_mut();
    let log = logs.get_mut(thread_id).expect("the thread has a log");
    let seq = log.len() as i64 + 1;
    let mut event = host_event(&format!("persisted-{seq}"), thread_id, r#type, payload, occurred_at);
    event.seq = seq;
    log.push(Rc::new(event));
}

/// The host died between a `/turn`'s commit and its effect: the user's message and the pending turn row are in the log, the head never left `idle`.
fn append_stranded_turn(store: &FakeThreadStore, thread_id: &str, requested_at: &str) {
    let message = json!({ "messageId": "user:stranded", "role": "user", "text": "never sent", "streaming": false, "turnId": null });
    push_persisted(store, thread_id, "thread.message-sent", message, requested_at);
    let request = json!({ "turnId": null, "messageId": "user:stranded", "interactionMode": "default" });
    push_persisted(store, thread_id, "thread.turn-start-requested", request, requested_at);
}

thread_local!(static SUNK: Cell<i64> = const { Cell::new(0) });
/// An event as ingestion hands it to the sink: the store assigns the seq.
fn sunk(thread_id: &str, r#type: &str, payload: Value) -> DomainEvent {
    SUNK.set(SUNK.get() + 1);
    host_event(&format!("sunk-{}", SUNK.get()), thread_id, r#type, payload, SUNK_AT)
}

fn session(status: &str, active_turn_id: Option<&str>) -> Value {
    json!({ "session": { "status": status, "activeTurnId": active_turn_id } })
}

/// An activity row; `over` is laid over it.
fn sunk_row(thread_id: &str, id: &str, activity_kind: &str, payload: Value, over: Value) -> DomainEvent {
    let mut activity = json!({
        "kind": "activity", "id": id, "tone": if activity_kind.starts_with("tool.") { "tool" } else { "info" }, "activityKind": activity_kind,
        "summary": activity_kind, "payload": payload, "turnId": null, "createdAt": SUNK_AT, "updatedAt": SUNK_AT
    });
    json::spread(activity.as_object_mut().unwrap(), &over);
    sunk(thread_id, "thread.activity-appended", json!({ "activity": activity }))
}

/// `event` written at `at` (its envelope, and its row when it carries one) as a host whose clock read `at` wrote it.
fn written_at(mut event: DomainEvent, at: &str) -> DomainEvent {
    event.occurred_at = at.to_owned();
    if let DomainEventBody::ThreadActivityAppended(payload) = &mut event.body {
        let activity = ThreadActivityItem { created_at: at.to_owned(), updated_at: at.to_owned(), ..(*payload.activity).clone() };
        payload.activity = Rc::new(activity);
    }
    event
}

/// Every step of the log in time order: no line is stamped before the line above it.
fn assert_times_never_go_back(events: &[Rc<DomainEvent>]) {
    let back: Vec<String> = events
        .windows(2)
        .filter(|pair| date::parse(&pair[1].occurred_at) < date::parse(&pair[0].occurred_at))
        .map(|pair| format!("seq {} ({}) at {} after {}", pair[1].seq, pair[1].type_name(), pair[1].occurred_at, pair[0].occurred_at))
        .collect();
    assert!(back.is_empty(), "the log's times never go back: {back:?}");
}

/// A structured question with one option.
fn pick() -> Value {
    json!({ "id": "q1", "header": "Pick", "question": "Which one?", "options": [{ "label": "A", "description": "a" }] })
}

/// What a provider process had running when its host died, as ingestion wrote it: a parent call, a background shell (its task, then its item), a subagent
/// working between parent turns with a call of its own and words still streaming, and a Codex-style child whose turn finished: `idle`, resumable.
fn leftover_rows(thread_id: &str) -> Vec<DomainEvent> {
    let row = |id: &str, kind: &str, payload: Value, over: Value| sunk_row(thread_id, id, kind, payload, over);
    let bash = |id: &str, input: Value| {
        json!({ "itemType": "command_execution", "toolUseId": id, "status": "inProgress", "title": "Bash", "data": { "toolName": "Bash", "input": input } })
    };
    let mut agent_call = bash("toolu_agent_call", json!({ "command": "rg TODO" }));
    json::spread(agent_call.as_object_mut().unwrap(), &json!({ "agentId": "agent-1", "parentToolUseId": "toolu_launch" }));
    vec![
        row("parent-start", "tool.started", bash("toolu_parent", json!({})), json!({ "turnId": "turn-1", "status": "inProgress" })),
        row(
            "parent-update",
            "tool.updated",
            bash("toolu_parent", json!({ "command": "npm test" })),
            json!({ "turnId": "turn-1", "status": "inProgress" }),
        ),
        row(
            "shell-task",
            "task.started",
            json!({
                "taskId": "shell-1", "detail": "npm run dev", "agentKind": "background", "taskType": "local_bash", "title": "npm run dev",
                "toolUseId": "toolu_shell"
            }),
            json!({ "turnId": "turn-1" }),
        ),
        row(
            "shell-item",
            "tool.started",
            json!({
                "itemType": "command_execution", "toolUseId": "bgshell:shell-1", "status": "inProgress", "title": "Background shell", "agentId": "shell-1",
                "data": { "toolName": "Bash", "input": { "command": "npm run dev" }, "background": true }
            }),
            json!({ "turnId": "turn-1", "agentId": "shell-1", "status": "inProgress" }),
        ),
        row(
            "shell-chunk",
            "tool.output",
            json!({ "toolUseId": "bgshell:shell-1", "streamKind": "command_output", "delta": "ready on :5173\n" }),
            json!({ "agentId": "shell-1" }),
        ),
        row(
            "agent-task",
            "task.started",
            json!({
                "taskId": "agent-1", "detail": "Explore the repo", "agentKind": "agent", "taskType": "local_agent", "title": "Explore the repo",
                "toolUseId": "toolu_launch"
            }),
            json!({ "turnId": "turn-1" }),
        ),
        row(
            "agent-call",
            "tool.started",
            agent_call,
            json!({ "agentId": "agent-1", "parentToolUseId": "toolu_launch", "status": "inProgress" }),
        ),
        row(
            "codex-task",
            "task.started",
            json!({
                "taskId": "codex-child", "detail": "agent codex-child", "agentKind": "agent", "title": "Reviewer", "toolUseId": "codex-run:t1"
            }),
            json!({ "turnId": "turn-1" }),
        ),
        row("codex-idle", "task.updated", json!({ "taskId": "codex-child", "status": "idle", "agentKind": "agent" }), json!({})),
        sunk(
            thread_id,
            "thread.message-sent",
            json!({
                "messageId": "assistant:agent-1:m1", "role": "assistant", "text": "Looking at the tests", "streaming": true, "turnId": null,
                "agentId": "agent-1"
            }),
        ),
        // The subagent asks between parent turns: an approval and a structured question the dead process can never answer…
        row(
            "agent-approval",
            "approval.requested",
            json!({
                "requestId": "req-approval", "requestKind": "command", "requestType": "command_execution_approval", "dismissible": false,
                "detail": "rm -rf build"
            }),
            json!({ "tone": "approval", "agentId": "agent-1" }),
        ),
        row(
            "agent-question",
            "user-input.requested",
            json!({ "requestId": "req-question", "questions": [pick()], "dismissible": false }),
            json!({ "agentId": "agent-1" }),
        ),
        // …and an async question, which a later user message answers.
        row(
            "async-question",
            "user-input.requested",
            json!({ "requestId": "req-async", "questions": [pick()], "dismissible": true, "responseMode": "message" }),
            json!({ "turnId": "turn-1" }),
        ),
    ]
}

/// The closings `leftover_rows` owes, in the order a first load appends them: the parked requests first, as a teardown settles them, but never the async
/// question; and no message: one still streaming is left as the log has it.
const LEFTOVER_CLOSINGS: [[&str; 2]; 7] = [
    ["approval.resolved", "req-approval"],
    ["user-input.resolved", "req-question"],
    ["tool.completed", "toolu_parent"],
    ["tool.completed", "bgshell:shell-1"],
    ["tool.completed", "toolu_agent_call"],
    // The shell's item before its task, as the adapters close one.
    ["task.completed", "shell-1"],
    ["task.completed", "agent-1"],
];

/// Each closing an event appended: its row kind and the unit it ends. A message's `streaming: false` is listed too, so one written by mistake shows.
fn closings_in(events: &[Rc<DomainEvent>]) -> Vec<[String; 2]> {
    let mut closings = vec![];
    for event in events {
        if let Some(message) = event.as_message_sent().filter(|message| !message.payload.streaming) {
            closings.push(["message".to_owned(), message.payload.message_id.clone()]);
        }
        let Some(activity) = activity_of(event) else { continue };
        let field = match activity.activity_kind.as_str() {
            "tool.completed" => "toolUseId",
            "task.completed" => "taskId",
            "approval.resolved" | "user-input.resolved" => "requestId",
            _ => continue,
        };
        closings.push([activity.activity_kind.clone(), activity.payload[field].as_str().unwrap_or("undefined").to_owned()]);
    }
    closings
}

fn activities_in(items: &[ThreadItem]) -> Vec<Rc<ThreadActivityItem>> {
    items.iter().filter_map(|item| item.as_activity().cloned()).collect()
}

/// The roster of a live session, as (id, status).
fn roster_of(items: &[ThreadItem]) -> Vec<(String, String)> {
    let roster = fold_subagent_activities(&activities_in(items), RosterOptions { session_live: Some(true) });
    roster.iter().map(|agent| (agent.id.clone(), agent.status.as_str().to_owned())).collect()
}

fn pair(left: &str, right: &str) -> (String, String) {
    (left.to_owned(), right.to_owned())
}

/// "Open ⇒ running", read as every reader reads it once a session is live again: no open call, no open background task, no active roster row, no request but
/// the async question, and the idle child still idle. A message still streaming is left as the log has it.
fn assert_nothing_running(items: &[ThreadItem]) {
    let activities = activities_in(items);
    let open = open_work_of(&activities);
    assert!(open.calls.is_empty() && open.tasks.is_empty(), "{open:?}");
    let pending = derive_pending_requests(&activities, Default::default());
    let approvals = pending.approvals.iter().map(|request| request.request_id.clone());
    let waiting: Vec<String> = approvals.chain(pending.user_inputs.iter().map(|request| request.request_id.clone())).collect();
    assert_eq!(waiting, ["req-async"]);
    assert_eq!(roster_of(items), [pair("shell-1", "interrupted"), pair("agent-1", "interrupted"), pair("codex-child", "idle")]);
}

/// A whole-thread read, which is always a snapshot.
async fn snapshot<S: ?Sized>(host: &TestHost<S>, thread_id: &str) -> Rc<ThreadSnapshotPayload> {
    match host.orchestrator.read_thread(thread_id, None, ThreadReadOptions::default()).await.unwrap() {
        ThreadReadResponse::Snapshot { thread } => thread,
        ThreadReadResponse::Events { .. } => panic!("a whole-thread read is a snapshot"),
    }
}

fn is_session(event: &DomainEvent, status: ThreadSessionStatus) -> bool {
    event.as_session_set().is_some_and(|event| event.payload.session.status == status)
}

/// What an event is: its row kind, or its type.
fn kind_of(event: &DomainEvent) -> String {
    activity_of(event).map_or_else(|| event.type_name().to_owned(), |activity| activity.activity_kind.clone())
}

// reconcile: the lazy boot (design 2026-09-23, A1)

/// "folds an orphaned thread at boot and never reads an idle one"
#[rt::test]
async fn folds_an_orphaned_thread_at_boot_and_never_reads_an_idle_one() {
    let first = new_host(None);
    let orphan = thread_named(&first, "orphan").await;
    command(&first, &orphan, AgentChatCommandName::Turn, json!({ "input": "long job" })).await.unwrap();
    let idle = thread_named(&first, "idle").await;
    first.settle().await.unwrap();
    first.stop().await.unwrap();
    assert_eq!(status_of(&first.store, &orphan), ThreadSessionStatus::Running);
    assert_eq!(status_of(&first.store, &idle), ThreadSessionStatus::Idle);

    let reads = count_log_reads(&first.store);
    let next = host_on(&first.store, Some(false));
    boot(&next).await;

    assert!(reads_of(&reads, &orphan) > 0, "the orphaned thread is folded and settled at boot");
    assert_eq!(status_of(&first.store, &orphan), ThreadSessionStatus::Error);
    assert_eq!(reads_of(&reads, &idle), 0, "an idle thread's log is never read at boot");
    assert!(next.orchestrator.live_thread_ids().is_empty());
    assert!(next.orchestrator.active_turn_thread_ids().is_empty());

    // …and it folds on first use, exactly as before.
    snapshot(&next, &idle).await;
    assert!(reads_of(&reads, &idle) > 0);
    next.stop().await.unwrap();
}

/// "settles a stale pending turn on the thread's first load after boot, never at boot"
#[rt::test]
async fn settles_a_stale_pending_turn_on_the_first_load() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    first.stop().await.unwrap();
    append_stranded_turn(&first.store, &thread_id, &first.clock.now_iso());
    let log_length = length_of(&first.store, &thread_id);

    let next = host_on(&first.store, None);
    // Well past §3.4's grace window: this send is never going to happen.
    next.clock.advance(10 * MINUTE);
    boot(&next).await;
    assert_eq!(length_of(&first.store, &thread_id), log_length, "boot appends nothing to a thread it did not fold");

    // Two concurrent first reads: both see the thread already settled.
    let read = || next.orchestrator.read_thread(&thread_id, None, ThreadReadOptions::default());
    for read in rt::promise::all([read(), read()]).await.unwrap() {
        let ThreadReadResponse::Snapshot { thread } = read else { panic!("a snapshot") };
        assert_eq!(thread.turns.last().map(|turn| turn.state), Some(TurnState::Interrupted));
        assert_eq!(thread.head.session.status, ThreadSessionStatus::Stopped);
        let failed = activities_in(&thread.items).iter().any(|row| row.activity_kind == "provider.turn.start.failed");
        assert!(failed, "the reason is on the timeline");
    }
    let settled_length = length_of(&first.store, &thread_id);
    assert!(settled_length > log_length);

    // Once: a later read settles nothing again.
    snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();
    assert_eq!(length_of(&first.store, &thread_id), settled_length);
    next.stop().await.unwrap();
}

/// "leaves a pending turn inside the grace window alone on first load"
#[rt::test]
async fn leaves_a_pending_turn_inside_the_grace_window_alone() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    first.stop().await.unwrap();
    append_stranded_turn(&first.store, &thread_id, &first.clock.now_iso());
    let log_length = length_of(&first.store, &thread_id);

    let next = host_on(&first.store, None);
    next.orchestrator.reconcile().await;
    let read = snapshot(&next, &thread_id).await;
    assert_eq!(read.turns.last().map(|turn| turn.state), Some(TurnState::Pending));
    assert_eq!(length_of(&first.store, &thread_id), log_length);
    next.stop().await.unwrap();
}

/// "settles a stale pending turn before the first command on it runs"
#[rt::test]
async fn settles_a_stale_pending_turn_before_the_first_command() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    first.stop().await.unwrap();
    append_stranded_turn(&first.store, &thread_id, &first.clock.now_iso());

    let next = host_on(&first.store, None);
    next.clock.advance(10 * MINUTE);
    next.orchestrator.reconcile().await;
    turn(&next, &thread_id, "hello again").await;

    let log = log_of(&first.store, &thread_id);
    let stopped = log.iter().position(|event| is_session(event, ThreadSessionStatus::Stopped));
    let message = log.iter().position(|event| {
        event.as_message_sent().is_some_and(|event| event.payload.role.as_str() == "user" && event.payload.text == "hello again")
    });
    assert!(stopped.unwrap() < message.unwrap(), "the stranded turn is settled before the new message lands");
    assert_eq!(sends(&next), 1);
    next.stop().await.unwrap();
}

/// "an intentional stop after a lazy boot never folds a thread it did not load"
#[rt::test]
async fn an_intentional_stop_never_folds_a_thread_it_did_not_load() {
    let first = new_host(Some(true));
    let idle = thread_named(&first, "idle").await;
    first.stop().await.unwrap();

    let reads = count_log_reads(&first.store);
    let next = host_on(&first.store, Some(true));
    next.orchestrator.reconcile().await;
    assert!(next.orchestrator.mark_threads_for_continuation().await.unwrap().is_empty());
    assert_eq!(reads_of(&reads, &idle), 0);
    next.stop().await.unwrap();
}

/// "a thread whose head cannot be read is folded at boot rather than guessed"
#[rt::test]
async fn a_thread_without_a_readable_head_is_folded_at_boot() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    turn(&first, &thread_id, "long job").await;
    first.stop().await.unwrap();
    // `meta.json` is gone; only the log can say the turn was running.
    first.store.heads.borrow_mut().shift_remove(&thread_id);

    let reads = count_log_reads(&first.store);
    let next = host_on(&first.store, Some(false));
    boot(&next).await;
    assert!(reads_of(&reads, &thread_id) > 0);
    assert_eq!(status_of(&first.store, &thread_id), ThreadSessionStatus::Error);
    next.stop().await.unwrap();
}

// reconcile (§3.3)

/// A Codex stand-in that continues a turn without a prompt.
fn promptless_codex() -> Rc<ScriptedAdapter> {
    create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Codex),
        capabilities: Some(AdapterCapabilities { promptless_turn_continuation: Some(true), ..default_scripted_capabilities() }),
        ..Default::default()
    })
}

/// "sends a promptless continuation where the adapter declares it (Codex)"
#[rt::test]
async fn sends_a_promptless_continuation_where_declared() {
    let first = create_test_host(TestHostOptions { adapters: only(&promptless_codex()), ..Default::default() });
    let thread_id = first.create_thread(TestThreadInput { ref_id: Some("codex".to_owned()), ..Default::default() }).await.unwrap();
    turn(&first, &thread_id, "go").await;
    first.stop().await.unwrap();

    let codex = promptless_codex();
    let next = create_test_host(TestHostOptions {
        store: Some(first.store.clone()),
        adapters: only(&codex),
        continuation_enabled: always(true),
        ..Default::default()
    });
    boot(&next).await;

    let detail = calls(&codex, ScriptedCallKind::SendTurn).first().expect("a continuation was sent").detail.clone().unwrap();
    assert_eq!(detail["continuation"], true);
    assert_eq!(detail["input"], "");
    next.stop().await.unwrap();
}

/// "settles a thread with no resume cursor"
#[rt::test]
async fn settles_a_thread_with_no_resume_cursor() {
    let adapter = create_scripted_adapter(ScriptedAdapterOptions::default());
    // An adapter whose `send_turn` hands back no cursor.
    let original = adapter.original();
    adapter.overrides.send_turn.set(Rc::new(move |input| {
        let sent = original.send_turn(input);
        rt::spawn(async move {
            let mut sent = sent.await?;
            sent.resume_cursor = None;
            Ok(sent)
        })
    }));
    let original = adapter.original();
    adapter.overrides.start_session.set(Rc::new(move |input| {
        let started = original.start_session(input);
        rt::spawn(async move {
            let mut session = started.await?;
            session.resume_cursor = None;
            Ok(session)
        })
    }));
    let first = create_test_host(TestHostOptions { adapters: only(&adapter), ..Default::default() });
    let thread_id = thread(&first).await;
    turn(&first, &thread_id, "go").await;
    first.stop().await.unwrap();

    let next = host_on(&first.store, Some(true));
    boot(&next).await;
    assert_eq!(sends(&next), 0);
    next.stop().await.unwrap();
}

/// "continues a `ready` thread whose marker says prepared-but-never-sent"
#[rt::test]
async fn continues_a_prepared_but_never_sent_thread() {
    let (store, thread_id, first) = thread_in_flight().await;
    first.stop().await.unwrap();

    // Simulate a host that resumed and died before sending: `ready`, no active turn, marker with `prepared`.
    edit_head(&store, &thread_id, |head| {
        head.session.status = ThreadSessionStatus::Ready;
        head.session.active_turn_id = None;
        head.continue_after_restart = Some(ContinueAfterRestart { prepared: Some(true), ..unstamped("turn-1") });
    });
    let ready = json!({ "session": { "status": "ready", "activeTurnId": null, "resumeCursor": { "cursor": "turn-1" } } });
    push_persisted(&store, &thread_id, "thread.session-set", ready, &date::iso(0));

    let next = host_on(&store, Some(false));
    boot(&next).await;

    // The marker alone is enough: without it this looks like a settled thread and the turn would be silently dropped.
    assert_eq!(sends(&next), 1);
    next.stop().await.unwrap();
}

/// "settles individually and never fails the whole pass"
#[rt::test]
async fn settles_individually_and_never_fails_the_whole_pass() {
    let (store, thread_id, first) = thread_in_flight().await;
    first.stop().await.unwrap();
    // Recovery must reach the healthy thread after a preceding read fails.
    let listed = vec!["broken".to_owned(), thread_id.clone()];
    store.overrides.list_threads.set(Rc::new(move || Promise::resolved(Ok(listed.clone()))));
    let original = store.original();
    store.overrides.read_all.set(Rc::new(move |id| match id {
        "broken" => Promise::resolved(Err(Error::new("unreadable log"))),
        _ => original.read_all(id),
    }));
    let original = store.original();
    store.overrides.read_events_from.set(Rc::new(move |id, cursor| match id {
        "broken" => Promise::resolved(Err(Error::new("unreadable log"))),
        _ => original.read_events_from(id, cursor),
    }));

    let next = host_on(&store, Some(false));
    boot(&next).await;
    assert_eq!(status_of(&store, &thread_id), ThreadSessionStatus::Error);
    assert!(next.logger.entries.borrow().iter().any(|entry| entry.level == "warn"));
    next.stop().await.unwrap();
}

/// "an intentional stop marks only a project that opted in, and clears on abort"
#[rt::test]
async fn an_intentional_stop_marks_a_project_that_opted_in() {
    let opted = new_host(Some(true));
    let thread_id = thread(&opted).await;
    turn(&opted, &thread_id, "long job").await;

    let marked = opted.orchestrator.mark_threads_for_continuation().await.unwrap();
    assert_eq!(marked, [thread_id.clone()]);
    assert_eq!(marker_of(&opted.store, &thread_id), Some(stamped("turn-1", opted.clock.now_iso())));

    opted.orchestrator.clear_continuation_markers(&marked).await.unwrap();
    assert_eq!(marker_of(&opted.store, &thread_id), None);
    opted.stop().await.unwrap();
}

/// "an intentional stop does NOT mark a project that opted out"
///
/// §3.3: continuation is opt-in per project over a host-wide default that is off. The reconcile trusts a marker on its own, so writing one for an opted-out
/// thread is what would resume it, and spend tokens on a turn that may have been halfway through something destructive.
#[rt::test]
async fn an_intentional_stop_does_not_mark_a_project_that_opted_out() {
    let (store, thread_id, first) = thread_in_flight().await;
    assert!(first.orchestrator.mark_threads_for_continuation().await.unwrap().is_empty());
    assert_eq!(marker_of(&store, &thread_id), None);
    first.stop().await.unwrap();

    let next = host_on(&store, Some(false));
    boot(&next).await;
    assert_eq!(sends(&next), 0);
    assert_eq!(status_of(&store, &thread_id), ThreadSessionStatus::Error);
    next.stop().await.unwrap();
}

/// What the world looked like at the instant the provider was asked.
struct Observed {
    label: &'static str,
    marker: Option<ContinueAfterRestart>,
    binding_status: Option<ProviderSessionStatus>,
    head_status: Option<ThreadSessionStatus>,
}

/// "writes the prepared marker and the binding BEFORE the continuation is sent"
#[rt::test]
async fn writes_the_marker_and_the_binding_before_the_continuation() {
    let (store, thread_id, first) = thread_in_flight().await;
    first.stop().await.unwrap();

    let next = host_on(&store, Some(true));
    // §3.3: "the second write is what makes recovery survive a host that dies BETWEEN resuming and sending".
    let observed: Rc<RefCell<Vec<Observed>>> = Rc::default();
    let observe = {
        let (store, observed, thread_id) = (store.clone(), observed.clone(), thread_id.clone());
        Rc::new(move |label| {
            let head = store.heads.borrow().get(&thread_id).cloned();
            let seen = Observed {
                label,
                marker: head.as_ref().and_then(|head| head.continue_after_restart.clone()),
                binding_status: store.bindings.borrow().get(&thread_id).map(|binding| binding.status),
                head_status: head.map(|head| head.session.status),
            };
            observed.borrow_mut().push(seen);
        })
    };
    let (original, start) = (next.adapter.original(), observe.clone());
    next.adapter.overrides.start_session.set(Rc::new(move |input| {
        start("startSession");
        original.start_session(input)
    }));
    let original = next.adapter.original();
    next.adapter.overrides.send_turn.set(Rc::new(move |input| {
        observe("sendTurn");
        original.send_turn(input)
    }));
    boot(&next).await;

    let observed = observed.borrow();
    assert_eq!(observed.iter().map(|entry| entry.label).collect::<Vec<_>>(), ["startSession", "sendTurn"]);
    // Both writes are on disk before the provider is touched at all.
    // An orphan no `/stop` handed over is an unexpected stop's: its resume is counted.
    let prepared = ContinueAfterRestart { prepared: Some(true), crash_attempt: Some(1), ..stamped("turn-1", next.clock.now_iso()) };
    assert_eq!(observed[0].marker, Some(prepared.clone()));
    assert_eq!(observed[0].binding_status, Some(ProviderSessionStatus::Starting));
    assert_eq!(observed[0].head_status, Some(ThreadSessionStatus::Starting));
    // And the marker is still there when the continuation is actually sent: a host dying in THIS window must be recovered by the next boot.
    assert_eq!(observed[1].marker, Some(prepared));
    next.stop().await.unwrap();
}

/// "a continuation that fails says so, and clears its marker"
#[rt::test]
async fn a_continuation_that_fails_clears_its_marker() {
    let (store, thread_id, first) = thread_in_flight().await;
    first.stop().await.unwrap();

    let next = host_on(&store, Some(true));
    next.adapter.fail_next(ScriptedFailure::SendTurn, Error::new("provider refused"));
    boot(&next).await;

    let head = head_of(&store, &thread_id);
    assert_eq!(head.session.status, ThreadSessionStatus::Error);
    assert_eq!(head.session.active_turn_id, None);
    assert_eq!(head.continue_after_restart, None);
    assert_eq!(store.bindings.borrow()[&thread_id].status, ProviderSessionStatus::Stopped);
    // The cursor survives the failure: the user sends again into the SAME conversation rather than a fresh one.
    assert_eq!(store.bindings.borrow()[&thread_id].resume_cursor, json!({ "cursor": "turn-1" }));
    next.stop().await.unwrap();
}

/// "a prepare that cannot reach disk settles instead of sending"
#[rt::test]
async fn a_prepare_that_cannot_reach_disk_settles() {
    let (store, thread_id, first) = thread_in_flight().await;
    first.stop().await.unwrap();

    let next = host_on(&store, Some(true));
    let (original, failed, target) = (store.original(), Cell::new(false), thread_id.clone());
    store.overrides.append.set(Rc::new(move |input| {
        if input.thread_id == target && !failed.replace(true) {
            return Promise::resolved(Err(Error::new("disk is full")));
        }
        original.append(input)
    }));
    boot(&next).await;

    assert_eq!(sends(&next), 0);
    assert_eq!(status_of(&store, &thread_id), ThreadSessionStatus::Error);
    assert_eq!(marker_of(&store, &thread_id), None);
    store.overrides.append.clear();
    next.stop().await.unwrap();
}

/// "a marker from an older turn is ignored rather than replaying the wrong work"
#[rt::test]
async fn a_marker_from_an_older_turn_is_ignored() {
    let (store, thread_id, first) = thread_in_flight().await;
    first.stop().await.unwrap();
    set_marker(&store, &thread_id, unstamped("turn-999"));

    let next = host_on(&store, Some(false));
    boot(&next).await;
    assert_eq!(sends(&next), 0);
    assert_eq!(status_of(&store, &thread_id), ThreadSessionStatus::Error);
    next.stop().await.unwrap();
}

// reconcile: an intentional stop's marked turn the host's own teardown settled (§3.3)

/// The session-set ingestion writes when a turn ends: `stopped` settles it `interrupted` (a teardown's, a Stop's), `ready` `completed`.
async fn turn_ended(host: &TestHost, thread_id: &str, turn_id: &str, status: &str) {
    let mut payload = session(status, None);
    payload["turn"] = json!({ "turnId": turn_id });
    sink(host, thread_id, vec![written_at(sunk(thread_id, "thread.session-set", payload), &host.clock.now_iso())]).await;
    host.settle().await.unwrap();
}

/// `/stop` marks a running turn, and the host's teardown then writes what it did to it (the turn settled interrupted, the session stopped) before the host
/// stops consuming: every adapter's rows now reach the log.
async fn marked_then_torn_down() -> (Rc<FakeThreadStore>, String, ContinueAfterRestart) {
    let first = new_host(Some(true));
    let thread_id = thread(&first).await;
    turn(&first, &thread_id, "long job").await;
    let marker = stamped("turn-1", first.clock.now_iso());
    assert_eq!(first.orchestrator.mark_threads_for_continuation().await.unwrap(), [thread_id.clone()]);
    turn_ended(&first, &thread_id, "turn-1", "stopped").await;
    let head = head_of(&first.store, &thread_id);
    assert_eq!(head.session.status, ThreadSessionStatus::Stopped, "the teardown's rows reached the log");
    assert_eq!(head.session.active_turn_id, None);
    assert_eq!(head.continue_after_restart, Some(marker.clone()), "stamped by the code that marked it");
    first.stop().await.unwrap();
    (first.store.clone(), thread_id, marker)
}

/// "continues it: the next host resumes the turn the teardown settled, and never settles it again"
#[rt::test]
async fn the_next_host_resumes_the_turn_the_teardown_settled() {
    let (store, thread_id, _) = marked_then_torn_down().await;
    let log_before = length_of(&store, &thread_id);

    // The marker alone decides (the stop path applied the opt-in filter).
    let next = host_on(&store, Some(false));
    boot(&next).await;

    assert_eq!(continuation_sends(&next), 1, "the marked turn is continued");
    assert_eq!(next.adapter.last_start().unwrap().resume_cursor, Some(json!({ "cursor": "turn-1" })));
    let head = head_of(&store, &thread_id);
    assert_eq!(head.continue_after_restart, None, "the marker is cleared on success");
    assert_eq!(head.session.status, ThreadSessionStatus::Running);
    let read = snapshot(&next, &thread_id).await;
    let settled = read.turns.iter().find(|turn| turn.turn_id.as_deref() == Some("turn-1")).map(|turn| turn.state);
    assert_eq!(settled, Some(TurnState::Interrupted), "the teardown's settle stands");
    let appended = &log_of(&store, &thread_id)[log_before..];
    let failed = appended.iter().any(|event| kind_of(event) == "runtime.error");
    assert!(!failed, "never a second settle, nor an error: the log already said what happened");
    next.stop().await.unwrap();
}

/// "an older host's unstamped marker on a settled head is cleared and never continued, however old"
///
/// Before this rule an older host's `/stop` could leave a marker on a turn its teardown settled (Claude's and OpenCode's rows were always read): a thread the
/// user never touched again still has that turn as its latest, interrupted. Only a marker this code stamped may continue such a turn.
#[rt::test]
async fn an_unstamped_marker_on_a_settled_head_is_never_continued() {
    let (store, thread_id, _) = marked_then_torn_down().await;
    assert!(marker_of(&store, &thread_id).unwrap().marked_at.is_some(), "this code stamps what it marks");
    // What an older host wrote: the same marker, no stamp.
    set_marker(&store, &thread_id, unstamped("turn-1"));
    let log_before = length_of(&store, &thread_id);

    let next = host_on(&store, Some(true));
    next.clock.advance(30 * 24 * HOUR);
    boot(&next).await;
    assert_eq!(continuation_sends(&next), 0, "an unstamped marker never continues a settled turn");
    assert_eq!(marker_of(&store, &thread_id), None, "it is cleared");
    assert_eq!(length_of(&store, &thread_id), log_before, "and nothing else is written");
    next.stop().await.unwrap();
}

/// "an unstamped marker keeps the old rule on a head that still reads running: continued"
///
/// An older host that died mid-turn after marking it: its head claims a live process, and the rule that predates the stamp applies unchanged.
#[rt::test]
async fn an_unstamped_marker_on_a_running_head_is_continued() {
    let (store, thread_id, first) = thread_in_flight().await;
    first.stop().await.unwrap();
    set_marker(&store, &thread_id, unstamped("turn-1"));

    let next = host_on(&store, Some(false));
    boot(&next).await;
    assert_eq!(continuation_sends(&next), 1, "the marker alone decides, as it always did");
    assert_eq!(marker_of(&store, &thread_id), None);
    next.stop().await.unwrap();
}

/// "clears it without continuing when the tab was closed, and writes nothing else"
#[rt::test]
async fn clears_it_without_continuing_when_the_tab_was_closed() {
    let (store, thread_id, _) = marked_then_torn_down().await;
    let log_before = length_of(&store, &thread_id);
    let closed = thread_id.clone();
    let next = create_test_host(TestHostOptions {
        store: Some(store.clone()),
        is_thread_closed: Some(Rc::new(move |id| id == closed)),
        ..Default::default()
    });
    boot(&next).await;
    assert_eq!(sends(&next), 0);
    assert_eq!(marker_of(&store, &thread_id), None, "no stale marker survives");
    assert_eq!(status_of(&store, &thread_id), ThreadSessionStatus::Stopped);
    assert_eq!(length_of(&store, &thread_id), log_before, "the teardown's rows say it all");
    next.stop().await.unwrap();
}

/// "never continues a marked turn that is no longer the thread's latest, and clears the marker"
#[rt::test]
async fn never_continues_a_marked_turn_that_is_no_longer_the_latest() {
    let (store, thread_id, marker) = marked_then_torn_down().await;
    // A later turn ran to its end; the old marker put back on the head is the stale one the reconcile must still refuse.
    let between = host_on(&store, None);
    let request = json!({ "turnId": null, "messageId": "msg-later", "interactionMode": "default" });
    let later = vec![
        sunk(&thread_id, "thread.turn-start-requested", request),
        sunk(&thread_id, "thread.session-set", session("running", Some("turn-later"))),
    ];
    sink(&between, &thread_id, later).await;
    turn_ended(&between, &thread_id, "turn-later", "stopped").await;
    let turns: Vec<_> = snapshot(&between, &thread_id).await.turns.iter().map(|turn| (turn.turn_id.clone().unwrap(), turn.state)).collect();
    assert_eq!(
        turns,
        [("turn-1".to_owned(), TurnState::Interrupted), ("turn-later".to_owned(), TurnState::Interrupted)],
        "turn-1 is interrupted, but no longer the latest"
    );

    between.stop().await.unwrap();
    set_marker(&store, &thread_id, marker);
    let next = host_on(&store, None);
    boot(&next).await;
    assert_eq!(continuation_sends(&next), 0, "the old turn is never replayed");
    assert_eq!(marker_of(&store, &thread_id), None);
    next.stop().await.unwrap();
}

/// "never continues a marked turn that ended on its own, and clears the marker"
#[rt::test]
async fn never_continues_a_marked_turn_that_ended_on_its_own() {
    let first = new_host(Some(true));
    let thread_id = thread(&first).await;
    turn(&first, &thread_id, "long job").await;
    first.orchestrator.mark_threads_for_continuation().await.unwrap();
    // It finished between the mark and the teardown.
    turn_ended(&first, &thread_id, "turn-1", "ready").await;
    first.stop().await.unwrap();

    let next = host_on(&first.store, None);
    boot(&next).await;
    assert_eq!(continuation_sends(&next), 0);
    assert_eq!(marker_of(&first.store, &thread_id), None);
    next.stop().await.unwrap();
}

/// "a stale marker never continues an old turn when a crash leaves a new turn starting"
#[rt::test]
async fn a_stale_marker_never_continues_an_old_turn_while_a_new_one_starts() {
    let (store, thread_id, marker) = marked_then_torn_down().await;
    // A later host took a new message and died while its session was starting, the old marker somehow still on the head.
    let between = host_on(&store, None);
    let request = json!({ "turnId": null, "messageId": "msg-new", "interactionMode": "default" });
    let starting = vec![
        sunk(&thread_id, "thread.turn-start-requested", request),
        sunk(&thread_id, "thread.session-set", session("starting", None)),
    ];
    sink(&between, &thread_id, starting).await;
    between.settle().await.unwrap();
    between.stop().await.unwrap();
    set_marker(&store, &thread_id, marker);
    assert_eq!(status_of(&store, &thread_id), ThreadSessionStatus::Starting);

    let next = host_on(&store, Some(false));
    boot(&next).await;
    assert_eq!(continuation_sends(&next), 0, "turn-1 is never continued in place of the new message");
    assert_eq!(marker_of(&store, &thread_id), None);
    next.stop().await.unwrap();
}

/// "the marker is cleared when the user ends the session"
#[rt::test]
async fn the_marker_is_cleared_when_the_user_ends_the_session() {
    let host = new_host(Some(true));
    let thread_id = thread(&host).await;
    turn(&host, &thread_id, "long job").await;
    host.orchestrator.mark_threads_for_continuation().await.unwrap();
    assert!(marker_of(&host.store, &thread_id).is_some());
    command(&host, &thread_id, AgentChatCommandName::SessionStop, json!({})).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(marker_of(&host.store, &thread_id), None);
    host.stop().await.unwrap();
}

/// "the marker is cleared when a new turn starts — the user's or the provider's own"
#[rt::test]
async fn the_marker_is_cleared_when_a_new_turn_starts() {
    let host = new_host(Some(true));
    let thread_id = thread(&host).await;
    turn(&host, &thread_id, "long job").await;
    host.orchestrator.mark_threads_for_continuation().await.unwrap();
    turn_ended(&host, &thread_id, "turn-1", "ready").await;
    assert_eq!(marker_of(&host.store, &thread_id), Some(stamped("turn-1", host.clock.now_iso())));
    // The user's next message.
    turn(&host, &thread_id, "next").await;
    assert_eq!(marker_of(&host.store, &thread_id), None, "the user's new turn clears it");

    // A marker again, then a turn the provider starts on its own (a wake).
    let again = new_host(Some(true));
    let consumed = again.orchestrator.consume(again.adapter.clone());
    let other = thread(&again).await;
    turn(&again, &other, "long job").await;
    again.orchestrator.mark_threads_for_continuation().await.unwrap();
    turn_ended(&again, &other, "turn-1", "ready").await;
    assert!(marker_of(&again.store, &other).is_some());
    again.adapter.emit(runtime(json!({
        "eventId": "wake", "threadId": other, "turnId": "wake-1", "createdAt": again.clock.now_iso(), "type": "turn.started", "payload": {}
    })));
    again.settle().await.unwrap();
    assert_eq!(marker_of(&again.store, &other), None, "the provider's own turn clears it too");
    host.stop().await.unwrap();
    again.stop().await.unwrap();
    consumed.await;
}

// reconcile: a host start closes what a dead process left open

/// A thread whose last host died with `leftover_rows` running, its head idle.
async fn idle_thread_with_leftovers() -> (Rc<FakeThreadStore>, String, usize) {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    sink(&first, &thread_id, leftover_rows(&thread_id)).await;
    first.settle().await.unwrap();
    first.stop().await.unwrap();
    // Not orphaned by `meta.json`: background work outlives the turn that launched it, so a host can die under it with the head at rest.
    let head = head_of(&first.store, &thread_id);
    assert!(head.session.status != ThreadSessionStatus::Running && head.session.active_turn_id.is_none());
    let log_length = length_of(&first.store, &thread_id);
    (first.store.clone(), thread_id, log_length)
}

/// A thread whose last host died mid-turn with `leftover_rows` running, that host still up.
async fn running_thread_with_leftovers() -> (TestHost, String) {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    turn(&first, &thread_id, "long job").await;
    sink(&first, &thread_id, leftover_rows(&thread_id)).await;
    first.settle().await.unwrap();
    (first, thread_id)
}

/// "the orphaned-thread reconcile closes them too, once it has settled the turn at the time its process last wrote"
#[rt::test]
async fn the_orphan_reconcile_closes_them_after_the_settle() {
    let (first, thread_id) = running_thread_with_leftovers().await;
    first.stop().await.unwrap();
    assert_eq!(status_of(&first.store, &thread_id), ThreadSessionStatus::Running);
    let log_length = length_of(&first.store, &thread_id);
    let last_write = log_of(&first.store, &thread_id).last().unwrap().occurred_at.clone();

    let next = host_on(&first.store, Some(false));
    boot(&next).await;

    let appended = log_of(&first.store, &thread_id)[log_length..].to_vec();
    assert_eq!(closings_in(&appended), LEFTOVER_CLOSINGS);
    let settled_at = appended.iter().position(|event| is_session(event, ThreadSessionStatus::Error));
    // The turn ended when its process died: the reconcile's first row, stamped with the time of the last line that process wrote…
    assert_eq!(settled_at, Some(0), "the orphaned turn is settled first");
    assert_eq!(appended[0].occurred_at, last_write);
    // …and what the host found it left open is noticed after it.
    assert_eq!(closings_in(&appended[1..]), LEFTOVER_CLOSINGS, "all of it after the settle");
    // A parked request's cancellation still rides the turn the head said was running, as a Stop's does, though the settle came first; a task's stop rides its
    // start's turn, as a teardown's does.
    let turns_of = |kinds: &[&str]| -> Vec<Option<String>> {
        appended.iter().filter(|event| kinds.contains(&kind_of(event).as_str())).filter_map(|event| activity_of(event).map(|row| row.turn_id.clone())).collect()
    };
    let turn_1 = || Some("turn-1".to_owned());
    assert_eq!(turns_of(&["approval.resolved", "user-input.resolved"]), [turn_1(), turn_1()]);
    assert_eq!(turns_of(&["task.completed"]), [turn_1(), turn_1()]);
    assert_eq!(status_of(&first.store, &thread_id), ThreadSessionStatus::Error);

    assert_nothing_running(&snapshot(&next, &thread_id).await.items);
    snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();
    assert_eq!(length_of(&first.store, &thread_id), log_length + appended.len());
    next.stop().await.unwrap();
}

/// "closes them ahead of a continuation as well: the new process owns none of them"
#[rt::test]
async fn closes_them_ahead_of_a_continuation() {
    let (first, thread_id) = running_thread_with_leftovers().await;
    first.stop().await.unwrap();
    let log_length = length_of(&first.store, &thread_id);

    let next = host_on(&first.store, Some(true));
    boot(&next).await;

    let appended = log_of(&first.store, &thread_id)[log_length..].to_vec();
    assert_eq!(closings_in(&appended), LEFTOVER_CLOSINGS);
    let prepared_at = appended.iter().position(|event| is_session(event, ThreadSessionStatus::Starting)).expect("the continuation was prepared");
    assert_eq!(closings_in(&appended[..prepared_at]), LEFTOVER_CLOSINGS, "all of it before the prepare");
    assert_eq!(sends(&next), 1);
    next.stop().await.unwrap();
}

/// "never touches a thread an adapter still lists as live"
///
/// The reconcile's own exclusion: an adopted host is not reconciled against itself.
#[rt::test]
async fn never_touches_a_thread_an_adapter_lists_as_live() {
    let (first, thread_id) = running_thread_with_leftovers().await;
    let log_length = length_of(&first.store, &thread_id);
    let surviving = create_scripted_adapter(ScriptedAdapterOptions::default());
    start_session(&surviving, &thread_id).await.unwrap();
    let next = create_test_host(TestHostOptions {
        store: Some(first.store.clone()),
        adapters: only(&surviving),
        continuation_enabled: always(true),
        ..Default::default()
    });
    next.orchestrator.reconcile().await;
    snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();
    assert_eq!(length_of(&first.store, &thread_id), log_length);
    first.stop().await.unwrap();
    next.stop().await.unwrap();
}

/// "never closes anything on a first load that finds the thread live"
#[rt::test]
async fn never_closes_anything_on_a_first_load_that_finds_the_thread_live() {
    let (store, thread_id, log_length) = idle_thread_with_leftovers().await;
    let next = host_on(&store, None);
    next.orchestrator.reconcile().await;
    // A session came up for the thread between the boot and its first load: whatever it runs is its own to settle.
    start_session(&next.adapter, &thread_id).await.unwrap();
    snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();
    assert_eq!(length_of(&store, &thread_id), log_length);
    next.stop().await.unwrap();
}

/// "a closing that cannot be appended is logged, and the thread still loads"
#[rt::test]
async fn a_closing_that_cannot_be_appended_is_logged() {
    let (store, thread_id, log_length) = idle_thread_with_leftovers().await;
    let next = host_on(&store, None);
    next.orchestrator.reconcile().await;
    let (original, target) = (store.original(), thread_id.clone());
    store.overrides.append.set(Rc::new(move |input| {
        if input.thread_id == target {
            return Promise::resolved(Err(Error::new("disk is full")));
        }
        original.append(input)
    }));
    snapshot(&next, &thread_id).await;
    store.overrides.append.clear();
    assert_eq!(length_of(&store, &thread_id), log_length);
    assert!(next.logger.entries.borrow().iter().any(|entry| entry.level == "warn"), "the failure is logged");
    next.stop().await.unwrap();
}

/// "a thread whose head cannot be read is folded at boot, and closed there"
#[rt::test]
async fn a_thread_without_a_readable_head_is_closed_at_boot() {
    let (store, thread_id, log_length) = idle_thread_with_leftovers().await;
    // `meta.json` is gone: the reconcile folds the log to decide, finds the thread at rest, and that fold is its first load.
    store.heads.borrow_mut().shift_remove(&thread_id);
    let next = host_on(&store, None);
    boot(&next).await;
    assert_eq!(closings_in(&log_of(&store, &thread_id)[log_length..]), LEFTOVER_CLOSINGS);
    next.stop().await.unwrap();
}

/// "a snapshot predating the closings reads nothing running on the next host"
#[rt::test]
async fn a_snapshot_predating_the_closings_reads_nothing_running() {
    let (store, thread_id, log_length) = idle_thread_with_leftovers().await;
    // A valid persisted cache may predate the repair by any number of writes.
    let state = fold_thread(log_of(&store, &thread_id));
    let saved = store.save_fold_snapshot(SaveFoldSnapshotInput {
        thread_id: &thread_id,
        seq: log_length as i64,
        log_bytes: store.log_length(&thread_id).await.unwrap(),
        state: &state,
        extras: json!({ "revertedTo": null, "titleManual": false }).as_object().cloned(),
    });
    saved.await.unwrap();
    let old_snapshot = store.snapshots.borrow()[&thread_id].clone();

    let next = host_on(&store, None);
    next.orchestrator.reconcile().await;
    snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();
    next.stop().await.unwrap();
    assert_eq!(closings_in(&log_of(&store, &thread_id)[log_length..]), LEFTOVER_CLOSINGS);
    let repaired_length = length_of(&store, &thread_id);
    store.snapshots.borrow_mut().insert(thread_id.clone(), old_snapshot);

    let third = host_on(&store, None);
    third.orchestrator.reconcile().await;
    let read = snapshot(&third, &thread_id).await;
    third.settle().await.unwrap();
    assert_eq!(length_of(&store, &thread_id), repaired_length);
    assert_nothing_running(&read.items);
    third.stop().await.unwrap();
}

/// "on the real store: the closings reach the log on disk, and the next host finds nothing left"
#[rt::test]
async fn on_the_real_store_the_closings_reach_the_disk() {
    let root = temp_dir("orq-leftovers-");
    let stores: RefCell<Vec<Rc<dyn HostThreadStore>>> = RefCell::default();
    let open_host = || {
        let store = create_thread_store(ThreadStoreOptions { root_dir: root.to_string(), ..Default::default() });
        stores.borrow_mut().push(store.clone());
        create_test_host_on(store, TestHostOptions::default())
    };

    let first = open_host();
    let thread_id = first.create_thread(TestThreadInput::default()).await.unwrap();
    sink(&first, &thread_id, leftover_rows(&thread_id)).await;
    first.settle().await.unwrap();
    first.stop().await.unwrap();
    let before = first.store.read_all(&thread_id).await.unwrap().events.len();

    let next = open_host();
    next.orchestrator.reconcile().await;
    let read = snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();
    next.stop().await.unwrap();
    assert_nothing_running(&read.items);
    let on_disk = next.store.read_all(&thread_id).await.unwrap().events;
    assert_eq!(closings_in(&on_disk[before..]), LEFTOVER_CLOSINGS);

    let third = open_host();
    third.orchestrator.reconcile().await;
    snapshot(&third, &thread_id).await;
    third.settle().await.unwrap();
    third.stop().await.unwrap();
    assert_eq!(third.store.read_all(&thread_id).await.unwrap().events.len(), on_disk.len());
    for store in stores.take() {
        store.close();
    }
}

/// "closes every running task, even more than the roster lists at once"
#[rt::test]
async fn closes_every_running_task_even_past_the_roster_limit() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    let fleet = 105;
    let launch = |i: usize| {
        let payload = json!({
            "taskId": format!("fleet-{i}"), "agentKind": "agent", "taskType": "local_agent", "title": format!("Agent {i}"),
            "toolUseId": format!("toolu_fleet_{i}")
        });
        sunk_row(&thread_id, &format!("fleet-{i}"), "task.started", payload, json!({}))
    };
    sink(&first, &thread_id, (0..fleet).map(launch).collect()).await;
    first.settle().await.unwrap();
    first.stop().await.unwrap();
    let log_length = length_of(&first.store, &thread_id);

    let next = host_on(&first.store, None);
    next.orchestrator.reconcile().await;
    let read = snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();
    let appended = log_of(&first.store, &thread_id)[log_length..].to_vec();
    assert_eq!(closings_in(&appended).len(), fleet);
    let closed: IndexSet<String> = closings_in(&appended).into_iter().map(|[_, task_id]| task_id).collect();
    assert_eq!(closed, (0..fleet).map(|i| format!("fleet-{i}")).collect::<IndexSet<_>>());
    // And one notice where the user reads, after every closing: the fleet died with the host.
    let notice = activity_of(appended.last().unwrap()).expect("a notice").clone();
    assert_eq!(notice.activity_kind, "runtime.warning");
    assert_eq!(notice.summary, format!("{fleet} background tasks stopped with the agent host"));
    let detail = notice.payload["detail"].as_str().unwrap();
    assert!(rt::re!(r"Agent \d+ \(agent\).*, and 97 more\.").test(detail), "{detail}");
    assert!(roster_of(&read.items).iter().all(|(_, status)| status != "running"));
    next.stop().await.unwrap();

    let third = host_on(&first.store, None);
    third.orchestrator.reconcile().await;
    snapshot(&third, &thread_id).await;
    third.settle().await.unwrap();
    assert_eq!(length_of(&first.store, &thread_id), log_length + fleet + 1, "a second load appends nothing");
    third.stop().await.unwrap();
}

// reconcile: a crash-settled turn ends when its process died

/// A turn that worked `worked_ms` and then lost its host mid-call: the call's start is the last line the process wrote. Answers that line's time.
async fn orphaned_after(host: &TestHost, thread_id: &str, worked_ms: i64) -> String {
    turn(host, thread_id, "long job").await;
    host.clock.advance(worked_ms);
    let last_write = host.clock.now_iso();
    let call = json!({
        "itemType": "command_execution", "toolUseId": "toolu_build", "status": "inProgress", "title": "Bash",
        "data": { "toolName": "Bash", "input": { "command": "npm run build" } }
    });
    let row = sunk_row(thread_id, "call-start", "tool.started", call, json!({ "turnId": "turn-1", "status": "inProgress" }));
    sink(host, thread_id, vec![written_at(row, &last_write)]).await;
    host.settle().await.unwrap();
    last_write
}

#[track_caller]
fn turn_of(read: &ThreadSnapshotPayload, turn_id: Option<&str>) -> Turn {
    read.turns.iter().find(|turn| turn.turn_id.as_deref() == turn_id).unwrap_or_else(|| panic!("turn {turn_id:?}")).clone()
}

fn ended(turn: &Turn) -> (TurnState, Option<&str>) {
    (turn.state, turn.completed_at.as_deref())
}

fn ms(iso: &str) -> i64 {
    date::parse_ms(iso).unwrap()
}

/// Each event as what it is and when.
fn timeline(events: &[Rc<DomainEvent>]) -> Vec<(String, String)> {
    events.iter().map(|event| (kind_of(event), event.occurred_at.clone())).collect()
}

/// "settles an orphaned turn at the time its process last wrote: its duration is its own, not the downtime's"
#[rt::test]
async fn settles_an_orphaned_turn_at_its_last_write() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    let last_write = orphaned_after(&first, &thread_id, 90_000).await;
    first.stop().await.unwrap();
    let log_length = length_of(&first.store, &thread_id);

    // The host comes back an hour later.
    let next = host_on(&first.store, Some(false));
    next.clock.set(ms(&last_write) + HOUR);
    let restart = next.clock.now_iso();
    boot(&next).await;

    let turn = turn_of(&*snapshot(&next, &thread_id).await, Some("turn-1"));
    assert_eq!(ended(&turn), (TurnState::Failed, Some(last_write.as_str())));
    let worked = ms(turn.completed_at.as_deref().unwrap()) - ms(turn.started_at.as_deref().unwrap());
    assert_eq!(worked, 90_000, "90 s of work, not the hour it lay dead");

    // The settle alone is backdated, to the line before it; what the host noticed at the restart (the error, the call it left open) says when.
    let log = log_of(&first.store, &thread_id);
    assert_eq!(
        timeline(&log[log_length..]),
        [pair("thread.session-set", &last_write), pair("runtime.error", &restart), pair("tool.completed", &restart)]
    );
    assert_times_never_go_back(&log);
    next.stop().await.unwrap();
}

/// "an orphan with a stale pending turn behind it: both turns end when the process last wrote"
#[rt::test]
async fn an_orphan_and_a_stale_pending_turn_both_end_at_the_last_write() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    orphaned_after(&first, &thread_id, 30_000).await;
    first.stop().await.unwrap();
    // A second message landed while the turn ran, and its send never happened.
    first.clock.advance(5_000);
    let last_write = first.clock.now_iso();
    append_stranded_turn(&first.store, &thread_id, &last_write);
    let log_length = length_of(&first.store, &thread_id);

    let next = host_on(&first.store, Some(false));
    next.clock.set(ms(&last_write) + HOUR);
    boot(&next).await;

    let read = snapshot(&next, &thread_id).await;
    assert_eq!(turn_of(&read, Some("turn-1")).completed_at.as_ref(), Some(&last_write));
    assert_eq!(turn_of(&read, None).completed_at.as_ref(), Some(&last_write));
    let log = log_of(&first.store, &thread_id);
    assert_eq!(
        (log[log_length].type_name(), &log[log_length].occurred_at),
        ("thread.session-set", &last_write),
        "the settle is the reconcile's first row"
    );
    assert_times_never_go_back(&log);
    next.stop().await.unwrap();
}

/// "a stale pending turn a first load settles ends when its process last wrote, and its notice says when it was noticed"
#[rt::test]
async fn a_stale_pending_turn_ends_at_the_last_write() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    first.stop().await.unwrap();
    let requested_at = first.clock.now_iso();
    append_stranded_turn(&first.store, &thread_id, &requested_at);
    let log_length = length_of(&first.store, &thread_id);

    let next = host_on(&first.store, None);
    next.clock.advance(10 * MINUTE);
    next.orchestrator.reconcile().await;
    let read = snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();

    assert_eq!(ended(&turn_of(&read, None)), (TurnState::Interrupted, Some(requested_at.as_str())));
    assert_eq!(
        timeline(&log_of(&first.store, &thread_id)[log_length..]),
        [pair("thread.session-set", &requested_at), pair("provider.turn.start.failed", &next.clock.now_iso())]
    );
    next.stop().await.unwrap();
}

/// "settles a stale pending turn behind a session already stopped, once: the next host's first load writes nothing"
#[rt::test]
async fn settles_a_stale_pending_turn_behind_a_stopped_session_once() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    turn(&first, &thread_id, "go").await;
    command(&first, &thread_id, AgentChatCommandName::SessionStop, json!({})).await.unwrap();
    first.settle().await.unwrap();
    first.stop().await.unwrap();
    assert_eq!(status_of(&first.store, &thread_id), ThreadSessionStatus::Stopped);
    // A message sent to the stopped session, its send never made.
    let requested_at = first.clock.now_iso();
    append_stranded_turn(&first.store, &thread_id, &requested_at);
    let log = || log_of(&first.store, &thread_id);
    let log_length = log().len();

    let next = host_on(&first.store, None);
    next.clock.advance(10 * MINUTE);
    next.orchestrator.reconcile().await;
    let read = snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();
    next.stop().await.unwrap();
    // The session was `stopped` already, and the settle is written all the same: it is what ends the turn, not a change of the session's state.
    assert_eq!(ended(&turn_of(&read, None)), (TurnState::Interrupted, Some(requested_at.as_str())));
    let appended: Vec<String> = log()[log_length..].iter().map(|event| kind_of(event)).collect();
    assert_eq!(appended, ["thread.session-set", "provider.turn.start.failed"]);
    let settled = log().len();

    // A later host lifetime finds nothing stale: no second notice, nothing at all.
    let third = host_on(&first.store, None);
    third.clock.advance(11 * MINUTE);
    third.orchestrator.reconcile().await;
    let again = snapshot(&third, &thread_id).await;
    third.settle().await.unwrap();
    third.stop().await.unwrap();
    assert_eq!(log().len(), settled, "the second load appends nothing");
    assert_eq!(turn_of(&again, None).state, TurnState::Interrupted);
    assert_eq!(log().iter().filter(|event| kind_of(event) == "provider.turn.start.failed").count(), 1, "one notice, once");
}

/// "never ends a turn before it started: a line flushed out of order after the start does not set the time"
#[rt::test]
async fn never_ends_a_turn_before_it_started() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    turn(&first, &thread_id, "long job").await;
    let started_at = first.clock.now_iso();
    // Ingestion stamps a flushed message with its first delta's time: the last line the process wrote can read seconds before the turn's start.
    let early = json!({ "messageId": "assistant:early", "role": "assistant", "text": "Starting on it", "streaming": false, "turnId": "turn-1" });
    let early = written_at(sunk(&thread_id, "thread.message-sent", early), &date::iso(ms(&started_at) - 2_000));
    sink(&first, &thread_id, vec![early]).await;
    first.settle().await.unwrap();
    first.stop().await.unwrap();
    let before = log_of(&first.store, &thread_id);
    let log_length = before.len();
    assert!(ms(&before[log_length - 1].occurred_at) < ms(&started_at), "the last line reads before the start");

    let next = host_on(&first.store, Some(false));
    next.clock.set(ms(&started_at) + HOUR);
    boot(&next).await;

    let turn = turn_of(&*snapshot(&next, &thread_id).await, Some("turn-1"));
    assert_eq!(ended(&turn), (TurnState::Failed, Some(started_at.as_str())));
    assert_eq!(turn.started_at, Some(started_at));
    // Still never before the line above it.
    let log = log_of(&first.store, &thread_id);
    assert_eq!(log[log_length].type_name(), "thread.session-set");
    assert!(ms(&log[log_length].occurred_at) >= ms(&log[log_length - 1].occurred_at));
    next.stop().await.unwrap();
}

/// "nor ends a turn that never started before it was requested"
#[rt::test]
async fn never_ends_an_unstarted_turn_before_it_was_requested() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    first.stop().await.unwrap();
    let requested_at = first.clock.now_iso();
    append_stranded_turn(&first.store, &thread_id, &requested_at);
    // A line written after the request, stamped seconds before it.
    let late = json!({ "messageId": "assistant:late", "role": "assistant", "text": "late", "streaming": false, "turnId": null });
    push_persisted(&first.store, &thread_id, "thread.message-sent", late, &date::iso(ms(&requested_at) - 2_000));

    let next = host_on(&first.store, None);
    next.clock.advance(10 * MINUTE);
    next.orchestrator.reconcile().await;
    let read = snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();
    assert_eq!(ended(&turn_of(&read, None)), (TurnState::Interrupted, Some(requested_at.as_str())));
    next.stop().await.unwrap();
}

/// "settles at the restart, as it did, when the last line carries no time it can read"
#[rt::test]
async fn settles_at_the_restart_when_the_last_line_has_no_time() {
    let first = new_host(None);
    let thread_id = thread(&first).await;
    turn(&first, &thread_id, "long job").await;
    first.stop().await.unwrap();
    let timeless = json!({ "messageId": "assistant:x", "role": "assistant", "text": "x", "streaming": false, "turnId": "turn-1" });
    push_persisted(&first.store, &thread_id, "thread.message-sent", timeless, "not a time");

    let next = host_on(&first.store, Some(false));
    next.clock.advance(HOUR);
    let restart = next.clock.now_iso();
    boot(&next).await;
    let turn = turn_of(&*snapshot(&next, &thread_id).await, Some("turn-1"));
    assert_eq!(ended(&turn), (TurnState::Failed, Some(restart.as_str())));
    next.stop().await.unwrap();
}

// reconcile: a first load gives a legacy agent the launch id an older host never wrote

/// An OpenCode child as the normaliser wrote it before the relaunch fix: its run started at its own `session.created`, so its start names no launching call, and
/// every later row names the parent `task` part's `callID`.
fn legacy_child_rows(thread_id: &str, child_id: &str) -> Vec<DomainEvent> {
    let over = || json!({ "turnId": "turn-1", "agentId": child_id });
    let call = format!("call_{child_id}");
    vec![
        sunk_row(
            thread_id,
            &format!("start:{child_id}"),
            "task.started",
            json!({ "taskId": child_id, "detail": "Subagent", "taskType": "subagent", "agentKind": "agent", "agentId": child_id }),
            over(),
        ),
        sunk_row(
            thread_id,
            &format!("task-progress:{child_id}"),
            "task.progress",
            json!({
                "taskId": child_id, "title": "Explore the repo", "taskType": "subagent", "agentKind": "agent", "agentId": child_id, "toolUseId": call
            }),
            over(),
        ),
        sunk_row(
            thread_id,
            &format!("done:{child_id}"),
            "task.completed",
            json!({
                "taskId": child_id, "status": "completed", "taskType": "subagent", "agentKind": "agent", "agentId": child_id, "title": "Explore the repo",
                "toolUseId": call
            }),
            over(),
        ),
    ]
}

fn host_for(adapter: AgentAdapterId, store: Option<&Rc<FakeThreadStore>>) -> TestHost {
    let scripted = create_scripted_adapter(ScriptedAdapterOptions { id: Some(adapter), ..Default::default() });
    create_test_host(TestHostOptions { store: store.cloned(), adapters: only(&scripted), ..Default::default() })
}

/// An OpenCode thread whose last host died after `legacy_child_rows`, its head at rest.
async fn legacy_thread() -> (Rc<FakeThreadStore>, String, usize) {
    let first = host_for(AgentAdapterId::Opencode, None);
    let thread_id = first.create_thread(TestThreadInput { ref_id: Some("opencode".to_owned()), ..Default::default() }).await.unwrap();
    sink(&first, &thread_id, legacy_child_rows(&thread_id, "ses_child")).await;
    first.settle().await.unwrap();
    first.stop().await.unwrap();
    let log_length = length_of(&first.store, &thread_id);
    (first.store.clone(), thread_id, log_length)
}

/// Each appended launch row: its task, launch id and turn.
fn launches_in(events: &[Rc<DomainEvent>]) -> Vec<Value> {
    let launches = events.iter().filter_map(|event| activity_of(event)).filter(|row| row.activity_kind == "task.started");
    launches.map(|row| json!([row.payload["taskId"], row.payload["toolUseId"], row.turn_id])).collect()
}

/// "an OpenCode thread's first load names the agent's launch: it still reads completed, and a relaunch reopens it"
#[rt::test]
async fn a_first_load_names_a_legacy_agents_launch() {
    let (store, thread_id, log_length) = legacy_thread().await;
    let next = host_for(AgentAdapterId::Opencode, Some(&store));
    boot(&next).await;
    assert_eq!(length_of(&store, &thread_id), log_length, "boot appends nothing to a thread it did not fold");

    let read = snapshot(&next, &thread_id).await;
    let appended = log_of(&store, &thread_id)[log_length..].to_vec();
    assert_eq!(launches_in(&appended), [json!(["ses_child", "legacy-launch:ses_child", "turn-1"])]);
    assert_eq!(appended.len(), 1, "nothing else is written");
    assert_eq!(roster_of(&read.items), [pair("ses_child", "completed")]);

    // A host with the relaunch fix re-prompts the child under a new call, inside a live turn: the host's own fold reopens it.
    let relaunch = json!({
        "taskId": "ses_child", "detail": "Explore the repo", "taskType": "subagent", "agentKind": "agent", "agentId": "ses_child", "toolUseId": "call_again"
    });
    let relaunched = vec![
        sunk(&thread_id, "thread.session-set", session("running", Some("turn-2"))),
        sunk_row(&thread_id, "relaunch", "task.started", relaunch, json!({ "turnId": "turn-2", "agentId": "ses_child" })),
    ];
    sink(&next, &thread_id, relaunched).await;
    next.settle().await.unwrap();
    let after = snapshot(&next, &thread_id).await;
    let roster: Vec<_> = after.roster.iter().map(|agent| (agent.id.as_str(), agent.status.as_str(), agent.activation_count)).collect();
    assert_eq!(roster, [("ses_child", "running", 2)]);
    next.stop().await.unwrap();
}

/// "a second load appends nothing"
#[rt::test]
async fn a_second_load_of_a_legacy_thread_appends_nothing() {
    let (store, thread_id, log_length) = legacy_thread().await;
    for _ in 0..2 {
        let next = host_for(AgentAdapterId::Opencode, Some(&store));
        next.orchestrator.reconcile().await;
        snapshot(&next, &thread_id).await;
        next.settle().await.unwrap();
        next.stop().await.unwrap();
        assert_eq!(length_of(&store, &thread_id), log_length + 1);
    }
}

/// "an orphaned Codex thread gets it in the reconcile, before a continuation's process can relaunch anything"
#[rt::test]
async fn an_orphaned_codex_thread_gets_the_launch_id_in_the_reconcile() {
    let first = host_for(AgentAdapterId::Codex, None);
    let thread_id = first.create_thread(TestThreadInput { ref_id: Some("codex".to_owned()), ..Default::default() }).await.unwrap();
    turn(&first, &thread_id, "go").await;
    sink(&first, &thread_id, legacy_child_rows(&thread_id, "thr-child")).await;
    first.settle().await.unwrap();
    first.stop().await.unwrap();
    let log_length = length_of(&first.store, &thread_id);

    let next = create_test_host(TestHostOptions {
        store: Some(first.store.clone()),
        adapters: only(&promptless_codex()),
        continuation_enabled: always(true),
        ..Default::default()
    });
    boot(&next).await;
    let appended = log_of(&first.store, &thread_id)[log_length..].to_vec();
    assert_eq!(launches_in(&appended), [json!(["thr-child", "legacy-launch:thr-child", "turn-1"])]);
    let launch_at = appended.iter().position(|event| kind_of(event) == "task.started").unwrap();
    let prepared_at = appended.iter().position(|event| is_session(event, ThreadSessionStatus::Starting)).unwrap();
    assert!(launch_at < prepared_at, "named before the continuation is prepared");
    next.stop().await.unwrap();
}

/// "never on a first load that finds the thread live"
#[rt::test]
async fn never_names_a_launch_on_a_first_load_that_finds_the_thread_live() {
    let (store, thread_id, log_length) = legacy_thread().await;
    let next = host_for(AgentAdapterId::Opencode, Some(&store));
    next.orchestrator.reconcile().await;
    start_session(&next.adapter, &thread_id).await.unwrap();
    snapshot(&next, &thread_id).await;
    next.settle().await.unwrap();
    assert_eq!(length_of(&store, &thread_id), log_length);
    next.stop().await.unwrap();
}
