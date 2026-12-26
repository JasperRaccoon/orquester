//! `normalize.ts` 1978–2497 and 4728–4733: the complete `user`, `assistant` and `result` messages.
use super::events::{ClaudeProposedPlan, EventExtra, sdk_raw};
use super::outcome::{claude_error_class, result_failure, result_outcome};
use super::state::ToolInFlight;
use super::stream::text_block_key;
use super::turns::ClaudeTurnStart;
use super::{ClaudeNormalizer, extract_exit_plan_mode_plan};
use claude_sdk::SDKMessage;
use orq_adapter_claude_1::agent_host::adapters::claude::classify::{
    cli_denial_reason, extract_text_content, is_cli_denial_result, tool_result_stream_kind, trimmed_string,
};
use orq_adapter_claude_1::agent_host::adapters::claude::usage::normalize_active_token_usage;
use orq_adapter_claude_2::agent_host::adapters::claude::workflow::WORKFLOW_TASK_TYPE;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ContentDeltaPayload, ItemLifecyclePayload, RuntimeEvent, RuntimeEventBase, RuntimeEventBody, RuntimeEventRaw, RuntimeEventRawSource,
    RuntimeItemStatus, RuntimeTurnState, ToolDeniedPayload, TurnPlanUpdatedPayload,
};
use rt::json::{self, Map, Value};
use serde_json::json;
use std::rc::Rc;

/// The model id the CLI stamps on every message it wrote itself rather than streamed.
const SYNTHETIC_MODEL: &str = "<synthetic>";

/// The frame's `tool_use_result`, when it is an object.
fn read_tool_use_result(message: &SDKMessage) -> Option<&Map<String, Value>> {
    message.get("tool_use_result")?.as_object()
}

/// What `tool_denied_event` writes.
struct ToolDenied<'a> {
    tool_name: &'a str,
    tool_use_id: &'a str,
    text: &'a str,
    message: &'a SDKMessage,
    tool: Option<&'a ToolInFlight>,
    /// The owner of a denied call the adapter never saw start: its frame's.
    agent_id: Option<&'a str>,
}

/// An `item.*` payload of a call.
pub(super) fn call_payload(tool: &ToolInFlight, status: RuntimeItemStatus, data: Value) -> ItemLifecyclePayload {
    ItemLifecyclePayload {
        status: Some(status),
        title: Some(tool.title.clone()),
        detail: tool.detail.clone(),
        agent_id: tool.agent_id.clone(),
        parent_tool_use_id: tool.parent_tool_use_id.clone(),
        data: Some(data),
        ..ItemLifecyclePayload::new(tool.item_type)
    }
}

impl ClaudeNormalizer {
    /// The envelope of a call's event: the call's own turn, item and owner.
    pub(super) fn call_base(&self, tool: &ToolInFlight, raw: RuntimeEventRaw) -> RuntimeEventBase {
        self.base(EventExtra {
            turn_id: tool.turn_id.clone(),
            item_id: Some(tool.item_id.clone()),
            provider_item_id: Some(tool.item_id.clone()),
            agent_id: tool.agent_id.clone(),
            raw: Some(raw),
            ..Default::default()
        })
    }

    /// A `user` frame: a goal frame, or the results of calls.
    pub(super) fn handle_user_message(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        if let Some(goal_frame) = self.goal_user_frame(message) {
            return goal_frame;
        }
        let mut nested_owner = None;
        if let Some(nested_parent) = message.parent_tool_use_id() {
            // A subagent's tool_result. Its owner must be known before the result can complete the (attributed) item; otherwise it waits with
            // the rest.
            nested_owner = self.resolve_nested_owner(nested_parent, message);
            if nested_owner.is_none() {
                self.buffer_nested(nested_parent, message);
                return Vec::new();
            }
        }
        if let Some(turn) = self.turn_state() {
            turn.items.borrow_mut().push(message.get("message").cloned().unwrap_or_default());
        }
        let mut events = self.tool_result_events(message, nested_owner.as_deref(), false);
        // Read off the result itself, not the call: a `Workflow` call this adapter never saw stream still launched its run.
        let launched = read_tool_use_result(message);
        if launched.and_then(|launched| launched.get("taskType")).and_then(Value::as_str) == Some(WORKFLOW_TASK_TYPE) {
            events.extend(self.note_workflow_launch(launched));
        }
        events
    }

