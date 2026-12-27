//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AppsListParams.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - list available apps/connectors.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppsListParams {
    /// Opaque pagination cursor returned by a previous call.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    /// Optional page size; defaults to a reasonable server-side value.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
    /// Optional thread id used to evaluate app feature gating from that thread's config.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Option<String>>,
    /// When true, bypass app caches and fetch the latest data from sources.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field", skip_serializing_if = "Option::is_none")]
    pub force_refetch: Option<bool>,
}
