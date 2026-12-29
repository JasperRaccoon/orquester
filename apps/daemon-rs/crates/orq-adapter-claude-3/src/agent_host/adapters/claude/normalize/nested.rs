//! `normalize.ts` 3714–3949: a subagent's own frames, attributed to its task.
use super::ClaudeNormalizer;
use super::events::{EventExtra, sdk_raw, tool_item_payload};
use super::state::{MAX_PENDING_NESTED_FRAMES, MAX_PENDING_TASK_MODELS, ToolInFlight};
use claude_sdk::SDKMessage;
use orq_adapter_claude_1::agent_host::adapters::claude::classify::{
    classify_tool_item_type, safe_json, summarize_tool_request, title_for_tool, trimmed_string,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, ContentDeltaPayload, ItemLifecyclePayload, RuntimeContentStreamKind, RuntimeEvent, RuntimeEventBody, RuntimeEventRaw,
    RuntimeItemStatus,
};
use rt::json::{self, Value};
use rt::str16;
use std::rc::Rc;

/// The call whose subagent sent this frame; `None` for the parent's own. Any id but `null` marks a nested frame: one that is no string finds no
/// owner and waits, rather than reading as the parent's work.
pub(super) fn nested_parent(message: &SDKMessage) -> Option<String> {
    let parent = message.get("parent_tool_use_id").filter(|parent| !parent.is_null())?;
    Some(parent.as_str().map_or_else(|| json::stringify(parent), str::to_owned))
}

/// One complete nested block: the assistant's prose, or its reasoning summary.
struct NestedMessage<'a> {
    item_type: CanonicalItemType,
    stream_kind: RuntimeContentStreamKind,
    text: &'a str,
    owning_task_id: Option<&'a str>,
    raw: RuntimeEventRaw,
}

impl ClaudeNormalizer {
    /// The task a nested frame belongs to: by the parent id, an alias, or the `task_description` the frame carries.
    pub(super) fn resolve_nested_owner(&self, parent_tool_use_id: &str, frame: &Value) -> Option<String> {
        if let Some(direct) = self.agent_id_for_parent_tool_use(parent_tool_use_id) {
            return Some(direct);
        }
        if let Some(alias) = self.nested_parent_aliases.borrow().get(parent_tool_use_id) {
            return Some(alias.clone());
        }
        let description = trimmed_string(frame.get("task_description"))?;
        let mut aliases = self.nested_parent_aliases.borrow_mut();
        let agents = self.task_agents.borrow();
        let live = self.live_task_ids.borrow();
        let candidates = || {
            agents.values().filter(|agent| agent.description.as_ref() == Some(&description) && live.contains(&agent.task_id))
        };
        let unbound = candidates().find(|agent| !aliases.values().any(|bound| *bound == agent.task_id));
        let pick = unbound.or_else(|| candidates().next())?.task_id.clone();
        aliases.insert(parent_tool_use_id.to_owned(), pick.clone());
        Some(pick)
    }

    /// Keep a nested frame whose owner is not known yet. Bounded: the oldest parent's frames go first.
    pub(super) fn buffer_nested(&self, parent_tool_use_id: &str, message: &SDKMessage) {
        let mut pending = self.pending_nested.borrow_mut();
        let mut count = self.pending_nested_count.get();
        if count >= MAX_PENDING_NESTED_FRAMES
            && let Some((_, oldest)) = pending.shift_remove_index(0)
        {
            count -= oldest.len();
        }
        pending.entry(parent_tool_use_id.to_owned()).or_default().push(message.clone());
        self.pending_nested_count.set(count + 1);
    }

    /// Replay every buffered nested frame whose owner can now be resolved.
    pub(super) fn flush_pending_nested(&self) -> Vec<RuntimeEvent> {
        let waiting: Vec<(String, SDKMessage)> = {
            let pending = self.pending_nested.borrow();
            pending.iter().filter_map(|(parent, frames)| Some((parent.clone(), frames.first()?.clone()))).collect()
        };
        let mut events = Vec::new();
        for (parent_tool_use_id, first) in waiting {
            if self.resolve_nested_owner(&parent_tool_use_id, &first).is_none() {
                continue;
            }
            let frames = self.pending_nested.borrow_mut().shift_remove(&parent_tool_use_id).unwrap_or_default();
            self.pending_nested_count.set(self.pending_nested_count.get() - frames.len());
            for frame in &frames {
                events.extend(self.handle_message(frame));
            }
        }
        events
    }

    /// Drop every buffered nested frame.
    pub(super) fn drop_pending_nested(&self) {
        self.pending_nested.borrow_mut().clear();
        self.pending_nested_count.set(0);
    }

