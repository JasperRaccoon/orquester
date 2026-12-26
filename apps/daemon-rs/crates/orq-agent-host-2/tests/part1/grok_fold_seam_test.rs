//! Port of apps/daemon/src/agent-host/adapters/grok/fold-seam.test.ts
//!
//! The Grok normaliser's output through REAL ingestion, the REAL fold and the REAL liveness registry: the seam where what the adapter emits
//! becomes the timeline, the roster and the tab's live state.
//!
//! Captured frames where a capture holds them; elsewhere synthetic frames of the captured tool-call shape (see `normalize_test.rs`).
use orq_adapter_grok_1::agent_host::adapters::grok::plan::PlanPathHost;
use orq_adapter_grok_2::agent_host::adapters::grok::history::{ProjectHistoryDeps, project_grok_history};
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::{GrokEventStamp, GrokNormalizer, GrokNormalizerDeps, GrokStopNotes, GrokTurnOutcome};
use orq_agent_host_1::agent_host::services::{Ingestion, IngestionDrainOptions, LivenessRegistry};
use orq_agent_host_2::agent_host::orchestration::testing::{TestClock, create_test_clock};
use orq_agent_host_ingestion_2::agent_host::ingestion::test_harness::{FakeClock, RecordingSink, counter_id_gen};
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionOptions, create_ingestion};
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::{LivenessRegistryOptions, create_liveness_registry};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    BackgroundLiveness, DomainEvent, RuntimeEvent, RuntimeEventBody, ThreadFoldState, ThreadSnapshot, apply_domain_event, create_empty_thread_state,
};
use orq_html_preview_1::agent_host::adapters::grok::fixtures::{agent_frames, read_capture};
use rt::json;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const THREAD: &str = "thread-1";
const SESSION: &str = "01a0c1a7-1185-7171-9447-3aa38569088c";
const T0: &str = "2026-09-24T10:00:00.000Z";
const HOUR: i64 = 3_600_000;

const WORKING: Option<BackgroundLiveness> = Some(BackgroundLiveness::Working);
const MONITORING: Option<BackgroundLiveness> = Some(BackgroundLiveness::Monitoring);

fn iso_after_t0(ms: i64) -> String {
    rt::date::Date::new(rt::date::parse(T0) + ms as f64).to_iso_string().unwrap()
}

struct Seam {
    grok: GrokNormalizer,
    liveness: Rc<dyn LivenessRegistry>,
    ingestion: Rc<dyn Ingestion>,
    sink: Rc<RecordingSink>,
    turn_id: Rc<RefCell<Option<String>>>,
    counter: Rc<Cell<i64>>,
    polls: Cell<i64>,
}

fn normalizer_for(turn_id: &Rc<RefCell<Option<String>>>, counter: &Rc<Cell<i64>>, launch_nonce: &str) -> GrokNormalizer {
    let counter = counter.clone();
    let next = move || {
        counter.set(counter.get() + 1);
        counter.get()
    };
    let (stamps, uuids, turn_id) = (next.clone(), next, turn_id.clone());
    let deps = GrokNormalizerDeps {
        thread_id: THREAD.to_owned(),
        stamp: Rc::new(move || {
            let n = stamps();
            GrokEventStamp { event_id: format!("g{n}"), created_at: iso_after_t0(n) }
        }),
        uuid: Rc::new(move || format!("u{}", uuids())),
        active_turn_id: Rc::new(move || turn_id.borrow().clone()),
        plan_host: PlanPathHost { platform: "linux".to_owned(), env: [("GROK_HOME".to_owned(), "~/home".to_owned())].into_iter().collect() },
        launch_nonce: launch_nonce.to_owned(),
        known_goal: None,
        now: None,
        debug: None,
    };
    GrokNormalizer::new(deps, SESSION)
}

/// `clock` drives the registry's TTLs by hand (no sleeps).
fn seam(clock: Option<Rc<TestClock>>) -> Seam {
    let sink = RecordingSink::new();
    let liveness = create_liveness_registry(LivenessRegistryOptions { clock: clock.map(|clock| clock as _), probe: None });
    let ingestion = create_ingestion(IngestionOptions {
        clock: Some(FakeClock::new(None)),
        id_gen: Some(counter_id_gen(None)),
        ..IngestionOptions::new(sink.sink(), liveness.clone())
    });
    let (turn_id, counter) = (Rc::default(), Rc::default());
    let grok = normalizer_for(&turn_id, &counter, "launch-1");
    Seam { grok, liveness, ingestion, sink, turn_id, counter, polls: Cell::new(0) }
}

