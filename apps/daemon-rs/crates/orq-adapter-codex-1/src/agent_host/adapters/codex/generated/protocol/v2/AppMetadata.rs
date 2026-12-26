//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppMetadata.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::{AppReview, AppScreenshot};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppMetadata {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub review: Option<AppReview>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub categories: Option<Vec<String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sub_categories: Option<Vec<String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub seo_description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub screenshots: Option<Vec<AppScreenshot>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub developer: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub version: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub version_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub version_notes: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub first_party_requires_install: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub show_in_composer_when_unlinked: Option<bool>,
}
