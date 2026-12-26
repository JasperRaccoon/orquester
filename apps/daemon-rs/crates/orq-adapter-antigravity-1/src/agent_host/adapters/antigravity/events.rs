//! Port of apps/daemon/src/agent-host/adapters/antigravity/events.ts
//!
//! Antigravity adapter: one thread's ACP updates and permission requests as runtime events.
use super::config::property;
use indexmap::{IndexMap, IndexSet};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{
    RequestPermissionOutcome, RequestPermissionResponse, SelectedPermissionOutcome,
};
use orq_adapter_grok_1::agent_host::adapters::grok::tool_output::{
    bound_raw_output, bound_tool_content, item_type_from_tool_kind, request_type_from_tool_kind,
};
use orq_adapter_grok_3::agent_host::adapters::grok::acp::redact::{RedactAcpOptions, redact_acp_frame};
use orq_agent_host_boxes_1::agent_host::adapter::AdapterContext;
use orq_agent_host_support_1::agent_host::support::stderr::{RedactOptions, redact_stderr};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, ApprovalOption, CanonicalItemType, CanonicalRequestType, ContentDeltaPayload, ItemLifecyclePayload, RequestOpenedPayload,
    RequestResolvedPayload, RuntimeContentStreamKind, RuntimeEvent, RuntimeEventBase, RuntimeEventBody, RuntimeItemStatus, RuntimePlanStep,
    RuntimePlanStepStatus, RuntimeWarningPayload, ThreadMetadataUpdatedPayload, ThreadTokenUsage, ThreadTokenUsageUpdatedPayload,
    TurnCompletedPayload, TurnPlanUpdatedPayload, UserInputQuestion, UserInputQuestionOption, UserInputRequestedPayload, UserInputResolvedPayload,
};
use rt::{Deferred, Error, Promise, Result, intl, json, num, str16};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use zod::z;

zod::schema! {
    static PERMISSION = z::object([
        ("sessionId", z::string()),
        ("subject", z::object([("type", z::string()), ("command", z::string().optional())]).nullish()),
        ("toolCall", z::object([
            ("toolCallId", z::string().min(1)), ("kind", z::string().nullish()), ("title", z::string().nullish()),
            ("rawInput", z::unknown()), ("content", z::array(z::unknown()).nullish()),
        ])),
        ("options", z::array(z::object([("optionId", z::string().min(1)), ("name", z::string()), ("kind", z::string())])).min(1)),
    ]);
}

/// [`PERMISSION`]'s output.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Permission {
    session_id: String,
    subject: Option<PermissionSubject>,
    tool_call: PermissionToolCall,
    options: Vec<PermissionChoice>,
}
#[derive(Deserialize)]
struct PermissionSubject {
    r#type: String,
    command: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionToolCall {
    tool_call_id: String,
    kind: Option<String>,
    title: Option<String>,
    raw_input: Option<Value>,
    /// Absent is `None`; a `null` is `Some(Value::Null)`.
    #[serde(default, deserialize_with = "rt::serde_ext::present")]
    content: Option<Value>,
}

/// Where agy names what a tool acts on.
const TARGET_FIELDS: [&str; 11] = [
    "CommandLine", "command_line", "commandLine", "command", "TargetFile", "target_file", "AbsolutePath", "absolute_path", "Path", "File",
    "DirectoryPath",
];

fn cancelled() -> RequestPermissionResponse {
    RequestPermissionResponse { outcome: RequestPermissionOutcome::Cancelled, ..Default::default() }
}

fn selected(option_id: &str) -> RequestPermissionResponse {
    let outcome = RequestPermissionOutcome::Selected(SelectedPermissionOutcome { option_id: option_id.to_owned(), ..Default::default() });
    RequestPermissionResponse { outcome, ..Default::default() }
}

/// `a ?? b`.
fn coalesce<'v>(a: Option<&'v Value>, b: Option<&'v Value>) -> Option<&'v Value> {
    a.filter(|a| !a.is_null()).or(b)
}

/// `call[key]` when it is a string.
fn text<'v>(call: Option<&'v Map<String, Value>>, key: &str) -> Option<&'v str> {
    call?.get(key)?.as_str()
}

