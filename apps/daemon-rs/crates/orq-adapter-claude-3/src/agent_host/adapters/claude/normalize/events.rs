//! `normalize.ts` 592–902: the envelope, and the rows the session asks for rather than the stream.
use super::ClaudeNormalizer;
use super::outcome::ClaudeFailure;
use super::state::ToolInFlight;
use orq_agent_host_support_1::agent_host::store::raw_log::scrub_frame;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, ApprovalOption, CanonicalRequestType, ItemLifecyclePayload, ProviderRefs, RequestOpenedPayload, RequestResolvedPayload, RuntimeErrorClass,
    RuntimeErrorPayload, RuntimeEvent, RuntimeEventBase, RuntimeEventBody, RuntimeEventRaw, RuntimeEventRawSource, RuntimeFailureReason, RuntimeItemStatus,
    RuntimeSessionState,
    RuntimeWarningPayload, SessionExitedPayload, SessionStartedPayload, SessionStateChangedPayload, TurnProposedCompletedPayload,
    UserInputQuestion, UserInputRequestedPayload, UserInputResolvedPayload,
};
use rt::json::{Map, Value};
use serde_json::json;

/// What one event's envelope adds to the event id, the thread and the time.
#[derive(Clone, Debug, Default)]
pub(super) struct EventExtra {
    pub turn_id: Option<String>,
    pub item_id: Option<String>,
    pub request_id: Option<String>,
    pub agent_id: Option<String>,
    pub provider_item_id: Option<String>,
    pub provider_request_id: Option<String>,
    pub raw: Option<RuntimeEventRaw>,
}

/// `{ source: "claude.sdk.message", method, payload }`.
pub(super) fn sdk_raw(method: impl Into<String>, payload: Value) -> RuntimeEventRaw {
    RuntimeEventRaw { source: RuntimeEventRawSource::ClaudeSdkMessage, method: Some(method.into()), message_type: None, payload }
}

/// The payload of a call's `item.*` row: what the call is, its owner and `data: { toolName, input }`.
pub(super) fn tool_item_payload(tool: &ToolInFlight, status: RuntimeItemStatus) -> ItemLifecyclePayload {
    ItemLifecyclePayload {
        status: Some(status),
        title: Some(tool.title.clone()),
        detail: tool.detail.clone(),
        data: Some(json!({ "toolName": tool.tool_name, "input": tool.input })),
        agent_id: tool.agent_id.clone(),
        parent_tool_use_id: tool.parent_tool_use_id.clone(),
        ..ItemLifecyclePayload::new(tool.item_type)
    }
}

/// `{ source: "claude.sdk.permission", method, payload }`.
fn permission_raw(method: &str, payload: Value) -> RuntimeEventRaw {
    RuntimeEventRaw { source: RuntimeEventRawSource::ClaudeSdkPermission, method: Some(method.to_owned()), message_type: None, payload }
}

/// What [`ClaudeNormalizer::request_opened`] writes.
#[derive(Clone, Debug)]
pub struct ClaudeRequestOpened {
    pub request_id: String,
    pub request_type: CanonicalRequestType,
    pub detail: Option<String>,
    pub reason: Option<String>,
    pub requesting_agent_id: Option<String>,
    pub tool_name: String,
    /// The callback's input, as it came.
    pub tool_input: Value,
    pub tool_use_id: Option<String>,
    pub options: Option<Vec<ApprovalOption>>,
    pub app_name: Option<String>,
}

/// What [`ClaudeNormalizer::request_resolved`] writes.
#[derive(Clone, Debug)]
pub struct ClaudeRequestResolved {
    pub request_id: String,
    pub request_type: CanonicalRequestType,
    pub decision: ApprovalDecision,
    pub tool_use_id: Option<String>,
    /// Nobody answered the card (the session's teardown or the CLI's own abort settled it), so ingestion writes "Request cancelled".
    pub withdrawn: bool,
}

/// What [`ClaudeNormalizer::user_input_requested`] writes.
#[derive(Clone, Debug)]
pub struct ClaudeUserInputRequested {
    pub request_id: String,
    pub questions: Vec<UserInputQuestion>,
    /// The callback's input, as it came.
    pub tool_input: Value,
    pub tool_use_id: Option<String>,
}

/// What [`ClaudeNormalizer::user_input_resolved`] writes.
#[derive(Clone, Debug, Default)]
pub struct ClaudeUserInputResolved {
    pub request_id: String,
    pub answers: Map<String, Value>,
    pub tool_use_id: Option<String>,
    /// Nobody answered the question ("Question cancelled"), as for an approval.
    pub withdrawn: bool,
}

