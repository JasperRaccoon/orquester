//! Port of apps/daemon/src/agent-host/orchestration/fix-wave.test.ts
//!
//! Orchestrator regressions: cold load, failed sends, deletion, watchdog, payload slimming, plans, attachment caps, reverts.
use crate::assert_matches_re;
use crate::support::{activities, command, ingest, runtime_event, text};
use orq_agent_host_1::agent_host::services::{AttachmentPutInput, ThreadStore};
use orq_agent_host_2::agent_host::orchestration::testing::{
    ScriptedCallKind, ScriptedFailure, TestHost, TestHostOptions, TestThreadInput, count_calls, create_test_host, push_activity,
};
use orq_agent_host_boxes_1::agent_host::adapter::AgentAdapter;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::{ThreadReadOptions, ThreadSubscription};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatCommandName, PLAN_IMPLEMENTATION_PROMPT_PREFIX, ThreadReadResponse, ThreadSessionStatus};
use rt::promise::tick;
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error, json, time};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn cmd() -> String {
    thread_local!(static SEQ: Cell<i64> = const { Cell::new(0) });
    SEQ.set(SEQ.get() + 1);
    format!("fw-{}", SEQ.get())
}
fn host() -> TestHost {
    create_test_host(TestHostOptions::default())
}
async fn turn(host: &TestHost, thread_id: &str, input: &str) {
    command(host, thread_id, AgentChatCommandName::Turn, json!({ "commandId": cmd(), "input": input })).await;
}
async fn new_thread(host: &TestHost) -> String {
    host.create_thread(TestThreadInput::default()).await.unwrap()
}
fn session(status: &str) -> Value {
    json!({ "session": { "status": status, "activeTurnId": null } })
}
/// The thread's snapshot, as the wire has it.
async fn snapshot(host: &TestHost, thread_id: &str) -> Value {
    let read = host.orchestrator.read_thread(thread_id, None, ThreadReadOptions::default()).await.unwrap();
    assert!(matches!(read, ThreadReadResponse::Snapshot { .. }));
    json::to_value(&read)["thread"].clone()
}

/// A settled turn with its completion checkpoint, the way a real thread gets one: the prompt and the `/turn` command's pending row, the provider's id
/// adopted by a `running` session, `ready`, then the checkpoint.
async fn seed_checkpointed_turn(host: &TestHost, thread_id: &str, turn_id: &str, turn_count: i64) {
    let message_id = format!("user:{turn_id}");
    let checkpoint = json!({
        "turnCount": turn_count, "turnId": turn_id, "ref": format!("refs/orquester/checkpoints/x/turn/{turn_count}"), "status": "ready",
        "files": [], "assistantMessageId": null, "completedAt": host.clock.now_iso()
    });
    for (name, kind, payload) in [
        ("message", "thread.message-sent", json!({ "messageId": message_id, "role": "user", "text": turn_id, "streaming": false, "turnId": null })),
        ("start", "thread.turn-start-requested", json!({ "turnId": null, "messageId": message_id, "interactionMode": "default" })),
        ("running", "thread.session-set", json!({ "session": { "status": "running", "activeTurnId": turn_id } })),
        ("ready", "thread.session-set", session("ready")),
        ("checkpoint", "thread.turn-diff-completed", checkpoint),
    ] {
        ingest(host, thread_id, &format!("{turn_id}:{name}"), kind, payload).await;
    }
}

/// The row of a turn that could not start, its payload as JSON text; empty without one.
fn start_failure(host: &TestHost, thread_id: &str) -> String {
    let row = activities(&host.store, thread_id).into_iter().find(|row| row["activityKind"] == "provider.turn.start.failed");
    row.map(|row| json::stringify(&row["payload"])).unwrap_or_default()
}

