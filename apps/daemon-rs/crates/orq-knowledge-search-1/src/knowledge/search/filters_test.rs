//! Port of apps/daemon/src/knowledge/search/filters.test.ts
use super::*;
use orq_api_5::api_pkg::{KnowledgeErrorCode, encode_knowledge_filter_list};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeError;
use serde_json::{Value, json};

fn meta() -> KnowledgeEntryMeta {
    KnowledgeEntryMeta {
        kind: "thread".into(),
        author: Some("Om Patel".into()),
        handle: Some("om_patel5".into()),
        posted_at: Some("2026-10-11".into()),
        saved_at: "2026-10-26T08:00:00.000Z".into(),
        ..Default::default()
    }
}

fn parse(filters: Value) -> Result<KnowledgeEntryFilter> {
    parse_knowledge_filters(Some(&json::from_value(filters).unwrap()))
}
fn parsed(filters: Value) -> KnowledgeEntryFilter {
    parse(filters).unwrap()
}

fn matches(meta: KnowledgeEntryMeta, filter: &KnowledgeEntryFilter) -> bool {
    entry_matches_filter(&meta, filter)
}

#[track_caller]
fn refusal<T: std::fmt::Debug>(result: Result<T>) {
    let error = result.unwrap_err();
    let error = error.downcast_ref::<KnowledgeError>().unwrap();
    assert_eq!(error.code, KnowledgeErrorCode::Invalid);
    assert!(!error.message.trim().is_empty());
}

/// omitted and empty filters leave entries unrestricted
#[test]
fn omitted_and_empty_filters() {
    let empty = parsed(json!({ "kinds": [], "authors": ["  "], "postedAfter": " " }));
    for filter in [parse_knowledge_filters(None).unwrap(), parsed(json!({})), empty] {
        assert!(matches(meta(), &filter));
        assert!(matches(KnowledgeEntryMeta { kind: "note".into(), author: None, handle: None, posted_at: None, ..meta() }, &filter));
    }
}

/// kinds compare case-insensitively and trimmed
#[test]
fn kinds_compare_case_insensitively() {
    let filter = parsed(json!({ "kinds": [" Thread ", "ARTICLE"] }));
    let of = |kind: &str| KnowledgeEntryMeta { kind: kind.into(), ..meta() };
    assert!(matches(meta(), &filter));
    assert!(matches(of("article"), &filter));
    assert!(!matches(of("post"), &filter));
    assert!(matches(of("case  study"), &parsed(json!({ "kinds": ["Case Study"] }))));
}

/// authors match the display name or the handle, with or without @
#[test]
fn authors_match_name_or_handle() {
    for value in ["om patel", "OM  PATEL", "@om_patel5", "Om_Patel5"] {
        assert!(matches(meta(), &parsed(json!({ "authors": [value] }))), "{value}");
    }
    assert!(!matches(meta(), &parsed(json!({ "authors": ["hridoyreh"] }))));
    assert!(!matches(KnowledgeEntryMeta { author: None, handle: None, ..meta() }, &parsed(json!({ "authors": ["om patel"] }))));
}

/// years use postedAt, else savedAt
#[test]
fn years_use_posted_at_else_saved_at() {
    let of = |posted_at: Option<&str>, saved_at: &str| KnowledgeEntryMeta { posted_at: posted_at.map(Into::into), saved_at: saved_at.into(), ..meta() };
    assert_eq!(entry_year(&meta()), "2026");
    assert_eq!(entry_year(&of(None, "2025-01-02T00:00:00.000Z")), "2025");
    let filter = parsed(json!({ "years": ["2025"] }));
    assert!(!matches(meta(), &filter));
    assert!(matches(of(Some("2025-04-22"), &meta().saved_at), &filter));
    assert!(matches(of(None, "2025-12-31T23:00:00.000Z"), &filter));
    refusal(parse(json!({ "years": ["26"] })));
}

/// date bounds are inclusive, compare dates on the day, and posted bounds drop undated entries
#[test]
fn date_bounds() {
    let posted = |posted_at: Option<&str>| KnowledgeEntryMeta { posted_at: posted_at.map(Into::into), ..meta() };
    let same_day = parsed(json!({ "postedAfter": "2026-10-11", "postedBefore": "2026-10-11" }));
    assert!(matches(meta(), &same_day));
    assert!(matches(posted(Some("2026-10-11T23:59:00Z")), &same_day), "a date-time on the bound's day passes a bare-date bound");
    assert!(!matches(posted(Some("2026-10-12")), &same_day));
    assert!(!matches(posted(None), &parsed(json!({ "postedAfter": "2000-01-01" }))));
    let saved = parsed(json!({ "savedAfter": "2026-10-26T09:00:00Z" }));
    assert!(!matches(meta(), &saved), "full date-times compare exactly");
    assert!(matches(KnowledgeEntryMeta { saved_at: "2026-10-26T09:00:00.000Z".into(), ..meta() }, &saved));
    assert!(matches(posted(None), &parsed(json!({ "savedBefore": "2026-12-31" }))), "saved bounds ignore postedAt");
}

/// invalid input is refused with a readable message
#[test]
fn invalid_input_is_refused() {
    let many: Vec<String> = (0..=KNOWLEDGE_FILTER_MAX_VALUES).map(|i| format!("k{i}")).collect();
    for filters in [
        json!({ "postedAfter": "yesterday" }),
        json!({ "savedBefore": "2026-13-45" }),
        json!({ "savedAfter": "2026-12-01T09" }),
        json!({ "postedBefore": "2026-12-01T25:00" }),
        json!({ "kinds": many }),
    ] {
        refusal(parse(filters));
    }
}

/// comma and JSON lists preserve filter values; malformed wire input is refused
#[test]
fn filter_lists() {
    let split = |value: &str| split_filter_list(Some(value), None).unwrap();
    let list = |values: &[&str]| Some(values.iter().map(|value| (*value).to_owned()).collect::<Vec<_>>());
    assert_eq!(split(" thread, ,article "), list(&["thread", "article"]));
    assert_eq!(split(""), None);
    assert_eq!(split_filter_list(None, None).unwrap(), None);
    // The JSON form, for values holding a comma; it round-trips the client's encoding.
    assert_eq!(split(r#" ["Smith, John", " Om ", ""] "#), list(&["Smith, John", "Om"]));
    for values in [&["Smith, John", "om"][..], &["[weird"], &["thread", "article"], &[r#"a "quote", and \ a backslash"#]] {
        assert_eq!(split_filter_list(encode_knowledge_filter_list(values).as_deref(), None).unwrap(), list(values));
    }
    assert_eq!(split("[]"), None);
    refusal(split_filter_list(Some("[Smith, John"), Some("authors")));
    refusal(split_filter_list(Some(r#"["a", 3]"#), Some("kinds")));
    refusal(split_filter_list(Some(" [{}]"), None));
}
