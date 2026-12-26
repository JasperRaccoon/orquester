//! Port of apps/daemon/src/agent-host/adapters/grok/tool-calls.ts
//!
//! Grok adapter: tool calls: a call's frames coalesced into its item rows (§4.2), a finished call never started again, and the
//! one-call close the adapter writes itself (a Stop, a steer's cancel, the session's end, a subagent's end). A call's answer may
//! start or end background work: a `spawn_subagent` call is a roster agent (`subagents.rs`); a shell, a monitor, a poll or a kill
//! answer is `background_tasks.rs`'s; and a plan-mode write proposes the plan card. `normalize.rs` routes `tool_call` and
//! `tool_call_update` here, the parent session's and a child session's alike.
use super::background_tasks::{PARENT_SCOPE, TaskEndSource, TaskScope, background_from_tool_call};
use super::normalizer_state::{
    ACP_RAW_SOURCE, GrokNormalizerState, ProposedPlan, event, event_with_item, evict_oldest, owned_event, raw_frame,
};
use super::segments::{close_assistant_segment, close_child_segments};
use super::session_tools::{GrokToolCallView, is_grok_session_tool_call};
use super::subagents::{ChildSession, GROK_TOOL_NAMESPACE, SPAWN_SUBAGENT_TOOL, subagent_from_tool_call};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{ToolCallStatus, ToolCallUpdate};
use orq_adapter_grok_1::agent_host::adapters::grok::plan::{
    PlanToolCallInput, PlanToolCallView, next_plan_mode_active, plan_markdown_from_tool_call,
};
use orq_adapter_grok_1::agent_host::adapters::grok::tool_output::{
    ToolCallSnapshot, ToolEmissionInput, acp_kind_from_vendor_kind, bound_raw_output, bound_tool_content, decide_tool_emission,
    extract_tool_command, item_type_from_tool_kind, normalize_tool_kind, tool_content_text, tool_progress_length,
};
use orq_adapter_grok_1::agent_host::adapters::grok::xai_meta::xai_tool_meta;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    GROK_USE_TOOL_NAME, ItemLifecyclePayload, RuntimeEvent, RuntimeEventBody, RuntimeEventRaw, RuntimeItemStatus, ToolLifecycleItemType,
    TurnProposedCompletedPayload,
};
use rt::str16;
use serde_json::{Map, Value};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

/// A subagent's own call: its child session made it, and the turn it rides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOwner {
    pub agent_id: String,
    /// The turn live when the call's FIRST frame arrived, absent between parent turns, for every row of the call (AGENTS.md, "Agent
    /// rows must survive resumes and retention", rule 6).
    pub turn_id: Option<String>,
}

/// A live call. Built whole from each frame and the track before it, then never changed.
#[derive(Clone, Debug)]
pub struct ToolTrack {
    /// What emission is decided on (reached by deref).
    pub snapshot: ToolCallSnapshot,
    pub tool_call_id: String,
    pub kind: Option<String>,
    pub raw_input: Option<Value>,
    pub item_type: ToolLifecycleItemType,
    pub started: bool,
    pub last_emitted_progress_length: Option<i64>,
    pub skipped_since_emit: i64,
    /// The call is the CLI's own `spawn_subagent` (`_meta["x.ai/tool"]` names it in the `grok_build` namespace). Remembered from the
    /// frame that said so: the completion drops the vendor block altogether.
    pub spawns_subagent: bool,
    /// The call is the CLI's own `use_tool` meta-tool (an MCP call by its qualified catalog key in `rawInput.tool_name`). Remembered
    /// as [`spawns_subagent`](Self::spawns_subagent) is, and the row's `vendorTool` keeps naming it.
    pub uses_tool: bool,
    /// A subagent's own call; `None` for a parent's.
    pub owned: Option<ToolOwner>,
}

impl Deref for ToolTrack {
    type Target = ToolCallSnapshot;
    fn deref(&self) -> &ToolCallSnapshot {
        &self.snapshot
    }
}

impl DerefMut for ToolTrack {
    fn deref_mut(&mut self) -> &mut ToolCallSnapshot {
        &mut self.snapshot
    }
}

/// Who wrote a finished call's end: the CLI, or the adapter's own close (`GrokNormalizer::fail_open_tools`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinishedCall {
    pub item_type: ToolLifecycleItemType,
    pub by: TaskEndSource,
}

/// How many finished call ids the normaliser remembers, oldest forgotten first. A finished call's track is dropped (a long session
/// would otherwise keep one per call), so this is what tells a late frame of a finished call from a new call's first one. The bound
/// is memory only: a resend arriving a thousand calls later has never been seen.
const FINISHED_CALLS_REMEMBERED: usize = 1_024;

