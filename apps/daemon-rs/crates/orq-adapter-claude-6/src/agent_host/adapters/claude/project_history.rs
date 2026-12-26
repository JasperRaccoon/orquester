//! Port of apps/daemon/src/agent-host/adapters/claude/project-history.ts
//!
//! Claude adapter: projecting the native transcript into §4.2 events.
//!
//! A resume replays **nothing** onto the message stream: the model answers from the loaded history, but not one `user` or `assistant` frame
//! crosses `query()` first (fixtures/claude README observation 8, `replayUuids: []`). So a resumed thread's timeline is rebuilt from the
//! provider's own transcript, read out-of-band by the history worker, rather than from the stream.
//!
//! Pure and synchronous: the reading already happened in `read_thread`. Every event carries `raw.source = HISTORICAL_RAW_SOURCE`, because a
//! consumer must be able to tell "this already happened" from a live frame.
//!
//! The shapes accepted are the two this adapter produces:
//! - a live turn's item: a bare message body, `{role, content}`; and
//! - a native transcript row: `{type, uuid, message}` as `getSessionMessages` returns it.
use indexmap::IndexMap;
use orq_adapter_claude_1::agent_host::adapters::claude::classify::{
    SUMMARY_MAX_CHARS, classify_tool_item_type, cli_denial_reason, extract_text_content, is_cli_denial_result, summarize_tool_request, title_for_tool,
    trimmed_string,
};
use orq_adapter_claude_2::agent_host::adapters::claude::workflow::{WORKFLOW_MEMBER_TASK_TYPE, WORKFLOW_TASK_TYPE, workflow_member_task_id};
use orq_adapter_claude_2::agent_host::adapters::claude::workflow_history::{
    WORKFLOW_HISTORY_ITEM_TYPE, WorkflowHistoryAgent, WorkflowHistoryRun, WorkflowHistoryStatus,
};
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::parse_background_shell_exit_code;
use orq_adapters_1::agent_host::adapters::attachment_lines::{is_attachment_path_block, strip_attachment_path_lines};
use orq_agent_host_boxes_1::agent_host::adapter::{Clock, IdGen};
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::strip_fork_handoff;
use orq_agent_host_orchestration_1::agent_host::orchestration::pending_wake::is_host_restart_prompt;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, ContentDeltaPayload, ItemLifecyclePayload, ProviderRefs, RuntimeContentStreamKind, RuntimeEvent, RuntimeEventBase,
    RuntimeEventBody, RuntimeEventRaw, RuntimeEventRawSource, RuntimeItemStatus, RuntimeTaskCompletedStatus, RuntimeTaskStatus, RuntimeTaskUsage,
    RuntimeThreadState, RuntimeTurnState, TaskAgentLinkage, TaskCompletedPayload, TaskStartedPayload, ThreadSnapshot, ThreadStateChangedPayload,
    TurnCompletedPayload, TurnStartedPayload, TurnTokenUsage, TurnTokenUsageStatus, is_provider_internal_user_text,
};
use rt::{Regex, json, str16};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::rc::Rc;

/// Keeps one historical row's `detail` to a sane size for a timeline row.
const MAX_DETAIL_CHARS: usize = 400;

/// What stamps the projected events: the adapter context's own, so a test can make both deterministic.
#[derive(Clone)]
pub struct ProjectHistoryDeps {
    pub clock: Rc<dyn Clock>,
    pub ids: Rc<dyn IdGen>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryRole {
    User,
    Assistant,
}
impl HistoryRole {
    fn read(value: Option<&Value>) -> Option<Self> {
        match value?.as_str()? {
            "user" => Some(Self::User),
            "assistant" => Some(Self::Assistant),
            _ => None,
        }
    }
}

struct HistoryMessage<'a> {
    role: HistoryRole,
    content: Option<&'a Value>,
    model: Option<&'a Value>,
}

