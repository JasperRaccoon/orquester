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
use serde::{Deserialize, Serialize};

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

/// The account failure one activity names, or `None`. Only `runtime.error` / `runtime.warning` rows can name one.
pub fn failure_reason_of_activity(_activity: &ThreadActivityItem) -> Option<ActivityFailureReason> {
    todo!()
}

/// The provider-capacity failure one activity names (`reason: "overloaded"` on a terminal `runtime.error`), as its
/// message (TS: `{ message }`), or `None`. Not an account failure: [`failure_reason_of_activity`] never returns it, so
/// no workflow fails over on it.
pub fn overload_of_activity(_activity: &ThreadActivityItem) -> Option<String> {
    todo!()
}
