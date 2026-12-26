//! Port of apps/daemon/src/agent-chat/activity-ladder.test.ts
//!
//! The ONE ladder of §6.4. Every rung, in priority order, plus the two race fallbacks the spec calls non-optional: each of these
//! encodes a bug T3 hit.
use super::*;
use serde_json::{Value, json};

fn fields(value: Value) -> AgentChatSessionSummaryFields {
    serde_json::from_value(value).unwrap()
}
fn resolve(value: Value) -> ChatActivityResolution {
    resolve_chat_activity(&fields(value))
}
fn rung(value: Value) -> &'static str {
    resolve(value).rung.as_str()
}
fn push(value: Value) -> Option<&'static str> {
    push_type_for_fields(&fields(value)).map(|t| t.as_str())
}
/// `[rung, state, attention]`.
fn all(resolved: &ChatActivityResolution) -> (&'static str, &'static str, Option<&'static str>) {
    (resolved.rung.as_str(), resolved.state.as_str(), resolved.attention.map(|a| a.as_str()))
}
fn turn(state: &str, completed_at: Option<&str>) -> Value {
    json!({ "turnId": "t1", "state": state, "startedAt": "2026-09-21T00:00:00.000Z", "completedAt": completed_at })
}
const DONE: Option<&str> = Some("2026-09-21T00:01:00.000Z");
fn settled() -> Value {
    turn("completed", DONE)
}
/// `{ ...a, ...b }`.
fn with(mut a: Value, b: Value) -> Value {
    a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone());
    a
}

#[rt::test]
async fn rung_1_a_pending_approval_outranks_everything() {
    let resolved = resolve(json!({
        "hasPendingApprovals": true,
        "hasPendingUserInput": true,
        "chatSessionStatus": "running",
        "backgroundLiveness": "working",
        "latestTurn": turn("running", None),
    }));
    assert_eq!(all(&resolved), ("approval", "waiting", Some("needs-input")));
}

#[rt::test]
async fn rung_2_a_pending_question_outranks_the_session_state() {
    let resolved = resolve(json!({ "hasPendingUserInput": true, "chatSessionStatus": "running", "latestTurn": turn("running", None) }));
    assert_eq!(resolved.rung.as_str(), "question");
    assert_eq!(resolved.state.as_str(), "waiting");
}

#[rt::test]
async fn rung_3_a_failed_session_outranks_lingering_background_liveness() {
    // T3's review finding: the user must see the failure, not a stale Working.
    let resolved = resolve(json!({ "chatSessionStatus": "error", "backgroundLiveness": "working" }));
    assert_eq!(all(&resolved), ("error", "idle", Some("finished")));
}

#[rt::test]
async fn rung_3_a_failed_turn_is_an_error_even_with_a_ready_session() {
    assert_eq!(rung(json!({ "chatSessionStatus": "ready", "latestTurn": turn("failed", DONE) })), "error");
}

#[rt::test]
async fn rung_4_starting_is_working() {
    assert_eq!(all(&resolve(json!({ "chatSessionStatus": "starting" }))), ("starting", "working", None));
}

#[rt::test]
async fn rung_5_a_running_session_or_a_running_turn_is_working() {
    assert_eq!(rung(json!({ "chatSessionStatus": "running" })), "running");
    assert_eq!(rung(json!({ "chatSessionStatus": "ready", "latestTurn": turn("running", None) })), "running");
    // A turn between `/turn` and the provider's first `turn.started` has no id yet; it must not read as idle while the user waits.
    assert_eq!(rung(json!({ "chatSessionStatus": "ready", "latestTurn": turn("pending", None) })), "running");
}

/// "rung 6: an actionable plan on a settled turn is waiting + needs-input"
#[rt::test]
async fn rung_6_an_actionable_plan_on_a_settled_turn_is_waiting_and_needs_input() {
    // *T3: `Sidebar.logic.ts:1049-1066`.* The agent is done and the user owes it a decision, so it is `waiting`, not `finished`.
    let resolved = resolve(json!({ "chatSessionStatus": "ready", "hasActionableProposedPlan": true, "latestTurn": settled() }));
    assert_eq!(all(&resolved), ("plan-ready", "waiting", Some("needs-input")));
}

#[rt::test]
async fn rung_6_outranks_background_working_and_monitoring() {
    // T3's review finding: the plan needs a decision, liveness merely reports.
    for liveness in ["working", "monitoring"] {
        let summary = json!({
            "chatSessionStatus": "ready",
            "backgroundLiveness": liveness,
            "hasActionableProposedPlan": true,
            "latestTurn": settled(),
        });
        assert_eq!(rung(summary), "plan-ready", "{liveness}");
    }
}

