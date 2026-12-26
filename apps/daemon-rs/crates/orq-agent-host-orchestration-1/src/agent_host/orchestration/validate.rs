//! Port of apps/daemon/src/agent-host/orchestration/validate.ts
//!
//! Command-body validation (spec §4.1 "Input bounds", §6.2).
//!
//! The §4.1 rules are enforced **here**, in orchestration, so no adapter can forget them: the bounds are stated once in the agent-chat
//! contracts and checked once on the way in. Everything in this module is pure.
//!
//! `Option<&Value>` is TS's `unknown`: `None` is `undefined`, as `body.get("field")` gives it. Every refusal is an `INVALID_COMMAND`
//! [`AgentChatCommandError`], which `?` turns into an `rt::Error`.
use super::errors::AgentChatCommandError;
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, AttachmentRef, CompactCommandIdle, ComposerContextRecord, InteractionMode, ModelSelection, RuntimeMode,
};
use serde_json::{Map, Value};

/// This module's result: the refusal, typed.
pub type ValidationResult<T> = Result<T, AgentChatCommandError>;

/// A command's body; anything but an object is an empty one.
pub fn require_body(value: Value) -> Map<String, Value> {
    if let Value::Object(body) = value { body } else { Map::new() }
}

/// Every §6.2 command carries the client-minted idempotency key.
pub fn require_command_id(body: &Map<String, Value>) -> ValidationResult<String> {
    todo!()
}

/// `field` names the value in the refusal; default `runtimeMode`.
pub fn parse_runtime_mode(value: Option<&Value>, field: Option<&str>) -> ValidationResult<RuntimeMode> {
    todo!()
}

/// Absent: `default`.
pub fn parse_interaction_mode(value: Option<&Value>) -> ValidationResult<InteractionMode> {
    todo!()
}

/// `/approval`'s `decision`.
pub fn parse_approval_decision(value: Option<&Value>) -> ValidationResult<ApprovalDecision> {
    todo!()
}

/// `field` names the value in the refusal; default `modelSelection`.
pub fn parse_model_selection(value: Option<&Value>, field: Option<&str>) -> ValidationResult<ModelSelection> {
    todo!()
}

/// One flat string, trimmed, ≤ `MAX_TURN_INPUT_CHARS` (§4.1). With `allow_empty` (TS default false) an absent one is `""`.
///
/// The text is **never rewritten** beyond trimming (§4.6.9): Claude's only user-side command invocation is a text block whose first
/// character is `/`, so no prefix, indent or wrapper may ever be added to a turn.
pub fn parse_turn_input(value: Option<&Value>, allow_empty: bool) -> ValidationResult<String> {
    todo!()
}

/// References only, each rebuilt from its known fields; the whole set is refused if any member fails (§6.3). `field` names the value in
/// the refusal; default `attachments`.
pub fn parse_attachments(value: Option<&Value>, field: Option<&str>) -> ValidationResult<Vec<AttachmentRef>> {
    todo!()
}

/// `/turn`'s composer chips; `None` when absent.
pub fn parse_composer_context(value: Option<&Value>) -> ValidationResult<Option<Vec<ComposerContextRecord>>> {
    todo!()
}

/// The approval or question a command answers.
pub fn parse_request_id(body: &Map<String, Value>) -> ValidationResult<String> {
    todo!()
}

/// `/user-input`'s answers, by question id.
pub fn parse_answers(value: Option<&Value>) -> ValidationResult<Map<String, Value>> {
    todo!()
}

/// `/user-input`'s attachments, by question id; `None` when absent.
pub fn parse_attachments_by_question_id(value: Option<&Value>) -> ValidationResult<Option<IndexMap<String, Vec<AttachmentRef>>>> {
    todo!()
}

/// `targetTurnCount` is a non-negative integer; anything else is 400 (§6.2).
pub fn parse_target_turn_count(value: Option<&Value>) -> ValidationResult<i64> {
    todo!()
}

/// `/task/stop`'s `taskId`: the id of a roster row, never empty.
pub fn parse_task_id(value: Option<&Value>) -> ValidationResult<String> {
    todo!()
}

/// `/interrupt`'s `turnId`; `None` when absent.
pub fn parse_optional_turn_id(value: Option<&Value>) -> ValidationResult<Option<String>> {
    todo!()
}

/// `/compact`'s optional `idle` precondition (`CompactCommandBody::idle`): `None` when absent, the turn it names otherwise. A malformed
/// one is refused rather than read as a plain compaction: the daemon sends it to compact ONLY an idle chat, never to compact regardless.
pub fn idle_compaction_of(body: &Map<String, Value>) -> ValidationResult<Option<CompactCommandIdle>> {
    todo!()
}

/// `/turn`'s `declineApprovals` (a redirect over pending approvals): absent, or a list of request ids, at most a hundred, each a non-empty
/// string. Repeats are dropped, keeping the first place.
pub fn parse_decline_approvals(value: Option<&Value>) -> ValidationResult<Option<Vec<String>>> {
    todo!()
}