    /// A `user` frame's `tool_result` blocks, each completing the call it answers. `workflow_agent` marks a record read from a workflow agent's
    /// transcript: its background shells are not the session's to tail, and its step list is not the parent's plan.
    pub(super) fn tool_result_events(&self, message: &SDKMessage, nested_owner: Option<&str>, workflow_agent: bool) -> Vec<RuntimeEvent> {
        let mut events = Vec::new();
        // `content` is sometimes a plain string, not a block array (fixtures README observation 7).
        for entry in message.content() {
            let Some(block) = entry.as_object() else {
                continue;
            };
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(tool_use_id) = block.get("tool_use_id").and_then(Value::as_str) else {
                continue;
            };
            let text = extract_text_content(block.get("content"));
            let is_error = block.get("is_error") == Some(&Value::Bool(true));

            // A `run_in_background` Bash answers with a placeholder naming the file the CLI writes the command's output to. It is the only frame
            // that carries that path while the command is still running, so the tail starts from here (§4.5).
            if !workflow_agent {
                self.note_background_shell_launch(&text);
            }

            let declined = is_cli_denial_result(is_error, &text);
            let Some((index, tool)) = self.in_flight_entry(tool_use_id) else {
                // The CLI can deny a tool the adapter never saw start (a gate that fired before any content block reached us). A subagent's
                // denial is still its own: the frame's owner is the only one there is.
                if declined {
                    events.push(self.tool_denied_event(ToolDenied {
                        tool_name: "unknown",
                        tool_use_id,
                        text: &text,
                        message,
                        tool: None,
                        agent_id: nested_owner,
                    }));
                }
                continue;
            };
            let data = json!({ "toolName": tool.tool_name, "input": tool.input, "result": block });
            let raw = || sdk_raw("claude/user", message.as_value().clone());

            let status = if is_error { RuntimeItemStatus::Failed } else { RuntimeItemStatus::InProgress };
            let updated = RuntimeEventBody::ItemUpdated(call_payload(&tool, status, data.clone()));
            events.push(RuntimeEvent::new(self.call_base(&tool, raw()), updated));

            // The call's output: the CLI never streams a foreground call's, so this one chunk is all of it. It carries the call's owner and
            // turn, exactly as the call's item rows do (fixture 07, line 45). No turn guard: a background agent's result lands between parent
            // turns, and its output is output all the same.
            if let Some(stream_kind) = tool_result_stream_kind(tool.item_type).filter(|_| !text.is_empty()) {
                let delta = RuntimeEventBody::ContentDelta(ContentDeltaPayload::new(stream_kind, text.as_str()));
                events.push(RuntimeEvent::new(self.call_base(&tool, raw()), delta));
            }

            // The CLI gates first and silently: a denial arrives as an ordinary error tool_result, with no `request.*` behind it (fixtures
            // README observation 1). Without this row the timeline renders a policy denial as a plain tool failure.
            if declined {
                events.push(self.tool_denied_event(ToolDenied {
                    tool_name: &tool.tool_name,
                    tool_use_id,
                    text: &text,
                    message,
                    tool: Some(&tool),
                    agent_id: None,
                }));
            }

            let status = match (declined, is_error) {
                (true, _) => RuntimeItemStatus::Declined,
                (false, true) => RuntimeItemStatus::Failed,
                (false, false) => RuntimeItemStatus::Completed,
            };
            let completed = RuntimeEventBody::ItemCompleted(call_payload(&tool, status, data));
            events.push(RuntimeEvent::new(self.call_base(&tool, raw()), completed));

            if !is_error && !workflow_agent && self.apply_step_list_tool_result(&tool, read_tool_use_result(message)) {
                let plan = self.plan_steps_from_step_list();
                if !plan.is_empty() {
                    let payload = TurnPlanUpdatedPayload { explanation: None, plan };
                    events.push(RuntimeEvent::new(self.active_base(None), RuntimeEventBody::TurnPlanUpdated(payload)));
                }
            }

            self.in_flight_tools.borrow_mut().shift_remove(&index);
        }
        events
    }

    /// `tool.denied` for a call the CLI's own policy refused.
    fn tool_denied_event(&self, input: ToolDenied<'_>) -> RuntimeEvent {
        let agent_id = input.tool.and_then(|tool| tool.agent_id.as_deref()).or(input.agent_id).map(str::to_owned);
        let base = self.base(EventExtra {
            turn_id: input.tool.map_or_else(|| self.active_turn_id(), |tool| tool.turn_id.clone()),
            provider_item_id: Some(input.tool_use_id.to_owned()),
            agent_id: agent_id.clone(),
            raw: Some(sdk_raw("claude/user/tool_use_error", input.message.as_value().clone())),
            ..Default::default()
        });
        let payload = ToolDeniedPayload {
            tool_name: input.tool_name.to_owned(),
            tool_use_id: Some(input.tool_use_id.to_owned()),
            reason: Some(cli_denial_reason(input.text)),
            agent_id,
        };
        RuntimeEvent::new(base, RuntimeEventBody::ToolDenied(payload))
    }