/// What [`ClaudeNormalizer::proposed_plan_completed`] writes.
#[derive(Clone, Debug)]
pub struct ClaudeProposedPlan {
    pub plan_markdown: String,
    pub tool_use_id: Option<String>,
    pub plan_file_path: Option<String>,
    pub source: RuntimeEventRawSource,
    pub method: String,
    pub payload: Value,
}

impl ClaudeNormalizer {
    /// A fresh envelope: every call takes a new event id. `turn_id` is explicit, `None` is no turn. `provider_refs` is absent when no ref is
    /// known.
    pub(super) fn base(&self, extra: EventExtra) -> RuntimeEventBase {
        let refs = ProviderRefs {
            provider_turn_id: self.provider_session_id(),
            provider_item_id: extra.provider_item_id,
            provider_request_id: extra.provider_request_id,
        };
        RuntimeEventBase {
            event_id: self.ids.event_id(),
            thread_id: self.thread_id.clone(),
            created_at: self.clock.now_iso(),
            turn_id: extra.turn_id,
            item_id: extra.item_id,
            request_id: extra.request_id,
            agent_id: extra.agent_id,
            provider_refs: (refs != ProviderRefs::default()).then_some(refs),
            raw: extra.raw,
        }
    }

    /// `base({ turnId: this.activeTurnId, raw })`.
    pub(super) fn active_base(&self, raw: Option<RuntimeEventRaw>) -> RuntimeEventBase {
        self.base(EventExtra { turn_id: self.active_turn_id(), raw, ..Default::default() })
    }

    /// The envelope of a call's own event: its turn (never the active one), its item and its owner.
    pub(super) fn tool_base(&self, tool: &ToolInFlight, raw: impl Into<Option<RuntimeEventRaw>>) -> RuntimeEventBase {
        self.base(EventExtra {
            turn_id: tool.turn_id.clone(),
            item_id: Some(tool.item_id.clone()),
            provider_item_id: Some(tool.item_id.clone()),
            agent_id: tool.agent_id.clone(),
            raw: raw.into(),
            ..Default::default()
        })
    }

    /// The envelope of a card's event: the turn in flight, the request and the call it is about.
    fn request_base(&self, request_id: String, tool_use_id: Option<String>, raw: RuntimeEventRaw) -> RuntimeEventBase {
        self.base(EventExtra {
            turn_id: self.active_turn_id(),
            provider_item_id: tool_use_id,
            provider_request_id: Some(request_id.clone()),
            request_id: Some(request_id),
            raw: Some(raw),
            ..Default::default()
        })
    }

    /// `session.started`. A new provider session starts un-compacting: the phase belongs to the CLI process that opened it.
    pub fn session_started(&self, resume: Option<Value>) -> RuntimeEvent {
        self.compacting.set(false);
        let payload = SessionStartedPayload { message: None, resume };
        RuntimeEvent::new(self.base(EventExtra::default()), RuntimeEventBody::SessionStarted(payload))
    }

    /// `session.state.changed`, deduped on the **state**, not on the reason: `system/status` alone is ~3 frames per turn and `api_retry` one
    /// per attempt (fixtures README observation 6).
    pub fn session_state_changed(&self, state: RuntimeSessionState, reason: Option<&str>) -> Vec<RuntimeEvent> {
        if self.last_session_state.replace(Some(state)) == Some(state) {
            return Vec::new();
        }
        let payload = SessionStateChangedPayload { state, reason: reason.map(str::to_owned), detail: None };
        vec![RuntimeEvent::new(self.active_base(None), RuntimeEventBody::SessionStateChanged(payload))]
    }

    /// `session.exited`.
    pub fn session_exited(&self, input: SessionExitedPayload) -> RuntimeEvent {
        RuntimeEvent::new(self.base(EventExtra::default()), RuntimeEventBody::SessionExited(input))
    }

    /// `runtime.warning` on the turn in flight.
    pub fn warning(&self, message: &str, detail: Option<Value>, failure: Option<ClaudeFailure>) -> RuntimeEvent {
        let (reason, resets_at) = failure_fields(failure);
        let detail = detail.map(|detail| scrub_frame(&detail, &[]));
        let payload = RuntimeWarningPayload { message: message.to_owned(), detail, reason, resets_at };
        RuntimeEvent::new(self.active_base(None), RuntimeEventBody::RuntimeWarning(payload))
    }

