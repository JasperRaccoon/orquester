//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/NetworkPolicyAmendment.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::NetworkPolicyRuleAction;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkPolicyAmendment {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub host: String,
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub action: NetworkPolicyRuleAction,
}
