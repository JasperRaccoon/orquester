//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginSearchParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::PluginSearchScope;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginSearchParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub search_term: String,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub scope: Option<Option<PluginSearchScope>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cwds: Option<Option<Vec<AbsolutePathBuf>>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
}
