//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ApplicationRequirements.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ApplicationNetworkRequirements;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ApplicationRequirements {
    pub network: Option<ApplicationNetworkRequirements>,
}
