//! Port of packages/api/src/agent-chat/idle-compaction.test.ts
use super::*;
use orq_api_agent_chat_1::api_pkg::agent_chat::goal::AgentGoalStatus;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{LatestTurnSummary, ThreadActivityTone, ThreadMessageItem};
use crate::api_pkg::agent_chat::wire::{AgentChatGoalSummary, BackgroundLiveness};
use serde_json::{Value, json};
use std::cell::Cell;

const EXPIRES: &str = "2026-10-22T11:00:00.000Z";

fn expires_ms() -> i64 {
    date::parse_ms(EXPIRES).unwrap()
}

thread_local! {
    static SEQ: Cell<i64> = const { Cell::new(0) };
}

fn stamp() -> (i64, String) {
    let seq = SEQ.get() + 1;
    SEQ.set(seq);
    (seq, date::iso(date::utc(2026, 9, 22, 10, 0, seq, 0)))
}

fn activity(activity_kind: &str, payload: Value) -> ThreadActivityItem {
    let (seq, at) = stamp();
    ThreadActivityItem {
        summary: "row".into(),
        turn_id: Some("t1".into()),
        ..ThreadActivityItem::new(format!("a{seq}"), ThreadActivityTone::Info, activity_kind, payload, at)
    }
}

fn row(activity_kind: &str) -> ThreadItem {
    activity(activity_kind, json!({})).into()
}

fn usage_with(used_tokens: i64, extra: Value) -> ThreadActivityItem {
    let mut payload = json!({ "usedTokens": used_tokens, "maxTokens": 1_000_000 });
    json::spread(payload.as_object_mut().unwrap(), &extra);
    activity("context-window.updated", payload)
}

fn usage(used_tokens: i64) -> ThreadItem {
    usage_with(used_tokens, json!({ "promptCacheTtlMs": 3_600_000, "promptCacheExpiresAt": EXPIRES })).into()
}

fn user(text: &str) -> ThreadMessageItem {
    let (seq, at) = stamp();
    ThreadMessageItem { turn_id: Some("t1".into()), ..ThreadMessageItem::new(format!("m{seq}"), ThreadMessageRole::User, text, at) }
}

fn message(text: &str) -> ThreadItem {
    user(text).into()
}

fn turn(turn_id: Option<&str>, state: TurnState) -> Turn {
    Turn {
        started_at: Some("2026-10-22T10:00:00.000Z".into()),
        completed_at: (state != TurnState::Running).then(|| "2026-10-22T10:01:00.000Z".into()),
        ..Turn::new(turn_id.map(Into::into), state, "2026-10-22T10:00:00.000Z")
    }
}

fn turns() -> Vec<Turn> {
    vec![turn(Some("t0"), TurnState::Completed), turn(Some("t1"), TurnState::Completed)]
}

fn candidate(used_tokens: i64) -> IdleCompactionCandidate {
    IdleCompactionCandidate {
        turn_id: "t1".into(),
        used_tokens,
        prompt_cache_expires_at: EXPIRES.into(),
        prompt_cache_ttl_ms: Some(3_600_000),
    }
}

fn of(items: &[ThreadItem]) -> Option<IdleCompactionCandidate> {
    idle_compaction_candidate_of(items, &turns())
}

/// the candidate is the latest completed turn with the newest reading's cache expiry
#[test]
fn the_candidate_is_the_latest_completed_turn() {
    let items = [message("hello"), usage(150_000), usage(250_000), row("tool.completed")];
    assert_eq!(of(&items), Some(candidate(250_000)));
}

/// no candidate unless the latest turn completed
#[test]
fn no_candidate_unless_the_latest_turn_completed() {
    let items = [message("hello"), usage(250_000)];
    for state in [TurnState::Running, TurnState::Pending, TurnState::Failed, TurnState::Interrupted, TurnState::Cancelled] {
        assert_eq!(idle_compaction_candidate_of(&items, &[turn(Some("t1"), state)]), None, "{state}");
    }
    assert_eq!(idle_compaction_candidate_of(&items, &[]), None);
    assert_eq!(idle_compaction_candidate_of(&items, &[turn(None, TurnState::Completed)]), None);
}

