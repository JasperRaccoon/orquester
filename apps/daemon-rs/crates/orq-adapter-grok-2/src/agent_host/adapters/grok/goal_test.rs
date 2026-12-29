//! Port of apps/daemon/src/agent-host/adapters/grok/goal.test.ts
//!
//! Grok goals: the private channel's `goal_updated` mirrored as `thread.goal.updated`, replayed goal rows held back, the one
//! comparison after a load, and the mapping of every status and `last_event`.
//!
//! Every frame is shaped on the real `goal_updated` rows of a goal session written by `grok 1.0.3` (fixtures README observation 57;
//! 1.0.34's live frames are fixture 30, observation 53): the field set and its order, the byte-identical duplicates, the counters that
//! move on every frame, the `verifying_completion` window in which the PREVIOUS verdict is still on the frame. The text is invented.
use super::*;
use orq_adapter_grok_1::agent_host::adapters::grok::goal::goal_command_from_reminder;
use orq_adapter_grok_1::agent_host::adapters::grok::plan::PlanPathHost;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentGoal, AgentGoalChange, AgentGoalStatus, GoalUpdatedPayload};
use serde_json::json;

const GOAL_ID: &str = "3f6b2c1e-8a4d-4f0b-9c2e-7d5a1b9e0c44";
const OTHER_GOAL_ID: &str = "9a1d7e55-2b3c-4d6e-8f70-1a2b3c4d5e6f";
const OBJECTIVE: &str = "Audit every request handler for cross-clinic data access and fix each hole you find. Use subagents.";
const OTHER_OBJECTIVE: &str = "Write the release notes for the audit fixes.";
const ROUND_ONE: &str = "Handlers inventoried in {SCRATCH}/request-audit.md; the patient and invoice routes now scope by clinic.";
const ROUND_TWO: &str = "The remaining write paths scope by clinic and the regression tests pass.";
const MINUTE: i64 = 60_000;

/// `{ ...base, ...overrides }`.
fn with(mut base: Value, overrides: Value) -> Value {
    json::spread(base.as_object_mut().unwrap(), &overrides);
    base
}

fn without(mut base: Value, key: &str) -> Value {
    json::delete(base.as_object_mut().unwrap(), key);
    base
}

/// One `goal_updated` body, in the real frame's field order.
fn frame(overrides: Value) -> Value {
    let base = json!({
        "sessionUpdate": "goal_updated",
        "goal_id": GOAL_ID,
        "objective": OBJECTIVE,
        "status": "active",
        "phase": "executing",
        "tokens_used": 0,
        "elapsed_ms": 0,
        "total_deliverables": 0,
        "completed_deliverables": 0,
        "total_worker_rounds": 0,
        "total_verify_rounds": 0,
        "token_baseline": 15509,
        "finished_subagent_tokens": 0,
        "last_event": "goal_created",
        "last_event_timestamp": "2026-09-24T09:00:00.622415836+00:00",
    });
    with(base, overrides)
}

/// A later event of the same goal: a new `last_event` stamped at `minute`.
fn at(minute: i64, overrides: Value) -> Value {
    let stamp = format!("2026-09-24T{:02}:{:02}:00.176452626+00:00", 9 + minute / 60, minute % 60);
    frame(with(json!({ "last_event_timestamp": stamp }), overrides))
}

struct Rig {
    normalizer: GrokNormalizer,
    clock: Rc<Cell<i64>>,
    envelopes: Cell<i64>,
}

fn rig(known_goal: Option<AgentGoal>) -> Rig {
    let clock = Rc::new(Cell::new(1_000_000));
    let n = Rc::new(Cell::new(0));
    let next = move || {
        n.set(n.get() + 1);
        n.get()
    };
    let (stamps, uuids, now) = (next.clone(), next, clock.clone());
    let deps = GrokNormalizerDeps {
        thread_id: "t1".to_owned(),
        stamp: Rc::new(move || GrokEventStamp { event_id: format!("e{}", stamps()), created_at: "2026-09-24T09:00:00.000Z".to_owned() }),
        uuid: Rc::new(move || format!("u{}", uuids())),
        active_turn_id: Rc::new(|| None),
        plan_host: PlanPathHost { platform: "linux".to_owned(), ..Default::default() },
        launch_nonce: "launch-1".to_owned(),
        known_goal,
        now: Some(Rc::new(move || now.get())),
        debug: None,
    };
    Rig { normalizer: GrokNormalizer::new(deps, "session-1"), clock, envelopes: Cell::new(0) }
}

impl Rig {
    fn advance(&self, ms: i64) {
        self.clock.set(self.clock.get() + ms);
    }

    fn envelope(&self, update: &Value, meta: Value) -> Value {
        let count = self.envelopes.get() + 1;
        self.envelopes.set(count);
        let base = json!({
            "eventId": format!("01a05780-1220-7ee0-863c-3eed47284f9e-{count}"),
            "agentTimestampMs": 1_790_240_400_000_i64 + count,
        });
        json!({ "sessionId": "01a05780-1220-7ee0-863c-3eed47284f9e", "update": update, "_meta": with(base, meta) })
    }

    /// A live frame, on the live channel.
    fn live(&self, update: &Value) -> Vec<RuntimeEvent> {
        self.normalizer.handle_xai_notification("_x.ai/session_notification", &self.envelope(update, json!({})))
    }

    /// A `session/load` replay frame.
    fn replay(&self, update: &Value) -> Vec<RuntimeEvent> {
        self.replay_on(update, "_x.ai/session/update")
    }

    fn replay_on(&self, update: &Value, method: &str) -> Vec<RuntimeEvent> {
        self.normalizer.handle_xai_notification(method, &self.envelope(update, json!({ "isReplay": true })))
    }

    fn reconcile(&self, opened: GrokSessionOpened) -> Vec<GoalUpdatedPayload> {
        goals(&self.normalizer.reconcile_goal(opened))
    }

    /// One live frame after the clock moved: its goal payloads.
    fn step(&self, advance_ms: i64, update: Value) -> Vec<GoalUpdatedPayload> {
        self.advance(advance_ms);
        let events = self.live(&update);
        assert!(events.iter().all(|event| event.as_runtime_warning().is_none()), "a goal frame is never a warning");
        goals(&events)
    }

    /// Feed frames live, advancing the clock before each, and collect the payloads.
    fn run<const N: usize>(&self, steps: [(i64, Value); N]) -> Vec<GoalUpdatedPayload> {
        steps.into_iter().flat_map(|(advance_ms, update)| self.step(advance_ms, update)).collect()
    }
}

