//! Port of apps/daemon/src/agent-host/adapters/grok/segments.ts
//!
//! Grok adapter: the segments a turn's words and thinking stream into (§4.5): the parent's assistant bubbles, and a subagent's own
//! words and thinking, which its child session streams as that agent's rows. `normalize.rs` routes the chunks here.
use super::normalizer_state::{ACP_RAW_SOURCE, GrokNormalizerState, event, event_with_item, owned_event, raw_frame};
use super::subagents::{ChildSegment, ChildSession};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::ContentBlock;
use orq_adapter_grok_1::agent_host::adapters::grok::xai_meta::prompt_id_of;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, ContentDeltaPayload, ItemLifecyclePayload, RuntimeContentStreamKind, RuntimeEvent, RuntimeEventBody,
    RuntimeEventRaw, RuntimeItemStatus,
};
use rt::str16;
use serde_json::Value;

/// A chunk's text, `None` for an empty one and for non-text content (image/resource), which has no stream kind on this surface.
fn text_of(content: &ContentBlock) -> Option<&str> {
    match content {
        ContentBlock::Text(block) if !block.text.is_empty() => Some(&block.text),
        _ => None,
    }
}

/// `item.started` of an assistant message.
fn message_started(agent_id: Option<&str>) -> RuntimeEventBody {
    let mut payload = ItemLifecyclePayload::new(CanonicalItemType::AssistantMessage);
    payload.status = Some(RuntimeItemStatus::InProgress);
    payload.agent_id = agent_id.map(str::to_owned);
    RuntimeEventBody::ItemStarted(payload)
}

/// The text-less `item.completed` that closes a segment.
fn segment_completed(item_type: CanonicalItemType, agent_id: Option<&str>) -> RuntimeEventBody {
    let mut payload = ItemLifecyclePayload::new(item_type);
    payload.status = Some(RuntimeItemStatus::Completed);
    payload.agent_id = agent_id.map(str::to_owned);
    RuntimeEventBody::ItemCompleted(payload)
}

fn delta(stream_kind: RuntimeContentStreamKind, text: &str) -> RuntimeEventBody {
    RuntimeEventBody::ContentDelta(ContentDeltaPayload::new(stream_kind, text))
}

/// The number the child's next segment takes.
fn next_segment(child: &ChildSession) -> i64 {
    child.next_segment.replace(child.next_segment.get() + 1)
}

/// A child's words: the agent's assistant message, a segment of its own (`assistant:…:agent:<task>:…`, so a turnless one can be
/// closed by its own `item.completed`: ingestion's `handleTurnlessCompletion`). Visible text ends the agent's thinking block; a
/// segment whose turn has ended is closed and a new one opens on the turn live now.
pub fn child_text(state: &GrokNormalizerState, child: &ChildSession, content: &ContentBlock, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let Some(text) = text_of(content) else { return Vec::new() };
    let turn_id = (state.deps.active_turn_id)();
    let mut events: Vec<RuntimeEvent> = close_child_reasoning(state, child).into_iter().collect();
    if child.text.borrow().as_ref().is_some_and(|open| open.turn_id != turn_id) {
        events.extend(close_child_text(state, child));
    }
    let open = child.text.borrow().clone();
    let segment = match open {
        Some(segment) => segment,
        None => {
            if str16::trim(text).is_empty() {
                return events;
            }
            let ChildSession { task_id, session_id, .. } = child;
            let item_id = format!("assistant:{}:agent:{task_id}:{session_id}:segment:{}", state.runtime_id, next_segment(child));
            let segment = ChildSegment { item_id, turn_id: turn_id.clone() };
            *child.text.borrow_mut() = Some(segment.clone());
            events.push(owned_event(state, message_started(Some(task_id)), task_id, turn_id.as_deref(), Some(&segment.item_id), None));
            segment
        }
    };
    let body = delta(RuntimeContentStreamKind::AssistantText, text);
    events.push(owned_event(state, body, &child.task_id, segment.turn_id.as_deref(), Some(&segment.item_id), Some(raw)));
    events
}

/// A child's thinking: the agent's reasoning row, one block per run of chunks.
pub fn child_reasoning(state: &GrokNormalizerState, child: &ChildSession, content: &ContentBlock, raw: &RuntimeEventRaw) -> Vec<RuntimeEvent> {
    let Some(text) = text_of(content) else { return Vec::new() };
    let turn_id = (state.deps.active_turn_id)();
    let mut events = Vec::new();
    if child.reasoning.borrow().as_ref().is_some_and(|open| open.turn_id != turn_id) {
        events.extend(close_child_reasoning(state, child));
    }
    let open = child.reasoning.borrow().clone();
    let segment = open.unwrap_or_else(|| {
        let ChildSession { task_id, session_id, .. } = child;
        let item_id = format!("reasoning:{}:agent:{task_id}:{session_id}:{}", state.runtime_id, next_segment(child));
        let segment = ChildSegment { item_id, turn_id };
        *child.reasoning.borrow_mut() = Some(segment.clone());
        segment
    });
    let body = delta(RuntimeContentStreamKind::ReasoningText, text);
    events.push(owned_event(state, body, &child.task_id, segment.turn_id.as_deref(), Some(&segment.item_id), Some(raw)));
    events
}

