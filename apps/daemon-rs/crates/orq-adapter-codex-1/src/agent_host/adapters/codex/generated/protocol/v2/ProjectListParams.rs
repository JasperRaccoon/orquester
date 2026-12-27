//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProjectListParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ProjectSortKey, SortDirection};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectListParams {
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
    /// Defaults to position. Recency sorting always places empty projects last.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub sort_key: Option<Option<ProjectSortKey>>,
    /// Requires sortKey. Defaults to asc for position and desc for recencyAt.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub sort_direction: Option<Option<SortDirection>>,
}
