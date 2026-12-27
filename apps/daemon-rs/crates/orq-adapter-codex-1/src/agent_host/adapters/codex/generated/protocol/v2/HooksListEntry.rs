//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HooksListEntry.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{HookErrorInfo, HookMetadata};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HooksListEntry {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub hooks: Vec<HookMetadata>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub warnings: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub errors: Vec<HookErrorInfo>,
}
