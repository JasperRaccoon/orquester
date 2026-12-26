//! Port of apps/daemon/src/agent-chat/provider-auth-overlay.ts
//!
//! Managed-account overlay for a provider snapshot's `auth` (spec §7.7).
//!
//! Provider probes use the host's system identity, without a thread account. A usable managed account still authenticates that provider; the
//! daemon overlays it here to avoid a false sign-in warning for an expired system login.
use orq_api_5::api_pkg::{AgentAccount, AgentAccountAgent, AgentAccountDefaults};
use serde_json::Value;

/// Which managed-account family serves which adapter. OpenCode has none.
fn account_family_by_adapter(adapter_id: &str) -> Option<AgentAccountAgent> {
    match adapter_id {
        "claude" => Some(AgentAccountAgent::Claude),
        "codex" => Some(AgentAccountAgent::Codex),
        "grok" => Some(AgentAccountAgent::Grok),
        _ => None,
    }
}

/// The snapshot with its `auth` shown as signed in through a valid managed account of its family (the family's default first), or as it is.
/// A provider whose only fault was "not logged in" becomes `ready` and loses its `message`.
///
/// `snapshot` is a provider snapshot's JSON (`{id, status, message?, auth: {status, type?, label?, email?}}`), whatever else it carries kept
/// in place; one not shaped like it is answered as it is.
pub fn overlay_managed_account_auth(snapshot: Value, accounts: &[AgentAccount], defaults: Option<&AgentAccountDefaults>) -> Value {
    todo!()
}