impl Seam {
    /// Ingest every event, in order, and wait for the sink.
    async fn feed(&self, events: Vec<RuntimeEvent>) {
        for event in events {
            self.ingestion.ingest(Rc::new(event)).await.unwrap();
        }
        self.ingestion.drain(IngestionDrainOptions::default()).await.unwrap();
    }
    /// Normalise one `session/update`, then feed what it produced.
    async fn update(&self, update: Value) {
        self.feed(self.grok.handle_session_update(&json!({ "sessionId": SESSION, "update": update, "_meta": { "promptId": "p1" } }))).await;
    }
    /// Normalise one `_x.ai/<method>` of `session_id`, then feed what it produced.
    async fn xai(&self, method: &str, session_id: &str, update: Value) {
        self.feed(self.grok.handle_xai_notification(&format!("_x.ai/{method}"), &json!({ "sessionId": session_id, "update": update }))).await;
    }
    async fn notify(&self, session_id: &str, update: Value) {
        self.xai("session_notification", session_id, update).await;
    }
    /// A turn the session starts: `turn.started`, and the normaliser's own reset.
    async fn start_turn(&self, id: &str) {
        self.turn_id.replace(Some(id.to_owned()));
        self.grok.begin_turn();
        self.feed(vec![self.grok.event(body("turn.started", json!({})), Some(id), None)]).await;
    }
    /// The turn settles with `end_turn`.
    async fn end_turn(&self, id: &str) {
        self.feed(self.grok.end_turn()).await;
        let outcome = GrokTurnOutcome { stop_reason: Some("end_turn".to_owned()), ..Default::default() };
        self.feed(vec![self.grok.turn_completed(id, &outcome, None)]).await;
    }
    async fn stop_background_tasks(&self) {
        self.feed(self.grok.stop_background_tasks(GrokStopNotes::default())).await;
    }
    /// A later launch's normaliser (every launch builds its own), fed through this seam.
    fn launch(&self, launch_nonce: &str) -> GrokNormalizer {
        normalizer_for(&self.turn_id, &self.counter, launch_nonce)
    }
    fn live(&self) -> Option<BackgroundLiveness> {
        self.liveness.liveness(THREAD)
    }
    /// The fold of what the sink holds, `seq` stamped as the store does; `thread.created` is the host's.
    fn state(&self) -> ThreadFoldState {
        let created = json!({
            "seq": 1,
            "eventId": "created",
            "threadId": THREAD,
            "occurredAt": "2026-09-24T09:59:00.000Z",
            "commandId": null,
            "causationEventId": null,
            "metadata": {},
            "type": "thread.created",
            "payload": {
                "projectPath": "/w/p",
                "cwd": "/w/p",
                "title": "New thread",
                "adapter": "grok",
                "refId": "grok",
                "accountId": "acc1",
                "home": "system",
                "modelSelection": { "model": "grok-4.6" },
                "runtimeMode": "approval-required",
            },
        });
        let mut state = apply_domain_event(create_empty_thread_state(), &json::from_value::<DomainEvent>(created).unwrap());
        for (index, event) in self.sink.events().iter().enumerate() {
            let mut event = json::to_value(event);
            event["seq"] = json!(index + 2);
            state = apply_domain_event(state, &json::from_value::<DomainEvent>(event).unwrap());
        }
        state
    }
    /// The timeline's activities, as JSON.
    fn activities(&self) -> Vec<Value> {
        self.state().activities.iter().map(|row| json::to_value(&**row)).collect()
    }
    /// The `tool.*` rows of one call.
    fn rows_of_call(&self, call_id: &str) -> Vec<Value> {
        let of_call = |row: &Value| row["activityKind"].as_str().unwrap().starts_with("tool.") && row["payload"]["toolUseId"] == call_id;
        self.activities().into_iter().filter(of_call).collect()
    }
    fn roster(&self) -> Vec<Value> {
        self.state().roster.iter().map(|row| json::to_value(&**row)).collect()
    }
    #[track_caller]
    fn agent(&self, task_id: &str) -> Value {
        let roster = self.roster();
        let ids: Vec<_> = roster.iter().map(|row| row["id"].clone()).collect();
        roster.into_iter().find(|row| row["id"] == task_id).unwrap_or_else(|| panic!("roster had {ids:?}"))
    }
    /// `[text, turnId]` of an agent's messages in `role`.
    fn agent_messages(&self, agent_id: &str, role: &str) -> Value {
        let items = json::to_value(&*self.state().items);
        let of = |item: &&Value| item["kind"] == "message" && item["agentId"] == agent_id && item["role"] == role;
        items.as_array().unwrap().iter().filter(of).map(|item| json!([item["text"], item["turnId"]])).collect()
    }
    /// A `get_command_or_subagent_output` call answered with one `TaskOutput` Result (T3's reader).
    async fn poll(&self, result: Value) {
        self.polls.set(self.polls.get() + 1);
        let id = format!("call-poll-{}", self.polls.get());
        self.update(json!({ "sessionUpdate": "tool_call", "toolCallId": id, "title": "get_command_or_subagent_output", "rawInput": {} })).await;
        self.update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": "completed",
            "content": [],
            "rawOutput": { "type": "TaskOutput", "Result": result },
        }))
        .await;
    }
}

