//! Port of packages/api/src/agent-chat/secret-requests.test.ts
//!
//! `request_secret` results without their value (design 2026-10-14 §5 "Secrets"): the structural strip, wherever a provider
//! keeps the result.
use orq_api_1::api_pkg::agent_chat::session_tools::{SESSION_TOOL_REFERENCE_KEYS, project_session_tool_data};
use orq_api_agent_chat_8::api_pkg::agent_chat::slim::slim_activity_payload;
use orq_api_agent_chat_10::api_pkg::agent_chat::secret_requests::{
    SECRET_REDACTED_TEXT, parse_secret_request_summary, secret_request_record_of, strip_secret_request_values,
};
use rt::json::{spread, stringify, stringify_pretty, to_value};
use serde_json::{Value, json};

const VALUE: &str = "s3cr3t-value-0042";

fn record() -> Value {
    json!({ "name": "API_KEY", "purpose": "Deploy", "outcome": "provided" })
}

fn result() -> Value {
    json!({ "secretRequest": record(), "value": VALUE, "note": "Use it; never print it." })
}

fn text() -> String {
    stringify(&result())
}

fn holds(value: &Value) -> bool {
    stringify(value).contains(VALUE)
}

fn strip(value: &Value) -> Value {
    strip_secret_request_values(value).into_owned()
}

fn strip_text(text: &str) -> Value {
    strip(&json!(text))
}

/// `{ ...a, ...b }`
fn merged(mut a: Value, b: &Value) -> Value {
    spread(a.as_object_mut().unwrap(), b);
    a
}

/// the value is dropped from every provider's record of the result
#[test]
fn the_value_is_dropped_from_every_providers_record() {
    let text = text();
    let shapes = [
        // Claude: the tool_result block, content as blocks or a bare string.
        (
            "claudeBlocks",
            json!({ "toolName": "mcp__orquester__request_secret", "result": { "type": "tool_result", "content": [{ "type": "text", "text": text }] } }),
        ),
        ("claudeString", json!({ "toolName": "mcp__orquester__request_secret", "result": { "type": "tool_result", "content": text } })),
        // Codex: the CallToolResult, text and structuredContent both.
        (
            "codex",
            json!({ "server": "orquester", "tool": "request_secret", "result": { "content": [{ "type": "text", "text": text }], "structuredContent": result() } }),
        ),
        // Grok: ACP content wrappers and a structured rawOutput.
        (
            "grok",
            json!({
                "vendorTool": "orquester__request_secret",
                "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
                "rawOutput": merged(json!({ "type": "Mcp" }), &result())
            }),
        ),
        // OpenCode: the output text.
        ("opencode", json!({ "tool": "orquester-0123456789abcdef_request_secret", "result": text })),
        // Pretty-printed JSON is still JSON.
        ("pretty", json!({ "output": stringify_pretty(&result(), 2) })),
    ];
    for (name, shape) in shapes {
        assert!(holds(&shape), "{name}: the fixture carries the value");
        let stripped = strip(&shape);
        assert!(!holds(&stripped), "{name}: no value left");
        assert!(stringify(&stripped).contains("API_KEY"), "{name}: the record stays");
    }
}

