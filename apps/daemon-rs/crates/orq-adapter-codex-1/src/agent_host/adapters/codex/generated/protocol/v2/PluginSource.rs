//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/PluginSource.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum PluginSource {
    #[serde(rename = "local")]
    Local {
        #[serde(default)]
        path: AbsolutePathBuf,
    },
    #[serde(rename = "git")]
    Git {
        #[serde(default)]
        url: String,
        path: Option<String>,
        ref_name: Option<String>,
        sha: Option<String>,
    },
    #[serde(rename = "npm")]
    Npm {
        #[serde(default)]
        package: String,
        /// Optional npm version or version range.
        version: Option<String>,
        /// Optional HTTPS registry URL. Authentication stays in the user's npm config.
        registry: Option<String>,
    },
    #[serde(rename = "remote")]
    Remote,
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for PluginSource {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
