//! Port of packages/api/src/agent-chat/pending.ts
//!
//! Pending approvals and questions, derived from the activity fold (spec §5.1, §6.2), from T3 Code (MIT)
//! `packages/client-runtime/src/pendingRequests.ts`.
//!
//! - The fold keeps a **tombstone set**: a `*.resolved` row (including the `user-input.resolved` row `/dismiss` appends)
//!   closes the request id, so a `*.requested` row arriving out of order can never reopen it.
//! - A `provider.*.respond.failed` row closes a request **only** when its detail says the request was stale or unknown;
//!   any other failure leaves it open so the user can retry.
//! - A question with no decodable option and no custom-answer flag is dropped rather than shown as an unanswerable card.

use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::{
    ApprovalDecision, ApprovalOption, ProviderRequestKind, UserInputPreviewFormat, UserInputQuestion, UserInputQuestionOption,
};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    PendingApproval, PendingRequests, PendingUserInput, ThreadActivityItem, UserInputResponseMode,
};
use serde_json::{Map, Value};
use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::HashMap;

/// The six activity kinds [`derive_pending_requests`] reads.
pub const REQUEST_ACTIVITY_KINDS: [&str; 6] = [
    "approval.requested",
    "approval.resolved",
    "provider.approval.respond.failed",
    "user-input.requested",
    "user-input.resolved",
    "provider.user-input.respond.failed",
];

/// Rewrite a native request type to the canonical approval kind (§5.1). Both the canonical kind and the raw `requestType`
/// are persisted, so a row written by an older adapter is still classifiable.
fn request_kind_from_request_type(request_type: Option<&Value>) -> Option<ProviderRequestKind> {
    match request_type?.as_str()? {
        "command_execution_approval" | "exec_command_approval" | "dynamic_tool_call" => Some(ProviderRequestKind::Command),
        "file_read_approval" => Some(ProviderRequestKind::FileRead),
        "file_change_approval" | "apply_patch_approval" => Some(ProviderRequestKind::FileChange),
        "mcp_elicitation_approval" => Some(ProviderRequestKind::McpElicitation),
        "permission_approval" => Some(ProviderRequestKind::Permission),
        _ => None,
    }
}

/// The server reports a stale or unknown request through the failure text (matched in lower case). A failed reply with
/// any other text stays open so the user can retry.
const STALE_APPROVAL_FAILURE_DETAILS: [&str; 4] = [
    "stale pending approval request",
    "unknown pending approval request",
    "unknown pending permission request",
    "unknown pending codex approval request",
];
const STALE_USER_INPUT_FAILURE_DETAILS: [&str; 4] = [
    "stale pending user-input request",
    "unknown pending user-input request",
    "unknown pending user input request",
    "unknown pending codex user input request",
];

fn is_stale_request_failure(fragments: &[&str], payload: &Map<String, Value>) -> bool {
    let detail = payload.get("detail").and_then(Value::as_str).unwrap_or("").to_lowercase();
    fragments.iter().any(|fragment| detail.contains(fragment))
}

/// A well-formed approval option, or `None`.
fn approval_option(value: &Value) -> Option<ApprovalOption> {
    let record = value.as_object()?;
    let decision = ApprovalDecision::from_name(record.get("decision")?.as_str()?)?;
    let label = record.get("label")?.as_str()?.to_owned();
    let warning = match record.get("warning") {
        None => None,
        Some(Value::String(warning)) => Some(warning.clone()),
        Some(_) => return None,
    };
    Some(ApprovalOption { decision, label, warning, origin: rt::Origin::new() })
}