/// Every `thread.goal.updated` payload a batch carries.
fn goals(events: &[RuntimeEvent]) -> Vec<GoalUpdatedPayload> {
    events.iter().filter_map(|event| event.as_thread_goal_updated()).map(|event| event.payload.clone()).collect()
}

fn goal(payload: &GoalUpdatedPayload) -> &AgentGoal {
    payload.goal.as_ref().expect("the payload carries a goal")
}

fn change_names(payloads: &[GoalUpdatedPayload]) -> Vec<&str> {
    payloads.iter().map(|payload| payload.change.as_str()).collect()
}

/// `[change, goal?.<field>]` of each payload.
fn rows<T>(payloads: &[GoalUpdatedPayload], field: impl Fn(&AgentGoal) -> T) -> Vec<(&str, Option<T>)> {
    payloads.iter().map(|payload| (payload.change.as_str(), payload.goal.as_ref().map(&field))).collect()
}

fn statuses(payloads: &[GoalUpdatedPayload]) -> Vec<(&str, &str)> {
    payloads.iter().map(|payload| (payload.change.as_str(), payload.goal.as_ref().map_or("", |goal| goal.status.as_str()))).collect()
}

fn objectives(payloads: &[GoalUpdatedPayload]) -> Vec<(&str, &str)> {
    payloads.iter().map(|payload| (payload.change.as_str(), payload.goal.as_ref().map_or("", |goal| goal.objective.as_str()))).collect()
}

fn phases(payloads: &[GoalUpdatedPayload]) -> Vec<(&str, &str)> {
    payloads.iter().map(|payload| (payload.change.as_str(), goal(payload).phase.as_deref().unwrap_or(""))).collect()
}

// --- recognised, never a warning, deduped ---

/// frames whose counters alone moved emit nothing
#[test]
fn frames_whose_counters_alone_moved_emit_nothing() {
    let r = rig(None);
    r.live(&frame(json!({})));
    // Tokens, time and the `live_*` block move on nearly every real frame; none of them is goal STATE. (`planning` is: see below.)
    assert_eq!(r.live(&frame(json!({ "tokens_used": 67845, "elapsed_ms": 222518 }))), []);
    let counters = json!({
        "tokens_used": 117745,
        "elapsed_ms": 412588,
        "finished_subagent_tokens": 50000,
        "live_subagent_tokens": 165352,
        "live_context_pct": 33,
        "live_turn_count": 1,
        "live_tool_call_count": 124,
    });
    assert_eq!(r.live(&frame(counters)), []);
}

/// a malformed goal_updated emits no goal row or warning
#[test]
fn a_malformed_goal_updated_emits_no_goal_row_or_warning() {
    let r = rig(None);
    for bad in [
        json!({ "sessionUpdate": "goal_updated" }),
        frame(json!({ "objective": "" })),
        frame(json!({ "objective": 42 })),
        frame(json!({ "status": 7 })),
    ] {
        assert_eq!(r.live(&bad), [], "{bad}");
    }
}

// --- the mapping ---

/// every Grok status maps onto the goal status set
#[test]
fn every_grok_status_maps_onto_the_goal_status_set() {
    let cases = [
        (Some(json!("active")), "active"),
        (Some(json!("complete")), "complete"),
        (Some(json!("paused")), "paused"),
        (Some(json!("user_paused")), "paused"),
        (Some(json!("back_off_paused")), "paused"),
        (Some(json!("no_progress_paused")), "paused"),
        (Some(json!("infra_paused")), "paused"),
        (Some(json!("interrupted")), "paused"),
        (Some(json!("blocked")), "blocked"),
        (Some(json!("budget_limited")), "budget-limited"),
        (Some(json!("failed")), "failed"),
        // Not a status: the goal's own stands.
        (Some(json!("reticulating")), "active"),
        (Some(json!("")), "active"),
        (None, "active"),
        (Some(Value::Null), "active"),
        (Some(json!(3)), "active"),
    ];
    for (raw, expected) in cases {
        let r = rig(None);
        r.live(&frame(json!({})));
        let update = at(1, json!({ "last_event": "worker_completed", "total_worker_rounds": 1 }));
        let update = match &raw {
            Some(raw) => with(update, json!({ "status": raw })),
            None => without(update, "status"),
        };
        let updates = r.step(MINUTE, update);
        assert_eq!(goal(&updates[0]).status.as_str(), expected, "{raw:?}");
    }
}

/// the frame maps field by field
#[test]
fn the_frame_maps_field_by_field() {
    let r = rig(None);
    let set = goals(&r.live(&frame(json!({ "tokens_used": 12, "elapsed_ms": 34 }))));
    let expected = json!({
        "goal": {
            "objective": OBJECTIVE,
            "status": "active",
            "goalId": GOAL_ID,
            "phase": "executing",
            "rounds": 0,
            "tokensUsed": 12,
            "elapsedMs": 34,
            // The creating event's own timestamp (nanoseconds cut to what an ISO string holds): the frames carry no `created_at`.
            "setAt": "2026-09-24T09:00:00.622Z",
        },
        "change": "set",
    });
    assert_eq!(json::to_value(&set[0]), expected);

    let overrides = json!({
        "last_event": "worker_completed",
        "last_event_detail": ROUND_ONE,
        "total_worker_rounds": 1,
        "tokens_used": 1951592,
        "elapsed_ms": 3253451,
        "token_budget": 5000000,
        "classifier_runs_attempted": 1,
        "classifier_max_runs": 6,
        "verifying_completion": true,
    });
    let progress = r.step(MINUTE, at(54, overrides));
    let expected = json!({
        "objective": OBJECTIVE,
        "status": "active",
        "goalId": GOAL_ID,
        "phase": "executing",
        "rounds": 1,
        "lastCheck": ROUND_ONE,
        "tokensUsed": 1951592,
        "tokenBudget": 5000000,
        "elapsedMs": 3253451,
        "setAt": "2026-09-24T09:00:00.622Z",
    });
    assert_eq!(json::to_value(goal(&progress[0])), expected);
}

/// a null token_budget is kept as 'no budget', and a malformed field is dropped, not guessed
#[test]
fn a_null_token_budget_is_no_budget_and_a_malformed_field_is_dropped() {
    let r = rig(None);
    let set = goals(&r.live(&frame(json!({
        "token_budget": null, "tokens_used": -5, "elapsed_ms": "soon", "phase": "", "last_event_timestamp": "whenever",
    }))));
    let goal = goal(&set[0]);
    assert_eq!(goal.token_budget, Some(None));
    assert_eq!(goal.tokens_used, None);
    assert_eq!(goal.elapsed_ms, None);
    assert_eq!(goal.phase, None);
    assert_eq!(goal.set_at, None);
}

