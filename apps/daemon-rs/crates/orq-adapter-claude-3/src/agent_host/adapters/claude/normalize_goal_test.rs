//! Port of apps/daemon/src/agent-host/adapters/claude/normalize.goal.test.ts
//!
//! The Claude normaliser's goal surface (goals §6.1): never-streamed synthetic text renders at once (item 1), the `/goal` command's output (2),
//! Stop-hook feedback and the check-in (3), what the transcript said after a turn and on resume (4, 5), and `active_goal` (6).
//!
//! The frames are shaped like the CLI's own (Claude Code 2.1.280, goals §3.1); the conditions are invented.
use super::super::{ClaudeTurnStart, NormalizerOptions};
use super::*;
use crate::agent_host::adapters::claude::fixtures::{counting_ids, fixed_clock};
use orq_adapter_claude_2::agent_host::adapters::claude::goal::{parse_goal_status_row, transcript_goal_from_last_row};
use orq_agent_host_boxes_1::agent_host::adapter::Clock;
use orq_api_agent_chat_13::api_pkg::agent_chat::GoalUpdatedPayload;
use rt::date::Date;
use std::cell::Cell;
use std::rc::Rc;

const NOW: &str = "2026-09-24T10:00:00.000Z";

struct MovableClock(Cell<i64>);
impl MovableClock {
    fn advance(&self, ms: i64) {
        self.0.set(self.0.get() + ms);
    }
}
impl Clock for MovableClock {
    fn now(&self) -> Date {
        Date::from_ms(self.0.get())
    }
    fn now_iso(&self) -> String {
        rt::date::iso(self.0.get())
    }
}
fn movable_clock() -> Rc<MovableClock> {
    Rc::new(MovableClock(Cell::new(rt::date::parse_ms(NOW).unwrap())))
}

fn make_with(customise: impl FnOnce(&mut NormalizerOptions)) -> ClaudeNormalizer {
    let mut options = NormalizerOptions::new("t", fixed_clock(Some(NOW)), counting_ids());
    customise(&mut options);
    let normalizer = ClaudeNormalizer::new(options);
    // The first frame carrying a session id also announces the thread; spend that on bookkeeping so each test sees only its own frame's events.
    feed(&normalizer, json!({ "type": "keep_alive", "session_id": "s" }));
    normalizer
}
fn make(known_goal: Option<AgentGoal>) -> ClaudeNormalizer {
    make_with(|options| options.known_goal = known_goal)
}
fn make_in_turn(known_goal: Option<AgentGoal>) -> ClaudeNormalizer {
    let normalizer = make(known_goal);
    begin(&normalizer);
    normalizer
}
fn begin(normalizer: &ClaudeNormalizer) {
    normalizer.begin_turn(ClaudeTurnStart { turn_id: "turn-1".to_owned(), ..Default::default() });
}
fn feed(normalizer: &ClaudeNormalizer, frame: Value) -> Vec<RuntimeEvent> {
    normalizer.handle_message(&SDKMessage::new(frame))
}

thread_local! { static FRAME_SEQ: Cell<u32> = const { Cell::new(0) }; }
fn next_frame() -> u32 {
    FRAME_SEQ.set(FRAME_SEQ.get() + 1);
    FRAME_SEQ.get()
}

/// A never-streamed, CLI-synthesised assistant frame (`message.model: "<synthetic>"`).
fn synthetic(text: &str, extra: Value) -> Value {
    let seq = next_frame();
    let mut frame = json!({
        "type": "assistant",
        "message": {
            "id": format!("f764ad36-0000-4000-8000-{seq:012}"),
            "container": null,
            "model": "<synthetic>",
            "role": "assistant",
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "type": "message",
            "content": [{ "type": "text", "text": text }],
            "context_management": null
        },
        "parent_tool_use_id": null,
        "session_id": "s",
        "uuid": format!("4bdfff3e-0000-4000-8000-{seq:012}")
    });
    json::spread(frame.as_object_mut().unwrap(), &extra);
    frame
}

/// The `/goal` command's own output frame.
fn goal_output(text: &str, args: &str) -> Value {
    let extra = json!({
        "local_command_source": format!("<local-command-stdout>{text}</local-command-stdout>"),
        "local_command_run": { "command": "goal", "args": args }
    });
    synthetic(text, extra)
}

