//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AccountLoginCompletedNotification.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::DesktopOnboardingEntrypoint;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountLoginCompletedNotification {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub login_id: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub success: bool,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub error: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub onboarding_entrypoint: Option<DesktopOnboardingEntrypoint>,
}
