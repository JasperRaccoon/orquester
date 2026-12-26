//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ConversationSummary.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::{ConversationGitInfo, SessionSource, ThreadId};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConversationSummary {
    pub conversation_id: ThreadId,
    pub path: String,
    pub preview: String,
    pub timestamp: Option<String>,
    pub updated_at: Option<String>,
    pub model_provider: String,
    pub cwd: String,
    pub cli_version: String,
    pub source: SessionSource,
    pub git_info: Option<ConversationGitInfo>,
}
