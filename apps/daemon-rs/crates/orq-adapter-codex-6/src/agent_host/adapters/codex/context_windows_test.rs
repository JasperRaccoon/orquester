use super::*;
use serde_json::json;

/// No TS counterpart: the TS suite reads a well-formed catalogue only. The expected values are what the TS functions answer.
#[test]
fn an_odd_catalogue_row_costs_only_itself() {
    let catalogue = json!({ "models": [
        null, 7, [], {}, { "slug": "no-window" }, { "slug": 5, "context_window": 1000 }, { "slug": "zero", "context_window": 0, "max_context_window": "9" },
        { "slug": "default-only", "context_window": 1000 },
        { "slug": "max-only", "max_context_window": 2000, "effective_context_window_percent": 101 },
        { "slug": "fraction", "context_window": 1000, "max_context_window": 1001, "effective_context_window_percent": 92.5 }
    ] });
    let windows = parse_codex_context_windows(&catalogue.to_string()).unwrap();
    let read: Vec<_> = windows.iter().map(|(slug, window)| (slug.as_str(), window.default_raw, window.max_raw, window.effective_percent)).collect();
    assert_eq!(read, [("default-only", 1000.0, 1000.0, 95.0), ("max-only", 2000.0, 2000.0, 95.0), ("fraction", 1000.0, 1001.0, 92.5)]);

    let models = ["fraction", "unknown"].map(|slug| ProviderModel { slug: slug.to_owned(), ..Default::default() });
    let offered = with_codex_auto_compact(&models, &windows);
    let limits = offered[0].auto_compact.as_ref().unwrap();
    assert_eq!((limits.key.as_str(), limits.max_tokens, limits.default_tokens), ("fraction", Some(925), Some(925)));
    assert!(offered[1].auto_compact.is_none());

    for nothing in ["null", "[]", r#"{"models":{}}"#] {
        assert!(parse_codex_context_windows(nothing).unwrap().is_empty());
    }
    assert!(parse_codex_context_windows("no json").is_err());
}
