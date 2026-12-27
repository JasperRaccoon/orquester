//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ChatgptAuthTokensRefreshParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ChatgptAuthTokensRefreshReason;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatgptAuthTokensRefreshParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reason: ChatgptAuthTokensRefreshReason,
    /// Workspace/account identifier that Codex was previously using.
    ///
    /// Clients that manage multiple accounts/workspaces can use this as a hint
    /// to refresh the token for the correct workspace.
    ///
    /// This may be `null` when the prior auth state did not include a workspace
    /// identifier (`chatgpt_account_id`).
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub previous_account_id: Option<Option<String>>,
}
