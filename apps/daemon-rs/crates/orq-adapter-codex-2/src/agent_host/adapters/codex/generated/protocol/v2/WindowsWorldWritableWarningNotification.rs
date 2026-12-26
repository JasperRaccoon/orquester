//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/WindowsWorldWritableWarningNotification.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowsWorldWritableWarningNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub sample_paths: Vec<String>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub extra_count: i64,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub failed_scan: bool,
}
