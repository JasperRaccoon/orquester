//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginSkillReadResponse.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginSkillReadResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub contents: Option<String>,
}
