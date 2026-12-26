//! Port of packages/api/src/agent-chat/usage-limit.test.ts
use super::*;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadActivityItem, ThreadActivityTone, ThreadMessageItem};
use serde_json::{Value, json};
use std::cell::Cell;

thread_local! {
    static CLOCK: Cell<i64> = const { Cell::new(0) };
}

fn tick() -> i64 {
    CLOCK.set(CLOCK.get() + 1);
    CLOCK.get()
}

fn at() -> String {
    date::iso(date::utc(2026, 9, 20, 10, 0, tick(), 0))
}

fn activity(activity_kind: &str, payload: Value) -> ThreadActivityItem {
    let stamp = at();
    let tone = if activity_kind == "runtime.error" { ThreadActivityTone::Error } else { ThreadActivityTone::Info };
    ThreadActivityItem {
        summary: "row".into(),
        turn_id: Some("t1".into()),
        ..ThreadActivityItem::new(format!("a{}", CLOCK.get()), tone, activity_kind, payload, stamp)
    }
}

fn row(activity_kind: &str, payload: Value) -> ThreadItem {
    activity(activity_kind, payload).into()
}

fn sub(agent_id: &str, activity_kind: &str, payload: Value) -> ThreadItem {
    ThreadActivityItem { agent_id: Some(agent_id.into()), ..activity(activity_kind, payload) }.into()
}

fn said(role: ThreadMessageRole) -> ThreadMessageItem {
    ThreadMessageItem { turn_id: Some("t1".into()), ..ThreadMessageItem::new(format!("m{}", tick()), role, "hi", "") }
}

fn user() -> ThreadItem {
    said(ThreadMessageRole::User).into()
}

fn assistant() -> ThreadItem {
    said(ThreadMessageRole::Assistant).into()
}

fn turn(turn_id: &str, state: TurnState, requested_at: &str) -> Turn {
    Turn {
        started_at: Some(requested_at.into()),
        completed_at: (state != TurnState::Running).then(|| requested_at.into()),
        ..Turn::new(Some(turn_id.into()), state, requested_at)
    }
}

fn limit_row() -> ThreadItem {
    row("runtime.error", json!({ "message": "Usage limit reached", "reason": "usage_limit", "resetsAt": "2026-10-20T15:40:00Z" }))
}

/// a failed turn's usage-limit row is the notice, with its reset
#[test]
fn a_failed_turns_limit_row_is_the_notice() {
    let start = at();
    let items = [user(), assistant(), limit_row()];
    assert_eq!(
        usage_limit_notice_of(&items, &[turn("t1", TurnState::Failed, &start)]),
        Some(ThreadUsageLimitNotice {
            activity_id: items[2].id().into(),
            turn_id: Some("t1".into()),
            resets_at: Some("2026-10-20T15:40:00.000Z".into()),
            message: "Usage limit reached".into(),
            at: items[2].created_at().into(),
            parked: false,
            kind: None,
        })
    );
}

/// a parked (still running) turn is reported as parked
#[test]
fn a_parked_turn_is_reported_as_parked() {
    let start = at();
    let items = [user(), row("runtime.warning", json!({ "message": "Claude usage limit reached.", "reason": "usage_limit" }))];
    let notice = usage_limit_notice_of(&items, &[turn("t1", TurnState::Running, &start)]).unwrap();
    assert!(notice.parked);
    assert_eq!(notice.resets_at, None);
}

/// the user speaking after the limit clears it
#[test]
fn the_user_speaking_clears_it() {
    let start = at();
    let next = ThreadMessageItem { turn_id: Some("t2".into()), ..said(ThreadMessageRole::User) };
    assert_eq!(usage_limit_notice_of(&[limit_row(), next.into()], &[turn("t1", TurnState::Failed, &start)]), None);
}

/// progress after a parked limit (the turn went on by itself) clears it
#[test]
fn progress_after_a_parked_limit_clears_it() {
    let start = at();
    let running = [turn("t1", TurnState::Running, &start)];
    assert_eq!(usage_limit_notice_of(&[user(), limit_row(), assistant()], &running), None);
    assert_eq!(usage_limit_notice_of(&[user(), limit_row(), row("tool.started", json!({ "title": "Bash" }))], &running), None);
}

/// background subagents finishing their work after the limit never clear it (two chats on one account)
#[test]
fn background_subagents_never_clear_it() {
    let start = at();
    let running = [turn("t1", TurnState::Running, &start)];
    let limit = json!({ "message": "Claude usage limit reached.", "reason": "usage_limit" });
    let warning = row("runtime.warning", limit);
    // What the live log held after the limit: subagents finishing calls they had started before it, their task rows, and later
    // one subagent's task failing.
    let items = vec![
        user(),
        warning.clone(),
        sub("sub-1", "tool.completed", json!({ "title": "Bash" })),
        sub("sub-1", "tool.output", json!({ "chunk": "ok" })),
        sub("sub-2", "tool.updated", json!({ "title": "Read" })),
        sub("sub-2", "tool.started", json!({ "title": "Grep" })),
        sub("sub-2", "tool.completed", json!({ "title": "Grep" })),
        sub("sub-1", "task.completed", json!({ "status": "completed" })),
        // The owner named on the payload only counts the same.
        row("tool.completed", json!({ "title": "Edit", "agentId": "sub-3" })),
        ThreadMessageItem { agent_id: Some("sub-2".into()), ..said(ThreadMessageRole::Assistant) }.into(),
        sub("sub-2", "task.completed", json!({ "status": "failed", "message": "Claude usage limit reached.", "reason": "usage_limit" })),
    ];
    let notice = usage_limit_notice_of(&items, &running).unwrap();
    assert_eq!(notice.activity_id, warning.id(), "the main thread's own limit, still standing");
    assert!(notice.parked);

    // The main agent's own progress after it still clears it.
    for progress in [row("tool.started", json!({ "title": "Bash" })), assistant()] {
        assert_eq!(usage_limit_notice_of(&[items.clone(), vec![progress]].concat(), &running), None);
    }
}

