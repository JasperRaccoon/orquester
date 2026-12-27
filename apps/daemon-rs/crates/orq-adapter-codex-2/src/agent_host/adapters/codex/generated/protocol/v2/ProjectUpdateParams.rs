//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProjectUpdateParams.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ProjectRoot;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectUpdateParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub project_id: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub name: Option<Option<String>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub roots: Option<Option<Vec<ProjectRoot>>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Option<IndexMap<String, String>>>,
}
