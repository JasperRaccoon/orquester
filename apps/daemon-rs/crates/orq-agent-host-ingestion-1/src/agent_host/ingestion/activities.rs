//! Port of apps/daemon/src/agent-host/ingestion/activities.ts
//!
//! The pure half of ingestion: one [`RuntimeEvent`] in, zero or more [`ThreadActivityItem`] rows out (spec §5.1 "Ingestion rules").
//! Nothing here touches state, time or the sink. The stateful half (message buffering, segmenting, session status, coalescing) is
//! `ingestion/index.ts`.
//!
//! The rules enforced here, once, so no adapter decides them:
//! - `request.opened` / `request.resolved` become `approval.requested` / `approval.resolved`, **except** `tool_user_input`, which is
//!   dropped because it is a question, not an approval; the native request type is rewritten to the canonical kind and **both** are
//!   persisted;
//! - a resolution marked `withdrawn` (nobody answered, and the wait on it has ended) becomes the host's own cancelled row, the one a
//!   Stop writes (`cancelled_request_activity`), never "Approval resolved" / "User input submitted";
//! - item lifecycle rows exist only for the tool-shaped item types (`is_tool_lifecycle_item_type`);
//! - `thread.token-usage.updated` becomes `context-window.updated`, dropped when `usedTokens` is negative;
//! - `task.*` rows carry the whole linkage bundle on **every** row, with `agentKind` stamped once here;
//! - an agent's launch prompt rides its `task.started` row verbatim, bounded at rest by `TASK_PROMPT_MAX_CHARS` alone, never by the
//!   180-character detail cap (§7.6);
//! - `thread.goal.updated` becomes one `goal.updated` row carrying its payload verbatim: a hidden `progress` tick under one stable id
//!   per thread, replaced in place; a goal event replayed from history becomes none (goals §4.3);
//! - `auth.status` and `account.rate-limits.updated` are not thread facts and produce nothing (§6.3 updates the provider snapshot).
use crate::agent_host::ingestion::message_ids::{
    goal_progress_activity_id, task_progress_activity_id, task_usage_activity_id, tool_progress_activity_id,
};
use crate::agent_host::ingestion::text_boundary::truncate_detail;
use indexmap::IndexSet;
use orq_agent_host_orchestration_2::agent_host::orchestration::events::{
    CancelledRequestInput, CancelledRequestKind, cancelled_request_activity,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentGoalChange, CanonicalItemType, CanonicalRequestType, ClassifyTaskAgentKindInput, GOAL_ACTIVITY_KIND, HookOutcome,
    ItemLifecyclePayload, ProviderRequestKind, RuntimeEvent, RuntimeEventBase, RuntimeEventBody, RuntimeFailureReason, RuntimeItemStatus,
    RuntimeTaskCompletedStatus, RuntimeTaskStatus, RuntimeThreadState, TASK_PROMPT_MAX_CHARS, ThreadActivityItem, ThreadActivityTone,
    bound_session_tool_data, classify_task_agent_kind, goal_activity_summary, is_hidden_goal_change, is_historical_runtime_event,
    is_tool_lifecycle_item_type, session_tool_marked_data,
};
use rt::str16;
use serde::Serialize;
use serde_json::{Map, Value};
use std::borrow::Cow;

/// A row's payload under construction: a TS object literal, `opt` its `...(x !== undefined ? { key: x } : {})`.
#[derive(Default)]
struct Fields(Map<String, Value>);

impl Fields {
    fn set<T: Serialize + ?Sized>(mut self, key: &str, value: &T) -> Self {
        self.0.insert(key.to_owned(), rt::json::to_value(value));
        self
    }
    fn opt<T: Serialize>(self, key: &str, value: Option<&T>) -> Self {
        match value {
            Some(value) => self.set(key, value),
            None => self,
        }
    }
    /// A key already there keeps its place and takes the new value, as in a JS spread.
    fn spread(mut self, source: Map<String, Value>) -> Self {
        self.0.extend(source);
        self
    }
}

