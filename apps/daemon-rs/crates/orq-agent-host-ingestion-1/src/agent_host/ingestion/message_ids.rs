//! Port of apps/daemon/src/agent-host/ingestion/message-ids.ts
//!
//! Message identity (spec §5.1 "Message identity and the streaming merge").
//!
//! A message id is minted by the host, never by the provider: `assistant:<itemId ?? turnId ?? eventId>` for the first segment of a turn
//! and `assistant:<baseKey>:segment:<n>` for later ones, with the `reasoning:` prefix and a `summary:`/`raw:` stream key for reasoning, so
//! a provider that streams a summary and a raw chain of thought over one item gets two messages.
//!
//! An event is taken as its envelope, [`RuntimeEventBase`]: a `&RuntimeEvent` coerces to it.
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeContentStreamKind, RuntimeEventBase, ThreadReasoningKind};

/// Reasoning shares the assistant segmenting, buffering and finalisation machinery; only the message-id namespace differs. The prefix is
/// what tells a buffered segment apart when it is flushed long after the delta that opened it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MessageStreamRole {
    #[default]
    Assistant,
    Reasoning,
}

impl MessageStreamRole {
    /// The TS literal.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::Reasoning => "reasoning",
        }
    }
}

const ASSISTANT_MESSAGE_ID_PREFIX: &str = "assistant:";
const REASONING_MESSAGE_ID_PREFIX: &str = "reasoning:";
const USER_MESSAGE_ID_PREFIX: &str = "user:";

/// The role a message id's prefix names.
pub fn message_stream_role_of(message_id: &str) -> MessageStreamRole {
    if message_id.starts_with(REASONING_MESSAGE_ID_PREFIX) { MessageStreamRole::Reasoning } else { MessageStreamRole::Assistant }
}

/// `ThreadMessageItem.reasoningKind` (§7.3): whether the provider sent raw reasoning or a summary of it, read off the stream key in the
/// id. A whole-block snapshot (`reasoning:snapshot:…`) arrived without a stream kind: `None`, and the row renders without a badge.
pub fn reasoning_kind_of_message_id(message_id: &str) -> Option<ThreadReasoningKind> {
    let rest = message_id.strip_prefix(REASONING_MESSAGE_ID_PREFIX)?;
    if rest.starts_with("summary:") {
        Some(ThreadReasoningKind::Summary)
    } else if rest.starts_with("raw:") {
        Some(ThreadReasoningKind::Text)
    } else {
        None
    }
}

/// `assistant:<baseKey>` / `assistant:<baseKey>:segment:<n>` (and `reasoning:` ditto).
pub fn segment_message_id(base_key: &str, segment_index: i64, role: MessageStreamRole) -> String {
    let prefix = match role {
        MessageStreamRole::Reasoning => REASONING_MESSAGE_ID_PREFIX,
        MessageStreamRole::Assistant => ASSISTANT_MESSAGE_ID_PREFIX,
    };
    if segment_index == 0 { format!("{prefix}{base_key}") } else { format!("{prefix}{base_key}:segment:{segment_index}") }
}

/// `itemId ?? turnId ?? eventId`.
fn event_key(event: &RuntimeEventBase) -> &str {
    event.item_id.as_deref().or(event.turn_id.as_deref()).unwrap_or(&event.event_id)
}

/// The base key a message's id is built from, **namespaced by its owner**: a subagent's blocks arrive on the parent's stream, inside the
/// parent's turn, and may name no item at all. Without the owner the fold would concatenate its prose into the parent's bubble.
pub fn segment_base_key_from_event(event: &RuntimeEventBase) -> String {
    owned_base_key(event_key(event), event.agent_id.as_deref())
}

/// The one place a base key is namespaced by its owning subagent. An empty `agent_id` is none.
pub fn owned_base_key(base_key: &str, agent_id: Option<&str>) -> String {
    match agent_id {
        Some(agent_id) if !agent_id.is_empty() => format!("agent:{agent_id}:{base_key}"),
        _ => base_key.to_owned(),
    }
}

/// A provider may stream a reasoning summary and the raw chain of thought over the same item. They are different texts, so they get
/// different segments. `stream_kind` is `ReasoningText` or `ReasoningSummaryText`.
pub fn reasoning_segment_base_key_from_event(event: &RuntimeEventBase, stream_kind: RuntimeContentStreamKind) -> String {
    let stream = if stream_kind == RuntimeContentStreamKind::ReasoningSummaryText { "summary" } else { "raw" };
    format!("{stream}:{}", segment_base_key_from_event(event))
}

/// `plan:<threadId>:turn:<turnId>`, else by item, else by event.
pub fn proposed_plan_id_from_event(event: &RuntimeEventBase, thread_id: &str) -> String {
    if let Some(turn_id) = &event.turn_id {
        return format!("plan:{thread_id}:turn:{turn_id}");
    }
    if let Some(item_id) = &event.item_id {
        return format!("plan:{thread_id}:item:{item_id}");
    }
    format!("plan:{thread_id}:event:{}", event.event_id)
}

/// Stable id of a task's activity row: a row that is "latest state", not history.
pub fn task_progress_activity_id(thread_id: &str, task_id: &str) -> String {
    format!("task-progress:{thread_id}:{task_id}")
}

/// Stable id of a task's usage row.
pub fn task_usage_activity_id(thread_id: &str, task_id: &str) -> String {
    format!("task-usage:{thread_id}:{task_id}")
}

/// Stable id of a task's tool-heartbeat row.
pub fn tool_progress_activity_id(thread_id: &str, task_id: &str) -> String {
    format!("tool-progress:{thread_id}:{task_id}")
}

/// The goal's hidden `progress` row (goals §4.3, §8.4): one per thread. Each tick replaces it in place rather than spending a slot of the
/// 500-row parent window, and the fold still takes the goal from it.
pub fn goal_progress_activity_id(thread_id: &str) -> String {
    format!("goal-progress:{thread_id}")
}

/// The row id of a proposed plan.
pub fn proposed_plan_activity_id(plan_id: &str) -> String {
    format!("proposed-plan:{plan_id}")
}

/// A REPLAYED user prompt's message id (E6). The live path never mints one (`/turn` appends the user message itself), so this namespace
/// exists purely for history, derived from the provider's own item id so replaying a transcript twice rewrites the row.
pub fn historical_user_message_id(event: &RuntimeEventBase) -> String {
    format!("{USER_MESSAGE_ID_PREFIX}{}", event_key(event))
}

/// Command/file-change output deltas are buffered per item id (§5.6).
pub fn tool_output_buffer_key(thread_id: &str, item_id: &str) -> String {
    format!("tool-output:{thread_id}:{item_id}")
}
