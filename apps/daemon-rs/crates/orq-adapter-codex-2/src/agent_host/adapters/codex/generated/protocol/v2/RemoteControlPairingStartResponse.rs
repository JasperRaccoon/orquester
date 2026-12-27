//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RemoteControlPairingStartResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoteControlPairingStartResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub pairing_code: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub manual_pairing_code: Option<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub environment_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub expires_at: i64,
}
