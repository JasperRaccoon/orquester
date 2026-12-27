//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillToolDependency.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillToolDependency {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub r#type: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub value: String,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field", skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}
