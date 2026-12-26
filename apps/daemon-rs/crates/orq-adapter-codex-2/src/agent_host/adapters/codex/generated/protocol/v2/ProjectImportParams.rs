//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProjectImportParams.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ProjectRoot;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectImportParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub roots: Vec<ProjectRoot>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Option<IndexMap<String, String>>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub threads: Option<Option<Vec<String>>>,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub idempotency_key: String,
}
