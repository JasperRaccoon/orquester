//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppBranding.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - app metadata returned by app-list APIs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppBranding {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub category: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub developer: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub website: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub privacy_policy: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub terms_of_service: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub is_discoverable_app: bool,
}
