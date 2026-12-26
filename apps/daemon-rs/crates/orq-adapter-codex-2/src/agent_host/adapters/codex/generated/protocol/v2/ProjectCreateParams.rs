//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProjectCreateParams.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ProjectRoot;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectCreateParams {
    pub name: String,
    pub roots: Vec<ProjectRoot>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Option<IndexMap<String, String>>>,
    pub idempotency_key: String,
}
