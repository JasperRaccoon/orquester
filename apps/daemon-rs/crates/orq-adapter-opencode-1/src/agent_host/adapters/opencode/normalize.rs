//! Port of apps/daemon/src/agent-host/adapters/opencode/normalize.ts
//!
//! Agent host: the OpenCode frame normaliser (spec §4.2, §4.5 OpenCode).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/OpenCodeAdapter.ts:2215-2660` (the child routing filter and the SSE
//! switch), as a pure function over [`OpenCodeSessionState`].
//!
//! **Pure on purpose.** One frame in, `{events, signals}` out; nothing here touches the network, a timer or a process. That is what lets
//! the replay tests fold a real captured `*.ndjson` through it, and it keeps the three completion machines (which *do* need HTTP) in
//! `session.rs` where their deadlines live.
//!
//! There are **two** demuxes, both exhaustive (§10): `demux` for the thread's own session and `demux_child` for its subagents. An unknown
//! frame is surfaced as `runtime.warning`, never swallowed by a catch-all, never ending an active turn. `server.heartbeat` and the
//! dormant `session.next.*` / `*.v2.*` members are allow-listed as "known, ignored" rather than warned about every ten seconds (fixtures
//! README observation 18).
//!
//! *differs from T3:* it keeps only a child's permission and question frames and drops the other 38 (fixture 12), which is why its
//! OpenCode roster is thin. Here a child session becomes a `task.*` row set and its own work is stamped with `agentId`, so §7.6's roster
//! shows what the provider actually reports while §7.2's re-homing keeps it out of the parent timeline.
//!
//! The caller lends the state for one call and gets everything back in the result: nothing here calls out while the state is borrowed,
//! except the two functions of [`NormalizeContext`], which must not touch it.
use super::ruleset::{approval_options_for, from_open_code_permission_reply, map_permission_to_request_type, permission_detail};
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::{
    KNOWN_IGNORED_EVENT_TYPES, OpenCodeHandledEvent, OpenCodeMessageInfo, OpenCodeMessageRole, OpenCodePart, OpenCodePermissionRequest,
    OpenCodeQuestionRequest, OpenCodeRawEvent, OpenCodeSessionStatus, OpenCodeStepFinishPart, OpenCodeTextPart, OpenCodeTextPartType,
    OpenCodeTodo, OpenCodeTodoStatus, OpenCodeToolPart, OpenCodeToolStatus, as_handled_event, event_session_id, is_handled_event_type,
    is_request_event_type,
};
use orq_adapter_codex_3::agent_host::adapters::opencode::state::{
    OPEN_CALLS_PER_CHILD_MAX, OpenCodeAssistantOwnership, OpenCodeChildAgent, OpenCodeOpenCall, OpenCodeOutputMark, OpenCodeSessionState,
    OpenCodeStepUsage, OpenCodeSurvivalCheck, OpenCodeTextPartState, accumulate_step_usage, add_related_session, advance_output_mark,
    child_agent_usage, claim_prompt, end_interruption, final_output_remainder, is_cut_final_output, merge_open_code_assistant_text,
    message_role_for_part, open_turn, step_total_tokens,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, CanonicalItemType, CanonicalRequestType, ContentDeltaPayload, ItemLifecyclePayload, ProviderRefs,
    RequestOpenedPayload, RequestResolvedPayload, RuntimeContentStreamKind, RuntimeErrorClass, RuntimeErrorPayload, RuntimeEvent,
    RuntimeEventBase, RuntimeEventBody, RuntimeEventRaw, RuntimeEventRawSource, RuntimeFailureReason, RuntimeItemStatus, RuntimeMode,
    RuntimePlanStep, RuntimePlanStepStatus, RuntimeTaskCompletedStatus, RuntimeTaskStatus, RuntimeTaskUsage, RuntimeThreadState,
    RuntimeWarningPayload, TaskAgentLinkage, TaskCompletedPayload, TaskProgressPayload, TaskStartedPayload, TaskUpdatedPayload,
    ThreadMetadataUpdatedPayload, ThreadStateChangedPayload, ThreadTokenUsage, ThreadTokenUsageUpdatedPayload, ToolLifecycleItemType,
    TurnPlanUpdatedPayload, TurnStartedPayload, UserInputQuestion, UserInputQuestionOption, UserInputRequestedPayload,
    UserInputResolvedPayload, parse_session_tool_name,
};
use rt::date::{self, Date};
use rt::json::{get_str, record};
use rt::{num, re, str16};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::rc::Rc;

// --- Signals: what the runtime must act on ---

/// A frame the normaliser decoded but cannot finish handling without doing I/O (an HTTP poll, an ancestry lookup, a permission reply).
/// The runtime in `session.rs` owns every one of these, with its own deadline. A `raw: Value` is the whole frame.
#[derive(Clone, Debug, PartialEq)]
pub enum NormalizerSignal {
    /// `session.status: busy|retry` for the active turn.
    StatusBusy,
    /// `session.status: idle` for the active turn: machine (2)/(3) decide.
    StatusIdle { raw: Value },
    /// `session.idle`, which after an abort is the ONLY idle signal (observation 6).
    SessionIdle { raw: Value },
    /// The client-minted user message came back: prompt admission is confirmed.
    UserMessageObserved { message_id: String },
    /// Full access: answer this ask `once`, never `always` (§4.3).
    AutoReplyPermission { request: OpenCodePermissionRequest, raw: Value },
    /// The turn failed on a `session.error`; requests need a recovery sweep.
    TurnFailed { message: String },
    /// A request event from a session whose ancestry is not yet known.
    AncestryProbe { session_id: String, raw: OpenCodeRawEvent },
    /// `session.compacted` landed; the thread state event has already been emitted.
    Compacted,
    /// A reply the host never started began while no turn ran (the parent woken by a background `task` call's answer) and opened turn
    /// `turn_id` (`claim_reply`); its `turn.started` has already been emitted.
    TurnWoken { turn_id: String },
    /// A request reached the thread while an interrupt was ending its runs, or after one before any run has said `busy`
    /// (`holds_requests`): nothing was shown or answered, and nothing will be until the server says whether its asker still waits
    /// (`judgeHeldRequest` in `session.rs`).
    RequestAfterInterrupt { held: OpenCodeHeldRequest, raw: Value },
    /// A child whose run the adapter ended itself reports that the run goes on (`report_child_run`): the server says whether it still
    /// runs, and check `check_id` settles it (`judgeChildSurvival` in `session.rs`).
    ChildReportsRun { child_id: String, check_id: i64 },
}

rt::string_enum! {
    /// Which kind of request an [`OpenCodeHeldRequest`] is.
    pub enum OpenCodeHeldRequestType { Permission = "permission", Question = "question" }
}

/// A request held for the server's word on its asker.
#[derive(Clone, Debug, PartialEq)]
pub enum OpenCodeHeldRequest {
    /// `card_only`: full access already tried to answer it and the server refused (`autoReplyOnce` in `session.rs`), so if it is shown it
    /// is the card, never another `once`.
    Permission { request: OpenCodePermissionRequest, card_only: bool },
    Question { request: OpenCodeQuestionRequest },
}

impl OpenCodeHeldRequest {
    /// `held.type`.
    pub fn r#type(&self) -> OpenCodeHeldRequestType {
        match self {
            Self::Permission { .. } => OpenCodeHeldRequestType::Permission,
            Self::Question { .. } => OpenCodeHeldRequestType::Question,
        }
    }
    /// `held.request.id`.
    pub fn request_id(&self) -> &str {
        match self {
            Self::Permission { request, .. } => &request.id,
            Self::Question { request } => &request.id,
        }
    }
    /// `held.request.sessionID`.
    pub fn session_id(&self) -> &str {
        match self {
            Self::Permission { request, .. } => &request.session_id,
            Self::Question { request } => &request.session_id,
        }
    }
}

/// What a frame, or a request shown late, came to: the rows to emit, then what to act on, each in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NormalizeResult {
    pub events: Vec<RuntimeEvent>,
    pub signals: Vec<NormalizerSignal>,
}

/// The ids and the clock of what is emitted. They must not touch the session state.
#[derive(Clone)]
pub struct NormalizeContext {
    pub event_id: Rc<dyn Fn() -> String>,
    pub now_iso: Rc<dyn Fn() -> String>,
}

// --- Small mappers ---

/// The row a tool call becomes, by the tool's name. *T3: `OpenCodeAdapter.ts:506-539`.*
pub fn to_tool_lifecycle_item_type(tool_name: &str) -> ToolLifecycleItemType {
    // A session tool (`orquester-<key>_<tool>`, design 2026-10-14 §1.5) is an MCP call whatever words its name holds: `task_status` is
    // no subagent.
    if parse_session_tool_name(tool_name).is_some() {
        return ToolLifecycleItemType::McpToolCall;
    }
    let normalized = tool_name.to_lowercase();
    let includes = |words: &[&str]| words.iter().any(|word| normalized.contains(word));
    if normalized == "todowrite" || normalized == "todoread" {
        ToolLifecycleItemType::DynamicToolCall
    } else if includes(&["bash", "command"]) {
        ToolLifecycleItemType::CommandExecution
    } else if includes(&["edit", "write", "patch", "multiedit"]) {
        ToolLifecycleItemType::FileChange
    } else if includes(&["web"]) {
        ToolLifecycleItemType::WebSearch
    } else if includes(&["mcp"]) {
        ToolLifecycleItemType::McpToolCall
    } else if includes(&["image"]) {
        ToolLifecycleItemType::ImageView
    } else if includes(&["task", "agent", "subtask"]) {
        ToolLifecycleItemType::CollabAgentToolCall
    } else {
        ToolLifecycleItemType::DynamicToolCall
    }
}

/// The question id the UI answers by. Stable per `(index, header)` so an answered card still renders after a reload.
///
/// *T3: `opencodeRuntime.ts:439-448`.*
fn open_code_question_id(index: usize, header: &str) -> String {
    let slug = re!("[^a-z0-9_-]+", "g").replace(&str16::trim(header).to_lowercase(), "-");
    if slug.is_empty() { format!("question-{index}") } else { format!("question-{index}-{slug}") }
}

fn normalize_questions(request: &OpenCodeQuestionRequest) -> Vec<UserInputQuestion> {
    let questions = request.questions.iter().enumerate();
    questions
        .map(|(index, question)| UserInputQuestion {
            id: open_code_question_id(index, &question.header),
            header: question.header.clone(),
            question: question.question.clone(),
            options: question
                .options
                .iter()
                .map(|option| UserInputQuestionOption {
                    label: option.label.clone(),
                    description: option.description.clone().unwrap_or_default(),
                    ..Default::default()
                })
                .collect(),
            multi_select: (question.multiple == Some(true)).then_some(true),
            ..Default::default()
        })
        .collect()
}

/// 1.18.5's `session.error` envelope is `{name, data:{message}}`, and `name` is always `UnknownError`: the real class
/// (`ProviderModelNotFoundError`) only appears inside the message, sometimes behind a full bun stack trace (fixtures README observation
/// 13). Truncate before it reaches the user.
fn session_error_message(error: Option<&Value>) -> String {
    let text = error.and_then(|error| get_str(error, &["data", "message"])).map(str16::trim).unwrap_or_default();
    if text.is_empty() {
        return "OpenCode session failed.".into();
    }
    // A stack trace begins on its own line with `at …`; keep the sentence.
    let head = re!(r"\n\s+at\s").exec(text).map_or(text, |first_frame| first_frame.before());
    if str16::len(head) > 600 { format!("{}…", str16::slice(head, 0, 600)) } else { head.to_owned() }
}

/// The account failure a `session.error` names (workflows §5.4), read off the SDK's typed error, never its message:
/// `ProviderAuthError`, or an `APIError` whose `statusCode` is 401/403, is a refused login; an `APIError` with 429 is a usage limit, and
/// its reset is the provider's `Retry-After` (`retry-after-ms` first), relative to `now_iso`. OpenCode retries a retryable 429 itself
/// (`session.status {type:"retry"}`, which names no status code), so only the error it finally gives up with reaches here.
fn session_error_failure(error: Option<&Value>, now_iso: &str) -> Option<(RuntimeFailureReason, Option<String>)> {
    let error = record(error)?;
    let name = error.get("name").and_then(Value::as_str);
    if name == Some("ProviderAuthError") {
        return Some((RuntimeFailureReason::Auth, None));
    }
    if name != Some("APIError") {
        return None;
    }
    let data = record(error.get("data"))?;
    let status = data.get("statusCode")?.as_f64()?;
    if status == 401.0 || status == 403.0 {
        return Some((RuntimeFailureReason::Auth, None));
    }
    if status != 429.0 {
        return None;
    }
    Some((RuntimeFailureReason::UsageLimit, retry_after_iso(data.get("responseHeaders"), now_iso)))
}

/// `Retry-After` (seconds or an HTTP date) or `retry-after-ms`, as an ISO time.
fn retry_after_iso(headers: Option<&Value>, now_iso: &str) -> Option<String> {
    let headers = record(headers)?;
    let header = |name: &str| {
        let values = headers.iter().filter(|(key, _)| key.to_lowercase() == name);
        values.filter_map(|(_, value)| value.as_str()).map(str16::trim).find(|value| !value.is_empty())
    };
    let now = date::parse(now_iso);
    if !now.is_finite() {
        return None;
    }
    let decimal = re!(r"^\d+(\.\d+)?$");
    if let Some(ms) = header("retry-after-ms").filter(|ms| decimal.test(ms)) {
        return Date::new(now + num::number(ms)).to_json();
    }
    let after = header("retry-after")?;
    if decimal.test(after) {
        return Date::new(now + num::number(after) * 1000.0).to_json();
    }
    Date::parse(after).to_json()
}

/// `Model not found: x` and `ProviderModelNotFoundError: Model not found: x` are the same failure. The class prefix is what 1.18.5 adds on
/// the re-emit, so it is stripped for comparison only, never from what the user reads.
fn dedupe_key(message: &str) -> String {
    str16::trim(&re!(r"^[A-Za-z][A-Za-z0-9_]*Error:\s*").replace(message, "")).to_owned()
}

