//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillMetadata.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::{SkillDependencies, SkillInterface, SkillScope};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SkillMetadata {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub description: String,
    /// Legacy short_description from SKILL.md. Prefer SKILL.json interface.short_description.
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub short_description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub interface: Option<SkillInterface>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub dependencies: Option<SkillDependencies>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub path: AbsolutePathBuf,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub scope: SkillScope,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enabled: bool,
    /// Owning plugin ID, matching `PluginSummary.id`, when known.
    #[serde(deserialize_with = "crate::lenient::field")]
    pub plugin_id: Option<String>,
}
