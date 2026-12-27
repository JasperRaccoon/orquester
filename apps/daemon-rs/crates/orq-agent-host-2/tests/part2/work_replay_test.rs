//! Port of apps/daemon/src/agent-host/adapters/grok/work-replay.test.ts
//!
//! Replay tests on the 2026-09-26 captures (fixtures 26–30), folded through the REAL normaliser with turns opened the way the session opens them
//! (`testing/capture_driver.rs`): how a subagent ends when it does not complete, a kill of work that had already finished, the scheduler's loops
//! (`/loop`) and an autonomous goal (`/goal`). What each pins is the fixtures README's observation of the same range (49–53); the shapes are the CLI's
//! own.
use crate::support::{absent, created_ms, of, task_rows, text, warnings};
use orq_agent_host_1::agent_host::services::LivenessRegistry;
use orq_agent_host_2::agent_host::orchestration::testing::{TestClock, create_test_clock};
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::{LivenessRegistryOptions, create_liveness_registry};
use orq_api_agent_chat_13::api_pkg::agent_chat::{BackgroundLiveness, RuntimeEvent};
use orq_html_preview_1::agent_host::adapters::grok::testing::capture_driver::drive_capture;
use rt::json;
use serde_json::{Value, json};
use std::rc::Rc;

struct Driven {
    raw: Vec<RuntimeEvent>,
    events: Vec<Value>,
    turns: Vec<String>,
}
fn driven(file: &str) -> Driven {
    let run = drive_capture(file, Default::default());
    Driven { events: run.events.iter().map(json::to_value).collect(), raw: run.events, turns: run.turns }
}
/// `[status, summary]` of a task's end rows.
fn ends(events: &[Value], task_id: &str) -> Value {
    of(&task_rows(events, task_id), "task.completed").iter().map(|event| json!([event["payload"]["status"], event["payload"]["summary"]])).collect()
}
fn registry() -> (Rc<TestClock>, Rc<dyn LivenessRegistry>) {
    let clock = create_test_clock(0);
    (clock.clone(), create_liveness_registry(LivenessRegistryOptions { clock: Some(clock), probe: None }))
}
const NO_WARNINGS: [&str; 0] = [];

// 26 / 28: a subagent that does not complete ends `cancelled`, with a reason

/// 26 a subagent whose own write the user declined ends stopped, the CLI's reason its result
#[rt::test]
async fn a_subagent_whose_write_was_declined_ends_stopped() {
    let run = driven("26-subagent-child-write-rejected.ndjson");
    let reason = "Subagent turn was cancelled: user rejected permission — User rejected the execution for tool `write`";
    assert_eq!(ends(&run.events, "call-9bf5de49-72b3-4c9b-af5e-876dceb4294b-0"), json!([["stopped", reason]]));
    assert_eq!(warnings(&run.events), NO_WARNINGS);
}

/// 28 a subagent the runtime stopped at its turn cap ends stopped, naming the cap
#[rt::test]
async fn a_subagent_stopped_at_its_turn_cap_ends_stopped() {
    const CALL: &str = "call-2f2e6f94-7534-4265-8ed4-b6864cd0b59d-0";
    let run = driven("28-subagent-max-turns.ndjson");
    assert_eq!(
        ends(&run.events, CALL),
        json!([["stopped", "max turns reached (limit: 1)"]]),
        "subagent_finished {{status: cancelled, error}}: the CLI never said failed — the row says why it stopped"
    );
    let usage = &of(&task_rows(&run.events, CALL), "task.completed")[0]["payload"]["usage"];
    assert_eq!(*usage, json!({ "totalTokens": 11_370, "toolUses": 1, "durationMs": 1861 }));
    assert_eq!(warnings(&run.events), NO_WARNINGS);
}

// 27: killing work that already finished

/// 27 a kill of a shell and a subagent that had already finished adds no second end
#[rt::test]
async fn a_kill_of_finished_work_adds_no_second_end() {
    let run = driven("27-kill-already-exited.ndjson");
    let (shell, agent) = ("01a0de98-e27e-7d10-ba40-425c1e657f73", "call-e62d89fa-6820-4987-8328-2b7a493da236-1");
    assert_eq!(ends(&run.events, shell), json!([["completed", "quick-done"]]), "ended by its own task_completed");
    assert_eq!(ends(&run.events, agent), json!([["completed", "ok"]]), "ended by subagent_finished");
    assert_eq!(warnings(&run.events), NO_WARNINGS);
}

// 29: `/loop`, the scheduler's own reports, and the fire the CLI spawns

const LOOP: &str = "01a0de9b-e17c-7fa0-83dc-a436461e59b5";
const FIRE: &str = "01a0de9b-e17d-7391-93f1-ba66a305252f";

/// 29 a loop is a roster row of its own: started when created, re-noted per fire, ended when deleted
#[rt::test]
async fn a_loop_is_a_roster_row_of_its_own() {
    let run = driven("29-loop-scheduled-task.ndjson");
    assert_eq!(warnings(&run.events), NO_WARNINGS, "the scheduler's reports are mapped, never warnings");
    let rows = task_rows(&run.events, LOOP);
    let states: Value = rows.iter().map(|row| json!([row["type"], row["payload"]["status"]])).collect();
    assert_eq!(states, json!([["task.started", null], ["task.progress", null], ["task.completed", "stopped"]]));
    let started = &rows[0];
    assert_eq!(started["payload"]["taskType"], "scheduled");
    assert!(absent(&started["payload"], "prompt"));
    assert_eq!(started["payload"]["description"], "Reply with exactly: tick");
    for row in &rows {
        assert_eq!(row["turnId"], "turn-1", "every row of the loop rides the turn it was created on");
        assert!(absent(&row["payload"], "agentId"), "nobody's work but the thread's");
    }
}

