//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginInterface.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginInterface {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub display_name: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub short_description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub long_description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub developer_name: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub category: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub capabilities: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub website_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub privacy_policy_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub terms_of_service_url: Option<String>,
    /// Starter prompts for the plugin. Capped at 3 entries with a maximum of
    /// 128 characters per entry.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_prompt: Option<Vec<String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub brand_color: Option<String>,
    /// Local composer icon path, resolved from the installed plugin package.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub composer_icon: Option<AbsolutePathBuf>,
    /// Remote composer icon URL from the plugin catalog.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub composer_icon_url: Option<String>,
    /// Local logo path, resolved from the installed plugin package.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub logo: Option<AbsolutePathBuf>,
    /// Local dark-mode logo path, resolved from the installed plugin package.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub logo_dark: Option<AbsolutePathBuf>,
    /// Remote logo URL from the plugin catalog.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub logo_url: Option<String>,
    /// Remote dark-mode logo URL from the plugin catalog.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub logo_url_dark: Option<String>,
    /// Local screenshot paths, resolved from the installed plugin package.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub screenshots: Vec<AbsolutePathBuf>,
    /// Remote screenshot URLs from the plugin catalog.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub screenshot_urls: Vec<String>,
}