fn close_child_text(state: &GrokNormalizerState, child: &ChildSession) -> Option<RuntimeEvent> {
    let open = child.text.take()?;
    Some(close_owned(state, child, CanonicalItemType::AssistantMessage, &open))
}

fn close_child_reasoning(state: &GrokNormalizerState, child: &ChildSession) -> Option<RuntimeEvent> {
    let open = child.reasoning.take()?;
    Some(close_owned(state, child, CanonicalItemType::Reasoning, &open))
}

fn close_owned(state: &GrokNormalizerState, child: &ChildSession, item_type: CanonicalItemType, open: &ChildSegment) -> RuntimeEvent {
    let body = segment_completed(item_type, Some(&child.task_id));
    owned_event(state, body, &child.task_id, open.turn_id.as_deref(), Some(&open.item_id), None)
}

/// The turn whose segments [`close_child_segments`] closes; `None` means the turnless ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentsOfTurn {
    pub turn_id: Option<String>,
}

/// Close a child's open segments: every one, or (`only` given) those riding that turn.
pub fn close_child_segments(state: &GrokNormalizerState, child: &ChildSession, only: Option<&SegmentsOfTurn>) -> Vec<RuntimeEvent> {
    let closes = |open: &Option<ChildSegment>| {
        open.as_ref().is_some_and(|open| only.is_none_or(|only| open.turn_id == only.turn_id))
    };
    let mut events = Vec::new();
    if closes(&child.reasoning.borrow()) {
        events.extend(close_child_reasoning(state, child));
    }
    if closes(&child.text.borrow()) {
        events.extend(close_child_text(state, child));
    }
    events
}

/// A chunk of the parent's words or thinking. `params` is the whole notification: the `raw` payload, and the prompt id in its
/// `_meta`. Reasoning is never attached to an assistant item and never opens or closes a segment; text of another prompt closes the
/// open bubble before it opens its own.
pub fn content_delta(
    state: &GrokNormalizerState,
    content: &ContentBlock,
    stream_kind: RuntimeContentStreamKind,
    params: &Value,
) -> Vec<RuntimeEvent> {
    let Some(text) = text_of(content) else { return Vec::new() };
    if stream_kind == RuntimeContentStreamKind::ReasoningText {
        let raw = raw_frame(ACP_RAW_SOURCE, "session/update", params.clone());
        return vec![event(state, delta(stream_kind, text), None, Some(&raw))];
    }
    if !state.assistant_updates_open.get() {
        // A late chunk after the turn settled must not reopen it.
        return Vec::new();
    }

    let mut events = Vec::new();
    // Every chunk names the prompt that produced it (fixtures README 19), and one prompt's text is one bubble: a chunk from another
    // prompt (the steered one after a cancel, or a CLI prompt's held frames joining our turn) closes the bubble before it opens its own.
    let prompt_id = prompt_id_of(params.get("_meta"));
    let another_prompt = state.active_assistant_item_id.borrow().is_some()
        && prompt_id.is_some()
        && state.active_assistant_prompt_id.borrow().is_some()
        && prompt_id != *state.active_assistant_prompt_id.borrow();
    if another_prompt {
        events.extend(close_assistant_segment(state));
    }
    if state.active_assistant_item_id.borrow().is_none() && str16::trim(text).is_empty() {
        // Whitespace never OPENS a segment (it would produce an empty bubble for a provider that flushes a trailing newline) but is
        // kept inside one.
        return events;
    }
    let item_id = ensure_assistant_segment(state, &mut events, prompt_id);
    let raw = raw_frame(ACP_RAW_SOURCE, "session/update", params.clone());
    events.push(event_with_item(state, delta(stream_kind, text), &item_id, Some(&raw)));
    events
}

fn ensure_assistant_segment(state: &GrokNormalizerState, events: &mut Vec<RuntimeEvent>, prompt_id: Option<String>) -> String {
    let open = state.active_assistant_item_id.borrow().clone();
    if let Some(item_id) = open {
        return item_id;
    }
    let index = state.next_segment_index.replace(state.next_segment_index.get() + 1);
    let item_id = format!("assistant:{}:segment:{index}", state.runtime_id);
    *state.active_assistant_item_id.borrow_mut() = Some(item_id.clone());
    *state.active_assistant_prompt_id.borrow_mut() = prompt_id;
    events.push(event_with_item(state, message_started(None), &item_id, None));
    item_id
}

/// Close the parent's open assistant bubble, if any: a text-less `item.completed`.
pub fn close_assistant_segment(state: &GrokNormalizerState) -> Vec<RuntimeEvent> {
    let Some(item_id) = state.active_assistant_item_id.take() else { return Vec::new() };
    state.active_assistant_prompt_id.take();
    vec![event_with_item(state, segment_completed(CanonicalItemType::AssistantMessage, None), &item_id, None)]
}
