//! Port of apps/daemon/src/agent-host/orchestration/goals.test.ts
//!
//! The host's side of provider-native goals (goals spec §4.7, §5):
//!
//! - Codex's `/goal …` is parsed by the host and run as a goal command: the user's message is committed and NO turn is started (§5.1);
//! - every `start_session` carries the fold's goal, and an account switch carries the goal itself across homes (§5.3);
//! - the host summary names the unfinished goal and whether the provider keeps starting turns for it (§4.7);
//! - the turn watchdog waits an hour, not ten minutes, while a goal is active (§5.2).
//!
//! Fake adapters only: the Codex adapter's own `goal_command` is exercised against its mock app-server beside that adapter.
use crate::common::*;
use orq_agent_host_2::agent_host::orchestration::testing::scripted_adapter::ScriptedGoalCommand;

fn codex_adapter(goal_command: Option<ScriptedGoalCommand>) -> Rc<ScriptedAdapter> {
    goal_adapter(AgentAdapterId::Codex, Some(host_goals()), ScriptedAdapterOptions { goal_command, ..Default::default() })
}
fn quiet() -> Option<ScriptedGoalCommand> {
    answers(|_| Ok(GoalCommandResult::default()))
}
/// A Codex host whose goal commands answer so, over these options.
fn codex_with(goal_command: Option<ScriptedGoalCommand>, options: TestHostOptions) -> TestHost {
    create_test_host(TestHostOptions { adapters: adapters(&[&codex_adapter(goal_command)]), ..options })
}
fn codex_host() -> TestHost {
    codex_with(quiet(), TestHostOptions::default())
}
fn claude_host() -> TestHost {
    let claude = goal_adapter(AgentAdapterId::Claude, Some(provider_goals()), Default::default());
    create_test_host(TestHostOptions { adapters: adapters(&[&claude]), ..Default::default() })
}
fn calls(host: &TestHost, kind: ScriptedCallKind) -> Vec<Value> {
    calls_of(&host.adapter, kind)
}
fn rows(host: &TestHost, kind: &str) -> Vec<Rc<ThreadActivityItem>> {
    activities(host, THREAD).into_iter().filter(|row| row.activity_kind == kind).collect()
}
fn turn_starts(host: &TestHost, thread_id: &str) -> usize {
    log(host, thread_id).iter().filter(|event| event.type_name() == "thread.turn-start-requested").count()
}
/// A Codex thread on account acc1.
fn on_acc1() -> TestThreadInput {
    TestThreadInput { account_id: Some("acc1".into()), home: Some(AccountHomeKind::Account), home_path: Some("/homes/acc1".into()), ..on("codex") }
}
fn known_goal(host: &TestHost) -> Value {
    to_value(&host.adapter.last_start().unwrap())["knownGoal"].clone()
}
/// `lastStart.carryGoal`: absent unless the start carries it.
fn carry_goal(host: &TestHost) -> Option<Value> {
    to_value(&host.adapter.last_start().unwrap()).get("carryGoal").cloned()
}
fn starts(host: &TestHost) -> usize {
    calls(host, ScriptedCallKind::StartSession).len()
}

// §5.1: Codex's `/goal` is a host command

/// "never answers a pending message-mode question: the /goal passes the card, which stays pending"
///
/// Merge ruling (2026-09-27): only text the provider receives can answer an async question; a host-run `/goal` reaches no provider turn, so the card it
/// was let past stays open for a later message.
#[rt::test(paused)]
async fn a_goal_command_never_answers_a_pending_message_mode_question() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    let question = json!({
        "id": "question:async-1", "tone": "approval", "activityKind": "user-input.requested", "summary": "Which branch?",
        "payload": {
            "requestId": "async-1", "responseMode": "message",
            "questions": [{ "id": "branch", "header": "Branch", "question": "Which branch?", "options": [] }],
        },
    });
    activity(&host, THREAD, question).await;
    let pending = async || snapshot(&host, THREAD).await.pending.user_inputs.iter().map(|entry| entry.request_id.clone()).collect::<Vec<_>>();
    assert_eq!(pending().await, ["async-1"], "the premise: an async question is open");

    say(&host, THREAD, "/goal pause").await;
    assert_eq!(calls(&host, ScriptedCallKind::GoalCommand), [json!({ "kind": "pause" })]);
    assert!(calls(&host, ScriptedCallKind::RespondToUserInput).is_empty(), "nothing answers the provider's question");
    assert!(!rows(&host, "user-input.resolved").iter().any(|row| row.payload["requestId"] == "async-1"), "no row closes the card");
    assert_eq!(pending().await, ["async-1"], "the question stays pending");
    host.stop().await.unwrap();
}

/// "commits the user's message and NO turn row, and never sends /goal to the model"
#[rt::test(paused)]
async fn commits_the_users_message_and_no_turn_row() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    let receipt = command(&host, THREAD, "turn", json!({ "input": "  /goal make the build green  " })).await.unwrap();
    host.settle().await.unwrap();

    assert!(receipt.seq > 0, "the command is receipted like any /turn");
    let sent: Vec<Value> = messages(&host, THREAD)
        .iter()
        .map(|m| json!({ "role": m.role, "text": m.text, "turnId": m.turn_id, "streaming": m.streaming }))
        .collect();
    let expected = json!({ "role": "user", "text": "/goal make the build green", "turnId": null, "streaming": false });
    assert_eq!(sent, [expected], "the text as typed (trimmed like every turn), on no turn");
    assert_eq!(turn_starts(&host, THREAD), 0, "the host starts no turn: any turn Codex starts is its own");
    assert_eq!(calls(&host, ScriptedCallKind::GoalCommand), [json!({ "kind": "set", "objective": "make the build green" })]);
    assert!(calls(&host, ScriptedCallKind::SendTurn).is_empty(), "T3 #13252: the model never sees /goal as text");
    assert!(snapshot(&host, THREAD).await.turns.is_empty(), "no pending turn row");
    host.stop().await.unwrap();
}

/// "ensures the provider session first, exactly as a turn does"
#[rt::test(paused)]
async fn ensures_the_provider_session_first_exactly_as_a_turn_does() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "/goal pause").await;
    let order = call_order(&host.adapter, &[ScriptedCallKind::StartSession, ScriptedCallKind::GoalCommand]);
    assert_eq!(order, ["startSession", "goalCommand:pause"], "a thread with no live session gets one before the command");

    // The child dies: the next goal command recovers it from the cursor, like lazy recovery on a turn (§4.1).
    say(&host, THREAD, "go").await;
    host.adapter.stop_session(THREAD, StopSessionOptions::default()).await.unwrap();
    say(&host, THREAD, "/goal resume").await;
    let starts = calls(&host, ScriptedCallKind::StartSession);
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[1]["resumeCursor"], json!({ "cursor": "turn-1" }));
    assert_eq!(calls(&host, ScriptedCallKind::GoalCommand).last(), Some(&json!({ "kind": "resume" })));
    host.stop().await.unwrap();
}

/// "during a running turn it joins that turn and opens nothing"
#[rt::test(paused)]
async fn during_a_running_turn_it_joins_that_turn_and_opens_nothing() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "go").await;
    say(&host, THREAD, "/goal pause").await;
    assert_eq!(messages(&host, THREAD).last().unwrap().turn_id.as_deref(), Some("turn-1"), "the running turn names it");
    assert_eq!(turn_starts(&host, THREAD), 1, "only the real turn's row");
    assert_eq!(calls(&host, ScriptedCallKind::SendTurn).len(), 1, "and no steer either");
    assert_eq!(calls(&host, ScriptedCallKind::GoalCommand), [json!({ "kind": "pause" })]);
    host.stop().await.unwrap();
}

