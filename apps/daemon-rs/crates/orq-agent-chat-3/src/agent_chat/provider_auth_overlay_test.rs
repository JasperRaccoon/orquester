//! Port of apps/daemon/src/agent-chat/provider-auth-overlay.test.ts: managed-account auth overlay (§7.7)
use super::*;
use rt::json::from_value;
use serde_json::json;

fn over(mut base: Value, over: Value) -> Value {
    for (key, value) in over.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

fn account(fields: Value) -> AgentAccount {
    let base = json!({
        "id": "acc-1",
        "agent": "claude",
        "label": "Work",
        "email": "w@example.com",
        "plan": "max",
        "needsReauth": false,
        "createdAt": "2026-01-01T00:00:00.000Z",
        "importedAt": "2026-01-01T00:00:00.000Z"
    });
    from_value(over(base, fields)).unwrap()
}

fn snapshot(fields: Value) -> Value {
    over(json!({"id": "claude", "status": "ready", "auth": {"status": "unauthenticated", "type": "firstParty"}}), fields)
}

/// a stale system login is covered by one valid managed account
#[test]
fn a_stale_system_login_is_covered() {
    let out = overlay_managed_account_auth(snapshot(json!({})), &[account(json!({}))], None);
    assert_eq!(out["auth"]["status"], "authenticated");
    assert_eq!(out["auth"]["label"], "Work");
    assert_eq!(out["auth"]["email"], "w@example.com");
}

/// stays unauthenticated when every managed account needs re-auth
#[test]
fn stays_unauthenticated_when_every_account_needs_reauth() {
    let out = overlay_managed_account_auth(snapshot(json!({})), &[account(json!({"needsReauth": true}))], None);
    assert_eq!(out["auth"]["status"], "unauthenticated");
}

/// only the provider's own family counts
#[test]
fn only_the_providers_own_family_counts() {
    let out = overlay_managed_account_auth(snapshot(json!({})), &[account(json!({"agent": "codex"}))], None);
    assert_eq!(out["auth"]["status"], "unauthenticated");
}

/// opencode has no account family and is left alone
#[test]
fn opencode_is_left_alone() {
    let out = overlay_managed_account_auth(snapshot(json!({"id": "opencode"})), &[account(json!({}))], None);
    assert_eq!(out["auth"]["status"], "unauthenticated");
}

/// an authenticated probe is returned as-is
#[test]
fn an_authenticated_probe_is_returned_as_is() {
    let input = snapshot(json!({"auth": {"status": "authenticated", "label": "System"}}));
    assert_eq!(overlay_managed_account_auth(input.clone(), &[account(json!({}))], None), input);
}

/// an error that was only the missing login becomes ready, message dropped
#[test]
fn an_error_that_was_only_the_login_becomes_ready() {
    let out = overlay_managed_account_auth(
        snapshot(json!({"id": "grok", "status": "error", "message": "Grok CLI is installed but not logged in."})),
        &[account(json!({"agent": "grok"}))],
        None,
    );
    assert_eq!(out["status"], "ready");
    assert!(out.get("message").is_none());
    assert_eq!(out["auth"]["status"], "authenticated");
}

/// a non-auth error keeps its status and text
#[test]
fn a_non_auth_error_keeps_its_status() {
    let out = overlay_managed_account_auth(
        snapshot(json!({"id": "codex", "status": "error", "message": "codex was not found.", "auth": {"status": "unknown"}})),
        &[account(json!({"agent": "codex", "id": "c"}))],
        None,
    );
    assert_eq!(out["status"], "error");
    assert_eq!(out["message"], "codex was not found.");
}

/// prefers the family default account for the label
#[test]
fn prefers_the_family_default() {
    let accounts = [account(json!({"id": "a", "label": "A"})), account(json!({"id": "b", "label": "B"}))];
    let defaults = AgentAccountDefaults { claude: Some("b".into()), ..Default::default() };
    let out = overlay_managed_account_auth(snapshot(json!({})), &accounts, Some(&defaults));
    assert_eq!(out["auth"]["label"], "B");
}
