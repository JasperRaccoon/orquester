//! Port of apps/daemon/src/agent-host/adapters/grok/history.ts
//!
//! Grok adapter: projecting a provider-side transcript into runtime events (E6, `AgentAdapter.projectHistory`).
//!
//! A thread resumed from a conversation the host has never seen has an empty timeline while the provider happily knows the whole
//! conversation. This module turns what Grok replays into the §4.2 events a timeline is built from, stamped so the fold can tell
//! reconstructed history from live traffic.
//!
//! **What Grok actually gives us.** There is no transcript RPC. The one source is the `session/load` replay (README 10): ordinary
//! `session/update` frames with `_meta.isReplay: true`, plus the xAI-private ones under `_x.ai/session/update`, a method name T3 does
//! not register at all, which is why an adapter that only knows `_x.ai/session_notification` sees none of the `turn_completed` rows
//! that delimit the turns.
//!
//! **What the replay holds.** The session's persisted update log with its streamed chunks already coalesced: a turn comes back as its
//! prompt, its reasoning and answer text in the order they were written, and every tool call, which this module folds into one row per
//! call, as the live path does. Token usage is still reported `unavailable` for every projected turn even when a replayed
//! `turn_completed` carries a usage block: the cost line belongs to the turns that ran in this thread.
use super::background_tasks::task_snapshot_end;
use super::normalizer_state::{GrokEventStamp, as_record, raw_frame, text_argument};
use super::session_tools::{GrokToolCallView, is_grok_session_tool_call};
use super::subagents::{GROK_TOOL_NAMESPACE, SPAWN_SUBAGENT_TOOL, finished_status, subagent_answer_text};
use indexmap::IndexMap;
use orq_adapter_grok_1::agent_host::adapters::grok::goal::goal_command_from_reminder;
use orq_adapter_grok_1::agent_host::adapters::grok::tool_output::{
    acp_kind_from_vendor_kind, bound_raw_output, bound_tool_content, extract_tool_command, item_type_from_tool_kind, normalize_tool_kind,
    tool_content_text,
};
use orq_adapter_grok_1::agent_host::adapters::grok::xai_meta::xai_tool_meta;
use orq_adapters_1::agent_host::adapters::attachment_lines::strip_attachment_path_lines;
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::strip_fork_handoff;
use orq_agent_host_orchestration_1::agent_host::orchestration::pending_wake::is_host_restart_prompt;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, GROK_USE_TOOL_NAME, HISTORICAL_RAW_SOURCE, ItemLifecyclePayload, ProviderThreadTurnSnapshot, RuntimeEvent,
    RuntimeEventBase, RuntimeEventBody, RuntimeItemStatus, RuntimeTaskCompletedStatus, RuntimeTurnState, TaskAgentLinkage,
    TaskCompletedPayload, ThreadSnapshot, ToolLifecycleItemType, TurnCompletedPayload, TurnStartedPayload, TurnTokenUsage,
    TurnTokenUsageStatus,
};
use rt::{json, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::rc::Rc;

/// The method stamped on every projected event's `raw`. The SOURCE is `HISTORICAL_RAW_SOURCE`, which is what a consumer keys on to know
/// the event describes something that already happened. The method is kept alongside it because it names *which* provider channel the
/// row was reconstructed from, the only way to tell a Grok projection from any other once the source is shared.
const GROK_HISTORY_RAW_METHOD: &str = "_x.ai/session/update#replay";

/// `_meta["x.ai/tool"]`: the CLI's own name, kind and namespace for a replayed call's tool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GrokHistoryVendor {
    pub name: String,
    pub kind: String,
    pub namespace: String,
    pub read_only: bool,
}

/// A [`GrokHistoryItem::ToolCall`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GrokHistoryToolCall {
    pub tool_call_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// ACP's `kind`, as the latest frame that named one said it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor: Option<GrokHistoryVendor>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<Value>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub locations: Option<Value>,
}

/// A [`GrokHistoryItem::TaskCompleted`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrokHistoryTaskCompleted {
    pub task_id: String,
    pub status: RuntimeTaskCompletedStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
}

