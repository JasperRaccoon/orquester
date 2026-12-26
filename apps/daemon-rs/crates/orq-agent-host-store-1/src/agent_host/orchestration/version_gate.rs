//! Port of apps/daemon/src/agent-host/orchestration/version-gate.ts
//!
//! Agent host: the minimum-CLI-version gate (spec §3.2).
//!
//! An out-of-range CLI is refused **with the required version in the message** at session start, rather than started and allowed to fail on
//! the first unrecognised frame. A version the probe could not read is never a refusal: we cannot tell, and refusing on "unknown" would
//! make a working install unusable.
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;

/// The host-side floor: OpenCode and Antigravity have a pinned one, the other adapters declare their validated range themselves (§10).
#[allow(dead_code)]
const fn minimum_cli_version(adapter: AgentAdapterId) -> Option<&'static str> {
    match adapter {
        AgentAdapterId::Opencode => Some("1.14.19"),
        AgentAdapterId::Antigravity => Some("1.5.1"),
        AgentAdapterId::Claude | AgentAdapterId::Codex | AgentAdapterId::Grok => None,
    }
}

/// [`check_minimum_version`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionGateResult {
    pub ok: bool,
    /// Why not, for the user. Present exactly when `ok` is false.
    pub message: Option<String>,
}

/// Whether `version` of the adapter's CLI may be used. `None`, like a blank one, is unknown, and passes.
pub fn check_minimum_version(adapter: AgentAdapterId, version: Option<&str>) -> VersionGateResult {
    let _ = (adapter, version);
    todo!()
}