/// `None` for a status this build does not know.
fn item_status(status: &ToolCallStatus) -> Option<RuntimeItemStatus> {
    match status {
        ToolCallStatus::Pending | ToolCallStatus::InProgress => Some(RuntimeItemStatus::InProgress),
        ToolCallStatus::Completed => Some(RuntimeItemStatus::Completed),
        ToolCallStatus::Failed => Some(RuntimeItemStatus::Failed),
        ToolCallStatus::Other(_) => None,
    }
}

/// `completed` or `failed`.
pub fn is_terminal_tool_status(status: Option<&ToolCallStatus>) -> bool {
    matches!(status, Some(ToolCallStatus::Completed | ToolCallStatus::Failed))
}

/// The `session/update` variant a call's frame came as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolCallFrame {
    ToolCall,
    ToolCallUpdate,
}

impl ToolCallFrame {
    /// Its `sessionUpdate`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToolCall => "tool_call",
            Self::ToolCallUpdate => "tool_call_update",
        }
    }
}

/// One frame of a call, the parent session's (`owner: None`) or a child session's. `params` is the whole notification, the `raw`
/// payload of its rows.
pub fn tool_call(
    state: &GrokNormalizerState,
    update: &ToolCallUpdate,
    params: &Value,
    method: ToolCallFrame,
    owner: Option<&ChildSession>,
) -> Vec<RuntimeEvent> {
    let tool_call_id = update.tool_call_id.as_str();
    if str16::trim(tool_call_id).is_empty() {
        return Vec::new();
    }

    let previous = state.tools.borrow().get(tool_call_id).cloned();
    let previous = previous.as_deref();
    let update_status = update.status.as_ref().and_then(Option::as_ref);
    // A frame of a call that already FINISHED has no lifecycle left to report. Emitted, a status-less one opened the call again as a new
    // `item.started` and re-registered it as live, and the exit sweep (`fail_open_tools`) then failed a call that had completed; a
    // terminal restatement wrote a second `tool.completed` and closed the open assistant bubble. Both are dropped, except the CLI's own
    // end of a call the ADAPTER closed (a Stop's `fail_open_tools`), which is the call's first real end and lands.
    let finished = if previous.is_none() { state.finished_calls.borrow().get(tool_call_id).cloned() } else { None };
    if finished.as_ref().is_some_and(|finished| finished.by == TaskEndSource::Cli || !is_terminal_tool_status(update_status)) {
        return Vec::new();
    }
    let vendor = xai_tool_meta(update.meta.as_ref());
    let names_tool = |name: &str| vendor.as_ref().is_some_and(|vendor| vendor.name == name && vendor.namespace == GROK_TOOL_NAMESPACE);
    // Subagents cannot spawn subagents (depth one, the CLI's docs): a child's call is never a launch.
    let spawns_subagent =
        owner.is_none() && (previous.is_some_and(|previous| previous.spawns_subagent) || names_tool(SPAWN_SUBAGENT_TOOL));
    let uses_tool = previous.is_some_and(|previous| previous.uses_tool) || names_tool(GROK_USE_TOOL_NAME);
    let kind = normalize_tool_kind(update.kind.as_ref().and_then(Option::as_ref).map(|kind| kind.as_str()))
        .or_else(|| previous?.kind.as_deref())
        .map(str::to_owned);
    let title = update.title.as_ref().and_then(Option::as_ref).or_else(|| previous?.title.as_ref()).cloned();
    let status = update_status
        .cloned()
        .or_else(|| previous?.status.as_deref().map(ToolCallStatus::from_name))
        .or_else(|| (method == ToolCallFrame::ToolCall).then_some(ToolCallStatus::Pending));
    let content = match &update.content {
        None => previous.and_then(|previous| previous.content.clone()),
        Some(content) => Some(bound_tool_content(&Rc::new(content.clone()))),
    };
    let raw_output = match &update.raw_output {
        None => previous.and_then(|previous| previous.raw_output.clone()),
        Some(raw_output) => Some(bound_raw_output(&Rc::new(raw_output.clone()))),
    };
    let raw_input = update.raw_input.as_ref().filter(|raw| !raw.is_null()).or_else(|| previous?.raw_input.as_ref()).cloned();
    let command = extract_tool_command(raw_input.as_ref(), title.as_deref());
    let content_text = tool_content_text(content.as_deref());
    // On a FAILED call the content is the reason ("User rejected the execution for tool `write`") and that is what the row must read.
    // Everywhere else the command is the better summary (T3's order).
    let detail = if status == Some(ToolCallStatus::Failed) {
        content_text.or_else(|| command.clone())
    } else {
        command.clone().or(content_text)
    }
    .or_else(|| title.clone());

    // `_meta["x.ai/tool"].kind` is Grok's own authoritative discriminant, it is finer-grained than ACP's, and it is present on the FIRST
    // frame of a call where ACP's `kind` is still absent, so it leads. A subagent's launch is an agent launch, as Claude's `Agent` call
    // is. A session tool is an MCP call (design 2026-10-14 §1.5), whatever kind Grok files it under, and sticky, as a later frame may
    // not repeat the `_meta` that named it (nothing else here is an MCP call).
    let item_type = if let Some(finished) = &finished {
        finished.item_type
    } else if spawns_subagent {
        ToolLifecycleItemType::CollabAgentToolCall
    } else if previous.is_some_and(|previous| previous.item_type == ToolLifecycleItemType::McpToolCall)
        || is_grok_session_tool_call(
            Some(GrokToolCallView { title: title.as_deref(), meta: update.meta.as_ref(), raw_input: raw_input.as_ref() }),
            uses_tool,
        )
    {
        ToolLifecycleItemType::McpToolCall
    } else {
        item_type_from_tool_kind(acp_kind_from_vendor_kind(vendor.as_ref().map(|vendor| vendor.kind.as_str())).or(kind.as_deref()))
    };
    let owned = previous.and_then(|previous| previous.owned.clone()).or_else(|| {
        owner.map(|owner| ToolOwner { agent_id: owner.task_id.clone(), turn_id: (state.deps.active_turn_id)() })
    });
    let mut next = ToolTrack {
        snapshot: ToolCallSnapshot { title, status: status.as_ref().map(|status| status.as_str().to_owned()), detail, content, raw_output },
        tool_call_id: tool_call_id.to_owned(),
        kind,
        raw_input,
        item_type,
        started: previous.is_some_and(|previous| previous.started),
        last_emitted_progress_length: previous.and_then(|previous| previous.last_emitted_progress_length),
        skipped_since_emit: previous.map_or(0, |previous| previous.skipped_since_emit),
        spawns_subagent,
        uses_tool,
        owned,
    };

    let decision = decide_tool_emission(ToolEmissionInput {
        previous: previous.map(|previous| &previous.snapshot),
        next: &next.snapshot,
        last_emitted_progress_length: next.last_emitted_progress_length,
        skipped_since_emit: next.skipped_since_emit,
    });

    let mut events = Vec::new();
    let terminal = is_terminal_tool_status(status.as_ref());
    let raw = raw_frame(ACP_RAW_SOURCE, format!("session/update:{}", method.as_str()), params.clone());

    if decision.emit {
        // A tool call ends its author's current bubble and thinking block.
        events.extend(match owner {
            None => close_assistant_segment(state),
            Some(owner) => close_child_segments(state, owner, None),
        });

        let lifecycle = if terminal {
            RuntimeEventBody::ItemCompleted
        } else if next.started {
            RuntimeEventBody::ItemUpdated
        } else {
            RuntimeEventBody::ItemStarted
        };
        next.started = true;
        next.last_emitted_progress_length = Some(tool_progress_length(&next.snapshot));
        next.skipped_since_emit = 0;

        let mut data = Map::new();
        data.insert("toolUseId".to_owned(), tool_call_id.into());
        if let Some(kind) = &next.kind {
            data.insert("kind".to_owned(), kind.as_str().into());
        }
        if let Some(command) = command {
            data.insert("command".to_owned(), command.into());
        }
        if let Some(vendor) = &vendor {
            data.insert("vendorTool".to_owned(), vendor.name.as_str().into());
            data.insert("readOnly".to_owned(), vendor.read_only.into());
        } else if uses_tool {
            data.insert("vendorTool".to_owned(), GROK_USE_TOOL_NAME.into());
        }
        if let Some(raw_input) = &next.raw_input {
            data.insert("rawInput".to_owned(), raw_input.clone());
        }
        if let Some(raw_output) = &next.raw_output {
            data.insert("rawOutput".to_owned(), Value::clone(raw_output));
        }
        if let Some(content) = &next.content {
            data.insert("content".to_owned(), Value::clone(content));
        }
        if let Some(locations) = update.locations.as_ref().filter(|locations| !locations.is_null()) {
            data.insert("locations".to_owned(), locations.clone());
        }
        let mut payload = ItemLifecyclePayload::new(next.item_type.into());
        payload.status = status.as_ref().and_then(item_status);
        payload.title = next.title.clone();
        payload.detail = next.detail.clone();
        payload.data = Some(Value::Object(data));
        events.push(call_event(state, lifecycle, payload, tool_call_id, next.owned.as_ref(), Some(&raw)));
    } else {
        next.skipped_since_emit = decision.skipped;
    }

    let next = Rc::new(next);
    if terminal {
        state.tools.borrow_mut().shift_remove(tool_call_id);
        remember_finished_call(state, tool_call_id, next.item_type, TaskEndSource::Cli);
    } else {
        state.tools.borrow_mut().insert(tool_call_id.to_owned(), next.clone());
    }

    let (raw_input, raw_output) = (next.raw_input.as_ref(), next.raw_output.as_deref());
    if let Some(owner) = owner {
        // A child's plan mode is its own session's; the thread's is the parent's.
        let scope = TaskScope { session: owner.session_id.clone(), owner: Some(owner.task_id.clone()) };
        events.extend(background_from_tool_call(state, tool_call_id, raw_input, raw_output, status.as_ref(), &raw, &scope));
        return events;
    }

    // Plan mode is DECLARED, so the flag follows the tool call regardless of whether the row itself was emitted.
    state.plan_mode_active.set(next_plan_mode_active(
        state.plan_mode_active.get(),
        PlanToolCallView {
            title: next.title.as_deref(),
            status: next.status.as_deref(),
            raw_input: update.raw_input.as_ref(),
            meta: update.meta.as_ref(),
        },
    ));
    if state.plan_mode_active.get() {
        let input = PlanToolCallInput { raw_input: update.raw_input.as_ref(), content: next.content.as_deref() };
        if let Some(markdown) = plan_markdown_from_tool_call(input, &state.deps.plan_host) {
            events.extend(propose_plan(state, &markdown, params));
        }
    }

    events.extend(if spawns_subagent {
        subagent_from_tool_call(state, tool_call_id, raw_input, update, status.as_ref(), &raw)
    } else {
        background_from_tool_call(state, tool_call_id, raw_input, raw_output, status.as_ref(), &raw, &PARENT_SCOPE)
    });
    events
}

