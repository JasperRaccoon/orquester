//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppInfo.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::v2::{AppBranding, AppMetadata};

/// EXPERIMENTAL - app metadata returned by app-list APIs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppInfo {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub logo_url: Option<String>,
    pub logo_url_dark: Option<String>,
    pub icon_assets: Option<IndexMap<String, String>>,
    pub icon_dark_assets: Option<IndexMap<String, String>>,
    pub distribution_channel: Option<String>,
    pub branding: Option<AppBranding>,
    pub app_metadata: Option<AppMetadata>,
    pub labels: Option<IndexMap<String, String>>,
    pub install_url: Option<String>,
    pub is_accessible: bool,
    /// Whether this app is enabled in config.toml.
    /// Example:
    /// ```toml
    /// [apps.bad_app]
    /// enabled = false
    /// ```
    pub is_enabled: bool,
    pub plugin_display_names: Vec<String>,
}
