//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSectionListParams.ts
use serde::{Deserialize, Serialize};

/// Parameters for listing independently persisted thread sections.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadSectionListParams {
    /// Opaque pagination cursor returned by a previous call.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    /// Maximum number of sections to return.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
}
