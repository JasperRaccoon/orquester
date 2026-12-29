//! Port of packages/api/src/agent-chat/test-helpers.ts: the builders the fold tests share. TS's `overrides` objects are struct
//! updates on what a builder returns.
use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::{AccountHomeKind, AgentAdapterId, InteractionMode, ModelSelection, RuntimeMode};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    ThreadActivityItem, ThreadActivityTone, ThreadItem, ThreadMessageItem, ThreadMessageRole, ThreadSessionState, ThreadSessionStatus,
};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::{
    DomainEvent, DomainEventBase, DomainEventBody, ThreadActivityAppendedPayload, ThreadCreatedPayload, ThreadMessageSentPayload,
    ThreadSessionSetPayload, ThreadTurnStartRequestedPayload,
};
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

thread_local! {
    static SEQ: Cell<i64> = const { Cell::new(0) };
    static ACTIVITIES: Cell<i64> = const { Cell::new(0) };
}

/// `resetSeq` and `resetActivityIds`.
pub fn reset() {
    SEQ.set(0);
    ACTIVITIES.set(0);
}

/// Monotonic, lexicographically ordered, and stable across runs.
fn stamp(seq: i64) -> String {
    rt::date::iso(rt::date::utc(2026, 0, 1, 0, 0, 0, 0) + seq * 1000)
}

/// One domain event of `body`, stamping a fresh `seq`.
pub fn ev(body: impl Into<DomainEventBody>) -> DomainEvent {
    let seq = SEQ.get() + 1;
    SEQ.set(seq);
    let base = DomainEventBase {
        seq,
        event_id: format!("e{seq}"),
        thread_id: "thread-1".into(),
        occurred_at: stamp(seq),
        ..Default::default()
    };
    DomainEvent::new(base, body)
}

/// `ev(type, payload, { occurredAt })`.
pub fn ev_at(body: impl Into<DomainEventBody>, occurred_at: &str) -> DomainEvent {
    let mut event = ev(body);
    event.occurred_at = occurred_at.into();
    event
}

/// The `thread.created` payload every fold test starts from.
pub fn created_payload() -> ThreadCreatedPayload {
    ThreadCreatedPayload {
        project_path: "/w/p".into(),
        cwd: "/w/p".into(),
        title: "New thread".into(),
        adapter: AgentAdapterId::Claude,
        ref_id: "claude".into(),
        account_id: "acc-1".into(),
        home: AccountHomeKind::Account,
        model_selection: model("sonnet"),
        runtime_mode: RuntimeMode::ApprovalRequired,
        lineage: None,
        profile_id: None,
        profile_revision: None,
        box_id: None,
        origin: rt::Origin::new(),
    }
}

pub fn created() -> DomainEvent {
    ev(created_payload())
}

pub fn model(model: &str) -> ModelSelection {
    ModelSelection { model: model.into(), ..Default::default() }
}

pub fn session(status: ThreadSessionStatus, active_turn_id: Option<&str>) -> ThreadSessionState {
    ThreadSessionState { active_turn_id: active_turn_id.map(str::to_owned), ..ThreadSessionState::new(status) }
}

/// `ev("thread.session-set", { session: … })`.
pub fn session_state(session: ThreadSessionState) -> DomainEvent {
    ev(ThreadSessionSetPayload { session, turn: None, origin: rt::Origin::new() })
}

/// `ev("thread.session-set", { session: session(status, activeTurnId) })`.
pub fn session_set(status: ThreadSessionStatus, active_turn_id: Option<&str>) -> DomainEvent {
    session_state(session(status, active_turn_id))
}

/// `ev("thread.message-sent", …)`.
pub fn sent(id: &str, role: ThreadMessageRole, text: &str, streaming: bool, turn_id: Option<&str>) -> DomainEvent {
    ev(ThreadMessageSentPayload { streaming, turn_id: turn_id.map(str::to_owned), ..ThreadMessageSentPayload::new(id, role, text) })
}

/// `ev("thread.turn-start-requested", { turnId: null, messageId, interactionMode: "default" })`.
pub fn turn_start(message_id: &str) -> DomainEvent {
    ev(ThreadTurnStartRequestedPayload::new(None, message_id, InteractionMode::Default))
}

/// Build one activity item. `created_at` is a monotonic stamp.
pub fn activity(activity_kind: &str, payload: Value) -> ThreadActivityItem {
    let n = ACTIVITIES.get() + 1;
    ACTIVITIES.set(n);
    ThreadActivityItem::new(format!("a{n}"), ThreadActivityTone::Info, activity_kind, payload, stamp(n))
}

/// `activity(kind, payload, { id })`.
pub fn activity_with_id(activity_kind: &str, payload: Value, id: &str) -> ThreadActivityItem {
    ThreadActivityItem { id: id.into(), ..activity(activity_kind, payload) }
}

/// `activity(kind, payload, { createdAt })`: `updatedAt` follows it.
pub fn activity_at(activity_kind: &str, payload: Value, created_at: Option<&str>) -> ThreadActivityItem {
    let row = activity(activity_kind, payload);
    match created_at {
        Some(at) => ThreadActivityItem { created_at: at.into(), updated_at: at.into(), ..row },
        None => row,
    }
}

/// `ev("thread.activity-appended", { activity })`.
pub fn appended(activity: impl Into<Rc<ThreadActivityItem>>) -> DomainEvent {
    ev(ThreadActivityAppendedPayload { activity: activity.into(), origin: rt::Origin::new() })
}

/// An agent-stamped task payload: the roster's normal input.
pub fn agent_task(task_id: &str, extra: Value) -> Value {
    let mut task = json!({ "taskId": task_id, "agentKind": "agent" });
    if let (Some(task), Value::Object(extra)) = (task.as_object_mut(), extra) {
        task.extend(extra);
    }
    task
}

pub fn messages(items: &[ThreadItem]) -> Vec<&ThreadMessageItem> {
    items.iter().filter_map(ThreadItem::as_message).map(Rc::as_ref).collect()
}

pub fn activities(items: &[ThreadItem]) -> Vec<&ThreadActivityItem> {
    items.iter().filter_map(ThreadItem::as_activity).map(Rc::as_ref).collect()
}
