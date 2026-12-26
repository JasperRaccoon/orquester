//! Port of apps/daemon/src/agent-profile/adapters/opencode/jsonc.test.ts
use super::{Segment, assert_jsonc_object, set_jsonc};
use rt::json::Value;
use serde_json::json;

fn set(text: &str, path: &[Segment], value: Value) -> String {
    set_jsonc(text, path, Some(&value)).unwrap()
}
fn remove(text: &str, path: &[Segment]) -> String {
    set_jsonc(text, path, None).unwrap()
}

/// a member whose comma follows a comment, or a leading-comma layout, is removed cleanly
#[test]
fn a_member_whose_comma_follows_a_comment_or_a_leading_comma_layout_is_removed_cleanly() {
    assert_eq!(remove("{\n  \"a\": 1 /* note */,\n  \"b\": 2\n}\n", &["a".into()]), "{\n  \"b\": 2\n}\n");
    assert_eq!(remove(r#"{ "a": 1 /* note */, "b": 2 }"#, &["a".into()]), r#"{ "b": 2 }"#);
    assert_eq!(remove("{\n  \"a\": 1\n  , \"b\": 2\n}\n", &["a".into()]), "{\n  \"b\": 2\n}\n");
    assert_eq!(remove("{\n  \"a\": 1 /* c */,\n  \"b\": 2\n}\n", &["b".into()]), "{\n  \"a\": 1 /* c */\n}\n");
    assert_eq!(
        remove("{\n  \"plugin\": [\n    \"a\" /* first */,\n    \"b\"\n  ]\n}\n", &["plugin".into(), 0.into()]),
        "{\n  \"plugin\": [\n    \"b\"\n  ]\n}\n"
    );
    let left = remove("{\n  \"x\": 0\n  , \"a\": 1\n  , \"b\": 2\n}\n", &["a".into()]);
    assert_eq!(Value::Object(assert_jsonc_object(&left).unwrap()), json!({ "x": 0, "b": 2 }));
}

const BASE: &str = r#"{
  "$schema": "https://opencode.ai/config.json",
  // first comment
  "a": 1,
  "b": {
    "x": 1, // x note
    "y": [1, 2],
  },
  /* block */
  "c": "last" // c note
}
"#;

/// `BASE.replace(from, to)`, which must change it.
#[track_caller]
fn base_with(from: &str, to: &str) -> String {
    assert!(BASE.contains(from));
    BASE.replacen(from, to, 1)
}

/// appending a member keeps the last member's same-line comment on its line
#[test]
fn appending_a_member_keeps_the_last_members_same_line_comment_on_its_line() {
    assert_eq!(
        set(BASE, &["d".into()], json!({ "k": "v" })),
        base_with("\"c\": \"last\" // c note\n", "\"c\": \"last\", // c note\n  \"d\": {\n    \"k\": \"v\"\n  }\n")
    );
    assert_eq!(
        set(BASE, &["b".into(), "z".into()], json!(true)),
        base_with("    \"y\": [1, 2],\n", "    \"y\": [1, 2],\n    \"z\": true,\n"),
        "a trailing comma layout keeps its trailing comma"
    );
}

/// removing a member takes only its own line, whatever its position
#[test]
fn removing_a_member_takes_only_its_own_line_whatever_its_position() {
    assert_eq!(remove(BASE, &["a".into()]), base_with("  \"a\": 1,\n", ""));
    assert_eq!(remove(BASE, &["b".into(), "x".into()]), base_with("    \"x\": 1, // x note\n", ""));
    assert_eq!(
        remove(BASE, &["c".into()]),
        base_with("  },\n  /* block */\n  \"c\": \"last\" // c note\n", "  }\n  /* block */\n"),
        "the last member hands back the previous comma"
    );
    assert_eq!(remove(BASE, &["nope".into()]), BASE);
}

/// removing the only member before a trailing comma leaves a valid empty object
#[test]
fn removing_the_only_member_before_a_trailing_comma_leaves_a_valid_empty_object() {
    let text = "{\n  \"mcp\": {\n    // an override\n    \"shared\": { \"enabled\": false },\n  },\n}\n";
    let out = remove(text, &["mcp".into(), "shared".into()]);
    assert_eq!(out, "{\n  \"mcp\": {\n    // an override\n  },\n}\n");
    assert_eq!(Value::Object(assert_jsonc_object(&out).unwrap()), json!({ "mcp": {} }));
}

/// CRLF files keep CRLF
#[test]
fn crlf_files_keep_crlf() {
    let text = "{\r\n  \"a\": 1\r\n}\r\n";
    assert_eq!(set(text, &["b".into()], json!({ "c": 1 })), "{\r\n  \"a\": 1,\r\n  \"b\": {\r\n    \"c\": 1\r\n  }\r\n}\r\n");
    assert_eq!(remove("{\r\n  \"a\": 1,\r\n  \"b\": 2\r\n}\r\n", &["a".into()]), "{\r\n  \"b\": 2\r\n}\r\n");
}
