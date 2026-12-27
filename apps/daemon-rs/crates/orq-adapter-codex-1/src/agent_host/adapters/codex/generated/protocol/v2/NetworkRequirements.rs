//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/NetworkRequirements.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::{NetworkDomainPermission, NetworkUnixSocketPermission};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkRequirements {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enabled: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub http_port: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub socks_port: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_upstream_proxy: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub dangerously_allow_non_loopback_proxy: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub dangerously_allow_all_unix_sockets: Option<bool>,
    /// Canonical network permission map for `experimental_network`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub domains: Option<IndexMap<String, NetworkDomainPermission>>,
    /// When true, only managed allowlist entries are respected while managed
    /// network enforcement is active.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub managed_allowed_domains_only: Option<bool>,
    /// Legacy compatibility view derived from `domains`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allowed_domains: Option<Vec<String>>,
    /// Legacy compatibility view derived from `domains`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub denied_domains: Option<Vec<String>>,
    /// Canonical unix socket permission map for `experimental_network`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub unix_sockets: Option<IndexMap<String, NetworkUnixSocketPermission>>,
    /// Legacy compatibility view derived from `unix_sockets`.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_unix_sockets: Option<Vec<String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_local_binding: Option<bool>,
}
