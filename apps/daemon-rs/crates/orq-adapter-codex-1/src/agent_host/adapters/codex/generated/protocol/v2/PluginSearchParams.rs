//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginSearchParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::PluginSearchScope;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginSearchParams {
    pub search_term: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub scope: Option<Option<PluginSearchScope>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cwds: Option<Option<Vec<AbsolutePathBuf>>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
}
