//! `normalize.ts` 1308–1543, 2499–2827, 4735–4790 and 4919–4947: the demux, thread identity, compaction and the `system` frames.
use super::ClaudeNormalizer;
use super::events::{EventExtra, sdk_raw};
use super::nested::nested_parent;
use super::state::PendingCompaction;
use claude_sdk::SDKMessage;
use orq_adapter_claude_1::agent_host::adapters::claude::classify::{safe_json, trimmed_string};
use orq_adapter_claude_1::agent_host::adapters::claude::usage::{CompactBoundarySnapshotInput, compact_boundary_snapshot};
use orq_agent_host_support_1::agent_host::store::raw_log::scrub_frame;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AuthStatusPayload, HookCompletedPayload, HookOutcome, HookProgressPayload, HookStartedPayload, ModelReroutedPayload, RuntimeErrorClass,
    RuntimeEvent, RuntimeEventBody, RuntimeEventRaw, RuntimeSessionState, RuntimeThreadState, ThreadStartedPayload,
    ThreadStateChangedPayload, ToolDeniedPayload, ToolProgressPayload,
};
use rt::json::{self, Map, Value};
use rt::{Error, Result, str16};

/// Wire-only frames that are real but absent from the SDK's exported union. `command_lifecycle` alone is two or three frames per turn
/// (fixtures README observation 6); without this they would each become a spurious `runtime.warning`.
const UNDECLARED_TOP_LEVEL_TYPES: [&str; 2] = ["command_lifecycle", "keep_alive"];
const UNDECLARED_SYSTEM_SUBTYPES: [&str; 2] = ["vcs_state_changed", "code_change_published"];

/// The opening sentence of the CLI's own compaction summary. Only ever used when a boundary named no `anchor_uuid`: the anchor is the real
/// join.
const COMPACT_SUMMARY_PREAMBLE: &str = "This session is being continued from a previous conversation that ran out of context.";

/// What [`describe_unknown_sdk_message`]'s preview leaves out.
const SDK_MESSAGE_NOISE_KEYS: [&str; 5] = ["type", "subtype", "uuid", "session_id", "parent_tool_use_id"];

fn preview_unknown_sdk_content(message: &Value) -> Option<String> {
    let fields = message.as_object()?.iter().filter(|(key, _)| !SDK_MESSAGE_NOISE_KEYS.contains(&key.as_str()));
    let fields: Map<String, Value> = fields.map(|(key, value)| (key.clone(), value.clone())).collect();
    if fields.is_empty() {
        return None;
    }
    let preview = safe_json(&scrub_frame(&fields.into(), &[]))?;
    Some(if str16::len(&preview) > 200 { format!("{}...", &preview[..str16::byte_index(&preview, 197)]) } else { preview })
}

/// `<kind> is not handled`, with a preview of what it carried.
fn describe_unknown_sdk_message(kind: &str, message: &Value) -> String {
    match preview_unknown_sdk_content(message) {
        None => format!("{kind} is not handled."),
        Some(preview) => format!("{kind} is not handled: {preview}"),
    }
}

/// `String(value)`.
fn js_string(value: Option<&Value>) -> String {
    value.map_or_else(|| "undefined".to_owned(), json::string)
}

/// The string field `key`, `""` without one: the SDK types it as always there.
fn required(message: &SDKMessage, key: &str) -> String {
    message.str(key).unwrap_or_default().to_owned()
}

/// The string field `key`, when it is one and says something.
fn said(message: &SDKMessage, key: &str) -> Option<String> {
    json::non_empty(message.str(key)).map(str::to_owned)
}

/// The error JS raises when there is nothing to read the property `key` from.
fn nothing_to_read(key: &str) -> Error {
    Error::type_error(format!("Cannot read properties of undefined (reading '{key}')"))
}

/// `value`, an object whose property `key` is read next; anything else is as good as missing.
pub(super) fn holder<'v>(value: Option<&'v Value>, key: &str) -> Result<&'v Value> {
    value.filter(|value| value.is_object()).ok_or_else(|| nothing_to_read(key))
}

