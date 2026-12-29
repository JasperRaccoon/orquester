//! Port of apps/daemon/src/browser-pick.test.ts
use super::clamp_browser_pick_payload;
use serde_json::json;

fn snippet(text: &str) -> String {
    let raw = json!({ "page": {}, "target": { "selector": "p", "tagName": "P", "textSnippet": text } });
    clamp_browser_pick_payload(&raw).unwrap().target.text_snippet
}

/// a secret after a space, an auth scheme or a quote is redacted, and markup after a label is kept
#[test]
fn a_secret_after_a_space_a_scheme_or_a_quote_is_redacted() {
    assert_eq!(snippet("Authorization: Bearer eyJabc next"), "Authorization=<redacted> next");
    assert_eq!(snippet("password: hunter2 next"), "password=<redacted> next");
    assert_eq!(snippet("password: \"hunter2\" next"), "password=<redacted>\" next");
    assert_eq!(snippet("?api_key=abc&page=2"), "?api_key=<redacted>&page=2");
    assert_eq!(snippet("Password: <input name=\"p\">"), "Password=<redacted> <input name=\"p\">");
}

/// every pair of a Cookie header, any auth scheme's value and a quoted key's value are redacted
#[test]
fn every_cookie_pair_any_scheme_and_a_quoted_key_are_redacted() {
    assert_eq!(snippet("Cookie: a=1; sid=SECRET; theme=\"x y\"; b=SECRET next"), "Cookie=<redacted> next");
    assert_eq!(snippet("Authorization: Digest abc next"), "Authorization=<redacted> next");
    assert_eq!(snippet("Authorization: Digest username=\"u\", response=\"SECRET\" next"), "Authorization=<redacted> next");
    assert_eq!(snippet("Authorization: opaque\nHost: example.com"), "Authorization=<redacted>\nHost: example.com");
    assert_eq!(snippet("{\"password\": \"correct \\\"horse\\\" & more\", \"user\": \"ann\"}"), "{\"password=<redacted>\", \"user\": \"ann\"}");
    assert_eq!(snippet("{'Cookie': 'a=1; sid=SECRET', 'x': 1}"), "{'Cookie=<redacted>', 'x': 1}");
    assert_eq!(snippet("<input placeholder=\"Password:\"><p>Cookie: a=1; b=2</p>"), "<input placeholder=\"Password=<redacted>\"><p>Cookie=<redacted></p>");
}
