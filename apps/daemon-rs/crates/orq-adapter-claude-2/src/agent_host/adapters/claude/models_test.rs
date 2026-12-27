//! The edges `launch.test.ts` (ported in `orq-adapter-claude-5`) leaves out; the answers are the TS module's.
use super::*;
use rt::json;
use serde_json::json;

fn selection(options: Value) -> ModelSelection {
    json::from_value(json!({ "instanceId": "i", "model": "x", "options": options })).unwrap()
}
fn live() -> ProviderModel {
    let rows = json!([
        { "value": "x", "resolvedModel": "rx", "supportsEffort": true, "supportedEffortLevels": ["low"], "supportsFastMode": true }
    ]);
    to_provider_models(&rows).remove(0)
}

#[test]
fn compares_versions_segment_by_segment() {
    for (version, meets) in [
        ("2.1.121", true),
        ("2.1.120", false),
        ("2.1.121-beta.1", true),
        ("2.1", false),
        ("3", true),
        ("x.y", false),
        ("2.2.0", true),
        ("2.1.1210", true),
    ] {
        assert_eq!(meets_minimum_claude_version(Some(version)), meets, "{version}");
    }
    assert_eq!(parse_claude_version("claude 2.1.210-rc.1+x_y (Claude Code)").as_deref(), Some("2.1.210-rc.1"));
    assert_eq!(parse_claude_version("a1.2.3.4").as_deref(), Some("1.2.3"));
    assert_eq!(parse_claude_version("v1.2"), None);
}

#[test]
fn reads_odd_catalogue_rows_field_by_field() {
    let models = to_provider_models(&json!([
        null, 3, [1], { "value": " " },
        { "value": " default ", "displayName": " D ", "resolvedModel": " claude-opus-4[1M] " },
        { "value": "opus", "resolvedModel": "claude-opus-4[1M]" },
        { "value": "opus", "displayName": "dup" },
        { "value": "h", "displayName": "H", "resolvedModel": "claude-haiku-4-5", "supportsEffort": 1, "supportedEffortLevels": ["low"] },
        { "value": "x", "supportsEffort": true, "supportedEffortLevels": ["low", 3, "high", "odd"], "supportsFastMode": true },
        { "value": "y", "supportedEffortLevels": ["xhigh"] },
    ]));
    let big = json!({ "key": "claude-opus-4", "maxTokens": 1_000_000 });
    assert_eq!(
        json::to_value(&models),
        json!([
            {
                "slug": "default", "name": "Default · opus", "shortName": "Default · opus", "isDefault": true, "capabilities": null,
                "subProvider": "claude-opus-4[1M]", "autoCompact": big,
            },
            { "slug": "opus", "name": "opus", "capabilities": null, "subProvider": "claude-opus-4[1M]", "autoCompact": big },
            {
                "slug": "h", "name": "H", "shortName": "H", "capabilities": null, "subProvider": "claude-haiku-4-5",
                "autoCompact": { "key": "claude-haiku-4-5", "maxTokens": 200_000 },
            },
            {
                "slug": "x", "name": "x",
                "capabilities": { "optionDescriptors": [
                    {
                        "id": "effort", "label": "Effort", "description": "How much reasoning the model spends on a turn.", "type": "select",
                        "options": [
                            { "id": "low", "label": "Low" }, { "id": "high", "label": "High", "isDefault": true },
                            { "id": "odd", "label": "odd" },
                        ],
                    },
                    {
                        "id": "fastMode", "label": "Fast mode", "type": "boolean",
                        "description": "Trade some quality for latency where the plan allows it.",
                    },
                ] },
            },
            {
                "slug": "y", "name": "y",
                "capabilities": { "optionDescriptors": [{
                    "id": "ultracode", "label": "Ultracode", "type": "boolean",
                    "description": "Extra-high effort plus standing dynamic-workflow orchestration.",
                }] },
            },
        ])
    );
    assert_eq!(to_provider_models(&json!({})), vec![]);
}

#[test]
fn names_a_default_without_a_sibling_after_its_resolved_id() {
    let named = |row: Value| to_provider_models(&json!([row])).remove(0);
    let unresolved = named(json!({ "value": "default", "displayName": "D" }));
    assert_eq!((unresolved.name.as_str(), unresolved.short_name.as_deref()), ("D", Some("D")));
    let resolved = named(json!({ "value": "default", "resolvedModel": "r" }));
    assert_eq!((resolved.name.as_str(), resolved.short_name.as_deref()), ("Default · r", Some("Default · r")));
}

#[test]
fn a_live_row_named_like_an_alias_is_not_the_alias() {
    let bare = to_provider_models(&json!([{ "value": "opus" }]));
    assert!(has_known_capabilities(bare.first()));
    assert!(FALLBACK_CLAUDE_MODELS.iter().all(|alias| !has_known_capabilities(Some(alias))));
    assert!(!has_known_capabilities(None));
}

#[test]
fn resolves_an_effort_against_the_models_levels() {
    let live = live();
    let effort = |value: Value, model| resolve_effort_level(Some(&selection(json!([{ "id": "effort", "value": value }]))), model);
    assert_eq!(resolve_effort_level(None, Some(&live)), None, "no level marked as the default");
    assert_eq!(effort(json!(" low "), Some(&live)), Some(EffortLevel::Low));
    assert_eq!(effort(json!("high"), Some(&live)), None);
    assert_eq!(effort(json!("max"), None), Some(EffortLevel::Max), "nothing to check against");
    assert_eq!(effort(json!("huge"), None), None);
    assert_eq!(effort(json!(true), None), None);
}

#[test]
fn a_boolean_option_needs_a_boolean_descriptor() {
    let live = live();
    let resolve =
        |id: &str, value: Value, model| resolve_boolean_option(Some(&selection(json!([{ "id": id, "value": value }]))), model, id);
    assert_eq!(resolve("fastMode", json!(false), Some(&live)), Some(false));
    assert_eq!(resolve("thinking", json!(true), Some(&live)), None);
    assert_eq!(resolve("effort", json!(true), Some(&live)), None, "a select");
    assert_eq!(resolve("fastMode", json!("true"), None), None);
    assert_eq!(resolve("thinking", json!(true), None), Some(true));
}

#[test]
fn finds_a_model_by_slug_or_resolved_id() {
    let models = [live()];
    for (slug, found) in [(Some(" x "), true), (Some("rx"), true), (Some("  "), false), (Some("X"), false), (None, false)] {
        assert_eq!(find_model(&models, slug).is_some(), found, "{slug:?}");
    }
}
