//! Port of packages/api/src/agent-chat/thread-head.test.ts
//!
//! A thread's head: the one derivation the host serves from its fold and the daemon applies to an older host's snapshot.
use super::*;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadActivityItem, ThreadActivityTone, TurnState};
use serde_json::json;
use std::cell::Cell;

thread_local! {
    static COUNTER: Cell<u32> = const { Cell::new(0) };
}

fn message(role: ThreadMessageRole, text: &str, turn_id: Option<&str>) -> ThreadMessageItem {
    let id = COUNTER.with(|counter| {
        counter.set(counter.get() + 1);
        counter.get()
    });
    ThreadMessageItem { turn_id: turn_id.map(Into::into), ..ThreadMessageItem::new(format!("m{id}"), role, text, "t") }
}

fn assistant(text: &str, turn_id: &str) -> ThreadItem {
    message(ThreadMessageRole::Assistant, text, Some(turn_id)).into()
}

fn turn(turn_id: Option<&str>, state: TurnState) -> Turn {
    Turn {
        started_at: Some("t".into()),
        completed_at: (state != TurnState::Running).then(|| "t-done".into()),
        ..Turn::new(turn_id.map(Into::into), state, "t")
    }
}

fn completed(count: usize, prefix: &str) -> Vec<Turn> {
    (0..count).map(|i| turn(Some(&format!("{prefix}{i}")), TurnState::Completed)).collect()
}

fn thread_head(adapter: &str, active_turn_id: Option<&str>) -> ThreadHead {
    rt::json::from_value(json!({
        "id": "th", "projectPath": "", "cwd": "", "title": "", "adapter": adapter, "refId": adapter, "accountId": "", "home": "account",
        "modelSelection": { "model": "" }, "runtimeMode": "auto", "session": { "status": "ready", "activeTurnId": active_turn_id },
        "turnCount": 0, "seq": 0, "createdAt": "", "updatedAt": "",
    }))
    .unwrap()
}

/// What a test's [`ThreadHeadSource`] borrows.
struct Source {
    head: ThreadHead,
    turns: Vec<Turn>,
    items: Vec<ThreadItem>,
    pending: PendingRequests,
}

fn source(turns: &[Turn], items: &[ThreadItem]) -> Source {
    Source { head: thread_head("claude", None), turns: turns.to_vec(), items: items.to_vec(), pending: PendingRequests::default() }
}

impl<'a> From<&'a Source> for ThreadHeadSource<'a> {
    fn from(s: &'a Source) -> Self {
        ThreadHeadSource { head: &s.head, turns: &s.turns, items: &s.items, pending: &s.pending, seq: 42, goal: None }
    }
}

fn reply(reply_chars: usize) -> ThreadHeadQuery {
    ThreadHeadQuery { reply_chars: Some(reply_chars), ..Default::default() }
}

fn strings(ids: &[&str]) -> Option<Vec<String>> {
    Some(ids.iter().map(|id| (*id).to_owned()).collect())
}

/// The head query of these URL parameters.
fn query_of(params: &[(&str, &str)]) -> ThreadHeadQuery {
    thread_head_query_of(|name| params.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned()))
}

/// carries the head, its sequence, the turn counts and the running and settled turns
#[test]
fn carries_the_head_its_sequence_turn_counts_and_the_running_and_settled_turns() {
    let failed = Turn { error_message: Some("boom".into()), ..turn(Some("t2"), TurnState::Failed) };
    let turns = [turn(Some("t1"), TurnState::Completed), turn(Some("t1"), TurnState::Completed), failed, turn(None, TurnState::Pending)];
    let head = thread_head_of(&source(&turns, &[]), &ThreadHeadQuery::default());
    assert_eq!(head.seq, 42);
    assert_eq!(head.head.id, "th");
    assert_eq!(head.started_turn_count, 2, "a duplicate id counts once, a pending turn not at all");
    assert_eq!(head.recent_turns, turns);
    assert_eq!(head.older_turn_count, 0);
    assert_eq!(head.running_turn.as_ref(), Some(&turns[3]), "the latest unsettled turn");
    assert_eq!(head.last_settled_turn, Some(ThreadHeadSettledTurn { turn: turns[2].clone(), ordinal: Some(2) }));
    assert_eq!(head.goal, None);
    assert_eq!(head.interaction_mode, InteractionMode::Default);
    let written = rt::json::to_value(&head);
    assert!(written.get("lastReply").is_none(), "no reply unless asked");
    assert!(written.get("matchedTurns").is_none(), "no lookup unless asked");
}

