//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/WindowsSandboxSetupCompletedNotification.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::WindowsSandboxSetupMode;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowsSandboxSetupCompletedNotification {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub mode: WindowsSandboxSetupMode,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub success: bool,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub error: Option<String>,
}
