//! Port of apps/daemon/src/agent-host/adapters/codex/completion-output.test.ts
//!
//! A command's completion keeps its whole output, bounded (plan `2026-09-24-follow-ups-adapters-output-composer-history`, Task 3).
//!
//! Codex delivers a command's output whole in `item/completed.aggregatedOutput`. `data.item.aggregatedOutput` keeps it, where every reader of a
//! command's output already looks, up to 64 KiB of UTF-8. Past that the stored text is its head, cut on a character boundary, and the row
//! says so (`payload.truncated`), so `read_tool_output` reads the call's streamed join instead of answering a cut text as the whole output.
use super::super::history::project_codex_history;
use super::super::test_support::{command_item, payload, type_of};
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ThreadSnapshot, ProviderThreadTurnSnapshot};

const CAP: usize = 64 * 1024;

/// "the bound is exact: 64 KiB is whole, a byte more is cut, and a character never straddles it"
#[test]
fn the_bound_is_exact() {
    let at = |output: &str| {
        let classified = classify_item(&command_item("call_1", "completed", Some(output)), None);
        let stored = classified.data.as_ref().and_then(|data| data["item"]["aggregatedOutput"].as_str()).map(str::to_owned);
        (stored, classified.truncated)
    };
    let cap = "a".repeat(CAP);
    assert!(at(&cap) == (Some(cap.clone()), false));
    assert!(at(&format!("{cap}b")) == (Some(cap), true));
    // A 4-byte character with 2 bytes of room left is not stored at all.
    let short = "a".repeat(CAP - 2);
    assert!(at(&format!("{short}😀")) == (Some(short), true));
    // No output, nothing stored: a declined command has none.
    let declined = classify_item(&command_item("call_1", "declined", None), None);
    assert!(declined.data.is_none_or(|data| data.get("item").is_none()));
    assert!(!declined.truncated);
}

/// "a replayed command keeps its output too, bounded and marked the same way"
#[test]
fn a_replayed_command_keeps_its_output() {
    let (whole, long) = ("done\n", "y".repeat(CAP + 10));
    let items = vec![command_item("c1", "completed", Some(whole)), command_item("c2", "completed", Some(&long))];
    let turn = ProviderThreadTurnSnapshot { id: "turn-1".to_owned(), items };
    let drafts = project_codex_history(&ThreadSnapshot { thread_id: "t".to_owned(), turns: vec![turn] });
    let rows: Vec<(usize, Option<bool>)> = drafts
        .iter()
        .filter(|draft| type_of(draft) == "item.completed")
        .map(payload)
        .map(|payload| (payload["data"]["item"]["aggregatedOutput"].as_str().unwrap().len(), payload["truncated"].as_bool()))
        .collect();
    assert_eq!(rows, [(whole.len(), None), (CAP, Some(true))]);
}