/// one runtime per thread under concurrent first-touches — a subscription taken while the thread is cold still receives events
#[rt::test]
async fn a_subscription_taken_while_the_thread_is_cold_receives_events() {
    let first = host();
    let thread_id = first.create_thread(TestThreadInput { thread_id: Some("cold-1".to_owned()), ..Default::default() }).await.unwrap();
    // Drop the loaded runtime so the next touch is genuinely cold, and make the log read take a turn of the loop the way a real disk read does.
    first.orchestrator.stop().await.unwrap();

    let next = create_test_host(TestHostOptions { store: Some(first.store.clone()), ..Default::default() });
    let original = next.store.original();
    next.store.overrides.read_all.set(Rc::new(move |id| {
        let (original, id) = (original.clone(), id.to_owned());
        rt::spawn(async move {
            tick().await;
            original.read_all(&id).await
        })
    }));

    let seen = Rc::<RefCell<Vec<String>>>::default();
    let told = seen.clone();
    // The tab-open flow: the read and the subscribe are issued together.
    let read = next.orchestrator.read_thread(&thread_id, None, ThreadReadOptions::default());
    let subscribed = next.orchestrator.subscribe(
        &thread_id,
        ThreadSubscription::new(Rc::new(move |events| told.borrow_mut().extend(events.iter().map(|event| event.type_name().to_owned())))),
    );
    read.await.unwrap();
    let subscription = subscribed.await.unwrap();

    command(&next, &thread_id, AgentChatCommandName::Mode, json!({ "commandId": cmd(), "runtimeMode": "auto" })).await;
    next.settle().await.unwrap();
    assert_eq!(*seen.borrow(), ["thread.runtime-mode-set"], "the subscriber must be on the runtime the command publishes into");
    subscription.off();
    next.stop().await.unwrap();
}

/// a failed sendTurn settles the session instead of leaving it starting — persists error, so /session/stop and /revert can still recover the
/// thread
#[rt::test]
async fn a_failed_send_turn_settles_the_session() {
    let host = host();
    let thread_id = new_thread(&host).await;
    host.adapter.fail_next(ScriptedFailure::SendTurn, Error::new("provider refused the turn"));
    turn(&host, &thread_id, "go").await;
    host.settle().await.unwrap();

    let head = host.store.head(&thread_id);
    assert_eq!(head.session.status, ThreadSessionStatus::Error);
    assert_eq!(head.session.active_turn_id, None);
    assert_matches_re!(head.session.last_error.unwrap(), "provider refused the turn");
    assert!(!start_failure(&host, &thread_id).is_empty(), "and the failure is still a timeline row");
    host.stop().await.unwrap();
}

/// a failed sendTurn settles the session instead of leaving it starting — a send the host's own stop tears down is no failure of the turn
#[rt::test]
async fn a_send_the_hosts_own_stop_tears_down_is_no_failure() {
    let host = host();
    let thread_id = new_thread(&host).await;
    let (sending, asked) = (Rc::new(Deferred::new()), Rc::new(Deferred::new()));
    let (stopped, reached) = (sending.clone(), asked.clone());
    host.adapter.overrides.send_turn.set(Rc::new(move |_| {
        reached.resolve(());
        let stopped = stopped.promise();
        rt::spawn(async move {
            stopped.await;
            Err(Error::new("the session was stopped"))
        })
    }));
    turn(&host, &thread_id, "go").await;
    asked.promise().await;
    host.orchestrator.begin_teardown();
    sending.resolve(());
    host.settle().await.unwrap();

    assert_eq!(activities(&host.store, &thread_id), Vec::<Value>::new());
    assert_eq!(host.store.head(&thread_id).session.status, ThreadSessionStatus::Starting, "the next host settles it");
    host.stop().await.unwrap();
}

/// deleting a thread tells its open streams — delivers the terminal deletion event to subscribers
#[rt::test]
async fn deleting_a_thread_delivers_the_terminal_event() {
    let host = host();
    let thread_id = new_thread(&host).await;
    let deleted = Rc::new(Cell::new(false));
    let seen = deleted.clone();
    let listener = ThreadSubscription::new(Rc::new(move |events| {
        if events.iter().any(|event| event.as_deleted().is_some()) {
            seen.set(true);
        }
    }));
    host.orchestrator.subscribe(&thread_id, listener).await.unwrap();
    host.orchestrator.delete_thread(&thread_id).await.unwrap();
    assert!(deleted.get(), "the last frame still reaches the open stream");
    host.stop().await.unwrap();
}