    /// `runtime.error` on the turn in flight.
    pub fn error(
        &self,
        message: &str,
        error_class: RuntimeErrorClass,
        detail: Option<Value>,
        failure: Option<ClaudeFailure>,
    ) -> RuntimeEvent {
        let (reason, resets_at) = failure_fields(failure);
        let detail = detail.map(|detail| scrub_frame(&detail, &[]));
        let payload = RuntimeErrorPayload { message: message.to_owned(), class: error_class, detail, reason, resets_at };
        RuntimeEvent::new(self.active_base(None), RuntimeEventBody::RuntimeError(payload))
    }

    /// `request.opened`. Every native-callback approval blocks the provider until it is answered or cancelled, so none is dismissible.
    pub fn request_opened(&self, input: ClaudeRequestOpened) -> RuntimeEvent {
        let mut args = json!({ "toolName": input.tool_name, "input": input.tool_input });
        let raw = permission_raw("canUseTool/request", args.clone());
        if let Some(tool_use_id) = &input.tool_use_id {
            args["toolUseId"] = json!(tool_use_id);
        }
        let payload = RequestOpenedPayload {
            request_type: input.request_type,
            dismissible: false,
            detail: input.detail,
            reason: input.reason,
            requesting_agent_id: input.requesting_agent_id,
            app_name: input.app_name,
            options: input.options,
            args: Some(args),
        };
        RuntimeEvent::new(self.request_base(input.request_id, input.tool_use_id, raw), RuntimeEventBody::RequestOpened(payload))
    }

    /// `request.resolved`.
    pub fn request_resolved(&self, input: ClaudeRequestResolved) -> RuntimeEvent {
        let raw = permission_raw("canUseTool/decision", json!({ "decision": input.decision }));
        let payload = RequestResolvedPayload {
            request_type: input.request_type,
            decision: Some(input.decision),
            resolution: None,
            withdrawn: input.withdrawn,
        };
        RuntimeEvent::new(self.request_base(input.request_id, input.tool_use_id, raw), RuntimeEventBody::RequestResolved(payload))
    }

    /// `user-input.requested`. The provider's own callback is blocked on the answer, so it is not dismissible.
    pub fn user_input_requested(&self, input: ClaudeUserInputRequested) -> RuntimeEvent {
        let raw = permission_raw("canUseTool/AskUserQuestion", json!({ "toolName": "AskUserQuestion", "input": input.tool_input }));
        let payload =
            UserInputRequestedPayload { questions: input.questions, response_mode: None, dismissible: false, is_blocking: None };
        RuntimeEvent::new(self.request_base(input.request_id, input.tool_use_id, raw), RuntimeEventBody::UserInputRequested(payload))
    }

    /// `user-input.resolved`.
    pub fn user_input_resolved(&self, input: ClaudeUserInputResolved) -> RuntimeEvent {
        let raw = permission_raw("canUseTool/AskUserQuestion/resolved", json!({ "answers": input.answers }));
        let payload = UserInputResolvedPayload { answers: input.answers, withdrawn: input.withdrawn };
        RuntimeEvent::new(self.request_base(input.request_id, input.tool_use_id, raw), RuntimeEventBody::UserInputResolved(payload))
    }

    /// `ExitPlanMode`: the plan is a client-owned card, never the SDK's gate. Deduped per turn on the plan body plus the tool-use id,
    /// because the same plan arrives twice: once on the assistant snapshot and once through `canUseTool`.
    pub fn proposed_plan_completed(&self, input: ClaudeProposedPlan) -> Vec<RuntimeEvent> {
        if let Some(turn) = self.turn_state() {
            let key = format!("{}:{}", input.tool_use_id.as_deref().unwrap_or(""), input.plan_markdown);
            if !turn.captured_proposed_plan_keys.borrow_mut().insert(key) {
                return Vec::new();
            }
        }
        let raw =
            RuntimeEventRaw { source: input.source, method: Some(input.method), message_type: None, payload: input.payload };
        let base = self.base(EventExtra {
            turn_id: self.active_turn_id(),
            provider_item_id: input.tool_use_id,
            raw: Some(raw),
            ..Default::default()
        });
        // The markdown is user-facing content (the plan card offers copy and download), so it is never edited. `plan_file_path` rides in its
        // own field (fixtures README observation 10).
        let payload = TurnProposedCompletedPayload { plan_markdown: input.plan_markdown, plan_file_path: input.plan_file_path };
        vec![RuntimeEvent::new(base, RuntimeEventBody::TurnProposedCompleted(payload))]
    }
}

fn failure_fields(failure: Option<ClaudeFailure>) -> (Option<RuntimeFailureReason>, Option<String>) {
    failure.map_or((None, None), |failure| (Some(failure.reason), failure.resets_at))
}
