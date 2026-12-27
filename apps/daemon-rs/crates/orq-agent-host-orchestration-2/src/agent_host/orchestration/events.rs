//! Port of apps/daemon/src/agent-host/orchestration/events.ts
//!
//! Agent host: building the persisted envelope (spec §5.1).
//!
//! Only the store may assign `seq`, so everything built here is an [`AppendableDomainEvent`] (its `seq` is 0 and means nothing).
use super::runtime_seams::{Clock, IdGen};
use orq_agent_host_1::agent_host::services::AppendableDomainEvent;
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEventBase, DomainEventBody, DomainEventMetadata, RuntimeItemStatus, ThreadActivityItem, ThreadActivityTone};
use rt::Error;
use serde_json::{Map, Value, json};
use std::rc::Rc;
use std::sync::LazyLock;

/// The keys of an event built here, in the order of TS's literal (ingestion's has the envelope first).
static BUILT_EVENT: LazyLock<rt::Origin> =
    LazyLock::new(|| rt::Origin::ordered(&["eventId", "threadId", "type", "payload", "occurredAt", "commandId", "causationEventId", "metadata", "seq"]));

/// What a caller may set on the envelope; the default is `{}`.
#[derive(Clone, Debug, Default)]
pub struct EventBuilderOptions {
    pub command_id: Option<String>,
    pub causation_event_id: Option<String>,
    pub metadata: DomainEventMetadata,
    /// `None`: the clock's now.
    pub occurred_at: Option<String>,
}

/// TS's `buildEvent` function, called as [`BuildEvent::build`]. A clone shares the clock and the id source.
#[derive(Clone)]
pub struct BuildEvent {
    clock: Rc<dyn Clock>,
    ids: Rc<dyn IdGen>,
}

/// The envelope builder over a clock and an id source.
pub fn create_event_builder(clock: Rc<dyn Clock>, ids: Rc<dyn IdGen>) -> BuildEvent {
    BuildEvent { clock, ids }
}

impl BuildEvent {
    /// One event of `thread_id`. `body` is TS's `type` and `payload` in one: any `Thread…Payload` converts into it.
    pub fn build(&self, thread_id: &str, body: impl Into<DomainEventBody>, options: EventBuilderOptions) -> AppendableDomainEvent {
        let base = DomainEventBase {
            seq: 0,
            event_id: self.ids.event_id(),
            thread_id: thread_id.to_owned(),
            occurred_at: options.occurred_at.unwrap_or_else(|| self.clock.now_iso()),
            command_id: options.command_id,
            causation_event_id: options.causation_event_id,
            metadata: options.metadata,
            origin: BUILT_EVENT.clone(),
        };
        AppendableDomainEvent::new(base, body)
    }
}

/// What [`make_activity`] makes a row of.
#[derive(Clone, Debug)]
pub struct MakeActivityInput {
    pub id: String,
    pub tone: ThreadActivityTone,
    pub activity_kind: String,
    pub summary: String,
    pub payload: Value,
    pub turn_id: Option<String>,
    /// Also the row's `updated_at`.
    pub created_at: String,
    pub status: Option<RuntimeItemStatus>,
}

/// An activity row the host writes itself.
pub fn make_activity(input: MakeActivityInput) -> ThreadActivityItem {
    ThreadActivityItem {
        id: input.id,
        tone: input.tone,
        activity_kind: input.activity_kind,
        summary: input.summary,
        payload: input.payload,
        turn_id: input.turn_id,
        agent_id: None,
        parent_tool_use_id: None,
        status: input.status,
        updated_at: input.created_at.clone(),
        created_at: input.created_at,
        origin: rt::Origin::new(),
    }
}

/// [`CancelledRequestInput::kind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelledRequestKind {
    Approval,
    Question,
}

/// The request [`cancelled_request_activity`] closes.
#[derive(Clone, Debug)]
pub struct CancelledRequestInput {
    pub request_id: String,
    pub kind: CancelledRequestKind,
    pub turn_id: Option<String>,
    pub created_at: String,
}

/// The row the host writes for a pending request it cancels itself, the provider having answered nothing: on `/interrupt` and
/// `/session/stop` (`settle_pending_requests` in the orchestrator), on a thread's first load for what a dead process left parked
/// (`leftover_work`), and, through ingestion, for a request an adapter reports withdrawn: nobody answered it and the wait on it has ended
/// (a Codex card the server resolved itself, or a collab child's card whose own turn ended or whose thread closed). "Request cancelled" /
/// "Question cancelled", never the provider's "resolved" or "submitted", which would say someone answered. Its id is the request's own,
/// prefixed, and the resolution kind closes the request in the fold for good (`closed_request_ids`).
pub fn cancelled_request_activity(input: CancelledRequestInput) -> ThreadActivityItem {
    let approval = input.kind == CancelledRequestKind::Approval;
    make_activity(MakeActivityInput {
        id: format!("settle-cancel:{}", input.request_id),
        tone: ThreadActivityTone::Info,
        activity_kind: if approval { "approval.resolved" } else { "user-input.resolved" }.to_owned(),
        summary: if approval { "Request cancelled" } else { "Question cancelled" }.to_owned(),
        payload: if approval { json!({ "requestId": input.request_id, "decision": "cancel" }) } else { json!({ "requestId": input.request_id }) },
        turn_id: input.turn_id,
        created_at: input.created_at,
        status: None,
    })
}

/// Flatten a failure into the one-line detail an activity carries: its message.
pub fn describe_failure(error: &Error) -> String {
    error.message().to_owned()
}

#[cfg(test)]
#[path = "events_test.rs"]
mod events_test;
