//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginMarketplaceEntry.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::{MarketplaceInterface, PluginSummary};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginMarketplaceEntry {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    /// Local marketplace file path when the marketplace is backed by a local file.
    /// Remote-only catalog marketplaces do not have a local path.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub path: Option<AbsolutePathBuf>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub interface: Option<MarketplaceInterface>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub plugins: Vec<PluginSummary>,
}