/// `map[key] = value`; an `undefined` one is taken off, which every reader here takes the same.
fn assign(map: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    match value {
        Some(value) => {
            map.insert(key.to_owned(), value);
        }
        None => {
            json::delete(map, key);
        }
    }
}

fn assistant_message(status: RuntimeItemStatus) -> ItemLifecyclePayload {
    ItemLifecyclePayload { status: Some(status), ..ItemLifecyclePayload::new(CanonicalItemType::AssistantMessage) }
}

/// What [`AntigravityEvents::emit`] stamps and pushes: a runtime event without its thread, event id and time. A [`RuntimeEventBody`]
/// converts into one of no item and no request.
#[derive(Clone, Debug, PartialEq)]
pub struct AntigravityEventBody {
    pub item_id: Option<String>,
    pub request_id: Option<String>,
    pub body: RuntimeEventBody,
}
impl AntigravityEventBody {
    /// `body` of the item `item_id`.
    pub fn of_item(item_id: impl Into<String>, body: RuntimeEventBody) -> Self {
        Self { item_id: Some(item_id.into()), request_id: None, body }
    }
    /// `body` of the request `request_id`.
    pub fn of_request(request_id: impl Into<String>, body: RuntimeEventBody) -> Self {
        Self { item_id: None, request_id: Some(request_id.into()), body }
    }
}
impl From<RuntimeEventBody> for AntigravityEventBody {
    fn from(body: RuntimeEventBody) -> Self {
        Self { item_id: None, request_id: None, body }
    }
}

/// One choice the CLI offered with a permission request.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionChoice {
    option_id: String,
    name: String,
    kind: String,
}

/// A parked permission request. Taken out of the map before it is settled, which answers the CLI and then emits its one resolution row.
#[derive(Clone)]
struct Pending {
    question: bool,
    /// The tool call it is about; a question's answer is keyed by it.
    item_id: String,
    request_type: CanonicalRequestType,
    options: Rc<Vec<PermissionChoice>>,
    answer: Deferred<RequestPermissionResponse>,
}

/// One ACP stream per thread. JSON-RPC requests stay parked off the stdout read loop.
///
/// Shared as `Rc<AntigravityEvents>`. No borrow is held while `push` is called.
pub struct AntigravityEvents {
    context: AdapterContext,
    thread_id: String,
    push: Rc<dyn Fn(RuntimeEvent)>,
    auto_compact_at: Option<i64>,
    turn_id: RefCell<Option<String>>,
    /// The assistant message being streamed.
    assistant_id: RefCell<Option<String>>,
    limit_warned: Cell<bool>,
    /// The open tool calls, by id: each the merge of the `ToolCallUpdate`s it had.
    calls: RefCell<IndexMap<String, Map<String, Value>>>,
    /// By request id.
    pending: RefCell<IndexMap<String, Pending>>,
}

impl AntigravityEvents {
    /// The events of `thread_id`, handed to `push`. `auto_compact_at`: the user's limit this process compacts at, in tokens.
    pub fn new(context: AdapterContext, thread_id: impl Into<String>, push: Rc<dyn Fn(RuntimeEvent)>, auto_compact_at: Option<i64>) -> Self {
        Self {
            context,
            thread_id: thread_id.into(),
            push,
            auto_compact_at,
            turn_id: RefCell::default(),
            assistant_id: RefCell::default(),
            limit_warned: Cell::default(),
            calls: RefCell::default(),
            pending: RefCell::default(),
        }
    }

    /// The open turn, which every event carries.
    pub fn turn_id(&self) -> Option<String> {
        self.turn_id.borrow().clone()
    }

    /// Open (or, with `None`, forget) the turn without emitting anything.
    pub fn set_turn_id(&self, turn_id: Option<String>) {
        *self.turn_id.borrow_mut() = turn_id;
    }

