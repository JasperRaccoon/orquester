//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillsConfigWriteParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillsConfigWriteParams {
    /// Path-based selector.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub path: Option<Option<AbsolutePathBuf>>,
    /// Name-based selector.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub name: Option<Option<String>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub enabled: bool,
}