fn is_abort_error(error: Option<&Value>) -> bool {
    error.and_then(|error| get_str(error, &["name"])) == Some("MessageAbortedError")
}

fn iso_from_epoch_ms(value: Option<f64>) -> Option<String> {
    Date::new(value?).to_json()
}

fn tool_detail(part: &OpenCodeToolPart) -> Option<String> {
    match part.state.status {
        OpenCodeToolStatus::Completed => part.state.output.clone(),
        OpenCodeToolStatus::Error => part.state.error.clone(),
        OpenCodeToolStatus::Running => part.state.title.clone(),
        _ => None,
    }
}

fn tool_created_at(part: &OpenCodeToolPart) -> Option<String> {
    match part.state.status {
        OpenCodeToolStatus::Running => iso_from_epoch_ms(part.state.time?.start),
        OpenCodeToolStatus::Completed | OpenCodeToolStatus::Error => iso_from_epoch_ms(part.state.time?.end),
        _ => None,
    }
}

fn session_title(title: Option<&str>) -> Option<&str> {
    let default_title = re!(r"^(?:untitled|new session|session \d+)$", "i");
    title.map(str16::trim).filter(|title| !title.is_empty() && !default_title.test(title))
}

// --- The normaliser ---

/// What [`NormalizerEmitter::base`] stamps an event with. Whatever is left out is absent on the event.
#[derive(Clone, Debug, Default)]
pub struct NormalizerEventBase<'a> {
    pub turn_id: Option<&'a str>,
    pub item_id: Option<&'a str>,
    pub request_id: Option<&'a str>,
    /// The owning subagent. Set on EVERY event decoded from a child session, so §7.2's re-homing rule keeps the child's own work out of
    /// the parent timeline and in the roster's drill-in instead.
    pub agent_id: Option<&'a str>,
    /// The context's clock by default.
    pub created_at: Option<String>,
    /// The frame the event was decoded from.
    pub raw: Option<&'a Value>,
}

/// Collects one call's events and signals. Public so `session.rs` can close requests without re-entering the demux
/// ([`emit_terminal_permission`], [`emit_terminal_question`]).
///
/// It names the thread and the session as they were when it was made, so it borrows no state: make one per call, never across a fork.
pub struct NormalizerEmitter {
    pub events: Vec<RuntimeEvent>,
    pub signals: Vec<NormalizerSignal>,
    thread_id: String,
    open_code_session_id: String,
    ctx: NormalizeContext,
}

impl NormalizerEmitter {
    /// `new NormalizerEmitter(state, ctx)`.
    pub fn new(state: &OpenCodeSessionState, ctx: &NormalizeContext) -> Self {
        Self {
            events: vec![],
            signals: vec![],
            thread_id: state.thread_id.clone(),
            open_code_session_id: state.open_code_session_id.clone(),
            ctx: ctx.clone(),
        }
    }

    /// The event clock, for a time an event states relative to now.
    pub fn now_iso(&self) -> String {
        (self.ctx.now_iso)()
    }

    /// A new event's envelope.
    pub fn base(&self, input: NormalizerEventBase<'_>) -> RuntimeEventBase {
        let owned = |id: Option<&str>| id.map(str::to_owned);
        RuntimeEventBase {
            event_id: (self.ctx.event_id)(),
            thread_id: self.thread_id.clone(),
            created_at: input.created_at.unwrap_or_else(|| self.now_iso()),
            turn_id: owned(input.turn_id),
            item_id: owned(input.item_id),
            request_id: owned(input.request_id),
            agent_id: owned(input.agent_id),
            provider_refs: Some(ProviderRefs {
                provider_turn_id: Some(input.agent_id.unwrap_or(&self.open_code_session_id).to_owned()),
                ..Default::default()
            }),
            raw: input.raw.map(|raw| RuntimeEventRaw {
                source: RuntimeEventRawSource::OpencodeSdkEvent,
                method: None,
                message_type: owned(get_str(raw, &["type"])),
                payload: raw.clone(),
            }),
        }
    }

    /// `out.push({ ...out.base(input), type, payload })`.
    fn emit(&mut self, input: NormalizerEventBase<'_>, body: RuntimeEventBody) {
        let base = self.base(input);
        self.push(RuntimeEvent::new(base, body));
    }

    /// Add an event.
    pub fn push(&mut self, event: RuntimeEvent) {
        self.events.push(event);
    }

    /// Add a signal.
    pub fn signal(&mut self, signal: NormalizerSignal) {
        self.signals.push(signal);
    }

    /// `{ events, signals }`.
    pub fn into_result(self) -> NormalizeResult {
        NormalizeResult { events: self.events, signals: self.signals }
    }
}

/// Fold one frame off `GET /event` into runtime events plus the signals the runtime must act on. Mutates `state`.
pub fn normalize_open_code_event(state: &mut OpenCodeSessionState, raw: &OpenCodeRawEvent, ctx: &NormalizeContext) -> NormalizeResult {
    let mut out = NormalizerEmitter::new(state, ctx);
    let kind = raw.r#type.as_str();

    // ---- routing (T3: OpenCodeAdapter.ts:2215-2265) ----
    let payload_session_id = event_session_id(raw);
    let of_info = |key: &str| get_str(raw.properties.as_ref()?, &["info", key]);

    if kind == "session.created" || kind == "session.updated" {
        if let (Some(id), Some(parent_id)) = (of_info("id"), of_info("parentID"))
            && state.related_session_ids.contains(parent_id)
        {
            add_related_session(state, id);
        }
    } else if kind == "session.deleted"
        && let Some(id) = of_info("id")
    {
        state.related_session_ids.shift_remove(id);
    }

    let is_parent_event = payload_session_id == Some(state.open_code_session_id.as_str());
    let is_request_event = is_request_event_type(kind);
    let mut known_pending_terminal = false;
    if let Some(session_id) = payload_session_id
        && !state.related_session_ids.contains(session_id)
        && is_request_event
    {
        let of_request = |key: &str| get_str(raw.properties.as_ref()?, &[key]);
        let request_id = of_request("requestID").or_else(|| of_request("id"));
        known_pending_terminal = kind != "permission.asked"
            && kind != "question.asked"
            && request_id.is_some_and(|id| state.pending_permissions.contains_key(id) || state.pending_questions.contains_key(id));
        if !known_pending_terminal {
            out.signal(NormalizerSignal::AncestryProbe { session_id: session_id.to_owned(), raw: raw.clone() });
            return out.into_result();
        }
    }

    let is_related = payload_session_id.is_some_and(|id| state.related_session_ids.contains(id));
    let is_child_request_event = is_request_event && (is_related || known_pending_terminal);

    // A non-request frame from a child session of this thread.
    //
    // *differs from T3* (`OpenCodeAdapter.ts:2215-2265`), which drops every child frame that is not a permission or a question, the reason
    // its OpenCode roster is thinner than Claude's. Fixture 12 shows the child is fully observable (38 frames across eight types), so
    // those frames go to `demux_child` and become the roster's `task.*` rows plus the child's own `agentId`-stamped items. Request frames
    // keep the old path, because an approval belongs on the parent thread whichever session raised it.
    let child_session_id = payload_session_id.filter(|_| !is_parent_event && !is_child_request_event && is_related);

    // A frame with no session id at all is startup chatter (`plugin.added`, `catalog.updated`, `server.*`): it belongs to no thread by
    // design (fixtures README observation 19). It is triaged as known-ignored below.
    if payload_session_id.is_some() && !is_parent_event && !is_child_request_event && child_session_id.is_none() {
        return out.into_result();
    }

    if let Some(child_session_id) = child_session_id {
        let frame = frame_value(raw);
        if let Some(child_event) = triage(state, raw, &frame, &mut out) {
            demux_child(state, child_event, &frame, child_session_id, &mut out);
        }
        return out.into_result();
    }

    // Parent output that arrives after an interruption must not reopen the turn. A user message's parts are no output: the one an injected
    // answer carries is a background run's result (`take_background_result`).
    let suppress_interrupted_output = is_parent_event
        && interruption_lingers(state)
        && match kind {
            "message.part.delta" | "todo.updated" => true,
            "message.part.updated" => !is_user_message_part(state, raw),
            "message.updated" => of_info("role") == Some("assistant"),
            _ => false,
        };
    if suppress_interrupted_output {
        return out.into_result();
    }

    let frame = frame_value(raw);
    if let Some(event) = triage(state, raw, &frame, &mut out) {
        demux(state, event, &frame, &mut out);
    }
    out.into_result()
}

/// The whole frame, as a row carries it.
fn frame_value(raw: &OpenCodeRawEvent) -> Value {
    serde_json::to_value(raw).unwrap_or_default()
}

/// Whether what reaches the stream may still be an interrupted run's: no turn has run since a Stop, or the one sent after it has not said
/// `busy` yet, and no new run has said it after the stopped run's idle (`end_interruption_at_new_run`). The parent's output is dropped
/// then, and a request waits for the server's word on its asker (`holds_requests`).
fn interruption_lingers(state: &OpenCodeSessionState) -> bool {
    (state.active_turn_id.is_none() && (state.interrupted_turn_id.is_some() || state.reconcile_idle_status))
        || state.awaiting_busy_after_interruption
}

/// A host turn sent since the interruption is running: its prompt taken (no longer `awaiting_busy_after_interruption`), and the stopped
/// run's idle come (`idle_after_interrupt`). That run's abort error precedes its idle, and the turn's run began after the abort did
/// (`sendTurn` prompts only once every interrupt is over), so an abort error now is the provider's word on the turn, not the Stop's echo.
/// The interruption's residue (`interrupted_turn_id`, `reconcile_idle_status`) outlives the turn's `busy` whenever the prompt's answer
/// came first (fixture 10's order), until the turn settles.
fn host_turn_since_interruption(state: &OpenCodeSessionState) -> bool {
    state.active_turn_id.is_some()
        && state.active_turn_id != state.interrupted_turn_id
        && !state.awaiting_busy_after_interruption
        && state.idle_after_interrupt
}

/// A `message.part.updated` whose message is a known user message: no output.
fn is_user_message_part(state: &OpenCodeSessionState, raw: &OpenCodeRawEvent) -> bool {
    let message_id = raw.properties.as_ref().and_then(|properties| get_str(properties, &["part", "messageID"]));
    message_id.is_some_and(|id| message_role_for_part(state, id) == Some(OpenCodeMessageRole::User))
}

/// The parent said idle while an interrupt was under way or lingering: the run it interrupted is over (`idle_after_interrupt`). 1.18.32
/// cancels a run by interrupting its fiber (`SessionProcessor.halt` publishes the abort's error and an idle, the cleanup closes its parts
/// and its reply) and publishes the runner's own idle only once that fiber has ended (read from the source), so nothing the stopped run
/// wrote follows its idle on the stream.
fn note_idle_after_interrupt(state: &mut OpenCodeSessionState) {
    if state.interrupting || state.cancellation.is_some() || interruption_lingers(state) {
        state.idle_after_interrupt = true;
    }
}

/// A `busy` once no interrupt is under way and the parent has said idle since the latest began is a NEW run's (a background answer
/// injected after the abort starts the parent again) and ends the interruption ([`end_interruption`]): what the stream sends from here is
/// that run's, whose reply opens its woken turn as any (`claim_reply`), and whose requests are shown as any. A `busy` with no idle since
/// is no evidence: the stopped run wrote one at the top of every step, and the stream may deliver it after the abort answered.
///
/// A run the PROVIDER started may yet be one the abort cancels (the natural-idle race), so its abort error, if it comes, is an echo
/// (`abort_echo_expected`). A host turn's run never is: `sendTurn` prompts only once every interrupt is over, so that run starts after the
/// abort did and the abort's echo reaches the stream before its `busy`: an abort error during it is the provider's word, and fails it.
fn end_interruption_at_new_run(state: &mut OpenCodeSessionState) {
    if state.interrupting || state.cancellation.is_some() {
        return;
    }
    if state.idle_after_interrupt && interruption_lingers(state) {
        let provider_run = state.active_turn_id.is_none();
        end_interruption(state);
        if provider_run {
            state.abort_echo_expected = true;
        }
    }
}

/// An interrupt has just ended (`asInterrupt` in `session.rs`): a new run whose `busy` the stream delivered while it was under way, after
/// the stopped run's idle, ends the interruption now, since its reply may come next.
pub fn end_interruption_if_new_run(state: &mut OpenCodeSessionState) {
    if state.parent_busy {
        end_interruption_at_new_run(state);
    }
}

