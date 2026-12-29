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

/// a secret in JSON escaped as an attribute or as a string is redacted, also one cut off by the end
#[test]
fn a_secret_in_escaped_json_is_redacted() {
    assert_eq!(snippet("<p data-p=\"{&quot;password&quot;:&quot;SEC RET&quot;,&quot;user&quot;:&quot;ann&quot;}\">"), "<p data-p=\"{&quot;password=<redacted>&quot;,&quot;user&quot;:&quot;ann&quot;}\">");
    assert_eq!(snippet("{&#34;password&#34;:&#34;SEC\\&#34;RET&#34;}"), "{&#34;password=<redacted>&#34;}");
    assert_eq!(snippet("{\\\"password\\\":\\\"SEC \\\\\\\"RET\\\",\\\"user\\\":\\\"ann\\\"}"), "{\\\"password=<redacted>\\\",\\\"user\\\":\\\"ann\\\"}");
    assert_eq!(snippet("Authorization: Digest username=\\\"u\\\", response=\\\"SECRET\\\" next"), "Authorization=<redacted> next");
    assert_eq!(snippet("{\"password\":\"SEC RET"), "{\"password=<redacted>");
    assert_eq!(snippet("title=\"Authorization: Digest realm=&quot;a b&quot;, response=&quot;SECRET&quot;\">next"), "title=\"Authorization=<redacted>\">next");
    assert_eq!(snippet("Authorization: Digest realm=\"a b\", response=\"SEC RET"), "Authorization=<redacted>");
}

/// a cookie's pairs after a value with quotes, spaces or JSON are redacted, up to the enclosing quote, tag or line end
#[test]
fn a_cookies_pairs_after_quotes_spaces_or_json_are_redacted() {
    assert_eq!(snippet("Cookie: a=x y; sid=SECRET next"), "Cookie=<redacted> next");
    assert_eq!(snippet("Cookie: p={\"a\":1}; sid=SECRET next"), "Cookie=<redacted> next");
    assert_eq!(snippet("Cookie: a=1; p={\"k\": \"SEC RET\", \"l\":[\"x\"]} next"), "Cookie=<redacted> next");
    assert_eq!(snippet("Cookie: a=it's; sid=SECRET\nHost: x; y=1"), "Cookie=<redacted>\nHost: x; y=1");
    assert_eq!(snippet("\"Cookie: p={\\\"a\\\":\\\"b\\\"}; sid=SECRET\", \"x; y=1\""), "\"Cookie=<redacted>\", \"x; y=1\"");
    assert_eq!(snippet("<a title=\"Cookie: a=1; sid=SECRET\" rel=\"x; y=1\">text; z=1</a>"), "<a title=\"Cookie=<redacted>\" rel=\"x; y=1\">text; z=1</a>");
}

/// a value with spaces is redacted up to its own quote, however often that is escaped or spelled as an apostrophe entity
#[test]
fn a_value_with_spaces_is_redacted_up_to_its_own_quote() {
    let mut text = "{\"password\":\"SEC \\\"R E\\\" T\",\"user\":\"ann\"}".to_owned();
    for depth in 1..=3 {
        let quoted = rt::json::quote(&text);
        text = quoted[1..quoted.len() - 1].to_owned();
        let quote = format!("{}\"", "\\".repeat((1 << depth) - 1));
        assert_eq!(snippet(&text), format!("{{{quote}password=<redacted>{quote},{quote}user{quote}:{quote}ann{quote}}}"));
    }
    assert_eq!(snippet("password=&#39;SEC RET&#39; next"), "password=<redacted>&#39; next");
    assert_eq!(snippet("{\\'password\\':\\'SEC RET\\',\\'user\\':1}"), "{\\'password=<redacted>\\',\\'user\\':1}");
}

/// a Cookie header's nameless pair neither leaks nor ends the redaction
#[test]
fn a_cookies_nameless_pair_is_redacted_with_the_others() {
    assert_eq!(snippet("Cookie: =x; sid=SECRET next"), "Cookie=<redacted> next");
    assert_eq!(snippet("Cookie: a=1; =SECRET next"), "Cookie=<redacted> next");
}

/// a snippet cut at its limit never ends in half a character
#[test]
fn a_cut_snippet_never_ends_in_half_a_character() {
    assert_eq!(snippet(&format!("a{}", "\u{1f600}".repeat(300))), format!("a{}", "\u{1f600}".repeat(199)));
}
