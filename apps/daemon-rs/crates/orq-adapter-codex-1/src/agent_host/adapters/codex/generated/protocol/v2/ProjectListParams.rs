//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProjectListParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ProjectSortKey, SortDirection};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectListParams {
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
    /// Defaults to position. Recency sorting always places empty projects last.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub sort_key: Option<Option<ProjectSortKey>>,
    /// Requires sortKey. Defaults to asc for position and desc for recencyAt.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub sort_direction: Option<Option<SortDirection>>,
}
