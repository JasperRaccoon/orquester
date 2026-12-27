//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/RemoteControlClient.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoteControlClient {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub client_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub display_name: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub device_type: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub platform: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub os_version: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub device_model: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub app_version: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub last_seen_at: Option<i64>,
}
