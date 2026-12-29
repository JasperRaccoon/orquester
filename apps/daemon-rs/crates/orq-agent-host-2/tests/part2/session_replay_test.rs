//! Port of apps/daemon/src/agent-host/adapters/grok/session-replay.test.ts
//!
//! The REAL adapter (`create_grok_adapter`, the session, the ACP peer and the spawn path) driven by a recorded capture played back by the mock peer
//! (`testing/mock-grok.mjs`, `GROK_MOCK_SCENARIO=replay`): the CLI's own frames in the CLI's own order, synchronized on its outbound frames. What the
//! session itself decides is what these pin, above all the turns the CLI starts on its own (fixtures README observation 40).
//!
//! Nothing here sleeps: every wait is on an emitted event.
use crate::assert_matches_re;
use crate::support::{
    Recorded, absent, created_ms, index_of, is, model, of, path_env, runtime_event, system_home, task_rows, text, turn_input,
    warnings,
};
use orq_agent_host_1::agent_host::services::LiveBackgroundTaskKind;
use orq_agent_host_2::agent_host::orchestration::testing::create_test_clock;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AgentAdapter, ApprovalResponseOptions, StartSessionInput, UserInputResponseOptions};
use orq_agent_host_boxes_1::agent_host::adapter_testing::adapter_context;
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::{LivenessRegistryOptions, create_liveness_registry};
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::system_clock;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, BackgroundLiveness, RuntimeMode};
use orq_html_preview_1::agent_host::adapters::grok::create_grok_adapter;
use orq_html_preview_1::agent_host::adapters::grok::fixtures::GROK_FIXTURES_DIR;
use rt::Env;
use rt::abort::AbortController;
use rt::path::join;
use rt::testing::{TempDir, fixture_path, temp_dir};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::rc::Rc;

struct ReplayRig {
    adapter: Rc<dyn AgentAdapter>,
    events: Rc<Recorded>,
    controller: AbortController,
    _cwd: TempDir,
}
async fn replay_rig(fixture: &str) -> ReplayRig {
    let dir = temp_dir("grok-replay-");
    let cwd = dir.path().to_owned();
    let controller = AbortController::new();
    let env = Env::from([
        ("PATH".to_owned(), path_env()),
        ("HOME".to_owned(), cwd.clone()),
        ("TMPDIR".to_owned(), cwd.clone()),
        ("GROK_MOCK_SCENARIO".to_owned(), "replay".to_owned()),
        ("GROK_MOCK_REPLAY".to_owned(), join(&[&GROK_FIXTURES_DIR, fixture])),
    ]);
    let mock = fixture_path("agent-host/adapters/grok/testing/mock-grok.mjs");
    // The registry observes the same ordered event timestamps as the host.
    let context = AdapterContext { clock: system_clock(), ..adapter_context(&cwd, Some(mock), env, controller.signal()) };
    let adapter = create_grok_adapter(context).await.unwrap();
    let events = Rc::<Recorded>::default();
    events.consume(&adapter).detach();
    ReplayRig { adapter, events, controller, _cwd: dir }
}

impl ReplayRig {
    async fn start(fixture: &str, runtime_mode: RuntimeMode) -> Self {
        let rig = replay_rig(fixture).await;
        rig.adapter.start_session(StartSessionInput::new("t1", "/tmp", system_home("/tmp"), model("grok-4.7"), runtime_mode)).await.unwrap();
        rig
    }
    async fn send(&self, input: &str) -> String {
        self.adapter.send_turn(turn_input("t1", input)).await.unwrap().turn_id
    }
    async fn turn_completed(&self, n: usize, label: &str) -> Value {
        self.events.nth(n, is("turn.completed"), label).await
    }
    async fn decide(&self, card: &Value, decision: ApprovalDecision) {
        self.adapter.respond_to_approval("t1", text(&card["requestId"]), decision, ApprovalResponseOptions::default()).await.unwrap();
    }
    async fn cancel_question(&self, asked: &Value) {
        let options = UserInputResponseOptions { cancel: Some(true), ..Default::default() };
        self.adapter.respond_to_user_input("t1", text(&asked["requestId"]), Map::new(), options).await.unwrap();
    }
    async fn dispose(self) {
        self.controller.abort();
        self.adapter.stop_all().await.unwrap();
    }
}