/// "a non-empty summary is a visible goal.status info row"
#[rt::test(paused)]
async fn a_non_empty_summary_is_a_visible_goal_status_info_row() {
    let words = "Goal active: ship it — 1200 tokens, 3m";
    let answer = answers(move |command| {
        let summary = if *command == HostGoalCommand::Status { words.to_owned() } else { String::new() };
        Ok(GoalCommandResult { summary, ..Default::default() })
    });
    let host = codex_with(answer, TestHostOptions::default());
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "/goal").await;
    let rows = rows(&host, "goal.status");
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].tone, rows[0].summary.as_str()), (ThreadActivityTone::Info, words));
    host.stop().await.unwrap();
}

/// "an empty summary appends nothing — the provider's own updates tell the story"
#[rt::test(paused)]
async fn an_empty_summary_appends_nothing() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "/goal clear").await;
    assert!(!activities(&host, THREAD).iter().any(|row| row.activity_kind.starts_with("goal.")));
    host.stop().await.unwrap();
}

/// "a provider refusal is a goal.command.failed error row, never an HTTP error"
#[rt::test(paused)]
async fn a_provider_refusal_is_a_goal_command_failed_error_row() {
    let host = codex_with(answers(|_| Err(Error::new("no goal exists"))), TestHostOptions::default());
    host.create_thread(on("codex")).await.unwrap();
    // Answers like any /turn: the command is recorded before the provider is asked.
    let receipt = command(&host, THREAD, "turn", json!({ "input": "/goal pause" })).await.unwrap();
    host.settle().await.unwrap();
    assert!(receipt.seq > 0);
    let failed = rows(&host, "goal.command.failed");
    assert_eq!(failed.len(), 1);
    assert_eq!((failed[0].tone, &failed[0].payload["detail"]), (ThreadActivityTone::Error, &json!("no goal exists")));
    assert_ne!(summary(&host, THREAD)["chatSessionStatus"], "error", "a refused goal command does not wedge the thread");
    host.stop().await.unwrap();
}

/// "a session that cannot start fails the goal command as a row, too"
#[rt::test(paused)]
async fn a_session_that_cannot_start_fails_the_goal_command_as_a_row_too() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    host.adapter.fail_next(ScriptedFailure::StartSession, Error::new("codex is not installed"));
    say(&host, THREAD, "/goal pause").await;
    assert!(calls(&host, ScriptedCallKind::GoalCommand).is_empty(), "nothing to send it to");
    let failed = rows(&host, "goal.command.failed");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].payload["detail"], "codex is not installed");
    host.stop().await.unwrap();
}

/// "a malformed goal command is refused BEFORE anything is committed (R2-7)"
#[rt::test(paused)]
async fn a_malformed_goal_command_is_refused_before_anything_is_committed() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    let before = log(&host, THREAD).len();
    let invalid = |error: AgentChatCommandError| assert_eq!((error.code, error.status()), (AgentChatErrorCode::InvalidCommand, 400));
    let file = json!([{ "type": "file", "id": "att-1", "name": "notes.txt", "sizeBytes": 3 }]);
    for mut body in [
        json!({ "input": "/goal edit" }),
        json!({ "input": format!("/goal {}", "x".repeat(4_001)) }),
        json!({ "input": "/goal ship it", "attachments": file }),
    ] {
        body["commandId"] = json!(cmd());
        invalid(refusal(command(&host, THREAD, "turn", body.clone()).await));
        // Recorded: a retry of the same command replays the refusal.
        invalid(refusal(command(&host, THREAD, "turn", json!({ "commandId": body["commandId"], "input": "/goal" })).await));
    }
    host.settle().await.unwrap();
    assert_eq!(log(&host, THREAD).len(), before, "no bubble for a command that never ran");
    assert!(calls(&host, ScriptedCallKind::GoalCommand).is_empty());
    assert_eq!(starts(&host), 0);
    host.stop().await.unwrap();
}

/// "a provider-command adapter, or one with no goals, gets /goal as an ordinary turn"
///
/// Claude and Grok parse `/goal` in their own CLI; OpenCode has no goal surface at all (goals §2). None of them is the host's to parse, not even text
/// the host parser would refuse.
#[rt::test(paused)]
async fn a_provider_command_adapter_or_one_with_no_goals_gets_goal_as_an_ordinary_turn() {
    let claude = goal_adapter(AgentAdapterId::Claude, Some(provider_goals()), Default::default());
    let opencode = goal_adapter(AgentAdapterId::Opencode, None, Default::default());
    let host = create_test_host(TestHostOptions { adapters: adapters(&[&claude, &opencode]), ..Default::default() });
    for (adapter, thread_id) in [(claude, "thread-claude"), (opencode, "thread-opencode")] {
        host.create_thread(named(thread_id, adapter.id().as_str())).await.unwrap();
        say(&host, thread_id, "/goal edit").await;
        assert_eq!(adapter.last_turn().unwrap().input, "/goal edit", "{thread_id}");
        assert!(turn_starts(&host, thread_id) > 0, "{thread_id}");
    }
    host.stop().await.unwrap();
}

/// "an adapter that advertises host goals without goalCommand fails as a row, not a crash"
#[rt::test(paused)]
async fn an_adapter_that_advertises_host_goals_without_goal_command_fails_as_a_row() {
    let host = codex_with(None, TestHostOptions::default());
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "/goal pause").await;
    assert!(calls(&host, ScriptedCallKind::SendTurn).is_empty(), "still never forwarded as text");
    assert_eq!(rows(&host, "goal.command.failed").len(), 1);
    host.stop().await.unwrap();
}

// §5.3: every session start carries the fold's goal

/// "knownGoal is the fold's goal without its row stamp, on every start"
#[rt::test(paused)]
async fn known_goal_is_the_folds_goal_without_its_row_stamp_on_every_start() {
    let host = create_test_host(TestHostOptions::default());
    host.create_thread(TestThreadInput::default()).await.unwrap();
    say(&host, THREAD, "go").await;
    let first = to_value(&host.adapter.last_start().unwrap());
    assert_eq!(first.get("knownGoal"), Some(&Value::Null), "no goal yet is said, not omitted");

    let goal = json!({ "objective": "ship it", "status": "active", "rounds": 2, "lastCheck": "tests still fail" });
    push_goal(&host, THREAD, json!({ "goal": goal, "change": "checked" })).await;
    // A permission-mode change is refused while the turn runs: end it first.
    complete_turn(&host, THREAD).await;
    // A restart for another reason (§3.4): the goal is known, not carried.
    run(&host, THREAD, "mode", json!({ "runtimeMode": "full-access" })).await;
    assert_eq!(starts(&host), 2);
    assert_eq!(known_goal(&host), goal);
    assert_eq!(carry_goal(&host), None);
    host.stop().await.unwrap();
}

/// "a finished goal is still handed over as known — the adapter decides"
#[rt::test(paused)]
async fn a_finished_goal_is_still_handed_over_as_known() {
    let host = create_test_host(TestHostOptions::default());
    host.create_thread(TestThreadInput::default()).await.unwrap();
    let goal = json!({ "objective": "ship it", "status": "complete", "rounds": 4 });
    push_goal(&host, THREAD, json!({ "goal": goal, "change": "achieved" })).await;
    say(&host, THREAD, "go").await;
    assert_eq!(known_goal(&host), goal);
    host.stop().await.unwrap();
}