fn synthetic_user(content: &str) -> Value {
    json!({
        "type": "user",
        "message": { "role": "user", "content": content },
        "parent_tool_use_id": null,
        "session_id": "s",
        "uuid": format!("7a1c0000-0000-4000-8000-{:012}", next_frame()),
        "isSynthetic": true
    })
}

fn result() -> Value {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "duration_ms": 10,
        "duration_api_ms": 10,
        "num_turns": 0,
        "result": "",
        "stop_reason": null,
        "session_id": "s",
        "total_cost_usd": 0,
        "usage": { "input_tokens": 0, "output_tokens": 0 },
        "permission_denials": [],
        "uuid": "u-result"
    })
}

/// The `thread.goal.updated` payloads.
fn goals(events: &[RuntimeEvent]) -> Vec<GoalUpdatedPayload> {
    events.iter().filter_map(RuntimeEvent::as_thread_goal_updated).map(|event| event.payload.clone()).collect()
}
fn changes(events: &[RuntimeEvent]) -> Vec<AgentGoalChange> {
    goals(events).iter().map(|payload| payload.change).collect()
}

fn types(events: &[RuntimeEvent]) -> Vec<String> {
    let name = |event: &RuntimeEvent| {
        let kind = event.event_type();
        let suffix = match &event.body {
            RuntimeEventBody::ItemStarted(item) | RuntimeEventBody::ItemCompleted(item) => format!(":{}", item.item_type.as_str()),
            RuntimeEventBody::ContentDelta(delta) => format!(":{}", delta.stream_kind.as_str()),
            _ => String::new(),
        };
        format!("{}{suffix}", kind.as_str())
    };
    events.iter().map(name).collect()
}

fn row(attachment: Value) -> ClaudeGoalStatusRow {
    let mut all = json!({ "type": "goal_status" });
    json::spread(all.as_object_mut().unwrap(), &attachment);
    parse_goal_status_row(&json!({ "type": "attachment", "attachment": all })).expect("a goal_status row")
}
fn last(attachment: Option<Value>) -> ClaudeTranscriptGoal {
    transcript_goal_from_last_row(attachment.map(row).as_ref())
}

fn active(objective: &str) -> AgentGoal {
    AgentGoal { rounds: Some(0.0), ..AgentGoal::new(objective, AgentGoalStatus::Active) }
}
fn ship() -> AgentGoal {
    active("ship the release")
}
fn waiting() -> AgentGoal {
    AgentGoal { phase: Some("waiting-background".to_owned()), ..ship() }
}
fn updated(change: AgentGoalChange, goal: AgentGoal) -> GoalUpdatedPayload {
    GoalUpdatedPayload { goal: Some(goal), change, previous: None }
}
fn ended(change: AgentGoalChange, previous: AgentGoal) -> GoalUpdatedPayload {
    GoalUpdatedPayload { goal: None, change, previous: Some(previous) }
}
fn at_turn_end(turn_id: Option<&str>, background_live: bool) -> GoalTranscriptRead {
    GoalTranscriptRead { turn_id: turn_id.map(str::to_owned), background_live, at_turn_end: true, epoch: None }
}

const RENDERED: [&str; 3] = ["item.started:assistant_message", "content.delta:assistant_text", "item.completed:assistant_message"];

// --- never-streamed synthetic text renders at once (goals §6.1.1) ---

/// "completes a <synthetic> frame's text at the frame, not at the result"
#[test]
fn completes_a_synthetic_frames_text_at_the_frame() {
    let normalizer = make_in_turn(None);
    let text = "There's an issue with the selected model (x). It may not exist.";
    let at_frame = feed(&normalizer, synthetic(text, json!({})));
    assert_eq!(types(&at_frame), RENDERED);
    assert_eq!(at_frame[1].as_content_delta().unwrap().payload.delta, text);
    for event in &at_frame {
        assert_eq!(event.turn_id.as_deref(), Some("turn-1"));
    }
    let at_result = feed(&normalizer, result());
    let flushed = at_result.iter().filter(|event| event.as_content_delta().is_some() || event.as_item_completed().is_some());
    assert_eq!(flushed.count(), 0, "the result has nothing left to flush");
}