/// the running turn is the active one, and the interaction mode is the latest steer's
#[test]
fn the_running_turn_is_the_active_one_and_the_mode_is_the_latest_steers() {
    let running = Turn { interaction_mode: Some(InteractionMode::Default), ..turn(Some("t1"), TurnState::Running) };
    let turns = [running, turn(Some("t2"), TurnState::Completed)];
    let steer = ThreadMessageItem { interaction_mode: Some(InteractionMode::Plan), ..message(ThreadMessageRole::User, "plan this", Some("t1")) };
    let s = Source { head: thread_head("claude", Some("t1")), ..source(&turns, &[steer.into()]) };
    let head = thread_head_of(&s, &ThreadHeadQuery::default());
    assert_eq!(head.running_turn.as_ref(), Some(&turns[0]));
    assert_eq!(head.interaction_mode, InteractionMode::Plan);
}

/// recentTurns is bounded and says how many older turns the window holds
#[test]
fn recent_turns_is_bounded_and_says_how_many_older_turns_the_window_holds() {
    let turns = completed(16 + 9, "t");
    let head = thread_head_of(&source(&turns, &[]), &ThreadHeadQuery::default());
    assert_eq!(head.recent_turns.len(), 16);
    assert_eq!(head.recent_turns.last(), turns.last());
    assert_eq!(head.older_turn_count, 9);
    assert_eq!(head.started_turn_count, turns.len() as i64);
    assert_eq!(head.last_settled_turn, Some(ThreadHeadSettledTurn { turn: turns[24].clone(), ordinal: Some(turns.len() as i64) }));
}

/// the last reply leaves out a re-emitted Claude copy, joins the answer and is cut by code points
#[test]
fn the_last_reply_leaves_out_a_re_emitted_copy_joins_the_answer_and_is_cut_by_code_points() {
    let tool = ThreadActivityItem {
        turn_id: Some("t1".into()),
        ..ThreadActivityItem::new("a1", ThreadActivityTone::Info, "tool.completed", json!({ "itemType": "command_execution" }), "2026-01-01T00:00:01.000Z")
    };
    let items = [assistant("Opening.", "t1"), assistant("Answer 😀 tail", "t1"), assistant("Opening.", "t1"), tool.into()];
    let turns = [turn(Some("t1"), TurnState::Completed)];
    let answer = |text: &str, truncated: bool| {
        Some(Some(ThreadHeadReply { turn_id: "t1".into(), text: text.into(), truncated, completed_at: Some("t-done".into()) }))
    };
    let claude = source(&turns, &items);
    assert_eq!(thread_head_of(&claude, &reply(1000)).last_reply, answer("Opening.\n\nAnswer 😀 tail", false));
    // 18 code points: "Opening.\n\nAnswer 😀", the emoji kept whole.
    assert_eq!(thread_head_of(&claude, &reply(18)).last_reply, answer("Opening.\n\nAnswer 😀", true));
    // A Codex thread keeps its repeats.
    let codex = Source { head: thread_head("codex", None), ..source(&turns, &items) };
    assert_eq!(last_reply_of(&codex, 1000).unwrap().text, "Opening.\n\nAnswer 😀 tail\n\nOpening.");
    assert_eq!(thread_head_of(&source(&[turn(Some("t1"), TurnState::Running)], &items), &reply(10)).last_reply, Some(None));
}

/// matchedTurns finds what turns.find finds over the whole window, by turn id or opening message
#[test]
fn matched_turns_finds_what_a_search_of_the_whole_window_finds() {
    let opened = |turn_id: &str, state: TurnState, message_id: &str| Turn { user_message_id: Some(message_id.into()), ..turn(Some(turn_id), state) };
    let first = opened("dup", TurnState::Completed, "msg-a");
    let replayed = opened("dup", TurnState::Pending, "msg-a");
    let live = opened("live", TurnState::Running, "msg-b");
    let mut turns = vec![first.clone()];
    turns.extend(completed(16 + 4, "old-"));
    turns.extend([replayed, live.clone()]);
    let query = ThreadHeadQuery { reply_chars: None, turn_ids: strings(&["dup", "missing"]), message_ids: strings(&["msg-b", "msg-a"]) };
    let head = thread_head_of(&source(&turns, &[]), &query);
    assert_eq!(head.matched_turns, Some(vec![first, live]), "each id's FIRST turn of the window, in window order");
}

