//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ModelListParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelListParams {
    /// Opaque pagination cursor returned by a previous call.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    /// Optional page size; defaults to a reasonable server-side value.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
    /// When true, include models that are hidden from the default picker list.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub include_hidden: Option<Option<bool>>,
}