    /// The items of a subagent's complete `assistant` frame, owned by its task.
    pub(super) fn nested_assistant_events(
        &self,
        message: &SDKMessage,
        parent_tool_use_id: &str,
        owning_task_id: Option<&str>,
    ) -> Vec<RuntimeEvent> {
        let mut events = Vec::new();
        let raw = || sdk_raw("claude/assistant", message.as_value().clone());
        for block in message.content() {
            let field = |key: &str| json::get_str(block, &[key]);
            let prose = |key: &str| field(key).filter(|text| !str16::trim(text).is_empty());
            match field("type") {
                Some("tool_use") => {
                    let (Some(id), Some(tool_name)) = (field("id"), field("name")) else {
                        continue;
                    };
                    let input = json::get_object(block, &["input"]).cloned().unwrap_or_default();
                    let item_type = classify_tool_item_type(tool_name, Some(&input));
                    let tool = Rc::new(ToolInFlight {
                        item_id: id.to_owned(),
                        item_type,
                        tool_name: tool_name.to_owned(),
                        title: title_for_tool(item_type).to_owned(),
                        detail: Some(summarize_tool_request(tool_name, &input)),
                        partial_input_json: String::new(),
                        last_emitted_input_fingerprint: safe_json(&input),
                        input,
                        agent_id: owning_task_id.map(str::to_owned),
                        parent_tool_use_id: Some(parent_tool_use_id.to_owned()),
                        // A nested frame never opens a turn: between parent turns the call is turnless for its whole life.
                        turn_id: self.active_turn_id(),
                    });
                    // Registered under a synthetic key so the nested `user` tool_result completes it through the ordinary lookup by item id.
                    self.nested_tool_seq.set(self.nested_tool_seq.get() - 1);
                    self.in_flight_tools.borrow_mut().insert(self.nested_tool_seq.get(), tool.clone());
                    let payload = tool_item_payload(&tool, RuntimeItemStatus::InProgress);
                    events.push(RuntimeEvent::new(self.tool_base(&tool, raw()), RuntimeEventBody::ItemStarted(payload)));
                }
                // The subagent's prose (its final answer, mostly): one settled message row in its drill-in.
                Some("text") => {
                    if let Some(text) = prose("text") {
                        events.extend(self.nested_message_events(NestedMessage {
                            item_type: CanonicalItemType::AssistantMessage,
                            stream_kind: RuntimeContentStreamKind::AssistantText,
                            text,
                            owning_task_id,
                            raw: raw(),
                        }));
                    }
                }
                // A subagent's thinking is forwarded the same way its prose is, as a complete block on a nested `assistant` frame. Claude never
                // returns the raw chain of thought, so this is the summary: the same stream kind the parent's `thinking_delta` uses.
                Some("thinking") => {
                    if let Some(text) = prose("thinking") {
                        events.extend(self.nested_message_events(NestedMessage {
                            item_type: CanonicalItemType::Reasoning,
                            stream_kind: RuntimeContentStreamKind::ReasoningSummaryText,
                            text,
                            owning_task_id,
                            raw: raw(),
                        }));
                    }
                }
                _ => {}
            }
        }
        events
    }

    /// One complete nested block as a settled message row owned by its agent: `item.started`, `content.delta`, `item.completed`, every one of them
    /// carrying the `agentId`. Ingestion keys its message segments by `(turn, owner, role)`, so this opens and closes the AGENT's segment and
    /// never the parent's, and because the delta comes first the completion finalises a streamed block rather than writing a second row.
    fn nested_message_events(&self, input: NestedMessage<'_>) -> Vec<RuntimeEvent> {
        let item_id = self.ids.message_id("msg");
        let agent_id = input.owning_task_id.map(str::to_owned);
        let event = |body: RuntimeEventBody| {
            let base = self.base(EventExtra {
                turn_id: self.active_turn_id(),
                item_id: Some(item_id.clone()),
                agent_id: agent_id.clone(),
                raw: Some(input.raw.clone()),
                ..Default::default()
            });
            RuntimeEvent::new(base, body)
        };
        let item = |status: RuntimeItemStatus| ItemLifecyclePayload {
            status: Some(status),
            agent_id: agent_id.clone(),
            ..ItemLifecyclePayload::new(input.item_type)
        };
        let delta = ContentDeltaPayload { content_index: Some(0), ..ContentDeltaPayload::new(input.stream_kind, input.text) };
        vec![
            event(RuntimeEventBody::ItemStarted(item(RuntimeItemStatus::InProgress))),
            event(RuntimeEventBody::ContentDelta(delta)),
            event(RuntimeEventBody::ItemCompleted(item(RuntimeItemStatus::Completed))),
        ]
    }

    /// The task launched by this tool call.
    pub(super) fn agent_id_for_parent_tool_use(&self, parent_tool_use_id: &str) -> Option<String> {
        let agents = self.task_agents.borrow();
        agents.values().find(|agent| agent.tool_use_id.as_deref() == Some(parent_tool_use_id)).map(|agent| agent.task_id.clone())
    }

    /// Keep a model a subagent's snapshot named before its task started, up to `MAX_PENDING_TASK_MODELS`.
    pub(super) fn remember_pending_task_model(&self, tool_use_id: &str, model: String) {
        let mut models = self.pending_task_models.borrow_mut();
        if models.len() >= MAX_PENDING_TASK_MODELS {
            models.shift_remove_index(0);
        }
        models.insert(tool_use_id.to_owned(), model);
    }
}