/// "opens a turn for a <synthetic> frame that arrives between turns, and still completes it at once"
#[test]
fn opens_a_turn_for_a_synthetic_frame_between_turns() {
    let extra = json!({ "local_command_run": { "command": "goal", "args": "clear" } });
    let events = types(&feed(&make(None), synthetic("Goal cleared: ship it", extra)));
    assert_eq!(events[..2], ["turn.started", "session.state.changed"]);
    assert_eq!(events[2..5], RENDERED);
}

/// "leaves an ordinary snapshot-only frame as it was: its text still waits for the result"
#[test]
fn an_ordinary_snapshot_only_frame_waits_for_the_result() {
    let normalizer = make_in_turn(None);
    let mut frame = synthetic("A real model's answer that never streamed.", json!({}));
    frame["message"]["model"] = json!("claude-opus-5");
    assert_eq!(types(&feed(&normalizer, frame)), ["item.started:assistant_message"]);
    let at_result = types(&feed(&normalizer, result()));
    assert!(at_result.iter().any(|name| name == "content.delta:assistant_text"), "the text lands at the result");
    assert!(at_result.iter().any(|name| name == "item.completed:assistant_message"), "and completes there");
}

// --- the /goal command's output (goals §6.1.2) ---

/// "a set emits `set` after the text, with the whole goal and the set time"
#[test]
fn a_set_emits_set_after_the_text() {
    let set_points = Rc::new(Cell::new(0));
    let counter = set_points.clone();
    let normalizer = make_with(|options| options.on_goal_set_point = Some(Rc::new(move || counter.set(counter.get() + 1))));
    begin(&normalizer);
    let events = feed(&normalizer, goal_output("Goal set: ship the release", "ship the release"));
    assert_eq!(types(&events)[..3], RENDERED);
    assert_eq!(types(&events)[3..], ["thread.goal.updated"]);
    let goal = AgentGoal { set_at: Some(NOW.to_owned()), ..ship() };
    assert_eq!(goals(&events), [updated(AgentGoalChange::Set, goal)]);
    assert_eq!(events[3].turn_id.as_deref(), Some("turn-1"));
    assert_eq!(set_points.get(), 1, "the transcript's set point is marked");
}

/// "a set over a different running goal is `replaced`; the same goal again is no change"
#[test]
fn a_set_over_a_different_running_goal_is_replaced() {
    let normalizer = make_in_turn(Some(ship()));
    assert_eq!(goals(&feed(&normalizer, goal_output("Goal set: ship the release", ""))), []);
    let replaced = goals(&feed(&normalizer, goal_output("Goal set: fix every flaky test", "")));
    assert_eq!(replaced[0].change, AgentGoalChange::Replaced);
    assert_eq!(replaced[0].goal.as_ref().unwrap().objective, "fix every flaky test");
}

/// "a bare /goal reports rounds and the last check as progress on the tracked goal"
#[test]
fn a_bare_goal_reports_progress_on_the_tracked_goal() {
    let normalizer = make_in_turn(Some(ship()));
    let still = feed(&normalizer, goal_output("Goal active: ship the release (not yet evaluated)", ""));
    assert_eq!(goals(&still), [], "nothing moved");
    let text = "Goal active: ship the release (2 turns)\nLast check: the changelog is missing";
    let goal = AgentGoal { rounds: Some(2.0), last_check: Some("the changelog is missing".to_owned()), ..ship() };
    assert_eq!(goals(&feed(&normalizer, goal_output(text, ""))), [updated(AgentGoalChange::Progress, goal)]);
}

/// "a bare /goal naming a goal nobody tracked is `restored`"
#[test]
fn a_bare_goal_naming_an_untracked_goal_is_restored() {
    let events = feed(&make_in_turn(None), goal_output("Goal active: ship the release (1 turn)", ""));
    assert_eq!(goals(&events), [updated(AgentGoalChange::Restored, AgentGoal { rounds: Some(1.0), ..ship() })]);
}

