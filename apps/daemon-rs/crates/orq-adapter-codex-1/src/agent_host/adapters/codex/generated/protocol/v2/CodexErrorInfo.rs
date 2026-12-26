//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CodexErrorInfo.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::v2::NonSteerableTurnKind;

/// This translation layer make sure that we expose codex error code in camel case.
///
/// When an upstream HTTP status is available (for example, from the Responses API or a provider),
/// it is forwarded in `httpStatusCode` on the relevant `codexErrorInfo` variant.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all_fields = "camelCase")]
pub enum CodexErrorInfo {
    #[serde(rename = "contextWindowExceeded")]
    ContextWindowExceeded,
    #[serde(rename = "sessionBudgetExceeded")]
    SessionBudgetExceeded,
    #[serde(rename = "usageLimitExceeded")]
    UsageLimitExceeded,
    #[serde(rename = "rateLimitExceeded")]
    RateLimitExceeded,
    #[serde(rename = "serverOverloaded")]
    ServerOverloaded,
    #[serde(rename = "cyberPolicy")]
    CyberPolicy,
    #[serde(rename = "misalignmentPolicyViolation")]
    MisalignmentPolicyViolation,
    #[serde(rename = "httpConnectionFailed")]
    HttpConnectionFailed {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        http_status_code: Option<i64>,
    },
    #[serde(rename = "responseStreamConnectionFailed")]
    ResponseStreamConnectionFailed {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        http_status_code: Option<i64>,
    },
    #[serde(rename = "internalServerError")]
    InternalServerError,
    #[serde(rename = "unauthorized")]
    Unauthorized,
    #[serde(rename = "badRequest")]
    BadRequest,
    #[serde(rename = "threadRollbackFailed")]
    ThreadRollbackFailed,
    #[serde(rename = "sandboxError")]
    SandboxError,
    #[serde(rename = "responseStreamDisconnected")]
    ResponseStreamDisconnected {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        http_status_code: Option<i64>,
    },
    #[serde(rename = "responseTooManyFailedAttempts")]
    ResponseTooManyFailedAttempts {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        http_status_code: Option<i64>,
    },
    #[serde(rename = "activeTurnNotSteerable")]
    ActiveTurnNotSteerable {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        turn_kind: NonSteerableTurnKind,
    },
    #[serde(rename = "other")]
    Other,
    /// A value this build does not know, as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for CodexErrorInfo {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}