/// A Codex thread with an unfinished goal and an idle session. Paused: an ACTIVE goal continues by itself and blocks the switch (§5.5); a paused,
/// blocked or limited one is exactly what a switch carries across.
async fn idle_codex_thread_with_a_goal() -> TestHost {
    let host = codex_host();
    host.create_thread(on_acc1()).await.unwrap();
    say(&host, THREAD, "work").await;
    complete_turn(&host, THREAD).await;
    push_goal(&host, THREAD, goal_set("paused", "set")).await;
    host
}
fn known(status: &str) -> Value {
    json!({ "objective": "ship it", "status": status })
}
async fn switch(host: &TestHost) {
    set_identity(host, THREAD, to_acc2()).await.unwrap();
    host.settle().await.unwrap();
}

/// "an account-switch restart carries the goal into the new home"
///
/// Codex keeps goals in the thread's CODEX_HOME, which a managed account home does not share: without the carry the goal is lost (goals §3.2).
#[rt::test(paused)]
async fn an_account_switch_restart_carries_the_goal_into_the_new_home() {
    let host = idle_codex_thread_with_a_goal().await;
    switch(&host).await;
    say(&host, THREAD, "again").await;
    assert_eq!(starts(&host), 2, "the live session was restarted");
    assert_eq!(host.adapter.last_start().unwrap().home.path, "/homes/acc2");
    assert_eq!(carry_goal(&host), Some(json!(true)));
    assert_eq!(known_goal(&host), known("paused"));
    host.stop().await.unwrap();
}

/// "a switch applied while no session is live still carries it — the binding names the old home"
#[rt::test(paused)]
async fn a_switch_applied_while_no_session_is_live_still_carries_it() {
    let host = idle_codex_thread_with_a_goal().await;
    run(&host, THREAD, "session/stop", json!({})).await;
    assert!(!host.adapter.has_session(THREAD));
    switch(&host).await;
    say(&host, THREAD, "again").await;
    assert_eq!(host.adapter.last_start().unwrap().home.path, "/homes/acc2");
    assert_eq!(carry_goal(&host), Some(json!(true)));
    host.stop().await.unwrap();
}

/// "a lazy restart in the SAME home carries nothing"
#[rt::test(paused)]
async fn a_lazy_restart_in_the_same_home_carries_nothing() {
    let host = idle_codex_thread_with_a_goal().await;
    run(&host, THREAD, "session/stop", json!({})).await;
    say(&host, THREAD, "again").await;
    assert_eq!(starts(&host), 2);
    assert_eq!(carry_goal(&host), None);
    assert_eq!(known_goal(&host), known("paused"));
    host.stop().await.unwrap();
}

// §4.7: the summary names the unfinished goal

/// `summary.goal === null`: said, not left out.
#[track_caller]
fn assert_no_goal(host: &TestHost) {
    assert_eq!(summary(host, THREAD).get("goal"), Some(&Value::Null));
}

/// "a paused or limited goal is reported but not continuing; a finished one is not reported"
#[rt::test(paused)]
async fn a_paused_or_limited_goal_is_reported_but_not_continuing_and_a_finished_one_is_not() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "go").await;
    push_goal(&host, THREAD, goal_set("paused", "paused")).await;
    assert_eq!(goal_of(&host, THREAD), ship_it("paused", false));
    push_goal(&host, THREAD, goal_set("usage-limited", "limited")).await;
    assert_eq!(goal_of(&host, THREAD), ship_it("usage-limited", false));
    push_goal(&host, THREAD, goal_ended("achieved", "complete")).await;
    assert_no_goal(&host);
    let failed = json!({ "goal": { "objective": "ship it", "status": "failed", "lastCheck": "impossible" }, "change": "failed" });
    push_goal(&host, THREAD, failed).await;
    assert_no_goal(&host);
    host.stop().await.unwrap();
}

/// "a provider that does not continue across turns is never continuing"
#[rt::test(paused)]
async fn a_provider_that_does_not_continue_across_turns_is_never_continuing() {
    let host = claude_host();
    host.create_thread(TestThreadInput::default()).await.unwrap();
    say(&host, THREAD, "/goal ship it").await;
    push_goal(&host, THREAD, goal_set("active", "set")).await;
    assert_eq!(goal_of(&host, THREAD), ship_it("active", false));
    host.stop().await.unwrap();
}

/// "without a live session nothing can start the next turn, so it is not continuing"
#[rt::test(paused)]
async fn without_a_live_session_it_is_not_continuing() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    push_goal(&host, THREAD, goal_set("active", "set")).await;
    // Never started: no provider child at all.
    assert_eq!(continuing(&host, THREAD), Some(false));
    say(&host, THREAD, "go").await;
    assert_eq!(continuing(&host, THREAD), Some(true));
    run(&host, THREAD, "session/stop", json!({})).await;
    assert_eq!(goal_of(&host, THREAD), ship_it("active", false));
    host.stop().await.unwrap();
}

/// "a continuing goal is never background work and never an active turn (§4.7)"
///
/// A Codex goal survives a drain-restart (the resume continues it), so it must not hold a deploy's handover open.
#[rt::test(paused)]
async fn a_continuing_goal_is_never_background_work_and_never_an_active_turn() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "go").await;
    push_goal(&host, THREAD, goal_set("active", "set")).await;
    complete_turn(&host, THREAD).await;
    assert_eq!(continuing(&host, THREAD), Some(true));
    assert_eq!(summary(&host, THREAD).get("backgroundLiveness"), Some(&Value::Null));
    assert!(host.orchestrator.background_work_thread_ids().is_empty());
    assert!(host.orchestrator.active_turn_thread_ids().is_empty());
    host.stop().await.unwrap();
}

// Fix round 1: review findings on the host paths