/// "a clear is `cleared` with the goal that ended; 'No goal set' clears only a tracked goal"
#[test]
fn a_clear_is_cleared_with_the_goal_that_ended() {
    let tracked = AgentGoal { rounds: Some(3.0), ..ship() };
    let normalizer = make_in_turn(Some(tracked.clone()));
    let events = feed(&normalizer, goal_output("Goal cleared: ship the release", "clear"));
    assert_eq!(goals(&events), [ended(AgentGoalChange::Cleared, tracked)]);
    assert_eq!(goals(&feed(&normalizer, goal_output("No goal set", "clear"))), []);
    assert_eq!(goals(&feed(&normalizer, goal_output("No goal set. Usage: `/goal <condition>`", ""))), []);

    let stale = feed(&make_in_turn(Some(ship())), goal_output("No goal set", ""));
    assert_eq!(goals(&stale), [ended(AgentGoalChange::Cleared, ship())]);
}

/// "the refusals change nothing, and their text still renders"
#[test]
fn the_refusals_change_nothing_and_still_render() {
    let normalizer = make_in_turn(Some(ship()));
    for text in [
        "Goal condition is limited to 4000 characters (got 4012)",
        "/goal can't run while hooks are restricted (disableAllHooks or allowManagedHooksOnly is set in settings or by policy).",
    ] {
        let events = feed(&normalizer, goal_output(text, "x"));
        assert_eq!(goals(&events), []);
        assert!(types(&events).iter().any(|name| name == "content.delta:assistant_text"), "the refusal renders: {text}");
    }
}

/// "another local command's output is never read as a goal"
#[test]
fn another_local_commands_output_is_never_a_goal() {
    let extra = json!({ "local_command_run": { "command": "context", "args": "" } });
    let events = feed(&make_in_turn(None), synthetic("Goal set: this is a /context printout", extra));
    assert_eq!(goals(&events), []);
}

/// "falls back to local_command_source when the content carries no text"
#[test]
fn falls_back_to_local_command_source() {
    let mut frame = goal_output("Goal set: ship the release", "");
    frame["message"]["content"] = json!([]);
    let set = goals(&feed(&make_in_turn(None), frame));
    assert_eq!(set[0].goal.as_ref().unwrap().objective, "ship the release");
}

// --- Stop-hook feedback and the check-in (goals §6.1.3) ---

/// "the tracked goal's feedback is `checked`, one round more, and never a user message"
#[test]
fn the_tracked_goals_feedback_is_checked() {
    let normalizer = make_in_turn(Some(AgentGoal { rounds: Some(1.0), ..waiting() }));
    let events = feed(&normalizer, synthetic_user("Stop hook feedback:\n[ship the release]: the changelog is still missing"));
    assert_eq!(types(&events), ["thread.goal.updated"], "nothing else: no row for the frame");
    let goal = AgentGoal { rounds: Some(2.0), last_check: Some("the changelog is still missing".to_owned()), ..ship() };
    assert_eq!(goals(&events), [updated(AgentGoalChange::Checked, goal)]);
    assert_eq!(events[0].turn_id.as_deref(), Some("turn-1"));
}

/// "another hook's feedback keeps today's behaviour: no goal change, no row"
#[test]
fn another_hooks_feedback_is_no_goal_change() {
    let events = feed(&make_in_turn(Some(ship())), synthetic_user("Stop hook feedback:\n[lint is clean]: 3 errors remain"));
    assert_eq!(events, []);
}

/// "feedback with no tracked goal changes nothing"
#[test]
fn feedback_with_no_tracked_goal_changes_nothing() {
    assert_eq!(feed(&make_in_turn(None), synthetic_user("Stop hook feedback:\n[ship the release]: no")), []);
}

/// "a check-in is `progress` waiting on background work, and never a user message"
#[test]
fn a_check_in_is_progress_waiting_on_background_work() {
    let text = "Goal check-in: «ship the release» is still active, and evaluation has been deferred for 31 min because background work is \
                still running:\n- b1 · shell · npm test\nCheck on their progress (e.g. read their output).";
    let events = feed(&make_in_turn(Some(ship())), synthetic_user(text));
    assert_eq!(types(&events), ["thread.goal.updated"]);
    assert_eq!(goals(&events), [updated(AgentGoalChange::Progress, waiting())]);
    // Consumed even with no goal tracked.
    assert_eq!(feed(&make_in_turn(None), synthetic_user("Goal check-in: «x» is still active.")), []);
}