/// A call whose result was not seen yet.
struct PendingToolUse {
    id: String,
    name: String,
    input: Value,
}
impl PendingToolUse {
    fn item_type(&self) -> CanonicalItemType {
        classify_tool_item_type(&self.name, self.input.as_object())
    }
    fn summary(&self) -> String {
        if let Some(input) = self.input.as_object() {
            return summarize_tool_request(&self.name, input);
        }
        // A list names no field the summary looks for: it is shown as written, within the summary's bound.
        let list = json::stringify(&self.input);
        if str16::len(&list) as i64 <= SUMMARY_MAX_CHARS {
            return format!("{}: {list}", self.name);
        }
        format!("{}: {}...", self.name, str16::slice(&list, 0, SUMMARY_MAX_CHARS - 3))
    }
}

/// Read either accepted item shape into `{role, content}`. Anything else (a `system` transcript row, a malformed entry) yields `None` and is
/// skipped rather than guessed at.
fn read_history_message(item: &Value) -> Option<HistoryMessage<'_>> {
    // A native transcript row wraps the body and names its own type.
    let body = item.get("message").filter(|message| message.is_object() || message.is_array()).unwrap_or(item);
    let role = HistoryRole::read(item.get("type")).or_else(|| HistoryRole::read(body.get("role")))?;
    Some(HistoryMessage { role, content: body.get("content"), model: body.get("model") })
}

/// The message's blocks. An entry that is no object has no `type`, so the caller passes over it.
fn content_blocks(content: Option<&Value>) -> Cow<'_, [Value]> {
    match content {
        // `content` is sometimes a plain string, not a block array: post compaction, i.e. on a long thread (fixtures README observation 7).
        Some(Value::String(text)) if !text.is_empty() => Cow::Owned(vec![json!({ "type": "text", "text": text })]),
        Some(Value::Array(entries)) => Cow::Borrowed(entries),
        _ => Cow::Borrowed(&[]),
    }
}

/// The summary text of a transcript row the CLI marked `isCompactSummary`, or `None` for every other row. The flag lives on the ROW, not inside
/// `message`: it is the transcript's own bookkeeping, and it is the only marker a compaction leaves behind in native history (the boundary
/// message is not a conversation row and `group_claude_history_turns` drops it).
fn compact_summary_text(item: &Value) -> Option<String> {
    if item.get("isCompactSummary") != Some(&Value::Bool(true)) {
        return None;
    }
    // A string is what this CLI writes; a summary is too important to drop over a shape change, so a block array's text is taken too.
    let text = extract_text_content(item.get("message").and_then(|message| message.get("content")));
    (!str16::trim(&text).is_empty()).then_some(text)
}

fn elide(text: &str) -> String {
    let flat = rt::re!(r"\s+", "g").replace(text, " ");
    let flat = str16::trim(&flat);
    if str16::len(flat) > MAX_DETAIL_CHARS { format!("{}…", str16::slice(flat, 0, MAX_DETAIL_CHARS as i64 - 1)) } else { flat.to_owned() }
}

/// Whether a user text block holds any of the user's own text: not blank, and not exactly the `Attached files:` block
/// ([`is_attachment_path_block`]). Trimmed first, so a block behind leading whitespace is still the block and not the user's text.
fn carries_user_text(text: &str) -> bool {
    let text = str16::trim(text);
    !text.is_empty() && !is_attachment_path_block(text)
}

struct TaskNotification {
    task_id: String,
    status: RuntimeTaskCompletedStatus,
    summary: Option<String>,
}

/// The trimmed text `pattern`, one tag's, captures.
fn tagged_field(body: &str, pattern: &Regex) -> Option<String> {
    let found = pattern.exec(body)?;
    let text = str16::trim(found.get(1)?);
    (!text.is_empty()).then(|| text.to_owned())
}

