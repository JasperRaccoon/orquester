//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/WebSearchToolConfig.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::{WebSearchContextSize, WebSearchLocation};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebSearchToolConfig {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub context_size: Option<WebSearchContextSize>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allowed_domains: Option<Vec<String>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub location: Option<WebSearchLocation>,
}