/// A [`GrokHistoryItem::ObservedTurn`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GrokHistoryObservedTurn {
    pub provider_prompt_id: Option<String>,
    pub stop_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancellation_category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// One opaque item of a `ThreadSnapshot` turn (§4.1 calls these opaque; this is the shape THIS adapter puts in them, as JSON:
/// `rt::json::to_value(&item)`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GrokHistoryItem {
    UserMessage { text: String },
    AssistantMessage { text: String },
    Reasoning { text: String },
    ToolCall(GrokHistoryToolCall),
    /// A background task's end the replay recorded (`subagent_finished`, `task_completed`): the live path's `task.completed` row.
    TaskCompleted(GrokHistoryTaskCompleted),
    /// A turn this process observed live; it carries no restorable content.
    ObservedTurn(GrokHistoryObservedTurn),
}

/// What [`project_grok_history`] is given.
#[derive(Clone)]
pub struct ProjectHistoryDeps {
    pub thread_id: String,
    pub stamp: Rc<dyn Fn() -> GrokEventStamp>,
}

/// Project a `ThreadSnapshot` into the events a timeline is rebuilt from.
///
/// Per turn: `turn.started`, then an `item.completed` for each restorable item, then `turn.completed {state:"completed", tokenUsage:
/// unavailable}`. A turn with nothing restorable (the `observed_turn` marker, i.e. a turn this process ran and already streamed)
/// contributes nothing, because its events are already in the host's log and projecting them again would double them.
///
/// Empty when there is nothing to project.
pub fn project_grok_history(snapshot: &ThreadSnapshot, deps: &ProjectHistoryDeps) -> Vec<RuntimeEvent> {
    snapshot.turns.iter().flat_map(|turn| project_turn(turn, deps)).collect()
}

fn project_turn(turn: &ProviderThreadTurnSnapshot, deps: &ProjectHistoryDeps) -> Vec<RuntimeEvent> {
    let items: Vec<GrokHistoryItem> = turn
        .items
        .iter()
        .filter_map(|item| json::from_ref(item).ok())
        .filter(|item| !matches!(item, GrokHistoryItem::ObservedTurn(_)))
        .collect();
    if items.is_empty() {
        return Vec::new();
    }

    let raw = raw_frame(HISTORICAL_RAW_SOURCE, GROK_HISTORY_RAW_METHOD, serde_json::json!({ "turnId": turn.id }));
    let event = |body: RuntimeEventBody, item_id: Option<String>| {
        let stamp = (deps.stamp)();
        let base = RuntimeEventBase {
            event_id: stamp.event_id,
            thread_id: deps.thread_id.clone(),
            created_at: stamp.created_at,
            turn_id: Some(turn.id.clone()),
            item_id,
            raw: Some(raw.clone()),
            ..Default::default()
        };
        RuntimeEvent::new(base, body)
    };
    let mut events = vec![event(RuntimeEventBody::TurnStarted(TurnStartedPayload::default()), None)];

    for (index, item) in items.into_iter().enumerate() {
        let index = index + 1;
        events.push(match item {
            GrokHistoryItem::UserMessage { text } => {
                if is_host_restart_prompt(&text) {
                    // The host's own prompt after a restart: live, no message row.
                    continue;
                }
                // The replay echoes the text the adapter SENT, with any `Attached files:` block it appended (`attachment_lines.rs`):
                // provider input, not the user's own text. Stripped here, from the whole collected message: a chunk is not a message,
                // and a block can straddle two. A goal's message is replayed as the CLI's ~6 KB goal `<system-reminder>`, never the
                // `/goal …` that was typed, so it reads as that command instead (goals §6.3 item 5).
                let text = goal_command_from_reminder(&text).unwrap_or(text);
                let text = strip_fork_handoff(&text);
                let text = strip_attachment_path_lines(&text);
                event(text_item(CanonicalItemType::UserMessage, text), Some(format!("{}:user:{index}", turn.id)))
            }
            GrokHistoryItem::AssistantMessage { text } => {
                event(text_item(CanonicalItemType::AssistantMessage, &text), Some(format!("{}:assistant:{index}", turn.id)))
            }
            // The same reasoning row the live `agent_thought_chunk`s build, as Claude's projection restores its thinking blocks.
            GrokHistoryItem::Reasoning { text } => {
                event(text_item(CanonicalItemType::Reasoning, &text), Some(format!("{}:reasoning:{index}", turn.id)))
            }
            GrokHistoryItem::ToolCall(item) => {
                event(RuntimeEventBody::ItemCompleted(tool_call_payload(&item)), Some(item.tool_call_id))
            }
            GrokHistoryItem::TaskCompleted(GrokHistoryTaskCompleted { task_id, status, task_type, summary, exit_code }) => {
                let linkage = TaskAgentLinkage { task_type, ..Default::default() };
                let payload = TaskCompletedPayload { linkage, summary, exit_code, ..TaskCompletedPayload::new(task_id, status) };
                event(RuntimeEventBody::TaskCompleted(payload), None)
            }
            GrokHistoryItem::ObservedTurn(_) => continue,
        });
    }

    let mut completed = TurnCompletedPayload::new(RuntimeTurnState::Completed);
    completed.stop_reason = Some(None);
    // Never `complete`: a replayed `turn_completed`'s usage is the original turn's, and the cost line belongs to the turns that ran here.
    completed.token_usage = Some(TurnTokenUsage::new(TurnTokenUsageStatus::Unavailable, false));
    events.push(event(RuntimeEventBody::TurnCompleted(completed), None));
    events
}