/// A runtime event as the adapter's stream delivers it. `fields` over the envelope.
fn emitted(host: &TestHost, r#type: &str, fields: Value) -> RuntimeEvent {
    let mut event = json!({ "eventId": event_id(), "threadId": THREAD, "createdAt": host.clock.now_iso(), "type": r#type, "payload": {} });
    for (key, value) in fields.as_object().unwrap() {
        event[key] = value.clone();
    }
    runtime_event(event)
}
fn ingested(host: &TestHost, r#type: RuntimeEventType) -> bool {
    host.ingestion.ingested.borrow().iter().any(|event| event.event_type() == r#type)
}
/// Fold every `thread.goal.updated` the adapter emits through the real ingestion mapping: the flow in which the watchdog OBSERVES a goal event before
/// ingestion folds it.
fn fold_goal_events(host: &TestHost) {
    let held = host.clone();
    host.ingestion.translate.set(Rc::new(move |event| {
        if event.event_type() != RuntimeEventType::ThreadGoalUpdated {
            return vec![];
        }
        let rows = runtime_event_to_activities(event, RuntimeEventToActivitiesOptions::default());
        rows.iter().map(|row| domain_event(&held, &event.thread_id, "thread.activity-appended", json!({ "activity": row }))).collect()
    }));
}
fn interrupts(host: &TestHost) -> Vec<Value> {
    calls(host, ScriptedCallKind::InterruptTurn)
}

/// "finding 2: a turn Codex starts by itself for a host /goal is watched, and cancelled on silence"
///
/// No `/turn` ever ran here, so nothing armed the watchdog explicitly: the provider-initiated turn itself must.
#[rt::test(paused)]
async fn a_turn_codex_starts_by_itself_for_a_host_goal_is_watched_and_cancelled_on_silence() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    let consumed = host.orchestrator.consume(host.adapter.clone());
    say(&host, THREAD, "/goal ship it").await;
    push_goal(&host, THREAD, goal_set("active", "set")).await;
    host.adapter.emit(emitted(&host, "turn.started", json!({ "turnId": "codex-goal-1" })));
    let delta = json!({ "turnId": "codex-goal-1", "payload": { "streamKind": "assistant_text", "delta": "working toward the goal" } });
    host.adapter.emit(emitted(&host, "content.delta", delta));
    until(|| ingested(&host, RuntimeEventType::ContentDelta)).await;
    let clock = clock_from(&host);
    clock.at(600_000).await;
    assert!(interrupts(&host).is_empty(), "the goal window applies");
    clock.at(3_600_000).await;
    assert_eq!(interrupts(&host), ["codex-goal-1"]);
    host.adapter.close();
    consumed.await;
    host.stop().await.unwrap();
}

/// "finding 2: a replayed turn.started never arms one"
#[rt::test(paused)]
async fn a_replayed_turn_started_never_arms_one() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    let consumed = host.orchestrator.consume(host.adapter.clone());
    let raw = json!({ "source": "history.replay", "payload": {} });
    host.adapter.emit(emitted(&host, "turn.started", json!({ "turnId": "past", "raw": raw })));
    let delta = json!({ "turnId": "past", "raw": raw, "payload": { "streamKind": "assistant_text", "delta": "old" } });
    host.adapter.emit(emitted(&host, "content.delta", delta));
    until(|| ingested(&host, RuntimeEventType::ContentDelta)).await;
    clock_from(&host).at(3_600_000).await;
    assert!(interrupts(&host).is_empty(), "the past is not a stalled turn");
    host.adapter.close();
    consumed.await;
    host.stop().await.unwrap();
}

/// "finding 3: a goal that ends mid-turn gives the silence the normal window, not the hour"
///
/// The goal row is folded AFTER the watchdog observed its event, so the timer that event armed read the goal as still active.
#[rt::test(paused)]
async fn a_goal_that_ends_mid_turn_gives_the_silence_the_normal_window() {
    let host = codex_host();
    fold_goal_events(&host);
    host.create_thread(on("codex")).await.unwrap();
    let consumed = host.orchestrator.consume(host.adapter.clone());
    say(&host, THREAD, "go").await;
    host.adapter.emit(emitted(&host, "thread.goal.updated", json!({ "payload": goal_set("active", "set") })));
    host.adapter.emit(emitted(&host, "turn.started", json!({ "turnId": "turn-1" })));
    host.adapter.emit(emitted(&host, "thread.goal.updated", json!({ "turnId": "turn-1", "payload": goal_ended("achieved", "complete") })));
    until(|| {
        let ingested = host.ingestion.ingested.borrow();
        ingested.iter().any(|event| matches!(&event.body, RuntimeEventBody::ThreadGoalUpdated(payload) if payload.goal.is_none()))
    })
    .await;
    clock_from(&host).at(600_000).await;
    assert_eq!(interrupts(&host), ["turn-1"], "ten silent minutes, no goal: stalled");
    host.adapter.close();
    consumed.await;
    host.stop().await.unwrap();
}

/// "finding 5: a goal command waits for a compaction — refused before anything is committed"
#[rt::test(paused)]
async fn a_goal_command_waits_for_a_compaction() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "first").await;
    complete_turn(&host, THREAD).await;
    let compacting = gate_compact(&host);
    command(&host, THREAD, "compact", json!({})).await.unwrap();
    immediate().await;

    let refuse = async |input: &str| {
        let before = log(&host, THREAD).len();
        assert_eq!(refused(command(&host, THREAD, "turn", json!({ "input": input })).await), "INVALID_COMMAND");
        assert_eq!(log(&host, THREAD).len(), before, "no bubble for a command that did not run");
    };
    refuse("/goal pause").await;

    // Queued behind the compaction: while the queue drains (no compaction any more) a goal command still waits its turn.
    command(&host, THREAD, "turn", json!({ "input": "queued 1" })).await.unwrap();
    command(&host, THREAD, "turn", json!({ "input": "queued 2" })).await.unwrap();
    let sending = gate_send(&host, THREAD);
    compacting.release();
    until(|| calls(&host, ScriptedCallKind::Compact).len() == 1).await;
    immediate().await;
    refuse("/goal clear").await;

    sending.release();
    host.settle().await.unwrap();
    assert!(calls(&host, ScriptedCallKind::GoalCommand).is_empty(), "neither ever reached the provider");
    // Once the queue is empty the command is taken again.
    complete_turn(&host, THREAD).await;
    say(&host, THREAD, "/goal pause").await;
    assert_eq!(calls(&host, ScriptedCallKind::GoalCommand), [json!({ "kind": "pause" })]);
    host.stop().await.unwrap();
}

/// "finding 8: a live session whose head says error is not continuing"
#[rt::test(paused)]
async fn a_live_session_whose_head_says_error_is_not_continuing() {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "go").await;
    push_goal(&host, THREAD, goal_set("active", "set")).await;
    assert_eq!(continuing(&host, THREAD), Some(true));
    session_set(&host, THREAD, json!({ "status": "error", "activeTurnId": null, "lastError": "boom" })).await;
    assert!(host.adapter.has_session(THREAD), "the provider child is still there");
    assert_eq!(goal_of(&host, THREAD), ship_it("active", false));
    host.stop().await.unwrap();
}

// Finding 9: Stop on a continuing goal pauses it before any card is cancelled

async fn running_goal_with_a_card(goal_command: Option<ScriptedGoalCommand>) -> TestHost {
    let host = codex_with(goal_command, TestHostOptions::default());
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "go").await;
    push_goal(&host, THREAD, goal_set("active", "set")).await;
    open_approval(&host, THREAD, "req-1").await;
    host
}
const AROUND_A_STOP: [ScriptedCallKind; 3] = [ScriptedCallKind::GoalCommand, ScriptedCallKind::RespondToApproval, ScriptedCallKind::InterruptTurn];
/// What the provider was asked around a Stop, in order.
fn stop_kinds(host: &TestHost) -> Vec<String> {
    call_order(&host.adapter, &AROUND_A_STOP)
}
/// The same; an interrupt with the turn it names.
fn stop_order(host: &TestHost) -> Vec<String> {
    let turns = interrupts(host);
    let mut turns = turns.iter();
    let order = stop_kinds(host);
    order.into_iter().map(|kind| if kind == "interruptTurn" { format!("{kind}:{}", turns.next().unwrap().as_str().unwrap_or("null")) } else { kind }).collect()
}
const WHOLE_STOP: [&str; 3] = ["goalCommand:pause", "respondToApproval", "interruptTurn"];
#[track_caller]
fn assert_no_goal_rows(host: &TestHost) {
    let rows = activities(host, THREAD);
    assert!(!rows.iter().any(|row| ["goal.status", "goal.command.failed"].contains(&row.activity_kind.as_str())), "{rows:?}");
}

