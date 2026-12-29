//! Port of packages/api/src/agent-chat/delegation.test.ts
use super::*;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadActivityItem, ThreadMessageItem, TurnState};
use orq_api_agent_chat_5::api_pkg::agent_chat::thread_tools::{
    BuildThreadMessageInput, THREAD_MESSAGE_OVERHEAD_CHARS, ThreadMessageOrigin, build_thread_message, is_thread_authored_message,
    parse_thread_message,
};
use serde_json::json;

fn turn(turn_id: &str, state: TurnState) -> Turn {
    Turn {
        started_at: Some("2026-10-20T10:00:01.000Z".into()),
        completed_at: (state != TurnState::Running).then(|| "2026-10-20T10:00:09.000Z".into()),
        ..Turn::new(Some(turn_id.into()), state, "2026-10-20T10:00:00.000Z")
    }
}

fn message(id: &str, role: ThreadMessageRole, text: &str, turn_id: &str) -> ThreadMessageItem {
    ThreadMessageItem { turn_id: Some(turn_id.into()), updated_at: format!("u-{id}"), ..ThreadMessageItem::new(id, role, text, "t") }
}

fn say(id: &str, role: ThreadMessageRole, text: &str, turn_id: &str) -> ThreadItem {
    message(id, role, text, turn_id).into()
}

fn tool(id: &str, summary: &str, turn_id: &str) -> ThreadItem {
    ThreadActivityItem {
        summary: summary.into(),
        turn_id: Some(turn_id.into()),
        updated_at: format!("u-{id}"),
        ..ThreadActivityItem::new(id, ThreadActivityTone::Tool, "tool.completed", json!({}), "t")
    }
    .into()
}

fn preview(kind: DelegatePreviewKind, text: &str, at: &str) -> Option<DelegatePreview> {
    Some(DelegatePreview { kind, text: text.into(), at: at.into() })
}

// --- a delegated child's preview ---

/// is the settled turn's answer, else its error
#[test]
fn preview_is_the_settled_answer_else_its_error() {
    let items = [
        say("u1", ThreadMessageRole::User, "Do it", "t1"),
        say("a1", ThreadMessageRole::Assistant, "All  done:\n\n- three files", "t1"),
    ];
    assert_eq!(
        delegate_preview_of(&items, &[turn("t1", TurnState::Completed)]),
        preview(DelegatePreviewKind::Result, "All done: - three files", "2026-10-20T10:00:09.000Z")
    );
    let failed = Turn { error_message: Some("quota exceeded".into()), ..turn("t1", TurnState::Failed) };
    assert_eq!(delegate_preview_of(&[], &[failed]).unwrap().text, "quota exceeded");
    assert_eq!(delegate_preview_of(&[], &[turn("t1", TurnState::Interrupted)]), None);
    assert_eq!(delegate_preview_of(&[], &[]), None);
}

/// is the running turn's latest word or tool row — never a subagent's, never an earlier turn's
#[test]
fn preview_is_the_running_turns_latest_word() {
    let items = [
        say("a0", ThreadMessageRole::Assistant, "old answer", "t0"),
        say("u1", ThreadMessageRole::User, "Go", "t1"),
        say("a1", ThreadMessageRole::Assistant, "Reading the parser first.", "t1"),
        tool("x1", "Ran pnpm test", "t1"),
        ThreadMessageItem { agent_id: Some("sub".into()), ..message("s1", ThreadMessageRole::Assistant, "subagent chatter", "t1") }.into(),
    ];
    let turns = [turn("t0", TurnState::Completed), turn("t1", TurnState::Running)];
    assert_eq!(delegate_preview_of(&items, &turns), preview(DelegatePreviewKind::Progress, "Ran pnpm test", "u-x1"));
    // Nothing of the running turn yet: no preview (the old turn's answer is not this turn's word).
    assert_eq!(delegate_preview_of(&items[..2], &turns), None);
}

/// cuts to the preview length on one line
#[test]
fn cuts_to_the_preview_length_on_one_line() {
    let cut = compact_preview_text(&format!("{} end", "a".repeat(400)), DELEGATE_PREVIEW_CHARS);
    assert_eq!(str16::len(&cut), 280);
    assert!(cut.ends_with('…'));
    assert_eq!(compact_preview_text("  short \n text ", DELEGATE_PREVIEW_CHARS), "short text");
    assert_eq!(compact_preview_text("   ", DELEGATE_PREVIEW_CHARS), "");
}

/// reads a view off the wire field-wise
#[test]
fn reads_a_view_off_the_wire_field_wise() {
    assert_eq!(
        parse_delegate_view(&json!({ "model": "gpt-5", "preview": { "kind": "progress", "text": "x", "at": "t" } })),
        Some(DelegateView { model: Some("gpt-5".into()), preview: preview(DelegatePreviewKind::Progress, "x", "t") })
    );
    assert_eq!(
        parse_delegate_view(&json!({ "model": 7, "preview": { "kind": "other", "text": "x", "at": "t" } })),
        Some(DelegateView { model: None, preview: None })
    );
    assert_eq!(parse_delegate_view(&json!("nope")), None);
    let long = parse_delegate_view(&json!({ "model": format!("{}😀", "m".repeat(199)) })).unwrap();
    assert_eq!(long.model, Some("m".repeat(199)), "never half a character");
}