/// A restored message's or thinking block's row.
fn text_item(item_type: CanonicalItemType, text: &str) -> RuntimeEventBody {
    let mut payload = ItemLifecyclePayload::new(item_type);
    payload.status = Some(RuntimeItemStatus::Completed);
    payload.detail = Some(text.to_owned());
    payload.data = Some(serde_json::json!({ "text": text }));
    RuntimeEventBody::ItemCompleted(payload)
}

/// One finished tool call's row: the shape the live path writes for the call's last frame (`tool_calls.rs`), so a replayed shell reads
/// as a command, an edit as a file change, a subagent launch as an agent launch. A call the replay never saw end (its turn was cut
/// short) is closed `failed` rather than left spinning: a historical row must never look live.
fn tool_call_payload(item: &GrokHistoryToolCall) -> ItemLifecyclePayload {
    let vendor = item.vendor.as_ref();
    let names_tool = |name: &str| vendor.is_some_and(|vendor| vendor.name == name && vendor.namespace == GROK_TOOL_NAMESPACE);
    // A session tool is an MCP call, as the live path files it (`tool_calls.rs`): by its qualified name, or, reached through `use_tool`
    // (the vendor block remembered across the call's frames), by `rawInput.tool_name`.
    let meta = vendor.map(|vendor| serde_json::json!({ "x.ai/tool": { "name": vendor.name, "namespace": vendor.namespace } }));
    let view = GrokToolCallView { title: item.title.as_deref(), meta: meta.as_ref(), raw_input: item.raw_input.as_ref() };
    let item_type = if names_tool(SPAWN_SUBAGENT_TOOL) {
        ToolLifecycleItemType::CollabAgentToolCall
    } else if is_grok_session_tool_call(Some(view), names_tool(GROK_USE_TOOL_NAME)) {
        ToolLifecycleItemType::McpToolCall
    } else {
        item_type_from_tool_kind(acp_kind_from_vendor_kind(vendor.map(|vendor| vendor.kind.as_str())).or(item.tool_kind.as_deref()))
    };
    let completed = item.status.as_deref() == Some("completed");
    let command = extract_tool_command(item.raw_input.as_ref(), item.title.as_deref());
    let content_text = tool_content_text(item.content.as_ref());
    // On a FAILED call the content is the reason; everywhere else the command is the better summary: the live path's order.
    let detail = if completed { command.clone().or(content_text) } else { content_text.or_else(|| command.clone()) };

    let mut data = Map::new();
    data.insert("toolUseId".to_owned(), item.tool_call_id.as_str().into());
    if let Some(kind) = &item.tool_kind {
        data.insert("kind".to_owned(), kind.as_str().into());
    }
    if let Some(command) = command {
        data.insert("command".to_owned(), command.into());
    }
    if let Some(vendor) = vendor {
        data.insert("vendorTool".to_owned(), vendor.name.as_str().into());
        data.insert("readOnly".to_owned(), vendor.read_only.into());
    }
    let read = [("rawInput", &item.raw_input), ("rawOutput", &item.raw_output), ("content", &item.content), ("locations", &item.locations)];
    for (key, value) in read {
        if let Some(value) = value {
            data.insert(key.to_owned(), value.clone());
        }
    }
    let mut payload = ItemLifecyclePayload::new(item_type.into());
    payload.status = Some(if completed { RuntimeItemStatus::Completed } else { RuntimeItemStatus::Failed });
    payload.title = item.title.clone();
    payload.detail = detail.or_else(|| item.title.clone());
    payload.data = Some(Value::Object(data));
    payload
}