fn body(kind: &str, payload: Value) -> RuntimeEventBody {
    json::from_value(json!({ "type": kind, "payload": payload })).unwrap()
}

// ---

const ECHO_CALL: &str = "call-a7c3bfe8-967c-4ffe-916f-749b3b6da4c2-0";

/// "a late status-less update of a finished call leaves the timeline one completed call"
#[rt::test(paused)]
async fn a_late_update_of_a_finished_call_leaves_one_completed_call() {
    let s = seam(None);
    s.start_turn("turn-1").await;
    let mut captured = 0;
    for entry in agent_frames(&read_capture("03b-bash-output-accumulation.ndjson")) {
        let Some(params) = entry.params.filter(|_| entry.method.as_deref() == Some("session/update")) else { continue };
        if params["update"]["toolCallId"] == ECHO_CALL {
            captured += 1;
            s.feed(s.grok.handle_session_update(&params)).await;
        }
    }
    assert!(captured > 0, "the capture holds the call");
    // Never captured, the defect is read off the code path: a resend after the end.
    s.update(json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": ECHO_CALL,
        "content": [{ "type": "content", "content": { "type": "text", "text": "hi\n" } }],
    }))
    .await;
    // The exit sweep, as a dying process runs it.
    s.feed(s.grok.fail_open_tools("The agent process exited.")).await;

    let rows = s.rows_of_call(ECHO_CALL);
    assert_eq!(rows.iter().filter(|row| row["activityKind"] == "tool.started").count(), 1, "one start, one call");
    let last = rows.last().unwrap();
    assert_eq!(last["activityKind"], "tool.completed");
    assert_eq!(last["payload"]["status"], "completed", "a completed command never fails");
}

// spawn_subagent through ingestion, the fold and the liveness registry

const SUB_A: &str = "01a0c1a9-7b2e-7c3d-8e4f-0123456789ab";
const SUB_B: &str = "01a0c1aa-1111-7222-8333-444455556666";

/// The captured tool-call shape; `spawn_subagent` itself is not captured (see `normalize_test.rs`).
fn spawn_start(call_id: &str, input: Value) -> Value {
    json!({
        "sessionUpdate": "tool_call",
        "toolCallId": call_id,
        "title": "spawn_subagent",
        "rawInput": input,
        "_meta": {
            "x.ai/tool": {
                "version": 1,
                "name": "spawn_subagent",
                "kind": "other",
                "namespace": "grok_build",
                "label": "Spawn Subagent",
                "read_only": false,
            },
        },
    })
}

fn spawn_end(call_id: &str, status: &str, text: &str, raw_output: Value) -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": call_id,
        "status": status,
        "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
        "rawOutput": raw_output,
    })
}

/// The foreground completion tag (see `normalize_test.rs`).
fn completion(subagent_id: &str) -> Value {
    json!({ "type": "SubagentCompleted", "subagent_id": subagent_id })
}
/// A spawn's text answer.
fn text_answer(subagent_id: &str) -> Value {
    json!({ "type": "Text", "text": format!("Subagent started.\nsubagent_id: {subagent_id}\ntype: general-purpose\ndescription: run tests") })
}

