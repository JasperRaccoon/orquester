//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProjectMoveParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectMoveParams {
    pub project_id: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub before_project_id: Option<Option<String>>,
}