/// "the re-prompt after a turn that ended early is progress WITHOUT the waiting phase"
#[test]
fn the_re_prompt_after_a_cut_turn_drops_the_waiting_phase() {
    let normalizer = make_in_turn(Some(waiting()));
    let text = "Goal check-in: «ship the release» is still active. The last turn ended before the goal could be evaluated: the API was \
                unavailable or the connection dropped. Continue toward the goal.";
    let events = feed(&normalizer, synthetic_user(text));
    assert_eq!(types(&events), ["thread.goal.updated"], "consumed, never a user message");
    assert_eq!(goals(&events), [updated(AgentGoalChange::Progress, ship())]);
    // Without a phase to drop, the same re-prompt is no news at all.
    let text = "Goal check-in: «ship the release» is still active. The last turn ended before the goal could be evaluated: x. Continue \
                toward the goal.";
    assert_eq!(feed(&normalizer, synthetic_user(text)), []);
}

// --- active_goal (goals §6.1.6) ---

fn active_goal(value: Value) -> Value {
    json!({ "type": "active_goal", "value": value, "uuid": "ag-1", "session_id": "s" })
}

/// "is recognised before the exhaustiveness switch, never a warning"
#[test]
fn active_goal_is_recognised_never_a_warning() {
    let value = json!({
        "condition": "ship the release",
        "iterations": 1,
        "set_at": 1_790_000_000_000_i64,
        "tokens_at_start": 10,
        "last_reason": "tests fail"
    });
    let events = feed(&make_in_turn(Some(ship())), active_goal(value));
    assert_eq!(events.iter().filter(|event| event.as_runtime_warning().is_some()).count(), 0);
    let goal = AgentGoal { rounds: Some(1.0), last_check: Some("tests fail".to_owned()), ..ship() };
    assert_eq!(goals(&events), [updated(AgentGoalChange::Checked, goal)]);
}

/// "a value that moves nothing but the counters is progress, or nothing at all"
#[test]
fn a_value_that_moves_nothing_is_nothing() {
    let normalizer = make_in_turn(Some(AgentGoal { rounds: Some(2.0), last_check: Some("x".to_owned()), ..ship() }));
    let value = json!({ "condition": "ship the release", "iterations": 2, "last_reason": "x" });
    assert_eq!(goals(&feed(&normalizer, active_goal(value))), []);
}

/// "a value naming an untracked goal is `restored`"
#[test]
fn a_value_naming_an_untracked_goal_is_restored() {
    let value = json!({ "condition": "ship the release", "iterations": 0, "set_at": 1_790_000_000_000_i64 });
    let restored = goals(&feed(&make_in_turn(None), active_goal(value)));
    assert_eq!(restored[0].change, AgentGoalChange::Restored);
    assert_eq!(restored[0].goal.as_ref().unwrap().set_at, Some(rt::date::iso(1_790_000_000_000)));
}

/// "null asks the session for the transcript check, and emits nothing itself"
#[test]
fn null_asks_for_the_transcript_check() {
    let checks = Rc::new(Cell::new(0));
    let counter = checks.clone();
    let normalizer = make_with(|options| {
        options.known_goal = Some(ship());
        options.on_goal_transcript_check = Some(Rc::new(move || counter.set(counter.get() + 1)));
    });
    begin(&normalizer);
    assert_eq!(feed(&normalizer, active_goal(Value::Null)), []);
    assert_eq!(checks.get(), 1);
}

/// "a malformed value is ignored, not warned about"
#[test]
fn a_malformed_value_is_ignored() {
    assert_eq!(feed(&make_in_turn(Some(ship())), active_goal(json!({ "condition": 42 }))), []);
}

// --- what the transcript said after a turn (goals §6.1.4) ---

