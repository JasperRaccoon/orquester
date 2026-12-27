//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/EnvironmentAddParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EnvironmentAddParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub environment_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub exec_server_url: String,
    /// Optional WebSocket connection timeout. The server default applies when omitted.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub connect_timeout_ms: Option<Option<i64>>,
}
