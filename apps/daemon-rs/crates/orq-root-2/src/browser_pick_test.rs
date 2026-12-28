//! Port of apps/daemon/src/browser-pick.test.ts
use super::clamp_browser_pick_payload;
use serde_json::json;

/// a secret after a space, an auth scheme or a quote is redacted, and markup after a label is kept
#[test]
fn a_secret_after_a_space_a_scheme_or_a_quote_is_redacted() {
    let snippet = |text: &str| {
        let raw = json!({ "page": {}, "target": { "selector": "p", "tagName": "P", "textSnippet": text } });
        clamp_browser_pick_payload(&raw).unwrap().target.text_snippet
    };
    assert_eq!(snippet("Authorization: Bearer eyJabc next"), "Authorization=<redacted> next");
    assert_eq!(snippet("password: hunter2 next"), "password=<redacted> next");
    assert_eq!(snippet("password: \"hunter2\" next"), "password=<redacted>\" next");
    assert_eq!(snippet("?api_key=abc&page=2"), "?api_key=<redacted>&page=2");
    assert_eq!(snippet("Password: <input name=\"p\">"), "Password=<redacted> <input name=\"p\">");
}
