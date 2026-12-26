//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/InitializeParams.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::{ClientInfo, InitializeCapabilities};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InitializeParams {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub client_info: ClientInfo,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub capabilities: Option<InitializeCapabilities>,
}
