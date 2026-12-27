//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProjectMoveParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectMoveParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub project_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub before_project_id: Option<Option<String>>,
}
