//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSectionDeleteParams.ts
use serde::{Deserialize, Serialize};

/// Parameters for deleting an independently persisted thread section.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadSectionDeleteParams {
    /// The stable, server-generated identity of the section to delete.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub section_id: String,
}
