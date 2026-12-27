//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/GitInfo.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitInfo {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sha: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub branch: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub origin_url: Option<String>,
}