/// a verification check reads the verdict — with its attempt when both counts are known — never the worker's summary
#[test]
fn a_verification_check_reads_the_verdict_never_the_workers_summary() {
    // On a verdict frame `last_event_detail` is still the WORKER's summary of its own round, not why the verifier said no.
    let cases = [
        (json!({ "classifier_runs_attempted": 1, "classifier_max_runs": 6 }), "Verification: not achieved (attempt 1 of 6)"),
        (json!({ "classifier_runs_attempted": 1 }), "Verification: not achieved"),
        (json!({ "classifier_max_runs": 6 }), "Verification: not achieved"),
        (json!({}), "Verification: not achieved"),
    ];
    for (counts, expected) in cases {
        let r = rig(None);
        r.live(&frame(json!({})));
        let verdict = json!({
            "last_event": "worker_completed",
            "total_worker_rounds": 1,
            "last_event_detail": ROUND_ONE,
            "last_classifier_verdict": "not_achieved",
            "last_classifier_details_path": "/scratch/goal-classifier-1.md",
        });
        let checked = goals(&r.live(&at(20, with(verdict, counts.clone()))));
        assert_eq!(checked[0].change, AgentGoalChange::Checked, "{counts}");
        assert_eq!(goal(&checked[0]).last_check.as_deref(), Some(expected), "{counts}");
    }
}

/// the frames that repeat a check's verdict keep it; the next round's summary replaces it
#[test]
fn frames_repeating_a_verdict_keep_it_and_the_next_round_replaces_it() {
    let r = rig(None);
    let round = json!({ "last_event": "worker_completed", "total_worker_rounds": 1, "last_event_detail": ROUND_ONE });
    let verdict = with(round.clone(), json!({
        "classifier_runs_attempted": 1,
        "classifier_max_runs": 6,
        "last_classifier_verdict": "not_achieved",
        "last_classifier_details_path": "/scratch/goal-classifier-1.md",
    }));
    let verifying = json!({ "classifier_runs_attempted": 1, "classifier_max_runs": 6, "verifying_completion": true });
    let next_round = json!({
        "total_worker_rounds": 2, "last_event_detail": ROUND_TWO, "classifier_runs_attempted": 2, "verifying_completion": true,
    });
    let per_frame = [
        (0, frame(json!({}))),
        (MINUTE, at(54, with(round, verifying))),
        (MINUTE, at(54, verdict.clone())),
        // The real CLI re-sends the verdict frame with its counters moved: the worker's summary is still on it, and it must not become
        // news again.
        (MINUTE, at(54, with(verdict.clone(), json!({ "tokens_used": 2435790, "elapsed_ms": 4402054 })))),
        (MINUTE, at(89, with(verdict, next_round))),
    ];
    let expected: [&[(&str, Option<&str>)]; 5] = [
        &[("set", None)],
        &[("progress", Some(ROUND_ONE))],
        &[("checked", Some("Verification: not achieved (attempt 1 of 6)"))],
        &[],
        &[("progress", Some(ROUND_TWO))],
    ];
    for ((advance, update), expected) in per_frame.into_iter().zip(expected) {
        let payloads = r.step(advance, update);
        let seen: Vec<_> = payloads.iter().map(|payload| (payload.change.as_str(), goal(payload).last_check.as_deref())).collect();
        assert_eq!(seen, expected);
    }
}

// --- the change, from `last_event` ---

/// every last_event maps onto its change
#[test]
fn every_last_event_maps_onto_its_change() {
    let r = rig(None);
    let changes = r.run([
        (0, frame(json!({}))),
        (MINUTE, at(10, json!({ "last_event": "goal_paused", "status": "user_paused" }))),
        (MINUTE, at(11, json!({ "last_event": "goal_resumed", "status": "active" }))),
        (MINUTE, at(12, json!({
            "last_event": "premature_stop_detected",
            "last_event_detail": "The worker stopped before running the verification plan.",
        }))),
        (MINUTE, at(13, json!({ "last_event": "budget_exceeded", "status": "budget_limited", "token_budget": 2000000 }))),
        (MINUTE, at(14, json!({ "last_event": "goal_resumed", "status": "active" }))),
        (MINUTE, at(15, json!({ "last_event": "goal_completed", "status": "complete", "phase": "idle" }))),
    ]);
    let expected = [
        ("set", "active"),
        ("paused", "paused"),
        ("resumed", "active"),
        ("checked", "active"),
        ("limited", "budget-limited"),
        ("resumed", "active"),
        ("achieved", "complete"),
    ];
    assert_eq!(statuses(&changes), expected);
    assert_eq!(goal(&changes[3]).last_check.as_deref(), Some("The worker stopped before running the verification plan."));
}

/// goal_created replaces an unfinished goal and sets over a finished one
#[test]
fn goal_created_replaces_an_unfinished_goal_and_sets_over_a_finished_one() {
    let r = rig(None);
    let other = json!({ "goal_id": OTHER_GOAL_ID, "objective": OTHER_OBJECTIVE });
    let done = with(other.clone(), json!({ "last_event": "goal_completed", "status": "complete", "phase": "idle" }));
    let changes = r.run([(0, frame(json!({}))), (MINUTE, at(10, other)), (MINUTE, at(20, done)), (MINUTE, at(30, json!({})))]);
    let expected = [("set", OBJECTIVE), ("replaced", OTHER_OBJECTIVE), ("achieved", OTHER_OBJECTIVE), ("set", OBJECTIVE)];
    assert_eq!(objectives(&changes), expected);
}

/// goal_cleared clears the goal, carrying it as it ended
#[test]
fn goal_cleared_clears_the_goal_carrying_it_as_it_ended() {
    let r = rig(None);
    let changes = r.run([
        (0, frame(json!({}))),
        (MINUTE, at(10, json!({ "last_event": "worker_completed", "total_worker_rounds": 1, "last_event_detail": ROUND_ONE }))),
        (MINUTE, at(11, json!({ "last_event": "goal_cleared", "total_worker_rounds": 1 }))),
    ]);
    let cleared = changes.last().unwrap();
    assert_eq!(cleared.change, AgentGoalChange::Cleared);
    assert_eq!(cleared.goal, None);
    let previous = cleared.previous.as_ref().unwrap();
    assert_eq!(previous.objective, OBJECTIVE);
    assert_eq!(previous.goal_id.as_deref(), Some(GOAL_ID));
    assert_eq!(previous.rounds, Some(1.0));
    // Nothing tracked any more: a repeat is not a second clear.
    r.advance(MINUTE);
    let repeat = at(11, json!({ "last_event": "goal_cleared", "total_worker_rounds": 1, "tokens_used": 9 }));
    assert_eq!(goals(&r.live(&repeat)), []);
}

