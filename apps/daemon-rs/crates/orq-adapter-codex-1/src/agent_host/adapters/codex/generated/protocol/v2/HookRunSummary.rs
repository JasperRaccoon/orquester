//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HookRunSummary.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;
use crate::agent_host::adapters::codex::generated::protocol::v2::{HookEventName, HookExecutionMode, HookHandlerType, HookOutputEntry, HookRunStatus, HookScope, HookSource};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HookRunSummary {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub event_name: HookEventName,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub handler_type: HookHandlerType,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub execution_mode: HookExecutionMode,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub scope: HookScope,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source_path: AbsolutePathBuf,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub source: HookSource,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub display_order: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status: HookRunStatus,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub status_message: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub started_at: i64,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub completed_at: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub duration_ms: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub entries: Vec<HookOutputEntry>,
}