/// `value`, a string whose property `key` is read next.
pub(super) fn text_holder<'v>(value: Option<&'v Value>, key: &str) -> Result<&'v str> {
    value.and_then(Value::as_str).ok_or_else(|| nothing_to_read(key))
}

/// `compact_metadata.preserved_messages.anchor_uuid`, falling back to `preserved_segment.anchor_uuid`: the same uuid in every capture, but the
/// two blocks are written independently and either may be absent.
fn compaction_anchor_uuid(compact_metadata: Option<&Value>) -> Option<String> {
    let record = compact_metadata?;
    ["preserved_messages", "preserved_segment"].iter().find_map(|block| trimmed_string(json::get(record, &[block, "anchor_uuid"])))
}

/// `compact_metadata.preserved_messages.all_uuids`, falling back to `uuids` on a CLI that does not ship the wider list. `None` when the frame
/// names nothing, so a caller can tell "no constraint" from "nothing survived".
fn read_preserved_uuids(compact_metadata: Option<&Value>) -> Option<Vec<String>> {
    let preserved = json::get_object(compact_metadata?, &["preserved_messages"])?;
    let uuids = |key: &str| Some(read_string_array(preserved.get(key))).filter(|uuids| !uuids.is_empty());
    uuids("all_uuids").or_else(|| uuids("uuids"))
}

/// A JSON array's non-empty strings; empty for anything else.
pub(super) fn read_string_array(value: Option<&Value>) -> Vec<String> {
    let entries = value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    entries.filter(|entry| !entry.is_empty()).map(str::to_owned).collect()
}

impl ClaudeNormalizer {
    /// One SDK message in, the runtime events it means out.
    pub fn handle_message(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        if let Some(on_raw_frame) = &self.options.on_raw_frame {
            on_raw_frame(message);
        }

        // A compaction boundary is held for exactly one frame, because the summary the CLI is about to send belongs on its marker (see
        // `pending_compaction`). This frame either IS that summary, or it releases the marker ahead of itself.
        let summary = self.compaction_summary_of(message);
        let mut events = self.ensure_thread_id(message);
        events.extend(self.release_pending_compaction(summary.as_deref()));
        if summary.is_some() {
            return events;
        }
        events.extend(self.guarded(message, self.frame_events(message)));
        events
    }

    /// What one frame means, or the error row for a frame whose shape the CLI changed under this adapter: it ends neither the message loop nor
    /// the turn a held frame is replayed into.
    pub(super) fn guarded(&self, message: &SDKMessage, read: Result<Vec<RuntimeEvent>>) -> Vec<RuntimeEvent> {
        read.unwrap_or_else(|error| {
            let text = format!("Failed to process a Claude frame: {}", error.message());
            vec![self.error(&text, RuntimeErrorClass::Unknown, Some(message.as_value().clone()), None)]
        })
    }