/// "pause → card cancel → interrupt, with no goal row for the internal pause"
///
/// On Codex a `cancel` ends the turn by itself, and a continuing goal starts the next turn at once, before the adapter's own pause runs.
#[rt::test(paused)]
async fn a_stop_pauses_then_cancels_the_card_then_interrupts() {
    let host = running_goal_with_a_card(answers(|_| Ok(GoalCommandResult { summary: "Goal paused.".into(), ..Default::default() }))).await;
    run(&host, THREAD, "interrupt", json!({})).await;
    assert_eq!(stop_kinds(&host), WHOLE_STOP);
    // The user asked to stop, not for a goal row.
    assert_no_goal_rows(&host);
    host.stop().await.unwrap();
}

/// "a pause that fails still cancels and interrupts without a goal reply"
#[rt::test(paused)]
async fn a_pause_that_fails_still_cancels_and_interrupts() {
    let host = running_goal_with_a_card(answers(|_| Err(Error::new("cannot update goal")))).await;
    run(&host, THREAD, "interrupt", json!({})).await;
    assert_eq!(stop_kinds(&host), WHOLE_STOP);
    assert_no_goal_rows(&host);
    host.stop().await.unwrap();
}

/// "a pause that hangs is given up after its deadline, and Stop goes on"
#[rt::test(paused)]
async fn a_pause_that_hangs_is_given_up_after_its_deadline_and_stop_goes_on() {
    let host = running_goal_with_a_card(Some(Rc::new(|_, _, _| Box::pin(std::future::pending())))).await;
    command(&host, THREAD, "interrupt", json!({})).await.unwrap();
    until(|| goal_calls(&host.adapter).len() == 1).await;
    assert_eq!(stop_kinds(&host), ["goalCommand:pause"], "nothing else until the pause answers");
    rt::time::advance(1_500).await;
    host.settle().await.unwrap();
    assert_eq!(stop_kinds(&host), WHOLE_STOP);
    assert_no_goal_rows(&host);
    host.stop().await.unwrap();
}

/// "no pause for a goal that is not continuing, or an adapter without goal commands"
#[rt::test(paused)]
async fn no_pause_for_a_goal_that_is_not_continuing_or_an_adapter_without_goal_commands() {
    let host = running_goal_with_a_card(quiet()).await;
    push_goal(&host, THREAD, goal_set("paused", "paused")).await;
    run(&host, THREAD, "interrupt", json!({})).await;
    assert_eq!(stop_kinds(&host), ["respondToApproval", "interruptTurn"]);
    host.stop().await.unwrap();

    let other = claude_host();
    other.create_thread(TestThreadInput::default()).await.unwrap();
    say(&other, THREAD, "go").await;
    push_goal(&other, THREAD, goal_set("active", "set")).await;
    run(&other, THREAD, "interrupt", json!({})).await;
    assert_eq!(interrupts(&other).len(), 1, "Claude's goal runs inside its turns: a plain interrupt");
    other.stop().await.unwrap();
}

// §5.5: a continuing goal survives host restarts and account switches

/// A Codex thread between two of its goal turns: live session, cursor, active goal.
async fn continuing_goal_thread(options: TestHostOptions) -> TestHost {
    live_goal(quiet(), options).await
}
async fn live_goal(goal_command: Option<ScriptedGoalCommand>, options: TestHostOptions) -> TestHost {
    let host = codex_with(goal_command, options);
    host.create_thread(on_acc1()).await.unwrap();
    say(&host, THREAD, "work").await;
    complete_turn(&host, THREAD).await;
    push_goal(&host, THREAD, goal_set("active", "set")).await;
    host
}
async fn mark(host: &TestHost) -> Vec<String> {
    host.orchestrator.mark_threads_for_continuation().await.unwrap()
}
fn marked(host: &TestHost) -> bool {
    head(host, THREAD).resume_goal_after_restart
}

/// "goes ahead for an active goal whose session is stopped — nothing continues it, and the goal is carried"
///
/// Pausing a stopped Codex session would itself resume it and start a goal turn: the switch is the better path, and `carry_goal` re-creates the goal on
/// the new account.
#[rt::test(paused)]
async fn the_switch_goes_ahead_for_an_active_goal_whose_session_is_stopped() {
    let host = continuing_goal_thread(Default::default()).await;
    run(&host, THREAD, "session/stop", json!({})).await;
    switch(&host).await;
    assert_eq!(head(&host, THREAD).account_id, "acc2");
    say(&host, THREAD, "again").await;
    assert_eq!(carry_goal(&host), Some(json!(true)));
    assert_eq!(known_goal(&host), known("active"));
    host.stop().await.unwrap();
}

/// "goes ahead for an active goal on an errored session"
///
/// A stale login is exactly when the user wants another account, and the switch starts nothing, so §6.2's "409 for any command in error" carve-out
/// covers it the way `/session/stop` and `/revert` are covered.
#[rt::test(paused)]
async fn the_switch_goes_ahead_for_an_active_goal_on_an_errored_session() {
    let host = continuing_goal_thread(Default::default()).await;
    session_set(&host, THREAD, json!({ "status": "error", "activeTurnId": null, "lastError": "boom" })).await;
    set_identity(&host, THREAD, to_acc2()).await.unwrap();
    assert_eq!(head(&host, THREAD).account_id, "acc2");
    host.stop().await.unwrap();
}

/// "never refuses for a goal the provider does not continue by itself"
#[rt::test(paused)]
async fn the_switch_is_never_refused_for_a_goal_the_provider_does_not_continue_by_itself() {
    let host = claude_host();
    host.create_thread(TestThreadInput { ref_id: None, ..on_acc1() }).await.unwrap();
    say(&host, THREAD, "work").await;
    complete_turn(&host, THREAD).await;
    push_goal(&host, THREAD, goal_set("active", "set")).await;
    set_identity(&host, THREAD, to_acc2()).await.unwrap();
    assert_eq!(head(&host, THREAD).account_id, "acc2");
    host.stop().await.unwrap();
}

/// "marks a continuing goal WITHOUT the project's continuation opt-in"
#[rt::test(paused)]
async fn the_handover_marks_a_continuing_goal_without_the_projects_continuation_opt_in() {
    let host = continuing_goal_thread(Default::default()).await;
    assert_eq!(mark(&host).await, [THREAD]);
    assert!(marked(&host));
    assert!(head(&host, THREAD).continue_after_restart.is_none(), "no turn was running to continue");
    host.stop().await.unwrap();
}

/// "with the opt-in and a turn running, both markers are written"
#[rt::test(paused)]
async fn with_the_opt_in_and_a_turn_running_both_markers_are_written() {
    let host = continuing_goal_thread(TestHostOptions { continuation_enabled: Some(Rc::new(|_| true)), ..Default::default() }).await;
    say(&host, THREAD, "more").await;
    assert_eq!(mark(&host).await, [THREAD]);
    assert!(marked(&host));
    assert_eq!(to_value(&head(&host, THREAD))["continueAfterRestart"]["turnId"], "turn-2");
    host.stop().await.unwrap();
}