/// A call's row: the parent's, or a subagent's, which its owner and its turn go with.
fn call_event(
    state: &GrokNormalizerState,
    lifecycle: fn(ItemLifecyclePayload) -> RuntimeEventBody,
    mut payload: ItemLifecyclePayload,
    tool_call_id: &str,
    owned: Option<&ToolOwner>,
    raw: Option<&RuntimeEventRaw>,
) -> RuntimeEvent {
    match owned {
        None => event_with_item(state, lifecycle(payload), tool_call_id, raw),
        Some(ToolOwner { agent_id, turn_id }) => {
            payload.agent_id = Some(agent_id.clone());
            owned_event(state, lifecycle(payload), agent_id, turn_id.as_deref(), Some(tool_call_id), raw)
        }
    }
}

/// Oldest first out, so the memory stays within [`FINISHED_CALLS_REMEMBERED`].
fn remember_finished_call(state: &GrokNormalizerState, tool_call_id: &str, item_type: ToolLifecycleItemType, by: TaskEndSource) {
    let mut finished = state.finished_calls.borrow_mut();
    finished.shift_remove(tool_call_id);
    finished.insert(tool_call_id.to_owned(), FinishedCall { item_type, by });
    evict_oldest(&mut finished, FINISHED_CALLS_REMEMBERED, |_| true);
}