/// Decode the structured questions of a `user-input.requested` row, dropping any question with no usable option and no
/// custom-answer flag rather than showing an unanswerable card.
///
/// Native question ids and option labels can be answer keys: they are NOT trimmed or normalised anywhere (§4.5: Claude
/// looks answers up by text).
fn parse_questions(value: Option<&Value>) -> Vec<UserInputQuestion> {
    let Some(Value::Array(entries)) = value else { return Vec::new() };
    let mut questions = Vec::new();
    for entry in entries {
        let Some(question) = entry.as_object() else { continue };
        let Some(Value::Array(option_values)) = question.get("options") else { continue };
        let mut options = Vec::new();
        for option_value in option_values {
            let Some(option) = option_value.as_object() else { continue };
            let text = |key: &str| option.get(key).and_then(Value::as_str);
            let Some(label) = text("label") else { continue };
            // Display-only: a preview of any other shape is dropped, never the option.
            let preview = text("preview").filter(|preview| !preview.is_empty());
            options.push(UserInputQuestionOption {
                label: label.to_owned(),
                description: text("description").unwrap_or("").to_owned(),
                value: text("value").map(str::to_owned),
                preview: preview.map(str::to_owned),
                preview_format: preview.and_then(|_| text("previewFormat")).and_then(UserInputPreviewFormat::from_name),
                origin: rt::Origin::new(),
            });
        }
        let allow_custom_answer = question.get("allowCustomAnswer").and_then(Value::as_bool);
        if options.is_empty() && allow_custom_answer == Some(false) {
            continue;
        }
        let text = |key: &str| question.get(key).and_then(Value::as_str).map(str::to_owned);
        let (Some(id), Some(header), Some(question_text)) = (text("id"), text("header"), text("question")) else { continue };
        questions.push(UserInputQuestion {
            id,
            header,
            question: question_text,
            options,
            allow_custom_answer,
            multi_select: Some(question.get("multiSelect") == Some(&Value::Bool(true))),
            is_other: None,
            is_secret: None,
            origin: rt::Origin::ordered(&["id", "header", "question", "options", "multiSelect"]),
        });
    }
    questions
}

/// Tombstones whose closing row is no longer in the list handed to [`derive_pending_requests`].
#[derive(Clone, Copy, Debug, Default)]
pub struct DerivePendingRequestsOptions<'a> {
    /// The ids already resolved.
    pub closed: Option<&'a IndexSet<String>>,
    /// When each was resolved. An id in `closed` without a stamp closes unconditionally.
    pub closed_at: Option<&'a IndexMap<String, String>>,
}

