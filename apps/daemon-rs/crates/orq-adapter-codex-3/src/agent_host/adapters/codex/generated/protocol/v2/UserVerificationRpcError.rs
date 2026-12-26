//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/UserVerificationRpcError.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::UserVerificationErrorDetails;

/// The error object inside the normal JSON-RPC envelope.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserVerificationRpcError {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub code: i64,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub message: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub data: UserVerificationErrorDetails,
}