/// A background agent `call-bg`, launched as `SUB_B` on `turn-1`.
async fn background_agent(clock: &Rc<TestClock>) -> Seam {
    let s = seam(Some(clock.clone()));
    s.start_turn("turn-1").await;
    s.update(spawn_start("call-bg", json!({ "prompt": "Run the suite.", "description": "run tests", "background": true }))).await;
    s.update(spawn_end("call-bg", "completed", "Subagent started.", text_answer(SUB_B))).await;
    s
}

fn sub_b_running() -> Value {
    json!({ "task_id": SUB_B, "command": "[subagent:general-purpose] run tests", "status": "running" })
}

/// "a Grok subagent Stop closed counts live again when a poll answers running, for its hour"
#[rt::test(paused)]
async fn a_stopped_subagent_counts_live_again_when_a_poll_answers_running() {
    let clock = create_test_clock(0);
    let s = background_agent(&clock).await;
    // The session-scoped Stop: `session/cancel` probably leaves a background child running (the CLI auto-backgrounds a child whose caller is
    // gone).
    s.stop_background_tasks().await;
    assert_eq!(s.agent("call-bg")["status"], "interrupted");
    assert_eq!(s.live(), None);

    s.poll(sub_b_running()).await;
    assert_eq!(s.live(), WORKING, "the CLI still runs it: a deploy must wait");
    let kept = s.agent("call-bg");
    assert_eq!(kept["status"], "interrupted", "the roster keeps the adapter's end");
    assert_eq!(kept["activationCount"], 1, "a late delivery, not a new run");

    clock.set(HOUR - 1);
    s.poll(sub_b_running()).await;
    clock.set(2 * HOUR - 2);
    assert_eq!(s.live(), WORKING, "re-armed by the next report");
    clock.set(2 * HOUR - 1);
    assert_eq!(s.live(), None, "its hour applies");
    assert_eq!(s.agent("call-bg")["status"], "interrupted");
}

/// "a Grok agent nobody polls holds working for an hour, re-armed by a running poll"
#[rt::test(paused)]
async fn an_agent_nobody_polls_holds_working_for_an_hour() {
    let clock = create_test_clock(0);
    let s = background_agent(&clock).await;
    s.end_turn("turn-1").await;

    clock.set(HOUR - 1);
    assert_eq!(s.live(), WORKING);
    s.poll(sub_b_running()).await;
    clock.set(2 * HOUR - 2);
    assert_eq!(s.live(), WORKING, "the running poll re-armed the hour");
    clock.set(2 * HOUR - 1);
    assert_eq!(s.live(), None, "an hour with no row naming it: the drain may go");
    assert_eq!(s.agent("call-bg")["status"], "running", "liveness lapsed, the roster row did not");

    let command = "[subagent:general-purpose] run tests";
    s.poll(json!({ "task_id": SUB_B, "command": command, "status": "completed", "output": "done at last" })).await;
    assert_eq!(s.agent("call-bg")["status"], "completed", "a later end is recorded as any end is");
    assert_eq!(s.agent("call-bg")["result"], "done at last");
    assert_eq!(s.live(), None);
}