/// never a compaction of a compaction: the newest user message is /compact
#[test]
fn never_a_compaction_of_a_compaction() {
    assert_eq!(of(&[message("hi"), usage(250_000), message("  /COMPACT ")]), None);
    assert_eq!(of(&[message("/compact"), usage(250_000)]), None);
    // An older /compact does not count; nor does a subagent's message.
    assert_ne!(of(&[message("/compact"), message("next"), usage(250_000)]), None);
    let sub = ThreadMessageItem { agent_id: Some("sub".into()), ..user("/compact") };
    assert_ne!(of(&[message("next"), usage(250_000), sub.into()]), None);
}

/// a reading without an expiry (served whole from cache, or not Claude) leaves the expiry unknown
#[test]
fn a_reading_without_an_expiry_is_unknown() {
    assert_eq!(of(&[message("hi"), usage_with(250_000, json!({})).into()]), None);
    assert_eq!(of(&[message("hi"), usage_with(250_000, json!({ "promptCacheExpiresAt": "soon" })).into()]), None);
    assert_eq!(of(&[message("hi")]), None);
}

/// a restarted session's own context read (outside any turn) keeps the last request's expiry
#[test]
fn a_restarted_sessions_read_keeps_the_expiry() {
    let restart_read: ThreadItem = ThreadActivityItem { turn_id: None, ..usage_with(251_000, json!({})) }.into();
    assert_eq!(of(&[message("hi"), usage(250_000), restart_read.clone()]), Some(candidate(251_000)));
    // Inside a turn, a reading without an expiry is a request that wrote no cache: unknown.
    assert_eq!(of(&[message("hi"), usage(250_000), usage_with(251_000, json!({})).into()]), None);
    // Out-of-turn reads alone name no expiry.
    assert_eq!(of(&[message("hi"), restart_read.clone()]), None);
    // A switch between the request and the restart still voids it.
    assert_eq!(of(&[message("hi"), usage(250_000), row("session.identity-changed"), restart_read]), None);
}

/// a subagent's reading is not the conversation's
#[test]
fn a_subagents_reading_is_not_the_conversations() {
    let sub = usage_with(10_000, json!({ "promptCacheExpiresAt": EXPIRES, "agentId": "sub" }));
    let sub = ThreadActivityItem { agent_id: Some("sub".into()), ..sub };
    assert_eq!(of(&[message("hi"), usage(250_000), sub.into()]).unwrap().used_tokens, 250_000);
}

/// a compaction, an account switch or a profile switch after the reading voids it
#[test]
fn a_switch_after_the_reading_voids_it() {
    for kind in ["context-compaction", "session.identity-changed", "session.profile-changed"] {
        assert_eq!(of(&[message("hi"), usage(250_000), row(kind)]), None, "{kind}");
    }
    // Before the reading they do not matter.
    assert_ne!(of(&[message("hi"), row("session.identity-changed"), usage(250_000)]), None);
}

fn latest(turn_id: &str, state: TurnState) -> Option<Option<LatestTurnSummary>> {
    Some(Some(LatestTurnSummary { turn_id: Some(turn_id.into()), state, started_at: None, completed_at: None, origin: rt::Origin::new() }))
}

fn tab(change: impl FnOnce(&mut IdleCompactionTab)) -> IdleCompactionTab {
    let mut tab = IdleCompactionTab {
        id: "s1".into(),
        fields: AgentChatSessionSummaryFields {
            has_pending_approvals: Some(false),
            has_pending_user_input: Some(false),
            has_actionable_proposed_plan: Some(false),
            background_liveness: Some(None),
            latest_turn: latest("t1", TurnState::Completed),
            chat_session_status: Some(ThreadSessionStatus::Ready),
            goal: Some(None),
            ..Default::default()
        },
        ..Default::default()
    };
    change(&mut tab);
    tab
}

fn idle_tab() -> IdleCompactionTab {
    tab(|_| {})
}

fn merge(parent_session_id: &str, state: PendingMergeBackState) -> Option<Vec<IdleCompactionTabMerge>> {
    Some(vec![IdleCompactionTabMerge { parent_session_id: parent_session_id.into(), state }])
}

fn lineage(relation: ThreadLineageRelation) -> Option<IdleCompactionTabLineage> {
    Some(IdleCompactionTabLineage { relation })
}