// --- Collecting the replay ---

/// The text item a chunk kind accumulates into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextKind {
    UserMessage,
    AssistantMessage,
    Reasoning,
}

impl TextKind {
    fn of_chunk(kind: &str) -> Option<Self> {
        match kind {
            "user_message_chunk" => Some(Self::UserMessage),
            "agent_message_chunk" => Some(Self::AssistantMessage),
            "agent_thought_chunk" => Some(Self::Reasoning),
            _ => None,
        }
    }

    fn item(self, text: String) -> GrokHistoryItem {
        match self {
            Self::UserMessage => GrokHistoryItem::UserMessage { text },
            Self::AssistantMessage => GrokHistoryItem::AssistantMessage { text },
            Self::Reasoning => GrokHistoryItem::Reasoning { text },
        }
    }
}

/// Accumulates the frames `session/load` replays into turns.
///
/// The delimiter is the private channel's `turn_completed`, which names its `prompt_id`, the provider's own turn id. Items keep the
/// order the replay wrote them in: consecutive chunks of one kind are one message, a chunk of another kind or a tool call ends it. A
/// tool call's frames fold into the one item its first frame opened. Anything left over at the end is a turn the agent never finished
/// recording, and is kept under a synthetic id so it is not silently lost.
#[derive(Default)]
pub struct GrokHistoryCollector {
    turns: Vec<ProviderThreadTurnSnapshot>,
    pending: Vec<GrokHistoryItem>,
    /// The open turn's calls by id, each at its index in `pending`.
    calls: IndexMap<String, usize>,
    segment: Option<(TextKind, String)>,
}

impl GrokHistoryCollector {
    /// `new GrokHistoryCollector()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// One replayed `session/update` body.
    pub fn observe_acp_update(&mut self, update: &Map<String, Value>) {
        let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else { return };
        if let Some(text_kind) = TextKind::of_chunk(kind) {
            let hidden = as_record(update.get("_meta")).and_then(|meta| meta.get("hideFromScrollback")) == Some(&Value::Bool(true));
            if text_kind == TextKind::UserMessage && hidden {
                // A prompt the CLI wrote itself and hides from its own scrollback: a background subagent's or monitor's report that
                // wakes the agent. Live, the wake turn has no user row; the end is its own task row, replayed from `subagent_finished`
                // / `task_completed` (`observe_xai_update`).
                return;
            }
            let text = text_of(update.get("content"));
            if text.is_empty() {
                return;
            }
            match &mut self.segment {
                Some((kind, segment)) if *kind == text_kind => segment.push_str(text),
                _ => {
                    self.flush_text();
                    self.segment = Some((text_kind, text.to_owned()));
                }
            }
            return;
        }
        if kind == "tool_call" || kind == "tool_call_update" {
            self.observe_tool_call(update);
        }
    }