/// "a loop a later launch reports again reopens its row: each launch numbers its own runs"
///
/// PLAUSIBLE, not captured: a CLI restoring a durable loop on `session/load` reports it to a new launch, whose normaliser numbers its runs
/// from 1 again. Without the launch in its launch ids those were the ids of the runs a deploy had ended, and the roster read each new start as
/// a late delivery of an ended run: the row stayed ended. A goal is no roster row: the goal a later launch reports is the thread's goal.
#[rt::test(paused)]
async fn a_loop_a_later_launch_reports_again_reopens_its_row() {
    const LOOP: &str = "01a0de9b-e17c-7fa0-83dc-a436461e59b5";
    const GOAL: &str = "18745eb4-3b61-4f0c-9a5e-4dc7dd2087ed";
    let loop_report = |grok: &GrokNormalizer, update: &str| {
        let params = json!({
            "sessionId": SESSION,
            "update": { "sessionUpdate": update, "task_id": LOOP, "prompt": "Reply with exactly: tick", "human_schedule": "every 1 minute" },
        });
        grok.handle_xai_notification(&format!("_x.ai/{update}"), &params)
    };
    // A live session, as the adapter says: a dead one reads every running row interrupted.
    let live = |grok: &GrokNormalizer| {
        vec![
            grok.event(body("session.started", json!({})), None, None),
            grok.event(body("session.state.changed", json!({ "state": "ready" })), None, None),
        ]
    };
    let status_of = |s: &Seam| s.roster().iter().find(|row| row["id"] == LOOP).map(|row| row["status"].clone());
    let s = seam(None);
    s.feed(live(&s.grok)).await;
    s.feed(loop_report(&s.grok, "scheduled_task_created")).await;
    // A deploy: the session's end closes it.
    s.stop_background_tasks().await;
    assert_ne!(status_of(&s), Some(json!("running")));
    // The next launch hears the loop fire.
    let next = s.launch("launch-2");
    s.feed(live(&next)).await;
    s.feed(loop_report(&next, "scheduled_task_fired")).await;
    assert_eq!(status_of(&s), Some(json!("running")), "the loop is live again");
    // The goal the next launch reports is the thread's goal, never a roster row.
    let goal = json!({
        "sessionId": SESSION,
        "update": {
            "sessionUpdate": "goal_updated",
            "goal_id": GOAL,
            "objective": "Create goal.txt",
            "status": "active",
            "phase": "executing",
            "token_budget": 20000,
            "tokens_used": 0,
        },
    });
    s.feed(next.handle_xai_notification("_x.ai/session_notification", &goal)).await;
    let goal = json::to_value(&s.state().goal);
    assert_eq!(goal["status"], "active");
    assert_eq!(goal["objective"], "Create goal.txt");
    let goal_row = format!("goal:{GOAL}");
    assert!(!s.roster().iter().any(|row| row["id"] == goal_row.as_str()));
}

// A resumed run's words are its own; a monitor through its wakes; more captures through the fold

/// "a resume in a later turn keeps each run's words and thinking apart, each on its own turn"
#[rt::test(paused)]
async fn a_resume_keeps_each_runs_words_and_thinking_apart() {
    const RUN_1: &str = "01a0d910-6f3a-7c33-b417-671c083d422c";
    const RUN_2: &str = "01a0d910-856d-77c2-8e1f-8f1ebe0ce5a9";
    let s = seam(None);
    let child = async |session_id: &str, update: &str, text: &str| {
        let update = json!({ "sessionUpdate": update, "content": { "type": "text", "text": text } });
        s.feed(s.grok.handle_session_update(&json!({ "sessionId": session_id, "update": update, "_meta": { "promptId": "child" } }))).await;
    };
    let spawned = |id: &str, extra: Value| {
        let mut update = json!({
            "sessionUpdate": "subagent_spawned",
            "subagent_id": id,
            "child_session_id": id,
            "description": "first run",
            "subagent_type": "general-purpose",
        });
        json::spread(update.as_object_mut().unwrap(), &extra);
        update
    };
    let finished = |id: &str, output: &str| {
        json!({ "sessionUpdate": "subagent_finished", "subagent_id": id, "child_session_id": id, "status": "completed", "output": output })
    };
    let turn_end = json!({ "sessionUpdate": "turn_completed", "prompt_id": "child", "stop_reason": "end_turn" });

    s.start_turn("turn-1").await;
    s.update(spawn_start("call-s1", json!({ "prompt": "p", "description": "first run" }))).await;
    s.notify(SESSION, spawned(RUN_1, json!({}))).await;
    child(RUN_1, "agent_thought_chunk", "think-1").await;
    child(RUN_1, "agent_message_chunk", "first-run").await;
    s.notify(RUN_1, turn_end.clone()).await;
    s.notify(SESSION, finished(RUN_1, "first-run")).await;
    s.update(spawn_end("call-s1", "completed", "first-run", completion(RUN_1))).await;
    s.end_turn("turn-1").await;

    s.start_turn("turn-2").await;
    s.update(spawn_start("call-s2", json!({ "prompt": "again", "resume_from": RUN_1 }))).await;
    s.notify(SESSION, spawned(RUN_2, json!({ "resumed_from": RUN_1, "effective_context_source": "resumed" }))).await;
    child(RUN_2, "agent_thought_chunk", "think-2").await;
    child(RUN_2, "agent_message_chunk", "second-run").await;
    s.notify(RUN_2, turn_end).await;
    s.notify(SESSION, finished(RUN_2, "second-run")).await;

    assert_eq!(s.agent_messages("call-s1", "assistant"), json!([["first-run", "turn-1"], ["second-run", "turn-2"]]));
    assert_eq!(s.agent_messages("call-s1", "reasoning"), json!([["think-1", "turn-1"], ["think-2", "turn-2"]]));
}

