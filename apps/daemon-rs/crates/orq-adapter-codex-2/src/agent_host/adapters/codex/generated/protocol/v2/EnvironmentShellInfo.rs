//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/EnvironmentShellInfo.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvironmentShellInfo {
    /// Stable shell name, for example `zsh`, `bash`, `powershell`, `sh`, or `cmd`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub name: String,
    /// Target-native shell executable path or command name.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub path: String,
}
