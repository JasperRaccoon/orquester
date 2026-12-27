//! The answers TS only casts: an odd entry costs itself, never the answer it came in.
use super::*;
use rt::json::from_value;
use serde_json::json;

/// one provider without a usable default keeps the others' defaults
#[test]
fn odd_provider_default_costs_only_itself() {
    let answer = json!({ "all": [], "connected": ["a"], "default": { "a": "model-a", "b": null, "c": 3 } });
    let providers: ProviderListResponse = from_value(answer).unwrap();
    assert_eq!(providers.default, Some(IndexMap::from([("a".to_owned(), "model-a".to_owned())])));
    let none: ProviderListResponse = from_value(json!({ "default": null })).unwrap();
    assert_eq!(none, ProviderListResponse::default());
}

/// a command whose hints hold something else keeps its string hints
#[test]
fn odd_hint_costs_only_itself() {
    let row: OpenCodeCommandRow = from_value(json!({ "name": "review", "hints": ["$1", null, "$2"] })).unwrap();
    assert_eq!(row.hints, Some(vec!["$1".to_owned(), "$2".to_owned()]));
    let row: OpenCodeCommandRow = from_value(json!({ "name": "review", "hints": "$1" })).unwrap();
    assert_eq!(row.hints, None);
}

/// a session status of another shape does not lose the other sessions'
#[test]
fn odd_session_status_costs_only_itself() {
    let map: SessionStatusMap = from_value(json!({ "ses_1": "busy", "ses_2": { "type": "busy" }, "ses_3": null })).unwrap();
    let kinds: Vec<_> = map.values().map(|row| row.as_ref().map(|row| row.r#type.as_str())).collect();
    assert_eq!(kinds, [Some(""), Some("busy"), None]);
}
