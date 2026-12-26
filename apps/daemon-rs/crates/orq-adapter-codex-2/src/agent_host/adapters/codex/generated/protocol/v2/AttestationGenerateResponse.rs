//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AttestationGenerateResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AttestationGenerateResponse {
    /// Opaque client attestation token.
    pub token: String,
}