/// Rewrite a provider's native request type to the canonical approval kind (§5.1). Deliberately NOT `request_kind_from_request_type`: that
/// is the *client-side* reader, which also folds `dynamic_tool_call` into `command` so older rows classify. At ingestion it stays unmapped.
const fn request_kind_from_canonical_request_type(request_type: CanonicalRequestType) -> Option<ProviderRequestKind> {
    match request_type {
        CanonicalRequestType::CommandExecutionApproval | CanonicalRequestType::ExecCommandApproval => Some(ProviderRequestKind::Command),
        CanonicalRequestType::FileReadApproval => Some(ProviderRequestKind::FileRead),
        CanonicalRequestType::FileChangeApproval | CanonicalRequestType::ApplyPatchApproval => Some(ProviderRequestKind::FileChange),
        CanonicalRequestType::McpElicitationApproval => Some(ProviderRequestKind::McpElicitation),
        CanonicalRequestType::PermissionApproval => Some(ProviderRequestKind::Permission),
        CanonicalRequestType::ToolUserInput
        | CanonicalRequestType::DynamicToolCall
        | CanonicalRequestType::AuthTokensRefresh
        | CanonicalRequestType::Unknown => None,
    }
}

const fn approval_summary(request_kind: Option<ProviderRequestKind>) -> &'static str {
    match request_kind {
        Some(ProviderRequestKind::Command) => "Command approval requested",
        Some(ProviderRequestKind::FileRead) => "File-read approval requested",
        Some(ProviderRequestKind::FileChange) => "File-change approval requested",
        Some(ProviderRequestKind::McpElicitation) => "App access approval requested",
        Some(ProviderRequestKind::Permission) => "App permission approval requested",
        Some(ProviderRequestKind::Unknown(_)) | None => "Approval requested",
    }
}

const TASK_LINKAGE_KEYS: [&str; 20] = [
    "taskType",
    "agentId",
    "title",
    "role",
    "model",
    "effort",
    "toolUseId",
    "parentAgentId",
    "workflowName",
    "agentIndex",
    "phaseIndex",
    "phaseTitle",
    "phases",
    "attempt",
    "runHandles",
    "outputFile",
    "agentPath",
    "timelineBypass",
    "status",
    "error",
];

/// The `TaskAgentLinkage` bundle of a task payload, `agentKind` first, copied onto every task row so a client fold can rebuild an agent
/// whose `task.started` row aged out of activity retention (§4.2). `agentKind` is stamped here and ONLY here: persisted rows are
/// self-describing and clients trust the stamp. A key the payload holds as null is copied; an absent one is not.
pub fn task_linkage_activity_fields(payload: &Map<String, Value>) -> Map<String, Value> {
    let text = |key: &str| payload.get(key).and_then(Value::as_str);
    let agent_kind = classify_task_agent_kind(ClassifyTaskAgentKindInput { task_type: text("taskType"), agent_id: text("agentId") });
    let mut fields = Map::new();
    fields.insert("agentKind".to_owned(), agent_kind.as_str().into());
    for key in TASK_LINKAGE_KEYS {
        if let Some(value) = payload.get(key) {
            fields.insert(key.to_owned(), value.clone());
        }
    }
    fields
}

/// [`task_linkage_activity_fields`] of a typed task payload.
fn linkage_of<T: Serialize>(payload: &T) -> Map<String, Value> {
    match rt::json::to_value(payload) {
        Value::Object(payload) => task_linkage_activity_fields(&payload),
        _ => task_linkage_activity_fields(&Map::new()),
    }
}