/// 29 a fire is the CLI's own subagent: an agent row under its id, whose end wakes the parent
#[rt::test]
async fn a_fire_is_the_clis_own_subagent() {
    let run = driven("29-loop-scheduled-task.ndjson");
    let first = &task_rows(&run.events, FIRE)[0];
    assert_eq!(first["type"], "task.started");
    assert_eq!(first["payload"]["taskType"], "subagent");
    assert!(absent(&first["payload"], "prompt"));
    assert_eq!(first["payload"]["title"], "loop: Reply with exactly: tick (every 1 minute)");
    assert_eq!(ends(&run.events, FIRE), json!([["completed", "tick"]]));
    assert_eq!(run.turns, ["turn-1", "wake-1", "turn-2"], "its end woke the parent for a turn of its own");
}

/// 29 a loop never holds a deploy: only its fire's run is live work
#[rt::test]
async fn a_loop_never_holds_a_deploy() {
    let run = driven("29-loop-scheduled-task.ndjson");
    let (clock, registry) = registry();
    let mut readings = Vec::new();
    for (raw, event) in run.raw.iter().zip(&run.events) {
        clock.set(created_ms(event));
        registry.observe(raw);
        let name = match text(&event["payload"]["taskId"]) {
            LOOP => "loop",
            FIRE => "fire",
            _ => continue,
        };
        if text(&event["type"]).starts_with("task.") {
            readings.push((format!("{}:{name}", text(&event["type"])), registry.liveness("thread-1")));
        }
    }
    let expected = [
        ("task.started:loop", None),
        ("task.progress:loop", None),
        ("task.started:fire", Some(BackgroundLiveness::Working)),
        ("task.completed:fire", None),
        ("task.completed:loop", None),
    ];
    assert_eq!(readings, expected.map(|(row, live)| (row.to_owned(), live)));
}

// 30: `/goal`, the thread's goal (goals §6.3), never a roster row

/// 30 the goal is the thread's goal: set, stopped by its budget, cleared by /goal clear
#[rt::test]
async fn the_goal_is_the_threads_goal() {
    let run = driven("30-goal.ndjson");
    assert_eq!(warnings(&run.events), NO_WARNINGS, "goal_updated is mapped, never a warning — eleven of them in one short run");
    let goals: Vec<Value> = of(&run.events, "thread.goal.updated");
    let changes: Value = goals
        .iter()
        .map(|event| json!([event["payload"]["change"], event["turnId"], event["payload"]["goal"]["status"], event["payload"]["goal"]["phase"]]))
        .collect();
    let expected = json!([
        ["set", "turn-1", "active", "executing"],
        // The planner runs under `executing` with `planning: true`: the goal's `planning` phase, a hidden progress as it starts and as it ends 34 s
        // later; its frames in between, their counters moving, are none.
        ["progress", "turn-1", "active", "planning"],
        ["progress", "turn-1", "active", "executing"],
        ["limited", "turn-1", "budget-limited", "idle"],
        // 1.0.34's clear names no goal and no event: status `cleared`, every id and text emptied (observation 53), read as the level it is.
        ["cleared", "turn-2", null, null]
    ]);
    assert_eq!(changes, expected, "one row per change — a token tick alone is none");
    let payload = |index: usize| &goals[index]["payload"];
    assert_eq!(payload(0)["goal"]["objective"], "Create a file named goal.txt containing exactly: ok");
    assert_eq!(payload(0)["goal"]["tokenBudget"], 20_000);
    assert_eq!(payload(3)["goal"]["tokensUsed"], 48_386);
    assert_eq!(payload(4)["previous"]["status"], "budget-limited", "the goal as the thread showed it");
    let names_goal = |event: &Value| text(&event["type"]).starts_with("task.") && text(&event["payload"]["taskId"]).starts_with("goal:");
    assert!(!run.events.iter().any(names_goal), "no roster row names the goal");
}

/// 30 the goal's planner is the CLI's own subagent; with it done, nothing of the goal holds a deploy
#[rt::test]
async fn the_goals_planner_is_the_clis_own_subagent() {
    const PLANNER: &str = "01a0de9e-e2a1-7f31-a9be-c695a8111b2a";
    let run = driven("30-goal.ndjson");
    let rows = task_rows(&run.events, PLANNER);
    assert_eq!(rows[0]["payload"]["title"], "goal plan writer");
    assert!(absent(&of(&rows, "task.started")[0]["payload"], "prompt"));
    assert_eq!(ends(&run.events, PLANNER), json!([["completed", "Done"]]));
    let (clock, registry) = registry();
    for (raw, event) in run.raw.iter().zip(&run.events) {
        clock.set(created_ms(event));
        registry.observe(raw);
        if event["type"] == "task.completed" && event["payload"]["taskId"] == PLANNER {
            assert_eq!(registry.liveness("thread-1"), None, "with its planner done, nothing of the goal is live work");
        }
    }
}