/// The shell of `agent_with_own_shell`.
const SHELL: &str = "call-88e87ad3-152e-4eab-b522-89fc544e8db5-0";

/// An agent spawned in the background, and a shell its child session started: the orphan tests' start.
async fn agent_with_own_shell() -> Seam {
    let s = seam(None);
    s.start_turn("turn-1").await;
    s.update(spawn_start("call-s1", json!({ "prompt": "p", "description": "find callers", "background": true }))).await;
    s.notify(
        SESSION,
        json!({
            "sessionUpdate": "subagent_spawned",
            "subagent_id": SUB_A,
            "child_session_id": SUB_A,
            "description": "find callers",
            "subagent_type": "general-purpose",
        }),
    )
    .await;
    let backgrounded = json!({
        "sessionUpdate": "task_backgrounded",
        "tool_call_id": SHELL,
        "task_id": SHELL,
        "command": "npm run dev",
        "description": "dev server",
    });
    s.xai("task_backgrounded", SUB_A, backgrounded).await;
    s
}

fn sub_a_finished() -> Value {
    json!({
        "sessionUpdate": "subagent_finished",
        "subagent_id": SUB_A,
        "child_session_id": SUB_A,
        "status": "completed",
        "output": "started the server",
        "will_wake": true,
    })
}

/// The child session's listing of its shell.
fn listing(status: &str) -> Value {
    json!({
        "sessionUpdate": "background_tasks",
        "tasks": [{ "task_id": SHELL, "command": "npm run dev", "description": "dev server", "kind": "bash", "status": status }],
    })
}

/// "a subagent's own shell counts on its own once the subagent's run ends, until its own end"
#[rt::test(paused)]
async fn a_subagents_own_shell_counts_on_its_own_once_the_run_ends() {
    let s = agent_with_own_shell().await;
    assert_eq!(s.live(), WORKING, "the agent covers its own shell");
    s.notify(SESSION, sub_a_finished()).await;
    assert_eq!(s.agent("call-s1")["status"], "completed");
    assert_eq!(s.live(), MONITORING, "the shell outlives its agent: whether the CLI kills it is not captured, and a deploy must not");
    let completed = json!({
        "sessionUpdate": "task_completed",
        "task_snapshot": { "task_id": SHELL, "command": "npm run dev", "exit_code": 0, "completed": true, "kind": "bash" },
        "will_wake": false,
    });
    s.xai("task_completed", SUB_A, completed).await;
    assert_eq!(s.live(), None, "its own end ends it");
    assert_eq!(s.agent(SHELL)["status"], "completed");
}

/// "a subagent's own shell RESTING when the subagent ends does not count live: its row keeps its status"
#[rt::test(paused)]
async fn a_subagents_resting_shell_does_not_count_live() {
    let s = agent_with_own_shell().await;
    s.notify(SUB_A, listing("paused")).await;
    s.notify(SESSION, sub_a_finished()).await;
    assert_eq!(s.live(), None, "a resting task is not live work, with or without its agent");
    let activities = s.activities();
    let restamp = activities.iter().rfind(|row| row["activityKind"] == "task.progress" && row["payload"]["taskId"] == SHELL).unwrap();
    assert_eq!(restamp["payload"]["agentId"], SHELL, "it names itself from now on");
    assert_eq!(restamp["payload"]["status"], "idle", "its own status, never `running`");
}

