//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AccountUpdatedNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AuthMode;
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::PlanType;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountUpdatedNotification {
    pub auth_mode: Option<AuthMode>,
    pub plan_type: Option<PlanType>,
}