/// "marks nothing for a goal that is not continuing, or that nothing could resume"
#[rt::test(paused)]
async fn the_handover_marks_nothing_for_a_goal_that_is_not_continuing_or_that_nothing_could_resume() {
    // Paused.
    let paused = continuing_goal_thread(Default::default()).await;
    push_goal(&paused, THREAD, goal_set("paused", "paused")).await;
    assert!(mark(&paused).await.is_empty());
    assert!(!marked(&paused));
    paused.stop().await.unwrap();

    // No live session: the user stopped it, so nothing is continuing.
    let stopped = continuing_goal_thread(Default::default()).await;
    run(&stopped, THREAD, "session/stop", json!({})).await;
    assert!(mark(&stopped).await.is_empty());
    stopped.stop().await.unwrap();

    // A provider that does not continue by itself.
    let claude = claude_host();
    claude.create_thread(TestThreadInput::default()).await.unwrap();
    say(&claude, THREAD, "work").await;
    complete_turn(&claude, THREAD).await;
    push_goal(&claude, THREAD, goal_set("active", "set")).await;
    assert!(mark(&claude).await.is_empty());
    claude.stop().await.unwrap();

    // No resume cursor: a live session that has never run a turn.
    let bare = codex_host();
    bare.create_thread(on("codex")).await.unwrap();
    say(&bare, THREAD, "/goal ship it").await;
    push_goal(&bare, THREAD, goal_set("active", "set")).await;
    assert!(bare.adapter.has_session(THREAD));
    let binding = bare.store.bindings.borrow().get(THREAD).map_or(Value::Null, to_value);
    assert!(binding["resumeCursor"].is_null(), "{binding}");
    assert!(mark(&bare).await.is_empty());
    bare.stop().await.unwrap();
}

/// "an aborted stop clears the goal marker with the others"
#[rt::test(paused)]
async fn an_aborted_stop_clears_the_goal_marker_with_the_others() {
    let host = continuing_goal_thread(Default::default()).await;
    let marks = mark(&host).await;
    host.orchestrator.clear_continuation_markers(&marks).await.unwrap();
    assert!(!marked(&host));
    host.stop().await.unwrap();
}

// The next boot

/// A new Codex host on the same disk.
fn next_on(first: &TestHost, options: TestHostOptions) -> TestHost {
    codex_with(quiet(), TestHostOptions { store: Some(first.store.clone()), launch_configs: Some(first.launch_configs.clone()), ..options })
}
/// The old host marks and stops; a new host comes up on the same disk.
async fn handover(options: TestHostOptions) -> TestHost {
    let first = continuing_goal_thread(Default::default()).await;
    mark(&first).await;
    first.stop().await.unwrap();
    next_on(&first, options)
}
async fn boot(host: &TestHost) {
    host.orchestrator.reconcile().await;
    host.settle().await.unwrap();
}

/// "resumes the goal's session WITHOUT a turn, then clears the marker"
#[rt::test(paused)]
async fn the_next_boot_resumes_the_goals_session_without_a_turn_then_clears_the_marker() {
    let next = handover(Default::default()).await;
    boot(&next).await;
    let starts = calls(&next, ScriptedCallKind::StartSession);
    assert_eq!(starts.len(), 1, "the session is back");
    assert_eq!(starts[0]["resumeCursor"], json!({ "cursor": "turn-1" }), "the same conversation");
    assert_eq!(starts[0]["knownGoal"], known("active"));
    assert!(calls(&next, ScriptedCallKind::SendTurn).is_empty(), "Codex continues the goal by itself");
    assert!(next.adapter.has_session(THREAD));
    assert!(!marked(&next));
    next.stop().await.unwrap();
}

/// "a resume that fails clears the marker and stops continuing"
#[rt::test(paused)]
async fn a_resume_that_fails_clears_the_marker_and_stops_continuing() {
    let next = handover(Default::default()).await;
    next.adapter.fail_next(ScriptedFailure::StartSession, Error::new("codex is gone"));
    boot(&next).await;
    next.settle().await.unwrap();
    assert_eq!(starts(&next), 1, "one attempt, no loop");
    assert!(!marked(&next));
    assert_eq!(continuing(&next, THREAD), Some(false));
    next.stop().await.unwrap();
}

/// "a closed tab's goal is not resumed"
#[rt::test(paused)]
async fn a_closed_tabs_goal_is_not_resumed() {
    let next = handover(TestHostOptions { is_thread_closed: Some(Rc::new(|_| true)), ..Default::default() }).await;
    boot(&next).await;
    assert_eq!(starts(&next), 0, "no provider child for a tab nobody has");
    assert!(!marked(&next));
    next.stop().await.unwrap();
}

/// "an unmarked boot resumes nothing — a crash leaves the goal to the next start"
#[rt::test(paused)]
async fn an_unmarked_boot_resumes_nothing() {
    let first = continuing_goal_thread(Default::default()).await;
    first.stop().await.unwrap();
    let next = next_on(&first, Default::default());
    boot(&next).await;
    assert_eq!(starts(&next), 0);
    snapshot(&next, THREAD).await;
    assert_eq!(continuing(&next, THREAD), Some(false));
    next.stop().await.unwrap();
}

/// "the user's own Stop before the resume wins over the marker"
#[rt::test(paused)]
async fn the_users_own_stop_before_the_resume_wins_over_the_marker() {
    let next = handover(Default::default()).await;
    run(&next, THREAD, "session/stop", json!({})).await;
    boot(&next).await;
    assert_eq!(starts(&next), 0);
    assert!(!marked(&next));
    next.stop().await.unwrap();
}

// Fix round 2: a Stop that arrives after its turn ended, on a continuing goal

async fn running_turn(host: &TestHost, turn_id: &str) {
    session_set(host, THREAD, json!({ "status": "running", "activeTurnId": turn_id })).await;
}
async fn ready(host: &TestHost) {
    session_set(host, THREAD, json!({ "status": "ready", "activeTurnId": null })).await;
}
async fn interrupt(host: &TestHost, turn_id: &str) {
    run(host, THREAD, "interrupt", json!({ "turnId": turn_id })).await;
}
/// The user's own turn ended, the goal continues: the Stop the client aimed at that turn arrives after it, so the staleness guard used to drop it, and
/// Codex's next goal turn kept running.
async fn continuing_after_user_turn(status: &str, change: &str) -> TestHost {
    let host = codex_host();
    host.create_thread(on("codex")).await.unwrap();
    say(&host, THREAD, "go").await;
    complete_turn(&host, THREAD).await;
    push_goal(&host, THREAD, goal_set(status, change)).await;
    host
}

/// "a provider-started turn is paused AND interrupted, in the normal order"
#[rt::test(paused)]
async fn a_late_stop_pauses_and_interrupts_a_provider_started_turn() {
    let host = continuing_after_user_turn("active", "set").await;
    // Codex started its next goal turn by itself: no user message behind it.
    running_turn(&host, "codex-goal-2").await;
    open_approval(&host, THREAD, "req-1").await;
    interrupt(&host, "turn-1").await;
    assert_eq!(stop_order(&host), ["goalCommand:pause", "respondToApproval", "interruptTurn:codex-goal-2"]);
    host.stop().await.unwrap();
}

/// "a turn the USER started is still protected: pause only"
#[rt::test(paused)]
async fn a_late_stop_only_pauses_under_a_turn_the_user_started() {
    let host = continuing_after_user_turn("active", "set").await;
    say(&host, THREAD, "and this").await;
    open_approval(&host, THREAD, "req-1").await;
    interrupt(&host, "turn-1").await;
    assert_eq!(stop_order(&host), ["goalCommand:pause"], "the user's new turn runs on");
    host.stop().await.unwrap();
}

/// "with nothing running, the Stop pauses the goal and interrupts nothing"
#[rt::test(paused)]
async fn with_nothing_running_the_stop_pauses_the_goal_and_interrupts_nothing() {
    let host = continuing_after_user_turn("active", "set").await;
    interrupt(&host, "turn-1").await;
    assert_eq!(stop_order(&host), ["goalCommand:pause"]);
    assert!(rows(&host, "provider.turn.interrupt.failed").is_empty(), "no failure row for a turn that is simply over");
    host.stop().await.unwrap();
}