/// "a subagent's own shell the CLI revived counts on its own once the subagent ends"
#[rt::test(paused)]
async fn a_revived_shell_counts_on_its_own_once_the_subagent_ends() {
    let s = agent_with_own_shell().await;
    // A Stop closes both (the adapter's own end); the CLI then reports both still running: the agent's heartbeat, the child's listing.
    s.stop_background_tasks().await;
    s.notify(
        SESSION,
        json!({
            "sessionUpdate": "subagent_progress",
            "subagent_id": SUB_A,
            "child_session_id": SUB_A,
            "duration_ms": 2096,
            "turn_count": 1,
            "tool_call_count": 1,
            "tokens_used": 1704,
        }),
    )
    .await;
    s.notify(SUB_A, listing("running")).await;
    assert_eq!(s.live(), WORKING, "the revived agent covers its revived shell");
    s.notify(SESSION, sub_a_finished()).await;
    assert_eq!(s.live(), MONITORING, "the revived shell outlives its agent: its own start row again, never a status the roster would reopen on");
    assert_eq!(s.agent(SHELL)["status"], "interrupted", "the roster keeps the end the adapter wrote, never reopened");
}

// A resumed conversation's history through ingestion and the fold (E6)

/// "a session/load replay projects to the conversation: its messages, and one completed row per call"
#[rt::test(paused)]
async fn a_session_load_replay_projects_to_the_conversation() {
    const CALL: &str = "call-0b7d4e2a-9c1f-4a3e-8d56-7e2f1a0c9b84-0";
    let s = seam(None);
    let read_meta = json!({
        "x.ai/tool": { "version": 1, "name": "read_file", "kind": "read", "namespace": "grok_build", "label": "Read", "read_only": true },
    });
    let text = |update: &str, text: &str| json!({ "sessionUpdate": update, "content": { "type": "text", "text": text } });
    // Frames of the shape CLI 1.0.46 persists and replays (text invented).
    let frames = [
        text("user_message_chunk", "what does a.js do?"),
        text("agent_thought_chunk", "Read it first."),
        json!({ "sessionUpdate": "tool_call", "toolCallId": CALL, "title": "read_file", "rawInput": { "target_file": "/w/p/a.js" }, "_meta": read_meta }),
        json!({ "sessionUpdate": "tool_call_update", "toolCallId": CALL, "kind": "read", "title": "Read `/w/p/a.js`", "_meta": read_meta }),
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": CALL,
            "status": "completed",
            "content": [{ "type": "content", "content": { "type": "text", "text": "export const add = (a, b) => a + b;" } }],
        }),
        text("agent_message_chunk", "It adds two numbers."),
    ];
    let mut live: Vec<RuntimeEvent> = Vec::new();
    for update in frames {
        let meta = json!({ "eventId": format!("{SESSION}-1"), "isReplay": true, "promptId": "p1" });
        live.extend(s.grok.handle_session_update(&json!({ "sessionId": SESSION, "update": update, "_meta": meta })));
    }
    live.extend(s.grok.handle_xai_notification(
        "_x.ai/session/update",
        &json!({
            "sessionId": SESSION,
            "update": { "sessionUpdate": "turn_completed", "prompt_id": "p1", "stop_reason": "end_turn" },
            "_meta": { "eventId": format!("{SESSION}-9"), "isReplay": true },
        }),
    ));
    live.retain(|event| event.event_type().as_str() != "thread.token-usage.updated");
    assert_eq!(live, [], "replay emits nothing live");

    let n = Cell::new(0);
    let stamp = move || {
        n.set(n.get() + 1);
        GrokEventStamp { event_id: format!("h{}", n.get()), created_at: iso_after_t0(n.get()) }
    };
    let snapshot = ThreadSnapshot { thread_id: THREAD.to_owned(), turns: s.grok.history_turns() };
    s.feed(project_grok_history(&snapshot, &ProjectHistoryDeps { thread_id: THREAD.to_owned(), stamp: Rc::new(stamp) })).await;

    let items = json::to_value(&*s.state().items);
    let messages = items.as_array().unwrap().iter().filter(|item| item["kind"] == "message");
    assert_eq!(
        messages.map(|message| json!([message["role"], message["text"], message["turnId"]])).collect::<Value>(),
        json!([["user", "what does a.js do?", "p1"], ["reasoning", "Read it first.", "p1"], ["assistant", "It adds two numbers.", "p1"]])
    );
    let rows = s.rows_of_call(CALL);
    assert_eq!(rows.len(), 1, "one row for the call's three frames");
    assert_eq!(rows[0]["activityKind"], "tool.completed");
    assert_eq!(rows[0]["payload"]["status"], "completed");
    assert_eq!(rows[0]["payload"]["title"], "Read `/w/p/a.js`");
}