fn goal(status: AgentGoalStatus, continuing: bool) -> Option<Option<AgentChatGoalSummary>> {
    Some(Some(AgentChatGoalSummary { objective: "x".into(), status, continuing }))
}

/// the window is the two minutes before the cache expires, for 1h and 5m lifetimes alike
#[test]
fn the_window_is_the_two_minutes_before_expiry() {
    let (expires, due) = (expires_ms(), candidate(250_000));
    assert_eq!(
        idle_compaction_window(&idle_tab(), Some(&due), expires - 30 * 60_000),
        Some(IdleCompactionWindow { turn_id: "t1".into(), start_ms: expires - IDLE_COMPACTION_LEAD_MS, end_ms: expires })
    );
    assert_eq!(IDLE_COMPACTION_LEAD_MS, 120_000);
    // Inside the window: still due.
    assert_ne!(idle_compaction_window(&idle_tab(), Some(&due), expires - 1), None);
    // At or past the expiry: the cache is gone, nothing to save.
    assert_eq!(idle_compaction_window(&idle_tab(), Some(&due), expires), None);
    assert_eq!(idle_compaction_window(&idle_tab(), Some(&due), expires + 60_000), None);
}

/// every guard keeps the window shut
#[test]
fn every_guard_keeps_the_window_shut() {
    let now = expires_ms() - 10 * 60_000;
    let due = || Some(candidate(250_000));
    let shut = [
        ("no candidate", idle_tab(), None),
        ("under 200k tokens", idle_tab(), Some(candidate(IDLE_COMPACTION_MIN_TOKENS - 1))),
        ("a delegate (subagent) chat", tab(|t| t.lineage = lineage(ThreadLineageRelation::Delegate)), due()),
        ("a workflow's chat", tab(|t| t.workflow_owned = Some(true)), due()),
        ("a newer turn", tab(|t| t.latest_turn = latest("t2", TurnState::Completed)), due()),
        ("a turn running", tab(|t| t.latest_turn = latest("t1", TurnState::Running)), due()),
        ("no turn", tab(|t| t.latest_turn = Some(None)), due()),
        ("session starting", tab(|t| t.chat_session_status = Some(ThreadSessionStatus::Starting)), due()),
        ("session running", tab(|t| t.chat_session_status = Some(ThreadSessionStatus::Running)), due()),
        ("a pending approval", tab(|t| t.has_pending_approvals = Some(true)), due()),
        ("a pending question", tab(|t| t.has_pending_user_input = Some(true)), due()),
        ("a plan to implement", tab(|t| t.has_actionable_proposed_plan = Some(true)), due()),
        ("background work", tab(|t| t.background_liveness = Some(Some(BackgroundLiveness::Working))), due()),
        ("a watch loop", tab(|t| t.background_liveness = Some(Some(BackgroundLiveness::Monitoring))), due()),
        ("a continuing goal", tab(|t| t.goal = goal(AgentGoalStatus::Active, true)), due()),
        ("a queued merge for it", tab(|t| t.pending_merges = merge("s1", PendingMergeBackState::Queued)), due()),
    ];
    for (why, input, candidate) in shut {
        assert_eq!(idle_compaction_window(&input, candidate.as_ref(), now), None, "{why}");
    }
    // Exactly at the minimum is enough; a merge this chat sent its parent, a failed one, a fork and a paused goal do not hold
    // it.
    let open = [
        ("200k tokens", idle_tab(), Some(candidate(IDLE_COMPACTION_MIN_TOKENS))),
        ("its own merge to the parent", tab(|t| t.pending_merges = merge("p", PendingMergeBackState::Queued)), due()),
        ("a failed merge", tab(|t| t.pending_merges = merge("s1", PendingMergeBackState::Failed)), due()),
        ("a fork", tab(|t| t.lineage = lineage(ThreadLineageRelation::Fork)), due()),
        ("a paused goal", tab(|t| t.goal = goal(AgentGoalStatus::Paused, false)), due()),
        ("a stopped session", tab(|t| t.chat_session_status = Some(ThreadSessionStatus::Stopped)), due()),
    ];
    for (why, input, candidate) in open {
        assert_ne!(idle_compaction_window(&input, candidate.as_ref(), now), None, "{why}");
    }
}