/// An agent's launch prompt as its `task.started` row keeps it (§7.6): the provider's text as it came, whole up to
/// [`TASK_PROMPT_MAX_CHARS`], and past it the head (one unit shorter when the cut would keep the high half of a surrogate pair, which is no
/// character) marked `promptTruncated`. A blank prompt is no prompt: the drill-in shows nothing rather than an empty block.
fn task_prompt_fields(prompt: Option<&str>) -> Map<String, Value> {
    let Some(prompt) = prompt.filter(|prompt| !str16::trim(prompt).is_empty()) else {
        return Map::new();
    };
    if str16::len(prompt) <= TASK_PROMPT_MAX_CHARS {
        return Fields::default().set("prompt", prompt).0;
    }
    let splits_pair = str16::char_code_at(prompt, TASK_PROMPT_MAX_CHARS - 1).is_some_and(|last| (0xd800..=0xdbff).contains(&last));
    let head = str16::slice(prompt, 0, if splits_pair { TASK_PROMPT_MAX_CHARS - 1 } else { TASK_PROMPT_MAX_CHARS } as i64);
    Fields::default().set("prompt", head.as_ref()).set("promptTruncated", &true).0
}

struct ActivityInit<'a> {
    id: String,
    tone: ThreadActivityTone,
    activity_kind: &'static str,
    summary: String,
    payload: Fields,
    agent_id: Option<&'a String>,
    parent_tool_use_id: Option<&'a String>,
    status: Option<RuntimeItemStatus>,
}

/// The structured account failure a warning or error names (workflows §5.4), carried onto the activity verbatim so the workflow engine reads
/// it off the thread instead of matching message text.
fn failure_fields(reason: Option<RuntimeFailureReason>, resets_at: Option<&String>) -> Map<String, Value> {
    Fields::default().opt("reason", reason.as_ref()).opt("resetsAt", resets_at).0
}

fn make_activity(event: &RuntimeEventBase, init: ActivityInit<'_>) -> ThreadActivityItem {
    ThreadActivityItem {
        id: init.id,
        tone: init.tone,
        activity_kind: init.activity_kind.to_owned(),
        summary: init.summary,
        payload: Value::Object(init.payload.0),
        turn_id: event.turn_id.clone(),
        agent_id: init.agent_id.cloned(),
        parent_tool_use_id: init.parent_tool_use_id.cloned(),
        status: init.status,
        created_at: event.created_at.clone(),
        updated_at: event.created_at.clone(),
        origin: rt::Origin::new(),
    }
}

/// The row for a withdrawn request: nobody answered it, so it closes with the host's own cancelled row, the one a Stop writes, on the turn
/// stamp the card was opened with. The row is keyed by the request (`settle-cancel:<requestId>`), so if a Stop's own row for the same card
/// lands after it, the two are one row.
fn withdrawn_request_activity(event: &RuntimeEventBase, request_id: &str, kind: CancelledRequestKind) -> ThreadActivityItem {
    cancelled_request_activity(CancelledRequestInput {
        request_id: request_id.to_owned(),
        kind,
        turn_id: event.turn_id.clone(),
        created_at: event.created_at.clone(),
    })
}

/// Item-lifecycle rows share one payload shape. `toolUseId` is the runtime item id and is **stable across a call's whole lifecycle**: it is
/// what the §7.3 resolver groups on and what the §5.6 coalescer keys on.
fn tool_lifecycle_payload(event: &RuntimeEventBase, p: &ItemLifecyclePayload, session_tool_names: Option<&IndexSet<String>>) -> Fields {
    // A call to one of the host's own session tools carries the provenance marker `data.sessionTool` (design 2026-10-14 §1.5): persisted, and
    // the only thing slimming and the UI trust. Its result is persisted without image bytes or other blobs (an `html_preview` screenshot
    // would otherwise land whole in `events.ndjson`, as every provider records the result).
    let data = p.data.as_ref().map(|data| {
        let marked = match session_tool_names {
            Some(names) if p.item_type == CanonicalItemType::McpToolCall => session_tool_marked_data(data, names),
            _ => Cow::Borrowed(data),
        };
        match marked {
            Cow::Borrowed(data) => data.clone(),
            Cow::Owned(marked) => match bound_session_tool_data(&marked) {
                Cow::Owned(bounded) => bounded,
                Cow::Borrowed(_) => marked,
            },
        }
    });
    let mut fields = Fields::default()
        .set("itemType", &p.item_type)
        .opt("toolUseId", event.item_id.as_ref())
        .opt("status", p.status.as_ref())
        .opt("title", p.title.as_ref())
        .opt("detail", p.detail.as_ref().map(|detail| truncate_detail(detail, None)).as_ref());
    if let Some(data) = data {
        fields.0.insert("data".to_owned(), data);
    }
    fields = fields.opt("agentId", p.agent_id.as_ref()).opt("parentToolUseId", p.parent_tool_use_id.as_ref());
    // The item's data holds only part of its output (Codex's bounded `aggregatedOutput`, the part an OpenCode cut kept): the row says so, as a
    // row stored slimmed does.
    if p.truncated == Some(true) { fields.set("truncated", &true) } else { fields }
}

