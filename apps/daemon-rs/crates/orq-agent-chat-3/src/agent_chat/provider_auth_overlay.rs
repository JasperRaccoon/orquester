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
    let Value::Object(mut snapshot) = snapshot else { return snapshot };
    let Some(Value::Object(before)) = snapshot.get("auth") else { return Value::Object(snapshot) };
    let auth_status = before.get("status").and_then(Value::as_str);
    if auth_status == Some("authenticated") {
        return Value::Object(snapshot);
    }
    let Some(family) = snapshot.get("id").and_then(Value::as_str).and_then(account_family_by_adapter) else {
        return Value::Object(snapshot);
    };
    let valid = || accounts.iter().filter(|account| account.agent == family && !account.needs_reauth);
    // Prefer the family default when it is one of the valid ones; else the first.
    let preferred_id = defaults.and_then(|defaults| match family {
        AgentAccountAgent::Claude => defaults.claude.as_deref(),
        AgentAccountAgent::Codex => defaults.codex.as_deref(),
        AgentAccountAgent::Grok => defaults.grok.as_deref(),
    });
    let Some(account) = valid().find(|candidate| Some(candidate.id.as_str()) == preferred_id).or_else(|| valid().next()) else {
        return Value::Object(snapshot);
    };
    let mut auth = before.clone();
    auth.insert("status".into(), "authenticated".into());
    if !auth.contains_key("type") {
        auth.insert("type".into(), "firstParty".into());
    }
    auth.insert("label".into(), account.label.clone().into());
    if let Some(email) = account.email.as_deref().filter(|email| !email.is_empty()) {
        auth.insert("email".into(), email.into());
    }
    // A provider whose only fault was "not logged in" is ready once an account is; any other error (missing binary, bad version) keeps its
    // status and text.
    let only_auth_was_wrong = snapshot.get("status").and_then(Value::as_str) == Some("error") && auth_status == Some("unauthenticated");
    if only_auth_was_wrong {
        snapshot.shift_remove("message");
        snapshot.insert("status".into(), "ready".into());
    }
    snapshot.insert("auth".into(), auth.into());
    Value::Object(snapshot)
}

#[cfg(test)]
#[path = "provider_auth_overlay_test.rs"]
mod provider_auth_overlay_test;
