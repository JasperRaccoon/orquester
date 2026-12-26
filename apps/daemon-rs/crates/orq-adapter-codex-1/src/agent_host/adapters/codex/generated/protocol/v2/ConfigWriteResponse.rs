//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfigWriteResponse.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::{OverriddenMetadata, WriteStatus};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigWriteResponse {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: WriteStatus,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub version: String,
    /// Canonical path to the config file that was written.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub file_path: AbsolutePathBuf,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub overridden_metadata: Option<OverriddenMetadata>,
}