/// Reduce request state once for the host and every client. Takes a slice of rows or of `Rc`s of them.
///
/// **Tombstones are ORDER-AWARE.** A resolution closes the request that *precedes* it; a request stamped strictly *after*
/// it is a different request that reuses the id (Codex restarts its counter with each provider session) and opens fresh.
/// Without the closing half a replayed `*.requested` reopened a dead card once its `*.resolved` row aged out of the 500-row
/// retention window; without the opening half a real approval was swallowed by an old tombstone and the provider blocked
/// forever.
/// `closed` covers the ids whose resolution is no longer IN the list, `closed_at` when that resolution happened.
pub fn derive_pending_requests<A: Borrow<ThreadActivityItem>>(activities: &[A], options: DerivePendingRequestsOptions<'_>) -> PendingRequests {
    let mut approvals: IndexMap<&str, PendingApproval> = IndexMap::new();
    let mut user_inputs: IndexMap<&str, PendingUserInput> = IndexMap::new();
    // The latest resolution seen for an id so far in THIS walk. Seeded tombstones (whose closing row is no longer in the
    // list) are the fallback.
    let mut resolved_at: HashMap<&str, &str> = HashMap::new();

    // True when a tombstone covers a request row: a resolution for the same id happened at or after it, so the row is
    // that resolution's own request, replayed or seen out of order. A row stamped strictly later is a different request
    // that merely reuses the id, and must open.
    let is_closed = |resolved_at: &HashMap<&str, &str>, request_id: &str, created_at: &str| -> bool {
        if let Some(in_walk) = resolved_at.get(request_id) {
            return rt::str16::compare(created_at, in_walk) != Ordering::Greater;
        }
        if !options.closed.is_some_and(|closed| closed.contains(request_id)) {
            return false;
        }
        // A seed with no stamp carries no ordering, so it closes unconditionally.
        match options.closed_at.and_then(|closed_at| closed_at.get(request_id)) {
            None => true,
            Some(seeded) => rt::str16::compare(created_at, seeded) != Ordering::Greater,
        }
    };

    for activity in activities {
        let activity: &ThreadActivityItem = activity.borrow();
        let kind = activity.activity_kind.as_str();
        if !REQUEST_ACTIVITY_KINDS.contains(&kind) {
            continue;
        }
        let Some(payload) = activity.payload.as_object() else { continue };
        // A non-empty string field: TS's `typeof x === "string" && x`.
        let text = |key: &str| rt::json::non_empty(payload.get(key).and_then(Value::as_str));
        let Some(request_id) = text("requestId") else { continue };
        let created_at = activity.created_at.as_str();

        if kind == "approval.requested" {
            // `tool_user_input` is a question, not an approval (§5.1), and a token refresh is not a user-facing decision.
            if is_closed(&resolved_at, request_id, created_at)
                || matches!(text("requestType"), Some("tool_user_input" | "auth_tokens_refresh"))
            {
                continue;
            }
            let request_kind = text("requestKind")
                .and_then(ProviderRequestKind::from_name)
                .or_else(|| request_kind_from_request_type(payload.get("requestType")));
            let options: Vec<ApprovalOption> = match payload.get("options") {
                Some(Value::Array(options)) => options.iter().filter_map(approval_option).collect(),
                _ => Vec::new(),
            };
            let owned = |key: &str| text(key).map(str::to_owned);
            approvals.insert(
                request_id,
                PendingApproval {
                    request_id: request_id.to_owned(),
                    // Older OpenCode approvals do not always carry a recognised kind.
                    request_kind: request_kind.unwrap_or(ProviderRequestKind::Command),
                    created_at: created_at.to_owned(),
                    detail: owned("detail"),
                    reason: owned("reason"),
                    requesting_agent_id: owned("requestingAgentId"),
                    app_name: owned("appName"),
                    // The join key to the card; absent on adapters that do not know which call they are gating.
                    tool_use_id: owned("toolUseId"),
                    options: (!options.is_empty()).then_some(options),
                    origin: rt::Origin::new(),
                },
            );
        } else if kind == "user-input.requested" {
            if is_closed(&resolved_at, request_id, created_at) {
                continue;
            }
            let questions = parse_questions(payload.get("questions"));
            if questions.is_empty() {
                continue;
            }
            let response_mode = (text("responseMode") == Some("message")).then_some(UserInputResponseMode::Message);
            user_inputs.insert(
                request_id,
                PendingUserInput {
                    request_id: request_id.to_owned(),
                    created_at: created_at.to_owned(),
                    questions,
                    response_mode,
                    dismissible: response_mode.is_some(),
                    turn_id: Some(activity.turn_id.clone()),
                    origin: rt::Origin::new(),
                },
            );
        } else if kind == "approval.resolved"
            || (kind == "provider.approval.respond.failed" && is_stale_request_failure(&STALE_APPROVAL_FAILURE_DETAILS, payload))
        {
            // Closes whatever is open for this id, and records WHEN, so a later row is judged by its stamp.
            note_resolved(&mut resolved_at, request_id, created_at);
            approvals.shift_remove(request_id);
        } else if kind == "user-input.resolved"
            || (kind == "provider.user-input.respond.failed" && is_stale_request_failure(&STALE_USER_INPUT_FAILURE_DETAILS, payload))
        {
            note_resolved(&mut resolved_at, request_id, created_at);
            user_inputs.shift_remove(request_id);
        }
    }

    let mut approvals: Vec<PendingApproval> = approvals.into_values().collect();
    rt::sort::sort_by(&mut approvals, |left, right| rt::intl::locale_compare(&left.created_at, &right.created_at));
    let mut user_inputs: Vec<PendingUserInput> = user_inputs.into_values().collect();
    rt::sort::sort_by(&mut user_inputs, |left, right| rt::intl::locale_compare(&left.created_at, &right.created_at));
    PendingRequests { approvals, user_inputs, origin: rt::Origin::new() }
}

/// Record a resolution, keeping the latest stamp for a recycled id.
fn note_resolved<'a>(resolved_at: &mut HashMap<&'a str, &'a str>, request_id: &'a str, created_at: &'a str) {
    let known = resolved_at.get(request_id);
    if known.is_none_or(|known| rt::str16::compare(created_at, known) == Ordering::Greater) {
        resolved_at.insert(request_id, created_at);
    }
}

#[cfg(test)]
#[path = "pending_test.rs"]
mod pending_test;
