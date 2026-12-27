//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RemoteControlPairingStatusParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoteControlPairingStatusParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub pairing_code: Option<Option<String>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub manual_pairing_code: Option<Option<String>>,
}
