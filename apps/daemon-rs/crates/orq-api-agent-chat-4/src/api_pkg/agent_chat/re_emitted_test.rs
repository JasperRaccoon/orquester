//! Port of packages/api/src/agent-chat/re-emitted.test.ts
//!
//! Hosts before the pre-turn-stream fix flushed a CLI-started Claude turn's opening paragraph AGAIN at `result`, under a
//! new message id (live thread 19976137, seq 38664/38963); `events.ndjson` is never rewritten, so those logs keep the copy.
use super::super::thread::{ThreadActivityItem, ThreadActivityTone};
use super::*;
use serde_json::{Value, json};

const OPENING: &str = "All checks are now clean. I'll close out the ledger.";
const AT: &str = "2026-01-01T00:00:01.000Z";

fn message(role: ThreadMessageRole, text: &str, turn_id: Option<&str>, id: &str) -> ThreadMessageItem {
    ThreadMessageItem { turn_id: turn_id.map(Into::into), ..ThreadMessageItem::new(id, role, text, AT) }
}

fn assistant(text: &str, turn_id: &str, id: &str) -> ThreadItem {
    message(ThreadMessageRole::Assistant, text, Some(turn_id), id).into()
}

fn streaming(text: &str, turn_id: &str, id: &str) -> ThreadItem {
    ThreadMessageItem { streaming: true, ..message(ThreadMessageRole::Assistant, text, Some(turn_id), id) }.into()
}

fn owned(agent_id: &str, text: &str, turn_id: &str, id: &str) -> ThreadItem {
    ThreadMessageItem { agent_id: Some(agent_id.into()), ..message(ThreadMessageRole::Assistant, text, Some(turn_id), id) }.into()
}

fn activity(activity_kind: &str, payload: Value, turn_id: &str) -> ThreadItem {
    ThreadActivityItem {
        turn_id: Some(turn_id.into()),
        ..ThreadActivityItem::new("a1", ThreadActivityTone::Info, activity_kind, payload, AT)
    }
    .into()
}

fn copies(items: &[ThreadItem], owner_agent_id: Option<&str>) -> Vec<String> {
    re_emitted_assistant_copies(items, owner_agent_id).into_iter().collect()
}

const NONE: [&str; 0] = [];

/// only a copy of the turn's OPENING message, at its end: a goal run's rounds may end on the same words
#[test]
fn only_a_copy_of_the_turns_opening_message_at_its_end() {
    // A Claude goal run is one turn of many rounds; two of them can end "All checks pass." Taking the later one would make
    // the round before it the turn's answer. Only the opening paragraph was ever re-emitted, and its copy still goes.
    let items = [
        assistant("Working through the failing checks.", "t1", "m-open"),
        assistant("All checks pass.", "t1", "m-round-1"),
        activity(
            "goal.updated",
            json!({ "goal": { "objective": "Make CI green", "status": "active", "rounds": 1 }, "change": "checked" }),
            "t1",
        ),
        assistant("All checks pass.", "t1", "m-round-2"),
        assistant("Working through the failing checks.", "t1", "m-copy"),
    ];
    assert_eq!(copies(&items, None), ["m-copy"]);
}

/// a repeat of the opening that is not the turn's last message is the agent's own words
#[test]
fn a_repeat_that_is_not_the_turns_last_message_stays() {
    // The copy was flushed at `result`: nothing of its turn ever follows it.
    let items = [
        assistant("Running the tests again.", "t1", "m-first-in-view"),
        activity("tool.completed", json!({ "itemType": "command_execution", "command": "npm test" }), "t1"),
        assistant("Running the tests again.", "t1", "m-again"),
        assistant("All green: 212 passing.", "t1", "m-answer"),
        assistant("Running the tests again.", "t2", "m-next-turn"),
        streaming("Running the tests again.", "t2", "m-streaming"),
    ];
    assert_eq!(
        copies(&items, None),
        NONE,
        "a repeat followed by more of its turn stays, and so does one whose turn is still streaming"
    );
    // Only the LAST message is a candidate: three times the opening's words, and only the third goes.
    let thrice = [assistant("Looking.", "t1", "m-1"), assistant("Looking.", "t1", "m-2"), assistant("Looking.", "t1", "m-3")];
    assert_eq!(copies(&thrice, None), ["m-3"]);
}