    /// One replayed `_x.ai/session/update` body.
    pub fn observe_xai_update(&mut self, update: &Map<String, Value>) {
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("subagent_finished" | "task_completed") => {
                if let Some(end) = task_end_of(update) {
                    self.flush_text();
                    self.pending.push(GrokHistoryItem::TaskCompleted(end));
                }
            }
            Some("turn_completed") => self.close_turn(update.get("prompt_id").and_then(Value::as_str)),
            _ => {}
        }
    }

    /// Every turn the replay produced, oldest first. Closes the open one.
    pub fn snapshot_turns(&mut self) -> Vec<ProviderThreadTurnSnapshot> {
        self.close_turn(None);
        self.turns.clone()
    }

    fn observe_tool_call(&mut self, update: &Map<String, Value>) {
        let Some(tool_call_id) = update.get("toolCallId").and_then(Value::as_str).filter(|id| !str16::trim(id).is_empty()) else { return };
        let at = self.calls.get(tool_call_id).copied();
        // Replaced below, so what it held can move out.
        let previous = match at.and_then(|at| self.pending.get_mut(at)) {
            Some(GrokHistoryItem::ToolCall(call)) => std::mem::take(call),
            _ => GrokHistoryToolCall::default(),
        };
        let text = |key: &str| update.get(key).and_then(Value::as_str).map(str::to_owned);
        // `null` leaves what an earlier frame said, as an absent field does.
        let value = |key: &str| update.get(key).filter(|value| !value.is_null()).cloned();
        let bounded = |key: &str, bound: fn(&Rc<Value>) -> Rc<Value>| value(key).map(|value| Rc::unwrap_or_clone(bound(&Rc::new(value))));
        let vendor = xai_tool_meta(update.get("_meta")).map(|vendor| GrokHistoryVendor {
            kind: vendor.kind.as_str().to_owned(),
            name: vendor.name,
            namespace: vendor.namespace,
            read_only: vendor.read_only,
        });
        let next = GrokHistoryItem::ToolCall(GrokHistoryToolCall {
            tool_call_id: tool_call_id.to_owned(),
            title: text("title").filter(|title| !title.is_empty()).or(previous.title),
            tool_kind: normalize_tool_kind(update.get("kind").and_then(Value::as_str)).map(str::to_owned).or(previous.tool_kind),
            status: text("status").or(previous.status),
            vendor: vendor.or(previous.vendor),
            raw_input: value("rawInput").or(previous.raw_input),
            raw_output: bounded("rawOutput", bound_raw_output).or(previous.raw_output),
            content: bounded("content", bound_tool_content).or(previous.content),
            locations: value("locations").or(previous.locations),
        });
        if let Some(open) = at.and_then(|at| self.pending.get_mut(at)) {
            *open = next;
            return;
        }
        // A tool call ends the text before it.
        self.flush_text();
        self.calls.insert(tool_call_id.to_owned(), self.pending.len());
        self.pending.push(next);
    }

    fn flush_text(&mut self) {
        // Never empty: a segment opens with its first chunk's text.
        if let Some((kind, text)) = self.segment.take() {
            self.pending.push(kind.item(text));
        }
    }

    fn close_turn(&mut self, prompt_id: Option<&str>) {
        self.flush_text();
        if self.pending.is_empty() {
            return;
        }
        let id = prompt_id.map_or_else(|| format!("grok-history-{}", self.turns.len() + 1), str::to_owned);
        let items = std::mem::take(&mut self.pending).iter().map(json::to_value).collect();
        self.turns.push(ProviderThreadTurnSnapshot { id, items });
        self.calls.clear();
    }
}

/// A replayed `subagent_finished` or `task_completed` as the end the live path reports for it (`subagent_finished`, `task_completed`),
/// or `None` when it names no task.
fn task_end_of(update: &Map<String, Value>) -> Option<GrokHistoryTaskCompleted> {
    if update.get("sessionUpdate").and_then(Value::as_str) == Some("task_completed") {
        let end = task_snapshot_end(update)?;
        return Some(GrokHistoryTaskCompleted {
            task_id: end.task_id,
            status: end.status,
            task_type: None,
            summary: json::non_empty(end.output.as_deref().map(str16::trim)).map(str::to_owned),
            exit_code: end.exit_code,
        });
    }
    let task_id = text_argument(Some(update), "subagent_id")?;
    let status = finished_status(update.get("status"), update.get("error"));
    let answer = subagent_answer_text(update.get("output").and_then(Value::as_str));
    let error = text_argument(Some(update), "error").map(str::to_owned);
    Some(GrokHistoryTaskCompleted {
        task_id: task_id.to_owned(),
        status,
        task_type: Some("subagent".to_owned()),
        summary: if status == RuntimeTaskCompletedStatus::Completed { answer } else { error.or(answer) },
        exit_code: None,
    })
}

/// A text block's text, `""` for anything else.
fn text_of(content: Option<&Value>) -> &str {
    let text = content.filter(|content| json::get_str(content, &["type"]) == Some("text")).and_then(|content| json::get_str(content, &["text"]));
    text.unwrap_or("")
}