/// 1.0.34's /goal clear — status cleared, goal_id and objective emptied, no last_event — clears the goal the thread shows
#[test]
fn a_1_0_34_goal_clear_clears_the_goal_the_thread_shows() {
    // Fixture 30 (observation 53), after the budget stopped the goal: the frame names no goal and no event, so it is read as the level
    // `goal_cleared` is. Read as an ordinary frame it had no usable objective and was dropped, and the thread kept showing the
    // budget-limited goal the user had cleared.
    let r = rig(None);
    let cleared_1034 = json!({
        "sessionUpdate": "goal_updated",
        "goal_id": "",
        "objective": "",
        "status": "cleared",
        "phase": "idle",
        "tokens_used": 0,
        "elapsed_ms": 0,
        "total_deliverables": 0,
        "completed_deliverables": 0,
        "total_worker_rounds": 0,
        "total_verify_rounds": 0,
        "token_baseline": 0,
        "finished_subagent_tokens": 0,
    });
    let exceeded = json!({
        "last_event": "budget_exceeded", "status": "budget_limited", "phase": "idle", "tokens_used": 48386, "token_budget": 20000,
    });
    let changes = r.run([(0, frame(json!({ "token_budget": 20000 }))), (MINUTE, at(2, exceeded)), (MINUTE, cleared_1034.clone())]);
    assert_eq!(statuses(&changes), [("set", "active"), ("limited", "budget-limited"), ("cleared", "")]);
    let previous = changes.last().unwrap().previous.clone().unwrap();
    assert_eq!(previous.objective, OBJECTIVE, "the goal as the thread showed it");
    assert_eq!(previous.status, AgentGoalStatus::BudgetLimited);
    assert_eq!(previous.goal_id.as_deref(), Some(GOAL_ID));
    // Nothing shown any more: the frame again is no second clear.
    r.advance(MINUTE);
    assert_eq!(goals(&r.live(&with(cleared_1034.clone(), json!({ "elapsed_ms": 1 })))), []);
    // A load that replays the same frame last clears the goal the thread still shows.
    let loaded = rig(Some(previous));
    loaded.replay(&frame(json!({})));
    loaded.replay(&cleared_1034);
    let updates = loaded.reconcile(GrokSessionOpened::Load);
    assert_eq!(rows(&updates, AgentGoal::clone), [("cleared", None)]);
}

/// a status change with no new event is named by the status it moved to
#[test]
fn a_status_change_with_no_new_event_is_named_by_its_status() {
    // The event list names no event for `blocked` or `failed`; the status alone is the news, and a status change is never a hidden
    // `progress` row.
    let r = rig(None);
    let changes = r.run([
        (0, frame(json!({}))),
        (MINUTE, at(10, json!({ "last_event": "worker_failed", "status": "blocked", "last_event_detail": "The deploy key is missing." }))),
        (MINUTE, at(11, json!({ "last_event": "worker_started", "status": "active" }))),
        (MINUTE, at(11, json!({ "last_event": "worker_started", "status": "budget_limited" }))),
        (MINUTE, at(12, json!({ "last_event": "worker_started", "status": "active" }))),
        (MINUTE, at(13, json!({
            "last_event": "planning_failed", "status": "failed", "last_event_detail": "No plan satisfies the objective.",
        }))),
    ]);
    let expected = [
        ("set", "active"),
        ("blocked", "blocked"),
        ("resumed", "active"),
        ("limited", "budget-limited"),
        ("resumed", "active"),
        ("failed", "failed"),
    ];
    assert_eq!(statuses(&changes), expected);
    assert_eq!(goal(&changes[1]).last_check.as_deref(), Some("The deploy key is missing."));
}

/// every other last_event is progress, emitted only when the goal state moved
#[test]
fn every_other_last_event_is_progress_only_when_the_state_moved() {
    for event in [
        "planning_completed",
        "planning_failed",
        "worker_started",
        "worker_completed",
        "worker_failed",
        "context_rotated",
        "something_new",
    ] {
        let r = rig(None);
        r.live(&frame(json!({})));
        r.advance(MINUTE);
        let moved = goals(&r.live(&at(10, json!({ "last_event": event, "phase": "verifying" }))));
        assert_eq!(change_names(&moved), ["progress"], "{event} with a new phase");
        r.advance(MINUTE);
        assert_eq!(goals(&r.live(&at(11, json!({ "last_event": event, "phase": "verifying" })))), [], "{event} with nothing new");
    }
}

/// progress is throttled to one per 30 s per thread; a status change never is
#[test]
fn progress_is_throttled_and_a_status_change_never_is() {
    let r = rig(None);
    let round_two = json!({ "last_event": "worker_completed", "total_worker_rounds": 2, "last_event_detail": ROUND_TWO });
    let steps = [
        (0, frame(json!({}))),
        (10_000, at(10, json!({ "last_event": "worker_completed", "total_worker_rounds": 1, "last_event_detail": ROUND_ONE }))),
        // Ten seconds later: throttled, and NOT recorded as shown.
        (10_000, at(11, round_two.clone())),
        // A counters-only frame after the window: the round-two state it still carries is finally shown.
        (30_000 - 9_000, at(11, with(round_two.clone(), json!({ "tokens_used": 5 })))),
        // Four seconds after that progress: a status change goes out at once.
        (4_000, at(12, with(round_two, json!({ "last_event": "goal_paused", "status": "user_paused" })))),
    ];
    // Per frame, so WHICH frame carried an update is part of the assertion.
    let expected: [&[(&str, Option<f64>)]; 5] =
        [&[("set", Some(0.0))], &[("progress", Some(1.0))], &[], &[("progress", Some(2.0))], &[("paused", Some(2.0))]];
    for ((advance, update), expected) in steps.into_iter().zip(expected) {
        assert_eq!(rounds(&r.step(advance, update)), expected);
    }
}

fn rounds(payloads: &[GoalUpdatedPayload]) -> Vec<(&str, Option<f64>)> {
    payloads.iter().map(|payload| (payload.change.as_str(), goal(payload).rounds)).collect()
}

// --- The planner: `planning: true` is the `planning` phase ---

