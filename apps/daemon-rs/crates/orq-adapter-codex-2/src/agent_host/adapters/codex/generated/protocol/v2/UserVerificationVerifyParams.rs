//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/UserVerificationVerifyParams.ts
use serde::{Deserialize, Serialize};

/// Local signing primitive, independent of any pending elicitation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserVerificationVerifyParams {
    /// Unpadded base64url encoding of 1–4096 challenge bytes.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub challenge: String,
    /// Display context already approved by the UI; 1–256 UTF-8 bytes.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub title: String,
    /// Additional display context; at most 4096 UTF-8 bytes.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub description: String,
}
