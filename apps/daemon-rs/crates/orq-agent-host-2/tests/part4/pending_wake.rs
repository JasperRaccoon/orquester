//! Port of apps/daemon/src/agent-host/orchestration/pending-wake.test.ts
//!
//! Pending wakes (`pending_wake.rs`) and real background liveness, headlessly.
//!
//! Replays the timeline of the incident `pending_wake.rs` describes (2026-10-23, thread bbd7145a; the drain-restart stopped the host at 09:20:12.409) on
//! the host, then on the host after it.
use crate::support::*;
use indexmap::IndexSet;
use orq_agent_host_1::agent_host::services::AppendableDomainEvent;
use orq_agent_host_boxes_1::agent_host::adapter::{AgentAdapter, SendTurnInput};
use orq_agent_host_ingestion_1::agent_host::ingestion::activities::{RuntimeEventToActivitiesOptions, runtime_event_to_activities};
use orq_agent_host_orchestration_1::agent_host::orchestration::continuation_prompt::is_continuation_prompt;
use orq_agent_host_orchestration_1::agent_host::orchestration::pending_wake::{
    WAKE_NOTE_SUMMARY, WakeNoteOutcome, is_host_restart_prompt, wake_note_detail, wake_prompt, with_wake_task,
};
use orq_agent_host_support_1::agent_host::host_protocol::CONTINUATION_PROMPT;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, DomainEvent, InteractionMode, PendingWake, PendingWakeTask, ProviderSessionBinding, RuntimeEvent, ThreadHead,
};
use rt::{Error, Promise, re};
use std::cell::RefCell;
use std::rc::Rc;

const THREAD: &str = "bbd7145a-6fb8-4b02-bebe-5a5a97943e22";
const SUBAGENT: &str = "a848b4c83033e0f67";
const RESULT: &str = "All four items (A to D) are fixed and committed on `t3gap/fix-auth`, and the tree is clean. The full daemon suite has one failure: the MCP tool-description size check.";
const OUTPUT_FILE: &str = "/var/lib/orquester/tmp/claude-999/tasks/a848b4c83033e0f67.output";

/// The background tasks an adapter says still run.
type Live = Rc<RefCell<IndexSet<String>>>;

/// A Claude stand-in: it wakes the agent for a finished background task, and knows which still run. A provider never reuses a turn id: the ones an
/// earlier host handed out, below `first_turn`, are burnt.
fn claude(first_turn: usize) -> (Rc<ScriptedAdapter>, Live) {
    let adapter = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Claude),
        capabilities: Some(AdapterCapabilities {
            wakes_on_background_completion: Some(true),
            supports_task_stop: Some(true),
            ..scripted_adapter::default_scripted_capabilities()
        }),
        ..Default::default()
    });
    for _ in 1..first_turn {
        let input = SendTurnInput {
            thread_id: "burn".to_owned(),
            input: String::new(),
            attachments: vec![],
            model_selection: None,
            interaction_mode: InteractionMode::Default,
            continuation: None,
        };
        adapter.send_turn(input).detach();
    }
    let live = Live::default();
    let known = live.clone();
    adapter.overrides.background_task_live.set(Rc::new(move |_, task_id| Some(known.borrow().contains(task_id))));
    (adapter, live)
}

/// The ingestion the real host runs, for the shapes these tests emit.
fn translate(host: &TestHost) {
    host.ingestion.translate.set(Rc::new(|event: &RuntimeEvent| {
        let wire = rt::json::to_value(event);
        let of = |r#type: &str, payload: Value| -> AppendableDomainEvent {
            rt::json::from_value(json!({
                "seq": 0, "eventId": format!("ingest-{}", text(&wire["eventId"])), "threadId": wire["threadId"], "occurredAt": wire["createdAt"],
                "commandId": null, "causationEventId": null, "metadata": {}, "type": r#type, "payload": payload,
            }))
            .unwrap()
        };
        let session = |status: &str, active: &Value| vec![of("thread.session-set", json!({ "session": { "status": status, "activeTurnId": active } }))];
        match text(&wire["type"]) {
            "turn.started" => session("running", &wire["turnId"]),
            "turn.completed" => session("ready", &Value::Null),
            "session.state.changed" => session("running", &Value::Null),
            _ => runtime_event_to_activities(event, RuntimeEventToActivitiesOptions::default())
                .iter()
                .map(|activity| of("thread.activity-appended", json!({ "activity": activity })))
                .collect(),
        }
    }));
}

