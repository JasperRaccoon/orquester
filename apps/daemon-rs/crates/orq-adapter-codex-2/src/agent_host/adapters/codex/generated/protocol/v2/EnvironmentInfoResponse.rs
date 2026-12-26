//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/EnvironmentInfoResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::EnvironmentShellInfo;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::PathUri;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvironmentInfoResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub shell: EnvironmentShellInfo,
    /// Default working directory reported by the environment, as a canonical file URI.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub cwd: Option<PathUri>,
}
