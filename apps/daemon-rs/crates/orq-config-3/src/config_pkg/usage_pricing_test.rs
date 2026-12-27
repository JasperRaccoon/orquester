//! Port of packages/config/src/usage-pricing.test.ts
use super::test_support::same;
use super::*;
use indexmap::IndexMap;
use rt::json::Value;
use serde_json::json;

/// a malformed price or mapping is dropped on its own, and unknown fields survive a rewrite
#[test]
fn a_malformed_price_or_mapping_is_dropped_on_its_own() {
    let parsed = parse_usage_pricing_file(&json!({
        "version": 1,
        "note": "kept",
        "overrides": {
            " gpt-6-astra ": { "input": 10, "output": 50, "cacheRead": 1 },
            "negative": { "input": -1, "output": 2 },
            "no-output": { "input": 1 },
            "": { "input": 1, "output": 1 }
        },
        "aliases": { "my-model": "claude-opus-5-5", "self": "self", "bad": 3 }
    }));
    same(&parsed.overrides, json!({ "gpt-6-astra": { "input": 10, "output": 50, "cacheRead": 1 } }));
    same(&parsed.aliases, json!({ "my-model": "claude-opus-5-5" }));
    assert_eq!(serialize_usage_pricing_file(&parsed)["note"], "kept");
}

/// an edit replaces the edited model's entries only; invalid entries and fields a newer writer added are written back
#[test]
fn an_edit_replaces_the_edited_models_entries_only() {
    let read = parse_usage_pricing_file(&json!({
        "overrides": {
            "house-model": { "input": 2, "output": 8, "tier": "batch" },
            " edited ": { "input": 1, "output": 1 },
            "future-model": { "input": "per-request", "output": 1 }
        },
        "aliases": { "my-model": "claude-opus-5-5", "bad": 3 }
    }));
    same(&read.overrides["house-model"], json!({ "input": 2, "output": 8 }));
    let patch = UsagePricingPatch {
        overrides: Some(IndexMap::from([("edited".into(), Some(UsageModelRatesConfig { input: 3.0, output: 4.0, ..Default::default() }))])),
        aliases: Some(IndexMap::from([("my-model".into(), None)])),
    };
    let next = patch_usage_pricing_file(&read, &patch);
    same(
        &serialize_usage_pricing_file(&next),
        json!({
            "version": 1,
            "overrides": {
                "house-model": { "input": 2, "output": 8, "tier": "batch" },
                "future-model": { "input": "per-request", "output": 1 },
                "edited": { "input": 3, "output": 4 }
            },
            "aliases": { "bad": 3 }
        }),
    );
    same(&next.overrides, json!({ "house-model": { "input": 2, "output": 8 }, "edited": { "input": 3, "output": 4 } }));
}

/// a file that is not an object reads as no prices
#[test]
fn a_file_that_is_not_an_object_reads_as_no_prices() {
    assert_eq!(parse_usage_pricing_file(&json!([1, 2])), UsagePricingFile::default());
    assert_eq!(parse_usage_pricing_file(&Value::Null), UsagePricingFile::default());
}
