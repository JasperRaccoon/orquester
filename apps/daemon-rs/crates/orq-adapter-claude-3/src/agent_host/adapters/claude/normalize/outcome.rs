//! `normalize.ts` 4949–5159: how a `result` ended, and why.
use super::state::ClaudeTurnState;
use claude_sdk::SDKMessage;
use orq_adapter_claude_1::agent_host::adapters::claude::classify::{non_negative_int, trimmed_string};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeErrorClass, RuntimeFailureReason, RuntimeTurnState};
use rt::json::{self, Value};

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

/// The CLI reports repeated 529 overload failures as a **success**-subtype result with `api_error_status: 529` and an empty error list; the
/// status code is the only structured failure signal (§4.5 "Traps").
fn is_overloaded_result(result: &SDKMessage) -> bool {
    result.subtype() == Some("success") && result.get("api_error_status").and_then(json::num) == Some(529.0)
}

/// `errors.join(" ").toLowerCase()`, `""` when it is no array.
fn result_errors_text(result: &SDKMessage) -> String {
    let Some(errors) = result.get("errors").and_then(Value::as_array) else {
        return String::new();
    };
    let text = |error: &Value| if error.is_null() { String::new() } else { json::string(error) };
    errors.iter().map(text).collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Failure text for the structured terminal reasons.
fn terminal_result_error(reason: Option<&str>, failure_hint: Option<&str>) -> Option<String> {
    let text = match reason? {
        "api_error" => failure_hint.unwrap_or("Claude gave up after repeated API errors."),
        "malformed_tool_use_exhausted" => "Claude gave up after repeated malformed tool calls.",
        "budget_exhausted" => "Claude stopped: the turn's token budget was exhausted.",
        "structured_output_retry_exhausted" => "Claude could not produce the requested structured output.",
        "tool_deferred_unavailable" => "Claude could not resume a deferred tool call: the tool is no longer available.",
        "turn_setup_failed" => "Claude could not start the turn.",
        "blocking_limit" => "Claude stopped: a usage limit blocked the request.",
        "rapid_refill_breaker" => "Claude stopped: the context refilled too quickly after compaction.",
        "prompt_too_long" => "Claude stopped: the prompt exceeds the model's context window.",
        "image_error" => "Claude stopped: an image in the conversation could not be processed.",
        "model_error" => "Claude stopped: the model returned an error.",
        _ => return None,
    };
    Some(text.to_owned())
}

/// The CLI stamps user aborts explicitly. Interrupting mid-stream yields `aborted_streaming`, which is what the interrupt capture actually
/// recorded, NOT the `aborted_tools` §4.5 predicts (fixtures README observation 13), so both are matched and neither alone is relied on.
fn is_interrupted_result(result: &SDKMessage) -> bool {
    if matches!(result.str("terminal_reason"), Some("aborted_tools" | "aborted_streaming")) {
        return true;
    }
    let errors = result_errors_text(result);
    if errors.contains("interrupt") {
        return true;
    }
    result.subtype() == Some("error_during_execution")
        && result.get("is_error") == Some(&Value::Bool(false))
        && (errors.contains("request was aborted") || errors.contains("interrupted by user") || errors.contains("aborted"))
}

/// Turn status and error from one `result`.
///
/// **`subtype: "success"` does not mean success** (fixtures README observation 13): the unknown-model result is `subtype:"success"` with
/// `is_error:true` and `api_error_status:404`, and the user-facing text is the CLI's own sentence in `result`. Always branch on `is_error` and
/// `api_error_status`. `terminal_reason` is **absent** on a compaction result, so it can never be read unconditionally.
pub(super) fn result_outcome(result: &SDKMessage, failure_hint: Option<&str>) -> ResultOutcome {
    let success = result.subtype() == Some("success");
    let success_tagged_failure = success && result.get("is_error") == Some(&Value::Bool(true));
    let terminal_error = terminal_result_error(result.str("terminal_reason"), failure_hint);
    let structured_error = if is_overloaded_result(result) {
        Some("Claude API is overloaded (529). Try again shortly.".to_owned())
    } else if success_tagged_failure {
        // A success-tagged failure carries the CLI's own user-facing sentence in `result` ("There's an issue with the selected model (…)"),
        // which beats this adapter's generic terminal-reason wording (fixtures README observation 13).
        let status = result.get("api_error_status").filter(|status| status.is_number());
        let generic = || match status {
            Some(status) => format!("Claude turn failed (API status {}).", json::string(status)),
            None => "Claude turn failed.".to_owned(),
        };
        let sentence = trimmed_string(result.get("result")).or_else(|| failure_hint.map(str::to_owned)).or(terminal_error);
        Some(sentence.unwrap_or_else(generic))
    } else {
        terminal_error
    };

    // CLI diagnostic entries must never become the error banner: the interrupt result carries `[ede_diagnostic] …` and nothing else (§4.5).
    let listed_error = if success && !success_tagged_failure {
        None
    } else {
        let errors = result.get("errors").and_then(Value::as_array);
        let mut texts = errors.into_iter().flatten().filter_map(Value::as_str);
        texts.find(|error| !error.starts_with("[ede_diagnostic]")).map(str::to_owned)
    };

    let failed = structured_error.is_some();
    let error_message = listed_error.or(structured_error);
    let status = if failed {
        RuntimeTurnState::Failed
    } else if success {
        RuntimeTurnState::Completed
    } else if is_interrupted_result(result) {
        RuntimeTurnState::Interrupted
    } else if result_errors_text(result).contains("cancel") {
        RuntimeTurnState::Cancelled
    } else {
        RuntimeTurnState::Failed
    };
    ResultOutcome { status, error_message }
}

/// Why a FAILED result failed, when it is an account's doing (workflows §5.4), read off the same structured signals the failure hint is built
/// from, never off the message text. An auth failure wins: a refused login says nothing about the account's limits. A usage limit's reset is
/// the LATEST the rejected windows name, since the account works again only once every one of them has reset. A 529 result is `overloaded`: not
/// the account's failure.
pub(super) fn result_failure(result: &SDKMessage, turn: Option<&ClaudeTurnState>) -> Option<ClaudeFailure> {
    let failure = |reason, resets_at| Some(ClaudeFailure { reason, resets_at });
    let status = non_negative_int(result.get("api_error_status"));
    if turn.is_some_and(|turn| turn.authentication_failure_message.borrow().is_some()) || matches!(status, Some(401 | 403)) {
        return failure(RuntimeFailureReason::Auth, None);
    }
    if let Some(turn) = turn {
        let limits = turn.rate_limits.borrow();
        if !limits.rejected_types.is_empty() || turn.latest_assistant_rate_limited.get() {
            // ISO times of one format: the greatest string is the latest.
            let resets_at = limits.rejected_types.iter().filter_map(|kind| limits.rejected_resets.get(kind)).max().cloned();
            return failure(RuntimeFailureReason::UsageLimit, resets_at);
        }
    }
    // 529: the API had no capacity, the provider's doing, retried shortly (`usage-limit.ts`).
    if is_overloaded_result(result) {
        return failure(RuntimeFailureReason::Overloaded, None);
    }
    None
}

/// `class` decides retry vs surface vs re-auth (§4.2).
pub(super) fn claude_error_class(result: &SDKMessage) -> RuntimeErrorClass {
    match non_negative_int(result.get("api_error_status")) {
        Some(401 | 403) => RuntimeErrorClass::PermissionError,
        Some(400 | 404 | 422) => RuntimeErrorClass::ValidationError,
        _ => RuntimeErrorClass::ProviderError,
    }
}
