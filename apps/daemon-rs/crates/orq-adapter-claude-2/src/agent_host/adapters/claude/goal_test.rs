//! Port of apps/daemon/src/agent-host/adapters/claude/goal.test.ts
//!
//! The Claude `/goal` mirror's pure half (goals §3.1, §6.1): every text the CLI prints for `/goal`, the Stop-hook feedback and check-in
//! frames, `active_goal`, the transcript's `goal_status` rows with the CLI's own restore rule, and the tracker that decides what is worth an
//! update (§6).
//!
//! The texts are the CLI's own (Claude Code 2.1.280, read out of the installed binary for the goals spec); the conditions are invented.
use super::*;
use serde_json::json;

struct MovableClock(Cell<i64>);
impl MovableClock {
    fn new() -> Rc<Self> {
        Rc::new(Self(Cell::new(rt::date::parse_ms("2026-09-24T10:00:00.000Z").unwrap())))
    }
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

fn goal_status_row(attachment: Value) -> Value {
    let mut fields = serde_json::Map::from_iter([("type".to_owned(), json!("goal_status"))]);
    json::spread(&mut fields, &attachment);
    json!({
        "type": "attachment",
        "uuid": "63d6e40a-0000-4000-8000-000000000000",
        "parentUuid": "708e8045-0000-4000-8000-000000000000",
        "sessionId": "08f59265-0000-4000-8000-000000000000",
        "attachment": fields,
    })
}

// --- claude goal: the /goal command's own output (goals §6.1.2) ---

fn read(text: &str) -> ClaudeGoalCommandOutput {
    parse_goal_command_output(text, None)
}
fn set(objective: &str) -> ClaudeGoalCommandOutput {
    ClaudeGoalCommandOutput::Set { objective: objective.into() }
}
fn active_output(objective: &str, rounds: f64, last_check: Option<&str>) -> ClaudeGoalCommandOutput {
    ClaudeGoalCommandOutput::Active { objective: objective.into(), rounds, last_check: last_check.map(Into::into) }
}

/// reads a set
#[test]
fn reads_a_set() {
    assert_eq!(read("Goal set: ship the release with green tests"), set("ship the release with green tests"));
}

/// keeps a multi-line condition whole and ignores surrounding whitespace
#[test]
fn keeps_a_multi_line_condition_whole() {
    assert_eq!(read("  Goal set: line one\nline two \n"), set("line one\nline two"));
}

/// reads a bare /goal that has not been evaluated yet
#[test]
fn reads_a_bare_goal_not_evaluated_yet() {
    assert_eq!(read("Goal active: ship it (not yet evaluated)"), active_output("ship it", 0.0, None));
}

/// reads a bare /goal with rounds, singular and plural, and its last check
#[test]
fn reads_a_bare_goal_with_rounds_and_its_last_check() {
    assert_eq!(read("Goal active: ship it (1 turn)"), active_output("ship it", 1.0, None));
    assert_eq!(
        read("Goal active: ship it (3 turns)\nLast check: the e2e suite still fails"),
        active_output("ship it", 3.0, Some("the e2e suite still fails"))
    );
}

/// finds the status suffix behind a condition that has parentheses of its own
#[test]
fn finds_the_status_suffix_behind_parentheses() {
    assert_eq!(read("Goal active: fix (all of) the bugs (2 turns)"), active_output("fix (all of) the bugs", 2.0, None));
    // With the tracked objective the parse is anchored on it.
    let tricky = "stop at (1 turn) please";
    assert_eq!(parse_goal_command_output(&format!("Goal active: {tricky} (4 turns)"), Some(tricky)), active_output(tricky, 4.0, None));
}

/// reads a clear, and both spellings of 'no goal'
#[test]
fn reads_a_clear_and_both_spellings_of_no_goal() {
    assert_eq!(read("Goal cleared: ship it"), ClaudeGoalCommandOutput::Cleared { objective: "ship it".into() });
    assert_eq!(read("No goal set"), ClaudeGoalCommandOutput::None);
    assert_eq!(read("No goal set. Usage: `/goal <condition>`"), ClaudeGoalCommandOutput::None);
}

/// reads both refusals, and any other text, as no goal change
#[test]
fn reads_refusals_and_other_text_as_no_goal_change() {
    for text in [
        "Goal condition is limited to 4000 characters (got 4012)",
        "/goal can't run while hooks are restricted (disableAllHooks or allowManagedHooksOnly is set in settings or by policy).",
        "Total cost: $0.42",
        "Goal active: no status suffix here",
    ] {
        assert_eq!(read(text), ClaudeGoalCommandOutput::Other, "{text}");
    }
}

/// takes the text from the content, falling back to the tagged local_command_source
#[test]
fn takes_the_text_from_the_content_or_the_tagged_source() {
    let text = |content: Option<Value>, source: Option<Value>| local_command_output_text(content.as_ref(), source.as_ref());
    assert_eq!(text(Some(json!([{ "type": "text", "text": "Goal set: x" }])), None).as_deref(), Some("Goal set: x"));
    assert_eq!(
        text(Some(json!([])), Some(json!("<local-command-stdout>Goal set: x</local-command-stdout>"))).as_deref(),
        Some("Goal set: x")
    );
    assert_eq!(text(None, Some(json!("<local-command-stdout>No goal set</local-command-stdout>"))).as_deref(), Some("No goal set"));
    assert_eq!(text(Some(json!([])), None), None);
    assert_eq!(text(Some(json!("not blocks")), Some(json!(42))), None);
}

// --- claude goal: Stop-hook feedback and the check-in (goals §6.1.3) ---

fn reason(text: &str) -> Option<GoalStopHookFeedback> {
    Some(GoalStopHookFeedback { reason: text.into() })
}

/// matches the tracked goal's feedback and reads the evaluator's reason
#[test]
fn matches_the_tracked_goals_feedback() {
    assert_eq!(
        match_goal_stop_hook_feedback("Stop hook feedback:\n[ship the release]: the changelog is still missing", "ship the release"),
        reason("the changelog is still missing")
    );
}

/// does not claim another prompt hook's feedback
#[test]
fn does_not_claim_another_hooks_feedback() {
    assert_eq!(match_goal_stop_hook_feedback("Stop hook feedback:\n[lint is clean]: 3 errors", "ship it"), None);
    // A plain prefix is not a match either: only a CUT condition may be shorter.
    assert_eq!(match_goal_stop_hook_feedback("Stop hook feedback:\n[ship]: not yet", "ship it"), None);
}

/// matches a condition the CLI cut to 500 characters, marker and all
#[test]
fn matches_a_cut_condition() {
    let objective = format!("{} and then stop", "a".repeat(700));
    let cut = &objective[..500];
    let hidden = objective.len() - cut.len();
    assert_eq!(
        match_goal_stop_hook_feedback(&format!("Stop hook feedback:\n[{cut}… [+{hidden} chars]]: nothing is done yet"), &objective),
        reason("nothing is done yet")
    );
    // An older spelling that only cut, without a marker.
    assert_eq!(match_goal_stop_hook_feedback(&format!("Stop hook feedback:\n[{cut}]: still not"), &objective), reason("still not"));
}

/// finds the condition's end even when the condition itself contains ']: '
#[test]
fn finds_the_end_of_a_condition_with_the_separator_in_it() {
    assert_eq!(match_goal_stop_hook_feedback("Stop hook feedback:\n[a]: b]: the reason", "a]: b"), reason("the reason"));
}

/// ignores text that is not a Stop-hook feedback frame
#[test]
fn ignores_text_that_is_not_feedback() {
    for text in ["[ship it]: no", "Post hook feedback:\n[ship it]: no", "Stop hook feedback: ship it"] {
        assert_eq!(match_goal_stop_hook_feedback(text, "ship it"), None, "{text}");
    }
}

fn check_in(background_running: bool) -> Option<GoalCheckIn> {
    Some(GoalCheckIn { background_running })
}

/// reads the turn-end check-in and the idle one
#[test]
fn reads_the_turn_end_check_in_and_the_idle_one() {
    assert_eq!(
        parse_goal_check_in(
            "Goal check-in: «ship it» is still active, and evaluation has been deferred for 31 min because background work is still running:\n- b1 · shell · npm test\nCheck on their progress (e.g. read their output)."
        ),
        check_in(true)
    );
    assert_eq!(
        parse_goal_check_in(
            "Goal check-in: «ship it» is still active. Its evaluation was deferred for 12 min while background work ran, and that work is no longer running (it finished or was stopped without reporting back). Continue toward the goal."
        ),
        check_in(false)
    );
    assert_eq!(parse_goal_check_in("Goal set: x"), None);
}

/// reads the re-prompt after a turn that ended early as NOT waiting on background work
#[test]
fn reads_the_re_prompt_as_not_waiting() {
    // Claude Code 2.1.280 sends this after a turn an API error cut short: the goal was never evaluated, and nothing is running in the
    // background.
    assert_eq!(
        parse_goal_check_in(
            "Goal check-in: «ship it» is still active. The last turn ended before the goal could be evaluated: the API returned an unexpected response. Continue toward the goal."
        ),
        check_in(false)
    );
    // Only the turn-end deferral's own words mean background work: the idle cap's appended sentence changes nothing.
    assert_eq!(
        parse_goal_check_in(
            "Goal check-in: «ship it» is still active, and evaluation has been deferred for 64 min because background work is still running:\n- b1 · monitor · tail\nCheck on their progress. Claude Code won't wake this session for another check-in until the user sends a message, so say clearly where things stand."
        ),
        check_in(true)
    );
}

// --- claude goal: active_goal (goals §6.1.6) ---

fn ship_it(iterations: f64) -> ClaudeActiveGoal {
    ClaudeActiveGoal { condition: "ship it".into(), iterations, set_at: None, last_reason: None }
}

/// reads a value field-wise
#[test]
fn reads_an_active_goal_field_wise() {
    let value = json!({
        "condition": "ship it",
        "iterations": 2,
        "set_at": rt::date::parse_ms("2026-09-24T09:00:00.000Z"),
        "tokens_at_start": 1200,
        "last_reason": "tests fail",
    });
    let expected =
        ClaudeActiveGoal { set_at: Some("2026-09-24T09:00:00.000Z".into()), last_reason: Some("tests fail".into()), ..ship_it(2.0) };
    assert_eq!(parse_active_goal_value(Some(&value)), Some(Some(expected)));
    assert_eq!(parse_active_goal_value(Some(&json!({ "condition": "ship it", "iterations": 0 }))), Some(Some(ship_it(0.0))));
}

/// drops a set_at outside the Date range instead of throwing
#[test]
fn drops_a_set_at_outside_the_date_range() {
    // `new Date(ms).toISOString()` throws a RangeError past 8.64e15 ms. TS's `Number.NaN` is `null` in JSON.
    let bad = [json!(9e15), json!(8.64e15 + 1.0), json!(num::MAX_SAFE_INTEGER), json!(-1), json!(0), Value::Null];
    for set_at in bad {
        let value = json!({ "condition": "ship it", "iterations": 1, "set_at": set_at });
        assert_eq!(parse_active_goal_value(Some(&value)), Some(Some(ship_it(1.0))), "{set_at}");
    }
    let last = parse_active_goal_value(Some(&json!({ "condition": "ship it", "iterations": 1, "set_at": 8.64e15 }))).flatten().unwrap();
    assert_eq!(last.set_at.as_deref(), Some("+275760-09-13T00:00:00.000Z"), "the last representable instant is still a time");
}

/// reads null (and a missing value) as 'no goal', and a malformed one as nothing
#[test]
fn reads_null_as_no_goal_and_a_malformed_value_as_nothing() {
    assert_eq!(parse_active_goal_value(Some(&Value::Null)), Some(None));
    assert_eq!(parse_active_goal_value(None), Some(None));
    for value in [
        json!({ "condition": "", "iterations": 1 }),
        json!({ "condition": "x", "iterations": -1 }),
        json!({ "condition": 7, "iterations": 1 }),
        json!("ship it"),
    ] {
        assert_eq!(parse_active_goal_value(Some(&value)), None, "{value}");
    }
}

// --- claude goal: goal_status rows and the restore rule (goals §3.1, §6.1.4-5) ---

fn row(attachment: Value) -> Option<ClaudeGoalStatusRow> {
    parse_goal_status_row(&goal_status_row(attachment))
}
fn status_of(condition: &str) -> ClaudeGoalStatusRow {
    ClaudeGoalStatusRow { condition: condition.into(), ..Default::default() }
}

/// reads the set sentinel, a check, a met, an impossible and a clear
#[test]
fn reads_every_goal_status_row() {
    let base = status_of("ship it");
    assert_eq!(
        row(json!({ "met": false, "sentinel": true, "condition": "ship it" })),
        Some(ClaudeGoalStatusRow { sentinel: true, ..base.clone() })
    );
    assert_eq!(
        row(json!({ "met": false, "condition": "ship it", "reason": "not yet" })),
        Some(ClaudeGoalStatusRow { reason: Some("not yet".into()), ..base.clone() })
    );
    assert_eq!(
        row(json!({
            "met": true, "condition": "ship it", "reason": "all green", "iterations": 3, "durationMs": 5_400_000, "tokens": 812_000
        })),
        Some(ClaudeGoalStatusRow {
            met: true,
            reason: Some("all green".into()),
            iterations: Some(3.0),
            duration_ms: Some(5_400_000.0),
            tokens: Some(812_000.0),
            ..base.clone()
        })
    );
    assert_eq!(
        row(json!({ "met": false, "failed": true, "condition": "ship it", "reason": "no repo", "iterations": 1 })),
        Some(ClaudeGoalStatusRow { failed: true, reason: Some("no repo".into()), iterations: Some(1.0), ..base.clone() })
    );
    assert_eq!(
        row(json!({ "met": true, "sentinel": true, "condition": "ship it" })),
        Some(ClaudeGoalStatusRow { met: true, sentinel: true, ..base })
    );
}

/// ignores every other row and drops malformed numbers
#[test]
fn ignores_every_other_row_and_drops_malformed_numbers() {
    for other in [
        json!({ "type": "attachment", "attachment": { "type": "date" } }),
        json!({ "type": "user", "attachment": { "type": "goal_status" } }),
        Value::Null,
        json!("goal_status"),
    ] {
        assert_eq!(parse_goal_status_row(&other), None, "{other}");
    }
    assert_eq!(
        row(json!({ "met": true, "condition": "x", "iterations": -2, "tokens": "9" })),
        Some(ClaudeGoalStatusRow { met: true, ..status_of("x") })
    );
}

/// applies restoreGoalFromTranscript's rule: the LAST row decides
#[test]
fn the_last_row_decides() {
    let restored = |attachment: Value| transcript_goal_from_last_row(row(attachment).as_ref());
    let running = ClaudeTranscriptGoal::Active { objective: "a".into() };
    assert_eq!(transcript_goal_from_last_row(None), ClaudeTranscriptGoal::None);
    assert_eq!(restored(json!({ "met": false, "sentinel": true, "condition": "a" })), running);
    assert_eq!(restored(json!({ "met": false, "condition": "a", "reason": "r" })), running);
    for ending in [
        json!({ "met": true, "condition": "a", "iterations": 2 }),
        json!({ "met": false, "failed": true, "condition": "a" }),
        json!({ "met": true, "sentinel": true, "condition": "a" }),
    ] {
        let row = row(ending.clone()).unwrap();
        assert_eq!(restored(ending), ClaudeTranscriptGoal::Ended { row });
    }
    assert_eq!(restored(json!({ "met": false, "condition": "" })), ClaudeTranscriptGoal::None);
}

// --- claude goal: the tracker (goals §6 preamble) ---

fn active() -> AgentGoal {
    AgentGoal { rounds: Some(0.0), ..AgentGoal::new("ship it", AgentGoalStatus::Active) }
}
fn rounds(rounds: f64) -> AgentGoal {
    AgentGoal { rounds: Some(rounds), ..active() }
}
fn progress(tracker: &ClaudeGoalTracker, next: AgentGoal) -> ClaudeGoalDecision {
    tracker.apply(AgentGoalChange::Progress, Some(next), None, false)
}
fn emitted(decision: ClaudeGoalDecision) -> bool {
    matches!(decision, ClaudeGoalDecision::Emit { .. })
}
fn deferred(decision: ClaudeGoalDecision) -> bool {
    matches!(decision, ClaudeGoalDecision::Deferred { .. })
}

/// drops a seeded goal's updatedAt: the fold's stamp is not provider state
#[test]
fn drops_a_seeded_goals_updated_at() {
    let known = json!({ "objective": "ship it", "status": "active", "rounds": 0, "updatedAt": "2026-09-24T00:00:00.000Z" });
    let known: AgentGoal = json::from_value(known).unwrap();
    let tracker = ClaudeGoalTracker::new(ClaudeGoalTrackerOptions { clock: MovableClock::new(), known_goal: Some(known) });
    assert_eq!(progress(&tracker, active()), ClaudeGoalDecision::Unchanged);
}

/// never throttles anything but progress, and a real change supersedes a deferred one
#[test]
fn never_throttles_anything_but_progress() {
    let clock = MovableClock::new();
    let tracker = ClaudeGoalTracker::new(ClaudeGoalTrackerOptions { clock: clock.clone(), known_goal: Some(active()) });
    assert!(emitted(progress(&tracker, AgentGoal { phase: Some("waiting-background".into()), ..active() })));
    clock.advance(1_000);
    assert!(deferred(progress(&tracker, rounds(5.0))));
    clock.advance(1_000);
    let checked = AgentGoal { last_check: Some("not yet".into()), ..rounds(6.0) };
    assert_eq!(
        tracker.apply(AgentGoalChange::Checked, Some(checked.clone()), None, false),
        ClaudeGoalDecision::Emit { payload: GoalUpdatedPayload { goal: Some(checked), change: AgentGoalChange::Checked, previous: None } }
    );
    assert_eq!(tracker.flush_progress(), ClaudeGoalDecision::Unchanged);
}

/// a progress back to the emitted state cancels the deferred one
#[test]
fn a_progress_back_to_the_emitted_state_cancels_the_deferred_one() {
    let tracker = ClaudeGoalTracker::new(ClaudeGoalTrackerOptions { clock: MovableClock::new(), known_goal: Some(active()) });
    assert!(emitted(progress(&tracker, rounds(1.0))));
    assert!(deferred(progress(&tracker, rounds(2.0))));
    assert_eq!(progress(&tracker, rounds(1.0)), ClaudeGoalDecision::Unchanged);
    assert_eq!(tracker.flush_progress(), ClaudeGoalDecision::Unchanged);
}

// --- Not in goal.test.ts: the edges of the same functions, their answers read off the TS module ---

/// A prefix with nothing behind it, a word that only starts like one, and a status suffix with an odd count.
#[test]
fn reads_the_edges_of_the_commands_output() {
    for text in
        ["Goal set:   ", "Goal cleared: \n", "No goal settled", "Goal active:  (1 turn)", "Goal active: a (1 turn)\nLast check:  \n"]
    {
        assert_eq!(read(text), ClaudeGoalCommandOutput::Other, "{text}");
    }
    assert_eq!(read("Goal active: ship (1 turn) (2 turns)"), active_output("ship (1 turn)", 2.0, None));
    // More turns than a number holds reads as none.
    assert_eq!(read(&format!("Goal active: a ({} turns)", "9".repeat(400))), active_output("a", 0.0, None));
}

/// Text blocks are joined and blank ones fall back to the source, whose tags are matched by name.
#[test]
fn joins_text_blocks_and_strips_only_matching_tags() {
    let blocks = json!([{ "type": "text", "text": " a" }, { "type": "image" }, null, { "type": "text", "text": "b " }]);
    assert_eq!(local_command_output_text(Some(&blocks), None).as_deref(), Some("ab"));
    let source = json!("<local-command-stderr>e</local-command-stderr>x<local-command-stdout>a</local-command-stderr>");
    let blank = json!([{ "type": "text", "text": "  " }]);
    assert_eq!(local_command_output_text(Some(&blank), Some(&source)).as_deref(), Some("ex<local-command-stdout>a</local-command-stderr>"));
    assert_eq!(local_command_output_text(None, Some(&json!("   "))), None);
}

/// The cut is counted in UTF-16 units, and a marker on a whole condition is no cut.
#[test]
fn counts_the_cut_in_utf16_units() {
    let feedback =
        |quoted: &str, objective: &str| match_goal_stop_hook_feedback(&format!("Stop hook feedback:\n[{quoted}]:  r "), objective);
    let wide = "😀".repeat(249);
    let objective = format!("{wide}abc");
    assert_eq!(feedback(&format!("{wide}a"), &objective), reason("r"), "499 units");
    assert_eq!(feedback(&wide, &objective), None, "498 units");
    assert_eq!(feedback("ship...", "ship it"), reason("r"));
    assert_eq!(feedback("ship it…", "ship it"), None);
    assert_eq!(feedback("…", "ship it"), None);
    assert_eq!(feedback("", ""), None);
}

fn whole_goal() -> AgentGoal {
    AgentGoal {
        goal_id: Some("g".into()),
        phase: Some("waiting-background".into()),
        rounds: Some(2.0),
        last_check: Some("no".into()),
        tokens_used: Some(5.0),
        token_budget: Some(None),
        elapsed_ms: Some(7.0),
        set_at: Some("t".into()),
        ..AgentGoal::new("o", AgentGoalStatus::Active)
    }
}

/// `undefined` keeps a field, `null` and `""` drop it, and every other field stays.
#[test]
fn revises_only_what_the_patch_names() {
    let goal = whole_goal();
    assert_eq!(revise_goal(&goal, GoalRevision::default()), goal);
    let dropped = GoalRevision { last_check: Some(None), phase: Some(Some(String::new())), ..Default::default() };
    assert_eq!(revise_goal(&goal, dropped), AgentGoal { last_check: None, phase: None, ..goal.clone() });
    let replaced = GoalRevision {
        status: Some(AgentGoalStatus::Complete),
        rounds: Some(0.0),
        last_check: Some(Some("y".into())),
        phase: Some(Some("z".into())),
    };
    assert_eq!(
        revise_goal(&goal, replaced),
        AgentGoal { status: AgentGoalStatus::Complete, rounds: Some(0.0), last_check: Some("y".into()), phase: Some("z".into()), ..goal }
    );
}

/// A met goal never keeps an older "not met"; an impossible one keeps it when the row says nothing; a clear takes nothing from the row.
#[test]
fn an_ended_goal_takes_the_rows_totals_and_verdict() {
    let goal = whole_goal();
    let ended = |ending, row: Option<&ClaudeGoalStatusRow>| ended_goal(&goal, ending, row);
    let silent = status_of("o");
    let over = AgentGoal { phase: None, ..goal.clone() };
    let met = AgentGoal { status: AgentGoalStatus::Complete, last_check: None, ..over.clone() };
    assert_eq!(ended(AgentGoalChange::Achieved, Some(&silent)), met);
    let told = ClaudeGoalStatusRow {
        reason: Some("met".into()),
        iterations: Some(3.0),
        duration_ms: Some(9.0),
        tokens: Some(11.0),
        ..silent.clone()
    };
    assert_eq!(
        ended(AgentGoalChange::Achieved, Some(&told)),
        AgentGoal { rounds: Some(3.0), last_check: Some("met".into()), tokens_used: Some(11.0), elapsed_ms: Some(9.0), ..met }
    );
    assert_eq!(ended(AgentGoalChange::Failed, Some(&silent)), AgentGoal { status: AgentGoalStatus::Failed, ..over.clone() });
    assert_eq!(ended(AgentGoalChange::Cleared, Some(&told)), over);
    assert_eq!(ended(AgentGoalChange::Achieved, None), over);
}

/// What a row that ends a goal means: failed first, then a `met` sentinel is a clear.
#[test]
fn names_what_a_row_ends() {
    let row = ClaudeGoalStatusRow { met: true, ..status_of("o") };
    assert_eq!(goal_ending_of(&row), Some(AgentGoalChange::Achieved));
    assert_eq!(goal_ending_of(&ClaudeGoalStatusRow { sentinel: true, ..row.clone() }), Some(AgentGoalChange::Cleared));
    assert_eq!(goal_ending_of(&ClaudeGoalStatusRow { failed: true, ..row }), Some(AgentGoalChange::Failed));
    assert_eq!(goal_ending_of(&status_of("o")), None);
}

/// A deferred progress is due 30 s after the last one and is sent once; an immediate one and an ending never wait.
#[test]
fn flushes_a_deferred_progress_once_and_never_holds_an_immediate_one() {
    let clock = MovableClock::new();
    let tracker = ClaudeGoalTracker::new(ClaudeGoalTrackerOptions { clock: clock.clone(), known_goal: Some(active()) });
    assert!(emitted(progress(&tracker, rounds(1.0))));
    clock.advance(1_000);
    let due_at_ms = clock.0.get() + 29_000;
    assert_eq!(progress(&tracker, rounds(2.0)), ClaudeGoalDecision::Deferred { due_at_ms });
    assert_eq!((tracker.goal(), tracker.last_emitted()), (Some(rounds(2.0)), Some(rounds(1.0))));
    assert_eq!(tracker.pending_progress_due_at_ms(), Some(due_at_ms));
    assert!(emitted(tracker.flush_progress()));
    assert_eq!((tracker.last_emitted(), tracker.pending_progress_due_at_ms()), (Some(rounds(2.0)), None));
    assert_eq!(tracker.flush_progress(), ClaudeGoalDecision::Unchanged);
    // The flush opened a window of its own, which ends exactly 30 s later.
    clock.advance(29_999);
    assert!(deferred(progress(&tracker, rounds(3.0))));
    assert!(emitted(tracker.apply(AgentGoalChange::Progress, Some(rounds(4.0)), None, true)));
    clock.advance(30_000);
    assert!(emitted(progress(&tracker, rounds(5.0))));
    // An ending is news even when the state it leaves is the one already sent.
    let cleared = tracker.apply(AgentGoalChange::Cleared, None, Some(rounds(5.0)), false);
    let again = tracker.apply(AgentGoalChange::Cleared, None, None, false);
    assert!(emitted(cleared) && emitted(again));
}
