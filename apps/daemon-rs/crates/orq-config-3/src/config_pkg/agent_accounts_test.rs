//! Port of packages/config/src/agent-accounts.test.ts
use super::test_support::same;
use super::*;
use serde_json::json;

/// parseAgentAccounts fills defaults and coerces missing fields
#[test]
fn parse_agent_accounts_fills_defaults() {
    let parsed =
        parse_agent_accounts(&json!({ "accounts": [{ "id": "a1", "agent": "claude", "label": "Work", "createdAt": "t", "importedAt": "t" }] }))
            .unwrap();
    assert_eq!(parsed.accounts[0].email, None);
    assert_eq!(parsed.accounts[0].plan, None);
    assert!(!parsed.accounts[0].needs_reauth);
    same(&parsed.defaults, json!({ "claude": null, "codex": null, "grok": null }));
}

/// parseAgentAccounts rejects an unknown agent
#[test]
fn parse_agent_accounts_rejects_an_unknown_agent() {
    let raw = json!({ "accounts": [{ "id": "x", "agent": "gemini", "label": "g", "createdAt": "t", "importedAt": "t" }] });
    assert!(parse_agent_accounts(&raw).is_err());
}
