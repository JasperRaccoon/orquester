//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/Model.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::{InputModality, ReasoningEffort};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ModelAvailabilityNux, ModelServiceTier, ModelUpgradeInfo, MultiAgentVersion, ReasoningEffortOption};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Model {
    pub id: String,
    pub model: String,
    pub upgrade: Option<String>,
    pub upgrade_info: Option<ModelUpgradeInfo>,
    pub availability_nux: Option<ModelAvailabilityNux>,
    pub display_name: String,
    pub description: String,
    pub model_specialty: Option<String>,
    pub hidden: bool,
    pub supported_reasoning_efforts: Vec<ReasoningEffortOption>,
    pub default_reasoning_effort: ReasoningEffort,
    pub input_modalities: Vec<InputModality>,
    pub supports_personality: bool,
    /// Multi-agent runtime declared by this model, when available.
    pub multi_agent_version: Option<MultiAgentVersion>,
    /// Deprecated: use `serviceTiers` instead.
    pub additional_speed_tiers: Vec<String>,
    pub service_tiers: Vec<ModelServiceTier>,
    /// Catalog default service tier id for this model, when one is configured.
    pub default_service_tier: Option<String>,
    pub is_default: bool,
}
