//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/SubAgentSource.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::{AgentPath, ThreadId};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SubAgentSource {
    #[serde(rename = "review")]
    Review,
    #[serde(rename = "compact")]
    Compact,
    #[serde(rename = "thread_spawn")]
    ThreadSpawn {
        #[serde(default)]
        parent_thread_id: ThreadId,
        #[serde(default)]
        depth: i64,
        agent_path: Option<AgentPath>,
        agent_nickname: Option<String>,
        agent_role: Option<String>,
    },
    #[serde(rename = "memory_consolidation")]
    MemoryConsolidation,
    #[serde(rename = "other")]
    Other(String),
    /// A value this build does not know, as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for SubAgentSource {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}