struct Scene {
    host: TestHost,
    live: Live,
    consumed: Promise<()>,
}
impl Scene {
    async fn at(&self, iso: &str) {
        self.host.clock.set(rt::date::parse(iso) as i64);
        settle(&self.host).await;
    }
    fn emit(&self, r#type: &str, payload: Value) {
        emit(&self.host, THREAD, r#type, json!({ "payload": payload }));
    }
    fn emit_turn(&self, r#type: &str, turn_id: &str) {
        emit(&self.host, THREAD, r#type, turn_event(r#type, turn_id));
    }
    /// End the adapter's stream, then stop the host.
    async fn end(&self) {
        self.host.adapter.close();
        self.consumed.clone().await;
        stop(&self.host).await;
    }
}

fn turn_event(r#type: &str, turn_id: &str) -> Value {
    json!({ "turnId": turn_id, "payload": if r#type == "turn.completed" { json!({ "state": "completed" }) } else { json!({}) } })
}

/// The bbd7145a thread up to 09:20:10.905: a turn that launched the subagent settled long ago, the subagent works on in the background.
async fn scene_before_the_end() -> Scene {
    let (adapter, live) = claude(1);
    let host = create_test_host(with_adapter(&adapter));
    translate(&host);
    host.clock.set(rt::date::parse("2026-10-23T06:17:00.000Z") as i64);
    settle(&host).await;
    let input = TestThreadInput { thread_id: Some(THREAD.to_owned()), ref_id: Some("claude".to_owned()), ..Default::default() };
    host.create_thread(input).await.unwrap();
    let consumed = host.orchestrator.consume(adapter.clone());
    let scene = Scene { host, live, consumed };
    turn(&scene.host, THREAD, "fix the ten gaps, one subagent each").await;
    let turn_id = adapter.turn_ids.borrow().last().unwrap().clone();
    scene.emit_turn("turn.started", &turn_id);
    scene.live.borrow_mut().insert(SUBAGENT.to_owned());
    scene.emit(
        "task.started",
        json!({ "taskId": SUBAGENT, "taskType": "local_agent", "title": "Fix: revocable auth sessions", "toolUseId": "toolu_01XGoPPMSzQwDsVGr7JMifeZ" }),
    );
    settle(&scene.host).await;
    scene.at("2026-10-23T06:17:30.000Z").await;
    scene.emit_turn("turn.completed", &turn_id);
    scene.at("2026-10-23T09:19:59.000Z").await;
    assert_eq!(scene.host.orchestrator.background_work_thread_ids(), [THREAD], "the subagent works on after its turn");
    scene
}

/// 09:20:10.905: the subagent's own end: `task.updated`, then `task.completed` with its result.
async fn subagent_ends(scene: &Scene) {
    scene.at("2026-10-23T09:20:10.905Z").await;
    scene.live.borrow_mut().shift_remove(SUBAGENT);
    scene.emit(
        "task.updated",
        json!({
            "taskId": SUBAGENT, "taskType": "local_agent", "title": "Fix: revocable auth sessions", "status": "completed",
            "endedAt": "2026-10-23T09:20:10.903Z",
        }),
    );
    scene.emit(
        "task.completed",
        json!({
            "taskId": SUBAGENT, "taskType": "local_agent", "title": "Fix: revocable auth sessions", "status": "completed", "summary": RESULT,
            "outputFile": OUTPUT_FILE,
        }),
    );
    settle(&scene.host).await;
}

/// The input of every turn sent for the thread.
fn sends_of(host: &TestHost) -> Vec<String> {
    let calls = host.adapter.calls.borrow();
    let sends = calls.iter().filter(|call| call.kind == ScriptedCallKind::SendTurn && call.thread_id.as_deref() == Some(THREAD));
    sends.map(|call| text(&call.detail.as_ref().unwrap()["input"]).to_owned()).collect()
}

/// The `payload.detail` of each wake note.
fn notes_of(host: &TestHost) -> Vec<String> {
    let rows = activities(host, THREAD);
    rows.iter().filter(|row| row["summary"] == WAKE_NOTE_SUMMARY).map(|row| text(&row["payload"]["detail"]).to_owned()).collect()
}

fn pending_wake_of(host: &TestHost) -> Option<PendingWake> {
    host.store.heads.borrow().get(THREAD).and_then(|head| head.pending_wake.clone())
}

fn pending_wakes(host: &TestHost) -> Value {
    rt::json::to_value(&host.orchestrator.pending_wakes())
}

// a pending wake holds the drain until the provider's wake turn starts (bbd7145a)

/// "the subagent's end, while no turn runs, is a pending wake — on /health and on meta.json"
#[rt::test]
async fn an_end_while_no_turn_runs_is_a_pending_wake() {
    let scene = scene_before_the_end().await;
    let host = &scene.host;
    subagent_ends(&scene).await;
    assert!(host.orchestrator.background_work_thread_ids().is_empty(), "no background work is left…");
    assert!(host.orchestrator.active_turn_thread_ids().is_empty(), "…and no turn runs: the old drain went ahead here");
    assert_eq!(pending_wakes(host), json!([{ "threadId": THREAD, "since": "2026-10-23T09:20:10.905Z" }]));
    let mark = pending_wake_of(host).unwrap();
    assert_eq!(mark.tasks.len(), 1);
    let task = rt::json::to_value(&mark.tasks[0]);
    assert_eq!(
        json!({ "taskId": task["taskId"], "title": task["title"], "result": task["result"], "outputFile": task["outputFile"] }),
        json!({ "taskId": SUBAGENT, "title": "Fix: revocable auth sessions", "result": RESULT, "outputFile": OUTPUT_FILE }),
        "one entry, the summary its task.completed carried"
    );

    // 09:20:11.005: the CLI starts streaming the parent's wake: still no turn.
    scene.at("2026-10-23T09:20:11.005Z").await;
    scene.emit("session.state.changed", json!({ "state": "running", "reason": "wake:streaming" }));
    settle(host).await;
    assert_eq!(host.orchestrator.pending_wakes().len(), 1, "streaming is not a turn yet");

    // The wake's turn opens: the agent has the result.
    scene.at("2026-10-23T09:20:12.900Z").await;
    scene.emit_turn("turn.started", "wake-turn");
    settle(host).await;
    assert!(host.orchestrator.pending_wakes().is_empty());
    assert!(pending_wake_of(host).is_none(), "cleared on meta.json too");
    assert_eq!(host.orchestrator.active_turn_thread_ids(), [THREAD], "the wake turn itself holds the drain now");
    scene.emit_turn("turn.completed", "wake-turn");
    settle(host).await;
    assert!(host.orchestrator.active_turn_thread_ids().is_empty());
    assert!(host.orchestrator.pending_wakes().is_empty(), "settled: the drain may proceed");
    scene.end().await;
}

/// "an end during a running turn, a stop, and a subagent's own shell are no wake"
#[rt::test]
async fn an_end_during_a_turn_a_stop_and_a_subagents_shell_are_no_wake() {
    let scene = scene_before_the_end().await;
    let host = &scene.host;
    scene.emit("task.started", json!({ "taskId": "shell-of-agent", "taskType": "local_bash", "agentId": "other-agent" }));
    scene.emit("task.completed", json!({ "taskId": "shell-of-agent", "taskType": "local_bash", "agentId": "other-agent", "status": "completed" }));
    scene.emit("task.completed", json!({ "taskId": SUBAGENT, "taskType": "local_agent", "status": "stopped" }));
    settle(host).await;
    assert!(host.orchestrator.pending_wakes().is_empty());

    turn(host, THREAD, "and another").await;
    let turn_id = host.adapter.turn_ids.borrow().last().unwrap().clone();
    scene.emit_turn("turn.started", &turn_id);
    scene.emit("task.started", json!({ "taskId": "bg-2", "taskType": "local_agent" }));
    scene.emit("task.completed", json!({ "taskId": "bg-2", "taskType": "local_agent", "status": "completed", "summary": "done" }));
    settle(host).await;
    assert!(host.orchestrator.pending_wakes().is_empty(), "a turn running takes the result in itself");
    scene.end().await;
}

/// "a provider that never wakes for an end (Codex) holds nothing"
#[rt::test]
async fn a_provider_that_never_wakes_holds_nothing() {
    let adapter = scripted(AgentAdapterId::Codex);
    let host = create_test_host(with_adapter(&adapter));
    translate(&host);
    let input = TestThreadInput { thread_id: Some(THREAD.to_owned()), ref_id: Some("codex".to_owned()), ..Default::default() };
    host.create_thread(input).await.unwrap();
    let consumed = host.orchestrator.consume(adapter.clone());
    emit(&host, THREAD, "task.started", json!({ "payload": { "taskId": "child", "taskType": "subagent", "agentId": "child" } }));
    let end = json!({ "taskId": "child", "taskType": "subagent", "agentId": "child", "status": "completed", "summary": "done" });
    emit(&host, THREAD, "task.completed", json!({ "payload": end }));
    settle(&host).await;
    assert!(host.orchestrator.pending_wakes().is_empty());
    adapter.close();
    consumed.await;
    stop(&host).await;
}

/// "the user ending the session lets the wake go"
#[rt::test]
async fn the_user_ending_the_session_lets_the_wake_go() {
    let scene = scene_before_the_end().await;
    subagent_ends(&scene).await;
    send(&scene.host, THREAD, "session/stop", json!({})).await;
    settle(&scene.host).await;
    assert!(scene.host.orchestrator.pending_wakes().is_empty());
    assert!(pending_wake_of(&scene.host).is_none());
    scene.end().await;
}

/// The next host, on the earlier one's store, its clock where that one stopped. The project continues its chats unless `options` says otherwise.
fn next_host(host: &TestHost, first_turn: usize, options: TestHostOptions) -> TestHost {
    let (adapter, _) = claude(first_turn);
    let next = create_test_host(TestHostOptions {
        store: Some(host.store.clone()),
        launch_configs: Some(host.launch_configs.clone()),
        adapters: with_adapter(&adapter).adapters,
        continuation_enabled: options.continuation_enabled.clone().or_else(|| Some(Rc::new(|_| true))),
        ..options
    });
    translate(&next);
    next.clock.set(host.clock.now().get_time() as i64 + 30_000);
    next
}

async fn reconcile(host: &TestHost) {
    host.orchestrator.reconcile().await;
    settle(host).await;
}

// a host that stops on a pending wake: the next one hands the agent the result, once

/// "a deploy's stop past the drain's cap: delivered under the opt-in, with a visible note"
#[rt::test]
async fn a_deploys_stop_past_the_cap_is_delivered_with_a_note() {
    let scene = scene_before_the_end().await;
    subagent_ends(&scene).await;
    scene.at("2026-10-23T09:22:11.000Z").await; // the daemon's 2-minute cap ran out
    scene.host.orchestrator.mark_threads_for_continuation().await.unwrap();
    scene.end().await;
    assert!(pending_wake_of(&scene.host).is_some(), "the mark survives the teardown");

    let host = next_host(&scene.host, 3, TestHostOptions::default());
    reconcile(&host).await;
    let sends = sends_of(&host);
    assert_eq!(sends.len(), 1, "one turn hands the agent the result");
    assert!(re!(r"While the agent host restarted, a background task you started finished").test(&sends[0]));
    assert!(re!(r#""Fix: revocable auth sessions" \(task id a848b4c83033e0f67\) completed"#).test(&sends[0]));
    assert!(sends[0].contains(RESULT), "with its result");
    assert!(sends[0].contains(&format!("Full output: {OUTPUT_FILE}")));
    assert_ne!(sends[0], CONTINUATION_PROMPT);
    let notes = notes_of(&host);
    assert_eq!(notes.len(), 1);
    let note = re!(r#""Fix: revocable auth sessions" finished while the agent host restarted\. The agent was given the result and continues\."#);
    assert!(note.test(&notes[0]), "{}", notes[0]);
    assert!(pending_wake_of(&host).is_none(), "cleared once sent");
    assert_eq!(head(&host.store, THREAD)["session"]["status"], "running");

    // Never twice: the same host again, and the host after it.
    reconcile(&host).await;
    stop(&host).await;
    let third = next_host(&host, 4, TestHostOptions::default());
    reconcile(&third).await;
    let later = sends_of(&third).iter().filter(|input| !is_continuation_prompt(input)).count();
    assert_eq!(sends_of(&host).len() + later, 1);
    stop(&third).await;
}

/// "a completion the CLI already consumed — a turn started after it — is never re-delivered"
#[rt::test]
async fn a_completion_already_consumed_is_never_re_delivered() {
    let scene = scene_before_the_end().await;
    subagent_ends(&scene).await;
    // The head write that cleared the mark was lost; the log says a turn started.
    let stale = pending_wake_of(&scene.host);
    assert!(stale.is_some());
    scene.at("2026-10-23T09:20:12.900Z").await;
    scene.emit_turn("turn.started", "wake-turn");
    scene.emit_turn("turn.completed", "wake-turn");
    settle(&scene.host).await;
    scene.end().await;
    scene.host.store.heads.borrow_mut().get_mut(THREAD).unwrap().pending_wake = stale;

    let host = next_host(&scene.host, 3, TestHostOptions::default());
    reconcile(&host).await;
    assert!(sends_of(&host).is_empty());
    assert!(notes_of(&host).is_empty());
    assert!(pending_wake_of(&host).is_none(), "the stale mark goes");
    stop(&host).await;
}

/// "a crash while the wake streamed (no teardown, the head still running): resumed with the result"
#[rt::test]
async fn a_crash_while_the_wake_streamed_is_resumed_with_the_result() {
    let scene = scene_before_the_end().await;
    subagent_ends(&scene).await;
    scene.at("2026-10-23T09:20:11.005Z").await;
    scene.emit("session.state.changed", json!({ "state": "running", "reason": "wake:streaming" }));
    settle(&scene.host).await;
    // A background shell was still running too.
    scene.emit("task.started", json!({ "taskId": "b2flqtqds", "taskType": "local_bash", "title": "Wait for daemon suite" }));
    settle(&scene.host).await;
    assert_eq!(head(&scene.host.store, THREAD)["session"]["status"], "running");
    scene.end().await; // a crash: nothing settles anything

    let host = next_host(&scene.host, 3, TestHostOptions::default());
    reconcile(&host).await;
    let sends = sends_of(&host);
    assert_eq!(sends.len(), 1);
    assert!(sends[0].contains(RESULT));
    let stopped = re!(
        r#"The restart stopped these background commands: "Wait for daemon suite" \(background command\)\. Restart the background commands you still need\."#
    );
    assert!(stopped.test(&sends[0]), "{}", sends[0]);
    let rows = activities(&host, THREAD);
    assert!(
        rows.iter().any(|row| row["summary"] == "Background work stopped with the agent host"),
        "the leftover-work report names the stopped shell in the chat"
    );
    let notes = notes_of(&host);
    assert!(re!(r#"Stopped with the restart: "Wait for daemon suite" \(background task\)"#).test(&notes[0]), "{}", notes[0]);
    assert!(!rows.iter().any(|row| row["summary"] == "Session did not survive a restart"), "a wake that died streaming is no failed turn");
    stop(&host).await;
}

/// The thread's files as a dying host left them.
struct OnDisk {
    head: ThreadHead,
    log: Vec<Rc<DomainEvent>>,
    binding: Option<ProviderSessionBinding>,
}

/// "a host that dies between preparing the delivery and sending it counts on, bounded"
#[rt::test]
async fn a_host_that_dies_before_sending_counts_on_bounded() {
    let scene = scene_before_the_end().await;
    subagent_ends(&scene).await;
    scene.end().await;
    let mut current = scene.host.clone();
    for attempt in 1..=2 {
        let dying = next_host(&current, 2 + attempt, TestHostOptions::default());
        let on_disk: Rc<RefCell<Option<OnDisk>>> = Rc::default();
        let (store, kept) = (dying.store.clone(), on_disk.clone());
        dying.adapter.overrides.start_session.set(Rc::new(move |_| {
            *kept.borrow_mut() = Some(OnDisk {
                head: store.heads.borrow()[THREAD].clone(),
                log: store.logs.borrow()[THREAD].clone(),
                binding: store.bindings.borrow().get(THREAD).cloned(),
            });
            Promise::resolved(Err(Error::new("the host died here")))
        }));
        reconcile(&dying).await;
        stop(&dying).await;
        let crashed = on_disk.take().expect("the delivery reached the session start");
        dying.store.heads.borrow_mut().insert(THREAD.to_owned(), crashed.head);
        dying.store.logs.borrow_mut().insert(THREAD.to_owned(), crashed.log);
        match crashed.binding {
            Some(binding) => dying.store.bindings.borrow_mut().insert(THREAD.to_owned(), binding),
            None => dying.store.bindings.borrow_mut().shift_remove(THREAD),
        };
        dying.store.snapshots.borrow_mut().shift_remove(THREAD);
        let mark = pending_wake_of(&dying).unwrap();
        assert_eq!((mark.prepared, mark.attempt), (Some(true), Some(attempt as i64)));
        current = dying;
    }
    let last = next_host(&current, 5, TestHostOptions::default());
    reconcile(&last).await;
    assert!(sends_of(&last).is_empty(), "not a third time");
    let notes = notes_of(&last);
    assert!(re!(r"stopped again while handing the agent the result").test(notes.last().unwrap()));
    assert!(pending_wake_of(&last).is_none());
    assert_ne!(head(&last.store, THREAD)["session"]["status"], "starting");
    stop(&last).await;
}

/// "a restart that stops the agent while it starts leaves the delivery to the next host"
#[rt::test]
async fn a_restart_during_the_start_leaves_the_delivery_to_the_next_host() {
    let scene = scene_before_the_end().await;
    subagent_ends(&scene).await;
    scene.end().await;
    let second = next_host(&scene.host, 3, TestHostOptions::default());
    let stopping = Rc::downgrade(&second.orchestrator);
    second.adapter.overrides.start_session.set(Rc::new(move |_| {
        let orchestrator = stopping.upgrade().unwrap();
        rt::spawn(async move {
            orchestrator.mark_threads_for_continuation().await.unwrap();
            Err(Error::new("session stopped"))
        })
    }));
    reconcile(&second).await;
    stop(&second).await;
    assert!(head(&second.store, THREAD)["session"]["lastError"].is_null(), "not settled as failed");

    let third = next_host(&second, 4, TestHostOptions::default());
    reconcile(&third).await;
    let sends = sends_of(&third);
    assert_eq!(sends.len(), 1);
    assert!(sends[0].contains(RESULT));
    stop(&third).await;
}

/// "a project that opted out: nothing is resumed, but the chat says what finished"
#[rt::test]
async fn a_project_that_opted_out_is_told_what_finished() {
    let scene = scene_before_the_end().await;
    subagent_ends(&scene).await;
    scene.host.orchestrator.mark_threads_for_continuation().await.unwrap();
    scene.end().await;

    let host = next_host(&scene.host, 3, TestHostOptions { continuation_enabled: Some(Rc::new(|_| false)), ..Default::default() });
    reconcile(&host).await;
    assert!(sends_of(&host).is_empty());
    let notes = notes_of(&host);
    assert_eq!(notes.len(), 1);
    assert!(re!(r"continuing after a restart is off for this project\. Send a message to continue\.").test(&notes[0]), "{}", notes[0]);
    assert!(pending_wake_of(&host).is_none());
    stop(&host).await;
}

/// "a thread whose tab was closed is let go of silently"
#[rt::test]
async fn a_thread_whose_tab_was_closed_is_let_go_silently() {
    let scene = scene_before_the_end().await;
    subagent_ends(&scene).await;
    scene.end().await;
    let host = next_host(&scene.host, 3, TestHostOptions { is_thread_closed: Some(Rc::new(|_| true)), ..Default::default() });
    reconcile(&host).await;
    assert!(sends_of(&host).is_empty());
    assert!(notes_of(&host).is_empty());
    assert!(pending_wake_of(&host).is_none());
    stop(&host).await;
}

/// "a deploy's teardown that stops a running shell says so in the chat"
#[rt::test]
async fn a_teardown_that_stops_a_running_shell_says_so() {
    let scene = scene_before_the_end().await;
    let host = &scene.host;
    scene.emit("task.started", json!({ "taskId": "dev", "taskType": "local_bash", "title": "pnpm dev" }));
    settle(host).await;
    host.orchestrator.mark_threads_for_continuation().await.unwrap();
    // The adapter's teardown closes what it ran.
    scene.emit("task.completed", json!({ "taskId": "dev", "taskType": "local_bash", "status": "stopped" }));
    scene.emit("task.completed", json!({ "taskId": SUBAGENT, "taskType": "local_agent", "status": "stopped" }));
    settle(host).await;
    scene.end().await;
    let rows = activities(host, THREAD);
    let notice = rows.iter().find(|row| re!(r"background tasks stopped with the agent host").test(text(&row["summary"]))).unwrap();
    let detail = text(&notice["payload"]["detail"]);
    assert!(re!(r"pnpm dev \(background task\)").test(detail), "{detail}");
    assert!(re!(r"Fix: revocable auth sessions \(agent\)").test(detail), "{detail}");
}

// a pending wake of more tasks than it names

/// "counts a task past the eight it names once, though its end comes as two events"
#[test]
fn counts_a_task_past_the_eight_once() {
    let mut wake: Option<PendingWake> = None;
    for index in 1..=9 {
        for result in [None, Some(format!("result {index}"))] {
            let end = PendingWakeTask {
                task_id: format!("t{index}"),
                status: "completed".to_owned(),
                completed_at: "2026-10-23T09:20:10.905Z".to_owned(),
                result,
                ..Default::default()
            };
            wake = Some(with_wake_task(wake.as_ref(), end));
        }
    }
    let wake = wake.unwrap();
    let prompt = wake_prompt(&wake, &[]);
    assert!(prompt.contains("\n1 more background task(s) finished as well; check their output."), "{prompt}");
    assert!(!prompt.contains("t9"), "{prompt}");
    let detail = wake_note_detail(&wake, &[], WakeNoteOutcome::Delivered);
    assert!(detail.contains("task t8, and 1 more finished"), "{detail}");
}

// a quiet background shell stays live while it runs (2026-10-23)

/// "17 silent minutes and a turn of the user's own later, it still holds the drain — and says what it is"
#[rt::test]
async fn a_quiet_shell_still_holds_the_drain_and_says_what_it_is() {
    let scene = scene_before_the_end().await;
    let host = &scene.host;
    scene.live.borrow_mut().insert("suite".to_owned());
    let command_line = "pnpm test > /tmp/suite.log 2>&1";
    let shell = json!({
        "itemType": "command_execution", "status": "inProgress", "title": "Background shell",
        "data": { "command": command_line, "toolName": "Bash" },
    });
    emit(host, THREAD, "item.started", json!({ "payload": shell, "itemId": "bgshell:suite" }));
    scene.emit("task.started", json!({ "taskId": "suite", "taskType": "local_bash", "title": "Run the full suite" }));
    settle(host).await;
    scene.at("2026-10-23T09:37:00.000Z").await;
    turn(host, THREAD, "status?").await;
    let turn_id = host.adapter.turn_ids.borrow().last().unwrap().clone();
    scene.emit_turn("turn.started", &turn_id);
    scene.emit_turn("turn.completed", &turn_id);
    settle(host).await;
    assert_eq!(host.orchestrator.background_work_thread_ids(), [THREAD]);
    assert_eq!(summary(host, THREAD)["backgroundLiveness"], "working", "the subagent and the shell");
    let suite = host.orchestrator.background_tasks().into_iter().find(|task| task.task_id == "suite").unwrap();
    assert_eq!(
        (suite.kind.as_str(), suite.title.as_deref(), suite.command.as_deref(), suite.stoppable),
        ("background", Some("Run the full suite"), Some(command_line), true)
    );
    // Its process ends: the adapter says so, and only then is it gone.
    scene.live.borrow_mut().shift_remove("suite");
    scene.live.borrow_mut().shift_remove(SUBAGENT);
    assert!(host.orchestrator.background_work_thread_ids().is_empty());
    scene.end().await;
}

// pending wake: the host's own prompts are recognised as the host's

fn wake(tasks: &[&str], more_tasks: Option<i64>) -> PendingWake {
    let task = |id: &&str| {
        json!({ "taskId": id, "status": "completed", "completedAt": "2026-10-24T00:00:00.000Z", "title": "Run tests", "result": "all green" })
    };
    let mut wake: PendingWake = rt::json::from_value(json!({ "since": "x", "tasks": tasks.iter().map(task).collect::<Vec<_>>() })).unwrap();
    wake.more_tasks = more_tasks;
    wake
}

/// "knows the continuation and every wake prompt, so a history projection never replays one as the user's"
#[test]
fn knows_the_continuation_and_every_wake_prompt() {
    assert!(is_host_restart_prompt(CONTINUATION_PROMPT));
    assert!(is_host_restart_prompt(&format!("  {CONTINUATION_PROMPT}\n")));
    assert!(is_host_restart_prompt(&wake_prompt(&wake(&["t1"], None), &[])));
    assert!(is_host_restart_prompt(&wake_prompt(&wake(&["t1", "t2"], Some(3)), &[])));
}

/// "does not claim a prompt the user wrote, even one that mentions the continuation"
#[test]
fn does_not_claim_a_prompt_the_user_wrote() {
    assert!(!is_host_restart_prompt("ok. Continue where you left off."));
    assert!(!is_host_restart_prompt("Continue where you left off. Then push."));
    assert!(!is_host_restart_prompt("While the agent host restarted, did anything break?"));
}
