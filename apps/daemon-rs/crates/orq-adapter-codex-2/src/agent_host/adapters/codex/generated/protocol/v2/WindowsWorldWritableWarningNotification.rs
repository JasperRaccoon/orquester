//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/WindowsWorldWritableWarningNotification.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowsWorldWritableWarningNotification {
    pub sample_paths: Vec<String>,
    pub extra_count: i64,
    pub failed_scan: bool,
}