/// §10: known-ignored vs unknown. An unknown frame is **surfaced** as a `runtime.warning`, which never ends an active turn, and never
/// dropped by a catch-all. Shared by the parent and the child paths so a child cannot silently swallow a frame the parent would have
/// warned about.
fn triage(state: &OpenCodeSessionState, raw: &OpenCodeRawEvent, frame: &Value, out: &mut NormalizerEmitter) -> Option<OpenCodeHandledEvent> {
    let mut warn = |message: String| {
        out.emit(
            NormalizerEventBase { turn_id: state.active_turn_id.as_deref(), raw: Some(frame), ..Default::default() },
            RuntimeEventBody::RuntimeWarning(RuntimeWarningPayload { message, detail: raw.properties.clone(), ..Default::default() }),
        );
    };
    if !is_handled_event_type(&raw.r#type) {
        if !KNOWN_IGNORED_EVENT_TYPES.contains(raw.r#type.as_str()) {
            warn(format!("OpenCode sent an unknown event '{}'.", raw.r#type));
        }
        return None;
    }
    let event = as_handled_event(raw);
    if event.is_none() {
        warn(format!("OpenCode sent a '{}' frame in an unrecognised shape.", raw.r#type));
    }
    event
}

fn demux(state: &mut OpenCodeSessionState, event: OpenCodeHandledEvent, raw: &Value, out: &mut NormalizerEmitter) {
    let active_turn_id = state.active_turn_id.clone();
    let turn_id = active_turn_id.as_deref();
    let on_turn = || NormalizerEventBase { turn_id, raw: Some(raw), ..Default::default() };

    match event {
        OpenCodeHandledEvent::SessionCreated { .. } | OpenCodeHandledEvent::SessionDeleted { .. } => {}

        OpenCodeHandledEvent::SessionUpdated { info, .. } => {
            // `session.updated` re-states the title on EVERY recompute (a real turn against `opencode/big-pickle` produced four identical
            // frames), so only a genuine change is mirrored onto the thread.
            let Some(title) = session_title(info.title.as_deref()) else { return };
            if Some(title) != state.last_emitted_title.as_deref() && info.id == state.open_code_session_id {
                state.last_emitted_title = Some(title.to_owned());
                out.emit(
                    NormalizerEventBase { raw: Some(raw), ..Default::default() },
                    RuntimeEventBody::ThreadMetadataUpdated(ThreadMetadataUpdatedPayload { name: Some(title.to_owned()) }),
                );
            }
        }

        OpenCodeHandledEvent::SessionCompacted { .. } => {
            let payload = ThreadStateChangedPayload::new(RuntimeThreadState::Compacted);
            out.emit(on_turn(), RuntimeEventBody::ThreadStateChanged(payload));
            out.signal(NormalizerSignal::Compacted);
        }

        OpenCodeHandledEvent::MessageUpdated { info, .. } => {
            if info.role == OpenCodeMessageRole::User
                && let Some(admission) = state.prompt_admission.as_ref().filter(|admission| admission.borrow().message_id == info.id)
            {
                admission.borrow_mut().message_observed = true;
                out.signal(NormalizerSignal::UserMessageObserved { message_id: info.id.clone() });
            }
            // Read before the role is recorded: a reply begins on its first frame.
            let first_sighting = state.message_role_by_id.insert(info.id.clone(), info.role).is_none();
            if info.role == OpenCodeMessageRole::User {
                state.text_parts_by_message_id.shift_remove(&info.id);
            }
            if info.role == OpenCodeMessageRole::Assistant {
                if first_sighting {
                    claim_reply(state, &info, raw, out);
                }
                // The turn the reply belongs to, which it may just have opened.
                let reply_turn_id = state.active_turn_id.clone();
                let counted = resolve_assistant_ownership(state, &info.id, info.parent_id.as_deref());
                emit_context_window(state, &counted, reply_turn_id.as_deref(), raw, out);
                for part in state.text_parts_by_message_id.get_mut(&info.id).into_iter().flat_map(IndexMap::values_mut) {
                    emit_text_delta(part, reply_turn_id.as_deref(), raw, out, None);
                }
            }
        }

        OpenCodeHandledEvent::MessageRemoved { message_id, .. } => remove_message(state, &message_id),

        OpenCodeHandledEvent::MessagePartRemoved { message_id, part_id, .. } => {
            if let Some(parts) = state.text_parts_by_message_id.get_mut(&message_id) {
                parts.shift_remove(&part_id);
                if parts.is_empty() {
                    state.text_parts_by_message_id.shift_remove(&message_id);
                }
            }
            state.output_marks.shift_remove(&part_id);
        }

        OpenCodeHandledEvent::MessagePartDelta { message_id, part_id, field, delta, .. } => {
            if !takes_delta(state, &message_id, &part_id, &field, &delta) {
                return;
            }
            append_delta(state, &message_id, &part_id, delta, turn_id, raw, out, None);
        }

        OpenCodeHandledEvent::MessagePartUpdated { part, .. } => {
            let role = role_for_part(state, &part);

            if let OpenCodePart::StepFinish(step) = &part
                && turn_id.is_some()
                && state.turn_token_usage.is_some()
            {
                let counted = accumulate_step_part(state, step);
                emit_context_window(state, &counted, turn_id, raw, out);
            }

            take_background_result(state, &part, raw, out);

            match &part {
                OpenCodePart::Text(text_part) if role != Some(OpenCodeMessageRole::User) => {
                    let stored = retain_text_part(state, text_part);
                    if role == Some(OpenCodeMessageRole::Assistant) {
                        emit_text_delta(stored, turn_id, raw, out, None);
                    }
                }
                _ => clear_text_snapshot(state, &part),
            }

            if let OpenCodePart::Tool(tool) = &part {
                // Output first: a completion closes the call's output buffer.
                emit_command_output(state, tool, turn_id, raw, out, None);
                emit_tool_item(tool, turn_id, raw, out, None);
                if tool.tool == "task" {
                    // The parent's own row stays on the timeline; the child it names additionally becomes a roster task (§7.6).
                    link_child_from_task_part(state, tool, raw, out);
                }
            }
        }

        OpenCodeHandledEvent::PermissionAsked(request) => open_permission(state, &request, raw, out, OpenRequestOptions::default()),

        OpenCodeHandledEvent::PermissionReplied { request_id, reply, .. } => {
            resolve_request(state, &request_id);
            emit_terminal_permission(state, &request_id, Some(from_open_code_permission_reply(&reply)), Some(raw), out, false);
        }

        OpenCodeHandledEvent::QuestionAsked(request) => open_question(state, &request, raw, out, false),

        OpenCodeHandledEvent::QuestionReplied { request_id, answers, .. } => {
            resolve_request(state, &request_id);
            emit_terminal_question(state, &request_id, Some(&answers), Some(raw), out, false);
        }

        OpenCodeHandledEvent::QuestionRejected { request_id, .. } => {
            resolve_request(state, &request_id);
            emit_terminal_question(state, &request_id, None, Some(raw), out, false);
        }

        OpenCodeHandledEvent::TodoUpdated { todos, .. } => {
            if turn_id.is_none() {
                return;
            }
            let step = |todo: &OpenCodeTodo| RuntimePlanStep {
                step: match str16::trim(&todo.content) {
                    "" => "Task".to_owned(),
                    content => content.to_owned(),
                },
                status: match todo.status {
                    OpenCodeTodoStatus::Completed => RuntimePlanStepStatus::Completed,
                    OpenCodeTodoStatus::InProgress => RuntimePlanStepStatus::InProgress,
                    _ => RuntimePlanStepStatus::Pending,
                },
            };
            let plan = todos.iter().filter(|todo| todo.status != OpenCodeTodoStatus::Cancelled).map(step).collect();
            out.emit(on_turn(), RuntimeEventBody::TurnPlanUpdated(TurnPlanUpdatedPayload { explanation: None, plan }));
        }

        OpenCodeHandledEvent::CommandExecuted { name, arguments, .. } => {
            // Its `messageID` is the ASSISTANT message, not the client-minted user id (fixtures README observation 15): never match
            // admission on it.
            out.emit(
                on_turn(),
                RuntimeEventBody::ItemCompleted(ItemLifecyclePayload {
                    status: Some(RuntimeItemStatus::Completed),
                    title: Some(format!("/{name}")),
                    detail: arguments.filter(|arguments| !arguments.is_empty()),
                    ..ItemLifecyclePayload::new(CanonicalItemType::DynamicToolCall)
                }),
            );
        }

        OpenCodeHandledEvent::SessionStatus { status, .. } => match status {
            OpenCodeSessionStatus::Busy | OpenCodeSessionStatus::Retry { .. } => {
                // A run is going, whoever started it: the evidence a reply the host never started needs before it opens a turn
                // (`claim_reply`), and, after a Stop's idle, the end of the Stop's leftovers.
                state.parent_busy = true;
                end_interruption_at_new_run(state);
                if turn_id.is_some() {
                    out.signal(NormalizerSignal::StatusBusy);
                }
                if let OpenCodeSessionStatus::Retry { attempt, message } = status {
                    let message = format!("OpenCode retry {}: {}", attempt.unwrap_or(1), message.as_deref().unwrap_or("retrying"));
                    let detail = rt::json::get(raw, &["properties", "status"]).cloned();
                    out.emit(on_turn(), RuntimeEventBody::RuntimeWarning(RuntimeWarningPayload { message, detail, ..Default::default() }));
                }
            }
            OpenCodeSessionStatus::Idle => {
                state.parent_busy = false;
                state.abort_echo_expected = false;
                note_idle_after_interrupt(state);
                if turn_id.is_some() {
                    out.signal(NormalizerSignal::StatusIdle { raw: raw.clone() });
                }
            }
            OpenCodeSessionStatus::Other(_) => {}
        },

        OpenCodeHandledEvent::SessionIdle { .. } => {
            state.parent_busy = false;
            state.abort_echo_expected = false;
            note_idle_after_interrupt(state);
            // After an abort this is the ONLY idle signal: no `session.status` follows (fixtures README observation 6).
            if state.active_turn_id.is_some() {
                out.signal(NormalizerSignal::SessionIdle { raw: raw.clone() });
            }
        }

        OpenCodeHandledEvent::SessionError { error, .. } => {
            let message = session_error_message(error.as_ref());

            if is_abort_error(error.as_ref()) {
                // The Stop's own abort, answered on the stream: the Stop settles.
                if let Some(cancellation) = &state.cancellation {
                    let cancelled = &cancellation.borrow().turn_id;
                    if cancelled.is_none() || *cancelled == active_turn_id {
                        return;
                    }
                }
                if (state.interrupted_turn_id.is_some() || state.reconcile_idle_status) && !host_turn_since_interruption(state) {
                    return;
                }
                if state.abort_echo_expected {
                    // The run a new-run boundary took for live was the abort's after all: its error echoes that abort, once.
                    state.abort_echo_expected = false;
                    return;
                }
            }

            // One bad model produces THREE frames, two of them re-stating the same failure with the real class in front of it and a full
            // bun stack trace behind it (fixtures README observation 13). Collapse them on a key that ignores that class prefix, and keep
            // the FIRST (cleanest) text.
            let key = Some(dedupe_key(&message));
            if state.last_session_error_message == key {
                return;
            }
            state.last_session_error_message = key;

            out.signal(NormalizerSignal::TurnFailed { message: message.clone() });
            let (reason, resets_at) = session_error_failure(error.as_ref(), &out.now_iso()).unzip();
            out.emit(
                NormalizerEventBase { raw: Some(raw), ..Default::default() },
                RuntimeEventBody::RuntimeError(RuntimeErrorPayload {
                    detail: error,
                    reason,
                    resets_at: resets_at.flatten(),
                    ..RuntimeErrorPayload::new(message, RuntimeErrorClass::ProviderError)
                }),
            );
        }
    }
}

// --- Subagents ---

/// Which children [`close_live_child_agents`] closes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloseChildAgentsScope {
    #[default]
    All,
    /// A turn that FAILED on its own: only the runs that fail with it.
    Foreground,
}

/// §3.1: "a dead child never leaves a running turn": closes every live task with `task.completed {status: "stopped"}`, which the roster
/// folds to `interrupted` (§7.6). Called by `session.rs` before `session.exited`, and when a turn is interrupted or fails.
///
/// `Foreground` is a turn that FAILED on its own (a `session.error`, a rate limit): only the runs that fail with it close. A run in the
/// background outlives it (`outlives_failed_turn`): 1.18.32 cancels a background job only through `SessionRunState.cancel` (the abort a
/// Stop, a session stop or a failed admission sends), never because the turn that launched it failed. Closed, it read "interrupted"
/// while it worked, left the liveness a deploy's drain waits on, and its answer, when the job settled, found no run to be the result of.
/// It ends as any background run does: its own idle and answer, a Stop, the session's stop or the exit.
pub fn close_live_child_agents(
    state: &mut OpenCodeSessionState,
    ctx: &NormalizeContext,
    reason: Option<&str>,
    scope: CloseChildAgentsScope,
) -> Vec<RuntimeEvent> {
    let mut out = NormalizerEmitter::new(state, ctx);
    for agent in state.child_agents.values() {
        if !agent.borrow().completed && (scope == CloseChildAgentsScope::All || !outlives_failed_turn(state, agent)) {
            let agent = &mut *agent.borrow_mut();
            emit_task_completed(state, agent, RuntimeTaskCompletedStatus::Stopped, None, &mut out, reason);
            // The adapter's word, not the provider's: a run the abort never reached may report it goes on (`report_child_run`).
            agent.ended_by_adapter = true;
            agent.survival_check = None;
        }
    }
    out.events
}

/// A child session's title as the roster's name: OpenCode titles it `"<description> (@<agent> subagent)"`, and the agent rides as the
/// role.
fn child_agent_title(title: &str) -> String {
    let bare = re!(r"\s*\(@[^()]+ subagent\)\s*$", "u").replace(title, "");
    if bare.is_empty() { title.to_owned() } else { bare }
}

/// The linkage block. §4.2 requires it on **every** task row, not just `task.started`, so a client fold can rebuild an agent whose start
/// row aged out of activity retention.
///
/// `agent_kind` is deliberately absent: the host stamps it at ingestion and does not trust it from the provider. `task_type: "subagent"`
/// is what makes `classify_task_agent_kind` resolve it to `Agent`.
fn child_linkage(agent: &OpenCodeChildAgent) -> TaskAgentLinkage {
    TaskAgentLinkage {
        task_type: Some("subagent".into()),
        agent_id: Some(agent.session_id.clone()),
        title: agent.title.as_deref().map(child_agent_title),
        role: agent.role.clone(),
        model: agent.model.clone(),
        // The run's launch: the provider's call, or the adapter's own relaunch id.
        tool_use_id: agent.launch_id.clone().or_else(|| agent.tool_use_id.clone()),
        parent_agent_id: agent.parent_agent_id.clone(),
        ..Default::default()
    }
}

/// What a frame says of a child: [`ensure_child_agent`]'s `Partial<OpenCodeChildAgent>`.
#[derive(Default)]
struct ChildAgentSeed {
    parent_session_id: Option<String>,
    title: Option<String>,
    description: Option<String>,
    role: Option<String>,
    model: Option<String>,
    tool_use_id: Option<String>,
    parent_agent_id: Option<String>,
}

fn ensure_child_agent(state: &mut OpenCodeSessionState, session_id: &str, seed: ChildAgentSeed) -> Rc<RefCell<OpenCodeChildAgent>> {
    if let Some(existing) = state.child_agents.get(session_id) {
        // Later frames only ever enrich: the parent's `task` part carries the role, the model and the tool call, and arrives after
        // `session.created`.
        let agent = &mut *existing.borrow_mut();
        let enrich = |field: &mut Option<String>, value: Option<String>| {
            if value.is_some() {
                *field = value;
            }
        };
        enrich(&mut agent.title, seed.title);
        if let Some(description) = seed.description.filter(|description| !description.is_empty()) {
            agent.description = description;
        }
        enrich(&mut agent.role, seed.role);
        enrich(&mut agent.model, seed.model);
        // The launching call is set once, by the first part naming this child. A later call is a relaunch, which
        // `link_child_from_task_part` re-points explicitly, or not this run's at all (a stale frame, a second call on a live child):
        // adopting it here named the wrong call on every later row.
        if agent.tool_use_id.is_none() {
            agent.tool_use_id = seed.tool_use_id;
        }
        enrich(&mut agent.parent_agent_id, seed.parent_agent_id);
        return existing.clone();
    }
    let created = Rc::new(RefCell::new(OpenCodeChildAgent {
        session_id: session_id.to_owned(),
        parent_session_id: seed.parent_session_id.unwrap_or_else(|| state.open_code_session_id.clone()),
        description: seed.description.or_else(|| seed.title.clone()).unwrap_or_else(|| "Subagent".into()),
        title: seed.title,
        role: seed.role,
        model: seed.model,
        tool_use_id: seed.tool_use_id,
        parent_agent_id: seed.parent_agent_id,
        ..Default::default()
    }));
    state.child_agents.insert(session_id.to_owned(), created.clone());
    created
}

/// A row of the agent's own, on the turn running now.
fn on_agent<'a>(state: &'a OpenCodeSessionState, agent: &'a OpenCodeChildAgent, raw: Option<&'a Value>) -> NormalizerEventBase<'a> {
    NormalizerEventBase { turn_id: state.active_turn_id.as_deref(), agent_id: Some(&agent.session_id), raw, ..Default::default() }
}

/// `task.started` once per RUN (a relaunch, `link_child_from_task_part`, resets `started`), and every later row of the run is progress or
/// an update.
fn emit_task_started(state: &OpenCodeSessionState, agent: &mut OpenCodeChildAgent, raw: Option<&Value>, out: &mut NormalizerEmitter) {
    if agent.started {
        return;
    }
    agent.started = true;
    // Every agent's FIRST start names a launch (the relaunch contract): a child no `task` part this thread reads has named yet starts under
    // a stable one of its own, or the roster could never reopen its row. Only the start: a part read later names the provider's call, and
    // every row from then on names it (the timeline hides a launching call only behind an agent row that names it).
    let mut linkage = child_linkage(agent);
    let launch = linkage.tool_use_id.get_or_insert_with(|| format!("opencode-child:{}", agent.session_id));
    agent.start_launch_id = Some(launch.clone());
    // The run's prompt rides its start alone; no later row repeats it.
    let prompt = agent.prompt.take();
    out.emit(
        on_agent(state, agent, raw),
        RuntimeEventBody::TaskStarted(TaskStartedPayload {
            linkage,
            task_id: agent.session_id.clone(),
            description: Some(agent.description.clone()),
            is_backgrounded: None,
            prompt,
        }),
    );
}

/// What [`emit_task_progress`] says beside the agent's description.
#[derive(Default)]
struct TaskProgressExtra {
    summary: Option<String>,
    last_tool_name: Option<String>,
    status: Option<RuntimeTaskStatus>,
}

fn emit_task_progress(
    state: &OpenCodeSessionState,
    agent: &mut OpenCodeChildAgent,
    raw: &Value,
    out: &mut NormalizerEmitter,
    extra: TaskProgressExtra,
) {
    if agent.completed {
        return;
    }
    emit_task_started(state, agent, Some(raw), out);
    out.emit(
        on_agent(state, agent, Some(raw)),
        RuntimeEventBody::TaskProgress(TaskProgressPayload {
            linkage: child_linkage(agent),
            task_id: agent.session_id.clone(),
            description: agent.description.clone(),
            summary: extra.summary,
            last_tool_name: extra.last_tool_name,
            status: extra.status,
            ..Default::default()
        }),
    );
}

/// The child's usage alone. No description: a tick with one also rewrites the agent's one progress row (`activities.rs`), blanking its
/// last tool and its summary; the linkage carries the title.
fn emit_task_usage(
    state: &OpenCodeSessionState,
    agent: &mut OpenCodeChildAgent,
    usage: RuntimeTaskUsage,
    raw: &Value,
    out: &mut NormalizerEmitter,
) {
    if agent.completed {
        return;
    }
    emit_task_started(state, agent, Some(raw), out);
    out.emit(
        on_agent(state, agent, Some(raw)),
        RuntimeEventBody::TaskProgress(TaskProgressPayload {
            linkage: child_linkage(agent),
            task_id: agent.session_id.clone(),
            usage: Some(usage),
            ..Default::default()
        }),
    );
}

/// A non-terminal status patch; repeated identical statuses are dropped.
fn emit_task_status(
    state: &OpenCodeSessionState,
    agent: &mut OpenCodeChildAgent,
    status: RuntimeTaskStatus,
    raw: &Value,
    out: &mut NormalizerEmitter,
) {
    if agent.completed || agent.last_status == Some(status) {
        return;
    }
    emit_task_started(state, agent, Some(raw), out);
    agent.last_status = Some(status);
    out.emit(
        on_agent(state, agent, Some(raw)),
        RuntimeEventBody::TaskUpdated(TaskUpdatedPayload {
            linkage: child_linkage(agent),
            task_id: agent.session_id.clone(),
            status: Some(status),
            description: Some(agent.description.clone()),
            ..Default::default()
        }),
    );
}

fn emit_task_completed(
    state: &OpenCodeSessionState,
    agent: &mut OpenCodeChildAgent,
    status: RuntimeTaskCompletedStatus,
    raw: Option<&Value>,
    out: &mut NormalizerEmitter,
    summary: Option<&str>,
) {
    if agent.completed {
        return;
    }
    emit_task_started(state, agent, raw, out);
    agent.completed = true;
    push_task_completed(state, agent, status, raw, out, summary.filter(|summary| !summary.is_empty()));
}

/// A result for a run that already ended: one more `task.completed` of that run, the same linkage and the same `completed` its end had
/// (the child's own `session.idle` is the only thing that leaves a result pending), carrying the result. The roster fold keeps a settled
/// row's status and times and takes the result from a later completion (`roster.rs`, the `task.completed` arm), so it reopens nothing and
/// every reader still reads `completed`.
fn emit_task_result(
    state: &OpenCodeSessionState,
    agent: &OpenCodeChildAgent,
    raw: &Value,
    out: &mut NormalizerEmitter,
    result: Option<&str>,
) {
    if let Some(result) = result.filter(|result| !result.is_empty()) {
        push_task_completed(state, agent, RuntimeTaskCompletedStatus::Completed, Some(raw), out, Some(result));
    }
}

fn push_task_completed(
    state: &OpenCodeSessionState,
    agent: &OpenCodeChildAgent,
    status: RuntimeTaskCompletedStatus,
    raw: Option<&Value>,
    out: &mut NormalizerEmitter,
    summary: Option<&str>,
) {
    out.emit(
        on_agent(state, agent, raw),
        RuntimeEventBody::TaskCompleted(TaskCompletedPayload {
            linkage: child_linkage(agent),
            summary: summary.map(str::to_owned),
            ..TaskCompletedPayload::new(agent.session_id.clone(), status)
        }),
    );
}

/// What a rewind's closing rows say: the work ended with the branch it ran on.
pub const REWIND_LEFT_BEHIND_REASON: &str = "Stopped by a rewind.";

/// A rewind forks the session and leaves its children behind (`rollbackThread` in `session.rs`): their work belongs to the abandoned
/// branch, and once the thread is on the fork their frames, their ends included, are a foreign session's, which this adapter drops. Left
/// alone, a child still working stayed running in the roster, kept the liveness registry `working`, holding every code-only deploy's
/// drain until the session exited, and no later Stop could close it. So every call a child still has open is closed `failed`, then every
/// live run `stopped` ([`close_live_child_agents`]), each saying why: calls before tasks, as every teardown.
///
/// The runs' rows ride no turn (none runs at a rewind: the host refuses one mid-turn), so no revert drops them, however the host's
/// `thread.reverted` and these rows land against each other, and a relaunch's start rides no turn either. A call's closing row rides the
/// newest turn its rows rode that the rewind keeps (`dropped_turn_ids` names the ones it removes; a turnless row is kept): the timeline
/// keys a call's row by its turn. A call whose rows all ride removed turns gets none: the revert drops those rows whichever lands first,
/// and its closer could only survive as a lone failed row. (Without the host's list, from a caller that predates it, `dropped_turn_ids`
/// is empty and every call closes on its newest.)
pub fn close_child_work_left_behind(
    state: &mut OpenCodeSessionState,
    ctx: &NormalizeContext,
    reason: &str,
    dropped_turn_ids: &IndexSet<String>,
) -> Vec<RuntimeEvent> {
    let mut out = NormalizerEmitter::new(state, ctx);
    for agent in state.child_agents.values() {
        let mut agent = agent.borrow_mut();
        let agent_id = agent.session_id.clone();
        for (call_id, call) in agent.open_calls.iter().flatten() {
            let kept = call.turns.iter().rev().find(|turn| turn.as_ref().is_none_or(|turn| !dropped_turn_ids.contains(turn)));
            let Some(kept) = kept else { continue };
            out.emit(
                NormalizerEventBase { turn_id: kept.as_deref(), item_id: Some(call_id), agent_id: Some(&agent_id), ..Default::default() },
                RuntimeEventBody::ItemCompleted(ItemLifecyclePayload {
                    status: Some(RuntimeItemStatus::Failed),
                    title: Some(call.title.clone()),
                    detail: Some(reason.to_owned()),
                    agent_id: Some(agent_id.clone()),
                    data: Some(serde_json::json!({ "tool": call.tool, "toolUseId": call_id })),
                    ..ItemLifecyclePayload::new(call.item_type)
                }),
            );
        }
        if let Some(calls) = &mut agent.open_calls {
            calls.clear();
        }
    }
    let mut events = out.events;
    events.extend(close_live_child_agents(state, ctx, Some(reason), CloseChildAgentsScope::All));
    events
}

/// The server's word on a child whose run the adapter ended (`report_child_run`). Running (confirmed, unlike a Grok report: the Grok
/// adapter keeps its own end on a revival), the child is RELAUNCHED under the relaunch contract: a new `task.started` naming a NEW launch
/// id, `opencode-revive:<callID>:<n>` (`launch_id`), before any row of the reopened run. The roster reopens its row, clearing the
/// adapter's end and its summary; the liveness registry counts it again. The child is back in the adapter's live set, so a Stop or the
/// exit closes it `stopped` again. Its own idle and answer end it as they end any run, once, with its result, which, for a run the
/// provider still runs as the same job, still answers in the background if its launch did. (After a failed admission the session reads
/// `error`, which the roster takes for dead: the reopened row reads `interrupted` there until the session reads live, while liveness
/// counts it.) Not running: that report was a cancelled run's last frames.
///
/// A check the child's own idle made void writes nothing. `running` is also the answer when the server cannot say: a duplicate row costs
/// less than a deploy killing running work.
pub fn settle_child_survival(
    state: &mut OpenCodeSessionState,
    child_id: &str,
    check_id: i64,
    running: bool,
    ctx: &NormalizeContext,
) -> Vec<RuntimeEvent> {
    let Some(agent) = state.child_agents.get(child_id) else { return vec![] };
    let agent = &mut *agent.borrow_mut();
    if !agent.ended_by_adapter || agent.survival_check != Some(OpenCodeSurvivalCheck::Pending) || agent.survival_check_id != Some(check_id) {
        return vec![];
    }
    if !running {
        agent.survival_check = Some(OpenCodeSurvivalCheck::NotRunning);
        return vec![];
    }
    agent.survival_check = None;
    agent.ended_by_adapter = false;
    let mut out = NormalizerEmitter::new(state, ctx);
    let started = |agent: &OpenCodeChildAgent, linkage: TaskAgentLinkage| {
        RuntimeEventBody::TaskStarted(TaskStartedPayload {
            linkage,
            task_id: agent.session_id.clone(),
            description: Some(agent.description.clone()),
            ..Default::default()
        })
    };
    if agent.start_launch_id.is_none() {
        // Defensive, and unreachable today: every start this adapter writes names a launch (`emit_task_started` sets `start_launch_id`) and
        // its records never outlive the host, so it never meets a run of an older log: those are the host's first load's
        // (`legacyLaunchStarts`). Were a run's start to name none, the roster would reopen its row only on a CHANGED launch: a seed naming
        // the first run's own comes first (its call when a part has named it since, else the child's own launch id), which the roster reads
        // as a late delivery (the shape `legacyLaunchStarts` writes).
        let mut linkage = child_linkage(agent);
        linkage.tool_use_id.get_or_insert_with(|| format!("opencode-child:{}", agent.session_id));
        out.emit(on_agent(state, agent, None), started(agent, linkage));
    }
    let revivals = agent.revivals.unwrap_or(0) + 1;
    agent.revivals = Some(revivals);
    agent.launch_id = Some(format!("opencode-revive:{}:{revivals}", agent.tool_use_id.as_deref().unwrap_or(&agent.session_id)));
    agent.start_launch_id = agent.launch_id.clone();
    agent.completed = false;
    agent.last_status = None;
    agent.result_pending = false;
    out.emit(on_agent(state, agent, None), started(agent, child_linkage(agent)));
    out.events
}

/// Which frame of a child reports that its run goes on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildReport {
    /// Its session says `busy`.
    Status,
    /// A frame of a live run.
    Activity,
}