/// the query crosses the wire and back; malformed parts name nothing, lists and replies are bounded
#[test]
fn the_query_crosses_the_wire_and_back() {
    let query = ThreadHeadQuery { reply_chars: Some(500), turn_ids: strings(&["a,b", "c d"]), message_ids: strings(&["m/1"]) };
    let params = thread_head_query_params(&query);
    assert_eq!(rt::json::to_value(&params), json!({ "replyChars": "500", "turnIds": "a%2Cb,c%20d", "messageIds": "m%2F1" }));
    assert_eq!(thread_head_query_of(|name| params.get(name).cloned()), query);
    assert!(thread_head_query_params(&ThreadHeadQuery::default()).is_empty());
    assert_eq!(
        query_of(&[("replyChars", "0"), ("turnIds", "%E0%A4%A,,ok"), ("messageIds", "")]),
        ThreadHeadQuery { turn_ids: strings(&["ok"]), ..Default::default() }
    );
    assert_eq!(thread_head_reply_chars(&json!("12x")), None);
    assert_eq!(thread_head_reply_chars(&json!((64_000 + 1).to_string())), Some(64_000));
    let ids = |n: usize| (0..n).map(|i| format!("t{i}")).collect::<Vec<_>>().join(",");
    // Read whole, then refused past the cap, never cut short.
    let over = query_of(&[("turnIds", &ids(64 + 5))]);
    assert_eq!(over.turn_ids.as_ref().map(Vec::len), Some(64 + 5));
    assert!(thread_head_query_problem(&over).unwrap().contains("turnIds names 69 ids"));
    assert!(thread_head_query_problem(&query_of(&[("messageIds", &ids(64 + 1))])).unwrap().contains("messageIds"));
    assert_eq!(thread_head_query_problem(&query_of(&[("turnIds", &ids(64)), ("messageIds", &ids(64))])), None);
}

/// a head's size does not grow with the window: no item and no older turn rides it
#[test]
fn a_heads_size_does_not_grow_with_the_window() {
    let sized = |n: usize| {
        let turns = completed(n, "t");
        let items: Vec<ThreadItem> = turns
            .iter()
            .flat_map(|t| {
                let turn_id = t.turn_id.as_deref();
                [
                    message(ThreadMessageRole::User, &"x".repeat(2_000), turn_id).into(),
                    message(ThreadMessageRole::Assistant, &"y".repeat(2_000), turn_id).into(),
                ]
            })
            .collect();
        rt::str16::len(&rt::json::stringify(&thread_head_of(&source(&turns, &items), &reply(4_000))))
    };
    // Turn ids grow by a digit; nothing else does.
    assert!(sized(2_000).abs_diff(sized(100)) < 200);
}

/// Not in TS, which casts the answer: a host's head with odd or missing fields still reads, and writes back its key order.
#[test]
fn another_versions_head_reads_whatever_its_other_fields_are() {
    let head = json::to_value(&thread_head("claude", None));
    let bare: ThreadHeadResponse = json::from_value(json!({ "head": head })).unwrap();
    assert_eq!((bare.seq, bare.last_reply, bare.matched_turns), (0, None, None));
    let odd: ThreadHeadResponse = json::from_value(json!({
        "head": head, "seq": "7", "pending": null, "goal": 1, "interactionMode": "review", "startedTurnCount": 1.5, "recentTurns": [null, { "turnId": "t1" }],
        "olderTurnCount": null, "runningTurn": 3, "lastSettledTurn": { "turn": { "turnId": "t1" }, "ordinal": "1" },
        "lastReply": { "turnId": "t1", "truncated": 1 }, "matchedTurns": 5, "compacting": true,
    }))
    .unwrap();
    assert_eq!((odd.seq, odd.started_turn_count, odd.recent_turns.len(), odd.compacting), (0, 0, 1, true));
    assert_eq!(odd.last_settled_turn.unwrap().ordinal, None);
    assert_eq!(odd.last_reply.unwrap().unwrap().turn_id, "t1");

    let answer = ThreadHeadResponse { compacting: true, goal_continues_across_turns: true, ..thread_head_of(&source(&[], &[]), &reply(1)) };
    let written = json::to_value(&answer);
    let keys: Vec<&str> = written.as_object().unwrap().keys().map(String::as_str).collect();
    let expected = "head seq pending goal interactionMode startedTurnCount recentTurns olderTurnCount runningTurn lastSettledTurn lastReply compacting \
                    goalContinuesAcrossTurns";
    assert_eq!(keys.join(" "), expected);
    assert_eq!((&written["goal"], &written["runningTurn"], &written["lastReply"]), (&Value::Null, &Value::Null, &Value::Null));
    assert_eq!(json::from_value::<ThreadHeadResponse>(written).unwrap().last_reply, Some(None), "no turn settled yet, which is not `not asked`");
}
