//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppBranding.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - app metadata returned by app-list APIs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppBranding {
    pub category: Option<String>,
    pub developer: Option<String>,
    pub website: Option<String>,
    pub privacy_policy: Option<String>,
    pub terms_of_service: Option<String>,
    pub is_discoverable_app: bool,
}
