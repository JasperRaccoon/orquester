//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillsExtraRootsSetParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SkillsExtraRootsSetParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub extra_roots: Vec<AbsolutePathBuf>,
}
