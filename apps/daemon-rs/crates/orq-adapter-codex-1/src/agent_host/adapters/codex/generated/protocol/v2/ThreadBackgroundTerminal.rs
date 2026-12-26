//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadBackgroundTerminal.ts
use serde::{Deserialize, Serialize};
use crate::agent_host::adapters::codex::generated::protocol::LegacyAppPathString;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadBackgroundTerminal {
    pub item_id: String,
    pub process_id: String,
    pub command: String,
    pub cwd: LegacyAppPathString,
    pub os_pid: Option<i64>,
    pub cpu_percent: Option<f64>,
    pub rss_kb: Option<i64>,
}
