//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadShellCommandParams.ts
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadShellCommandParams {
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread_id: String,
    /// Shell command string evaluated by the thread's configured shell.
    /// Unlike `command/exec`, this intentionally preserves shell syntax
    /// such as pipes, redirects, and quoting. This runs unsandboxed with full
    /// access rather than inheriting the thread sandbox policy.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub command: String,
    /// Maximum execution time in milliseconds. Defaults to one hour when omitted
    /// or null. Must be non-negative; zero requests an immediate timeout, not
    /// unlimited execution. Does not affect the immediate RPC acknowledgement.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::nullable", skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<Option<i64>>,
}