/// A child whose run the adapter ended itself reports that the run goes on. An end the adapter wrote is not the provider's word (Grok's
/// rule too), and a deploy must never kill running work. But a run the abort DID cancel sends such frames too, late (its last ones,
/// published before its cancel), and only the server can tell the two apart once the abort is over (README observation 29). So the report
/// asks it (`judgeChildSurvival` in `session.rs`, then [`settle_child_survival`]), once per question: while a check is pending nothing more
/// asks, and after the server said "not running" only a `busy` asks again: the leftovers of a cancelled run are many frames, a new run's
/// `busy` is one.
fn report_child_run(agent: &mut OpenCodeChildAgent, kind: ChildReport, out: &mut NormalizerEmitter) {
    if !agent.ended_by_adapter || agent.survival_check == Some(OpenCodeSurvivalCheck::Pending) {
        return;
    }
    if agent.survival_check == Some(OpenCodeSurvivalCheck::NotRunning) && kind == ChildReport::Activity {
        return;
    }
    agent.survival_check = Some(OpenCodeSurvivalCheck::Pending);
    let check_id = agent.survival_check_id.unwrap_or(0) + 1;
    agent.survival_check_id = Some(check_id);
    out.signal(NormalizerSignal::ChildReportsRun { child_id: agent.session_id.clone(), check_id });
}

