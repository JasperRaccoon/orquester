//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ExternalAgentConfigImportParams.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::ExternalAgentConfigMigrationItem;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalAgentConfigImportParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub migration_items: Vec<ExternalAgentConfigMigrationItem>,
    /// Optional identifier for the product that initiated the import.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub source: Option<Option<String>>,
    /// Opaque provider identifier supplied by the caller for analytics attribution and import
    /// history display. This does not select the migration source.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<Option<String>>,
    /// Migration-source selector used to produce the migration items. Pass the same value to
    /// detection and import; missing or unrecognized values use the default source.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub migration_source: Option<Option<String>>,
}
