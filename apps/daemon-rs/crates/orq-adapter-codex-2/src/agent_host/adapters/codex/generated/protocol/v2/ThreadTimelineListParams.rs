//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadTimelineListParams.ts
use serde::{Deserialize, Serialize};

/// EXPERIMENTAL - list ordinary and realtime thread history in rollout order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadTimelineListParams {
    pub thread_id: String,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
}