/// The child said idle: whatever ran is over, and a check still in flight is void: a revival now would outlive the run it answers for
/// ([`settle_child_survival`] acts only on a check still pending). What reports after this idle is a new run's, and asks afresh, under a
/// new id.
fn note_child_idle(agent: &mut OpenCodeChildAgent) {
    if agent.ended_by_adapter {
        agent.survival_check = None;
    }
}

/// How far up its launchers [`outlives_failed_turn`] looks: grandchildren and theirs.
const MAX_LAUNCHER_DEPTH: usize = 8;

/// Whether `agent` runs in the background: its run's launching part answered in the background (`answers_in_background`), or it runs
/// inside an agent that does: a grandchild's launch sits in its parent's session, where this adapter reads no `task` part, so it is known
/// only by its `parent_agent_id`.
fn outlives_failed_turn(state: &OpenCodeSessionState, agent: &Rc<RefCell<OpenCodeChildAgent>>) -> bool {
    let mut current = Some(agent);
    for _depth in 0..MAX_LAUNCHER_DEPTH {
        let Some(agent) = current else { break };
        let agent = agent.borrow();
        if agent.answers_in_background {
            return true;
        }
        current = agent.parent_agent_id.as_ref().and_then(|parent| state.child_agents.get(parent));
    }
    false
}

/// Are any subagents still live? Feeds §6.4's `backgroundLiveness`.
pub fn has_live_child_agents(state: &OpenCodeSessionState) -> bool {
    state.child_agents.values().any(|agent| !agent.borrow().completed)
}

/// The parent's `task` tool part is where the child's identity lives: its `state.metadata.sessionId` names the child,
/// `state.input.subagent_type` its role, `state.input.description` its label and `callID` the tool call it belongs to. The **pending**
/// frame carries none of that: only `running` and later do. Its `running` frame is also where a child's run STARTS: the child's own
/// `session.created` comes just before it and emits nothing, so the start carries the launching call, the id the roster fold needs to tell
/// a later relaunch from a late delivery.
///
/// A `task` call with `task_id` resumes a child: it re-prompts the existing session with no `session.created`, and its `running` frame
/// names that child under a NEW call (fixtures README observation 26).
///
/// Its terminal frame carries the child's answer. The child's own `session.idle` ends the run just BEFORE it (fixture 12, lines 179-180),
/// so the part gives that end its result: one more `task.completed` of the run, once (`emit_task_result`, fixtures README observation 27);
/// a part that settles first ends the run itself, with the result.
fn link_child_from_task_part(state: &mut OpenCodeSessionState, part: &OpenCodeToolPart, raw: &Value, out: &mut NormalizerEmitter) {
    let of = |object: &Option<Map<String, Value>>, key: &str| object.as_ref()?.get(key)?.as_str().map(str::to_owned);
    let metadata = &part.state.metadata;
    let Some(child_id) = of(metadata, "sessionId").filter(|id| *id != state.open_code_session_id) else { return };
    add_related_session(state, &child_id);

    let status = &part.state.status;
    // A call that is not the one this child's run was launched by: another call than its known launch, or, for a child no part named before
    // its own frames started it, a call naming it as the task to RESUME (`task_id`), since the call that launches a child creates it and
    // names none. A live part of a call never seen before, on a SETTLED child, is a relaunch: the run reopens under the new call, and the
    // tail below emits its start (whose changed `toolUseId` is what reopens a terminal roster row) before any row of the new run. Anything
    // else is not this run's (a stale frame of an earlier call, or a second call on a child that is still working, which 1.18.32 hands to
    // the running job and answers at once) and emits no task row, so it can never end the run, nor is it ever taken for its launch.
    if let Some(known) = state.child_agents.get(&child_id) {
        let known = &mut *known.borrow_mut();
        let not_its_launch = match &known.tool_use_id {
            Some(launch) => *launch != part.call_id,
            None => resumed_task_id(part) == Some(child_id.as_str()),
        };
        if not_its_launch {
            let live = matches!(status, OpenCodeToolStatus::Pending | OpenCodeToolStatus::Running);
            let settled = known.completed || known.last_status == Some(RuntimeTaskStatus::Idle);
            let earlier = !remember_call(known, &part.call_id);
            if !live || !settled || earlier {
                return;
            }
            known.tool_use_id = Some(part.call_id.clone());
            known.started = false;
            known.completed = false;
            known.last_status = None;
            known.result_pending = false;
            known.pending_result = None;
            known.answers_in_background = false;
            // A new run, which the roster reopens for: nothing of the last one's end, and its rows name its own call.
            known.ended_by_adapter = false;
            known.survival_check = None;
            known.launch_id = None;
            known.prompt = None;
        }
    }

    let input = &part.state.input;
    let model = metadata.as_ref().and_then(|metadata| metadata.get("model"));
    let model = model.and_then(|model| Some(format!("{}/{}", get_str(model, &["providerID"])?, get_str(model, &["modelID"])?)));
    let parent_session_id = of(metadata, "parentSessionId").unwrap_or_else(|| state.open_code_session_id.clone());
    let seed = ChildAgentSeed {
        description: of(input, "description"),
        role: of(input, "subagent_type"),
        model,
        tool_use_id: Some(part.call_id.clone()),
        // A grandchild's parent is the intermediate agent, not the thread.
        parent_agent_id: Some(parent_session_id.clone()).filter(|parent| *parent != state.open_code_session_id),
        parent_session_id: Some(parent_session_id),
        title: None,
    };
    let agent = ensure_child_agent(state, &child_id, seed);
    let agent = &mut *agent.borrow_mut();
    remember_call(agent, &part.call_id);
    // What this part asked the run to do (fixture 12, line 142: the child's own first user message, line 145, repeats it and stays
    // dropped), for the run's start alone: the `pending` frame's input is empty, and a run that already started, before any part named it,
    // keeps its start as written.
    let prompt = of(input, "prompt").filter(|prompt| !str16::trim(prompt).is_empty());
    if !agent.started && prompt.is_some() {
        agent.prompt = prompt;
    }

    let completed = *status == OpenCodeToolStatus::Completed;
    if !completed && *status != OpenCodeToolStatus::Error {
        emit_task_progress(state, agent, raw, out, TaskProgressExtra { status: Some(RuntimeTaskStatus::Running), ..Default::default() });
        return;
    }
    let is_set = |key: &str| metadata.as_ref().and_then(|metadata| metadata.get(key)) == Some(&Value::Bool(true));
    // A call run in the BACKGROUND (`metadata.background: true`) completes at once while the child works on; the child's own
    // `session.idle` settles it, and this answer ("still working") is no run's result.
    if completed && is_set("background") {
        // Its answer comes as a prompt to the parent (`take_background_result`).
        agent.answers_in_background = true;
        return;
    }
    let text = if completed { part.state.output.as_deref().map(task_result_text) } else { part.state.error.as_deref() };
    // A call an abort cut (`metadata.interrupted`: 1.18.32's cleanup closes every open call "Tool execution aborted") stopped the run, it
    // did not fail it. And that is the parent's word on its call, not the child's on its run (a job the abort did not reach runs on), so it
    // is an end like the adapter's own close, which a report that the run goes on may undo (`report_child_run`), whichever of the two came
    // first.
    let cut = !completed && is_set("interrupted");
    if !agent.completed {
        let end = match (completed, cut) {
            (true, _) => RuntimeTaskCompletedStatus::Completed,
            (false, true) => RuntimeTaskCompletedStatus::Stopped,
            (false, false) => RuntimeTaskCompletedStatus::Failed,
        };
        emit_task_completed(state, agent, end, Some(raw), out, text);
        if cut {
            agent.ended_by_adapter = true;
            agent.survival_check = None;
        }
        return;
    }
    // The child's own idle ended the run first (fixture 12, lines 179-180): the part gives that end its result, and ends nothing itself.
    if agent.result_pending {
        agent.result_pending = false;
        emit_task_result(state, agent, raw, out, text);
    }
}

/// The child a `task` call resumes (its `task_id`), or nothing for a launch.
fn resumed_task_id(part: &OpenCodeToolPart) -> Option<&str> {
    part.state.input.as_ref()?.get("task_id")?.as_str()
}

/// What a [`task_envelope_of`] holds: the child it names, its summary line when it has one, and the text inside it.
struct TaskEnvelope<'a> {
    task_id: &'a str,
    summary: Option<&'a str>,
    text: &'a str,
}

/// The envelope the `task` tool wraps a child's answer in for the parent's model: `<task id="<child session>" state="…">`, an optional
/// `<summary>`, then the text inside `<task_result>` (`<task_error>` for a failure). Fixture 12 line 180 shows it on 1.18.5; 1.18.32's
/// `TaskTool` builds the same one (`Ur`, read from the source) for a part's output and for the answer it prompts a background run's parent
/// with. Nothing for any other shape.
fn task_envelope_of(output: &str) -> Option<TaskEnvelope<'_>> {
    let envelope = re!(concat!(
        r#"^<task id="(?<id>[^"\n]*)" state="[^"\n]*">\n"#,
        r"(?:<summary>(?<summary>[\s\S]*?)</summary>\n)?",
        r"<(?<tag>task_result|task_error)>\n(?<text>[\s\S]*)\n</\k<tag>>\n</task>\s*$",
    ));
    let found = envelope.exec(output)?;
    Some(TaskEnvelope { task_id: found.name("id")?, summary: found.name("summary"), text: found.name("text")? })
}

/// The call description a background answer's summary names (1.18.32 writes `Background task completed: <description>`, or `failed`, the
/// `task` call's own `description`), or nothing for a summary of any other shape.
fn background_summary(summary: &str) -> Option<&str> {
    re!(r"^Background task (?:completed|failed): (?<description>[\s\S]*)$").exec(summary)?.name("description")
}

/// What a child answered, out of its parent `task` part's output: the text inside the envelope ([`task_envelope_of`]), because the roster
/// shows what the child said, not how the tool wrapped it. An output of any other shape is the result as it stands, never dropped.
fn task_result_text(output: &str) -> &str {
    task_envelope_of(output).map_or(output, |envelope| envelope.text)
}

