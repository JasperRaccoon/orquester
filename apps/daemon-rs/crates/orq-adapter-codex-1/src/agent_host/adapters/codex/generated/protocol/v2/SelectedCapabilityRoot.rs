//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SelectedCapabilityRoot.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::CapabilityRootLocation;

/// A user-selected root that can expose one or more runtime capabilities.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectedCapabilityRoot {
    /// Stable identifier supplied by the capability selection platform.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    /// Where the selected root can be resolved.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub location: CapabilityRootLocation,
}