/// "without a continuing goal, a late Stop behaves exactly as before"
#[rt::test(paused)]
async fn without_a_continuing_goal_a_late_stop_behaves_exactly_as_before() {
    // Another turn is running: the Stop is dropped, as the staleness guard says.
    let running = continuing_after_user_turn("paused", "paused").await;
    running_turn(&running, "codex-goal-2").await;
    interrupt(&running, "turn-1").await;
    assert!(stop_order(&running).is_empty());
    running.stop().await.unwrap();

    // Nothing running: the interrupt goes through as it always did.
    let idle = continuing_after_user_turn("paused", "paused").await;
    interrupt(&idle, "turn-1").await;
    assert_eq!(stop_order(&idle), ["interruptTurn:turn-1"]);
    idle.stop().await.unwrap();
}

// Fix round 2: the boot resume

/// A Codex thread whose goal was continuing when the previous host handed over; the next host. `mid_turn`: a goal turn Codex started is running when the
/// host is stopped.
async fn marked_handover(mid_turn: bool) -> TestHost {
    let first = continuing_goal_thread(Default::default()).await;
    if mid_turn {
        running_turn(&first, "codex-goal-2").await;
    }
    assert_eq!(mark(&first).await, [THREAD]);
    first.stop().await.unwrap();
    next_on(&first, Default::default())
}

/// "item 2: a stop that lands while the resume is starting keeps the mark and stops the new child"
#[rt::test(paused)]
async fn a_stop_that_lands_while_the_resume_is_starting_keeps_the_mark_and_stops_the_new_child() {
    let next = marked_handover(false).await;
    let start = gate_start(&next);
    next.orchestrator.reconcile().await;
    until(|| start.reached()).await;
    // The host is stopped while the provider child is still starting.
    let stopping = next.orchestrator.stop();
    start.release();
    stopping.await.unwrap();
    assert!(!next.adapter.has_session(THREAD), "no provider child outlives the stop");
    assert!(marked(&next), "the mark is kept for the host after this one");
}

/// "item 2: a handover that begins before the resume reaches the provider starts nothing, and keeps the mark"
#[rt::test(paused)]
async fn a_handover_that_begins_before_the_resume_reaches_the_provider_starts_nothing() {
    let next = marked_handover(false).await;
    next.orchestrator.reconcile().await;
    // The /stop route's marking pass runs before the resume got its turn.
    mark(&next).await;
    next.settle().await.unwrap();
    assert_eq!(starts(&next), 0);
    assert!(marked(&next));
    next.stop().await.unwrap();
    assert!(marked(&next), "and still after the stop");
}

/// "item 2: a handover that begins while the resume is still loading the thread starts nothing"
#[rt::test(paused)]
async fn a_handover_that_begins_while_the_resume_is_still_loading_the_thread_starts_nothing() {
    let next = marked_handover(false).await;
    // Hold the thread's load: the resume is past its first check, not yet on the effect queue.
    let (load, original) = (Gate::default(), next.store.original());
    let held = load.clone();
    next.store.overrides.load_binding.set(Rc::new(move |thread_id| {
        let (passed, original, thread_id) = (held.pass(), original.clone(), thread_id.to_owned());
        rt::spawn(async move {
            passed.await;
            orq_agent_host_1::agent_host::services::ThreadStore::load_binding(&*original, &thread_id).await
        })
    }));
    next.orchestrator.reconcile().await;
    until(|| load.reached()).await;
    mark(&next).await;
    load.release();
    next.settle().await.unwrap();
    assert_eq!(starts(&next), 0, "the provider is never asked");
    assert!(marked(&next));
    next.stop().await.unwrap();
}

/// "item 2: a start the stop tears down is not a failed resume — the mark is kept"
#[rt::test(paused)]
async fn a_start_the_stop_tears_down_is_not_a_failed_resume() {
    let next = marked_handover(false).await;
    let torn = Gate::default();
    let held = torn.clone();
    next.adapter.overrides.start_session.set(Rc::new(move |_| {
        let passed = held.pass();
        rt::spawn(async move {
            passed.await;
            Err(Error::new("the provider child was stopped while it started"))
        })
    }));
    next.orchestrator.reconcile().await;
    until(|| torn.reached()).await;
    let stopping = next.orchestrator.stop();
    torn.release();
    stopping.await.unwrap();
    assert!(marked(&next));
}

/// "item 3: a thread that cannot be loaded has its disk mark cleared without starting a session"
#[rt::test(paused)]
async fn a_thread_that_cannot_be_loaded_has_its_disk_mark_cleared() {
    let next = marked_handover(false).await;
    next.store.overrides.read_events_from.set(Rc::new(|_, _| Promise::resolved(Err(Error::new("the log is unreadable")))));
    boot(&next).await;
    next.settle().await.unwrap();
    assert_eq!(starts(&next), 0);
    assert!(!marked(&next));
    next.stop().await.unwrap();
}

/// "item 4: a goal turn killed mid-flight keeps `continuing` through the error settle until the resume"
///
/// A manual stop mid-turn, no continuation opt-in: the reconcile settles the orphaned turn as an error, but the goal's resume is still owed.
#[rt::test(paused)]
async fn a_goal_turn_killed_mid_flight_keeps_continuing_until_the_resume() {
    let next = marked_handover(true).await;
    let start = gate_start(&next);
    next.orchestrator.reconcile().await;
    until(|| start.reached()).await;
    let gap = summary(&next, THREAD);
    assert_eq!(gap["chatSessionStatus"], "error", "the orphaned turn was settled");
    assert_eq!(gap["goal"], ship_it("active", true));

    start.release();
    next.settle().await.unwrap();
    let after = summary(&next, THREAD);
    assert_eq!(after["chatSessionStatus"], "ready", "the resumed session");
    assert_eq!(after["goal"]["continuing"], true);
    assert!(!marked(&next));
    next.stop().await.unwrap();
}

/// "item 4: once the resume has failed, an error is an error again"
#[rt::test(paused)]
async fn once_the_resume_has_failed_an_error_is_an_error_again() {
    let next = marked_handover(true).await;
    next.adapter.fail_next(ScriptedFailure::StartSession, Error::new("codex is gone"));
    boot(&next).await;
    let summary = summary(&next, THREAD);
    assert_eq!(summary["chatSessionStatus"], "error");
    assert_eq!(summary["goal"]["continuing"], false, "no pending mark: the goal masks nothing");
    next.stop().await.unwrap();
}

// Final fix wave: `continuing`, the switch, Stop at a boundary, the model, /compact

/// "item 2: `continuing` lasts the grace past the last turn settling, and flips on read with no event"
#[rt::test(paused)]
async fn continuing_lasts_the_grace_past_the_last_turn_settling_and_flips_on_read() {
    let host = continuing_goal_thread(Default::default()).await;
    assert_eq!(continuing(&host, THREAD), Some(true), "the turn just settled");
    host.clock.advance(60_000 - 1);
    assert_eq!(continuing(&host, THREAD), Some(true));
    let events = log(&host, THREAD).len();
    host.clock.advance(2);
    assert_eq!(continuing(&host, THREAD), Some(false), "a continuation that never started is not work");
    assert_eq!(log(&host, THREAD).len(), events, "the summary is recomputed on read: no event");

    // A turn running is continuing whatever the clock says…
    running_turn(&host, "codex-goal-2").await;
    host.clock.advance(10 * 60_000);
    assert_eq!(continuing(&host, THREAD), Some(true));
    // …and its end opens a fresh grace.
    ready(&host).await;
    assert_eq!(continuing(&host, THREAD), Some(true));
    host.clock.advance(60_000);
    assert_eq!(continuing(&host, THREAD), Some(false));
    host.stop().await.unwrap();
}

