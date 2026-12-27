//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/WindowsSandboxSetupStartParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::WindowsSandboxSetupMode;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowsSandboxSetupStartParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub mode: WindowsSandboxSetupMode,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<AbsolutePathBuf>>,
}