    /// The subagent a tool call belongs to, while the call is in flight; `None` for the main agent's.
    pub fn tool_use_owner(&self, tool_use_id: &str) -> Option<String> {
        self.in_flight_entry(tool_use_id)?.1.agent_id.clone()
    }

    /// The in-flight call with this `tool_use_id`, and its key: a parent call is keyed by its stream content index, a subagent's by a negative
    /// synthetic key, so the id is the only lookup that finds both.
    pub(super) fn in_flight_entry(&self, tool_use_id: &str) -> Option<(i64, Rc<ToolInFlight>)> {
        let tools = self.in_flight_tools.borrow();
        tools.iter().find(|(_, tool)| tool.item_id == tool_use_id).map(|(index, tool)| (*index, tool.clone()))
    }

    /// A complete `assistant` frame: a subagent's (attributed to its task), or the parent's, which opens a synthetic turn when none is open.
    pub(super) fn handle_assistant_message(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        if let Some(parent_tool_use_id) = message.parent_tool_use_id() {
            return self.handle_nested_assistant_message(message, parent_tool_use_id);
        }

        let mut events = Vec::new();
        if self.active_turn_id().is_none() {
            // Background assistant output between prompts opens a synthetic turn, on this COMPLETE frame, never earlier: its uuid is the turn's
            // rewind anchor. The message's stream, held until now, is replayed into it (`begin_turn`), so its calls start on this turn.
            events.extend(self.begin_turn(ClaudeTurnStart {
                turn_id: self.ids.uuid(),
                synthetic: true,
                anchor_uuid: message.uuid().map(str::to_owned),
                ..Default::default()
            }));
        }

        for block in message.content() {
            if json::get_str(block, &["type"]) != Some("tool_use") || json::get_str(block, &["name"]) != Some("ExitPlanMode") {
                continue;
            }
            let Some(plan) = extract_exit_plan_mode_plan(block.get("input")) else {
                continue;
            };
            events.extend(self.proposed_plan_completed(ClaudeProposedPlan {
                plan_markdown: plan.plan_markdown,
                tool_use_id: json::get_str(block, &["id"]).map(str::to_owned),
                plan_file_path: plan.plan_file_path,
                source: RuntimeEventRawSource::ClaudeSdkMessage,
                method: "claude/assistant".to_owned(),
                payload: message.as_value().clone(),
            }));
        }

        if let Some(turn) = self.turn_state() {
            let error = message.str("error");
            turn.latest_assistant_rate_limited.set(error == Some("rate_limit"));
            if error == Some("authentication_failed") {
                *turn.authentication_failure_message.borrow_mut() =
                    Some("Claude is not logged in for this account. Open Settings → Accounts and sign in again.".to_owned());
            }
            turn.items.borrow_mut().push(message.get("message").cloned().unwrap_or_default());
            let usage = json::get(message, &["message", "usage"]);
            let context_window = self.last_known_context_window.get();
            if normalize_active_token_usage(usage, context_window, self.last_known_total_processed_tokens.get()).is_some() {
                *turn.latest_assistant_usage.borrow_mut() = usage.cloned();
                turn.compacted_since_latest_assistant_usage.set(false);
            }
            // A message the CLI wrote itself (a local command's output, an API error it phrased) never streams and never will, so it is complete
            // the moment it arrives. Parked for the `result` like a snapshot, it stayed invisible until the whole turn ended: for a `/goal`,
            // until the whole goal run was over (goals §6.1.1).
            let complete = json::get_str(message, &["message", "model"]) == Some(SYNTHETIC_MODEL);
            events.extend(self.backfill_assistant_text_from_snapshot(message, complete));
            // After its text: the row says what the CLI printed, the goal row what it means (goals §6.1.2).
            events.extend(self.goal_command_events(message));
        }

        *self.last_assistant_uuid.borrow_mut() = message.uuid().map(str::to_owned);
        events
    }

    /// A subagent's own conversation, not the parent's. The CLI forwards a subagent's tool_use and tool_result blocks (and its final text) as
    /// COMPLETE `assistant` / `user` messages with `parent_tool_use_id`, never as stream events. Every block is attributed to the owning task,
    /// so it renders in that agent's drill-in and never in the parent's.
    fn handle_nested_assistant_message(&self, message: &SDKMessage, parent_tool_use_id: &str) -> Vec<RuntimeEvent> {
        let owning_task_id = self.resolve_nested_owner(parent_tool_use_id, message);
        // Its snapshot model is the authoritative API model the subagent ran on, so it refines the seeded launch-time value.
        if let Some(snapshot_model) = trimmed_string(json::get(message, &["message", "model"])) {
            let mut agents = self.task_agents.borrow_mut();
            match owning_task_id.as_deref().and_then(|task_id| agents.get_mut(task_id)) {
                Some(agent) => agent.model = Some(snapshot_model),
                None => self.remember_pending_task_model(parent_tool_use_id, snapshot_model),
            }
        }
        *self.last_assistant_uuid.borrow_mut() = message.uuid().map(str::to_owned);
        if owning_task_id.is_none() {
            self.buffer_nested(parent_tool_use_id, message);
            return Vec::new();
        }
        self.nested_assistant_events(message, parent_tool_use_id, owning_task_id.as_deref())
    }

