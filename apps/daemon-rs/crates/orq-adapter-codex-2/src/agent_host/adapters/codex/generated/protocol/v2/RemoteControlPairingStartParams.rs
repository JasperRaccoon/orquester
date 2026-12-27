//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RemoteControlPairingStartParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoteControlPairingStartParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub manual_code: Option<bool>,
}
