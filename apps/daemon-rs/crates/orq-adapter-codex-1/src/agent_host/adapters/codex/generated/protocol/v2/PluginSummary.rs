//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginSummary.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{PluginAuthPolicy, PluginAvailability, PluginDisabledReason, PluginInstallPolicy, PluginInstallPolicySource, PluginInterface, PluginShareContext, PluginSource};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginSummary {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    /// Backend remote plugin identifier when available.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub remote_plugin_id: Option<String>,
    /// Version advertised by the remote marketplace backend when available.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub version: Option<String>,
    /// Version of the locally materialized plugin package when available.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub local_version: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    /// Remote sharing context associated with this plugin when available.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub share_context: Option<PluginShareContext>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source: PluginSource,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub installed: bool,
    /// Unix timestamp in seconds when the remote plugin was installed, when available.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub installed_at: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enabled: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub install_policy: PluginInstallPolicy,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub install_policy_source: Option<PluginInstallPolicySource>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub must_show_installation_interstitial: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub auth_policy: PluginAuthPolicy,
    /// Availability state for installing and using the plugin.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub availability: PluginAvailability,
    /// Why the remote plugin is unavailable, when provided by plugin-service.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub disabled_reason: Option<PluginDisabledReason>,
    /// Raw plugin-service plan identifiers eligible to install the plugin.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub eligible_plan_types: Option<Vec<String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub interface: Option<PluginInterface>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub keywords: Vec<String>,
}