/// "item 2: a freshly started session is the goal's idle point too"
///
/// Codex continues an active goal right after a resume, so a session the host just (re)started opens the grace; the last turn's end may be long past.
#[rt::test(paused)]
async fn a_freshly_started_session_is_the_goals_idle_point_too() {
    let host = continuing_goal_thread(Default::default()).await;
    run(&host, THREAD, "session/stop", json!({})).await;
    host.clock.advance(5 * 60_000);
    assert_eq!(continuing(&host, THREAD), Some(false), "no live session");
    say(&host, THREAD, "/goal status").await;
    assert!(host.adapter.has_session(THREAD));
    assert_eq!(continuing(&host, THREAD), Some(true), "the session just came back");
    host.clock.advance(60_000);
    assert_eq!(continuing(&host, THREAD), Some(false));
    host.stop().await.unwrap();
}

/// "item 2: a pending resume mark keeps the goal continuing whatever the clock says"
#[rt::test(paused)]
async fn a_pending_resume_mark_keeps_the_goal_continuing_whatever_the_clock_says() {
    let next = handover(Default::default()).await;
    snapshot(&next, THREAD).await;
    next.clock.advance(30 * 60_000);
    assert_eq!(continuing(&next, THREAD), Some(true), "the gap of a slow handover");
    next.stop().await.unwrap();
}

/// "item 1: the switch is refused only while the goal is continuing — a stale grace lets it through"
#[rt::test(paused)]
async fn the_switch_is_refused_only_while_the_goal_is_continuing() {
    let host = continuing_goal_thread(Default::default()).await;
    assert_eq!(refused(set_identity(&host, THREAD, to_acc2()).await), "COMMAND_REJECTED");
    // The continuation never started: the thread is idle, in the summary's sense and the gate's alike.
    host.clock.advance(60_000 + 1);
    assert_eq!(continuing(&host, THREAD), Some(false));
    set_identity(&host, THREAD, to_acc2()).await.unwrap();
    assert_eq!(head(&host, THREAD).account_id, "acc2");
    host.stop().await.unwrap();
}

/// A live goal whose pause lets the provider end its turn and, with `next_turn`, start another meanwhile.
async fn goal_moving_during_its_pause(next_turn: Option<&'static str>) -> TestHost {
    let slot: Rc<RefCell<Option<TestHost>>> = Rc::default();
    let late = slot.clone();
    let goal_command: ScriptedGoalCommand = Rc::new(move |_, command, _| {
        let host = late.borrow().clone();
        Box::pin(async move {
            if let (HostGoalCommand::Pause, Some(host)) = (command, host) {
                ready(&host).await;
                if let Some(turn_id) = next_turn {
                    running_turn(&host, turn_id).await;
                }
            }
            Ok(GoalCommandResult::default())
        })
    });
    let host = live_goal(Some(goal_command), Default::default()).await;
    *slot.borrow_mut() = Some(host.clone());
    host
}

/// "item 3: a Stop whose turn ends during the pause interrupts the provider's next turn instead"
///
/// The fold still names the user's turn when the Stop is decided; while the pause is asked, the provider ends it and starts its next goal turn.
#[rt::test(paused)]
async fn a_stop_whose_turn_ends_during_the_pause_interrupts_the_providers_next_turn_instead() {
    let host = goal_moving_during_its_pause(Some("codex-goal-3")).await;
    say(&host, THREAD, "more").await;
    assert_eq!(summary(&host, THREAD)["latestTurn"]["turnId"], "turn-2");
    interrupt(&host, "turn-2").await;
    assert_eq!(stop_order(&host), ["goalCommand:pause", "interruptTurn:codex-goal-3"]);
    host.stop().await.unwrap();
}

/// "item 3: a Stop whose turn ends during the pause, with nothing after it, interrupts nothing"
#[rt::test(paused)]
async fn a_stop_whose_turn_ends_during_the_pause_with_nothing_after_it_interrupts_nothing() {
    let host = goal_moving_during_its_pause(None).await;
    say(&host, THREAD, "more").await;
    interrupt(&host, "turn-2").await;
    assert_eq!(stop_order(&host), ["goalCommand:pause"]);
    host.stop().await.unwrap();
}

/// The model each goal command was handed; `null` for none.
fn goal_models(host: &TestHost) -> Vec<Value> {
    host.adapter.goal_command_options.borrow().iter().map(|options| to_value(&options.model_selection)).collect()
}

/// "item 4: the model picked with a goal command reaches the provider, only when it changed"
#[rt::test(paused)]
async fn the_model_picked_with_a_goal_command_reaches_the_provider_only_when_it_changed() {
    let host = continuing_goal_thread(Default::default()).await;
    let other = json!({ "model": "other-model" });
    run(&host, THREAD, "turn", json!({ "input": "/goal ship it", "modelSelection": other })).await;
    assert_eq!(to_value(&snapshot(&host, THREAD).await.head.model_selection), other);
    run(&host, THREAD, "turn", json!({ "input": "/goal", "modelSelection": other })).await;
    say(&host, THREAD, "/goal pause").await;
    assert_eq!(goal_models(&host), [other, Value::Null, Value::Null]);
    host.stop().await.unwrap();
}

/// "the host's own pause never carries a model — only the user's /goal does, and only a changed one"
///
/// A `pause` applies a model when handed one (the Codex adapter), so the pause a Stop sends (on the normal path, a late Stop, or a boundary re-read)
/// must never pass one.
#[rt::test(paused)]
async fn the_hosts_own_pause_never_carries_a_model() {
    let host = continuing_goal_thread(Default::default()).await;
    let other = json!({ "model": "other-model" });
    run(&host, THREAD, "turn", json!({ "input": "/goal ship it", "modelSelection": other })).await;
    push_goal(&host, THREAD, goal_set("active", "set")).await;
    running_turn(&host, "codex-goal-2").await;
    // The normal path: the Stop names the running turn.
    interrupt(&host, "codex-goal-2").await;
    // A late Stop: the goal continues (the provider started another turn).
    push_goal(&host, THREAD, goal_set("active", "resumed")).await;
    running_turn(&host, "codex-goal-3").await;
    interrupt(&host, "codex-goal-2").await;
    assert_eq!(goal_calls(&host.adapter), ["set", "pause", "pause"]);
    assert_eq!(goal_models(&host), [other, Value::Null, Value::Null]);
    host.stop().await.unwrap();
}

/// "item 5: /compact under a continuing goal says to pause the goal"
#[rt::test(paused)]
async fn compact_under_a_continuing_goal_says_to_pause_the_goal() {
    let host = continuing_goal_thread(Default::default()).await;
    running_turn(&host, "codex-goal-2").await;
    for (name, body) in [("compact", json!({})), ("turn", json!({ "input": "/compact" }))] {
        let error = refusal(command(&host, THREAD, name, body).await);
        assert_eq!(error.code, AgentChatErrorCode::CompactionUnavailable);
        assert!(rt::re!(r"pause.*goal", "i").test(&error.message), "{}", error.message);
    }
    host.stop().await.unwrap();
}
