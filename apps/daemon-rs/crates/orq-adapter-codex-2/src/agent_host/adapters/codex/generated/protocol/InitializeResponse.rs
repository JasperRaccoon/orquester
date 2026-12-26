//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/InitializeResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::AbsolutePathBuf;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InitializeResponse {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub user_agent: String,
    /// Absolute path to the server's $CODEX_HOME directory.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub codex_home: AbsolutePathBuf,
    /// Platform family for the running app-server target, for example
    /// `"unix"` or `"windows"`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub platform_family: String,
    /// Operating system for the running app-server target, for example
    /// `"macos"`, `"linux"`, or `"windows"`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub platform_os: String,
}