/// `planning: true` is the planning phase: one hidden progress as the planner starts, one as it ends, none per frame
#[test]
fn planning_true_is_the_planning_phase() {
    // Both captures (1.0.3's goal sessions, observation 57; 1.0.34's fixture 30, observation 53): the planner runs under
    // `phase: "executing"` with a `planning: true` flag, which is ABSENT, never `false`, once it is done.
    let r = rig(None);
    let changes = r.run([
        (0, frame(json!({}))),
        (1, frame(json!({ "planning": true }))),
        (19, frame(json!({ "planning": true, "elapsed_ms": 19 }))),
        (4_000, frame(json!({
            "planning": true, "tokens_used": 5660, "elapsed_ms": 4019, "live_subagent_tokens": 5660, "live_turn_count": 1,
        }))),
        // The planner is done 10 s after it started, inside the progress throttle's window, and 1.0.34 then sends no goal frame at all
        // while the parent works the goal (fixture 30: lines 250 → 533). A throttled phase move would leave the chip reading "planning"
        // for the whole run.
        (6_000, frame(json!({ "tokens_used": 17771, "elapsed_ms": 10019 }))),
        // Counters alone, still inside the window: nothing.
        (1_000, frame(json!({ "tokens_used": 18000, "elapsed_ms": 11019 }))),
    ]);
    assert_eq!(phases(&changes), [("set", "executing"), ("progress", "planning"), ("progress", "executing")]);
}

/// a frame that is not running the goal keeps its own phase, whatever `planning` says
#[test]
fn a_frame_not_running_the_goal_keeps_its_own_phase() {
    // Not captured (every planning frame so far is `executing`) so the flag names the phase only where the goal runs: a stopped goal's
    // `idle` stands.
    let r = rig(None);
    let stopped = json!({ "status": "budget_limited", "phase": "idle", "last_event": "budget_exceeded", "planning": true });
    let changes = r.run([(0, frame(json!({ "planning": true }))), (MINUTE, at(5, stopped))]);
    assert_eq!(phases(&changes), [("set", "planning"), ("limited", "idle")]);
}

/// a second not_achieved verdict is a second check
#[test]
fn a_second_not_achieved_verdict_is_a_second_check() {
    let r = rig(None);
    let round = |rounds: i64, fields: Value| {
        with(json!({ "last_event": "worker_completed", "total_worker_rounds": rounds, "classifier_runs_attempted": rounds }), fields)
    };
    let verdict = |path: &str| json!({ "last_classifier_verdict": "not_achieved", "last_classifier_details_path": path });
    let changes = r.run([
        (0, frame(json!({}))),
        (MINUTE, at(10, round(1, json!({ "verifying_completion": true })))),
        (MINUTE, at(10, round(1, verdict("/s/c-1.md")))),
        (MINUTE, at(20, round(2, with(verdict("/s/c-1.md"), json!({ "verifying_completion": true }))))),
        (MINUTE, at(20, round(2, verdict("/s/c-2.md")))),
    ]);
    let seen: Vec<_> =
        changes.iter().map(|payload| (payload.change.as_str(), goal(payload).rounds, goal(payload).last_check.as_deref())).collect();
    let not_achieved = Some("Verification: not achieved");
    let expected = [
        ("set", Some(0.0), None),
        ("progress", Some(1.0), None),
        ("checked", Some(1.0), not_achieved),
        ("progress", Some(2.0), not_achieved),
        ("checked", Some(2.0), not_achieved),
    ];
    assert_eq!(seen, expected);
}

/// a verdict is keyed on its details file: a moved run count alone is not a second check
#[test]
fn a_verdict_is_keyed_on_its_details_file() {
    // `last_classifier_details_path` names the verifier's run (`…/goal-classifier-<id>-<n>.md`); `classifier_runs_attempted` moves when
    // the NEXT run starts, before that run has said anything.
    let r = rig(None);
    let verdict = |attempted: i64| {
        json!({
            "last_event": "worker_completed",
            "total_worker_rounds": 1,
            "last_classifier_verdict": "not_achieved",
            "last_classifier_details_path": "/s/goal-classifier-059a0802bf82-1.md",
            "classifier_runs_attempted": attempted,
        })
    };
    let changes = r.run([(0, frame(json!({}))), (MINUTE, at(10, verdict(1))), (MINUTE, at(10, verdict(2)))]);
    assert_eq!(change_names(&changes), ["set", "checked"]);
}

// --- Reviewer edges: dropped frames, objectives, the identical-frame drop ---

/// a dropped goal_created leaves no trace: the next valid one is still a set, not a restore
#[test]
fn a_dropped_goal_created_leaves_no_trace() {
    for dropped in [frame(json!({ "status": "reticulating" })), frame(json!({ "objective": "" }))] {
        let r = rig(None);
        assert_eq!(r.live(&dropped), [], "unusable: nothing tracked to borrow a status or objective from");
        let next = goals(&r.live(&frame(json!({ "tokens_used": 5 }))));
        assert_eq!(change_names(&next), ["set"], "its event was never recorded, so it is still new");
    }
}

/// a new objective under the same goal_id is a replacement, at once, not throttled progress
#[test]
fn a_new_objective_under_the_same_goal_id_is_a_replacement_at_once() {
    let r = rig(None);
    let round = json!({ "last_event": "worker_completed", "total_worker_rounds": 1, "last_event_detail": ROUND_ONE });
    let changes = r.run([
        (0, frame(json!({}))),
        (1_000, at(10, round.clone())),
        // One second after a progress row: inside the throttle window.
        (1_000, at(10, with(round, json!({ "objective": OTHER_OBJECTIVE })))),
    ]);
    assert_eq!(objectives(&changes), [("set", OBJECTIVE), ("progress", OBJECTIVE), ("replaced", OTHER_OBJECTIVE)]);
}

/// a named event carrying a new objective under the same goal_id is a replacement, not the event
#[test]
fn a_named_event_carrying_a_new_objective_is_a_replacement() {
    // The objective moving is the bigger news: whatever else the event says, the user now has a different goal.
    for (event, fields) in [
        ("goal_resumed", json!({ "status": "active" })),
        ("goal_paused", json!({ "status": "user_paused" })),
        ("premature_stop_detected", json!({ "last_event_detail": "The worker stopped early." })),
        ("budget_exceeded", json!({ "status": "budget_limited" })),
        ("goal_completed", json!({ "status": "complete", "phase": "idle" })),
        ("goal_created", json!({})),
    ] {
        let r = rig(None);
        let moved = with(json!({ "last_event": event, "objective": OTHER_OBJECTIVE }), fields);
        let changes = r.run([(0, frame(json!({}))), (MINUTE, at(10, moved))]);
        assert_eq!(objectives(&changes), [("set", OBJECTIVE), ("replaced", OTHER_OBJECTIVE)], "{event}");
    }
}