/// The task ends a user text block reports, or `None` when it is not the CLI's `<task-notification>` row. The CLI writes one when a background
/// task's end wakes the session, as a `user` row, the shape of a prompt nobody typed. Live, the same end arrives as a
/// `system/task_notification` frame, which the transcript does not keep.
fn task_notifications(text: &str) -> Option<Vec<TaskNotification>> {
    if !str16::trim_start(text).starts_with("<task-notification>") {
        return None;
    }
    let found = rt::re!(r"<task-notification>([\s\S]*?)<\/task-notification>", "g").match_all(text);
    let notification = |body: &str| {
        let task_id = tagged_field(body, rt::re!(r"<task-id>([\s\S]*?)<\/task-id>"))?;
        let status = match tagged_field(body, rt::re!(r"<status>([\s\S]*?)<\/status>")).as_deref() {
            Some("completed") => RuntimeTaskCompletedStatus::Completed,
            Some("failed") => RuntimeTaskCompletedStatus::Failed,
            _ => RuntimeTaskCompletedStatus::Stopped,
        };
        Some(TaskNotification { task_id, status, summary: tagged_field(body, rt::re!(r"<summary>([\s\S]*?)<\/summary>")) })
    };
    Some(found.into_iter().filter_map(|found| notification(found.get(1).unwrap_or_default())).collect())
}

/// What the CLI writes as a `user` row when the user stops a turn.
fn is_interrupt_marker(text: &str) -> bool {
    rt::re!(r"^\[Request interrupted by user(?: for tool use)?\]$").test(str16::trim(text))
}

/// The slash command a `<command-name>` row records, as the user typed it (`/compact`, `/review the auth module`), or `None` for any other
/// text. Live, the prompt Orquester sent is the user message; the transcript keeps only the CLI's tagged echo of it.
fn slash_command_text(text: &str) -> Option<String> {
    if !str16::trim_start(text).starts_with("<command-name>") {
        return None;
    }
    let name = tagged_field(text, rt::re!(r"<command-name>([\s\S]*?)<\/command-name>"))?;
    Some(match tagged_field(text, rt::re!(r"<command-args>([\s\S]*?)<\/command-args>")) {
        Some(args) => format!("{name} {args}"),
        None => name,
    })
}

fn is_workflow_history_run(item: &Value) -> bool {
    json::get_str(item, &["type"]) == Some(WORKFLOW_HISTORY_ITEM_TYPE)
}

fn task_usage(tokens: Option<i64>, tool_uses: Option<i64>, duration_ms: Option<i64>) -> Option<RuntimeTaskUsage> {
    Some(RuntimeTaskUsage { total_tokens: tokens?, tool_uses, duration_ms, ..Default::default() })
}

/// The ids an event's envelope carries besides its turn's.
#[derive(Clone, Copy, Default)]
struct EventIds<'a> {
    item: Option<&'a str>,
    provider_item: Option<&'a str>,
    agent: Option<&'a str>,
}

/// One turn being projected.
struct TurnProjection<'a> {
    deps: &'a ProjectHistoryDeps,
    thread_id: &'a str,
    turn_id: &'a str,
    /// The turn's rows, without its `turn.started` and `turn.completed`.
    events: Vec<RuntimeEvent>,
    model: Option<String>,
    has_subagents: bool,
    interrupted: bool,
}

