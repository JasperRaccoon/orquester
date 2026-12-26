//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSection.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ThreadSectionAppearance;

/// An independently persisted, user-visible thread section.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadSection {
    /// Opaque UUIDv7 identity that remains stable when the section is renamed.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    /// The current user-visible section name.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    /// Optional appearance synchronized across clients.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub appearance: Option<ThreadSectionAppearance>,
}