/// "a met row is `achieved`, with the CLI's own totals on the goal that ended"
#[test]
fn a_met_row_is_achieved_with_the_clis_totals() {
    let normalizer = make(Some(AgentGoal { rounds: Some(2.0), last_check: Some("not yet".to_owned()), ..ship() }));
    let rows = [
        row(json!({ "met": false, "sentinel": true, "condition": "ship the release" })),
        row(json!({
            "met": true,
            "condition": "ship the release",
            "reason": "everything is green",
            "iterations": 3,
            "durationMs": 5_400_000,
            "tokens": 812_000
        })),
    ];
    let events = normalizer.apply_goal_transcript_rows(&rows, at_turn_end(Some("turn-7"), false));
    assert_eq!(types(&events), ["thread.goal.updated"]);
    let previous = AgentGoal {
        rounds: Some(3.0),
        last_check: Some("everything is green".to_owned()),
        tokens_used: Some(812_000.0),
        elapsed_ms: Some(5_400_000.0),
        ..AgentGoal::new("ship the release", AgentGoalStatus::Complete)
    };
    assert_eq!(goals(&events), [ended(AgentGoalChange::Achieved, previous)]);
    assert_eq!(events[0].turn_id.as_deref(), Some("turn-7"), "attributed to the turn that ended");
}

/// "a failed row is `failed`, with the evaluator's reason"
#[test]
fn a_failed_row_is_failed_with_the_reason() {
    let rows = [row(json!({
        "met": false,
        "failed": true,
        "condition": "ship the release",
        "reason": "there is no repo",
        "iterations": 1
    }))];
    let events = make(Some(ship())).apply_goal_transcript_rows(&rows, at_turn_end(None, false));
    let previous = AgentGoal {
        rounds: Some(1.0),
        last_check: Some("there is no repo".to_owned()),
        ..AgentGoal::new("ship the release", AgentGoalStatus::Failed)
    };
    assert_eq!(goals(&events), [ended(AgentGoalChange::Failed, previous)]);
}

/// "a clear by an unrecoverable error — a met sentinel — is `cleared`"
#[test]
fn a_met_sentinel_is_cleared() {
    let rows = [row(json!({ "met": true, "sentinel": true, "condition": "ship the release" }))];
    let events = make(Some(ship())).apply_goal_transcript_rows(&rows, at_turn_end(None, false));
    assert_eq!(goals(&events), [ended(AgentGoalChange::Cleared, ship())]);
}

/// "rows about another condition, and checks already seen on stdout, change nothing"
#[test]
fn rows_about_another_condition_change_nothing() {
    let rows = [
        row(json!({ "met": true, "condition": "an older goal", "iterations": 4 })),
        row(json!({ "met": false, "condition": "ship the release", "reason": "not yet" })),
        row(json!({ "met": false, "sentinel": true, "condition": "ship the release" })),
    ];
    assert_eq!(make(Some(ship())).apply_goal_transcript_rows(&rows, at_turn_end(None, false)), []);
}

/// "still unmet with background work live at turn end is `waiting-background`, and back when it is not"
#[test]
fn still_unmet_with_background_work_is_waiting_background() {
    let clock = movable_clock();
    let normalizer = make_with(|options| {
        options.clock = clock.clone();
        options.known_goal = Some(ship());
    });
    let first = normalizer.apply_goal_transcript_rows(&[], at_turn_end(Some("turn-1"), true));
    assert_eq!(goals(&first), [updated(AgentGoalChange::Progress, waiting())]);
    let again = normalizer.apply_goal_transcript_rows(&[], at_turn_end(Some("turn-2"), true));
    assert_eq!(again, [], "still waiting is no news");
    clock.advance(30_000);
    let resumed = normalizer.apply_goal_transcript_rows(&[], at_turn_end(Some("turn-3"), false));
    assert_eq!(goals(&resumed), [updated(AgentGoalChange::Progress, ship())]);
}

/// "an `active_goal: null` re-read applies ended rows but never touches the phase"
#[test]
fn a_re_read_never_touches_the_phase() {
    let read = GoalTranscriptRead { background_live: true, ..Default::default() };
    assert_eq!(make(Some(ship())).apply_goal_transcript_rows(&[], read), []);
}

/// "a read asked for before the same goal was set again is moot"
#[test]
fn a_read_asked_for_before_a_new_run_is_moot() {
    let normalizer = make_in_turn(Some(ship()));
    let asked_at = normalizer.goal_epoch();
    // `/goal ship the release` again while the read is in flight: a new run.
    feed(&normalizer, goal_output("Goal set: ship the release", ""));
    let rows = [row(json!({ "met": true, "condition": "ship the release", "iterations": 9 }))];
    let read = GoalTranscriptRead { epoch: Some(asked_at), ..at_turn_end(None, false) };
    let events = normalizer.apply_goal_transcript_rows(&rows, read);
    assert_eq!(events, [], "the previous run's verdict never ends the new run");
}