#[rt::test]
async fn rung_6_sits_below_approval_question_error_and_a_running_turn() {
    let base = || json!({ "hasActionableProposedPlan": true, "latestTurn": settled() });
    assert_eq!(rung(with(base(), json!({ "chatSessionStatus": "ready", "hasPendingApprovals": true }))), "approval");
    assert_eq!(rung(with(base(), json!({ "chatSessionStatus": "ready", "hasPendingUserInput": true }))), "question");
    assert_eq!(rung(with(base(), json!({ "chatSessionStatus": "error" }))), "error");
    // A still-running session means the turn is not settled, so there is nothing to decide on yet.
    assert_eq!(rung(with(base(), json!({ "chatSessionStatus": "running" }))), "running");
}

#[rt::test]
async fn rung_6_needs_a_settled_turn_no_turn_or_one_still_open_is_not_plan_ready() {
    assert_eq!(
        rung(json!({ "chatSessionStatus": "ready", "hasActionableProposedPlan": true })),
        "completed",
        "no turn row at all: race fallback 2, not a plan prompt"
    );
    assert_eq!(
        rung(json!({ "chatSessionStatus": "ready", "hasActionableProposedPlan": true, "latestTurn": turn("completed", None) })),
        "completed"
    );
}

#[rt::test]
async fn rung_7_background_liveness_working_keeps_the_thread_working_after_the_turn() {
    let resolved = resolve(json!({ "chatSessionStatus": "ready", "backgroundLiveness": "working", "latestTurn": settled() }));
    assert_eq!(all(&resolved), ("background-working", "working", None));
}

#[rt::test]
async fn rung_8_monitoring_is_idle_without_a_finished_stamp() {
    let resolved = resolve(json!({ "chatSessionStatus": "ready", "backgroundLiveness": "monitoring", "latestTurn": settled() }));
    assert_eq!(all(&resolved), ("monitoring", "idle", None), "a settled turn whose watch loops run is not finished");
}

/// "rung 9: a completed turn is idle + finished"
#[rt::test]
async fn rung_9_a_completed_turn_is_idle_and_finished() {
    let resolved = resolve(json!({ "chatSessionStatus": "ready", "latestTurn": settled() }));
    assert_eq!(all(&resolved), ("completed", "idle", Some("finished")));
}

#[rt::test]
async fn race_fallback_1_interrupted_with_a_completed_at_is_finished() {
    // Session teardown settles still-running turns by session status and that write races turn.completed; completedAt survives the
    // race.
    let resolved = resolve(json!({ "chatSessionStatus": "stopped", "latestTurn": turn("interrupted", DONE) }));
    assert_eq!(all(&resolved), ("completed", "idle", Some("finished")));
}

#[rt::test]
async fn race_fallback_1_does_not_fire_without_a_completed_at() {
    let resolved = resolve(json!({ "chatSessionStatus": "stopped", "latestTurn": turn("interrupted", None) }));
    assert_eq!(all(&resolved), ("unknown", "idle", None));
}

#[rt::test]
async fn race_fallback_2_a_live_ready_session_with_nothing_pending_is_finished() {
    // A turn that changed no files leaves no turn row to read.
    assert_eq!(all(&resolve(json!({ "chatSessionStatus": "ready" }))), ("completed", "idle", Some("finished")));
    assert_eq!(rung(json!({ "chatSessionStatus": "idle" })), "completed");
}

#[rt::test]
async fn an_empty_summary_resolves_to_nothing_rather_than_to_finished() {
    assert_eq!(all(&resolve(json!({}))), ("unknown", "idle", None));
}

#[rt::test]
async fn attention_pushes_follow_the_protocol_state_and_remain_silent_while_work_is_active() {
    for (summary, expected) in [
        (json!({ "hasPendingApprovals": true }), Some("needs-input")),
        (json!({ "hasPendingUserInput": true }), Some("needs-input")),
        (json!({ "latestTurn": settled() }), Some("finished")),
        (json!({ "chatSessionStatus": "error" }), Some("finished")),
        (json!({ "chatSessionStatus": "starting" }), None),
        (json!({ "chatSessionStatus": "running" }), None),
        (json!({ "backgroundLiveness": "working" }), None),
        (json!({ "backgroundLiveness": "monitoring" }), None),
        (json!({}), None),
    ] {
        assert_eq!(push(summary.clone()), expected, "{summary}");
    }
}

#[rt::test]
async fn a_plan_ready_thread_pushes_even_while_background_work_is_live() {
    // Only a `finished` push is suppressed by liveness; being asked to decide is not a claim that the thread is done.
    let summary = json!({
        "chatSessionStatus": "ready",
        "hasActionableProposedPlan": true,
        "backgroundLiveness": "working",
        "latestTurn": settled(),
    });
    assert_eq!(push(summary), Some("plan-ready"));
}

// goals §4.7: a goal the provider keeps working on by itself

fn goal(status: &str, continuing: bool) -> Value {
    json!({ "objective": "ship it", "status": status, "continuing": continuing })
}
fn continuing() -> Value {
    goal("active", true)
}

#[rt::test]
async fn a_continuing_goal_keeps_a_settled_turn_from_reading_as_finished() {
    // Codex starts the next turn itself while its goal is active: the settle between two of those turns is a pause, not the end of
    // the work.
    let summary = json!({ "chatSessionStatus": "ready", "latestTurn": settled(), "goal": continuing() });
    assert_eq!(all(&resolve(summary.clone())), ("goal-continuing", "working", None), "no finished stamp");
    assert_eq!(push(summary), None, "and no finished push");
}

