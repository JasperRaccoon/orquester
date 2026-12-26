//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/TurnEnvironmentParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::LegacyAppPathString;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnEnvironmentParams {
    pub environment_id: String,
    pub cwd: LegacyAppPathString,
    /// Environment-native runtime workspace roots. Omitted defaults to `cwd`.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub runtime_workspace_roots: Option<Option<Vec<LegacyAppPathString>>>,
}
