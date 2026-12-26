//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppTemplateSummary.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::AppTemplateUnavailableReason;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppTemplateSummary {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub template_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub category: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub canonical_connector_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub logo_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub logo_url_dark: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub materialized_app_ids: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub reason: Option<AppTemplateUnavailableReason>,
}
