//! Port of packages/api/src/agent-chat/message-liveness.test.ts.
use super::super::fold::fold_thread;
use super::super::test_helpers::{activity, agent_task, appended, created, ev, reset, sent, session_set};
use super::*;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    RuntimeSubagentStatus, ThreadActivityItem, ThreadItem, ThreadMessageRole, ThreadSessionStatus,
};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::{DomainEvent, ThreadMessageSentPayload};
use serde_json::{Value, json};

fn chunk(message_id: &str, role: ThreadMessageRole, turn_id: Option<&str>, agent_id: Option<&str>) -> DomainEvent {
    ev(ThreadMessageSentPayload {
        streaming: true,
        turn_id: turn_id.map(str::to_owned),
        agent_id: agent_id.map(str::to_owned),
        ..ThreadMessageSentPayload::new(message_id, role, format!("{message_id} so far"))
    })
}

fn task_row(activity_kind: &str, task_id: &str, extra: Value, turn_id: Option<&str>) -> DomainEvent {
    appended(ThreadActivityItem { turn_id: turn_id.map(str::to_owned), ..activity(activity_kind, agent_task(task_id, extra)) })
}

#[track_caller]
fn message<'a>(state: &'a ThreadFoldState, id: &str) -> &'a ThreadMessageItem {
    let item = state.items.iter().find(|candidate| candidate.id() == id);
    item.and_then(ThreadItem::as_message).unwrap_or_else(|| panic!("message {id}"))
}

/// An old log: a turn a dead host left mid-answer, a subagent fleet whose words were never closed (turnless, before ingestion
/// settled them), and the turn running now. Every message still says `streaming: true` but the last one.
fn old_log() -> Vec<DomainEvent> {
    use ThreadMessageRole::{Assistant, Reasoning};
    use ThreadSessionStatus::{Ready, Running};
    reset();
    vec![
        created(),
        session_set(Running, Some("t1")),
        chunk("p1", Assistant, Some("t1"), None),
        task_row("task.started", "done", json!({}), Some("t1")),
        task_row("task.started", "live", json!({}), Some("t1")),
        session_set(Ready, None),
        task_row("task.completed", "done", json!({ "status": "completed" }), None),
        chunk("done-words", Reasoning, None, Some("done")),
        chunk("live-words", Reasoning, None, Some("live")),
        session_set(Running, Some("t2")),
        chunk("p2", Assistant, Some("t2"), None),
        sent("p3", Assistant, "A settled one", false, Some("t2")),
    ]
}

/// a turnless agent message reads settled once its agent completed, streaming while it runs
#[test]
fn a_turnless_agent_message_follows_its_agent() {
    let state = fold_thread(old_log());
    let context = message_streaming_context(&state);
    assert!(!is_message_streaming(message(&state, "done-words"), &context));
    assert!(is_message_streaming(message(&state, "live-words"), &context));
}

/// a parent message of a completed turn reads settled, of the running turn streaming
#[test]
fn a_parent_message_follows_its_turn() {
    let state = fold_thread(old_log());
    let context = message_streaming_context(&state);
    assert!(!is_message_streaming(message(&state, "p1"), &context), "its turn settled long ago");
    assert!(is_message_streaming(message(&state, "p2"), &context));
    assert!(!is_message_streaming(message(&state, "p3"), &context), "a settled flag is never streaming");
}

/// nothing reads streaming while the session is not live
#[test]
fn nothing_streams_while_the_session_is_not_live() {
    let mut log = old_log();
    log.push(session_set(ThreadSessionStatus::Stopped, None));
    let stopped = fold_thread(log);
    let context = message_streaming_context(&stopped);
    assert!(!context.session_live);
    for id in ["p1", "p2", "p3", "done-words", "live-words"] {
        assert!(!is_message_streaming(message(&stopped, id), &context), "{id}");
    }

    // The conjunct on its own: whatever the turn and the roster say, no process is left to finish a stream.
    let dead = MessageStreamingContext {
        session_live: false,
        active_turn_id: Some("t2".into()),
        active_agent_ids: IndexSet::from(["live".to_owned()]),
    };
    let running = fold_thread(old_log());
    assert!(!is_message_streaming(message(&running, "p2"), &dead));
    assert!(!is_message_streaming(message(&running, "live-words"), &dead));
    assert!(!message_streaming_context(&ThreadFoldState::default()).session_live, "no head, no session");
    // The fallback of a reader handed no thread to ask.
    assert!(!is_message_streaming(message(&running, "p2"), &NOTHING_STREAMS));
    assert!(!is_message_streaming(message(&running, "live-words"), &NOTHING_STREAMS));
}

/// What TS writes as a literal `{ head: { session }, roster }`.
struct Source(ThreadSessionState, Vec<Rc<RuntimeSubagent>>);

impl MessageStreamingSource for Source {
    fn session(&self) -> Option<&ThreadSessionState> {
        Some(&self.0)
    }
    fn roster(&self) -> &[Rc<RuntimeSubagent>] {
        &self.1
    }
}

/// an agent is active while pending, running or waiting — never idle or settled
#[test]
fn an_agent_is_active_while_pending_running_or_waiting() {
    let words = |agent_id: Option<&str>| ThreadMessageItem {
        streaming: true,
        agent_id: agent_id.map(str::to_owned),
        ..ThreadMessageItem::new("words", ThreadMessageRole::Reasoning, "", "")
    };
    // A row of each status: one folded row, with the id and the status TS spells out.
    let row = fold_thread(old_log()).roster[0].clone();
    let status = |name: &str| serde_json::from_value::<RuntimeSubagentStatus>(json!(name)).unwrap();
    let roster = ["pending", "running", "waiting", "idle", "completed", "failed", "cancelled", "interrupted"]
        .map(|name| Rc::new(RuntimeSubagent { id: name.into(), status: status(name), ..RuntimeSubagent::clone(&row) }));
    let context = message_streaming_context(&Source(ThreadSessionState::new(ThreadSessionStatus::Ready), roster.to_vec()));
    for id in ["pending", "running", "waiting"] {
        assert!(is_message_streaming(&words(Some(id)), &context), "{id}");
    }
    for id in ["idle", "completed", "failed", "cancelled", "interrupted", "unknown"] {
        assert!(!is_message_streaming(&words(Some(id)), &context), "{id}");
    }
    assert!(
        !is_message_streaming(&words(None), &context),
        "a turnless message nobody owns: no turn and no agent can still be writing it"
    );
}
