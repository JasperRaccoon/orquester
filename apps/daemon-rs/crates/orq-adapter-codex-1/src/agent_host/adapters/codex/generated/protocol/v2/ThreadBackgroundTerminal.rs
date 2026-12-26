//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadBackgroundTerminal.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::LegacyAppPathString;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadBackgroundTerminal {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub item_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub process_id: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub command: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cwd: LegacyAppPathString,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub os_pid: Option<i64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cpu_percent: Option<f64>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub rss_kb: Option<i64>,
}