    /// Stamp an event with the thread, a new id, the time and the open turn, and push it.
    pub fn emit(&self, event: impl Into<AntigravityEventBody>) {
        let AntigravityEventBody { item_id, request_id, body } = event.into();
        let base = RuntimeEventBase {
            thread_id: self.thread_id.clone(),
            event_id: self.context.ids.event_id(),
            created_at: self.context.clock.now_iso(),
            turn_id: self.turn_id(),
            item_id,
            request_id,
            ..Default::default()
        };
        (self.push)(RuntimeEvent::new(base, body));
    }

    /// A `runtime.warning`.
    pub fn warn(&self, message: &str) {
        self.emit(RuntimeEventBody::RuntimeWarning(RuntimeWarningPayload { message: message.to_owned(), ..Default::default() }));
    }

    fn close_text(&self) {
        let assistant_id = self.assistant_id.take();
        if let Some(assistant_id) = assistant_id {
            self.emit(AntigravityEventBody::of_item(assistant_id, RuntimeEventBody::ItemCompleted(assistant_message(RuntimeItemStatus::Completed))));
        }
    }

    fn tool(&self, update: &Map<String, Value>) {
        self.close_text();
        // TS keeps an id that is no string as it came; events here name an item by text.
        let Some(item_id) = update.get("toolCallId").filter(|id| json::truthy(id)).map(json::string) else {
            return self.warn("Antigravity sent a tool call without an id.");
        };
        let previous = self.calls.borrow().get(&item_id).cloned();
        let merged = |key: &str| coalesce(update.get(key), previous.as_ref().and_then(|previous| previous.get(key))).map(|value| Rc::new(value.clone()));
        let raw_output = merged("rawOutput").map(|value| (*bound_raw_output(&value)).clone());
        let content = merged("content").map(|value| (*bound_tool_content(&value)).clone());
        let mut call = previous.clone().unwrap_or_default();
        call.extend(update.clone());
        assign(&mut call, "rawOutput", raw_output);
        assign(&mut call, "content", content);

        let failed = text(Some(&call), "status") == Some("failed");
        let done = failed || text(Some(&call), "status") == Some("completed");
        if done {
            self.calls.borrow_mut().shift_remove(&item_id);
        } else {
            self.calls.borrow_mut().insert(item_id.clone(), call.clone());
        }
        let title = text(Some(&call), "title");
        let tool = rt::re!(r"^Run mcp_orquester_([a-z][a-z0-9_]{0,47})\??$").exec(title.unwrap_or_default()).map(|found| found.str(1).to_owned());
        let mut data = Map::new();
        for key in ["rawInput", "rawOutput", "content", "locations"] {
            if let Some(value) = call.get(key) {
                data.insert(key.to_owned(), value.clone());
            }
        }
        if let Some(tool) = &tool {
            data.insert("server".to_owned(), "orquester".into());
            data.insert("tool".to_owned(), tool.as_str().into());
        }
        let kind = text(Some(&call), "kind");
        let item_type = if tool.is_some() { CanonicalItemType::McpToolCall } else { item_type_from_tool_kind(kind).into() };
        let payload = ItemLifecyclePayload {
            title: Some(redact_stderr(title.or(kind).unwrap_or("Tool"), RedactOptions::default())),
            data: Some(redact_acp_frame(&Value::Object(data), RedactAcpOptions::default())),
            status: Some(match (failed, done) {
                (true, _) => RuntimeItemStatus::Failed,
                (_, true) => RuntimeItemStatus::Completed,
                _ => RuntimeItemStatus::InProgress,
            }),
            ..ItemLifecyclePayload::new(item_type)
        };
        let body = if done {
            RuntimeEventBody::ItemCompleted(payload)
        } else if previous.is_some() {
            RuntimeEventBody::ItemUpdated(payload)
        } else {
            RuntimeEventBody::ItemStarted(payload)
        };
        self.emit(AntigravityEventBody::of_item(item_id, body));
    }

