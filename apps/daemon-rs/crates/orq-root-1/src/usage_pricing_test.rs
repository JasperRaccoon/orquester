//! Port of apps/daemon/src/usage-pricing.test.ts. (The installed prices are per thread, and so is each test: no `afterEach`.)
use super::*;

const M: i64 = 1_000_000;

fn install(overrides: &[(&str, UsageModelRates)], aliases: &[(&str, &str)]) {
    set_usage_pricing_config(UsagePricingConfig { overrides: overrides.iter().map(|(model, rates)| ((*model).into(), rates.clone())).collect(), aliases: map(aliases) });
}
fn map(aliases: &[(&str, &str)]) -> IndexMap<String, String> {
    aliases.iter().map(|(from, to)| ((*from).into(), (*to).into())).collect()
}
fn input_only() -> SliceTokens {
    SliceTokens { input: M, ..Default::default() }
}
fn one_of_each() -> SliceTokens {
    SliceTokens { input: M, cache_read: M, cache_write: M, output: M, ..Default::default() }
}
#[track_caller]
fn price(model: &str, speed: UsageSpeed, tokens: SliceTokens) -> PricedSlice {
    price_slice(model, speed, &tokens).unwrap()
}

/// an override beats the built-in table, and its omitted cache rates inherit the model's built-in ones
#[test]
fn an_override_beats_the_table_and_inherits_cache_rates() {
    install(&[("claude-opus-5-5", rates(2.0, 8.0, None, None, None))], &[]);
    let priced = price("claude-opus-5-5", UsageSpeed::Standard, one_of_each());
    // input 2 + read (built-in 0.2) + 5m write (built-in 5) + output 8
    assert_eq!(priced.cost_usd, 15.2);
    assert_eq!(priced.rate_source, UsageRateSource::Override);
    assert_eq!(priced.cache_savings_usd, 1.8);
}

/// an override for an unknown model bills cache reads and writes at its input rate unless given
#[test]
fn an_override_for_an_unknown_model_bills_cache_at_input() {
    install(&[("house-model", rates(2.0, 8.0, Some(0.5), None, None))], &[]);
    let priced = price("house-model", UsageSpeed::Standard, one_of_each());
    assert_eq!(priced.cost_usd, 2.0 + 0.5 + 2.0 + 8.0);
    assert_eq!(priced.cache_savings_usd, 1.5);
}

/// an override matches the exact id, then the id without its context tag or date suffix
#[test]
fn an_override_matches_without_tag_or_date() {
    install(&[("claude-opus-4-8", rates(1.0, 1.0, None, None, None))], &[]);
    assert_eq!(price("claude-opus-4-8-20260115", UsageSpeed::Standard, input_only()).cost_usd, 1.0);
    assert_eq!(price("claude-opus-4-8[1m]", UsageSpeed::Standard, input_only()).cost_usd, 1.0);
    assert_eq!(price("Claude-Opus-4-8", UsageSpeed::Standard, input_only()).rate_source, UsageRateSource::Builtin);
}

/// a mapped model is priced as its target, and a mapping cycle is ignored
#[test]
fn a_mapped_model_is_priced_as_its_target() {
    install(&[], &[("my-proxy-opus", "claude-opus-5-5"), ("a", "b"), ("b", "a")]);
    assert_eq!(canonical_model("my-proxy-opus", None), "claude-opus-5-5");
    assert_eq!(canonical_model("a", None), "a");
    assert_eq!(estimate_cost_parts("my-proxy-opus", &input_only()).unwrap().input, 4.0);
    assert!(!aliases_have_cycle(&map(&[("a", "b"), ("b", "c")])));
    assert!(aliases_have_cycle(&map(&[("a", "b"), ("b", "c"), ("c", "a")])));
}

/// fast requests bill at the model's fast tier, and at standard rates when it has none
#[test]
fn fast_requests_bill_at_the_fast_tier() {
    assert_eq!(price("claude-opus-5-5", UsageSpeed::Fast, SliceTokens { input: M, output: M, ..Default::default() }).cost_usd, 8.0 + 40.0);
    assert_eq!(price("claude-sonnet-5-5", UsageSpeed::Fast, input_only()).cost_usd, 2.0);
    assert_eq!(price("gpt-6-astra", UsageSpeed::Ultrafast, SliceTokens { output: M, ..Default::default() }).cost_usd, 300.0);
}

/// models the table can't place are unpriced: family slugs and unknown ids
#[test]
fn models_the_table_cannot_place_are_unpriced() {
    for model in ["opus", "default", "<synthetic>", "made-up"] {
        assert_eq!(resolve_pricing_key(model), None, "{model}");
    }
    assert_eq!(resolve_pricing_key("anthropic/claude-sonnet-4-5-20250929"), Some("claude-sonnet-4-5"));
    assert_eq!(resolve_pricing_key("claude-sonnet-5-5"), Some("claude-sonnet-5-5"));
}

/// a key absorbs date, version and release suffixes, never a name part that makes another model
#[test]
fn a_key_absorbs_version_suffixes_only() {
    for (model, key) in [
        ("claude-opus-4-8-20260115", "claude-opus-4-8"),
        ("claude-sonnet-4-5-2025-09-29", "claude-sonnet-4-5"),
        ("gpt-5.4-codex-preview", "gpt-5.4-codex"),
        ("grok-4.20-0309-non-reasoning", "grok-4.20"),
        ("o4-mini-2025-04-16", "o4-mini"),
        ("gemini-2.5-flash-preview-05-20", "gemini-2.5-flash"),
        ("gemini-2.5-flash-preview-09-2025", "gemini-2.5-flash"),
    ] {
        assert_eq!(resolve_pricing_key(model), Some(key), "{model}");
    }
    for model in [
        "gpt-5-mini",
        "gpt-5-nano",
        "gpt-5-pro",
        "gpt-5-codex-mini",
        "o3-mini",
        "o3-pro",
        "gpt-5.2-pro",
        "gpt-5.5-pro",
        "gpt-5.4-nano",
        "gemini-2.5-flash-lite",
        "gpt-5-mini-2025-08-07",
        "claude-opus-5-6",
        "claude-sonnet-5-6",
        "claude-fable-5-2",
    ] {
        assert_eq!(resolve_pricing_key(model), None, "{model}");
    }
}

/// installing prices bumps the revision the scanners reprice on
#[test]
fn installing_prices_bumps_the_revision() {
    let before = usage_pricing_revision();
    install(&[], &[]);
    assert_eq!(usage_pricing_revision(), before + 1);
}