/// a continuation arms the turn watchdog — the resumed turn has a liveness bound like any other
#[rt::test(paused)]
async fn a_continuation_arms_the_turn_watchdog() {
    let opted = || TestHostOptions { continuation_enabled: Some(Rc::new(|_| true)), ..Default::default() };
    let first = create_test_host(opted());
    let thread_id = new_thread(&first).await;
    turn(&first, &thread_id, "long").await;
    first.settle().await.unwrap();
    first.stop().await.unwrap();

    let next = create_test_host(TestHostOptions { store: Some(first.store.clone()), ..opted() });
    next.boot().await;
    assert_eq!(count_calls(&next.adapter, ScriptedCallKind::SendTurn), 1);

    // The watchdog only arms once the protocol shows observable progress, so drive it: without a watchdog on the continuation path the consumer
    // observes nothing at all, so no timer ever arms and the resumed turn has no liveness bound.
    let consumed = next.orchestrator.consume(next.adapter.clone());
    let emit = |event_id: &str, kind: &str, payload: Value| {
        next.adapter.emit(runtime_event(json!({
            "eventId": event_id, "threadId": thread_id, "createdAt": next.clock.now_iso(), "type": kind, "turnId": "turn-1", "payload": payload
        })));
    };
    emit("t", "turn.started", json!({}));
    emit("d", "content.delta", json!({ "streamKind": "assistant_text", "delta": "hi" }));
    tick().await;
    tick().await;
    next.clock.advance(10 * 60_000);
    time::advance(10 * 60_000).await;
    next.settle().await.unwrap();
    let head = next.store.head(&thread_id);
    assert_eq!(head.session.status, ThreadSessionStatus::Error);
    assert_eq!(head.session.active_turn_id, None);
    assert!(activities(&next.store, &thread_id).iter().any(|row| row["activityKind"] == "runtime.error"));
    next.adapter.close();
    consumed.await;
    next.stop().await.unwrap();
}

/// activity payloads are slimmed on the way out, not on disk — the snapshot caps a huge tool payload and stamps truncated
#[rt::test]
async fn the_snapshot_caps_a_huge_tool_payload() {
    let host = host();
    let thread_id = new_thread(&host).await;
    let huge = "x".repeat(32_768);
    let payload = json!({ "itemType": "command_execution", "data": { "output": huge } });
    push_activity(&host, &thread_id, json!({ "id": "tool-1", "activityKind": "tool.completed", "tone": "tool", "payload": payload })).await;
    host.settle().await.unwrap();

    let thread = snapshot(&host, &thread_id).await;
    let item = thread["items"].as_array().unwrap().iter().find(|item| item["id"] == "tool-1").expect("the row");
    assert_eq!(item["kind"], "activity");
    assert!(json::stringify(&item["payload"]).len() < huge.len(), "a multi-MB tool result must not reach the wire in full");
    assert_eq!(item["payload"]["truncated"], true);

    // …and the full payload is still readable for "load full output".
    let full = json::to_value(&host.orchestrator.read_item(&thread_id, "tool-1").await.unwrap().expect("the whole row"));
    assert_eq!(full["kind"], "activity");
    assert_eq!(text(&full["payload"]["data"]["output"]).len(), huge.len());
    host.stop().await.unwrap();
}

