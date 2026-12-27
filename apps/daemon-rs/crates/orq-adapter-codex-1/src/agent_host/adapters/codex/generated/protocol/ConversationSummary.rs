//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ConversationSummary.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::{ConversationGitInfo, SessionSource, ThreadId};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConversationSummary {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub conversation_id: ThreadId,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub path: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub preview: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub timestamp: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub updated_at: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_provider: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cli_version: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source: SessionSource,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub git_info: Option<ConversationGitInfo>,
}