/// "with no goal tracked, nothing is read into it"
#[test]
fn with_no_goal_tracked_nothing_is_read_into_it() {
    let rows = [row(json!({ "met": true, "condition": "ship the release" }))];
    assert_eq!(make(None).apply_goal_transcript_rows(&rows, at_turn_end(None, true)), []);
}

// --- the restore rule on resume (goals §6.1.5) ---

/// "the same goal on both sides is no news"
#[test]
fn the_same_goal_on_both_sides_is_no_news() {
    let normalizer = make(Some(AgentGoal { rounds: Some(4.0), ..ship() }));
    let found = last(Some(json!({ "met": false, "condition": "ship the release", "reason": "x" })));
    assert_eq!(normalizer.reconcile_transcript_goal(&found, None), []);
}

/// "a different goal in the transcript replaces the fold's"
#[test]
fn a_different_goal_in_the_transcript_replaces_the_folds() {
    let found = last(Some(json!({ "met": false, "sentinel": true, "condition": "ship the release" })));
    let restored = goals(&make(Some(active("an older goal"))).reconcile_transcript_goal(&found, None));
    assert_eq!(restored[0].change, AgentGoalChange::Restored);
    assert_eq!(restored[0].goal.as_ref().unwrap().objective, "ship the release");
}

/// "the fold's goal that the transcript ended is `achieved`, `failed` or `cleared`"
#[test]
fn the_folds_goal_the_transcript_ended() {
    let cases = [
        (json!({ "met": true, "condition": "ship the release", "iterations": 2 }), AgentGoalChange::Achieved),
        (json!({ "met": false, "failed": true, "condition": "ship the release" }), AgentGoalChange::Failed),
        (json!({ "met": true, "sentinel": true, "condition": "ship the release" }), AgentGoalChange::Cleared),
    ];
    for (attachment, change) in cases {
        let events = make(Some(ship())).reconcile_transcript_goal(&last(Some(attachment)), None);
        assert_eq!(changes(&events), [change]);
    }
}

/// "the fold's goal with no goal_status at all is `cleared`; no goal on either side is nothing"
#[test]
fn the_folds_goal_with_no_goal_status_is_cleared() {
    let events = make(Some(ship())).reconcile_transcript_goal(&last(None), None);
    assert_eq!(goals(&events), [ended(AgentGoalChange::Cleared, ship())]);
    assert_eq!(make(None).reconcile_transcript_goal(&last(None), None), []);
    let finished = make(Some(AgentGoal { status: AgentGoalStatus::Complete, ..ship() }));
    assert_eq!(finished.reconcile_transcript_goal(&last(None), None), []);
}

/// "a session that ends flushes a throttled progress rather than dropping it"
#[test]
fn a_session_that_ends_flushes_a_throttled_progress() {
    let clock = movable_clock();
    let normalizer = make_with(|options| {
        options.clock = clock.clone();
        options.known_goal = Some(ship());
    });
    begin(&normalizer);
    assert_eq!(goals(&feed(&normalizer, goal_output("Goal active: ship the release (1 turn)", ""))).len(), 1);
    clock.advance(1_000);
    assert_eq!(goals(&feed(&normalizer, goal_output("Goal active: ship the release (2 turns)", ""))), []);
    let flushed = goals(&normalizer.goal_at_session_end());
    assert_eq!(flushed, [updated(AgentGoalChange::Progress, AgentGoal { rounds: Some(2.0), ..ship() })]);
    // No goal, or a finished one: nothing to settle.
    assert_eq!(make(None).goal_at_session_end(), []);
}

/// "a new process has nothing in the background: a stale waiting phase is dropped"
#[test]
fn a_stale_waiting_phase_is_dropped_on_resume() {
    let found = last(Some(json!({ "met": false, "sentinel": true, "condition": "ship the release" })));
    let events = make(Some(waiting())).reconcile_transcript_goal(&found, None);
    assert_eq!(goals(&events), [updated(AgentGoalChange::Progress, ship())]);
}
