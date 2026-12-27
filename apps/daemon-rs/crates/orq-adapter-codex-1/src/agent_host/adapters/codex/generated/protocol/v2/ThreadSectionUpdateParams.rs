//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSectionUpdateParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ThreadSectionAppearance;

/// Parameters for updating an independently persisted thread section.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadSectionUpdateParams {
    /// The stable, server-generated identity of the section to update.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub section_id: String,
    /// The updated user-visible name of the section.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    /// Omit to preserve appearance, use `null` to clear it, or provide a replacement.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub appearance: Option<Option<ThreadSectionAppearance>>,
}
