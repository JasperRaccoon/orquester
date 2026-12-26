//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ClientInfo.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientInfo {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub name: String,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub title: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub version: String,
}
