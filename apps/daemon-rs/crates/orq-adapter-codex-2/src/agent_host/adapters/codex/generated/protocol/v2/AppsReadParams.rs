//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppsReadParams.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - read metadata for specific apps/connectors.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppsReadParams {
    /// App ids to read. The server accepts at most 100 ids and deduplicates repeated ids while
    /// preserving their first-request order.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub app_ids: Vec<String>,
    /// Optional loaded thread id used to evaluate effective app configuration.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Option<String>>,
    /// When true, include display-only public tool summaries in the returned metadata.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub include_tools: Option<bool>,
}
