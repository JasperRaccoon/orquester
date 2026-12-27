//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ScheduledTaskSummary.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::v2::ScheduledTaskSchedule;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduledTaskSummary {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub key: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub prompt: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub schedule: ScheduledTaskSchedule,
}