/// hasActionableProposedPlan means the LATEST plan is unimplemented — clears once the user sends the implementation turn
#[rt::test]
async fn an_actionable_plan_clears_once_it_is_implemented() {
    let host = host();
    let thread_id = new_thread(&host).await;
    let plan = json!({ "id": "plan-1", "activityKind": "turn.proposed.completed", "payload": { "planMarkdown": "# plan" } });
    push_activity(&host, &thread_id, plan).await;
    host.settle().await.unwrap();
    let actionable = || host.orchestrator.summary(&thread_id).expect("a loaded thread").fields.has_actionable_proposed_plan == Some(true);
    assert!(actionable());

    turn(&host, &thread_id, &format!("{PLAN_IMPLEMENTATION_PROMPT_PREFIX}# plan")).await;
    host.settle().await.unwrap();
    assert!(!actionable(), "a plan the user already implemented is not actionable");
    host.stop().await.unwrap();
}

/// A stored attachment whose file is one byte over the image cap, as the client claims it: a small image.
async fn oversized_image(host: &TestHost, dir: &TempDir, thread_id: &str) -> Value {
    let big = dir.write("big.png", "");
    rt::fs::truncate(&big, 10 * 1024 * 1024 + 1).await.unwrap();
    assert!(rt::fs::sync::stat(&big).unwrap().size > 10 * 1024 * 1024);
    let input = AttachmentPutInput {
        thread_id: thread_id.to_owned(),
        name: "big.png".to_owned(),
        mime_type: Some("application/octet-stream".to_owned()),
        source_path: big,
    };
    let stored = json::to_value(&host.store.put_attachment(input).await.unwrap());
    json!({ "type": "image", "id": stored["id"], "name": "big.png", "mimeType": "image/png", "sizeBytes": 1_000 })
}
const OVER_THE_CAP: &str = "10485761 bytes.*10485760-byte limit";

/// the image cap is re-checked against the stat'd file at dispatch — refuses a 'small image' that is really a large file
#[rt::test]
async fn a_small_image_that_is_really_a_large_file_is_refused() {
    let dir = temp_dir("agent-host-attach-");
    let host = host();
    let thread_id = new_thread(&host).await;
    let image = oversized_image(&host, &dir, &thread_id).await;
    command(&host, &thread_id, AgentChatCommandName::Turn, json!({ "commandId": cmd(), "input": "look", "attachments": [image] })).await;
    host.settle().await.unwrap();
    assert_eq!(count_calls(&host.adapter, ScriptedCallKind::SendTurn), 0, "the turn must not reach the provider");
    assert_matches_re!(start_failure(&host, &thread_id), OVER_THE_CAP);
    host.stop().await.unwrap();
}

// Every path to the provider re-checks the stored file's real size, not the size the client claimed.

/// a turn queued behind a compaction
#[rt::test]
async fn a_turn_queued_behind_a_compaction_is_re_checked() {
    let dir = temp_dir("agent-host-attach-");
    let host = host();
    let thread_id = new_thread(&host).await;
    turn(&host, &thread_id, "first").await;
    host.settle().await.unwrap();
    ingest(&host, &thread_id, "settle-for-compact", "thread.session-set", session("ready")).await;
    let gate = Deferred::<()>::new();
    let (original, opened) = (host.adapter.original(), gate.promise());
    host.adapter.overrides.compact.set(Rc::new(move |id| {
        let (original, opened, id) = (original.clone(), opened.clone(), id.to_owned());
        rt::spawn(async move {
            opened.await;
            original.compact(&id).await
        })
    }));
    command(&host, &thread_id, AgentChatCommandName::Compact, json!({ "commandId": cmd() })).await;
    tick().await;

    let image = oversized_image(&host, &dir, &thread_id).await;
    command(&host, &thread_id, AgentChatCommandName::Turn, json!({ "commandId": cmd(), "input": "queued", "attachments": [image] })).await;
    tick().await;
    gate.resolve(());
    host.settle().await.unwrap();

    assert_eq!(count_calls(&host.adapter, ScriptedCallKind::SendTurn), 1, "only the first turn reached the provider");
    assert_matches_re!(start_failure(&host, &thread_id), OVER_THE_CAP);
    host.stop().await.unwrap();
}