/// The one row of an `item.*` event, none for an item that is not tool-shaped.
fn tool_lifecycle_rows(
    event: &RuntimeEventBase,
    p: &ItemLifecyclePayload,
    activity_kind: &'static str,
    summary: impl FnOnce(Option<&str>) -> String,
    session_tool_names: Option<&IndexSet<String>>,
) -> Vec<ThreadActivityItem> {
    if !is_tool_lifecycle_item_type(p.item_type.as_str()) {
        return Vec::new();
    }
    vec![make_activity(
        event,
        ActivityInit {
            id: event.event_id.clone(),
            tone: ThreadActivityTone::Tool,
            activity_kind,
            summary: summary(p.title.as_deref()),
            payload: tool_lifecycle_payload(event, p, session_tool_names),
            agent_id: p.agent_id.as_ref().or(event.agent_id.as_ref()),
            parent_tool_use_id: p.parent_tool_use_id.as_ref(),
            status: p.status,
        },
    )]
}

/// What [`runtime_event_to_activities`] needs that is not on the event itself; the default is `{}`.
#[derive(Clone, Copy, Debug, Default)]
pub struct RuntimeEventToActivitiesOptions<'a> {
    /// The remembered description for a `task.completed` row: task names arrive on `task.started`/`task.progress`, not on the completion.
    pub task_title: Option<&'a str>,
    /// The host's registered session-tool names (design 2026-10-14 §1.5); absent = none.
    pub session_tool_names: Option<&'a IndexSet<String>>,
}

