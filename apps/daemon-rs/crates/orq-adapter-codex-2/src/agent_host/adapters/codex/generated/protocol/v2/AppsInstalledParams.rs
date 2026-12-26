//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppsInstalledParams.ts
use serde::{Deserialize, Serialize};

/// Read the committed installed connector runtime snapshot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppsInstalledParams {
    /// Optional loaded thread id used to evaluate effective app configuration.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Option<String>>,
    /// When true and Apps are permitted, refresh and publish the hosted connector runtime tool
    /// snapshot first.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub force_refresh: Option<bool>,
}