/// a message-mode answer's steer
#[rt::test]
async fn a_message_mode_answers_steer_is_re_checked() {
    let dir = temp_dir("agent-host-attach-");
    let host = host();
    let thread_id = new_thread(&host).await;
    turn(&host, &thread_id, "go").await;
    host.settle().await.unwrap();
    let question = json!({ "id": "Which branch?", "header": "Branch", "question": "Which branch?", "options": [] });
    let payload = json!({ "requestId": "codex-async:t:7", "questions": [question], "responseMode": "message", "dismissible": true });
    let row = json!({
        "id": "question:codex-async:t:7", "tone": "approval", "activityKind": "user-input.requested", "summary": "Which branch?", "payload": payload
    });
    push_activity(&host, &thread_id, row).await;
    host.settle().await.unwrap();
    let before = count_calls(&host.adapter, ScriptedCallKind::SendTurn);

    let image = oversized_image(&host, &dir, &thread_id).await;
    let answer = json!({
        "commandId": cmd(), "requestId": "codex-async:t:7", "answers": { "Which branch?": "main" },
        "attachmentsByQuestionId": { "Which branch?": [image] }
    });
    command(&host, &thread_id, AgentChatCommandName::Answer, answer).await;
    host.settle().await.unwrap();

    assert_eq!(count_calls(&host.adapter, ScriptedCallKind::SendTurn), before, "the answer's steer must not reach the provider");
    assert_matches_re!(start_failure(&host, &thread_id), OVER_THE_CAP);
    host.stop().await.unwrap();
}

/// a pending turn row is adopted, never settled — a `ready` session state while a turn start is in flight does not complete it
#[rt::test]
async fn a_ready_session_does_not_complete_a_turn_start_in_flight() {
    let host = host();
    let thread_id = new_thread(&host).await;
    turn(&host, &thread_id, "go").await;
    // What the adapter reports the moment its session is up, before the provider has minted a turn id: the exact frame the E2E trace saw at seq 4, one
    // step after `thread.turn-start-requested`.
    ingest(&host, &thread_id, "ready", "thread.session-set", session("ready")).await;
    host.settle().await.unwrap();

    let thread = snapshot(&host, &thread_id).await;
    let phantom = |turn: &&Value| turn["turnId"].is_null() && turn["state"] == "completed";
    let phantoms = thread["turns"].as_array().unwrap().iter().filter(phantom).count();
    assert_eq!(phantoms, 0, "one user message must not grow a phantom completed turn");
    host.stop().await.unwrap();
}

/// a capture for a reverted turn never resurrects the head — drops a turn-diff whose turn count is above the revert target
#[rt::test]
async fn a_capture_for_a_reverted_turn_never_resurrects_the_head() {
    let host = host();
    let thread_id = new_thread(&host).await;
    // Three started turns, each with its checkpoint: turns count by ORDER, so a rewind to 2 needs two turns to keep.
    for turn_count in 1..=3 {
        seed_checkpointed_turn(&host, &thread_id, &format!("turn-{turn_count}"), turn_count).await;
    }
    host.settle().await.unwrap();
    command(&host, &thread_id, AgentChatCommandName::Revert, json!({ "commandId": cmd(), "targetTurnCount": 2 })).await;
    host.settle().await.unwrap();
    assert_eq!(snapshot(&host, &thread_id).await["head"]["turnCount"], 2);

    // The in-flight turn's capture lands after the revert, with no `turn.started` since it, so the guard is still armed. The fold cannot place the
    // turn, so the capture falls back to the derived counter.
    host.checkpoints.turn_count.set(3);
    let consumed = host.orchestrator.consume(host.adapter.clone());
    host.adapter.emit(runtime_event(json!({
        "eventId": "late", "threadId": thread_id, "createdAt": host.clock.now_iso(), "type": "turn.completed", "turnId": "turn-4",
        "payload": { "state": "completed" }
    })));
    tick().await;
    host.settle().await.unwrap();
    assert_eq!(snapshot(&host, &thread_id).await["head"]["turnCount"], 2, "the revert must stay reverted");
    host.adapter.close();
    consumed.await;
    host.stop().await.unwrap();
}
