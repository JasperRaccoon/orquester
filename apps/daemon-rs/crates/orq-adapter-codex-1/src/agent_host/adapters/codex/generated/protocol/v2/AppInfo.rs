//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppInfo.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AppBranding, AppMetadata};

/// EXPERIMENTAL - app metadata returned by app-list APIs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppInfo {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub logo_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub logo_url_dark: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub icon_assets: Option<IndexMap<String, String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub icon_dark_assets: Option<IndexMap<String, String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub distribution_channel: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub branding: Option<AppBranding>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub app_metadata: Option<AppMetadata>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub labels: Option<IndexMap<String, String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub install_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub is_accessible: bool,
    /// Whether this app is enabled in config.toml.
    /// Example:
    /// ```toml
    /// [apps.bad_app]
    /// enabled = false
    /// ```
    #[serde(deserialize_with = "crate::lenient::field")]
    pub is_enabled: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub plugin_display_names: Vec<String>,
}
