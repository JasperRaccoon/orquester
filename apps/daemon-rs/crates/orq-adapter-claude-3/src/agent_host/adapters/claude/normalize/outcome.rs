//! `normalize.ts` 4949–5159: how a `result` ended, and why.
use super::state::ClaudeTurnState;
use claude_sdk::SDKMessage;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeErrorClass, RuntimeFailureReason, RuntimeTurnState};

/// The structured failure a warning or error carries (workflows §5.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeFailure {
    pub reason: RuntimeFailureReason,
    /// ISO.
    pub resets_at: Option<String>,
}

/// What [`result_outcome`] reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ResultOutcome {
    pub status: RuntimeTurnState,
    pub error_message: Option<String>,
}

/// Turn status and error from one `result`.
///
/// **`subtype: "success"` does not mean success** (fixtures README observation 13): the unknown-model result is `subtype:"success"` with
/// `is_error:true` and `api_error_status:404`, and the user-facing text is the CLI's own sentence in `result`. Always branch on `is_error` and
/// `api_error_status`. `terminal_reason` is **absent** on a compaction result, so it can never be read unconditionally.
pub(super) fn result_outcome(result: &SDKMessage, failure_hint: Option<&str>) -> ResultOutcome {
    todo!()
}

/// Why a FAILED result failed, when it is an account's doing (workflows §5.4), read off the same structured signals the failure hint is built
/// from, never off the message text. An auth failure wins: a refused login says nothing about the account's limits. A usage limit's reset is
/// the LATEST the rejected windows name, since the account works again only once every one of them has reset. A 529 result is `overloaded`: not
/// the account's failure.
pub(super) fn result_failure(result: &SDKMessage, turn: Option<&ClaudeTurnState>) -> Option<ClaudeFailure> {
    todo!()
}

/// `class` decides retry vs surface vs re-auth (§4.2).
pub(super) fn claude_error_class(result: &SDKMessage) -> RuntimeErrorClass {
    todo!()
}
