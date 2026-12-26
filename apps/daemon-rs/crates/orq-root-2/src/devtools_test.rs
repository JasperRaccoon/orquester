//! Port of apps/daemon/src/devtools.test.ts
use super::*;

/// parseDebugPort extracts the loopback port from a puppeteer wsEndpoint
#[test]
fn parse_debug_port_extracts_the_loopback_port() {
    assert_eq!(parse_debug_port("ws://127.0.0.1:41573/devtools/browser/abc-def"), Some(41573));
}

/// parseDebugPort rejects garbage, missing ports and out-of-range values
#[test]
fn parse_debug_port_rejects_garbage() {
    assert_eq!(parse_debug_port("not a url"), None);
    assert_eq!(parse_debug_port(""), None);
    assert_eq!(parse_debug_port("ws://127.0.0.1/devtools/browser/x"), None);
    assert_eq!(parse_debug_port("ws://127.0.0.1:0/devtools/browser/x"), None);
}

/// sanitizeDevtoolsPath accepts normal frontend asset paths
#[test]
fn sanitize_devtools_path_accepts_asset_paths() {
    for path in ["inspector.html", "front_end/entrypoints/inspector/inspector.js"] {
        assert_eq!(sanitize_devtools_path(path).as_deref(), Some(path));
    }
}

/// sanitizeDevtoolsPath rejects traversal, empty segments and junk
#[test]
fn sanitize_devtools_path_rejects_traversal() {
    for path in ["../json/list", "a/../../json", "a//b", "", "a\\b", "%2e%2e/json", &"a".repeat(3000)] {
        assert_eq!(sanitize_devtools_path(path), None, "{path}");
    }
}

/// redactUrlTokens redacts the plain ?token= form
#[test]
fn redact_url_tokens_redacts_the_plain_form() {
    assert_eq!(redact_url_tokens("/ws-devtools/abc?token=SECRET"), "/ws-devtools/abc?token=[redacted]");
    assert_eq!(redact_url_tokens("/api/fs/download?path=x&token=SECRET"), "/api/fs/download?path=x&token=[redacted]");
}

/// redactUrlTokens redacts the percent-encoded token inside the DevTools wss= value
#[test]
fn redact_url_tokens_redacts_the_encoded_form() {
    assert_eq!(
        redact_url_tokens("/devtools-frontend/abc/inspector.html?wss=host%2Fws-devtools%2Fabc%3Ftoken%3DSECRET"),
        "/devtools-frontend/abc/inspector.html?wss=host%2Fws-devtools%2Fabc%3Ftoken%3D[redacted]"
    );
}

/// redactUrlTokens leaves token-free URLs untouched
#[test]
fn redact_url_tokens_leaves_other_urls() {
    assert_eq!(redact_url_tokens("/api/browsers?projectPath=/x"), "/api/browsers?projectPath=/x");
}

/// redactUrlTokens redacts an agent page's signature
#[test]
fn redact_url_tokens_redacts_a_signature() {
    assert_eq!(
        redact_url_tokens("/api/agent-visuals/t1/t1-x-html?exp=123&sig=SECRET"),
        "/api/agent-visuals/t1/t1-x-html?exp=123&sig=[redacted]"
    );
}
