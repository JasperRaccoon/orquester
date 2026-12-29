//! `normalize.ts` 1545–1976 and 4833–4836: the parent's `stream_event` frames and the assistant text blocks.
use super::ClaudeNormalizer;
use super::demux::holder;
use super::events::{EventExtra, sdk_raw, tool_item_payload};
use super::state::{AssistantTextBlockState, PromptCacheRequest, SharedTextBlock, StreamedBlock, ToolInFlight};
use super::step_list::extract_plan_steps_from_todo_input;
use claude_sdk::SDKMessage;
use orq_adapter_claude_1::agent_host::adapters::claude::classify::{
    classify_tool_item_type, is_todo_tool, safe_json, summarize_tool_request, title_for_tool, try_parse_json_record,
};
use orq_adapter_claude_1::agent_host::adapters::claude::usage::{claude_prompt_cache_ttl_ms, normalize_active_token_usage};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, ContentDeltaPayload, ItemLifecyclePayload, RuntimeContentStreamKind, RuntimeEvent, RuntimeEventBody,
    RuntimeItemStatus, TurnPlanUpdatedPayload,
};
use rt::Result;
use rt::json::{self, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// `assistant_text_blocks` key: the owning API message, then the content index.
pub(super) fn text_block_key(message_id: Option<&str>, index: i64) -> String {
    format!("{}:{index}", message_id.unwrap_or("?"))
}

/// The content index of an event that names none: a block of its own, as `undefined` is in TS, never block 0. The synthetic keys of nested calls
/// count down from -1 and never reach it.
const NO_INDEX: i64 = i64::MIN;

/// A stream event's content index.
fn event_index(event: &Value) -> i64 {
    event.get("index").and_then(json::int).unwrap_or(NO_INDEX)
}

/// `payload` of a `content.delta`.
fn content_delta(stream_kind: RuntimeContentStreamKind, delta: &str, index: i64) -> RuntimeEventBody {
    let content_index = Some(index).filter(|index| *index != NO_INDEX);
    RuntimeEventBody::ContentDelta(ContentDeltaPayload { content_index, ..ContentDeltaPayload::new(stream_kind, delta) })
}

/// What `ensure_assistant_text_block` found or made, and the events that announce a new one.
pub(super) struct EnsuredTextBlock {
    pub state: SharedTextBlock,
    pub events: Vec<RuntimeEvent>,
}

impl ClaudeNormalizer {
    /// One `stream_event` of the parent. A NESTED stream frame is dropped whole: every piece of state this keeps belongs to the PARENT's
    /// message, and a subagent's indexes restart at 0 just like the parent's. Nothing is lost: the CLI forwards a subagent's narration as
    /// COMPLETE `assistant`/`user` messages carrying `parent_tool_use_id`.
    pub(super) fn handle_stream_event(&self, message: &SDKMessage) -> Result<Vec<RuntimeEvent>> {
        let mut events = Vec::new();
        if message.get("parent_tool_use_id").is_some_and(|parent| !parent.is_null()) {
            return Ok(events);
        }
        let event = holder(message.event(), "type")?;
        let kind = json::get_str(event, &["type"]).unwrap_or_default();
        let started_id = json::get_str(event, &["message", "id"]);

        // The request started now, whether or not a turn claims its frames: its cache was written. A held frame replayed into its turn
        // (`replay_pre_turn_stream`) is the same request, already timed.
        if kind == "message_start" {
            let timed = started_id.is_some()
                && self.prompt_cache_request.borrow().as_ref().is_some_and(|request| request.message_id.as_deref() == started_id);
            if !timed {
                let request = PromptCacheRequest {
                    message_id: started_id.map(str::to_owned),
                    requested_at_ms: self.clock.now().ms().unwrap_or(0),
                    ttl_ms: claude_prompt_cache_ttl_ms(json::get(event, &["message", "usage"])),
                };
                *self.prompt_cache_request.borrow_mut() = Some(request);
            }
        }

        // A message streaming before its turn opens waits for it (`pre_turn_stream`).
        if self.turn_state.borrow().is_none() {
            let was_held = self.pre_turn_stream.borrow().is_some();
            if self.hold_pre_turn_frame(message) {
                if kind == "message_start" {
                    events.extend(self.wake_started());
                }
                return Ok(events);
            }
            // A held message that stopped with no turn claiming it: no woken turn is coming from it.
            if was_held && self.pre_turn_stream.borrow().is_none() {
                events.extend(self.wake_dropped());
            }
        }

        Ok(match kind {
            "message_start" => {
                // The join key for the per-block `assistant` frames that follow; the previous message's frames all preceded its stop, so its
                // join goes.
                if let Some(id) = started_id {
                    let mut streamed_blocks = self.streamed_blocks.borrow_mut();
                    if !streamed_blocks.contains_key(id) {
                        streamed_blocks.clear();
                        self.snapshot_block_cursor.borrow_mut().clear();
                        streamed_blocks.insert(id.to_owned(), Vec::new());
                    }
                    *self.stream_message_id.borrow_mut() = Some(id.to_owned());
                }
                // Processed, never held: a turn is open (`hold_pre_turn_frame`).
                *self.stream_message_turn_id.borrow_mut() = self.active_turn_id();
                self.stream_run_ended.set(false);
                events
            }
            "message_delta" => {
                // Cumulative for its message: a split it names replaces message_start's, one it omits keeps it.
                let usage = event.get("usage");
                let delta_ttl = claude_prompt_cache_ttl_ms(usage);
                if let (Some(_), Some(request)) = (delta_ttl, self.prompt_cache_request.borrow_mut().as_mut()) {
                    request.ttl_ms = delta_ttl;
                }
                let snapshot = normalize_active_token_usage(
                    usage,
                    self.last_known_context_window.get(),
                    self.last_known_total_processed_tokens.get(),
                );
                let method = "claude/stream_event/message_delta";
                events.extend(self.emit_thread_token_usage(snapshot, method, message, self.active_turn_id()));
                events
            }
            "content_block_delta" => self.handle_content_block_delta(message, event)?,
            "content_block_start" => self.handle_content_block_start(message, event)?,
            "content_block_stop" => {
                let key = text_block_key(self.stream_message_id.borrow().as_deref(), event_index(event));
                let block = self.turn_state().and_then(|turn| turn.assistant_text_blocks.borrow().get(&key).cloned());
                if let Some(block) = block {
                    block.borrow_mut().stream_closed = true;
                    events.extend(self.complete_assistant_text_block(&block, false, "claude/stream_event/content_block_stop", message));
                }
                events
            }
            _ => events,
        })
    }

    /// `content_block_delta`: text, thinking, or a call's input as it grows.
    fn handle_content_block_delta(&self, message: &SDKMessage, event: &Value) -> Result<Vec<RuntimeEvent>> {
        let mut events = Vec::new();
        let delta = holder(event.get("delta"), "type")?;
        let index = event_index(event);
        Ok(match json::get_str(delta, &["type"]).unwrap_or_default() {
            kind @ ("text_delta" | "thinking_delta") => {
                let Some(turn) = self.turn_state() else {
                    return Ok(events);
                };
                let thinking = kind == "thinking_delta";
                let text = if thinking { delta.get("thinking") } else { Some(holder(delta.get("text"), "length")?) };
                let text = text.and_then(Value::as_str).unwrap_or("");
                if text.is_empty() {
                    return Ok(events);
                }
                let raw = || Some(sdk_raw("claude/stream_event/content_block_delta", message.as_value().clone()));
                if thinking {
                    let base = self.base(EventExtra { turn_id: Some(turn.turn_id.clone()), raw: raw(), ..Default::default() });
                    events.push(RuntimeEvent::new(base, content_delta(RuntimeContentStreamKind::ReasoningSummaryText, text, index)));
                    return Ok(events);
                }
                let message_id = self.stream_message_id.borrow().clone();
                let block = self.ensure_assistant_text_block(message_id.as_deref(), index, None);
                let mut item_id = None;
                if let Some(block) = block {
                    let mut state = block.state.borrow_mut();
                    state.emitted_text_delta = true;
                    item_id = Some(state.item_id.clone());
                    events.extend(block.events);
                }
                let base = self.base(EventExtra { turn_id: Some(turn.turn_id.clone()), item_id, raw: raw(), ..Default::default() });
                events.push(RuntimeEvent::new(base, content_delta(RuntimeContentStreamKind::AssistantText, text, index)));
                events
            }
            "input_json_delta" => self.handle_input_json_delta(message, index, json::get_str(delta, &["partial_json"])),
            // `signature_delta` is the thinking block's cryptographic signature: it is neither reasoning text nor a summary, so it is dropped
            // rather than read as an unknown stream (fixtures README observation 17).
            _ => events,
        })
    }

    /// One chunk of a call's input: the row follows it each time the input parses to something new.
    fn handle_input_json_delta(&self, message: &SDKMessage, index: i64, partial_json: Option<&str>) -> Vec<RuntimeEvent> {
        let Some(partial_json) = partial_json else {
            return Vec::new();
        };
        let next = {
            let mut tools = self.in_flight_tools.borrow_mut();
            let Some(entry) = tools.get_mut(&index) else {
                return Vec::new();
            };
            let tool = Rc::make_mut(entry);
            tool.partial_input_json.push_str(partial_json);
            let parsed = try_parse_json_record(&tool.partial_input_json);
            let fingerprint = parsed.as_ref().filter(|parsed| !parsed.is_empty()).and_then(safe_json);
            if let Some(parsed) = parsed {
                tool.item_type = classify_tool_item_type(&tool.tool_name, Some(&parsed));
                tool.detail = Some(summarize_tool_request(&tool.tool_name, &parsed));
                tool.input = parsed;
            }
            tool.title = title_for_tool(tool.item_type).to_owned();
            if fingerprint.is_none() || tool.last_emitted_input_fingerprint == fingerprint {
                return Vec::new();
            }
            tool.last_emitted_input_fingerprint = fingerprint;
            entry.clone()
        };

        let raw = sdk_raw("claude/stream_event/content_block_delta/input_json_delta", message.as_value().clone());
        let body = RuntimeEventBody::ItemUpdated(tool_item_payload(&next, RuntimeItemStatus::InProgress));
        let mut events = vec![RuntimeEvent::new(self.tool_base(&next, raw), body)];

        // The legacy `TodoWrite` shape, kept so an older CLI still produces a plan. This CLI uses `TaskCreate`/`TaskUpdate`, folded from their
        // tool RESULTS instead (fixtures README observation 3). An empty list goes out too: it takes the last plan off the screen.
        if is_todo_tool(&next.tool_name)
            && let Some(plan) = extract_plan_steps_from_todo_input(&next.input)
        {
            let body = RuntimeEventBody::TurnPlanUpdated(TurnPlanUpdatedPayload { explanation: None, plan });
            events.push(RuntimeEvent::new(self.active_base(None), body));
        }
        events
    }

    /// `content_block_start`: a text block, or a call. Only the parent's own stream reaches here.
    fn handle_content_block_start(&self, message: &SDKMessage, event: &Value) -> Result<Vec<RuntimeEvent>> {
        let block = holder(event.get("content_block"), "type")?;
        let index = event_index(event);
        let block_type = json::get_str(block, &["type"]);
        let message_id = self.stream_message_id.borrow().clone();
        if let Some(message_id) = &message_id {
            let streamed = StreamedBlock { index, block_type: block_type.unwrap_or("unknown").to_owned() };
            self.streamed_blocks.borrow_mut().entry(message_id.clone()).or_default().push(streamed);
        }
        if block_type == Some("text") {
            let text = json::get_str(block, &["text"]).unwrap_or("");
            let entry = self.ensure_assistant_text_block(message_id.as_deref(), index, Some(text));
            return Ok(entry.map(|entry| entry.events).unwrap_or_default());
        }
        if !matches!(block_type, Some("tool_use" | "server_tool_use" | "mcp_tool_use")) {
            return Ok(Vec::new());
        }

        let tool_name = holder(block.get("name"), "trim")?.as_str().unwrap_or("");
        let input = json::get_object(block, &["input"]).cloned().unwrap_or_default();
        let item_type = classify_tool_item_type(tool_name, Some(&input));
        // With no turn open, a call processed here is the tail of a message whose turn ended while it still streamed (a message that begins with
        // no turn is held, `pre_turn_stream`): it is that message's turn's. When the CLI's run ended under it (`stream_run_ended`) the call can
        // never run: it is closed at once, `failed`, as that turn's end closes a call it cut, and one of a message that never had a turn is
        // dropped with the rest of it.
        let active_turn_id = self.active_turn_id();
        let run_ended = active_turn_id.is_none() && self.stream_run_ended.get();
        let turn_id = active_turn_id.or_else(|| self.stream_message_turn_id.borrow().clone());
        if run_ended && turn_id.is_none() {
            return Ok(Vec::new());
        }
        let tool = Rc::new(ToolInFlight {
            item_id: json::get_str(block, &["id"]).unwrap_or("").to_owned(),
            item_type,
            tool_name: tool_name.to_owned(),
            title: title_for_tool(item_type).to_owned(),
            detail: Some(summarize_tool_request(tool_name, &input)),
            last_emitted_input_fingerprint: if input.is_empty() { None } else { safe_json(&input) },
            input,
            partial_input_json: String::new(),
            agent_id: None,
            parent_tool_use_id: None,
            turn_id,
        });
        let raw = sdk_raw("claude/stream_event/content_block_start", message.as_value().clone());
        if !run_ended {
            self.in_flight_tools.borrow_mut().insert(index, tool.clone());
        }
        let body = RuntimeEventBody::ItemStarted(tool_item_payload(&tool, RuntimeItemStatus::InProgress));
        let mut started = vec![RuntimeEvent::new(self.tool_base(&tool, raw.clone()), body)];
        if run_ended {
            started.push(self.forced_tool_completion(&tool, RuntimeItemStatus::Failed, raw));
        }
        Ok(started)
    }

    /// The turn's text block at this message and index, opened when it is new. `None` with no turn. An empty `fallback_text` changes nothing.
    pub(super) fn ensure_assistant_text_block(
        &self,
        message_id: Option<&str>,
        index: i64,
        fallback_text: Option<&str>,
    ) -> Option<EnsuredTextBlock> {
        let turn = self.turn_state()?;
        let key = text_block_key(message_id, index);
        let existing = turn.assistant_text_blocks.borrow().get(&key).cloned();
        if let Some(state) = existing {
            if let Some(text) = fallback_text.filter(|text| !text.is_empty()) {
                state.borrow_mut().fallback_text = text.to_owned();
            }
            return Some(EnsuredTextBlock { state, events: Vec::new() });
        }
        let item_id = self.ids.message_id("msg");
        let state = Rc::new(RefCell::new(AssistantTextBlockState {
            item_id: item_id.clone(),
            block_index: index,
            emitted_text_delta: false,
            fallback_text: fallback_text.unwrap_or("").to_owned(),
            stream_closed: false,
            completion_emitted: false,
        }));
        turn.assistant_text_blocks.borrow_mut().insert(key, state.clone());
        turn.assistant_text_block_order.borrow_mut().push(state.clone());
        let base = self.base(EventExtra { turn_id: Some(turn.turn_id.clone()), item_id: Some(item_id), ..Default::default() });
        let body = RuntimeEventBody::ItemStarted(assistant_message(RuntimeItemStatus::InProgress));
        Some(EnsuredTextBlock { state, events: vec![RuntimeEvent::new(base, body)] })
    }

    /// Complete a text block once: when its stream closed, or at once with `force`. A block whose text never streamed still carries its text,
    /// or the timeline shows an empty bubble.
    pub(super) fn complete_assistant_text_block(&self, state: &SharedTextBlock, force: bool, method: &str, payload: &Value) -> Vec<RuntimeEvent> {
        let block = {
            let mut state = state.borrow_mut();
            if state.completion_emitted || (!state.stream_closed && !force) {
                return Vec::new();
            }
            state.completion_emitted = true;
            state.clone()
        };
        let base = || {
            self.base(EventExtra {
                turn_id: self.active_turn_id(),
                item_id: Some(block.item_id.clone()),
                raw: Some(sdk_raw(method, payload.clone())),
                ..Default::default()
            })
        };
        let mut events = Vec::new();
        if !block.emitted_text_delta && !block.fallback_text.is_empty() {
            let body = content_delta(RuntimeContentStreamKind::AssistantText, &block.fallback_text, block.block_index);
            events.push(RuntimeEvent::new(base(), body));
        }
        events.push(RuntimeEvent::new(base(), RuntimeEventBody::ItemCompleted(assistant_message(RuntimeItemStatus::Completed))));
        events
    }
}

/// `{ itemType: "assistant_message", status }`.
fn assistant_message(status: RuntimeItemStatus) -> ItemLifecyclePayload {
    ItemLifecyclePayload { status: Some(status), ..ItemLifecyclePayload::new(CanonicalItemType::AssistantMessage) }
}
