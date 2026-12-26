//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginListParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::PluginListMarketplaceKind;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginListParams {
    /// Optional working directories used to discover repo marketplaces. When omitted,
    /// only home-scoped marketplaces and the official curated marketplace are considered.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cwds: Option<Option<Vec<AbsolutePathBuf>>>,
    /// Optional marketplace kind filter. When omitted, only local marketplaces are queried, plus
    /// the default remote catalog when enabled by feature flag.
    #[serde(deserialize_with = "crate::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub marketplace_kinds: Option<Option<Vec<PluginListMarketplaceKind>>>,
    /// Whether the client requests a fresh remote plugin catalog fetch.
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub force_refetch: Option<bool>,
}
