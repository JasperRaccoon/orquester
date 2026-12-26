//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfiguredHookMatcherGroup.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ConfiguredHookHandler;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfiguredHookMatcherGroup {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub matcher: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub hooks: Vec<ConfiguredHookHandler>,
}
