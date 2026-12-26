//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/UserVerificationProof.ts
use serde::{Deserialize, Serialize};

/// A signature over the exact decoded challenge. The verifier validates and consumes it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserVerificationProof {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub credential_id: String,
    /// Unpadded base64url DER ECDSA signature using P-256 and SHA-256.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub signature: String,
}