/// A background run's answer (fixtures README observation 27). 1.18.32's `TaskTool` answers a call it runs in the BACKGROUND at once,
/// "still working" (`metadata.background`), and when the child's job settles it prompts the session that called it with the answer
/// (`injectBackgroundResult`, read from the source, not captured): a user message whose one text part is `synthetic` and wraps the answer
/// in the envelope of [`task_envelope_of`], naming the child. That part is the run's result, as a foreground call's own completion is: the
/// run's end gets it once (`result_pending`; 1.18.32 publishes the child's `session.idle` before the job completes and the prompt is
/// written, so the end comes first) or, defensively, the answer coming before it, that end carries it (`pending_result`). Both are written
/// before any reply to the prompt opens a turn (`claim_reply` opens at the reply), so neither rides it. Only for a run whose launching part
/// answered in the background (`answers_in_background`), and only when the summary, where it names the call's description, names this
/// run's: an answer arriving after a relaunch is the earlier run's. A part that is not synthetic, or names no child of this thread, is
/// none. The prompt is still no message of the thread's: this adds the result and nothing else.
fn take_background_result(state: &OpenCodeSessionState, part: &OpenCodePart, raw: &Value, out: &mut NormalizerEmitter) {
    let OpenCodePart::Text(OpenCodeTextPart { r#type: OpenCodeTextPartType::Text, synthetic: true, text: Some(text), .. }) = part else { return };
    let Some(envelope) = task_envelope_of(text) else { return };
    let Some(agent) = state.child_agents.get(envelope.task_id) else { return };
    let agent = &mut *agent.borrow_mut();
    // Only a run whose launching part answered in the background takes one: an answer that reaches a foreground run is an earlier run's,
    // late. And one whose summary names another call's description is another run's.
    if !agent.answers_in_background {
        return;
    }
    if background_summary(envelope.summary.unwrap_or("")).is_some_and(|described| described != agent.description) {
        return;
    }
    if !agent.completed {
        agent.pending_result = Some(envelope.text.to_owned());
        return;
    }
    if agent.result_pending {
        agent.result_pending = false;
        emit_task_result(state, agent, raw, out, Some(envelope.text));
    }
}

/// Record a `task` call that named `agent` ([`OpenCodeChildAgent::seen_call_ids`]). Whether it is the first time.
fn remember_call(agent: &mut OpenCodeChildAgent, call_id: &str) -> bool {
    agent.seen_call_ids.get_or_insert_default().insert(call_id.to_owned())
}

/// Everything a child session emits that is not a permission or a question. The child's own text, tool calls and status become roster rows
/// plus `agentId`-stamped items; **no** child frame ever touches the parent's completion machines, its token accounting or its plan.
fn demux_child(
    state: &mut OpenCodeSessionState,
    event: OpenCodeHandledEvent,
    raw: &Value,
    child_session_id: &str,
    out: &mut NormalizerEmitter,
) {
    let active_turn_id = state.active_turn_id.clone();
    let turn_id = active_turn_id.as_deref();
    fn child(state: &mut OpenCodeSessionState, id: &str) -> Rc<RefCell<OpenCodeChildAgent>> {
        ensure_child_agent(state, id, ChildAgentSeed::default())
    }

    match event {
        OpenCodeHandledEvent::SessionCreated { ref info, .. } | OpenCodeHandledEvent::SessionUpdated { ref info, .. } => {
            let title = info.title.as_deref().map(str16::trim).filter(|title| !title.is_empty());
            // Read before `ensure_child_agent`, which writes the new title.
            let previous_title = state.child_agents.get(child_session_id).and_then(|agent| agent.borrow().title.clone());
            let seed = ChildAgentSeed {
                parent_session_id: info.parent_id.clone(),
                title: title.map(str::to_owned),
                role: info.extra.get("agent").and_then(Value::as_str).map(str::to_owned),
                parent_agent_id: info.parent_id.clone().filter(|parent| *parent != state.open_code_session_id),
                ..Default::default()
            };
            let agent = ensure_child_agent(state, child_session_id, seed);
            if matches!(event, OpenCodeHandledEvent::SessionCreated { .. }) {
                // No start yet: the parent's `task` part names this child in the `running` frame that follows (fixture 12, lines 141-142),
                // and the start it emits carries the launching call. A child no part ever names (a missed frame, a grandchild) still gets
                // its start, without that call, from whichever of its rows comes first.
                return;
            }
            // `session.updated` re-states an unchanged title on every recompute (observation 25), so only a real change of a title already
            // known is worth a progress row.
            if let (Some(title), Some(previous_title)) = (title, previous_title)
                && title != previous_title
            {
                let extra = TaskProgressExtra { summary: Some(title.to_owned()), ..Default::default() };
                emit_task_progress(state, &mut agent.borrow_mut(), raw, out, extra);
            }
        }

        OpenCodeHandledEvent::SessionDeleted { .. } => {
            if let Some(agent) = state.child_agents.get(child_session_id) {
                emit_task_completed(state, &mut agent.borrow_mut(), RuntimeTaskCompletedStatus::Stopped, Some(raw), out, None);
            }
        }

        OpenCodeHandledEvent::SessionStatus { status, .. } => {
            let agent = child(state, child_session_id);
            let agent = &mut *agent.borrow_mut();
            let running = matches!(status, OpenCodeSessionStatus::Busy | OpenCodeSessionStatus::Retry { .. });
            if running {
                report_child_run(agent, ChildReport::Status, out);
            } else {
                note_child_idle(agent);
            }
            emit_task_status(state, agent, if running { RuntimeTaskStatus::Running } else { RuntimeTaskStatus::Idle }, raw, out);
        }

        OpenCodeHandledEvent::SessionIdle { .. } => {
            // The child's terminal signal. Its parent `task` tool part settles right AFTER it (fixture 12, lines 179-180) and carries the
            // result text, which that part gives this run's end (`link_child_from_task_part`); a background run's answer comes as a prompt
            // to the parent instead (`take_background_result`), and one that came first rides this end.
            let agent = child(state, child_session_id);
            let agent = &mut *agent.borrow_mut();
            note_child_idle(agent);
            if !agent.completed {
                let result = agent.pending_result.take();
                emit_task_completed(state, agent, RuntimeTaskCompletedStatus::Completed, Some(raw), out, result.as_deref());
                agent.result_pending = result.is_none();
            }
        }

        OpenCodeHandledEvent::SessionError { error, .. } => {
            let agent = child(state, child_session_id);
            // An abort stops a run, it does not fail it (a Stop's abort reaching the child before the adapter's own close,
            // `close_live_child_agents`, included): the roster reads `interrupted`, as after that close.
            let aborted = is_abort_error(error.as_ref());
            let end = if aborted { RuntimeTaskCompletedStatus::Stopped } else { RuntimeTaskCompletedStatus::Failed };
            emit_task_completed(state, &mut agent.borrow_mut(), end, Some(raw), out, Some(&session_error_message(error.as_ref())));
        }

        OpenCodeHandledEvent::MessageUpdated { info, .. } => {
            state.message_role_by_id.insert(info.id.clone(), info.role);
            if info.role == OpenCodeMessageRole::User {
                state.text_parts_by_message_id.shift_remove(&info.id);
                return;
            }
            let agent = child(state, child_session_id);
            // A reply still being written: a frame of a live run.
            if !message_ended(&info) {
                report_child_run(&mut agent.borrow_mut(), ChildReport::Activity, out);
            }
            for part in state.text_parts_by_message_id.get_mut(&info.id).into_iter().flat_map(IndexMap::values_mut) {
                emit_text_delta(part, turn_id, raw, out, Some(child_session_id));
            }
        }

        OpenCodeHandledEvent::MessageRemoved { message_id, .. } => remove_message(state, &message_id),

        OpenCodeHandledEvent::MessagePartRemoved { message_id, part_id, .. } => {
            if let Some(parts) = state.text_parts_by_message_id.get_mut(&message_id) {
                parts.shift_remove(&part_id);
            }
            state.output_marks.shift_remove(&part_id);
        }

        OpenCodeHandledEvent::MessagePartDelta { message_id, part_id, field, delta, .. } => {
            if !takes_delta(state, &message_id, &part_id, &field, &delta) {
                return;
            }
            // Text being written: a frame of a live run.
            report_child_run(&mut child(state, child_session_id).borrow_mut(), ChildReport::Activity, out);
            append_delta(state, &message_id, &part_id, delta, turn_id, raw, out, Some(child_session_id));
        }

        OpenCodeHandledEvent::MessagePartUpdated { part, .. } => {
            let role = role_for_part(state, &part);

            // A grandchild's background answer is prompted into this child.
            take_background_result(state, &part, raw, out);

            // A child's `step-finish` tokens belong to the child, never to the parent turn's accumulator: they are a different session's
            // spend.
            match &part {
                OpenCodePart::Text(text_part) if role != Some(OpenCodeMessageRole::User) => {
                    if role == Some(OpenCodeMessageRole::Assistant) && text_part.time.and_then(|time| time.end).is_none() {
                        // A part still being written: a cleanup's closing copy carries its end.
                        report_child_run(&mut child(state, child_session_id).borrow_mut(), ChildReport::Activity, out);
                    }
                    let stored = retain_text_part(state, text_part);
                    if role == Some(OpenCodeMessageRole::Assistant) {
                        emit_text_delta(stored, turn_id, raw, out, Some(child_session_id));
                    }
                }
                _ => clear_text_snapshot(state, &part),
            }

            if let OpenCodePart::StepFinish(step) = &part
                && role != Some(OpenCodeMessageRole::User)
            {
                // The child's own spend, step by step: its roster usage. A part is restated as it settles, so it is kept by id, never added
                // twice.
                let agent = child(state, child_session_id);
                let agent = &mut *agent.borrow_mut();
                agent.step_tokens.get_or_insert_default().insert(step.id.clone(), step.tokens);
                if let Some(usage) = child_agent_usage(agent) {
                    emit_task_usage(state, agent, usage, raw, out);
                }
            }

            if let OpenCodePart::Tool(tool) = &part {
                let agent = child(state, child_session_id);
                let running = matches!(tool.state.status, OpenCodeToolStatus::Running | OpenCodeToolStatus::Pending);
                if matches!(tool.state.status, OpenCodeToolStatus::Completed | OpenCodeToolStatus::Error) {
                    agent.borrow_mut().finished_calls.get_or_insert_default().insert(tool.call_id.clone());
                }
                if running {
                    // A call under way: an aborted one's closing frame is an `error`.
                    report_child_run(&mut agent.borrow_mut(), ChildReport::Activity, out);
                }
                // Output first: a completion closes the call's output buffer.
                emit_command_output(state, tool, turn_id, raw, out, Some(child_session_id));
                emit_tool_item(tool, turn_id, raw, out, Some(child_session_id));
                note_child_call(&mut agent.borrow_mut(), tool, turn_id);
                if tool.tool == "task" {
                    // A child launching a subagent of its own: the call names the grandchild as the parent's parts name a child: its
                    // launch, its relaunches and its answer (`link_child_from_task_part`).
                    link_child_from_task_part(state, tool, raw, out);
                }
                if running {
                    let extra = TaskProgressExtra {
                        last_tool_name: Some(tool.tool.clone()),
                        summary: tool.state.title.clone(),
                        status: Some(RuntimeTaskStatus::Running),
                    };
                    emit_task_progress(state, &mut agent.borrow_mut(), raw, out, extra);
                }
            }
        }

        OpenCodeHandledEvent::TodoUpdated { todos, .. } => {
            // A child's todo list is its own plan, not the thread's. It rides the roster as a progress summary rather than overwriting
            // `turn.plan`.
            let agent = child(state, child_session_id);
            // A cancelled step counts in NEITHER the numerator nor the denominator: it is not done, and it is no longer planned. The parent
            // path drops cancelled rows from `turn.plan.updated` for the same reason; counting them as done read "2/3" for one completed,
            // one cancelled, one pending.
            let planned = todos.iter().filter(|todo| todo.status != OpenCodeTodoStatus::Cancelled).count();
            let done = todos.iter().filter(|todo| todo.status == OpenCodeTodoStatus::Completed).count();
            let extra = TaskProgressExtra { summary: Some(format!("{done}/{planned} steps done")), ..Default::default() };
            emit_task_progress(state, &mut agent.borrow_mut(), raw, out, extra);
        }

        OpenCodeHandledEvent::SessionCompacted { .. } | OpenCodeHandledEvent::CommandExecuted { .. } => {}

        // Request frames never reach here: they keep the parent path, because an approval belongs on the thread whichever session raised it.
        OpenCodeHandledEvent::PermissionAsked(_)
        | OpenCodeHandledEvent::PermissionReplied { .. }
        | OpenCodeHandledEvent::QuestionAsked(_)
        | OpenCodeHandledEvent::QuestionReplied { .. }
        | OpenCodeHandledEvent::QuestionRejected { .. } => {}
    }
}

// --- Helpers the demux leans on ---

/// A message frame saying its message is over: completed, or ended by an error (an abort's).
fn message_ended(info: &OpenCodeMessageInfo) -> bool {
    info.time.and_then(|time| time.completed).is_some() || info.extra.contains_key("error")
}

/// A part's role: a tool part of a message still unseen is the assistant's.
fn role_for_part(state: &OpenCodeSessionState, part: &OpenCodePart) -> Option<OpenCodeMessageRole> {
    let tool = matches!(part, OpenCodePart::Tool(_)).then_some(OpenCodeMessageRole::Assistant);
    message_role_for_part(state, part.message_id()).or(tool)
}

/// A removed message: its role, its text and its parts' output marks go.
fn remove_message(state: &mut OpenCodeSessionState, message_id: &str) {
    state.message_role_by_id.shift_remove(message_id);
    state.text_parts_by_message_id.shift_remove(message_id);
    drop_message_output_marks(state, message_id);
}

/// Whether a `message.part.delta` adds to an assistant's text. A snapshot of `None` is the guard, NOT an empty one: the opening snapshot
/// has `text: ""`, and dropping on emptiness would lose the first delta of every part (fixtures README observation 4).
fn takes_delta(state: &OpenCodeSessionState, message_id: &str, part_id: &str, field: &str, delta: &str) -> bool {
    let existing = state.text_parts_by_message_id.get(message_id).and_then(|parts| parts.get(part_id));
    existing.is_some_and(|existing| existing.text.is_some())
        && field == "text"
        && message_role_for_part(state, message_id) == Some(OpenCodeMessageRole::Assistant)
        && !delta.is_empty()
}

/// The stream a part's text goes out on: from the PART's type, since `field:"text"` deltas also carry `reasoning` parts (fixtures README
/// observation 4).
fn stream_kind_of(part: &OpenCodeTextPartState) -> RuntimeContentStreamKind {
    match part.r#type {
        OpenCodeTextPartType::Reasoning => RuntimeContentStreamKind::ReasoningText,
        OpenCodeTextPartType::Text => RuntimeContentStreamKind::AssistantText,
    }
}

/// Add a delta [`takes_delta`] let through to its part, and emit it.
#[allow(clippy::too_many_arguments)]
fn append_delta(
    state: &mut OpenCodeSessionState,
    message_id: &str,
    part_id: &str,
    delta: String,
    turn_id: Option<&str>,
    raw: &Value,
    out: &mut NormalizerEmitter,
    agent_id: Option<&str>,
) {
    let Some(existing) = state.text_parts_by_message_id.get_mut(message_id).and_then(|parts| parts.get_mut(part_id)) else { return };
    let mut next_text = existing.emitted_text.take().or_else(|| existing.text.take()).unwrap_or_default();
    next_text.push_str(&delta);
    existing.text.get_or_insert_default().clone_from(&next_text);
    existing.emitted_text = Some(next_text);
    out.emit(
        NormalizerEventBase { turn_id, item_id: Some(&existing.id), agent_id, raw: Some(raw), ..Default::default() },
        RuntimeEventBody::ContentDelta(ContentDeltaPayload::new(stream_kind_of(existing), delta)),
    );
}

/// A part that is no text any more, or a user's, loses its current snapshot but KEEPS `emitted_text`, so a later text PATCH still emits
/// only the suffix.
fn clear_text_snapshot(state: &mut OpenCodeSessionState, part: &OpenCodePart) {
    let previous = state.text_parts_by_message_id.get_mut(part.message_id()).and_then(|parts| parts.get_mut(part.id()));
    if let Some(previous) = previous {
        previous.text = None;
    }
}

fn retain_text_part<'a>(state: &'a mut OpenCodeSessionState, part: &OpenCodeTextPart) -> &'a mut OpenCodeTextPartState {
    let parts = state.text_parts_by_message_id.entry(part.message_id.clone()).or_default();
    let previous = parts.get_mut(&part.id);
    let (emitted_text, completed) = previous.map(|previous| (previous.emitted_text.take(), previous.completed)).unwrap_or_default();
    let next = OpenCodeTextPartState {
        id: part.id.clone(),
        message_id: part.message_id.clone(),
        r#type: part.r#type,
        time: part.time,
        text: part.text.clone(),
        emitted_text,
        completed,
    };
    parts.entry(part.id.clone()).insert_entry(next).into_mut()
}