/// the identical-frame drop is observable: a repeat never delivers a throttled update, a moved counter does
#[test]
fn an_identical_repeat_never_delivers_a_throttled_update() {
    // Byte-identical repeats are dropped before they are read. The one place that shows: a throttled `progress` is not
    // shown by an identical repeat even once the window has passed, only by a frame that actually differs.
    let r = rig(None);
    let round_two = at(11, json!({ "last_event": "worker_completed", "total_worker_rounds": 2, "last_event_detail": ROUND_TWO }));
    let per_frame = [
        (0, frame(json!({}))),
        (1_000, at(10, json!({ "last_event": "worker_completed", "total_worker_rounds": 1, "last_event_detail": ROUND_ONE }))),
        (1_000, round_two.clone()),
        (30_000, round_two.clone()),
        (1_000, with(round_two, json!({ "tokens_used": 5 }))),
    ];
    let expected: [&[(&str, Option<f64>)]; 5] =
        [&[("set", Some(0.0))], &[("progress", Some(1.0))], &[], &[], &[("progress", Some(2.0))]];
    for ((advance, update), expected) in per_frame.into_iter().zip(expected) {
        assert_eq!(rounds(&r.step(advance, update)), expected);
    }
}

// --- replay, and the one comparison after the load ---

/// The goal the thread would show after the replayed round-one frame.
fn round_one_goal(status: AgentGoalStatus) -> AgentGoal {
    AgentGoal {
        goal_id: Some(GOAL_ID.to_owned()),
        phase: Some("executing".to_owned()),
        rounds: Some(1.0),
        last_check: Some(ROUND_ONE.to_owned()),
        ..AgentGoal::new(OBJECTIVE, status)
    }
}

fn cleared(previous: AgentGoal) -> GoalUpdatedPayload {
    GoalUpdatedPayload { goal: None, change: AgentGoalChange::Cleared, previous: Some(previous) }
}

const UNFINISHED: [AgentGoalStatus; 4] =
    [AgentGoalStatus::Active, AgentGoalStatus::Paused, AgentGoalStatus::Blocked, AgentGoalStatus::BudgetLimited];

fn round_one_frame() -> Value {
    at(54, json!({
        "last_event": "worker_completed", "total_worker_rounds": 1, "last_event_detail": ROUND_ONE, "verifying_completion": true,
    }))
}

fn replay_round_one(r: &Rig) -> Vec<RuntimeEvent> {
    let mut events = r.replay(&frame(json!({})));
    events.extend(r.replay(&frame(json!({ "planning": true, "tokens_used": 67845 }))));
    events.extend(r.replay(&round_one_frame()));
    events
}

/// replayed goal rows emit nothing as they arrive, on every method name
#[test]
fn replayed_goal_rows_emit_nothing_as_they_arrive() {
    for method in ["x.ai/session/update", "_x.ai/session/update", "x.ai/session_notification", "_x.ai/session_notification"] {
        let r = rig(None);
        assert_eq!(r.replay_on(&frame(json!({})), method), [], "{method}");
        let completed = at(20, json!({ "last_event": "goal_completed", "status": "complete", "phase": "idle" }));
        assert_eq!(r.replay_on(&completed, method), [], "{method}");
    }
}

/// after a load, a replayed goal the thread lacks is restored — once
#[test]
fn after_a_load_a_replayed_goal_the_thread_lacks_is_restored_once() {
    let r = rig(None);
    assert_eq!(replay_round_one(&r), []);
    let first = r.reconcile(GrokSessionOpened::Load);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].change, AgentGoalChange::Restored);
    assert_eq!(goal(&first[0]).rounds, Some(1.0));
    assert_eq!(goal(&first[0]).last_check.as_deref(), Some(ROUND_ONE));
    assert_eq!(r.normalizer.reconcile_goal(GrokSessionOpened::Load), [], "the comparison runs once");
}

/// after a load, the same goal with only its progress moved is a hidden progress row
#[test]
fn after_a_load_the_same_goal_with_progress_moved_is_a_progress_row() {
    let r = rig(Some(AgentGoal { rounds: Some(0.0), last_check: None, ..round_one_goal(AgentGoalStatus::Active) }));
    replay_round_one(&r);
    assert_eq!(rounds(&r.reconcile(GrokSessionOpened::Load)), [("progress", Some(1.0))]);
}

/// after a load, the same goal in another status is restored in that status
#[test]
fn after_a_load_the_same_goal_in_another_status_is_restored_in_it() {
    let r = rig(Some(round_one_goal(AgentGoalStatus::Active)));
    replay_round_one(&r);
    r.replay(&at(60, json!({
        "last_event": "goal_paused", "status": "user_paused", "total_worker_rounds": 1, "last_event_detail": ROUND_ONE,
    })));
    assert_eq!(statuses(&r.reconcile(GrokSessionOpened::Load)), [("restored", "paused")]);
}

/// after a load that replayed NO goal row, the goal the thread shows is left alone — absence is not a clear
#[test]
fn after_a_load_that_replayed_no_goal_row_the_goal_is_left_alone() {
    // 1.0.34 persisting `goal_updated` rows is unverified live, so a load with no goal row proves nothing, and a false `cleared`
    // would hide a paused or blocked goal after every restart.
    for status in UNFINISHED {
        let r = rig(Some(round_one_goal(status)));
        // Other replayed traffic is not goal evidence either.
        r.replay(&json!({ "sessionUpdate": "turn_completed", "prompt_id": "p1", "stop_reason": "end_turn" }));
        assert_eq!(r.normalizer.reconcile_goal(GrokSessionOpened::Load), [], "{status}");
    }
}

/// after a load that replayed no goal row, an old last_event or verdict still on the first live frame is not announced again
#[test]
fn a_sticky_event_is_not_announced_again_after_a_load_without_goal_rows() {
    let shown = round_one_goal(AgentGoalStatus::Active);
    let checked = AgentGoal { last_check: Some("Verification: not achieved".to_owned()), ..shown.clone() };
    let verdict = json!({
        "last_event": "worker_completed", "last_classifier_verdict": "not_achieved", "last_classifier_details_path": "/s/c-1.md",
    });
    for (known, repeated) in [
        (round_one_goal(AgentGoalStatus::Complete), json!({ "last_event": "goal_completed", "status": "complete" })),
        (shown.clone(), json!({ "last_event": "goal_created" })),
        (shown, json!({ "last_event": "premature_stop_detected" })),
        (checked, verdict),
    ] {
        let r = rig(Some(known));
        assert_eq!(r.normalizer.reconcile_goal(GrokSessionOpened::Load), []);
        let sticky = at(54, with(json!({ "total_worker_rounds": 1, "last_event_detail": ROUND_ONE, "tokens_used": 99 }), repeated));
        assert_eq!(r.live(&sticky), [], "{sticky}");
        // The next event is news as usual.
        let resumed = at(60, json!({ "last_event": "goal_resumed", "total_worker_rounds": 1 }));
        assert_eq!(change_names(&r.step(MINUTE, resumed)), ["resumed"]);
    }
}