// --- the stop cascade's cause ---

/// reads field-wise and drops anything that is not one
#[test]
fn a_cause_reads_field_wise() {
    assert_eq!(
        parse_interrupt_cause(&json!({ "kind": "parent-stopped", "parentSessionId": "p", "parentTitle": " Main\nchat ", "action": "closed" })),
        Some(InterruptCause { parent_session_id: "p".into(), parent_title: "Main chat".into(), action: DelegateStopAction::Closed })
    );
    assert_eq!(parse_interrupt_cause(&json!({ "kind": "parent-stopped", "parentSessionId": "p", "action": "exploded" })), None);
    assert_eq!(parse_interrupt_cause(&json!({ "kind": "other", "parentSessionId": "p", "action": "closed" })), None);
    assert_eq!(parse_interrupt_cause(&Value::Null), None);
}

// --- the attention notice ---

/// names the child, quotes the request and says what the parent can do
#[test]
fn the_notice_names_the_child_and_quotes_the_request() {
    let notice = |title, request_id, kind, quote: &str| {
        delegate_attention_notice_text(DelegateAttentionNoticeInput { title, session_id: "c1", request_id, kind, quote })
    };
    let question = notice("Task: docs", "q1", DelegateAttentionKind::Question, "Which\nformat?");
    assert!(question.contains("\"Task: docs\""));
    assert!(question.contains("\"Which format?\""));
    assert!(question.contains("respond_to_request {sessionId: \"c1\", requestId: \"q1\""));
    let approval = notice("Task: docs", "a1", DelegateAttentionKind::Approval, "rm -rf build");
    assert!(approval.contains("rm -rf build"));
    assert!(!approval.contains("respond_to_request"), "an approval is a person's to decide");
    let secret = notice("Task: docs", "secret:s1", DelegateAttentionKind::Secret, "GITHUB_TOKEN");
    assert!(secret.contains("GITHUB_TOKEN"));
    let long = notice("T", "q", DelegateAttentionKind::Question, &"x".repeat(2_000));
    assert!(str16::len(&long) < 1_000, "the quote is cut short");
}

/// rides an attention header that parses back, with a thread-authored chip
#[test]
fn the_notice_rides_an_attention_header() {
    let input = build_thread_message(BuildThreadMessageInput {
        from_session_id: Some("c1"),
        from_project: Some("ws/p"),
        ..BuildThreadMessageInput::new(ThreadMessageOrigin::Attention, "Task: docs", "Blocked.")
    });
    let parsed = parse_thread_message(&input).unwrap();
    assert_eq!(parsed.origin, ThreadMessageOrigin::Attention);
    assert_eq!(parsed.from_title, "Task: docs");
    assert_eq!(parsed.from_session_id.as_deref(), Some("c1"));
    assert_eq!(parsed.body, "Blocked.");
    assert!(str16::len(&input) - "Blocked.".len() <= THREAD_MESSAGE_OVERHEAD_CHARS);
    assert!(is_thread_authored_message(Some(&[delegate_attention_context("c1")])));
}

/// Not in TS: the exact texts.
#[test]
fn the_exact_wording() {
    let notice = |title, kind, quote| {
        delegate_attention_notice_text(DelegateAttentionNoticeInput { title, session_id: "c1", request_id: "q1", kind, quote })
    };
    let after = "It stays blocked until then; its final reply still comes back to you automatically.";
    assert_eq!(
        notice(" ", DelegateAttentionKind::Question, ""),
        format!(
            "Your delegated task \"Untitled\" is blocked: it asked its user a question.\nIf you can answer from what you know, call respond_to_request {{sessionId: \"c1\", requestId: \"q1\", answers: {{…}}}}; otherwise ask your user.\n{after}"
        )
    );
    assert_eq!(
        notice("T", DelegateAttentionKind::Approval, "ls"),
        format!(
            "Your delegated task \"T\" is blocked waiting for its user to approve: ls.\nOnly a person can decide an approval: ask your user to open \"T\" and decide it.\n{after}"
        )
    );
    assert_eq!(
        notice("T", DelegateAttentionKind::Secret, "K"),
        format!(
            "Your delegated task \"T\" is blocked waiting for its user to provide a secret (K).\nOnly your user can provide it: ask them to open \"T\" and enter it there.\n{after}"
        )
    );
    assert_eq!(stop_cascaded_summary(DelegateStopAction::Closed, " A\nB "), "Stopped because “A B” was closed");
    assert_eq!(stop_cascaded_summary(DelegateStopAction::Stopped, " "), "Stopped because the chat that delegated this task was stopped");
}