/// Emit a proposed plan, deduped **per turn**: identical markdown on a later turn must still produce a fresh card, and an empty write
/// only resets the fallback.
fn propose_plan(state: &GrokNormalizerState, markdown: &str, params: &Value) -> Option<RuntimeEvent> {
    let turn_id = (state.deps.active_turn_id)();
    let plan = ProposedPlan { markdown: str16::trim(markdown).to_owned(), turn_id };
    if !plan.markdown.is_empty() && state.last_proposed_plan.borrow().as_ref() == Some(&plan) {
        return None;
    }
    let plan_markdown = plan.markdown.clone();
    *state.last_proposed_plan.borrow_mut() = Some(plan);
    if plan_markdown.is_empty() {
        return None;
    }
    let raw = raw_frame(ACP_RAW_SOURCE, "session/update", params.clone());
    let payload = TurnProposedCompletedPayload { plan_markdown, plan_file_path: None };
    Some(event(state, RuntimeEventBody::TurnProposedCompleted(payload), None, Some(&raw)))
}

/// One live call, failed by the adapter: its end, and remembered as the adapter's.
pub fn fail_tool(state: &GrokNormalizerState, tool_call_id: &str, track: &ToolTrack, reason: &str) -> Vec<RuntimeEvent> {
    state.tools.borrow_mut().shift_remove(tool_call_id);
    remember_finished_call(state, tool_call_id, track.item_type, TaskEndSource::Adapter);
    if !track.started {
        return Vec::new();
    }
    let mut payload = ItemLifecyclePayload::new(track.item_type.into());
    payload.status = Some(RuntimeItemStatus::Failed);
    payload.title = track.title.clone();
    payload.detail = Some(reason.to_owned());
    vec![call_event(state, RuntimeEventBody::ItemCompleted, payload, tool_call_id, track.owned.as_ref(), None)]
}
