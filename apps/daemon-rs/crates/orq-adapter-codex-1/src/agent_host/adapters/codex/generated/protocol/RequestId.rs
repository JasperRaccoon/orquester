//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/RequestId.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    String(String),
    Number(i64),
}
impl Default for RequestId {
    fn default() -> Self {
        Self::String(String::new())
    }
}

/// JavaScript's `String(value)`.
impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::String(v) => f.write_str(v),
            Self::Number(v) => write!(f, "{v}"),
        }
    }
}
impl From<i64> for RequestId {
    fn from(v: i64) -> Self {
        Self::Number(v)
    }
}
impl From<&str> for RequestId {
    fn from(v: &str) -> Self {
        Self::String(v.to_string())
    }
}