/// a doubly serialised copy — a stringified content array — loses the value too
#[test]
fn a_doubly_serialised_copy_loses_the_value() {
    let content_array = stringify(&json!([{ "type": "text", "text": text() }]));
    assert!(content_array.contains(r#"\"secretRequest\""#), "escaped: no quoted marker in it");
    let shapes = [
        json!(content_array),
        json!({ "output": content_array }),
        json!(stringify(&content_array)),
        json!(stringify(&json!({ "result": content_array }))),
    ];
    for shape in shapes {
        assert!(holds(&shape));
        let stripped = strip(&shape);
        assert!(!holds(&stripped), "{shape}");
        assert!(stringify(&stripped).contains("API_KEY"), "parsed and rewritten, not dropped");
    }
}

/// past the depth bound nothing is passed through unchecked
#[test]
fn past_the_depth_bound_nothing_is_passed_through() {
    let deep = (0..80).fold(json!({ "secretRequest": record(), "value": VALUE }), |inner, _| json!({ "inner": inner }));
    assert!(!holds(&strip(&deep)));
    let deep_text = (0..80).fold(json!(text()), |inner, _| json!([inner]));
    assert!(!holds(&strip(&deep_text)));
}

/// a copy that does not parse as the result is dropped whole
#[test]
fn a_copy_that_does_not_parse_is_dropped_whole() {
    let text = text();
    assert_eq!(strip_text(&text[..text.len() - 5]), json!(SECRET_REDACTED_TEXT));
    assert_eq!(strip_text(&format!("Result: {text}")), json!(SECRET_REDACTED_TEXT));
}

/// text that only mentions the words — this module's own source, prose — is left alone
#[test]
fn text_that_only_mentions_the_words_is_left_alone() {
    let source = [
        "const result = { secretRequest: record, value: VALUE, note: \"x\" };",
        "if (isSecretRequestResult(record) && SECRET_REQUEST_VALUE_KEY in record) { delete out.value; }",
        "The result carries `value` beside a `secretRequest` record.",
        "grep -n \"secretRequest\" src/*.ts | head  # value",
    ]
    .join("\n");
    assert_eq!(strip_text(&source), json!(source));
    assert_eq!(strip(&json!({ "output": source }))["output"], json!(source));
    // …while a cut copy of a real result, escaped or not, is still dropped.
    let escaped = stringify(&text());
    assert_eq!(strip_text(&format!("log: {}", &escaped[..escaped.len() - 10])), json!(SECRET_REDACTED_TEXT));
}

/// unrelated data stays intact, and the input is not mutated
#[test]
fn unrelated_data_stays_intact() {
    let plain = json!({ "command": "ls", "output": "a\nb", "nested": [{ "text": "{\"other\":1}" }] });
    assert_eq!(strip(&plain), plain);
    // An object that merely has a `value` key is not a result.
    let form = json!({ "name": "x", "value": "kept" });
    assert_eq!(strip(&form), form);
    // JSON naming the marker but holding no value: unchanged text.
    let recorded = stringify(&json!({ "secretRequest": record() }));
    assert_eq!(strip_text(&recorded), json!(recorded));
    // The input is never mutated.
    let shape = json!({ "result": { "structuredContent": result() } });
    strip_secret_request_values(&shape);
    assert_eq!(shape["result"]["structuredContent"]["value"], json!(VALUE));
}

/// the row keeps the request's record as its reference — name, purpose, outcome
#[test]
fn the_row_keeps_the_requests_record() {
    let kept = json!({ "name": "request_secret", "references": { "secretRequest": record() } });
    let project = |data: &Value| to_value(&project_session_tool_data(data.as_object().unwrap(), SESSION_TOOL_REFERENCE_KEYS));
    let data = strip(&json!({
        "server": "orquester",
        "tool": "request_secret",
        "sessionTool": { "name": "request_secret" },
        "result": { "content": [{ "type": "text", "text": text() }], "structuredContent": result() }
    }));
    assert_eq!(project(&data), kept);
    let slim = slim_activity_payload(&json!({ "itemType": "mcp_tool_call", "status": "completed", "data": data })).into_owned();
    assert!(!holds(&slim));
    assert_eq!(slim["data"]["sessionTool"], kept);
    // Grok keeps the text the model read in ACP `content` wrappers, read before its `rawOutput`.
    let grok = strip(&json!({
        "vendorTool": "orquester__request_secret",
        "sessionTool": { "name": "request_secret" },
        "content": [{ "type": "content", "content": { "type": "text", "text": text() } }],
        "rawOutput": merged(json!({ "type": "Mcp" }), &result())
    }));
    assert_eq!(project(&grok), kept);
    assert_eq!(to_value(&secret_request_record_of(&record())), record());
    assert_eq!(secret_request_record_of(&json!({ "name": "x", "outcome": "leaked" })), None);
}

/// a summary from untrusted JSON
#[test]
fn a_summary_from_untrusted_json() {
    let summary = json!({ "requestId": "r1", "sessionId": "s1", "name": "K", "prompt": "P", "createdAt": "2026-10-14T00:00:00.000Z" });
    let with = |extra: Value| merged(summary.clone(), &extra);
    let parsed = |value: &Value| to_value(&parse_secret_request_summary(value));
    assert_eq!(parsed(&with(json!({ "purpose": "" }))), summary);
    let why = with(json!({ "purpose": "why" }));
    assert_eq!(parsed(&why), why);
    assert_eq!(parse_secret_request_summary(&with(json!({ "requestId": "" }))), None);
    assert_eq!(parse_secret_request_summary(&Value::Null), None);
    assert_eq!(parse_secret_request_summary(&with(json!({ "prompt": 5 }))), None);
}
