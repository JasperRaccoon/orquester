//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ApplicationNetworkRequirements.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::NetworkDomainPermission;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ApplicationNetworkRequirements {
    /// When enabled, only explicitly allowed exact domains may be contacted.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enabled: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub domains: IndexMap<String, NetworkDomainPermission>,
}