    /// A text block that never streamed (no `includePartialMessages`, or a block the stream closed before the deltas arrived) is backfilled from
    /// the assistant snapshot so it is never an empty bubble. With `complete` the block is also finished here, text and all, instead of at the
    /// `result`.
    fn backfill_assistant_text_from_snapshot(&self, message: &SDKMessage, complete: bool) -> Vec<RuntimeEvent> {
        let Some(turn) = self.turn_state() else {
            return Vec::new();
        };
        let content = message.content();
        // A per-block frame (`content: [one block]`, the CLI's streaming shape) names its block by the message's stream order, not by array
        // position: a text block that streamed at index 1 behind a thinking block arrives here at index 0. A full snapshot (several blocks)
        // still maps by array position, which IS the stream index there.
        let message_id = json::get_str(message, &["message", "id"]);
        let streamed = message_id
            .and_then(|id| self.streamed_blocks.borrow().get(id).cloned())
            .filter(|streamed| content.len() == 1 && !streamed.is_empty());
        // The frame's own id is the join key. A frame with no id at all (not a shape this CLI emits) falls back to the message that is streaming.
        let block_message_id = message_id.map(str::to_owned).or_else(|| self.stream_message_id.borrow().clone());
        let block_message_id = block_message_id.as_deref();
        let mut events = Vec::new();
        for (index, entry) in content.iter().enumerate() {
            let mut stream_index = index as i64;
            let block_type = json::get_str(entry, &["type"]);
            if let (Some(streamed), Some(message_id)) = (&streamed, message_id) {
                let cursor = {
                    let mut cursors = self.snapshot_block_cursor.borrow_mut();
                    let next = cursors.entry(message_id.to_owned()).or_insert(0);
                    *next += 1;
                    *next - 1
                };
                let same_type = |block_type_streamed: &str| Some(block_type_streamed) == block_type;
                let stream_closed = |index: i64| {
                    let blocks = turn.assistant_text_blocks.borrow();
                    blocks.get(&text_block_key(block_message_id, index)).is_some_and(|block| block.borrow().stream_closed)
                };
                let block = streamed.get(cursor).filter(|candidate| same_type(&candidate.block_type)).or_else(|| {
                    // Out of step (a frame we never saw stream): take the first streamed block of this type that no text state occupies yet, so
                    // a desync degrades to the array position rather than to a duplicate.
                    streamed
                        .iter()
                        .find(|block| same_type(&block.block_type) && (block_type != Some("text") || !stream_closed(block.index)))
                });
                if let Some(block) = block {
                    stream_index = block.index;
                }
            }
            if block_type != Some("text") {
                continue;
            }
            let Some(text) = json::get_str(entry, &["text"]).filter(|text| !text.is_empty()) else {
                continue;
            };
            if let Some(created) = self.ensure_assistant_text_block(block_message_id, stream_index, Some(text)) {
                events.extend(created.events);
                if complete {
                    events.extend(self.complete_assistant_text_block(&created.state, true, "claude/assistant", message));
                }
            }
        }
        events
    }

    /// The `result`: the CLI's run is over.
    pub(super) fn handle_result_message(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        let turn = self.turn_state();
        let failure_hint = turn.as_ref().and_then(|turn| {
            let limited = !turn.rate_limits.borrow().rejected_types.is_empty() || turn.latest_assistant_rate_limited.get();
            let limit_hint = || "Claude usage limit reached. Send the message again once the limit resets.".to_owned();
            turn.authentication_failure_message.borrow().clone().or_else(|| limited.then(limit_hint))
        });
        let outcome = result_outcome(message, failure_hint.as_deref());
        // Nothing of a message still streaming can run after this (see `stream_run_ended`).
        self.stream_run_ended.set(true);

        let mut events = Vec::new();
        if outcome.status == RuntimeTurnState::Failed {
            events.push(self.error(
                outcome.error_message.as_deref().unwrap_or("Claude turn failed."),
                claude_error_class(message),
                Some(message.as_value().clone()),
                result_failure(message, turn.as_deref()),
            ));
        }
        events.extend(self.complete_turn(outcome.status, outcome.error_message.as_deref(), Some(message)));
        events
    }
}
