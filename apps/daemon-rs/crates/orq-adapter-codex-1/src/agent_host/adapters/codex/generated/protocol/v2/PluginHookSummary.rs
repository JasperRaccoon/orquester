//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginHookSummary.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::HookEventName;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginHookSummary {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub key: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub event_name: HookEventName,
}
