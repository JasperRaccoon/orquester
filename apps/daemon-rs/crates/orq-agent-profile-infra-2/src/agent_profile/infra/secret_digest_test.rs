//! Port of apps/daemon/src/agent-profile/infra/secret-digest.test.ts
use super::SecretDigester;
use rt::json;
use serde_json::json;

/// deepMasked hides every secret spelling at any depth and keeps everything else
#[test]
fn deep_masked_hides_every_secret_spelling_at_any_depth_and_keeps_everything_else() {
    let digester = SecretDigester::new();
    let server = json!({
        "type": "remote",
        "url": "https://mcp.example/mcp",
        "environment": { "JIRA_API_TOKEN": "ATATT-live-token" },
        "env": { "K": "v1" },
        "http_headers": { "Authorization": "Bearer abc" },
        "headers": { "X-Key": "k" },
        "oauth": { "clientId": "public-id", "clientSecret": "s3cret" },
        "nested": [{ "password": "hunter2" }]
    });
    let masked = json::stringify(&digester.deep_masked(&server));
    for secret in ["ATATT-live-token", "v1", "Bearer abc", "\"k\"", "s3cret", "hunter2"] {
        assert!(!masked.contains(secret), "{secret} must not survive");
    }
    for kept in ["https://mcp.example/mcp", "public-id", "JIRA_API_TOKEN", "Authorization"] {
        assert!(masked.contains(kept), "{kept} is not secret");
    }
}