/// Translate one runtime event into the activity rows it produces. Pure.
pub fn runtime_event_to_activities(event: &RuntimeEvent, options: RuntimeEventToActivitiesOptions<'_>) -> Vec<ThreadActivityItem> {
    use ThreadActivityTone::{Approval, Error, Info};
    // The row most arms write: the event's own id, no parent call, no status.
    let row = |tone: ThreadActivityTone, activity_kind: &'static str, summary: String, payload: Fields, agent_id: Option<&String>| {
        make_activity(
            event,
            ActivityInit {
                id: event.event_id.clone(),
                tone,
                activity_kind,
                summary,
                payload,
                agent_id,
                parent_tool_use_id: None,
                status: None,
            },
        )
    };
    let event_agent = event.agent_id.as_ref();
    let request_id = event.request_id.as_ref();
    match &event.body {
        RuntimeEventBody::RequestOpened(p) => {
            if p.request_type == CanonicalRequestType::ToolUserInput {
                return Vec::new();
            }
            let request_kind = request_kind_from_canonical_request_type(p.request_type);
            let payload = Fields::default()
                .opt("requestId", request_id)
                .opt("requestKind", request_kind.as_ref())
                .set("requestType", &p.request_type)
                .set("dismissible", &p.dismissible)
                .opt("detail", p.detail.as_ref())
                .opt("reason", p.reason.as_ref())
                .opt("requestingAgentId", p.requesting_agent_id.as_ref())
                .opt("appName", p.app_name.as_ref())
                .opt("options", p.options.as_ref())
                .opt("args", p.args.as_ref());
            vec![row(Approval, "approval.requested", approval_summary(request_kind).to_owned(), payload, event_agent)]
        }

        RuntimeEventBody::RequestResolved(p) => {
            if p.request_type == CanonicalRequestType::ToolUserInput {
                return Vec::new();
            }
            if let (true, Some(request_id)) = (p.withdrawn, request_id) {
                return vec![withdrawn_request_activity(event, request_id, CancelledRequestKind::Approval)];
            }
            let request_kind = request_kind_from_canonical_request_type(p.request_type);
            let payload = Fields::default()
                .opt("requestId", request_id)
                .opt("requestKind", request_kind.as_ref())
                .set("requestType", &p.request_type)
                .opt("decision", p.decision.as_ref())
                .opt("resolution", p.resolution.as_ref());
            vec![row(Approval, "approval.resolved", "Approval resolved".to_owned(), payload, event_agent)]
        }

        RuntimeEventBody::UserInputRequested(p) => {
            let payload = Fields::default()
                .opt("requestId", request_id)
                .set("questions", &p.questions)
                .set("dismissible", &p.dismissible)
                .opt("responseMode", p.response_mode.as_ref());
            vec![row(Info, "user-input.requested", "User input requested".to_owned(), payload, event_agent)]
        }

        RuntimeEventBody::UserInputResolved(p) => {
            if let (true, Some(request_id)) = (p.withdrawn, request_id) {
                return vec![withdrawn_request_activity(event, request_id, CancelledRequestKind::Question)];
            }
            let payload = Fields::default().opt("requestId", request_id).set("answers", &p.answers);
            vec![row(Info, "user-input.resolved", "User input submitted".to_owned(), payload, event_agent)]
        }

        RuntimeEventBody::RuntimeError(p) => {
            let payload = Fields::default()
                .set("message", &truncate_detail(&p.message, None))
                .set("class", &p.class)
                .opt("detail", p.detail.as_ref())
                .spread(failure_fields(p.reason, p.resets_at.as_ref()));
            vec![row(Error, "runtime.error", "Runtime error".to_owned(), payload, event_agent)]
        }

        RuntimeEventBody::RuntimeWarning(p) => {
            let payload = Fields::default()
                .set("message", &truncate_detail(&p.message, None))
                .opt("detail", p.detail.as_ref())
                .spread(failure_fields(p.reason, p.resets_at.as_ref()));
            // The adapter-supplied message is the row label, so the work log shows what the warning was about, not a generic "Runtime warning".
            vec![row(Info, "runtime.warning", truncate_detail(&p.message, Some(120)), payload, event_agent)]
        }

        RuntimeEventBody::ToolDenied(p) => {
            let payload = Fields::default()
                .set("toolName", &p.tool_name)
                .opt("toolUseId", p.tool_use_id.as_ref())
                .opt("detail", p.reason.as_ref().map(|reason| truncate_detail(reason, None)).as_ref())
                .opt("agentId", p.agent_id.as_ref());
            vec![row(Error, "tool.denied", format!("Tool denied: {}", p.tool_name), payload, p.agent_id.as_ref().or(event_agent))]
        }

        RuntimeEventBody::ModelRerouted(p) => {
            let payload = Fields::default()
                .set("fromModel", &p.from_model)
                .set("toModel", &p.to_model)
                .set("reason", &truncate_detail(&p.reason, None));
            vec![row(Info, "model.rerouted", format!("Model rerouted to {}", p.to_model), payload, None)]
        }

        RuntimeEventBody::TurnPlanUpdated(p) => {
            let payload = Fields::default().set("plan", &p.plan).opt("explanation", p.explanation.as_ref().and_then(Option::as_ref));
            vec![row(Info, "turn.plan.updated", "Plan updated".to_owned(), payload, event_agent)]
        }

        RuntimeEventBody::HookStarted(p) => {
            let payload = Fields::default().set("hookId", &p.hook_id).set("hookName", &p.hook_name).set("hookEvent", &p.hook_event);
            vec![row(Info, "hook.started", format!("Hook {} started", p.hook_name), payload, None)]
        }

        RuntimeEventBody::HookProgress(p) => {
            let payload = Fields::default().set("hookId", &p.hook_id).opt("stdout", p.stdout.as_ref()).opt("stderr", p.stderr.as_ref());
            vec![row(Info, "hook.progress", "Hook progress".to_owned(), payload, None)]
        }

        RuntimeEventBody::HookCompleted(p) => {
            let (tone, summary) = match p.outcome {
                HookOutcome::Error => (Error, "Hook failed"),
                HookOutcome::Cancelled => (Info, "Hook cancelled"),
                HookOutcome::Success => (Info, "Hook completed"),
            };
            let payload = Fields::default()
                .set("hookId", &p.hook_id)
                .set("outcome", &p.outcome)
                .opt("stdout", p.stdout.as_ref())
                .opt("stderr", p.stderr.as_ref())
                .opt("exitCode", p.exit_code.as_ref());
            vec![row(tone, "hook.completed", summary.to_owned(), payload, None)]
        }

        RuntimeEventBody::ToolProgress(p) => {
            // Only agent-owned heartbeats are persisted: they feed the owning agent's activity line. Parent-conversation tool progress stays
            // ephemeral: item lifecycle already covers it.
            let Some(task_id) = &p.task_id else {
                return Vec::new();
            };
            let payload = Fields::default()
                .set("taskId", task_id)
                .set("toolUseId", &p.tool_use_id)
                .opt("toolName", p.tool_name.as_ref())
                .opt("summary", p.summary.as_ref().map(|summary| truncate_detail(summary, None)).as_ref())
                .opt("elapsedSeconds", p.elapsed_seconds.as_ref());
            let summary = p.tool_name.clone().unwrap_or_else(|| "Tool progress".to_owned());
            vec![ThreadActivityItem {
                // Same stable-id treatment as task.progress: a heartbeat is "what is this agent doing right now", so one row per task.
                id: tool_progress_activity_id(&event.thread_id, task_id),
                ..row(Info, "tool.progress", summary, payload, event_agent)
            }]
        }

        RuntimeEventBody::TaskStarted(p) => {
            let summary = match p.task_type.as_deref() {
                Some("plan") => "Plan task started".to_owned(),
                Some(task_type) => format!("{task_type} task started"),
                None => "Task started".to_owned(),
            };
            let payload = Fields::default()
                .set("taskId", &p.task_id)
                .opt("detail", p.description.as_ref().map(|description| truncate_detail(description, None)).as_ref())
                .spread(task_prompt_fields(p.prompt.as_deref()))
                .spread(linkage_of(p));
            vec![row(Info, "task.started", summary, payload, p.agent_id.as_ref())]
        }

        RuntimeEventBody::TaskProgress(p) => {
            // Usage and activity are independent latest-state streams. Separate stable ids stop a reasoning update from replacing the last known
            // token count, and a usage-only tick from blanking the last meaningful line.
            let mut identity_linkage = linkage_of(p);
            rt::json::delete(&mut identity_linkage, "status");
            rt::json::delete(&mut identity_linkage, "error");
            let described = !str16::trim(&p.description).is_empty();
            let title = described.then(|| truncate_detail(&p.description, Some(120)));
            // Always a progress row when there is no usage at all, and one beside the usage row whenever the tick also carries real progress
            // content. A usage-only tick produces the usage row alone.
            let has_progress_state = p.usage.is_none()
                || described
                || p.summary.is_some()
                || p.last_tool_name.is_some()
                || p.status.is_some()
                || p.error.is_some();
            let mut rows = Vec::new();
            if has_progress_state {
                let payload = Fields::default()
                    .set("taskId", &p.task_id)
                    .opt("title", title.as_ref())
                    .set("detail", &truncate_detail(p.summary.as_ref().unwrap_or(&p.description), None))
                    .opt("summary", p.summary.as_ref().map(|summary| truncate_detail(summary, None)).as_ref())
                    .opt("lastToolName", p.last_tool_name.as_ref())
                    .opt("status", p.status.as_ref())
                    .opt("error", p.error.as_ref())
                    .opt("usage", p.usage.as_ref())
                    .spread(identity_linkage.clone());
                let summary = title.clone().unwrap_or_else(|| "Reasoning update".to_owned());
                rows.push(ThreadActivityItem {
                    // Stable per-task id: activity is "latest state", not history, so each meaningful tick replaces the last. This bounds a large
                    // fleet to one activity row per task.
                    id: task_progress_activity_id(&event.thread_id, &p.task_id),
                    ..row(Info, "task.progress", summary, payload, p.agent_id.as_ref())
                });
            }
            if let Some(usage) = &p.usage {
                let payload = Fields::default()
                    .set("taskId", &p.task_id)
                    .opt("title", title.as_ref())
                    .spread(identity_linkage)
                    .set("usageSnapshot", &true)
                    .set("usage", usage);
                rows.push(ThreadActivityItem {
                    id: task_usage_activity_id(&event.thread_id, &p.task_id),
                    ..row(Info, "task.progress", "Task usage updated".to_owned(), payload, p.agent_id.as_ref())
                });
            }
            rows
        }

        RuntimeEventBody::TaskUpdated(p) => {
            let (tone, summary) = match p.status {
                Some(RuntimeTaskStatus::Failed) => (Error, "Task failed".to_owned()),
                Some(status) => (Info, format!("Task {status}")),
                None => (Info, "Task updated".to_owned()),
            };
            let payload = Fields::default()
                .set("taskId", &p.task_id)
                .opt("detail", p.description.as_ref().map(|description| truncate_detail(description, None)).as_ref())
                .opt("endedAt", p.ended_at.as_ref())
                .opt("isBackgrounded", p.is_backgrounded.as_ref())
                .spread(linkage_of(p));
            vec![row(tone, "task.updated", summary, payload, p.agent_id.as_ref())]
        }

        RuntimeEventBody::TaskCompleted(p) => {
            let (tone, label) = match p.status {
                RuntimeTaskCompletedStatus::Failed => (Error, "Task failed"),
                RuntimeTaskCompletedStatus::Stopped => (Info, "Task stopped"),
                RuntimeTaskCompletedStatus::Completed => (Info, "Task completed"),
            };
            // summary + detail mirror task.progress: clients label the row from summary and keep detail for the preview/expanded body.
            let summary = p.summary.as_ref().map(|summary| truncate_detail(summary, None));
            let mut payload = Fields::default()
                .set("taskId", &p.task_id)
                .set("status", &p.status)
                .opt("title", options.task_title.map(|title| truncate_detail(title, Some(120))).as_ref())
                .opt("summary", summary.as_ref())
                .opt("detail", summary.as_ref())
                .opt("usage", p.usage.as_ref())
                // A background shell's exit code, for the roster row (`roster.ts` reads it off any task row).
                .opt("exitCode", p.exit_code.as_ref());
            // The adapter's marker that the process outlived the end: the roster shows the summary on a stopped shell only with it.
            if p.left_running == Some(true) {
                payload = payload.set("leftRunning", &true);
            }
            vec![row(tone, "task.completed", label.to_owned(), payload.spread(linkage_of(p)), p.agent_id.as_ref())]
        }

        RuntimeEventBody::ThreadStateChanged(p) => {
            // Only a compaction is a timeline fact; every other thread state is already carried by the session status. All three of its phases
            // are ONE activity kind (the client renders on `payload.state`), so the in-flight row and its outcome stay the same row shape.
            let state = Fields::default().set("state", &p.state);
            let (tone, summary, payload) = match p.state {
                RuntimeThreadState::Compacting => (Info, "Compacting context", state),
                RuntimeThreadState::CompactionFailed => (Error, "Context compaction failed", state.opt("error", p.error.as_ref())),
                RuntimeThreadState::Compacted => (
                    Info,
                    "Context compacted",
                    state
                        .opt("beforeTokens", p.before_tokens.as_ref())
                        .opt("afterTokens", p.after_tokens.as_ref())
                        // NOT truncated here, unlike a task's summary: this is the agent's whole memory of everything the compaction dropped,
                        // and the only copy of it. §5.6's wire cap still applies on the way out.
                        .opt("summary", p.summary.as_ref()),
                ),
                RuntimeThreadState::Active
                | RuntimeThreadState::Idle
                | RuntimeThreadState::Archived
                | RuntimeThreadState::Closed
                | RuntimeThreadState::Error => return Vec::new(),
            };
            vec![row(tone, "context-compaction", summary.to_owned(), payload.opt("requestId", request_id), None)]
        }

        RuntimeEventBody::ThreadTokenUsageUpdated(p) => {
            if p.usage.used_tokens < 0 {
                return Vec::new();
            }
            let mut payload = Fields::default();
            rt::json::spread(&mut payload.0, &rt::json::to_value(&p.usage));
            vec![row(Info, "context-window.updated", "Context window updated".to_owned(), payload, None)]
        }

        RuntimeEventBody::ThreadGoalUpdated(p) => {
            // Never projected from history (goals §4.3): a replayed goal is the past, and the fold would take it for the provider's current
            // state. The adapters already hold replayed goals back (goals §6); this is the second guard.
            if is_historical_runtime_event(event) {
                return Vec::new();
            }
            // Verbatim: the fold derives the thread's goal from exactly this, and the summary alone is shortened. No `agentId`: a goal is the
            // thread's, never a subagent's.
            let payload = Fields::default().set("goal", &p.goal).set("change", &p.change).opt("previous", p.previous.as_ref());
            let tone = if p.change == AgentGoalChange::Failed { Error } else { Info };
            let mut activity = row(tone, GOAL_ACTIVITY_KIND, goal_activity_summary(p), payload, None);
            // A hidden `progress` tick is the goal's latest state, not history: one stable id per thread, so the fold replaces the row in place
            // (the `task-progress:` rule). Every other change is a row of its own.
            if is_hidden_goal_change(p.change) {
                activity.id = goal_progress_activity_id(&event.thread_id);
            }
            vec![activity]
        }

        RuntimeEventBody::ItemStarted(p) => tool_lifecycle_rows(
            event,
            p,
            "tool.started",
            |title| format!("{} started", title.unwrap_or("Tool")),
            options.session_tool_names,
        ),

        // The caller slims this row BEFORE persisting it (§5.6): a streaming update's `data` carries the whole tool output accumulated so far and
        // a new row is written per chunk, so persisting it verbatim writes O(N²) bytes for one tool call. `item.completed` persists in full.
        RuntimeEventBody::ItemUpdated(p) => {
            tool_lifecycle_rows(event, p, "tool.updated", |title| title.unwrap_or("Tool updated").to_owned(), options.session_tool_names)
        }

        RuntimeEventBody::ItemCompleted(p) => {
            tool_lifecycle_rows(event, p, "tool.completed", |title| title.unwrap_or("Tool").to_owned(), options.session_tool_names)
        }

        // Messages, session/turn lifecycle, buffered streams and the two account events produce no activity row of their own. They are handled by
        // the stateful half (`index.ts`) or, for `auth.status` / `account.rate-limits.updated`, by the provider snapshot (§6.3).
        RuntimeEventBody::SessionStarted(_)
        | RuntimeEventBody::SessionStateChanged(_)
        | RuntimeEventBody::SessionExited(_)
        | RuntimeEventBody::ThreadStarted(_)
        | RuntimeEventBody::ThreadMetadataUpdated(_)
        | RuntimeEventBody::TurnStarted(_)
        | RuntimeEventBody::TurnCompleted(_)
        | RuntimeEventBody::TurnAborted(_)
        | RuntimeEventBody::TurnProposedDelta(_)
        | RuntimeEventBody::TurnProposedCompleted(_)
        | RuntimeEventBody::TurnDiffUpdated(_)
        | RuntimeEventBody::ContentDelta(_)
        | RuntimeEventBody::AuthStatus(_)
        | RuntimeEventBody::AccountRateLimitsUpdated(_) => Vec::new(),
    }
}
