//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/Model.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::{InputModality, ReasoningEffort};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ModelAvailabilityNux, ModelServiceTier, ModelUpgradeInfo, MultiAgentVersion, ReasoningEffortOption};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Model {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub upgrade: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub upgrade_info: Option<ModelUpgradeInfo>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub availability_nux: Option<ModelAvailabilityNux>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub display_name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_specialty: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub hidden: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub supported_reasoning_efforts: Vec<ReasoningEffortOption>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_reasoning_effort: ReasoningEffort,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub input_modalities: Vec<InputModality>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub supports_personality: bool,
    /// Multi-agent runtime declared by this model, when available.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub multi_agent_version: Option<MultiAgentVersion>,
    /// Deprecated: use `serviceTiers` instead.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub additional_speed_tiers: Vec<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub service_tiers: Vec<ModelServiceTier>,
    /// Catalog default service tier id for this model, when one is configured.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_service_tier: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub is_default: bool,
}
