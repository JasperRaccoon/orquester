//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/EnvironmentAddParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EnvironmentAddParams {
    pub environment_id: String,
    pub exec_server_url: String,
    /// Optional WebSocket connection timeout. The server default applies when omitted.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub connect_timeout_ms: Option<Option<i64>>,
}