/// The thread's own assistant text on one turn.
fn text_on(events: &[Value], turn_id: &str) -> String {
    let own = of(events, "content.delta");
    let own = own.iter().filter(|event| event["payload"]["streamKind"] == "assistant_text" && event["turnId"] == turn_id && absent(event, "agentId"));
    own.map(|event| text(&event["payload"]["delta"])).collect()
}

/// 16 replayed: the CLI's wake after a background agent's end is a turn the adapter opens and settles
#[rt::test]
async fn the_clis_wake_after_a_background_agents_end_is_a_turn() {
    let r = ReplayRig::start("16-subagent-background-poll.ndjson", RuntimeMode::FullAccess).await;
    let first = r.send("spawn it in the background").await;
    assert_eq!(r.turn_completed(1, "turn 1").await["turnId"], first);

    let wake = r.turn_completed(2, "the woken turn").await;
    let wake_id = text(&wake["turnId"]).to_owned();
    assert_ne!(wake_id, first, "a turn of its own");
    assert_eq!(wake["payload"]["state"], "completed");
    assert_eq!(wake["payload"]["tokenUsage"]["inputTokens"], 27_388, "the woken prompt's own usage, off its turn_completed");
    let events = r.events.all();
    let mut started = of(&events, "turn.started");
    started.retain(|event| event["turnId"] == wake_id);
    assert_eq!(started.len(), 1, "opened once, by the adapter");
    assert_matches_re!(text_on(&events, &wake_id), "finished successfully"); // the parent's woken reply lands in it
    let ended = |event: &Value| is("task.completed")(event) && event["payload"]["taskId"] == "call-a00d2553-adc5-48f4-9181-4a66616fc94f-0";
    let agent_end = events.iter().position(ended).expect("the agent ended");
    assert!(agent_end < index_of(&events, &started[0]), "the agent's end, then the wake it caused");
    let is_ready = |event: &Value| is("session.state.changed")(event) && event["payload"]["state"] == "ready";
    r.events.nth(3, is_ready, "ready after the session, turn 1 and the wake").await;
    let states: Vec<String> = r.events.of("session.state.changed").iter().map(|event| text(&event["payload"]["state"]).to_owned()).collect();
    assert_eq!(states, ["ready", "running", "ready", "running", "ready"], "the thread reads running while the wake runs, and ready after it");

    let second = r.send("poll it again").await;
    let second_done = r.turn_completed(3, "turn 2").await;
    assert_eq!(second_done["turnId"], second);
    assert_eq!(second_done["payload"]["state"], "completed");
    assert_eq!(
        warnings(&r.events.all()),
        [r#"grok: MCP server not ready {"name":"stripe","status":"unavailable"}"#],
        "the host's MCP failure once — not again when the subagent's spawn re-handshakes it, and not the full-access self-resolve advisory"
    );
    r.dispose().await;
}

/// 20 replayed: a monitor's first event wakes the agent before the prompt settles — its turn opens right after
#[rt::test]
async fn a_monitors_first_event_wakes_the_agent_before_the_prompt_settles() {
    const MONITOR: &str = "01a0d913-6204-7391-8dbb-5ea888f73f03";
    let r = ReplayRig::start("20-monitor.ndjson", RuntimeMode::FullAccess).await;
    let first = r.send("start a monitor").await;
    let done = r.turn_completed(4, "the prompt and three wakes").await;
    let events = r.events.all();
    let turns: Vec<String> = of(&events, "turn.completed").iter().map(|event| text(&event["turnId"]).to_owned()).collect();
    assert_eq!(turns[0], first, "the user's turn settles first, from its own RPC result");
    assert_eq!(turns.iter().collect::<HashSet<_>>().len(), 4, "every wake is a turn of its own");
    assert_eq!(done["payload"]["state"], "completed");
    let order: Vec<&str> = events.iter().map(|event| text(&event["type"])).filter(|kind| ["turn.started", "turn.completed"].contains(kind)).collect();
    assert_eq!(order, ["turn.started", "turn.completed"].repeat(4), "never two turns open at once");
    for turn_id in &turns[1..] {
        assert_eq!(text_on(&events, turn_id), "SEEN");
    }

    // Each prompt's own `user_prompt_submit` hook lands on its own turn: the first wake's arrives while the user's turn is still settling, and is held
    // for the wake by the prompt id it names.
    let hooks = of(&events, "hook.started");
    let prompt_hooks: Vec<&str> =
        hooks.iter().filter(|event| event["payload"]["hookEvent"] == "user_prompt_submit").map(|event| text(&event["turnId"])).collect();
    assert_eq!(prompt_hooks, turns, "one prompt hook per turn, each on its own");

    // Fed as the host feeds it (every event, on a clock following its stamps), the monitor stays live through its own wakes.
    let clock = create_test_clock(0);
    let registry = create_liveness_registry(LivenessRegistryOptions { clock: Some(clock.clone()), probe: None });
    let monitor_row = |kind: &'static str| events.iter().position(|event| is(kind)(event) && event["payload"]["taskId"] == MONITOR).expect(kind);
    let (start_at, end_at) = (monitor_row("task.started"), monitor_row("task.completed"));
    assert!(end_at > start_at);
    for (index, event) in events.iter().enumerate() {
        clock.set(created_ms(event));
        registry.observe(&runtime_event(event.clone()));
        let live = registry.live_tasks("t1");
        let monitor = live.iter().find(|task| task.task_id == MONITOR);
        if index >= start_at && index < end_at {
            assert_eq!(monitor.map(|task| task.kind), Some(LiveBackgroundTaskKind::Background), "the monitor stays live until its own end");
            if index == start_at || event["type"] == "turn.completed" {
                assert_eq!(registry.liveness("t1"), Some(BackgroundLiveness::Monitoring), "a wake's end never drops the monitor");
            }
        } else {
            assert!(monitor.is_none(), "only the monitor's own lifecycle determines its liveness");
        }
    }
    r.dispose().await;
}

/// 25 replayed, supervised: a subagent's own write asks on the PARENT's session — the parent's card, on the parent's turn
#[rt::test]
async fn a_subagents_own_write_asks_on_the_parents_session() {
    const SPAWN: &str = "call-b3e76da4-ba41-4077-ba32-0ac796f0a406-0";
    const CHILD_WRITE: &str = "call-4788fbf7-40c9-4968-a7db-62c3e7eee640-0";
    let r = ReplayRig::start("25-subagent-child-approval.ndjson", RuntimeMode::ApprovalRequired).await;
    let turn_id = r.send("spawn a writer").await;
    let is_card = is("request.opened");
    let spawn_card = r.events.nth(1, is_card, "the spawn's own card").await;
    // The CLI waits for the answer, and so does the replay.
    r.decide(&spawn_card, ApprovalDecision::Accept).await;
    let write_card = r.events.nth(2, is_card, "the child's write card").await;
    // Supervised, the spawn itself asks first (`x.ai/tool` kind `task`): a card of its own, before the subagent exists.
    assert_eq!(spawn_card["payload"]["args"]["toolCallId"], SPAWN);
    // The child's write is asked on the parent's session, naming the child's call.
    assert_eq!(write_card["payload"]["args"]["toolCallId"], CHILD_WRITE);
    assert_eq!(write_card["payload"]["requestType"], "file_change_approval");
    for card in [&spawn_card, &write_card] {
        assert_eq!(card["turnId"], turn_id, "on the parent's turn, open while its foreground spawn runs");
        assert!(absent(card, "agentId"), "the parent's card, as a Codex collab child's approval is");
    }
    let started = r.events.of("item.started");
    let child_call = started.iter().find(|event| event["itemId"] == CHILD_WRITE).expect("the child's call");
    assert_eq!(child_call["agentId"], SPAWN, "while the call itself is the agent's own row");
    r.decide(&write_card, ApprovalDecision::Accept).await;
    assert_eq!(r.turn_completed(1, "the turn").await["turnId"], turn_id);
    let resolved = r.events.of("request.resolved");
    let resolved = resolved.iter().filter(|event| event["requestId"] == write_card["requestId"]);
    assert_eq!(resolved.map(|event| event["payload"]["decision"].clone()).collect::<Value>(), json!(["accept"]));
    let ends = of(&task_rows(&r.events.all(), SPAWN), "task.completed");
    assert_eq!(
        ends.iter().map(|event| json!([event["payload"]["status"], event["payload"]["summary"]])).collect::<Value>(),
        json!([["completed", "done"]]),
        "allowed, the child wrote its file and finished"
    );

    // Turn 2: the spawn's own card declined. The call fails ("User rejected the execution for tool `spawn_subagent`") and no subagent is spawned.
    const SPAWN_2: &str = "call-d288c474-db56-4180-813b-74576843d412-1";
    let second = r.send("spawn another writer").await;
    let declined_card = r.events.nth(3, is_card, "turn 2's spawn card").await;
    assert_eq!(declined_card["payload"]["args"]["toolCallId"], SPAWN_2);
    r.decide(&declined_card, ApprovalDecision::Decline).await;
    assert_eq!(r.turn_completed(2, "turn 2").await["turnId"], second);
    let declined = task_rows(&r.events.all(), SPAWN_2);
    assert_eq!(
        declined.iter().map(|event| json!([event["type"], event["payload"]["status"]])).collect::<Value>(),
        json!([["task.started", null], ["task.completed", "stopped"]]),
        "a run the user declined ends stopped — never a failed agent that never existed"
    );
    assert_eq!(declined[1]["payload"]["summary"], "User rejected the execution for tool `spawn_subagent`", "with the CLI's own word for why");
    // Its start keeps the request that was declined: emitted before the card, it cannot be withdrawn.
    assert_matches_re!(text(&declined[0]["payload"]["prompt"]), r"child-b\.txt");
    r.dispose().await;
}

const LOOP: &str = "01a0de9b-e17c-7fa0-83dc-a436461e59b5";
fn loop_ended(event: &Value) -> bool {
    event["type"] == "task.completed" && event["payload"]["taskId"] == LOOP
}

/// 29 replayed: the scheduler's reports reach the normaliser — a loop row, never an unhandled-method warning
#[rt::test]
async fn the_schedulers_reports_reach_the_normaliser() {
    let r = ReplayRig::start("29-loop-scheduled-task.ndjson", RuntimeMode::FullAccess).await;
    r.send("/loop 60s Reply with exactly: tick").await;
    r.turn_completed(1, "the /loop turn").await;
    r.turn_completed(2, "the wake its fire caused").await;
    r.send("delete it").await;
    r.events.wait_for(loop_ended, "the loop's end, at scheduled_task_deleted").await;
    let rows = task_rows(&r.events.all(), LOOP);
    let kinds: Vec<&str> = rows.iter().map(|event| text(&event["type"])).collect();
    assert_eq!(kinds, ["task.started", "task.progress", "task.completed"]);
    let warned: Value = r.events.of("runtime.warning").iter().map(|event| event["payload"]["message"].clone()).collect();
    assert_eq!(warned, json!(["grok: MCP server not ready"]), "no acp: unhandled notification _x.ai/scheduled_task_*");
    r.dispose().await;
}

/// 29 replayed: a loop the host's teardown ends says why — it lived in the CLI the teardown stopped
#[rt::test]
async fn a_loop_the_hosts_teardown_ends_says_why() {
    let r = ReplayRig::start("29-loop-scheduled-task.ndjson", RuntimeMode::FullAccess).await;
    r.send("/loop 60s Reply with exactly: tick").await;
    r.turn_completed(1, "the /loop turn").await;
    // A deploy's drain-restart: the host's teardown, never the user's end.
    r.adapter.stop_all().await.unwrap();
    let end = r.events.wait_for(loop_ended, "the loop's end, at the teardown").await;
    assert_eq!(end["payload"]["status"], "stopped");
    assert!(rt::re!("host", "i").test(text(&end["payload"]["summary"])), "the end is attributed to the host");
    r.dispose().await;
}

/// 31 replayed: the host's cancel of a question is the CLI's own; a Stop's order ends the turn interrupted
#[rt::test]
async fn the_hosts_cancel_of_a_question_is_the_clis_own() {
    let r = ReplayRig::start("31-question-cancelled.ndjson", RuntimeMode::FullAccess).await;
    let is_question = is("user-input.requested");

    // Turn 1: the question answered with the host's cancel alone. The CLI reads it as the user declining ("User declined to answer the questions…") and
    // the model goes on.
    let first = r.send("ask me").await;
    let asked = r.events.nth(1, is_question, "the first question").await;
    r.cancel_question(&asked).await;
    assert_eq!(r.turn_completed(1, "turn 1").await["turnId"], first);
    let events = r.events.all();
    let declined = events.iter().position(|event| is("user-input.resolved")(event) && event["requestId"] == asked["requestId"]).expect("resolved");
    assert_eq!(text_on(&events[..declined], &first), "I'll ask that one question now.");
    assert_eq!(text_on(&events[declined..], &first), "NONE", "the model heard nobody answered");

    // Turn 2: a Stop, the host cancels the question, then interrupts.
    let second = r.send("ask me again").await;
    let again = r.events.nth(2, is_question, "the second question").await;
    r.cancel_question(&again).await;
    r.adapter.interrupt_turn("t1", None).await.unwrap();
    let second_done = r.turn_completed(2, "turn 2").await;
    assert_eq!(second_done["turnId"], second);
    assert_eq!(second_done["payload"]["state"], "interrupted");

    // Each question's call ends: turn 1's by the CLI's own answer, turn 2's (which the CLI never answers after session/cancel) by the Stop itself.
    let events = r.events.all();
    let ended = of(&events, "item.completed");
    let call_ends = |call_id: &str| ended.iter().filter(|event| event["itemId"] == call_id).collect::<Vec<_>>();
    let answered: Value = call_ends("call-721b1099-8446-4d59-843d-02d01179a915-0").iter().map(|e| json!([e["turnId"], e["payload"]["status"]])).collect();
    assert_eq!(answered, json!([[first, "completed"]]));
    let stopped = call_ends("call-e4a64fcb-5df1-46b5-8e49-678a0977d4cf-1");
    let stopped: Value = stopped.iter().map(|e| json!([e["turnId"], e["payload"]["status"], e["payload"]["detail"]])).collect();
    assert_eq!(stopped, json!([[second, "failed", "Stopped."]]));
    let ended_ids: HashSet<&str> = ended.iter().map(|event| text(&event["itemId"])).collect();
    let mut left_open = of(&events, "item.started");
    left_open.retain(|event| !ended_ids.contains(text(&event["itemId"])));
    assert_eq!(left_open, Vec::<Value>::new(), "no call is left in progress");

    let resolutions: Value = of(&events, "user-input.resolved").iter().map(|e| json!([e["requestId"], e["payload"]["withdrawn"]])).collect();
    assert_eq!(resolutions, json!([[asked["requestId"], true], [again["requestId"], true]]), "one closing row per card, each nobody's answer");
    let completed = of(&events, "turn.completed").len();
    assert_eq!(completed, 2, "the cancelled prompt's own result, arriving after the interrupt, settles nothing twice");
    r.dispose().await;
}
