//! Port of apps/daemon/src/agent-host/orchestration/liveness.test.ts
use super::*;
use BackgroundLiveness::{Monitoring, Working};
use rt::date::Date;
use serde_json::{Value, json};
use std::cell::Cell;

struct TestClock(Cell<i64>);
impl Clock for TestClock {
    fn now(&self) -> Date {
        Date::from_ms(self.0.get())
    }
    fn now_iso(&self) -> String {
        rt::date::iso(self.0.get())
    }
}

const HOUR: i64 = 60 * 60_000;

fn event(r#type: &str, payload: Value) -> RuntimeEvent {
    serde_json::from_value(json!({ "eventId": "e", "threadId": "t1", "createdAt": "1970-01-01T00:00:00.000Z", "type": r#type, "payload": payload }))
        .unwrap()
}

fn clocked(probe: Option<TaskLivenessProbe>) -> (Rc<TestClock>, Rc<dyn LivenessRegistry>) {
    let clock = Rc::new(TestClock(Cell::new(0)));
    (clock.clone(), create_liveness_registry(LivenessRegistryOptions { clock: Some(clock), probe }))
}

fn registry() -> Rc<dyn LivenessRegistry> {
    create_liveness_registry(LivenessRegistryOptions::default())
}

// background liveness registry (§3.1)

/// "a status-free progress row never resurrects a finished task"
#[test]
fn a_status_free_progress_row_never_resurrects_a_finished_task() {
    let registry = registry();
    registry.observe(&event("task.started", json!({ "taskId": "a1", "taskType": "subagent" })));
    registry.observe(&event("task.updated", json!({ "taskId": "a1", "taskType": "subagent", "status": "idle" })));
    registry.observe(&event("task.progress", json!({ "taskId": "a1", "description": "still going" })));
    assert_eq!(registry.liveness("t1"), None);
}

/// "plan-mode bookkeeping is inert"
#[test]
fn plan_mode_bookkeeping_is_inert() {
    let registry = registry();
    registry.observe(&event("task.started", json!({ "taskId": "p1", "taskType": "plan" })));
    assert_eq!(registry.liveness("t1"), None);
}

/// "a subagent's own shell is background work, a nested agent is an agent"
#[test]
fn a_subagents_shell_is_background_work_a_nested_agent_is_an_agent() {
    let registry = registry();
    registry.observe(&event("task.started", json!({ "taskId": "s1", "taskType": "shell", "agentId": "agent-1" })));
    assert_eq!(registry.liveness("t1"), Some(Monitoring), "an agent's shell is still running work");
    assert_eq!(registry.live_agent_count("t1"), 0, "a shell is not an agent");
    registry.observe(&event("task.started", json!({ "taskId": "n1", "taskType": "subagent", "agentId": "agent-1" })));
    assert_eq!(registry.liveness("t1"), Some(Working), "a nested agent counts on its own");
}

/// "a subagent's shell outlives the subagent and keeps the thread monitoring"
///
/// Claude keeps a subagent's background shell running after the subagent finishes: the CLI's live set still lists it, its `parent_task_id`
/// the finished agent. Dropping it as "covered by its owner" left the thread reading idle-and-finished while the shell ran on.
#[test]
fn a_subagents_shell_outlives_the_subagent() {
    let registry = registry();
    registry.observe(&event("task.started", json!({ "taskId": "agent-1", "taskType": "local_agent" })));
    registry.observe(&event("task.started", json!({ "taskId": "shell-1", "taskType": "local_bash", "agentId": "agent-1" })));
    assert_eq!(registry.liveness("t1"), Some(Working), "the running agent outranks its shell");
    registry.observe(&event("task.completed", json!({ "taskId": "agent-1", "taskType": "local_agent", "status": "completed" })));
    assert_eq!(registry.liveness("t1"), Some(Monitoring), "the shell runs on without its agent");
    registry.observe(&event("task.completed", json!({ "taskId": "shell-1", "status": "completed", "agentId": "agent-1" })));
    assert_eq!(registry.liveness("t1"), None);
}

/// "classification is per transition, not sticky"
#[test]
fn classification_is_per_transition_not_sticky() {
    let registry = registry();
    // First seen without a type: counted as an agent.
    registry.observe(&event("task.started", json!({ "taskId": "x1" })));
    assert_eq!(registry.liveness("t1"), Some(Working));
    // The next row reveals it as a shell: it moves bucket rather than pinning.
    registry.observe(&event("task.updated", json!({ "taskId": "x1", "taskType": "shell", "status": "running" })));
    assert_eq!(registry.liveness("t1"), Some(Monitoring));
}

// a silent background shell stays live: until its terminal row, its session's exit or its adapter's word, never until it falls silent

/// "a shell silent for 17 minutes — and through the user's own turns — still runs"
#[test]
fn a_shell_silent_for_17_minutes_still_runs() {
    let (clock, registry) = clocked(None);
    registry.observe(&event("task.started", json!({ "taskId": "suite", "taskType": "local_bash", "title": "pnpm test" })));
    clock.0.set(1_000);
    registry.observe(&event("turn.started", json!({})));
    clock.0.set(2_000);
    registry.observe(&event("turn.completed", json!({ "state": "completed" })));
    clock.0.set(17 * 60_000);
    assert_eq!(registry.liveness("t1"), Some(Monitoring), "silence is not an end");
    registry.observe(&event("turn.aborted", json!({ "reason": "" })));
    assert_eq!(registry.liveness("t1"), Some(Monitoring));
    assert_eq!(
        registry.live_tasks("t1"),
        [LiveBackgroundTask {
            task_id: "suite".to_owned(),
            kind: LiveBackgroundTaskKind::Background,
            since: "1970-01-01T00:00:00.000Z".to_owned(),
            task_type: Some("local_bash".to_owned()),
            title: Some("pnpm test".to_owned()),
        }]
    );
}

/// "leaves on its own terminal row, or with its session"
#[test]
fn leaves_on_its_own_terminal_row_or_with_its_session() {
    let registry = registry();
    registry.observe(&event("task.started", json!({ "taskId": "s1", "taskType": "shell" })));
    registry.observe(&event("task.completed", json!({ "taskId": "s1", "taskType": "shell", "status": "completed" })));
    assert_eq!(registry.liveness("t1"), None);
    registry.observe(&event("task.started", json!({ "taskId": "s2", "taskType": "shell" })));
    registry.observe(&event("session.exited", json!({ "recoverable": false, "exitKind": "graceful" })));
    assert_eq!(registry.liveness("t1"), None, "the provider process that ran it is gone");
}

/// "an adapter that says the shell still runs keeps it live however long it is quiet"
#[test]
fn an_adapter_that_says_the_shell_runs_keeps_it_live() {
    let (clock, registry) = clocked(Some(Rc::new(|_, _| Some(true))));
    registry.observe(&event("task.started", json!({ "taskId": "dev", "taskType": "shell" })));
    clock.0.set(48 * HOUR);
    assert_eq!(registry.liveness("t1"), Some(Monitoring));
}

/// "an adapter that says the work is gone ends it at once, shell or agent"
#[test]
fn an_adapter_that_says_the_work_is_gone_ends_it() {
    let alive = Rc::new(Cell::new(true));
    let answer = alive.clone();
    let registry = create_liveness_registry(LivenessRegistryOptions { clock: None, probe: Some(Rc::new(move |_, _| Some(answer.get()))) });
    registry.observe(&event("task.started", json!({ "taskId": "sh", "taskType": "shell" })));
    registry.observe(&event("task.started", json!({ "taskId": "ag", "taskType": "local_agent" })));
    assert_eq!(registry.liveness("t1"), Some(Working));
    alive.set(false);
    assert_eq!(registry.liveness("t1"), None);
    assert_eq!(registry.live_tasks("t1"), []);
}

/// "a probe installed later, and one that throws, are both honoured safely"
///
/// A Rust probe cannot throw: one that fails answers `None`, what the TS registry makes of a throw.
#[test]
fn a_probe_installed_later_and_one_that_fails_are_honoured() {
    let registry = registry();
    registry.observe(&event("task.started", json!({ "taskId": "sh", "taskType": "shell" })));
    registry.set_probe(Some(Rc::new(|_, _| None)));
    assert_eq!(registry.liveness("t1"), Some(Monitoring), "a failing probe knows nothing");
    registry.set_probe(Some(Rc::new(|_, task_id| (task_id == "sh").then_some(false))));
    assert_eq!(registry.liveness("t1"), None);
}

/// "only a shell its adapter cannot answer for is bounded — by hours, not minutes"
#[test]
fn only_a_shell_its_adapter_cannot_answer_for_is_bounded() {
    let (clock, registry) = clocked(Some(Rc::new(|_, _| None)));
    registry.observe(&event("task.started", json!({ "taskId": "m1", "taskType": "monitor" })));
    clock.0.set(6 * HOUR - 1);
    assert_eq!(registry.liveness("t1"), Some(Monitoring));
    clock.0.set(6 * HOUR);
    assert_eq!(registry.liveness("t1"), None, "the guard against a provider that never reports an end");
}

/// "a subagent with no bound of its own counts until its end"
#[test]
fn a_subagent_with_no_bound_counts_until_its_end() {
    let (clock, registry) = clocked(None);
    registry.observe(&event("task.started", json!({ "taskId": "a1", "taskType": "subagent" })));
    clock.0.set(30 * HOUR);
    assert_eq!(registry.liveness("t1"), Some(Working));
}

// a task stamped with its own id is its own row (Grok)

/// "a self-stamped Grok shell is monitoring work, not an owned shell or agent"
#[test]
fn a_self_stamped_grok_shell_is_monitoring_work() {
    let registry = registry();
    registry.observe(&event(
        "task.started",
        json!({ "taskId": "01a0c1a7-3335", "taskType": "shell", "agentKind": "background", "agentId": "01a0c1a7-3335", "toolUseId": "call-1" }),
    ));
    assert_eq!(registry.liveness("t1"), Some(Monitoring));
    assert_eq!(registry.live_agent_count("t1"), 0, "a shell is not an agent");
}

/// "Claude's shapes: an agent's shell and the parent's are both monitors"
#[test]
fn claudes_shapes_an_agents_shell_and_the_parents_are_monitors() {
    let registry = registry();
    // The Claude normaliser stamps a task's OWNER (the agent whose tool call launched it), never the task itself.
    registry.observe(&event("task.started", json!({ "taskId": "shell-in-agent", "taskType": "local_bash", "agentId": "agent-1" })));
    assert_eq!(registry.liveness("t1"), Some(Monitoring), "an agent's shell is background work");
    registry.observe(&event("task.started", json!({ "taskId": "parent-shell", "taskType": "local_bash" })));
    assert_eq!(registry.liveness("t1"), Some(Monitoring));
    registry.observe(&event("task.started", json!({ "taskId": "agent-1", "taskType": "local_agent" })));
    assert_eq!(registry.liveness("t1"), Some(Working));
    assert_eq!(registry.live_agent_count("t1"), 1);
}

/// "Codex's and OpenCode's shapes are unchanged: a self-stamped agent works, rests, stops"
#[test]
fn a_self_stamped_agent_works_rests_stops() {
    let registry = registry();
    // Every Codex/OpenCode task row carries `taskType: "subagent"` and the child's own id as `agentId`.
    registry.observe(&event(
        "task.started",
        json!({ "taskId": "child-1", "taskType": "subagent", "agentId": "child-1", "toolUseId": "codex-launch:item-1" }),
    ));
    assert_eq!(registry.liveness("t1"), Some(Working));
    registry.observe(&event("task.updated", json!({ "taskId": "child-1", "taskType": "subagent", "agentId": "child-1", "status": "idle" })));
    assert_eq!(registry.liveness("t1"), None, "a resting child is not live");
    registry.observe(&event(
        "task.progress",
        json!({ "taskId": "child-1", "taskType": "subagent", "agentId": "child-1", "description": "agent child-1", "status": "running" }),
    ));
    assert_eq!(registry.liveness("t1"), Some(Working));
    // Codex's Stop/exit closer names no taskType at all.
    registry.observe(&event("task.completed", json!({ "taskId": "child-1", "agentId": "child-1", "status": "stopped" })));
    assert_eq!(registry.liveness("t1"), None);
}

// an agent row with a liveness TTL (Grok) expires; every row naming it re-arms it. Only liveness expires: the roster keeps the row, and a
// later end is recorded as any end is.

fn grok_start() -> RuntimeEvent {
    event(
        "task.started",
        json!({ "taskId": "call-9", "taskType": "subagent", "agentId": "call-9", "livenessTtlMs": HOUR, "toolUseId": "call-9" }),
    )
}

fn grok_poll(status: Option<&str>) -> RuntimeEvent {
    let mut payload =
        json!({ "taskId": "call-9", "taskType": "subagent", "agentId": "call-9", "livenessTtlMs": HOUR, "description": "find callers" });
    if let Some(status) = status {
        payload["status"] = status.into();
    }
    event("task.progress", payload)
}

/// "reads working for the TTL after its start, then drops out"
#[test]
fn reads_working_for_the_ttl_then_drops_out() {
    let (clock, registry) = clocked(None);
    registry.observe(&grok_start());
    assert_eq!(registry.liveness("t1"), Some(Working));
    clock.0.set(HOUR - 1);
    assert_eq!(registry.liveness("t1"), Some(Working), "still inside the hour");
    assert_eq!(registry.live_agent_count("t1"), 1);
    clock.0.set(HOUR);
    assert_eq!(registry.liveness("t1"), None, "an hour with no row naming it");
    assert_eq!(registry.live_agent_count("t1"), 0);
}

/// "a running poll re-arms the hour; a status-free row after expiry does not revive it"
#[test]
fn a_running_poll_re_arms_the_hour() {
    let (clock, registry) = clocked(None);
    registry.observe(&grok_start());
    clock.0.set(HOUR - 1);
    registry.observe(&grok_poll(Some("running")));
    clock.0.set(2 * HOUR - 2);
    assert_eq!(registry.liveness("t1"), Some(Working), "re-armed at the poll");
    clock.0.set(2 * HOUR - 1);
    assert_eq!(registry.liveness("t1"), None);

    registry.observe(&grok_poll(None));
    assert_eq!(registry.liveness("t1"), None, "no status: not a restart");
    registry.observe(&grok_poll(Some("running")));
    assert_eq!(registry.liveness("t1"), Some(Working), "a poll answering running is live work again");
}

/// "an adapter that answers for the agent overrides its TTL"
#[test]
fn an_adapter_that_answers_overrides_the_ttl() {
    let (clock, registry) = clocked(Some(Rc::new(|_, _| Some(true))));
    registry.observe(&grok_start());
    clock.0.set(HOUR * 3);
    assert_eq!(registry.liveness("t1"), Some(Working));
}

/// "an agent without a TTL still never expires, beside one that does"
#[test]
fn an_agent_without_a_ttl_never_expires() {
    let (clock, registry) = clocked(None);
    registry.observe(&grok_start());
    registry.observe(&event("task.started", json!({ "taskId": "claude-agent", "taskType": "local_agent" })));
    clock.0.set(HOUR * 5);
    assert_eq!(registry.liveness("t1"), Some(Working));
    assert_eq!(registry.live_agent_count("t1"), 1, "the Grok agent expired, the other did not");
}

/// A bound past what an `i64` clock can hold is a bound that never comes, not an overflow (no TS test of its own: a JS number has the room).
#[test]
fn a_ttl_past_the_clocks_range_never_expires() {
    let (clock, registry) = clocked(None);
    clock.0.set(HOUR);
    registry.observe(&event("task.started", json!({ "taskId": "a1", "taskType": "subagent", "livenessTtlMs": 1e300 })));
    assert_eq!(registry.liveness("t1"), Some(Working));
    clock.0.set(48 * HOUR);
    assert_eq!(registry.liveness("t1"), Some(Working));
}