/// word for word is the exact text, and the opening is the first FINISHED message with any text
#[test]
fn word_for_word_is_the_exact_text_and_the_opening_is_the_first_finished_with_text() {
    // A whitespace difference is not the same words.
    assert_eq!(copies(&[assistant("Done.", "t1", "m-1"), assistant("Done.\n", "t1", "m-2")], None), NONE);
    // A blank message opens nothing: the turn's opening is the first one that says something.
    let blank_first = [
        assistant("  \n", "t1", "m-blank"),
        assistant("Reading the brief.", "t1", "m-open"),
        assistant("Here is the plan.", "t1", "m-answer"),
        assistant("Reading the brief.", "t1", "m-copy"),
    ];
    assert_eq!(copies(&blank_first, None), ["m-copy"]);
    // A message still streaming opens nothing either; a turn's only finished message is never its own copy.
    assert_eq!(copies(&[streaming("Done.", "t1", "m-live"), assistant("Done.", "t1", "m-only")], None), NONE);
}

/// only the assistant's own messages with a turn count: a user or reasoning row, or a turnless row, is never one
#[test]
fn only_the_assistants_own_messages_with_a_turn_count() {
    let items = [
        assistant("Checking.", "t1", "m-open"),
        message(ThreadMessageRole::Reasoning, "Checking.", Some("t1"), "m-reasoning").into(),
        message(ThreadMessageRole::User, "Checking.", Some("t1"), "m-user").into(),
        message(ThreadMessageRole::Assistant, "Checking.", None, "m-turnless").into(),
    ];
    assert_eq!(copies(&items, None), NONE);
}

/// one author's messages only, in the view asked for: the parent's, or one subagent's
#[test]
fn one_authors_messages_only_in_the_view_asked_for() {
    let items = [
        assistant("Reading the brief.", "t1", "m-parent"),
        owned("ag1", "Reading the brief.", "t1", "m-child"),
        owned("ag1", "Found it.", "t1", "m-child-answer"),
        owned("ag1", "Reading the brief.", "t1", "m-child-copy"),
    ];
    // A subagent saying the parent's words is not a copy of them: the parent's view holds one message.
    assert_eq!(copies(&items, None), NONE);
    // The rule itself reads any author's view: the subagent's own repeat of its opening, at its end.
    assert_eq!(copies(&items, Some("ag1")), ["m-child-copy"]);
    assert_eq!(copies(&items, Some("ag2")), NONE);
    // An empty agentId is the parent's own, as everywhere else.
    let blank_owner = [
        owned("", OPENING, "t1", "m-open"),
        assistant("Done.", "t1", "m-final"),
        owned("", OPENING, "t1", "m-copy"),
    ];
    assert_eq!(copies(&blank_owner, None), ["m-copy"]);
}

/// a copy is found per turn, in each turn it closes
#[test]
fn a_copy_is_found_per_turn_in_each_turn_it_closes() {
    let items = [
        assistant("Picking up the subagent's result.", "t1", "t1-open"),
        assistant("Merged.", "t1", "t1-answer"),
        assistant("Picking up the subagent's result.", "t1", "t1-copy"),
        assistant("Another result came in.", "t2", "t2-open"),
        assistant("Filed.", "t2", "t2-answer"),
        assistant("Another result came in.", "t2", "t2-copy"),
    ];
    let mut found = copies(&items, None);
    found.sort();
    assert_eq!(found, ["t1-copy", "t2-copy"]);
}