fn emit_text_delta(
    part: &mut OpenCodeTextPartState,
    turn_id: Option<&str>,
    raw: &Value,
    out: &mut NormalizerEmitter,
    agent_id: Option<&str>,
) {
    let Some(text) = &part.text else { return };
    let merged = merge_open_code_assistant_text(part.emitted_text.as_deref(), text);
    // BOTH before emitting: the same bytes can never go out twice.
    part.emitted_text = Some(merged.latest_text.clone());
    part.text = Some(merged.latest_text.clone());
    let time = part.time.unwrap_or_default();
    let on_part = |at: Option<f64>| NormalizerEventBase {
        turn_id,
        item_id: Some(&part.id),
        agent_id,
        created_at: iso_from_epoch_ms(at),
        raw: Some(raw),
        ..Default::default()
    };
    if !merged.delta_to_emit.is_empty() {
        out.emit(on_part(time.start), RuntimeEventBody::ContentDelta(ContentDeltaPayload::new(stream_kind_of(part), merged.delta_to_emit)));
    }
    if part.r#type == OpenCodeTextPartType::Text && time.end.is_some() && !part.completed {
        out.emit(
            on_part(time.end),
            RuntimeEventBody::ItemCompleted(ItemLifecyclePayload {
                status: Some(RuntimeItemStatus::Completed),
                title: Some("Assistant message".into()),
                agent_id: agent_id.map(str::to_owned),
                detail: Some(merged.latest_text).filter(|text| !text.is_empty()),
                ..ItemLifecyclePayload::new(CanonicalItemType::AssistantMessage)
            }),
        );
        part.completed = true;
    }
}

/// The turn a reply belongs to, decided on the first frame of its assistant message: `parentID` names the prompt it answers, the newest
/// user message of the session's run (1.18.32's `MessageV2.latest`, read from the source).
///
/// A reply to a prompt the host sent, or to one a turn already claimed, is that turn's (`claimed_prompt_ids`). Any other prompt the SERVER
/// wrote: 1.18.32 answers a background `task` call by prompting the calling session with the child's answer (`injectBackgroundResult`,
/// fixtures README observation 27), through `SessionPrompt.prompt`, the path a `prompt_async` takes, and that prompt starts a run of its
/// own, the parent's reply, which no `/turn` ever opened. Its rows were turnless, and the thread read idle while the agent worked. So:
///
/// - While a turn runs, the reply is that turn's: the server answers a prompt that arrives mid-run in the same run
///   (`SessionRunState.ensureRunning` awaits a running run), so the turn claims it, and its steps count as the turn's own
///   (`prompt_message_ids`).
/// - While none runs, it opens one, the woken turn, named by the prompt, as a live turn is named by the prompt that opened it (a rewind
///   finds it again in `GET /session/:id/message`): [`open_turn`], `turn.started` before any row of the reply, and a `TurnWoken` signal for
///   the session's record. From there it is any turn: the session's idle (or error) settles it, a Stop aborts it, the session's stop closes
///   it, and a message the user sends meanwhile steers it: the server queues it into the same run. Only with a run behind it
///   (`parent_busy`): with none, no idle would ever settle it.
///
/// A compaction's summary (`summary: true`) answers no prompt of the conversation, so its prompt is claimed but never joins
/// `prompt_message_ids`: the summary call stays off the meter and the turn's usage, as it always has inside a turn the host started. While
/// no turn runs it is either the host's own `/compact` (`host_compacting`), which stays turnless, or a run's own (one a background answer
/// woke that found its context full and compacts before it replies: 1.18.32's `SessionPrompt.run`), which opens the woken turn there, named
/// by the compaction's prompt, so the thread reads working through the compaction; the reply to the prompt it goes on with then joins it as
/// any mid-run prompt does.
///
/// Only a reply BEGINNING: a message that already ended (a fork copies a session's messages whole: fixture 10) answers no running prompt,
/// and a rewind claims every prompt its fork copied (`rollbackThread`), so neither does a copy its dead run never completed. Output that
/// follows an interruption never reaches here (the demux drops it first), so it opens nothing either.
fn claim_reply(state: &mut OpenCodeSessionState, info: &OpenCodeMessageInfo, raw: &Value, out: &mut NormalizerEmitter) {
    let Some(prompt_id) = info.parent_id.as_deref().filter(|id| !id.is_empty()) else { return };
    if state.claimed_prompt_ids.contains(prompt_id) || info.time.and_then(|time| time.completed).is_some() {
        return;
    }
    let summary = info.summary == Some(Value::Bool(true));
    let count_steps = |state: &mut OpenCodeSessionState| {
        if let Some(usage) = state.turn_token_usage.as_mut().filter(|_| !summary) {
            usage.prompt_message_ids.insert(prompt_id.to_owned());
        }
    };
    if state.active_turn_id.is_some() {
        claim_prompt(state, prompt_id);
        count_steps(state);
        return;
    }
    if summary && state.host_compacting {
        claim_prompt(state, prompt_id);
        return;
    }
    // No run behind it, no turn: a reply beginning comes after its run's `busy` (`parent_busy`). Unclaimed, a later reply of a live run can
    // still open it.
    if !state.parent_busy {
        return;
    }
    claim_prompt(state, prompt_id);
    open_turn(state, prompt_id);
    count_steps(state);
    out.emit(
        NormalizerEventBase { turn_id: Some(prompt_id), raw: Some(raw), ..Default::default() },
        RuntimeEventBody::TurnStarted(TurnStartedPayload::default()),
    );
    out.signal(NormalizerSignal::TurnWoken { turn_id: prompt_id.to_owned() });
}

/// Decide whether an assistant message is this turn's, and flush the steps that were deferred while the answer was unknown. Returns the
/// steps it counted, so the caller can move the meter on them too: a step that resolved late is still a step of ours.
fn resolve_assistant_ownership(state: &mut OpenCodeSessionState, message_id: &str, parent_id: Option<&str>) -> Vec<OpenCodeStepUsage> {
    use OpenCodeAssistantOwnership::{Other, Owned, Unknown};
    let Some(usage) = &mut state.turn_token_usage else { return vec![] };
    let observed = match parent_id.filter(|id| !str16::trim(id).is_empty()) {
        None => Unknown,
        Some(id) if usage.prompt_message_ids.contains(id) => Owned,
        Some(_) => Other,
    };
    let prior = usage.assistant_ownership_by_message_id.get(message_id).copied();
    let ownership = prior.filter(|prior| *prior != Unknown).unwrap_or(observed);
    usage.assistant_ownership_by_message_id.insert(message_id.to_owned(), ownership);
    if ownership == Unknown {
        return vec![];
    }
    let steps = usage.unresolved_steps_by_message_id.shift_remove(message_id).unwrap_or_default();
    if ownership != Owned {
        return vec![];
    }
    steps.into_values().filter(|step| accumulate_step_usage(usage, step, None)).collect()
}

/// The owned steps this part contributed, so the caller can move the meter.
fn accumulate_step_part(state: &mut OpenCodeSessionState, part: &OpenCodeStepFinishPart) -> Vec<OpenCodeStepUsage> {
    use OpenCodeAssistantOwnership::{Owned, Unknown};
    let role = message_role_for_part(state, &part.message_id);
    let Some(usage) = &mut state.turn_token_usage else { return vec![] };
    let step = OpenCodeStepUsage { id: part.id.clone(), tokens: part.tokens };
    let ownership = usage.assistant_ownership_by_message_id.get(&part.message_id).copied();
    if ownership == Some(Owned) {
        return if accumulate_step_usage(usage, &step, part.cost) { vec![step] } else { vec![] };
    }
    if ownership == Some(Unknown) || (ownership.is_none() && role != Some(OpenCodeMessageRole::Assistant)) {
        usage.unresolved_steps_by_message_id.entry(part.message_id.clone()).or_default().insert(part.id.clone(), step);
    }
    vec![]
}

/// The context meter (§7.6). Each owned `step-finish` states the size of the context that model call carried, so the LAST one is the
/// window's occupancy; the running sum across the thread is "total processed".
///
/// A child session's steps never reach here (they are a different session's spend, fixtures README observation 19), and `maxTokens` is
/// emitted only when the server's catalogue actually named a `limit.context` for the thread's model. Without it the client degrades to a
/// bare count rather than drawing a ring against a guess.
fn emit_context_window(
    state: &mut OpenCodeSessionState,
    counted: &[OpenCodeStepUsage],
    turn_id: Option<&str>,
    raw: &Value,
    out: &mut NormalizerEmitter,
) {
    let mut used_tokens = 0;
    for step in counted {
        used_tokens = step_total_tokens(&step.tokens);
        state.processed_tokens = state.processed_tokens.saturating_add(used_tokens);
    }
    if used_tokens <= 0 {
        return;
    }
    let usage = ThreadTokenUsage {
        used_tokens,
        max_tokens: state.context_max_tokens,
        total_processed_tokens: Some(state.processed_tokens).filter(|processed| *processed > used_tokens),
        compacts_automatically: Some(true),
        ..Default::default()
    };
    out.emit(
        NormalizerEventBase { turn_id, raw: Some(raw), ..Default::default() },
        RuntimeEventBody::ThreadTokenUsageUpdated(ThreadTokenUsageUpdatedPayload { usage }),
    );
}

/// A tool part as its lifecycle row. A command's completion carries its final `output` in `data.result`, where both readers of a row's
/// whole output look (`storedCommandOutput`). When OpenCode cut that output itself (the shell keeps only the END past its limits, behind a
/// note naming the file that holds all of it; the generic cut any other command-named tool goes through, an MCP server's, keeps the HEAD,
/// its note at the end: [`is_cut_final_output`]) the completion says so (`truncated`, as Codex marks the head it bounded): the MCP's
/// `read_tool_output` then reads the call's streamed join first, as the GUI's viewer does, and answers the kept part as the command's
/// output, only a part of it, when no join answers.
fn emit_tool_item(part: &OpenCodeToolPart, turn_id: Option<&str>, raw: &Value, out: &mut NormalizerEmitter, agent_id: Option<&str>) {
    let state = &part.state;
    let item_type = CanonicalItemType::from(to_tool_lifecycle_item_type(&part.tool));
    let completed = state.status == OpenCodeToolStatus::Completed;
    let is_command = item_type == CanonicalItemType::CommandExecution;
    let cut = completed && is_command && state.output.as_deref().is_some_and(is_cut_final_output);

    let mut data = Map::new();
    let mut set = |key: &str, value: Option<Value>| data.extend(value.map(|value| (key.to_owned(), value)));
    set("tool", Some(part.tool.as_str().into()));
    set("toolUseId", Some(part.call_id.as_str().into()));
    set("state", Some(state.raw.clone().into()));
    set("command", state.input.as_ref().and_then(|input| input.get("command")).filter(|command| command.is_string()).cloned());
    if item_type == CanonicalItemType::FileChange {
        set("input", state.raw.get("input").cloned());
    }
    if completed && (is_command || item_type == CanonicalItemType::McpToolCall) {
        set("result", state.raw.get("output").cloned());
    }

    let payload = ItemLifecyclePayload {
        status: Some(match state.status {
            OpenCodeToolStatus::Error => RuntimeItemStatus::Failed,
            OpenCodeToolStatus::Completed => RuntimeItemStatus::Completed,
            _ => RuntimeItemStatus::InProgress,
        }),
        title: Some(tool_item_title(part)),
        detail: tool_detail(part),
        agent_id: agent_id.map(str::to_owned),
        data: Some(data.into()),
        truncated: cut.then_some(true),
        ..ItemLifecyclePayload::new(item_type)
    };
    out.emit(
        NormalizerEventBase {
            turn_id,
            item_id: Some(&part.call_id),
            agent_id,
            created_at: tool_created_at(part),
            raw: Some(raw),
            ..Default::default()
        },
        match state.status {
            OpenCodeToolStatus::Pending => RuntimeEventBody::ItemStarted(payload),
            OpenCodeToolStatus::Completed | OpenCodeToolStatus::Error => RuntimeEventBody::ItemCompleted(payload),
            _ => RuntimeEventBody::ItemUpdated(payload),
        },
    );
}

/// A tool part's row title: its own once it runs, else the tool's name.
fn tool_item_title(part: &OpenCodeToolPart) -> String {
    let own = match part.state.status {
        OpenCodeToolStatus::Running | OpenCodeToolStatus::Completed => part.state.title.as_ref(),
        _ => None,
    };
    own.unwrap_or(&part.tool).clone()
}

/// Keep a child's call open on its record while its frames say it runs, and drop it at its terminal frame
/// ([`OpenCodeChildAgent::open_calls`]): what a rewind closes when it leaves the child behind.
fn note_child_call(agent: &mut OpenCodeChildAgent, part: &OpenCodeToolPart, turn_id: Option<&str>) {
    if matches!(part.state.status, OpenCodeToolStatus::Completed | OpenCodeToolStatus::Error) {
        if let Some(calls) = &mut agent.open_calls {
            calls.shift_remove(&part.call_id);
        }
        return;
    }
    let calls = agent.open_calls.get_or_insert_default();
    // Re-inserted, so the oldest is the one the cap drops.
    let mut turns = calls.shift_remove(&part.call_id).map(|call| call.turns).unwrap_or_default();
    turns.retain(|seen| seen.as_deref() != turn_id);
    turns.push(turn_id.map(str::to_owned));
    let call = OpenCodeOpenCall {
        tool: part.tool.clone(),
        item_type: to_tool_lifecycle_item_type(&part.tool).into(),
        title: tool_item_title(part),
        turns,
    };
    calls.insert(part.call_id.clone(), call);
    if calls.len() > OPEN_CALLS_PER_CHILD_MAX {
        calls.shift_remove_index(0);
    }
}

