//! Port of apps/daemon/src/agent-host/adapters/grok/acp/redact.test.ts
//!
//! Raw-frame redaction. Grok is the one provider whose raw stream is a credential sink, so this is a security test, not a formatting one.
use super::*;
use serde_json::json;

fn redacted(frame: Value) -> String {
    rt::json::stringify(&redact_acp_frame(&frame, RedactAcpOptions::default()))
}

/// every MCP server env value is masked before the line is written
#[test]
fn every_mcp_server_env_value_is_masked() {
    let redacted = redacted(json!({
        "jsonrpc": "2.0",
        "method": "_x.ai/mcp/servers_updated",
        "params": {
            "mcpServers": [{
                "name": "jira-cloud",
                "command": "/usr/bin/node",
                "env": [
                    { "name": "JIRA_HOST", "value": "example.atlassian.net" },
                    { "name": "JIRA_EMAIL", "value": "someone@example.com" },
                    { "name": "JIRA_API_TOKEN", "value": "ATATT3xFfGF0abcdefghijklmnop" }
                ]
            }]
        }
    }));
    assert!(!redacted.contains("ATATT3xFfGF0abcdefghijklmnop"));
    assert!(!redacted.contains("someone@example.com"));
    assert!(!redacted.contains("example.atlassian.net"));
    // The structure survives, so the frame is still diagnosable.
    assert!(redacted.contains("JIRA_API_TOKEN"));
    assert!(redacted.contains("jira-cloud"));
}

/// credential-shaped values are masked wherever they appear
#[test]
fn credential_shaped_values_are_masked_wherever_they_appear() {
    let redacted = redacted(json!({
        "result": { "_meta": { "email": "user@example.com", "agentId": "ee43400e-29f2-5461-beba-192d72851a55", "auth_mode": "Oidc" } }
    }));
    assert!(!redacted.contains("user@example.com"));
    assert!(!redacted.contains("ee43400e"), "agentId is a stable host identifier");
    assert!(redacted.contains("Oidc"), "non-credential fields survive");
}

/// home paths collapse and token shapes are masked inside free text
#[test]
fn home_paths_collapse_and_token_shapes_are_masked_in_free_text() {
    let text = "wrote /var/lib/orquester/daemon/x with Authorization: Bearer abc.def-ghi and sk-abcdefgh1234";
    let frame = json!({ "params": { "update": { "content": { "text": text } } } });
    let redacted = rt::json::stringify(&redact_acp_frame(&frame, RedactAcpOptions { home_dirs: &["/var/lib/orquester".to_owned()] }));
    assert!(!redacted.contains("/var/lib/orquester"));
    assert!(!redacted.contains("abc.def-ghi"));
    assert!(!redacted.contains("sk-abcdefgh1234"));
}

/// a deeply nested frame is bounded rather than walked forever
#[test]
fn a_deeply_nested_frame_is_bounded() {
    let mut deep = json!({ "leaf": "x" });
    for _ in 0..60 {
        deep = json!({ "next": deep });
    }
    let redacted = redacted(deep);
    assert!(redacted.len() < 1_000);
    assert!(!redacted.contains("leaf"));
}

/// an MCP env given as an OBJECT MAP is masked too
#[test]
fn an_mcp_env_given_as_an_object_map_is_masked_too() {
    // R4 #13: Grok's ACP frames use `[{name, value}]`, but `~/.claude.json`, which Grok reads through its Claude-compat layer, stores the same
    // thing as an object map, and only the array spelling was recognised.
    let redacted = redacted(json!({
        "method": "_x.ai/mcp/servers_updated",
        "params": {
            "mcpServers": [{
                "name": "jira-cloud",
                "env": { "JIRA_API_TOKEN": "ATATT3xFfGF0abcdefghijklmnop", "JIRA_HOST": "example.atlassian.net" }
            }]
        }
    }));
    assert!(!redacted.contains("ATATT3xFfGF0abcdefghijklmnop"));
    assert!(!redacted.contains("example.atlassian.net"));
    assert!(redacted.contains("JIRA_API_TOKEN"), "the key survives, the value does not");
}

/// `environment` and `envVars` are env containers too
#[test]
fn environment_and_env_vars_are_env_containers_too() {
    let redacted =
        redacted(json!({ "servers": [{ "environment": { "SECRET": "s3cr3t-value" } }, { "envVars": [{ "name": "K", "value": "v" }] }] }));
    assert!(!redacted.contains("s3cr3t-value"));
    assert!(!redacted.contains("\"v\""));
}
