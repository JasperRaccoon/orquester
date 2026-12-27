//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/UserVerificationStatusResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::UserVerificationUnavailableReason;

/// Local readiness only; this neither prompts nor queries server registration.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserVerificationStatusResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub credential_id: Option<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub unavailable_reason: Option<UserVerificationUnavailableReason>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub unavailable_message: Option<String>,
}
