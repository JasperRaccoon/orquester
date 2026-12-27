//! What secret-requests.test.ts (ported in orq-api-agent-chat-11, which has the crates it needs) leaves open: the exact text a
//! stripped record becomes, as the TS module writes it.
use super::*;
use serde_json::json;

/// a stripped record keeps its other keys in order, a rewritten text is JSON.stringify's, a nested `value` is not the result's
#[test]
fn a_stripped_record_is_rewritten_as_ts_does() {
    let record = json!({
        "a": { "note": 1, "value": "s3", "secretRequest": { "name": "n" }, "z": 2 },
        "t": r#" {"value":"s3","2":1.0,"1":0,"secretRequest":{"value":"kept"}} "#,
        "c": r#"x "secretRequest" : {"#,
    });
    let expected = r#"{"a":{"note":1,"secretRequest":{"name":"n"},"z":2},"t":"{\"1\":0,\"2\":1,\"secretRequest\":{\"value\":\"kept\"}}","c":"[secret redacted]"}"#;
    assert_eq!(json::stringify(&*strip_secret_request_values(&record)), expected);
    let clean = json!({ "secretRequest": [], "value": "s3" });
    assert!(matches!(strip_secret_request_values(&clean), Cow::Borrowed(_)), "a record that is no object marks no result");
}
