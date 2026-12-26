//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/InAppBrowserRequirements.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InAppBrowserRequirements {
    pub allow_external_browser_settings_import: Option<bool>,
}
