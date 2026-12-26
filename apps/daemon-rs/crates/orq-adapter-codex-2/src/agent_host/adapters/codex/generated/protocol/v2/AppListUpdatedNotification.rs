//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppListUpdatedNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::AppInfo;

/// EXPERIMENTAL - notification emitted when the app list changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppListUpdatedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub data: Vec<AppInfo>,
}
