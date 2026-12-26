//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/UserVerificationErrorDetails.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::v2::{UserVerificationCancellationReason, UserVerificationFailureReason, UserVerificationInvalidRequestReason, UserVerificationUnavailableReason};

/// Closed error categories; native diagnostic payloads must not cross this boundary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum UserVerificationErrorDetails {
    #[serde(rename = "invalidRequest")]
    InvalidRequest {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        reason: UserVerificationInvalidRequestReason,
    },
    #[serde(rename = "unavailable")]
    Unavailable {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        reason: UserVerificationUnavailableReason,
    },
    #[serde(rename = "cancelled")]
    Cancelled {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        reason: UserVerificationCancellationReason,
    },
    #[serde(rename = "failed")]
    Failed {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        reason: UserVerificationFailureReason,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for UserVerificationErrorDetails {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
