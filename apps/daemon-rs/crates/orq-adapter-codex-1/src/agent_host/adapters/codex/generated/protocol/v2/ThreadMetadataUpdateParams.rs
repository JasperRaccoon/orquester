//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadMetadataUpdateParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ThreadMetadataGitInfoUpdateParams;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadMetadataUpdateParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub thread_id: String,
    /// Omit to leave the project unchanged, use an empty string to clear it,
    /// or provide an existing project ID to assign it.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Option<String>>,
    /// Patch the stored Git metadata for this thread.
    /// Omit a field to leave it unchanged, set it to `null` to clear it, or
    /// provide a string to replace the stored value.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub git_info: Option<Option<ThreadMetadataGitInfoUpdateParams>>,
    /// Save the client's Daybreak choice for this persistent thread.
    /// Omitted or null leaves it unchanged. This does not select a turn's
    /// `cyberAccessProgram` or grant access.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub daybreak_enabled: Option<Option<bool>>,
}
