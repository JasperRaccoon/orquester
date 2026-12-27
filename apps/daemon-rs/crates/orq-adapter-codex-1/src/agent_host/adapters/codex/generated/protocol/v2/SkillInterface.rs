//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillInterface.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SkillInterface {
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub short_description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub icon_small: Option<AbsolutePathBuf>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub icon_large: Option<AbsolutePathBuf>,
    /// Remote small icon URL from the plugin catalog.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub icon_small_url: Option<String>,
    /// Remote large icon URL from the plugin catalog.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub icon_large_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub brand_color: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub default_prompt: Option<String>,
}