/// How many running command parts keep an output mark at once. Settled parts drop theirs, so only a part whose settle never reached the
/// demux (an interrupted turn's suppressed tail, a stream gap) can pile up here.
const OUTPUT_MARKS_CAP: usize = 64;

/// A command's output, as it grows (fixtures README observation 28). Each `running` frame of a command-like part restates everything
/// printed so far in `state.metadata.output`, which reached nobody: the item row carries it only inside `data.state`, and the wire slimmer
/// drops it there, so only the completion ever showed output. Each frame now becomes a `command_output` delta of just what it adds
/// ([`advance_output_mark`]), on the call's own item and under the call's owner: the chunks ingestion joins onto the call's row, whose
/// output they then are, settled too.
///
/// So the part's completion appends what its final `output` holds past them ([`final_output_remainder`]: a timeout's or an abort's note,
/// output the running frames never carried), called BEFORE the completion's own item event, which closes the call's output buffer. A stream
/// that showed nothing gets nothing: the completion's own output is what its row shows. An errored part has no final output, and its error
/// stays the completion's. Either way the part's mark goes.
fn emit_command_output(
    state: &mut OpenCodeSessionState,
    part: &OpenCodeToolPart,
    turn_id: Option<&str>,
    raw: &Value,
    out: &mut NormalizerEmitter,
    agent_id: Option<&str>,
) {
    let marks = &mut state.output_marks;
    let mut push = |delta: String| {
        if !delta.is_empty() {
            out.emit(
                NormalizerEventBase { turn_id, item_id: Some(&part.call_id), agent_id, raw: Some(raw), ..Default::default() },
                RuntimeEventBody::ContentDelta(ContentDeltaPayload::new(RuntimeContentStreamKind::CommandOutput, delta)),
            );
        }
    };
    match part.state.status {
        OpenCodeToolStatus::Completed | OpenCodeToolStatus::Error => {
            let shown = marks.shift_remove(&part.id).map(|mark| mark.value).filter(|shown| !shown.is_empty());
            let r#final = part.state.output.as_deref().filter(|_| part.state.status == OpenCodeToolStatus::Completed);
            if let (Some(shown), Some(r#final)) = (shown, r#final) {
                push(final_output_remainder(&shown, r#final));
            }
        }
        OpenCodeToolStatus::Running => {
            let output = part.state.metadata.as_ref().and_then(|metadata| metadata.get("output")).and_then(Value::as_str);
            let Some(output) = output else { return };
            if to_tool_lifecycle_item_type(&part.tool) != ToolLifecycleItemType::CommandExecution {
                return;
            }
            // Written last, so the cap drops the mark written longest ago: a settle that never came, not a command still printing.
            let shown = marks.shift_remove(&part.id).map(|mark| mark.value).unwrap_or_default();
            let advanced = advance_output_mark(&shown, output);
            marks.insert(part.id.clone(), OpenCodeOutputMark { message_id: part.message_id.clone(), value: advanced.mark });
            while marks.len() > OUTPUT_MARKS_CAP {
                marks.shift_remove_index(0);
            }
            push(advanced.chunk);
        }
        _ => {}
    }
}

/// A removed message's parts keep no output mark.
fn drop_message_output_marks(state: &mut OpenCodeSessionState, message_id: &str) {
    state.output_marks.retain(|_, mark| mark.message_id != message_id);
}

// --- Requests ---

/// Whether a request arriving now waits for the server's word on its asker before anything is shown or answered: an interrupt is under way
/// (a Stop from its first step, the withdrawal of the parked cards, which comes before its abort; a failed admission's abort:
/// `interrupting`) or one ended and no run since has said `busy` (`interruption_lingers`).
///
/// The abort a Stop sends ends every asker it reaches (1.18.32's `SessionRunState.cancel` cancels every job the session launched,
/// children's children included, and interrupts its run, and an interrupted `Permission.ask` / `Question.ask` drops its request with no
/// event: read from the source, fixtures README observation 29), but an ask it ended can still reach the stream after the Stop, and a run
/// it never reached asks from a live asker: the prompt a background answer injects after it, which starts the parent again, or a child
/// whose run it did not cancel. The first must write no card, and is released on the wire; the second must be shown, or it waits for good.
/// Only the server can tell them apart.
fn holds_requests(state: &OpenCodeSessionState) -> bool {
    state.interrupting || state.cancellation.is_some() || interruption_lingers(state)
}

/// Hold a request for `judgeHeldRequest`; a repeated frame of it adds nothing meanwhile.
fn hold_request(state: &mut OpenCodeSessionState, held: OpenCodeHeldRequest, raw: &Value, out: &mut NormalizerEmitter) {
    state.resolved_request_ids.insert(held.request_id().to_owned());
    state.held_request_ids.insert(held.request_id().to_owned());
    out.signal(NormalizerSignal::RequestAfterInterrupt { held, raw: raw.clone() });
}

/// Show a held request whose asker still waits: the card (with full access the `once`) it would have had, on the turn running now if one
/// does (a child's question on none, `question_turn_id`). Called by `session.rs` once the server has answered (`judgeHeldRequest`).
pub fn open_held_request(state: &mut OpenCodeSessionState, held: &OpenCodeHeldRequest, raw: &Value, ctx: &NormalizeContext) -> NormalizeResult {
    let mut out = NormalizerEmitter::new(state, ctx);
    state.resolved_request_ids.shift_remove(held.request_id());
    match held {
        OpenCodeHeldRequest::Permission { request, card_only } => {
            open_permission(state, request, raw, &mut out, OpenRequestOptions { judged: true, card_only: *card_only });
        }
        OpenCodeHeldRequest::Question { request } => open_question(state, request, raw, &mut out, true),
    }
    out.into_result()
}

/// The card for an ask full access could not answer (`autoReplyOnce` in `session.rs`): the supervised path's own, never a second `once`,
/// and, after an interrupt, held for the server's word like any request.
pub fn open_permission_card(
    state: &mut OpenCodeSessionState,
    request: &OpenCodePermissionRequest,
    raw: &Value,
    ctx: &NormalizeContext,
) -> NormalizeResult {
    let mut out = NormalizerEmitter::new(state, ctx);
    open_permission(state, request, raw, &mut out, OpenRequestOptions { judged: false, card_only: true });
    out.into_result()
}

/// How [`open_permission`] opens.
#[derive(Clone, Copy, Default)]
struct OpenRequestOptions {
    /// The server has said the asker still waits.
    judged: bool,
    /// Full access already tried to answer it.
    card_only: bool,
}

fn open_permission(
    state: &mut OpenCodeSessionState,
    request: &OpenCodePermissionRequest,
    raw: &Value,
    out: &mut NormalizerEmitter,
    options: OpenRequestOptions,
) {
    if state.resolved_request_ids.contains(&request.id) || state.pending_permissions.contains_key(&request.id) {
        return;
    }
    if !options.judged && holds_requests(state) {
        hold_request(state, OpenCodeHeldRequest::Permission { request: request.clone(), card_only: options.card_only }, raw, out);
        return;
    }
    if state.runtime_mode == RuntimeMode::FullAccess && !options.card_only {
        // §4.3: auto-answer `once`, NEVER `always`. An `always` grant is stored per directory and would silently widen every supervised
        // thread sharing this server (fixtures README observation 10 proves it across sessions).
        state.resolved_request_ids.insert(request.id.clone());
        state.auto_replied_request_ids.insert(request.id.clone());
        out.signal(NormalizerSignal::AutoReplyPermission { request: request.clone(), raw: raw.clone() });
        return;
    }
    state.auto_replied_request_ids.shift_remove(&request.id);
    state.pending_permissions.insert(request.id.clone(), request.clone());
    // A child session's request (a `task` subagent): the roster's id for it is the child's session id, and a message sent over the card is
    // its answer.
    let requesting_agent_id = Some(&request.session_id).filter(|id| state.child_agents.contains_key(*id)).cloned();
    let mut args = Map::new();
    let mut set = |key: &str, value: Option<Value>| args.extend(value.map(|value| (key.to_owned(), value)));
    set("metadata", request.metadata.clone().map(Value::from));
    set("always", request.always.clone().map(Value::from));
    set("tool", request.tool.as_ref().map(rt::json::to_value));
    set("permission", Some(request.permission.as_str().into()));
    set("patterns", Some(request.patterns.clone().into()));
    out.emit(
        NormalizerEventBase {
            turn_id: state.active_turn_id.as_deref(),
            request_id: Some(&request.id),
            raw: Some(raw),
            ..Default::default()
        },
        RuntimeEventBody::RequestOpened(RequestOpenedPayload {
            requesting_agent_id,
            detail: Some(permission_detail(request)),
            options: Some(approval_options_for(request)),
            args: Some(args.into()),
            // The provider is blocked waiting on a reply: it must be answered or cancelled, never dismissed (§4.2).
            ..RequestOpenedPayload::new(map_permission_to_request_type(&request.permission), false)
        }),
    );
}

/// `judged`: the server has said the asker still waits.
fn open_question(state: &mut OpenCodeSessionState, request: &OpenCodeQuestionRequest, raw: &Value, out: &mut NormalizerEmitter, judged: bool) {
    if state.resolved_request_ids.contains(&request.id) || state.pending_questions.contains_key(&request.id) {
        return;
    }
    if !judged && holds_requests(state) {
        hold_request(state, OpenCodeHeldRequest::Question { request: request.clone() }, raw, out);
        return;
    }
    state.pending_questions.insert(request.id.clone(), request.clone());
    out.emit(
        NormalizerEventBase {
            turn_id: question_turn_id(state, Some(request)),
            request_id: Some(&request.id),
            raw: Some(raw),
            ..Default::default()
        },
        RuntimeEventBody::UserInputRequested(UserInputRequestedPayload {
            questions: normalize_questions(request),
            // The `question` tool blocks the turn until it is answered or rejected, so this is a protocol reply, not a message: hence not
            // dismissible.
            dismissible: false,
            ..Default::default()
        }),
    );
}

/// The turn a question's rows ride. A child session's question rides none (Codex's and Grok's `questionTurnId` rule): a turn's end
/// dismisses every question on it in the log only (`settleStrandedQuestions`), and a background child outlives the parent's turn, so
/// riding it, the child's card was swept at the parent's turn end while the child still waited on the answer. Its resolution rides the same
/// (none): a rewind drops a row by its turn, and a resolution on a turn its question does not ride would reopen the card. The parent's own
/// questions ride its open turn; approvals stay on it too.
fn question_turn_id<'a>(state: &'a OpenCodeSessionState, request: Option<&OpenCodeQuestionRequest>) -> Option<&'a str> {
    let of_child = request.is_some_and(|request| request.session_id != state.open_code_session_id);
    state.active_turn_id.as_deref().filter(|_| !of_child)
}

fn resolve_request(state: &mut OpenCodeSessionState, request_id: &str) {
    state.resolved_request_ids.insert(request_id.to_owned());
    state.request_relation_retries.shift_remove(request_id);
}

/// Close a permission's card, once. `withdrawn`: nobody answered the card (the session's own settle: a Stop, an interrupt, a rewind, the
/// server's death) rejected it, so ingestion writes "Request cancelled" / "Question cancelled" ([`emit_terminal_question`]).
pub fn emit_terminal_permission(
    state: &mut OpenCodeSessionState,
    request_id: &str,
    decision: Option<ApprovalDecision>,
    raw: Option<&Value>,
    out: &mut NormalizerEmitter,
    withdrawn: bool,
) {
    if state.emitted_terminal_request_ids.contains(request_id) {
        return;
    }
    if state.auto_replied_request_ids.shift_remove(request_id) || state.held_request_ids.shift_remove(request_id) {
        // Full access answered this itself, or it was answered while held for the server's word on its asker: nothing was ever shown to
        // the user.
        state.emitted_terminal_request_ids.insert(request_id.to_owned());
        return;
    }
    let request = state.pending_permissions.shift_remove(request_id);
    state.emitted_terminal_request_ids.insert(request_id.to_owned());
    let request_type = request.map_or(CanonicalRequestType::Unknown, |request| map_permission_to_request_type(&request.permission));
    out.emit(
        NormalizerEventBase { turn_id: state.active_turn_id.as_deref(), request_id: Some(request_id), raw, ..Default::default() },
        RuntimeEventBody::RequestResolved(RequestResolvedPayload { decision, withdrawn, ..RequestResolvedPayload::new(request_type) }),
    );
}

/// Close a question's card, once: `answers` in the order of its questions, `None` for a question nobody answered.
pub fn emit_terminal_question(
    state: &mut OpenCodeSessionState,
    request_id: &str,
    answers: Option<&[Vec<String>]>,
    raw: Option<&Value>,
    out: &mut NormalizerEmitter,
    withdrawn: bool,
) {
    if state.emitted_terminal_request_ids.contains(request_id) {
        return;
    }
    if state.held_request_ids.shift_remove(request_id) {
        // Answered while held for the server's word on its asker: never shown.
        state.emitted_terminal_request_ids.insert(request_id.to_owned());
        return;
    }
    let request = state.pending_questions.shift_remove(request_id);
    state.emitted_terminal_request_ids.insert(request_id.to_owned());
    let mut resolved = Map::new();
    if let (Some(answers), Some(request)) = (answers, &request) {
        resolved.extend(request.questions.iter().enumerate().map(|(index, question)| {
            let answer = answers.get(index).map(|answer| answer.join(", ")).unwrap_or_default();
            (open_code_question_id(index, &question.header), answer.into())
        }));
    }
    out.emit(
        NormalizerEventBase { turn_id: question_turn_id(state, request.as_ref()), request_id: Some(request_id), raw, ..Default::default() },
        RuntimeEventBody::UserInputResolved(UserInputResolvedPayload { answers: resolved, withdrawn }),
    );
}

#[cfg(test)]
#[path = "normalize_test.rs"]
mod normalize_test;
