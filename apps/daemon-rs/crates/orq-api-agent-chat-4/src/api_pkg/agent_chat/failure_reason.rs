//! Port of packages/api/src/agent-chat/failure-reason.ts
//!
//! Reading an account failure off a thread (workflows §5.4). The workflow engine's account failover must know "this
//! account hit its usage limit" and "this account's login was refused" without matching message text: every adapter
//! stamps `reason` (and, when the provider says, `resetsAt`) on the `runtime.error` / `runtime.warning` it raises, and
//! ingestion carries both onto the persisted payload. This module is the one reader.
//!
//! **The legacy fallback.** A row written by a host from before the field has no `reason`. For that case ONLY, a set of
//! message prefixes the adapters have always written is recognised. A payload that carries a `reason` is never
//! second-guessed by its text, and an unknown `reason` (a newer host's) is not an account failure this reader knows.

use super::thread::{ThreadActivityItem, ThreadActivityTone};
use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::RuntimeFailureReason;
use rt::date::Date;
use rt::{json, str16};
use serde::{Deserialize, Serialize};
use serde_json::Value;

rt::string_enum! {
    /// The reasons that are the ACCOUNT's failure; `overloaded` is the provider's ([`overload_of_activity`]).
    pub enum AccountFailureReason {
        UsageLimit = "usage_limit",
        Auth = "auth",
    }
}

impl From<AccountFailureReason> for RuntimeFailureReason {
    fn from(reason: AccountFailureReason) -> Self {
        match reason {
            AccountFailureReason::UsageLimit => Self::UsageLimit,
            AccountFailureReason::Auth => Self::Auth,
        }
    }
}

/// The account failure an activity names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityFailureReason {
    pub reason: AccountFailureReason,
    /// ISO time the limit resets, when the provider said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// The row's own message (its summary when the payload carries none).
    pub message: String,
    pub tone: ThreadActivityTone,
    /// True when the reason was read off a legacy message prefix, not the field.
    pub legacy: bool,
}

/// The activity kinds an adapter's account failure is written as.
const FAILURE_ACTIVITY_KINDS: &[&str] = &["runtime.error", "runtime.warning"];

/// The message prefixes hosts from before the `reason` field wrote for an account failure, each an adapter's own constant
/// sentence, never provider text. Read only when a row carries no `reason` at all.
const LEGACY_FAILURE_PREFIXES: &[(&str, AccountFailureReason)] = &[
    // The Claude adapter's parked-turn warning (`describe_usage_limit`) and its failed-result hint.
    ("Claude usage limit reached.", AccountFailureReason::UsageLimit),
    // The Grok adapter's `rate_limit` stop.
    ("Grok usage limit reached.", AccountFailureReason::UsageLimit),
    // The Claude adapter's `authentication_failed` hint.
    ("Claude is not logged in", AccountFailureReason::Auth),
];

fn iso_or_undefined(value: Option<&Value>) -> Option<String> {
    let value = value?.as_str()?;
    if str16::trim(value).is_empty() {
        return None;
    }
    Date::parse(value).to_iso_string().ok()
}

/// A legacy Claude parked-turn warning carried the CLI's `rate_limit_info` as its `detail`, whose `resetsAt` is epoch
/// SECONDS: structured, so the reset is still known for a row written before the field.
fn legacy_resets_at(detail: Option<&Value>) -> Option<String> {
    let seconds = json::get_num(detail?, &["resetsAt"])?;
    if !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    Date::new(seconds * 1000.0).to_iso_string().ok()
}

/// The payload's message, the row's summary when it carries none.
fn message_of(activity: &ThreadActivityItem) -> &str {
    json::non_empty(json::get_str(&activity.payload, &["message"])).unwrap_or(&activity.summary)
}

/// The account failure one activity names, or `None`. Only `runtime.error` / `runtime.warning` rows can name one.
pub fn failure_reason_of_activity(activity: &ThreadActivityItem) -> Option<ActivityFailureReason> {
    if !FAILURE_ACTIVITY_KINDS.contains(&activity.activity_kind.as_str()) {
        return None;
    }
    let payload = &activity.payload;
    let message = message_of(activity);

    // An explicit null is a reason that does not read, not an absent one.
    if let Some(reason) = json::get(payload, &["reason"]) {
        return Some(ActivityFailureReason {
            reason: AccountFailureReason::from_name(reason.as_str()?)?,
            resets_at: iso_or_undefined(json::get(payload, &["resetsAt"])),
            message: message.to_owned(),
            tone: activity.tone,
            legacy: false,
        });
    }

    let (_, reason) = *LEGACY_FAILURE_PREFIXES.iter().find(|(prefix, _)| message.starts_with(prefix))?;
    let resets_at = match reason {
        AccountFailureReason::UsageLimit => legacy_resets_at(json::get(payload, &["detail"])),
        AccountFailureReason::Auth => None,
    };
    Some(ActivityFailureReason { reason, resets_at, message: message.to_owned(), tone: activity.tone, legacy: true })
}

/// The provider-capacity failure one activity names (`reason: "overloaded"` on a terminal `runtime.error`), as its
/// message (TS: `{ message }`), or `None`. Not an account failure: [`failure_reason_of_activity`] never returns it, so
/// no workflow fails over on it.
pub fn overload_of_activity(activity: &ThreadActivityItem) -> Option<String> {
    if activity.activity_kind != "runtime.error" {
        return None;
    }
    if json::get_str(&activity.payload, &["reason"]) != Some("overloaded") {
        return None;
    }
    Some(message_of(activity).to_owned())
}

#[cfg(test)]
#[path = "failure_reason_test.rs"]
mod failure_reason_test;