impl TurnProjection<'_> {
    fn event(&self, ids: EventIds<'_>, body: RuntimeEventBody, payload: Value) -> RuntimeEvent {
        let base = RuntimeEventBase {
            event_id: self.deps.ids.event_id(),
            thread_id: self.thread_id.to_owned(),
            created_at: self.deps.clock.now_iso(),
            turn_id: Some(self.turn_id.to_owned()),
            item_id: ids.item.map(str::to_owned),
            request_id: None,
            agent_id: ids.agent.map(str::to_owned),
            provider_refs: ids.provider_item.map(|id| ProviderRefs { provider_item_id: Some(id.to_owned()), ..Default::default() }),
            raw: Some(RuntimeEventRaw {
                source: RuntimeEventRawSource::Historical,
                method: Some("claude/history".to_owned()),
                message_type: None,
                payload,
            }),
        };
        RuntimeEvent::new(base, body)
    }

    fn push(&mut self, ids: EventIds<'_>, body: RuntimeEventBody, payload: Value) {
        let event = self.event(ids, body, payload);
        self.events.push(event);
    }

    /// One `Workflow` run the history reader found beside the transcript (`workflow_history.rs`): its coordinator and member rows, each
    /// member's conversation owned by it, and every end: the run is long over.
    fn project_workflow_run(&mut self, run: WorkflowHistoryRun) {
        self.has_subagents = true;
        let coordinator = TaskAgentLinkage {
            task_type: Some(WORKFLOW_TASK_TYPE.to_owned()),
            tool_use_id: Some(run.tool_use_id),
            title: run.description.clone(),
            workflow_name: run.workflow_name,
            phases: Some(run.phases).filter(|phases| !phases.is_empty()),
            run_handles: Some(run.run_handles),
            ..Default::default()
        };
        let raw = json!({ "taskId": run.task_id });
        let started = TaskStartedPayload {
            linkage: coordinator.clone(),
            task_id: run.task_id.clone(),
            description: run.description,
            prompt: run.script,
            ..Default::default()
        };
        self.push(EventIds::default(), RuntimeEventBody::TaskStarted(started), raw.clone());
        for agent in run.agents {
            self.project_workflow_agent(&run.task_id, agent);
        }
        let status = match run.status {
            WorkflowHistoryStatus::Completed => RuntimeTaskCompletedStatus::Completed,
            WorkflowHistoryStatus::Failed => RuntimeTaskCompletedStatus::Failed,
            WorkflowHistoryStatus::Stopped => RuntimeTaskCompletedStatus::Stopped,
        };
        let completed = TaskCompletedPayload {
            linkage: coordinator,
            usage: task_usage(run.tokens, run.tool_calls, run.duration_ms),
            ..TaskCompletedPayload::new(run.task_id, status)
        };
        self.push(EventIds::default(), RuntimeEventBody::TaskCompleted(completed), raw);
    }

    /// One agent slot of a run: its start, its conversation and its end.
    fn project_workflow_agent(&mut self, coordinator_task_id: &str, agent: WorkflowHistoryAgent) {
        let task_id = workflow_member_task_id(coordinator_task_id, agent.index);
        let linkage = TaskAgentLinkage {
            task_type: Some(WORKFLOW_MEMBER_TASK_TYPE.to_owned()),
            title: Some(agent.label.clone()),
            parent_agent_id: Some(coordinator_task_id.to_owned()),
            agent_index: Some(agent.index),
            phase_index: agent.phase_index,
            phase_title: agent.phase_title,
            attempt: agent.attempt,
            model: agent.model,
            timeline_bypass: Some(true),
            ..Default::default()
        };
        let raw = json!({ "taskId": task_id });
        let started = TaskStartedPayload {
            linkage: linkage.clone(),
            task_id: task_id.clone(),
            description: Some(agent.label),
            prompt: agent.prompt,
            ..Default::default()
        };
        self.push(EventIds::default(), RuntimeEventBody::TaskStarted(started), raw.clone());
        self.project_items(&agent.records, Some(&task_id));
        let (status, summary) = match agent.status {
            RuntimeTaskStatus::Completed => (RuntimeTaskCompletedStatus::Completed, agent.result),
            RuntimeTaskStatus::Failed => (RuntimeTaskCompletedStatus::Failed, agent.error),
            _ => (RuntimeTaskCompletedStatus::Stopped, agent.error),
        };
        let completed = TaskCompletedPayload {
            linkage,
            summary,
            usage: task_usage(agent.tokens, agent.tool_calls, agent.duration_ms),
            ..TaskCompletedPayload::new(task_id, status)
        };
        self.push(EventIds::default(), RuntimeEventBody::TaskCompleted(completed), raw);
    }

    /// Project a run of transcript rows: the turn's own, or, with `agent_id`, a workflow agent's, every item owned by it. An agent's `user`
    /// text is its task, which its `task.started` already carries.
    fn project_items(&mut self, items: &[Value], agent_id: Option<&str>) {
        // A tool call spans two items (the assistant's `tool_use` and the user's `tool_result`), so the first is held until its result is seen.
        let mut pending_tools: IndexMap<String, PendingToolUse> = IndexMap::new();

        for item in items {
            if agent_id.is_none() && is_workflow_history_run(item) {
                if let Ok(run) = json::from_ref::<WorkflowHistoryRun>(item) {
                    self.project_workflow_run(run);
                }
                continue;
            }
            // A compaction summary is not a prompt. The CLI marks its own row `isCompactSummary` and gives it the shape of a user message, so the
            // projection used to replay an 18 KB "user message" nobody typed, at the top of the resumed thread. It is the same marker the live
            // stream produces from `compact_boundary` + the synthetic frame; here the boundary is long gone, so the summary alone carries it.
            if let Some(summary) = compact_summary_text(item) {
                let payload = ThreadStateChangedPayload { summary: Some(summary), ..ThreadStateChangedPayload::new(RuntimeThreadState::Compacted) };
                self.push(EventIds::default(), RuntimeEventBody::ThreadStateChanged(payload), item.clone());
                continue;
            }
            let Some(message) = read_history_message(item) else { continue };
            if agent_id.is_none() && self.model.is_none() {
                self.model = trimmed_string(message.model);
            }
            let blocks = content_blocks(message.content);
            // A skill dispatch with attachments and no prose sends the block as a text block of its OWN, ahead of the command block
            // (`build_user_message`, §4.5). Per block it is a whole message and the strip keeps it; per message it is provider input beside the
            // user's text: replayed, it would be a bubble the user never wrote, and it once hid the `/command` they typed. It is dropped exactly
            // when another text block of the same message carries text; alone, it stays as the turn's only evidence.
            let drop_block_only_text = message.role == HistoryRole::User
                && blocks.iter().any(|block| block_type(block) == "text" && json::get_str(block, &["text"]).is_some_and(carries_user_text));

            for block in blocks.iter() {
                match block_type(block) {
                    "tool_use" | "server_tool_use" | "mcp_tool_use" => {
                        let (Some(id), Some(name)) = (trimmed_string(block.get("id")), trimmed_string(block.get("name"))) else { continue };
                        let input = block.get("input").filter(|input| input.is_object() || input.is_array());
                        let input = input.cloned().unwrap_or_else(|| json!({}));
                        pending_tools.insert(id.clone(), PendingToolUse { id, name, input });
                    }
                    "tool_result" => {
                        let Some(tool_use_id) = trimmed_string(block.get("tool_use_id")) else { continue };
                        let pending = pending_tools.shift_remove(&tool_use_id);
                        self.project_tool_result(block, &tool_use_id, pending, agent_id);
                    }
                    "thinking" | "redacted_thinking" => self.project_reasoning(block, agent_id),
                    "text" => {
                        let text = json::get_str(block, &["text"]).unwrap_or_default();
                        if str16::trim(text).is_empty() || (drop_block_only_text && is_attachment_path_block(text)) {
                            continue;
                        }
                        self.project_text(block, text, message.role, agent_id);
                    }
                    _ => {}
                }
            }
        }

        // A tool call whose result is not in the transcript (the turn was interrupted, or the result aged out) is closed `failed` rather than left
        // spinning: a historical row must never look live.
        for pending in pending_tools.into_values() {
            let item_type = pending.item_type();
            let payload = ItemLifecyclePayload {
                status: Some(RuntimeItemStatus::Failed),
                title: Some(title_for_tool(item_type).to_owned()),
                detail: Some(pending.summary()),
                agent_id: agent_id.map(str::to_owned),
                data: Some(json!({ "toolUseId": pending.id, "toolName": pending.name, "input": pending.input })),
                ..ItemLifecyclePayload::new(item_type)
            };
            let ids = EventIds { item: Some(&pending.id), provider_item: Some(&pending.id), agent: agent_id };
            let raw = json!({ "id": pending.id, "name": pending.name, "input": pending.input });
            self.push(ids, RuntimeEventBody::ItemCompleted(payload), raw);
        }
    }

    fn project_tool_result(&mut self, block: &Value, tool_use_id: &str, pending: Option<PendingToolUse>, agent_id: Option<&str>) {
        let text = extract_text_content(block.get("content"));
        let is_error = block.get("is_error") == Some(&Value::Bool(true));
        let declined = is_cli_denial_result(is_error, &text);
        let item_type = pending.as_ref().map_or(CanonicalItemType::DynamicToolCall, PendingToolUse::item_type);
        let detail = pending.as_ref().map_or_else(|| elide(&text), PendingToolUse::summary);
        // The tool-use id is the stable handle across a call's lifecycle, and it is this item's id.
        let mut data = Map::from_iter([("toolUseId".to_owned(), json!(tool_use_id))]);
        if let Some(pending) = pending {
            data.insert("toolName".to_owned(), pending.name.into());
            data.insert("input".to_owned(), pending.input);
        }
        data.insert("result".to_owned(), block.clone());
        if declined {
            data.insert("deniedReason".to_owned(), cli_denial_reason(&text).into());
        }
        let payload = ItemLifecyclePayload {
            status: Some(match (declined, is_error) {
                (true, _) => RuntimeItemStatus::Declined,
                (_, true) => RuntimeItemStatus::Failed,
                _ => RuntimeItemStatus::Completed,
            }),
            title: Some(title_for_tool(item_type).to_owned()),
            detail: Some(detail).filter(|detail| !detail.is_empty()),
            agent_id: agent_id.map(str::to_owned),
            data: Some(Value::Object(data)),
            ..ItemLifecyclePayload::new(item_type)
        };
        let ids = EventIds { item: Some(tool_use_id), provider_item: Some(tool_use_id), agent: agent_id };
        self.push(ids, RuntimeEventBody::ItemCompleted(payload), block.clone());
    }

    /// Claude never returns the raw chain of thought; what a transcript holds is the summary, so it maps to the same reasoning row the live
    /// `reasoning_summary_text` deltas build.
    fn project_reasoning(&mut self, block: &Value, agent_id: Option<&str>) {
        let text = match block.get("thinking") {
            Some(Value::String(thinking)) => thinking.clone(),
            _ => extract_text_content(block.get("content")),
        };
        if str16::trim(&text).is_empty() {
            return;
        }
        let item_id = self.deps.ids.message_id("msg");
        self.push_delta(RuntimeContentStreamKind::ReasoningSummaryText, &text, block, &item_id, agent_id);
        self.push_message(CanonicalItemType::Reasoning, &text, block, &item_id, agent_id);
    }

    /// A text block that is not blank.
    fn project_text(&mut self, block: &Value, text: &str, role: HistoryRole, agent_id: Option<&str>) {
        if role == HistoryRole::Assistant {
            let item_id = self.deps.ids.message_id("msg");
            // The same shape the live path produces, so a consumer that assembles assistant text from deltas sees it either way. The agent's text
            // was never the adapter's and stays as it is.
            self.push_delta(RuntimeContentStreamKind::AssistantText, text, block, &item_id, agent_id);
            self.push_message(CanonicalItemType::AssistantMessage, text, block, &item_id, agent_id);
            return;
        }
        if agent_id.is_some() {
            return;
        }
        if is_interrupt_marker(text) {
            // The user's stop: live, the turn settles interrupted and no bubble says so.
            self.interrupted = true;
            return;
        }
        // A background task's end is the live `task.completed` row ("Received 1 update"), never a bubble the user did not write.
        if let Some(notifications) = task_notifications(text) {
            for notification in notifications {
                let exit_code = parse_background_shell_exit_code(notification.summary.clone().map(Value::from).as_ref());
                let payload = TaskCompletedPayload {
                    summary: notification.summary,
                    exit_code,
                    ..TaskCompletedPayload::new(notification.task_id, notification.status)
                };
                self.push(EventIds::default(), RuntimeEventBody::TaskCompleted(payload), block.clone());
            }
            return;
        }
        let command = slash_command_text(text);
        if command.is_none() && (is_provider_internal_user_text(text) || is_host_restart_prompt(text)) {
            // The CLI's own row (a local command's output, a caveat, a reminder) or the host's own prompt after a restart, neither of which the
            // live stream shows as a message.
            return;
        }
        // A prompt block is the text the adapter SENT, with any `Attached files:` block it appended (`attachment_lines.rs`): provider input, not
        // the user's own text.
        let shown = command.unwrap_or_else(|| strip_attachment_path_lines(&strip_fork_handoff(text)).to_owned());
        let item_id = self.deps.ids.message_id("msg");
        self.push_message(CanonicalItemType::UserMessage, &shown, block, &item_id, None);
    }

    fn push_delta(&mut self, kind: RuntimeContentStreamKind, text: &str, block: &Value, item_id: &str, agent_id: Option<&str>) {
        let ids = EventIds { item: Some(item_id), agent: agent_id, ..Default::default() };
        self.push(ids, RuntimeEventBody::ContentDelta(ContentDeltaPayload::new(kind, text)), block.clone());
    }

    /// The `item.completed` of a message or a reasoning block.
    fn push_message(&mut self, item_type: CanonicalItemType, text: &str, block: &Value, item_id: &str, agent_id: Option<&str>) {
        let payload = ItemLifecyclePayload {
            status: Some(RuntimeItemStatus::Completed),
            detail: Some(elide(text)),
            agent_id: agent_id.map(str::to_owned),
            data: Some(json!({ "text": text })),
            ..ItemLifecyclePayload::new(item_type)
        };
        let ids = EventIds { item: Some(item_id), agent: agent_id, ..Default::default() };
        self.push(ids, RuntimeEventBody::ItemCompleted(payload), block.clone());
    }
}

