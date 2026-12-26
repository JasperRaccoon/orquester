//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppScreenshot.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppScreenshot {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub file_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub user_prompt: String,
}
