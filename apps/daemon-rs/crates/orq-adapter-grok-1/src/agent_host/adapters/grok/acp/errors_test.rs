//! Port of apps/daemon/src/agent-host/adapters/grok/acp/errors.test.ts
use super::*;
use serde_json::json;

fn rpc(code: i64, message: &str) -> Error {
    AcpRpcError::new("session/prompt", AcpErrorPayload::new(code, message)).into()
}
fn rpc_with(code: i64, message: &str, data: Value) -> Error {
    AcpRpcError::new("session/prompt", AcpErrorPayload { data: Some(data), ..AcpErrorPayload::new(code, message) }).into()
}

/// acpFailureReason: the codes first, then the CLI's own words on an RPC error only
#[test]
fn acp_failure_reason_reads_codes_then_words_on_rpc_errors_only() {
    use AccountFailureReason::{Auth, UsageLimit};
    assert_eq!(acp_failure_reason(&rpc(-32000, "whatever")), Some(Auth));
    assert_eq!(acp_failure_reason(&rpc(-32003, "whatever")), Some(UsageLimit));
    assert_eq!(acp_failure_reason(&rpc_with(-32603, "Internal error", json!("You are not authenticated."))), Some(Auth), "read in data too");
    assert_eq!(acp_failure_reason(&rpc(-32603, "token refresh failed: invalid_grant")), Some(Auth));
    assert_eq!(acp_failure_reason(&rpc(-32603, "HTTP 429: grok-usage-exhausted")), Some(UsageLimit));
    assert_eq!(acp_failure_reason(&rpc_with(-32603, "Internal error", json!({ "reason": "path not found" }))), None);
    assert_eq!(acp_failure_reason(&Error::new("You are not authenticated.")), None, "never a non-RPC error");
}

/// the auth wording: the CLI's sentences, not a tool's or an MCP server's noise
#[test]
fn the_auth_wording_is_the_clis_sentences() {
    use AccountFailureReason::{Auth, UsageLimit};
    for text in [
        "You are not authenticated.",
        "not logged in",
        "authentication_failed",
        "Authentication required",
        "401 Unauthorized",
        "Run `grok login` to sign in",
        "access token has expired",
    ] {
        assert_eq!(acp_failure_reason(&rpc(-32603, text)), Some(Auth), "{text}");
    }
    for text in ["Transport channel closed, when AuthRequired(stripe)", "authenticated as jasper", "permission denied"] {
        assert_eq!(acp_failure_reason(&rpc(-32603, text)), None, "{text}");
    }
    assert_eq!(acp_failure_reason(&rpc(-32603, "rate limit reached")), Some(UsageLimit));
    assert_eq!(acp_failure_reason(&rpc(-32603, "Too Many Requests")), Some(UsageLimit));
    assert_eq!(acp_failure_reason(&rpc(-32603, "unlimited")), None);
}