/// a newer turn that started after the limit (no user message) clears it
#[test]
fn a_newer_turn_clears_it() {
    let first = at();
    let limit = limit_row();
    let later = at();
    let turns = [turn("t1", TurnState::Failed, &first), turn("t2", TurnState::Running, &later)];
    assert_eq!(usage_limit_notice_of(&[limit], &turns), None);
}

/// an auth failure, an unrelated warning and a subagent's user message are not limits nor stops
#[test]
fn an_auth_failure_is_not_a_limit() {
    let start = at();
    let failed = [turn("t1", TurnState::Failed, &start)];
    assert_eq!(usage_limit_notice_of(&[row("runtime.error", json!({ "message": "x", "reason": "auth" }))], &failed), None);
    let items = [
        limit_row(),
        ThreadMessageItem { agent_id: Some("sub-1".into()), ..said(ThreadMessageRole::User) }.into(),
        row("runtime.warning", json!({ "message": "stderr" })),
    ];
    assert_eq!(usage_limit_notice_of(&items, &failed).unwrap().activity_id, items[0].id());
}

/// a legacy row without a reason is read by its documented prefix
#[test]
fn a_legacy_row_is_read_by_its_prefix() {
    let start = at();
    let legacy = row("runtime.warning", json!({ "message": "Grok usage limit reached. Try again later." }));
    let notice = usage_limit_notice_of(std::slice::from_ref(&legacy), &[turn("t1", TurnState::Completed, &start)]).unwrap();
    assert_eq!(notice.activity_id, legacy.id());
}

/// no rows, no notice
#[test]
fn no_rows_no_notice() {
    assert_eq!(usage_limit_notice_of(&[], &[]), None);
}

/// a provider's capacity failure is reported as an overloaded notice; a newer usage limit wins
#[test]
fn a_capacity_failure_is_an_overloaded_notice() {
    let start = at();
    let failed = [turn("t1", TurnState::Failed, &start)];
    let overloaded = row(
        "runtime.error",
        json!({ "message": "Selected model is at capacity.", "class": "provider_error", "reason": "overloaded" }),
    );
    let items = vec![user(), overloaded.clone()];
    assert_eq!(
        usage_limit_notice_of(&items, &failed),
        Some(ThreadUsageLimitNotice {
            activity_id: overloaded.id().into(),
            turn_id: Some("t1".into()),
            resets_at: None,
            message: "Selected model is at capacity.".into(),
            at: overloaded.created_at().into(),
            parked: false,
            kind: Some(UsageLimitKind::Overloaded),
        })
    );
    let newer = limit_row();
    let limited = usage_limit_notice_of(&[items.clone(), vec![newer.clone()]].concat(), &failed).unwrap();
    assert_eq!(limited.activity_id, newer.id());
    assert_eq!(limited.kind, None);
    assert_eq!(usage_limit_notice_of(&[items, vec![user()]].concat(), &failed), None, "the user spoke after it");
}

/// the usage-limit continue message is recognised in this build's wording and in older logs' wording
#[test]
fn the_continue_message_is_recognised() {
    assert!(is_usage_limit_continue_message(USAGE_LIMIT_CONTINUE_MESSAGE));
    assert!(is_usage_limit_continue_message("Continue where you left off.\n"), "an older build's message");
    assert!(!is_usage_limit_continue_message("Continue where you left off. Then push."), "the user's own text");
}

/// Not in the TS suite: TS only casts the state on a session summary, so an odd field costs itself, never the limit.
#[test]
fn an_odd_field_does_not_lose_the_recovery_state() {
    let read = |value: Value| rt::json::from_value::<ChatUsageLimitState>(value).unwrap();
    let state = read(json!({ "noticeId": "n", "resetAt": 5, "parked": true, "autoResume": "soon", "action": { "kind": "teleport" }, "kind": "melted" }));
    assert_eq!((state.notice_id.as_str(), state.reset_at, state.parked), ("n", None, true));
    assert_eq!((state.auto_resume, state.action, state.kind), (ChatAutoResumeStatus::Off, None, None));
    let state = read(json!({ "noticeId": "n", "autoResume": "armed", "action": { "kind": "switch", "commandId": "c", "accountId": 1 } }));
    let action = state.action.unwrap();
    assert_eq!((state.auto_resume, action.kind, action.command_id.as_str()), (ChatAutoResumeStatus::Armed, ChatUsageLimitActionKind::Switch, "c"));
    assert_eq!(action.account_id, None);
}