    fn frame_events(&self, message: &SDKMessage) -> Result<Vec<RuntimeEvent>> {
        let mut events = Vec::new();
        let kind = message.type_();
        if UNDECLARED_TOP_LEVEL_TYPES.contains(&kind) {
            // Wire-only bookkeeping with no user-facing lifecycle.
            return Ok(events);
        }
        match kind {
            // Declared by the SDK (`SDKActiveGoalMessage`) but only in its stdout union, never in `SDKMessage`; it is not bookkeeping to drop:
            // it IS the goal.
            "active_goal" => events.extend(self.handle_active_goal(message)),
            "stream_event" => events.extend(self.handle_stream_event(message)?),
            "user" => events.extend(self.handle_user_message(message)),
            "assistant" => events.extend(self.handle_assistant_message(message)),
            "result" => events.extend(self.handle_result_message(message)),
            "system" => events.extend(self.handle_system_message(message)?),
            "tool_progress" => events.push(self.tool_progress_event(message)),
            "auth_status" => {
                let raw = RuntimeEventRaw {
                    message_type: Some(kind.to_owned()),
                    ..sdk_raw("claude/auth_status", message.as_value().clone())
                };
                let output = message.get("output").and_then(Value::as_array);
                let payload = AuthStatusPayload {
                    is_authenticating: message.get("isAuthenticating").and_then(Value::as_bool),
                    output: output.map(|lines| lines.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
                    error: message.str("error").map(str::to_owned),
                };
                events.push(RuntimeEvent::new(self.active_base(Some(raw)), RuntimeEventBody::AuthStatus(payload)));
            }
            "rate_limit_event" => events.extend(self.handle_rate_limit_event(message)),
            // Deliberately consumed: `tool.summary`, `prompt_suggestion` and a CLI-side conversation-id swap have no surface in the union,
            // and this adapter keeps its own thread identity and resume cursor.
            "tool_use_summary" | "prompt_suggestion" | "conversation_reset" => {}
            _ => {
                let kind = format!("Claude SDK message '{}'", js_string(message.get("type")));
                let text = describe_unknown_sdk_message(&kind, message);
                events.push(self.warning(&text, Some(message.as_value().clone()), None));
            }
        }
        Ok(events)
    }

    /// A call's heartbeat, owned by the CALL: the in-flight tool's owner, else the agent its frame's `parent_tool_use_id` names. `task_id`
    /// counts only for a surfaced subagent, and only when neither the call nor the frame names an owner (fixtures README observation 22). It
    /// rides the call's own turn, as every event of the call does.
    fn tool_progress_event(&self, message: &SDKMessage) -> RuntimeEvent {
        let tool_use_id = required(message, "tool_use_id");
        let tool = self.in_flight_entry(&tool_use_id).map(|(_, tool)| tool);
        let (turn_id, owner) = match &tool {
            Some(tool) => (tool.turn_id.clone(), tool.agent_id.clone()),
            None => {
                let named = nested_parent(message).and_then(|parent| self.resolve_nested_owner(&parent, message));
                let task = || message.str("task_id").filter(|task_id| self.is_surfaced_subagent(task_id)).map(str::to_owned);
                (self.active_turn_id(), named.or_else(task))
            }
        };
        let raw = RuntimeEventRaw {
            message_type: Some(message.type_().to_owned()),
            ..sdk_raw("claude/tool_progress", message.as_value().clone())
        };
        let base = self.base(EventExtra {
            turn_id,
            provider_item_id: Some(tool_use_id.clone()),
            agent_id: owner.clone(),
            raw: Some(raw),
            ..Default::default()
        });
        let payload = ToolProgressPayload {
            tool_use_id,
            tool_name: message.str("tool_name").map(str::to_owned),
            summary: None,
            elapsed_seconds: message.get("elapsed_time_seconds").and_then(json::num),
            task_id: owner,
        };
        RuntimeEvent::new(base, RuntimeEventBody::ToolProgress(payload))
    }

    /// The text of the synthetic summary frame the held boundary is waiting for, or `None` for every other frame. The anchor is the join; the
    /// preamble match is only the fallback for a boundary that named no anchor (fixtures README observation 20).
    fn compaction_summary_of(&self, message: &SDKMessage) -> Option<String> {
        let pending = self.pending_compaction.borrow();
        let pending = pending.as_ref()?;
        if message.type_() != "user" || message.get("isSynthetic") != Some(&Value::Bool(true)) {
            return None;
        }
        if message.get("parent_tool_use_id").is_some_and(|parent| !parent.is_null()) {
            return None;
        }
        let content = json::get_str(message, &["message", "content"]).filter(|content| !str16::trim(content).is_empty())?;
        let ours = match &pending.anchor_uuid {
            Some(anchor_uuid) => message.uuid() == Some(anchor_uuid),
            None => content.starts_with(COMPACT_SUMMARY_PREAMBLE),
        };
        ours.then(|| content.to_owned())
    }

    /// Emit a held compaction marker, with the summary when one was found. Every exit from the one-frame hold goes through here: the next
    /// frame, a turn end and a closing session alike, so the marker can never be lost.
    pub(super) fn release_pending_compaction(&self, summary: Option<&str>) -> Vec<RuntimeEvent> {
        let mut events = self.pending_compaction.take().map(|pending| pending.events).unwrap_or_default();
        if let Some(summary) = summary {
            for event in &mut events {
                if let RuntimeEventBody::ThreadStateChanged(payload) = &mut event.body
                    && payload.state == RuntimeThreadState::Compacted
                {
                    payload.summary = Some(summary.to_owned());
                }
            }
        }
        events
    }

    /// `thread.started`, once, and the CLI's session id whenever a frame carries one. A `hook_*` frame carries no durable session id and must
    /// not move the resume cursor.
    fn ensure_thread_id(&self, message: &SDKMessage) -> Vec<RuntimeEvent> {
        let Some(session_id) = json::non_empty(message.session_id()) else {
            return Vec::new();
        };
        if message.subtype().is_some_and(|subtype| subtype.starts_with("hook_")) {
            return Vec::new();
        }
        *self.provider_session_id.borrow_mut() = Some(session_id.to_owned());
        if self.thread_started_emitted.replace(true) {
            return Vec::new();
        }
        let payload = ThreadStartedPayload { provider_thread_id: session_id.to_owned() };
        vec![RuntimeEvent::new(self.base(EventExtra::default()), RuntimeEventBody::ThreadStarted(payload))]
    }

    /// The `system` subtypes.
    fn handle_system_message(&self, message: &SDKMessage) -> Result<Vec<RuntimeEvent>> {
        let subtype = message.subtype().unwrap_or_default();
        if UNDECLARED_SYSTEM_SUBTYPES.contains(&subtype) {
            // Informational CLI notices; the work log already shows the underlying git/gh tool calls.
            return Ok(Vec::new());
        }

        let raw_subtype = js_string(message.get("subtype"));
        let raw = RuntimeEventRaw {
            message_type: Some(format!("system:{raw_subtype}")),
            ..sdk_raw(format!("claude/system/{raw_subtype}"), message.as_value().clone())
        };
        let detail = || Some(message.as_value().clone());
        let running = |reason: String| self.session_state_changed(RuntimeSessionState::Running, Some(&reason));

        Ok(match subtype {
            "init" => self.handle_init(message, raw),
            "status" => self.handle_status(message, raw),
            "compact_boundary" => {
                self.hold_compact_boundary(message, raw);
                Vec::new()
            }

            "hook_started" => {
                let payload = HookStartedPayload {
                    hook_id: required(message, "hook_id"),
                    hook_name: required(message, "hook_name"),
                    hook_event: required(message, "hook_event"),
                };
                vec![RuntimeEvent::new(self.active_base(Some(raw)), RuntimeEventBody::HookStarted(payload))]
            }
            "hook_progress" => {
                let payload = HookProgressPayload {
                    hook_id: required(message, "hook_id"),
                    stdout: said(message, "stdout"),
                    stderr: said(message, "stderr"),
                };
                vec![RuntimeEvent::new(self.active_base(Some(raw)), RuntimeEventBody::HookProgress(payload))]
            }
            "hook_response" => {
                let payload = HookCompletedPayload {
                    hook_id: required(message, "hook_id"),
                    outcome: message.str("outcome").and_then(HookOutcome::from_name).unwrap_or(HookOutcome::Error),
                    stdout: said(message, "stdout"),
                    stderr: said(message, "stderr"),
                    exit_code: message.get("exit_code").and_then(json::int),
                };
                vec![RuntimeEvent::new(self.active_base(Some(raw)), RuntimeEventBody::HookCompleted(payload))]
            }

            "task_started" => self.handle_task_started(message, raw),
            "task_progress" => self.handle_task_progress(message, raw),
            "task_updated" => self.handle_task_updated(message, raw)?,
            "task_notification" => self.handle_task_notification(message, raw),
            "background_tasks_changed" => self.handle_background_tasks_changed(message)?,

            // A transport-level retry heartbeat. Surfacing each attempt as a warning spammed T3's work log during a 502 storm; the terminal
            // result reports the real failure. Keep the session visibly alive.
            "api_retry" => {
                running(format!("api_retry:{}/{}", js_string(message.get("attempt")), js_string(message.get("max_retries"))))
            }

            "session_state_changed" => {
                let state = match message.str("state") {
                    Some("running" | "requires_action") => RuntimeSessionState::Running,
                    _ => RuntimeSessionState::Ready,
                };
                self.session_state_changed(state, Some(&format!("session_state:{}", js_string(message.get("state")))))
            }

            "notification" => match message.str("priority") {
                Some("high" | "immediate") => vec![self.warning(&required(message, "text"), detail(), None)],
                _ => Vec::new(),
            },

            "model_refusal_fallback" => {
                let content = required(message, "content");
                let payload = ModelReroutedPayload {
                    from_model: required(message, "original_model"),
                    to_model: required(message, "fallback_model"),
                    reason: trimmed_string(message.get("api_refusal_explanation")).unwrap_or_else(|| content.clone()),
                };
                let rerouted = RuntimeEvent::new(self.active_base(Some(raw)), RuntimeEventBody::ModelRerouted(payload));
                vec![rerouted, self.warning(&content, detail(), None)]
            }
            "model_refusal_no_fallback" => {
                let explanation = trimmed_string(message.get("api_refusal_explanation"));
                vec![self.warning(&explanation.unwrap_or_else(|| required(message, "content")), detail(), None)]
            }

            "informational" => match message.str("level") {
                Some("warning") => vec![self.warning(&required(message, "content"), detail(), None)],
                _ => Vec::new(),
            },

            "permission_denied" => {
                let tool_use_id = message.str("tool_use_id").map(str::to_owned);
                let agent_id = message.str("agent_id").map(str::to_owned);
                let base = self.base(EventExtra {
                    turn_id: self.active_turn_id(),
                    provider_item_id: tool_use_id.clone(),
                    agent_id: agent_id.clone(),
                    raw: Some(raw),
                    ..Default::default()
                });
                let payload = ToolDeniedPayload {
                    tool_name: required(message, "tool_name"),
                    tool_use_id,
                    reason: message.str("decision_reason").or_else(|| message.str("message")).map(str::to_owned),
                    agent_id,
                };
                vec![RuntimeEvent::new(base, RuntimeEventBody::ToolDenied(payload))]
            }

            "mirror_error" => {
                let text = format!("Claude workspace mirror error: {}", js_string(message.get("error")));
                vec![self.error(&text, RuntimeErrorClass::ProviderError, detail(), None)]
            }

            // Several per second during extended thinking (fixtures README observation 6). The union has no thinking-progress event, and one
            // runtime event per frame would flood the bus for a shimmer the reasoning deltas already drive. Consumed deliberately.
            "thinking_tokens" => Vec::new(),

            // Inner protocol/UX detail with no surface, consumed deliberately so none of them masquerades as an unknown-subtype warning.
            // `files_persisted` is in T3's union but excluded from ours.
            "local_command_output"
            | "plugin_install"
            | "commands_changed"
            | "memory_recall"
            | "elicitation_complete"
            | "control_request_progress"
            | "worker_shutting_down"
            | "files_persisted" => Vec::new(),

            _ => {
                let text = describe_unknown_sdk_message(&format!("Claude system message '{raw_subtype}'"), message);
                vec![self.warning(&text, detail(), None)]
            }
        })
    }

    /// `system/status`: ~3 per turn (fixtures README observation 6), deduped on the derived state, so the bus does not carry one event per frame.
    /// Every status maps to session `running` (`waiting` is derived from an unresolved request and is never emitted), but `compacting`
    /// ALSO opens a thread phase, because a `/compact` turn spends minutes with no assistant output and a generic "Working" is a lie the user
    /// cannot read.
    fn handle_status(&self, message: &SDKMessage, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        let status = message.get("status").filter(|status| !status.is_null());
        let reason = format!("status:{}", status.map_or_else(|| "active".to_owned(), json::string));
        let mut events = self.session_state_changed(RuntimeSessionState::Running, Some(&reason));
        if message.str("status") == Some("compacting") {
            if !self.compacting.replace(true) {
                let payload = ThreadStateChangedPayload::new(RuntimeThreadState::Compacting);
                events.push(RuntimeEvent::new(self.active_base(Some(raw)), RuntimeEventBody::ThreadStateChanged(payload)));
            }
            return events;
        }
        // The phase ends on the first NON-compacting status. A success is silent here: `compact_boundary` follows and reports the real
        // before/after counts. A failure has no boundary at all, so this is the only place the user can learn it did not happen.
        if self.compacting.replace(false) && message.str("compact_result") == Some("failed") {
            let reason =
                trimmed_string(message.get("compact_error")).unwrap_or_else(|| "Context compaction failed.".to_owned());
            let payload = ThreadStateChangedPayload {
                error: Some(reason.clone()),
                ..ThreadStateChangedPayload::new(RuntimeThreadState::CompactionFailed)
            };
            events.push(RuntimeEvent::new(self.active_base(Some(raw)), RuntimeEventBody::ThreadStateChanged(payload)));
            events.push(self.warning(&reason, Some(message.as_value().clone()), None));
        }
        events
    }

    /// `system/compact_boundary`: the other end of the phase the `compacting` status opened; a compaction that reached a boundary succeeded. Its
    /// events are HELD, not emitted: the CLI sends the summary it just wrote as the very next frame, and it belongs on this marker rather than in
    /// the timeline as an 18 KB "user message" nobody typed. One frame of latency, released by whatever comes next
    /// (`release_pending_compaction`).
    fn hold_compact_boundary(&self, message: &SDKMessage, raw: RuntimeEventRaw) {
        self.compacting.set(false);
        *self.prompt_cache_request.borrow_mut() = None;
        if let Some(turn) = self.turn_state() {
            *turn.latest_assistant_usage.borrow_mut() = None;
            turn.compacted_since_latest_assistant_usage.set(true);
        }
        let compact_metadata = message.get("compact_metadata");
        // `preserved_messages.all_uuids` names exactly the messages that survived the compaction, which is what lets a rollback say "that anchor
        // is gone" precisely instead of failing a deep-equal scan later (fixtures README observation 17).
        *self.preserved_message_uuids.borrow_mut() = read_preserved_uuids(compact_metadata);
        let snapshot = compact_boundary_snapshot(CompactBoundarySnapshotInput {
            compact_metadata,
            context_window: self.last_known_context_window.get(),
            total_processed_tokens: self.last_known_total_processed_tokens.get(),
        });
        let payload = ThreadStateChangedPayload {
            before_tokens: snapshot.as_ref().and_then(|snapshot| snapshot.last_used_tokens),
            after_tokens: snapshot.as_ref().map(|snapshot| snapshot.used_tokens),
            ..ThreadStateChangedPayload::new(RuntimeThreadState::Compacted)
        };
        let mut events =
            self.emit_thread_token_usage(snapshot, "claude/system/compact_boundary", message, self.active_turn_id());
        events.push(RuntimeEvent::new(self.active_base(Some(raw)), RuntimeEventBody::ThreadStateChanged(payload)));
        let anchor_uuid = compaction_anchor_uuid(compact_metadata);
        *self.pending_compaction.borrow_mut() = Some(PendingCompaction { events, anchor_uuid });
    }

    /// `system/init` is emitted once **per turn**, not once per session (fixtures README observation 5), so it is treated as idempotent state
    /// and diffed: only a model that differs from the one this adapter asked for becomes an event, and that is a real reroute.
    fn handle_init(&self, message: &SDKMessage, raw: RuntimeEventRaw) -> Vec<RuntimeEvent> {
        let model = trimmed_string(message.get("model"));
        if !self.init_seen.replace(true) {
            // Deliberately emits NO session state: `init` arrives once per turn, so the first one lands INSIDE the first turn and a `ready` here
            // would flip a running session back and forth (observed live on CLI 2.1.278). Session state is driven by the session and turn
            // lifecycle only.
            *self.last_init_model.borrow_mut() = model;
            return Vec::new();
        }
        let Some(model) = model else {
            return Vec::new();
        };
        let expected = self.expected_model.borrow().as_ref() == Some(&model);
        let previous = self.last_init_model.replace(Some(model.clone()));
        match previous {
            Some(from_model) if from_model != model && !expected => {
                let payload = ModelReroutedPayload {
                    from_model,
                    to_model: model,
                    reason: "The CLI reported a different model on this turn.".to_owned(),
                };
                vec![RuntimeEvent::new(self.active_base(Some(raw)), RuntimeEventBody::ModelRerouted(payload))]
            }
            _ => Vec::new(),
        }
    }
}