/// after a load that replayed no goal row, a first live frame in another status is that change
#[test]
fn a_first_live_frame_in_another_status_is_that_change() {
    let r = rig(Some(round_one_goal(AgentGoalStatus::Active)));
    assert_eq!(r.normalizer.reconcile_goal(GrokSessionOpened::Load), []);
    let completed = json!({ "last_event": "goal_completed", "status": "complete", "phase": "idle", "total_worker_rounds": 2 });
    assert_eq!(change_names(&goals(&r.live(&at(90, completed)))), ["achieved"]);
}

/// after a load whose last goal row is goal_cleared, the goal is cleared
#[test]
fn after_a_load_whose_last_goal_row_is_goal_cleared_the_goal_is_cleared() {
    let r = rig(Some(round_one_goal(AgentGoalStatus::Active)));
    replay_round_one(&r);
    r.replay(&at(60, json!({ "last_event": "goal_cleared", "total_worker_rounds": 1 })));
    assert_eq!(rows(&r.reconcile(GrokSessionOpened::Load), AgentGoal::clone), [("cleared", None)]);
}

/// after a load, a goal that finished while the thread showed it running is achieved or failed
#[test]
fn after_a_load_a_goal_that_finished_meanwhile_is_achieved_or_failed() {
    for (status, change, event) in [("complete", "achieved", "goal_completed"), ("failed", "failed", "worker_failed")] {
        let r = rig(Some(round_one_goal(AgentGoalStatus::Active)));
        replay_round_one(&r);
        r.replay(&at(90, json!({ "last_event": event, "status": status, "phase": "idle", "total_worker_rounds": 2 })));
        assert_eq!(statuses(&r.reconcile(GrokSessionOpened::Load)), [(change, status)]);
    }
}

/// after a load, ANOTHER goal that finished means the one the thread shows is gone: cleared, nothing more
#[test]
fn after_a_load_another_goal_that_finished_clears_the_shown_one() {
    for status in ["complete", "failed"] {
        let r = rig(Some(round_one_goal(AgentGoalStatus::Active)));
        replay_round_one(&r);
        let other = json!({ "goal_id": OTHER_GOAL_ID, "objective": OTHER_OBJECTIVE, "last_event": "goal_created" });
        r.replay(&at(90, other.clone()));
        r.replay(&at(95, with(other, json!({ "last_event": "goal_completed", "status": status, "phase": "idle" }))));
        assert_eq!(r.reconcile(GrokSessionOpened::Load), [cleared(round_one_goal(AgentGoalStatus::Active))], "{status}");
    }
}

/// after a load, a new objective under the same goal_id is restored, not a hidden progress row
#[test]
fn after_a_load_a_new_objective_under_the_same_goal_id_is_restored() {
    let r = rig(Some(round_one_goal(AgentGoalStatus::Active)));
    replay_round_one(&r);
    r.replay(&at(60, json!({
        "last_event": "worker_completed", "total_worker_rounds": 1, "last_event_detail": ROUND_ONE, "objective": OTHER_OBJECTIVE,
    })));
    assert_eq!(objectives(&r.reconcile(GrokSessionOpened::Load)), [("restored", OTHER_OBJECTIVE)]);
}

/// after a load, a finished goal the thread never showed running emits nothing
#[test]
fn after_a_load_a_finished_goal_never_shown_running_emits_nothing() {
    for known_goal in [None, Some(round_one_goal(AgentGoalStatus::Complete))] {
        let r = rig(known_goal);
        replay_round_one(&r);
        r.replay(&at(90, json!({ "last_event": "goal_completed", "status": "complete", "phase": "idle", "total_worker_rounds": 2 })));
        assert_eq!(r.normalizer.reconcile_goal(GrokSessionOpened::Load), []);
    }
}

/// a finished goal the thread never showed stays out of the live stream too
#[test]
fn a_finished_goal_never_shown_stays_out_of_the_live_stream_too() {
    // The real CLI re-sends a completed goal's frame, counters moved, during LATER turns of the session. After a load that rightly kept it
    // out, that frame must not turn into a "Goal restored" row either.
    let r = rig(None);
    let completed = at(90, json!({ "last_event": "goal_completed", "status": "complete", "phase": "idle", "total_worker_rounds": 2 }));
    r.replay(&frame(json!({})));
    r.replay(&completed);
    assert_eq!(r.normalizer.reconcile_goal(GrokSessionOpened::Load), []);
    r.advance(MINUTE);
    assert_eq!(r.live(&with(completed, json!({ "tokens_used": 2817072 }))), []);
    // A goal created afterwards is news as usual.
    r.advance(MINUTE);
    let created = goals(&r.live(&at(120, json!({ "goal_id": OTHER_GOAL_ID, "objective": OTHER_OBJECTIVE }))));
    assert_eq!(change_names(&created), ["set"]);
}

/// after the comparison, live frames continue from the replayed state, not from scratch
#[test]
fn after_the_comparison_live_frames_continue_from_the_replayed_state() {
    let r = rig(Some(round_one_goal(AgentGoalStatus::Active)));
    replay_round_one(&r);
    assert_eq!(r.normalizer.reconcile_goal(GrokSessionOpened::Load), []);
    let last = round_one_frame();
    // The CLI repeating its current state live is not news…
    assert_eq!(r.live(&last), []);
    assert_eq!(r.live(&with(last.clone(), json!({ "tokens_used": 99 }))), []);
    // …and the verdict that lands next is the check it is.
    r.advance(MINUTE);
    let verdict = json!({ "last_classifier_verdict": "not_achieved", "last_classifier_details_path": "/s/c-1.md" });
    let checked = goals(&r.live(&with(without(last, "verifying_completion"), verdict)));
    assert_eq!(change_names(&checked), ["checked"]);
}

/// The thread's goal in its first round, in this phase.
fn running_goal(phase: &str) -> AgentGoal {
    AgentGoal {
        goal_id: Some(GOAL_ID.to_owned()),
        phase: Some(phase.to_owned()),
        rounds: Some(0.0),
        ..AgentGoal::new(OBJECTIVE, AgentGoalStatus::Active)
    }
}