    /// Map one session update that [`AntigravityConfig`](super::config::AntigravityConfig) did not take: the frame's own object, read as
    /// loosely as TS reads it. An unknown one warns. `Err` for one TS throws at, which the peer warns about.
    pub fn update(&self, update: &Value) -> Result<()> {
        let kind = property(Some(update), "sessionUpdate")?;
        match kind.and_then(Value::as_str) {
            Some(chunk @ ("agent_message_chunk" | "agent_thought_chunk")) => {
                let content = property(Some(update), "content")?;
                if property(content, "type")?.and_then(Value::as_str) != Some("text") {
                    self.warn("Unsupported Antigravity message content.");
                    return Ok(());
                }
                let Some(delta) = json::non_empty(property(content, "text")?.and_then(Value::as_str)) else { return Ok(()) };
                if chunk == "agent_thought_chunk" {
                    self.close_text();
                    self.emit(RuntimeEventBody::ContentDelta(ContentDeltaPayload::new(RuntimeContentStreamKind::ReasoningText, delta)));
                    return Ok(());
                }
                let open = self.assistant_id.borrow().clone();
                let assistant_id = open.unwrap_or_else(|| {
                    let id = self.context.ids.message_id("agy");
                    self.assistant_id.replace(Some(id.clone()));
                    let started = RuntimeEventBody::ItemStarted(assistant_message(RuntimeItemStatus::InProgress));
                    self.emit(AntigravityEventBody::of_item(id.clone(), started));
                    id
                });
                let delta = RuntimeEventBody::ContentDelta(ContentDeltaPayload::new(RuntimeContentStreamKind::AssistantText, delta));
                self.emit(AntigravityEventBody::of_item(assistant_id, delta));
            }
            Some("tool_call" | "tool_call_update") => self.tool(update.as_object().unwrap_or(&Map::new())),
            Some("plan") => {
                let entries = property(Some(update), "entries")?;
                let _ = property(entries, "map")?;
                let Some(entries) = entries.and_then(Value::as_array) else {
                    return Err(Error::type_error("update.entries.map is not a function"));
                };
                let mut plan = Vec::new();
                for entry in entries {
                    plan.push(RuntimePlanStep {
                        step: property(Some(entry), "content")?.and_then(Value::as_str).unwrap_or_default().to_owned(),
                        status: match json::get_str(entry, &["status"]) {
                            Some("in_progress") => RuntimePlanStepStatus::InProgress,
                            Some(status) => RuntimePlanStepStatus::from(status),
                            None => RuntimePlanStepStatus::Pending,
                        },
                    });
                }
                self.emit(RuntimeEventBody::TurnPlanUpdated(TurnPlanUpdatedPayload { plan, ..Default::default() }));
            }
            Some("session_info_update") => {
                if let Some(title) = json::get_str(update, &["title"]).filter(|title| !str16::trim(title).is_empty()) {
                    self.emit(RuntimeEventBody::ThreadMetadataUpdated(ThreadMetadataUpdatedPayload { name: Some(title.to_owned()) }));
                }
            }
            Some("usage_update") => {
                let count = |key: &str| json::get_num(update, &[key]).and_then(num::safe_int);
                if let (Some(used), Some(size)) = (count("used").filter(|used| *used >= 0), count("size").filter(|size| *size > 0)) {
                    let at = self.auto_compact_at;
                    self.emit(RuntimeEventBody::ThreadTokenUsageUpdated(ThreadTokenUsageUpdatedPayload {
                        usage: ThreadTokenUsage {
                            used_tokens: used,
                            max_tokens: Some(size),
                            auto_compact_at_tokens: at.filter(|at| *at <= size),
                            ..Default::default()
                        },
                    }));
                    // Only a running session says how much its model has, and before the first turn it is the default model's.
                    if let Some(at) = at.filter(|at| *at > size && used > 0 && !self.limit_warned.get()) {
                        self.limit_warned.set(true);
                        self.warn(&format!(
                            "This model has {} tokens of context, less than its autocompact limit ({}). Lower the limit in Settings → Agent chat, or the chat may fill up before it is compacted.",
                            intl::to_locale_string(size as f64),
                            intl::to_locale_string(at as f64),
                        ));
                    }
                }
            }
            // Echo of the user's own prompt, already committed by the host.
            Some("user_message_chunk") => {}
            _ => {
                let kind = kind.map_or_else(|| "undefined".to_owned(), json::string);
                self.warn(&format!("Unrecognized Antigravity update: {}", str16::slice(&kind, 0, 100)));
            }
        }
        Ok(())
    }

