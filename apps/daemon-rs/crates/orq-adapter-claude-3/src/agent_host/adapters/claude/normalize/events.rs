//! `normalize.ts` 592–902: the envelope, and the rows the session asks for rather than the stream.
use super::ClaudeNormalizer;
use super::outcome::ClaudeFailure;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, ApprovalOption, CanonicalRequestType, RuntimeErrorClass, RuntimeEvent, RuntimeEventBase, RuntimeEventRaw,
    RuntimeEventRawSource, RuntimeSessionState, SessionExitedPayload, UserInputQuestion,
};
use rt::json::{Map, Value};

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
        todo!()
    }

    /// `session.started`. A new provider session starts un-compacting: the phase belongs to the CLI process that opened it.
    pub fn session_started(&self, resume: Option<Value>, message: Option<&str>) -> RuntimeEvent {
        todo!()
    }

    /// `session.state.changed`, deduped on the **state**, not on the reason: `system/status` alone is ~3 frames per turn and `api_retry` one
    /// per attempt (fixtures README observation 6).
    pub fn session_state_changed(&self, state: RuntimeSessionState, reason: Option<&str>, detail: Option<Value>) -> Vec<RuntimeEvent> {
        todo!()
    }

    /// `session.exited`.
    pub fn session_exited(&self, input: SessionExitedPayload) -> RuntimeEvent {
        todo!()
    }

    /// `runtime.warning` on the turn in flight.
    pub fn warning(&self, message: &str, detail: Option<Value>, failure: Option<ClaudeFailure>) -> RuntimeEvent {
        todo!()
    }

    /// `runtime.error` on the turn in flight.
    pub fn error(
        &self,
        message: &str,
        error_class: RuntimeErrorClass,
        detail: Option<Value>,
        failure: Option<ClaudeFailure>,
    ) -> RuntimeEvent {
        todo!()
    }

    /// `request.opened`. Every native-callback approval blocks the provider until it is answered or cancelled, so none is dismissible (§4.2).
    pub fn request_opened(&self, input: ClaudeRequestOpened) -> RuntimeEvent {
        todo!()
    }

    /// `request.resolved`.
    pub fn request_resolved(&self, input: ClaudeRequestResolved) -> RuntimeEvent {
        todo!()
    }

    /// `user-input.requested`. The provider's own callback is blocked on the answer, so it is not dismissible (§4.2).
    pub fn user_input_requested(&self, input: ClaudeUserInputRequested) -> RuntimeEvent {
        todo!()
    }

    /// `user-input.resolved`.
    pub fn user_input_resolved(&self, input: ClaudeUserInputResolved) -> RuntimeEvent {
        todo!()
    }

    /// `ExitPlanMode`: the plan is a client-owned card, never the SDK's gate (§4.5). Deduped per turn on the plan body plus the tool-use id,
    /// because the same plan arrives twice: once on the assistant snapshot and once through `canUseTool`.
    pub fn proposed_plan_completed(&self, input: ClaudeProposedPlan) -> Vec<RuntimeEvent> {
        todo!()
    }
}