#[rt::test]
async fn a_continuing_goal_also_covers_both_race_fallbacks() {
    // No turn row at all (a turn that changed nothing), and a torn-down turn that still carries its completion stamp.
    assert_eq!(rung(json!({ "chatSessionStatus": "ready", "goal": continuing() })), "goal-continuing");
    assert_eq!(
        rung(json!({ "chatSessionStatus": "ready", "latestTurn": turn("interrupted", DONE), "goal": continuing() })),
        "goal-continuing"
    );
}

#[rt::test]
async fn a_failed_turn_alone_does_not_end_a_continuing_goal_the_goals_own_status_does() {
    // Continuation is the provider's, at every turn's end (Codex fixtures README, observation 23). A provider that stops its goal
    // reports it in a goal update; until then the goal continues, and the failure surfaces the moment `continuing` ends.
    let failed = || turn("failed", DONE);
    assert_eq!(rung(json!({ "chatSessionStatus": "ready", "latestTurn": failed(), "goal": continuing() })), "goal-continuing");
    assert_eq!(rung(json!({ "chatSessionStatus": "ready", "latestTurn": failed(), "goal": goal("blocked", false) })), "error");
}

#[rt::test]
async fn an_errored_session_is_an_error_unless_the_host_says_the_goal_still_continues() {
    // Without a pending resume the host never reports an errored session's goal as continuing, so an error is an error: the goal
    // masks nothing.
    let not_continuing = || goal("active", false);
    assert_eq!(rung(json!({ "chatSessionStatus": "error", "goal": not_continuing() })), "error");
    assert_eq!(push(json!({ "chatSessionStatus": "error", "goal": not_continuing() })), Some("finished"));
    assert_eq!(rung(json!({ "chatSessionStatus": "error", "goal": null })), "error");
    // With one pending (goals §5.5: a goal turn killed by a restart, settled as an error while its session is being resumed), the
    // host's `continuing` is authoritative: no finished stamp, no push; the ladder re-derives nothing.
    let gap = resolve(json!({ "chatSessionStatus": "error", "latestTurn": turn("failed", DONE), "goal": continuing() }));
    assert_eq!(all(&gap), ("goal-continuing", "working", None));
    assert_eq!(push(json!({ "chatSessionStatus": "error", "goal": continuing() })), None);
}

#[rt::test]
async fn a_continuing_goal_never_outranks_the_user_or_a_running_turn() {
    // The agent blocked on the user outranks everything.
    assert_eq!(rung(json!({ "chatSessionStatus": "ready", "hasPendingApprovals": true, "goal": continuing() })), "approval");
    assert_eq!(rung(json!({ "chatSessionStatus": "ready", "hasPendingUserInput": true, "goal": continuing() })), "question");
    // A running turn is still named as one.
    assert_eq!(rung(json!({ "chatSessionStatus": "running", "latestTurn": turn("running", None), "goal": continuing() })), "running");
}

#[rt::test]
async fn a_continuing_goal_outranks_a_plan_prompt_and_lingering_liveness_the_thread_is_working() {
    assert_eq!(
        rung(json!({
            "chatSessionStatus": "ready",
            "hasActionableProposedPlan": true,
            "latestTurn": settled(),
            "goal": continuing(),
        })),
        "goal-continuing"
    );
    let monitoring = resolve(json!({
        "chatSessionStatus": "ready",
        "backgroundLiveness": "monitoring",
        "latestTurn": settled(),
        "goal": continuing(),
    }));
    assert_eq!(monitoring.rung.as_str(), "goal-continuing");
    assert_eq!(monitoring.state.as_str(), "working");
}

#[rt::test]
async fn a_goal_that_is_not_continuing_changes_nothing() {
    for goal in [Value::Null, goal("active", false), goal("paused", false)] {
        let resolved = resolve(json!({ "chatSessionStatus": "ready", "latestTurn": settled(), "goal": goal }));
        assert_eq!(resolved.rung.as_str(), "completed", "{goal}");
        assert_eq!(resolved.attention, Some(SessionAttention::Finished));
    }
}

#[rt::test]
async fn never_a_finished_push_while_background_liveness_is_non_null() {
    // The working/monitoring rungs already answer null, so the only way to reach "finished" with live work is the error rung, which
    // outranks liveness.
    assert_eq!(push(json!({ "chatSessionStatus": "error", "backgroundLiveness": "monitoring" })), None);
    assert_eq!(push(json!({ "chatSessionStatus": "error", "backgroundLiveness": "working" })), None);
    assert_eq!(push(json!({ "chatSessionStatus": "error" })), Some("finished"));
    // A question still pushes: the user is being asked something right now.
    assert_eq!(push(json!({ "hasPendingUserInput": true, "backgroundLiveness": "working" })), Some("needs-input"));
}
