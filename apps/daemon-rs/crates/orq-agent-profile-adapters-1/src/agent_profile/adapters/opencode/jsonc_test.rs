//! Port of apps/daemon/src/agent-profile/adapters/opencode/jsonc.test.ts
use super::{Segment, assert_jsonc_object, insert_jsonc_array_item, insert_jsonc_member, replace_jsonc_object, set_jsonc};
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

/// removing the last member keeps the comments of the one before it
#[test]
fn removing_the_last_member_keeps_the_comments_of_the_one_before_it() {
    let without = |text: &str| remove(text, &["b".into()]);
    assert_eq!(without("{\n  \"a\": 1 // keep me\n  , \"b\": 2\n}"), "{\n  \"a\": 1 // keep me\n}");
    assert_eq!(without("{\n  \"a\": 1, // keep me\n  \"b\": 2 }"), "{\n  \"a\": 1 // keep me\n }");
    assert_eq!(without("{\n  \"a\": 1 // keep me\n  , \"b\": 2 }"), "{\n  \"a\": 1 // keep me\n }");
    assert_eq!(without("{\n  \"a\": 1\n  , \"b\": 2\n}"), "{\n  \"a\": 1\n}");
    assert_eq!(without(r#"{ "a": 1, "b": 2 }"#), r#"{ "a": 1 }"#);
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

/// Not in the TS suite: the smallest rewrite touches only what changed, and a new key that is `null` is not one (`stableStringify` reads
/// `undefined` and `null` the same).
#[test]
fn replacing_an_object_writes_only_the_changed_keys_and_no_new_null() {
    let text = "{\n  \"o\": {\n    \"keep\": 1, // mine\n    \"gone\": 2,\n    \"deep\": { \"a\": 1, \"b\": [1] }\n  }\n}\n";
    let before = assert_jsonc_object(text).unwrap();
    let after = json!({ "keep": 1, "deep": { "a": 2, "b": [1] }, "none": null, "new": "x" });
    let out = replace_jsonc_object(text, &["o".into()], before["o"].as_object(), after.as_object().unwrap()).unwrap();
    assert_eq!(out, "{\n  \"o\": {\n    \"keep\": 1, // mine\n    \"deep\": { \"a\": 2, \"b\": [1] },\n    \"new\": \"x\"\n  }\n}\n");
}

/// Not in the TS suite: offsets are UTF-16 units in the tree and bytes in the text.
#[test]
fn edits_after_text_that_is_not_ascii_land_where_they_should() {
    let text = "{\n  // señal 😀\n  \"é😀\": [\"😀\", \"b\"], // ñ\n  \"z\": 1\n}\n";
    assert_eq!(remove(text, &["é😀".into(), 0.into()]), text.replacen("\"😀\", ", "", 1));
    assert_eq!(remove(text, &["z".into()]), "{\n  // señal 😀\n  \"é😀\": [\"😀\", \"b\"] // ñ\n}\n");
    assert_eq!(set(text, &["z".into()], json!("ü")), text.replacen("\"z\": 1", "\"z\": \"ü\"", 1));
    let item = insert_jsonc_array_item(text, &["é😀".into()], 1, &json!("ø"), None).unwrap();
    assert_eq!(item, text.replacen("\"b\"]", "\"ø\", \"b\"]", 1));
    let member = insert_jsonc_member(text, &[], "k", 1, &json!([1]), Some("[ 1 ]")).unwrap();
    assert_eq!(member, text.replacen("  \"z\"", "  \"k\": [ 1 ],\n  \"z\"", 1));
}