/// a goal loaded while still planning is not set a second time by its next live frame
#[test]
fn a_goal_loaded_while_still_planning_is_not_set_a_second_time() {
    // The thread shows the planner running, as the previous host reported it.
    let r = rig(Some(running_goal("planning")));
    r.replay(&frame(json!({})));
    r.replay(&frame(json!({ "planning": true, "tokens_used": 67845 })));
    assert_eq!(r.normalizer.reconcile_goal(GrokSessionOpened::Load), []);
    // Its `last_event` is still the replayed `goal_created`: not a new event.
    let planning = frame(json!({ "planning": true, "tokens_used": 117745, "elapsed_ms": 412588 }));
    assert_eq!(r.live(&planning), [], "no second `Goal set`");
    // The planner done: the phase moves, a hidden progress, never a set.
    let done = goals(&r.live(&frame(json!({ "tokens_used": 117745, "elapsed_ms": 412609 }))));
    assert_eq!(phases(&done), [("progress", "executing")]);
}

/// a goal a host from before the planning phase showed as executing learns it at the load, as progress
#[test]
fn a_goal_shown_as_executing_learns_the_planning_phase_at_the_load() {
    let r = rig(Some(running_goal("executing")));
    r.replay(&frame(json!({})));
    r.replay(&frame(json!({ "planning": true, "tokens_used": 67845 })));
    assert_eq!(phases(&r.reconcile(GrokSessionOpened::Load)), [("progress", "planning")]);
    let planning = frame(json!({ "planning": true, "tokens_used": 117745, "elapsed_ms": 412588 }));
    assert_eq!(r.live(&planning), [], "no second `Goal set`");
}

/// a live frame during the load leaves the comparison nothing to add
#[test]
fn a_live_frame_during_the_load_leaves_the_comparison_nothing_to_add() {
    let r = rig(None);
    replay_round_one(&r);
    // Live, before the load completed: the thread learns the goal here…
    let live = goals(&r.live(&at(55, json!({
        "last_event": "worker_started", "total_worker_rounds": 1, "last_event_detail": ROUND_ONE, "verifying_completion": true,
    }))));
    assert_eq!(change_names(&live), ["restored"]);
    // …so the comparison has nothing left to report.
    assert_eq!(r.normalizer.reconcile_goal(GrokSessionOpened::Load), []);
}

/// a FRESH session (session/new) has no goal by definition: an unfinished goal the thread shows is cleared
#[test]
fn a_fresh_session_clears_an_unfinished_goal_the_thread_shows() {
    // Unlike a load, whose replay may simply not carry goal rows, a brand-new Grok session is known to have no goal, as the Claude
    // adapter treats a cursor-less new session.
    for status in UNFINISHED {
        let known = round_one_goal(status);
        let r = rig(Some(known.clone()));
        assert_eq!(r.reconcile(GrokSessionOpened::New), [cleared(known)], "{status}");
        assert_eq!(r.normalizer.reconcile_goal(GrokSessionOpened::New), [], "once");
    }
}

/// a fresh session with no goal, or a finished one, to show says nothing
#[test]
fn a_fresh_session_with_no_unfinished_goal_says_nothing() {
    for known_goal in [None, Some(round_one_goal(AgentGoalStatus::Complete)), Some(round_one_goal(AgentGoalStatus::Failed))] {
        let r = rig(known_goal);
        assert_eq!(r.normalizer.reconcile_goal(GrokSessionOpened::New), []);
    }
}

// --- the replayed goal user message ---

const REMINDER_TAIL: &str = "\n\nYou are working directly on this goal across multiple turns. Deliver\nEVERYTHING the user asked for yourself — no follow-up questions, no manual\nsteps left for the user.\n\nA structured plan for this goal is on disk — the source of truth for \"done\".\nRead it first and keep it open.\n\nPlan: /home/sessions/goal/plan.md\n\nStart now.\n</system-reminder>\n\n";

fn assert_command(message: &str, expected: Option<&str>) {
    assert_eq!(goal_command_from_reminder(message).as_deref(), expected, "{message}");
}

/// the goal <system-reminder> block reads as the /goal command that set it
#[test]
fn the_goal_system_reminder_reads_as_the_goal_command() {
    assert_command(
        &format!("<system-reminder>\nA goal has been set: {OBJECTIVE}{REMINDER_TAIL}"),
        Some(&format!("/goal {OBJECTIVE}")),
    );
    // An objective of several lines, even one with a blank line in it, is kept whole: the block's own next sentence is what ends it.
    assert_command(
        &format!("<system-reminder>\nA goal has been set: Fix the audit.\n\nThen ship it.{REMINDER_TAIL}"),
        Some("/goal Fix the audit.\n\nThen ship it."),
    );
    // Without that sentence, whichever comes FIRST ends it, a blank line or the closing tag, and never a blank line after the block has
    // closed.
    assert_command(
        "<system-reminder>\nA goal has been set: Fix the audit\n\nSomething else entirely.</system-reminder>",
        Some("/goal Fix the audit"),
    );
    assert_command("<system-reminder>\nA goal has been set: Fix the audit</system-reminder>", Some("/goal Fix the audit"));
    assert_command("<system-reminder>\nA goal has been set: Fix the audit</system-reminder>\n\n", Some("/goal Fix the audit"));
    assert_command("  \n<system-reminder>\nA goal has been set: x\n\nYou are working directly on this goal", Some("/goal x"));
    assert_command("<system-reminder>\nA goal has been set: \n\nYou are working directly on this goal", Some("/goal"));
}

/// text after the goal block stays, beneath the /goal line
#[test]
fn text_after_the_goal_block_stays_beneath_the_goal_line() {
    assert_command(
        &format!("<system-reminder>\nA goal has been set: {OBJECTIVE}{REMINDER_TAIL}Also keep the changelog current.\n"),
        Some(&format!("/goal {OBJECTIVE}\n\nAlso keep the changelog current.")),
    );
    assert_command(
        "<system-reminder>\nA goal has been set: Fix the audit</system-reminder>\n\nand then\n\nship it",
        Some("/goal Fix the audit\n\nand then\n\nship it"),
    );
}

/// only a LEADING block whose first line sets the goal is a goal block
#[test]
fn only_a_leading_block_whose_first_line_sets_the_goal_is_a_goal_block() {
    // Another reminder that merely quotes the phrase further down.
    assert_command(
        "<system-reminder>\nThe user switched models.\nEarlier: A goal has been set: Fix the audit\n</system-reminder>",
        None,
    );
    // The phrase after the block has closed.
    assert_command("<system-reminder>\nThe user switched models.\n</system-reminder>\nA goal has been set: Fix the audit", None);
    // A goal block that does not lead the message.
    assert_command(&format!("Before anything else:\n<system-reminder>\nA goal has been set: {OBJECTIVE}{REMINDER_TAIL}"), None);
}
