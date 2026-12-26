//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/NetworkPolicyAmendment.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::NetworkPolicyRuleAction;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkPolicyAmendment {
    pub host: String,
    pub action: NetworkPolicyRuleAction,
}