fn block_type(block: &Value) -> &str {
    json::get_str(block, &["type"]).unwrap_or_default()
}

/// Project one snapshot. One `turn.started` / `turn.completed` pair per turn, and one `item.completed` per message, reasoning block and tool
/// call.
pub fn project_claude_history(snapshot: &ThreadSnapshot, deps: &ProjectHistoryDeps) -> Vec<RuntimeEvent> {
    let mut events: Vec<RuntimeEvent> = Vec::new();

    for turn in &snapshot.turns {
        let mut projection = TurnProjection {
            deps,
            thread_id: &snapshot.thread_id,
            turn_id: &turn.id,
            events: Vec::new(),
            model: None,
            has_subagents: false,
            interrupted: false,
        };
        projection.project_items(&turn.items, None);

        if projection.events.is_empty() {
            // Nothing projectable in this turn: no empty turn shell either. A stop the CLI wrote as a row of its own opens a turn here, but it
            // ended the one before it, whose `turn.completed` is the last event so far.
            if projection.interrupted
                && let Some(RuntimeEventBody::TurnCompleted(last)) = events.last_mut().map(|event| &mut event.body)
            {
                last.state = RuntimeTurnState::Interrupted;
            }
            continue;
        }

        let raw = json!({ "turnId": turn.id });
        let started = TurnStartedPayload { model: projection.model.take(), ..Default::default() };
        events.push(projection.event(EventIds::default(), RuntimeEventBody::TurnStarted(started), raw.clone()));
        events.append(&mut projection.events);
        let state = if projection.interrupted { RuntimeTurnState::Interrupted } else { RuntimeTurnState::Completed };
        let completed = TurnCompletedPayload {
            // A transcript carries no per-turn totals, and inventing them would corrupt the cost line.
            token_usage: Some(TurnTokenUsage::new(TurnTokenUsageStatus::Unavailable, projection.has_subagents)),
            ..TurnCompletedPayload::new(state)
        };
        events.push(projection.event(EventIds::default(), RuntimeEventBody::TurnCompleted(completed), raw));
    }

    events
}

#[cfg(test)]
#[path = "project_history_test.rs"]
mod project_history_test;
#[cfg(test)]
#[path = "workflow_test.rs"]
mod workflow_test;