    /// `session/request_permission`: the answer to the CLI, parked until the user (or a cancel) gives it. The request's row is out when this
    /// returns. Answers `cancelled` at once to an invalid, ambiguous or out-of-session request, and the CLI's single-use approval to a
    /// `full_access` chat, except for a question.
    pub fn ask(&self, params: &Value, session_id: &str, full_access: bool) -> Promise<RequestPermissionResponse> {
        let parsed = PERMISSION.safe_parse_as::<Permission>(params).ok().filter(|parsed| parsed.session_id == session_id);
        let Some(Permission { tool_call, options, subject, .. }) = parsed.filter(|_| self.turn_id.borrow().is_some()) else {
            self.warn("Rejected an invalid or out-of-session Antigravity request.");
            return Promise::resolved(cancelled());
        };
        let item_id = tool_call.tool_call_id;
        let question = item_id.starts_with("interaction_");
        let request_id = self.context.ids.uuid();
        let tracked = self.calls.borrow().get(&item_id).cloned();
        let tracked = tracked.as_ref();
        let request_type = request_type_from_tool_kind(tool_call.kind.as_deref().or_else(|| text(tracked, "kind")));
        let title = json::non_empty(tool_call.title.as_deref()).or_else(|| json::non_empty(text(tracked, "title"))).unwrap_or("Antigravity");
        // The title can be generic even when agy has already streamed the command or path.
        let raw_input = coalesce(tool_call.raw_input.as_ref(), tracked.and_then(|tracked| tracked.get("rawInput")));
        let target = raw_input.and_then(|raw_input| {
            TARGET_FIELDS.iter().filter_map(|key| raw_input.get(key)?.as_str()).find(|value| !str16::trim(value).is_empty())
        });
        let command = subject.as_ref().filter(|subject| subject.r#type == "command").and_then(|subject| json::non_empty(subject.command.as_deref()));
        let detail = if question { title } else { command.or(target).unwrap_or(title) };
        // Never upgrade a one-time answer into an "always" rule in Google's CLI.
        let of_kind = |kind: &str| options.iter().find(|row| row.kind == kind);
        let (once, deny) = (of_kind("allow_once"), of_kind("reject_once"));
        if options.iter().map(|row| &row.option_id).collect::<IndexSet<_>>().len() != options.len()
            || options.iter().any(|row| str16::trim(&row.option_id).is_empty())
            || (question && options.iter().any(|row| row.kind == "allow_always" || row.kind == "reject_always"))
        {
            self.warn("Rejected ambiguous Antigravity permission options.");
            return Promise::resolved(cancelled());
        }
        // A full-access chat can choose the CLI's single-use approval, never a permanent grant. An interaction is always the user's to answer,
        // including in this mode.
        if let Some(once) = once
            && !question
            && full_access
            && options.iter().filter(|row| row.kind == "allow_once").count() == 1
        {
            return Promise::resolved(selected(&once.option_id));
        }
        let body = if question {
            RuntimeEventBody::UserInputRequested(UserInputRequestedPayload {
                dismissible: false,
                is_blocking: Some(true),
                questions: vec![UserInputQuestion {
                    id: item_id.clone(),
                    header: "Question".to_owned(),
                    question: detail.to_owned(),
                    allow_custom_answer: Some(false),
                    options: options
                        .iter()
                        .map(|row| UserInputQuestionOption {
                            value: Some(row.option_id.clone()),
                            label: json::non_empty(Some(&row.name)).unwrap_or(&row.option_id).to_owned(),
                            origin: rt::Origin::ordered(&["value"]),
                            ..Default::default()
                        })
                        .collect(),
                    origin: rt::Origin::ordered(&["id", "header", "question", "allowCustomAnswer"]),
                    ..Default::default()
                }],
                response_mode: None,
            })
        } else {
            let label = |row: &PermissionChoice, fallback: &str| json::non_empty(Some(&row.name)).unwrap_or(fallback).to_owned();
            let mut choices = Vec::new();
            if let Some(once) = once {
                choices.push(ApprovalOption { decision: ApprovalDecision::Accept, label: label(once, "Allow once"), warning: None, origin: rt::Origin::new() });
            }
            if let Some(deny) = deny {
                choices.push(ApprovalOption { decision: ApprovalDecision::Decline, label: label(deny, "Deny"), warning: None, origin: rt::Origin::new() });
            }
            choices.push(ApprovalOption { decision: ApprovalDecision::Cancel, label: "Cancel".to_owned(), warning: None, origin: rt::Origin::new() });
            RuntimeEventBody::RequestOpened(RequestOpenedPayload {
                detail: Some(redact_stderr(detail, RedactOptions::default())),
                options: Some(choices),
                args: coalesce(raw_input, tool_call.content.as_ref()).map(|args| redact_acp_frame(args, RedactAcpOptions::default())),
                ..RequestOpenedPayload::new(request_type, false)
            })
        };
        let answer = Deferred::new();
        let promise = answer.promise();
        let pending = Pending { question, item_id: item_id.clone(), request_type, options: Rc::new(options), answer };
        self.pending.borrow_mut().insert(request_id.clone(), pending);
        let item_id = (!question).then_some(item_id);
        self.emit(AntigravityEventBody { item_id, request_id: Some(request_id), body });
        promise
    }

    /// Answer the CLI and emit the request's one resolution row. Nothing for a request that is not parked any more.
    fn settle(&self, request_id: &str, decision: ApprovalDecision, answers: Map<String, Value>, withdrawn: bool) {
        let pending = self.pending.borrow_mut().shift_remove(request_id);
        let Some(Pending { question, item_id, request_type, options, answer: outcome }) = pending else { return };
        let answer = answers.get(&item_id);
        let value = match answer {
            Some(Value::Array(values)) if values.len() == 1 => values.first(),
            answer => answer,
        };
        let of_kind = |kind: &str| options.iter().find(|row| row.kind == kind);
        let choice = if question {
            options.iter().find(|row| value.and_then(Value::as_str) == Some(&row.option_id))
        } else {
            match decision {
                ApprovalDecision::Accept => of_kind("allow_once"),
                ApprovalDecision::Decline => of_kind("reject_once"),
                _ => None,
            }
        };
        outcome.resolve(choice.map_or_else(cancelled, |choice| selected(&choice.option_id)));
        let body = if question {
            RuntimeEventBody::UserInputResolved(UserInputResolvedPayload { answers, withdrawn })
        } else {
            RuntimeEventBody::RequestResolved(RequestResolvedPayload {
                decision: Some(if choice.is_some() { decision } else { ApprovalDecision::Cancel }),
                withdrawn,
                ..RequestResolvedPayload::new(request_type)
            })
        };
        self.emit(AntigravityEventBody::of_request(request_id, body));
    }

    /// The user's answer to a parked request: `answers` exactly for a question. `Err` when no such request is parked.
    pub fn respond(&self, request_id: &str, decision: ApprovalDecision, answers: Option<Map<String, Value>>) -> Result<()> {
        let question = self.pending.borrow().get(request_id).map(|pending| pending.question);
        if question != Some(answers.is_some()) {
            return Err(Error::new("No matching Antigravity request."));
        }
        self.settle(request_id, decision, answers.unwrap_or_default(), false);
        Ok(())
    }

    /// Settle every parked request as nobody's answer (`withdrawn`).
    pub fn cancel_requests(&self) {
        let parked: Vec<String> = self.pending.borrow().keys().cloned().collect();
        for request_id in parked {
            self.settle(&request_id, ApprovalDecision::Cancel, Map::new(), true);
        }
    }

    /// End the open turn: its requests, text and tool calls are closed first. Nothing without one.
    pub fn finish(&self, payload: TurnCompletedPayload) {
        if self.turn_id.borrow().is_none() {
            return;
        }
        self.cancel_requests();
        self.close_text();
        let open: Vec<String> = self.calls.borrow().keys().cloned().collect();
        for tool_call_id in open {
            self.tool(&Map::from_iter([("toolCallId".to_owned(), tool_call_id.into()), ("status".to_owned(), "failed".into())]));
        }
        self.emit(RuntimeEventBody::TurnCompleted(payload));
        self.set_turn_id(None);
    }
}
