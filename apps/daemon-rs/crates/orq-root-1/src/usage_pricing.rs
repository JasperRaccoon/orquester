//! Port of apps/daemon/src/usage-pricing.ts: API-equivalent prices for usage estimates, the built-in table plus the user's
//! overrides and "map to" aliases (`daemon/usage-pricing.json`). Subscription users don't pay per token, so every figure priced
//! here is labelled an estimate.
//!
//! Prices apply at aggregation time, never at scan time: a changed price reprices all history without rereading a transcript.
//! [`usage_pricing_revision`] tells the scanners when to.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{UsageBuiltinPrice, UsageCostParts, UsageModelRates, UsageSpeed};
use std::cell::{Cell, RefCell};
use std::sync::LazyLock;

struct BuiltinEntry {
    rates: UsageModelRates,
    fast: Option<UsageModelRates>,
    ultrafast: Option<UsageModelRates>,
}

const fn rates(input: f64, output: f64, cache_read: Option<f64>, cache_write5m: Option<f64>, cache_write1h: Option<f64>) -> UsageModelRates {
    UsageModelRates { input, output, cache_read, cache_write5m, cache_write1h }
}

const fn standard(rates: UsageModelRates) -> BuiltinEntry {
    BuiltinEntry { rates, fast: None, ultrafast: None }
}

/// Every rate times `k` (Anthropic's fast mode bills 2x across the board).
fn scaled(rates: &UsageModelRates, k: f64) -> UsageModelRates {
    let by = |rate: Option<f64>| rate.map(|rate| rate * k);
    UsageModelRates {
        input: rates.input * k,
        output: rates.output * k,
        cache_read: by(rates.cache_read),
        cache_write5m: by(rates.cache_write5m),
        cache_write1h: by(rates.cache_write1h),
    }
}

const OPUS_5_5: UsageModelRates = rates(4.0, 20.0, Some(0.2), Some(5.0), Some(8.0));
const OPUS_5: UsageModelRates = rates(5.0, 25.0, Some(0.5), Some(6.25), Some(10.0));
const GPT_5: UsageModelRates = rates(1.25, 10.0, Some(0.125), None, None);
const GPT_5_2: UsageModelRates = rates(1.75, 14.0, Some(0.175), None, None);
const GROK_4_20: UsageModelRates = rates(1.25, 2.5, Some(0.2), None, None);

/// USD per 1,000,000 tokens. Update when models ship. The entries that predate the Usage view keep their values (tests pin
/// them); the rest come from LiteLLM's public table (snapshot 2026-11-02). Columns: input, output, cache read, cache writes by
/// TTL (5m, 1h). A missing 5m rate bills writes at the input rate.
static BUILTIN: LazyLock<IndexMap<&'static str, BuiltinEntry>> = LazyLock::new(|| {
    IndexMap::from([
        ("claude-fable-5", standard(rates(10.0, 50.0, Some(1.0), Some(12.5), Some(20.0)))),
        ("claude-fable-5-1", standard(rates(10.0, 50.0, Some(0.25), Some(12.5), Some(20.0)))),
        ("claude-mythos-5", standard(rates(10.0, 50.0, Some(1.0), Some(12.5), Some(20.0)))),
        ("claude-mythos-5-1", standard(rates(10.0, 50.0, Some(0.25), Some(12.5), Some(20.0)))),
        ("claude-opus-5", BuiltinEntry { rates: OPUS_5, fast: Some(scaled(&OPUS_5, 2.0)), ultrafast: None }),
        // Derived from the CLI's own charges (claude fixtures 17, 18, 19: per-turn costUSD over the frames' token counts).
        ("claude-opus-5-5", BuiltinEntry { rates: OPUS_5_5, fast: Some(scaled(&OPUS_5_5, 2.0)), ultrafast: None }),
        ("claude-opus-4-8", BuiltinEntry { rates: OPUS_5, fast: Some(scaled(&OPUS_5, 2.0)), ultrafast: None }),
        ("claude-opus-4-7", standard(OPUS_5)),
        ("claude-opus-4-6", standard(OPUS_5)),
        ("claude-opus-4-5", standard(OPUS_5)),
        ("claude-sonnet-5-5", standard(rates(2.0, 10.0, Some(0.1), Some(2.5), Some(4.0)))),
        ("claude-sonnet-5", standard(rates(3.0, 15.0, Some(0.3), Some(3.75), Some(6.0)))),
        ("claude-sonnet-4-6", standard(rates(3.0, 15.0, Some(0.3), Some(3.75), Some(6.0)))),
        ("claude-sonnet-4-5", standard(rates(3.0, 15.0, Some(0.3), Some(3.75), Some(6.0)))),
        ("claude-haiku-5-5", standard(rates(0.1, 0.5, Some(0.01), Some(0.125), Some(0.2)))),
        ("claude-haiku-4-5", standard(rates(1.0, 5.0, Some(0.1), Some(1.25), Some(2.0)))),
        ("gpt-6-astra", BuiltinEntry { rates: rates(10.0, 50.0, Some(1.0), Some(12.5), None), fast: Some(rates(20.0, 100.0, Some(2.0), Some(25.0), None)), ultrafast: Some(rates(60.0, 300.0, Some(6.0), Some(75.0), None)) }),
        ("gpt-6-rosalind", standard(rates(15.0, 75.0, Some(1.5), Some(18.75), None))),
        ("gpt-6-sol", BuiltinEntry { rates: rates(2.0, 10.0, Some(0.2), Some(2.5), None), fast: Some(rates(4.0, 20.0, Some(0.4), Some(5.0), None)), ultrafast: None }),
        ("gpt-6.1-sol", BuiltinEntry { rates: rates(2.0, 10.0, Some(0.1), Some(2.5), None), fast: Some(rates(4.0, 20.0, Some(0.2), Some(5.0), None)), ultrafast: Some(rates(12.0, 60.0, Some(0.6), Some(15.0), None)) }),
        ("gpt-6.1-terra", BuiltinEntry { rates: rates(1.0, 5.0, Some(0.05), Some(1.25), None), fast: Some(rates(2.0, 10.0, Some(0.1), Some(2.5), None)), ultrafast: None }),
        ("gpt-6-luna", BuiltinEntry { rates: rates(0.1, 0.5, Some(0.01), Some(0.125), None), fast: Some(rates(0.2, 1.0, Some(0.02), Some(0.25), None)), ultrafast: None }),
        ("gpt-5.6-sol", standard(rates(5.0, 30.0, Some(0.5), None, None))),
        ("gpt-5.6-terra", standard(rates(2.5, 15.0, Some(0.25), None, None))),
        ("gpt-5.6-luna", standard(rates(1.0, 6.0, Some(0.1), None, None))),
        ("gpt-5.5", BuiltinEntry { rates: rates(5.0, 30.0, Some(0.5), None, None), fast: Some(rates(12.5, 75.0, Some(1.25), None, None)), ultrafast: None }),
        ("gpt-5.4", BuiltinEntry { rates: rates(2.5, 15.0, Some(0.25), None, None), fast: Some(rates(5.0, 30.0, Some(0.5), None, None)), ultrafast: None }),
        ("gpt-5.4-mini", standard(rates(0.75, 4.5, Some(0.075), None, None))),
        ("gpt-5.4-codex", standard(GPT_5)),
        ("gpt-5.3-codex", standard(GPT_5_2)),
        ("gpt-5.2", standard(GPT_5_2)),
        ("gpt-5.2-codex", standard(GPT_5_2)),
        ("gpt-5.1-codex", standard(GPT_5)),
        ("gpt-5.1-codex-max", standard(GPT_5)),
        ("gpt-5.1-codex-mini", standard(rates(0.25, 2.0, Some(0.025), None, None))),
        ("gpt-5", standard(GPT_5)),
        ("gpt-5-codex", standard(GPT_5)),
        ("o3", standard(rates(2.0, 8.0, Some(0.5), None, None))),
        ("o4-mini", standard(rates(1.1, 4.4, Some(0.275), None, None))),
        ("gemini-3.1-pro-preview", standard(rates(2.0, 12.0, Some(0.2), None, None))),
        ("gemini-3-flash-preview", standard(rates(0.5, 3.0, Some(0.05), None, None))),
        ("gemini-2.5-pro", standard(rates(1.25, 10.0, Some(0.125), None, None))),
        ("gemini-2.5-flash", standard(rates(0.3, 2.5, Some(0.03), None, None))),
        ("grok-build", standard(rates(2.0, 6.0, Some(0.3), None, None))),
        ("grok-4.7", standard(rates(2.0, 6.0, Some(0.5), None, None))),
        ("grok-4.6", standard(rates(2.0, 6.0, Some(0.5), None, None))),
        ("grok-4.5", standard(rates(2.0, 6.0, Some(0.3), None, None))),
        ("grok-4.3", standard(GROK_4_20)),
        ("grok-4.20", standard(GROK_4_20)),
    ])
});

/// Picker slugs that name a family, not a model: which generation ran is unknown.
const AMBIGUOUS: &[&str] = &["opus", "sonnet", "haiku", "fable", "default", "<synthetic>", "synthetic", "unknown"];

/// The built-in table key a raw model id resolves to. Transcripts record versioned ids (`claude-opus-4-8-20260115`) that never
/// equal the bare keys: after the exact key, the longest key the id starts with (followed by `-` and only version stamps) wins,
/// which absorbs date and `-preview` suffixes but never prices `gpt-5-mini` as `gpt-5`. A trailing context tag
/// (`claude-opus-4-8[1m]`) bills at the model's standard rates. A provider-qualified id (`anthropic/claude-sonnet-4-5`) falls
/// back to its last segment.
pub fn resolve_pricing_key(raw: &str) -> Option<&'static str> {
    todo!()
}

// --- the user's prices --------------------------------------------------------

/// The user's prices in effect.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsagePricingConfig {
    pub overrides: IndexMap<String, UsageModelRates>,
    pub aliases: IndexMap<String, String>,
}

thread_local! {
    static CONFIG: RefCell<UsagePricingConfig> = RefCell::default();
    static REVISION: Cell<i64> = const { Cell::new(0) };
}

/// Install the user's prices; every later estimate uses them.
pub fn set_usage_pricing_config(next: UsagePricingConfig) {
    CONFIG.set(next);
    REVISION.set(REVISION.get() + 1);
}

/// A copy of the installed prices.
pub fn usage_pricing_config() -> UsagePricingConfig {
    CONFIG.with_borrow(Clone::clone)
}

/// Bumped on every [`set_usage_pricing_config`]: cached cost aggregates older than it are stale.
pub fn usage_pricing_revision() -> i64 {
    REVISION.get()
}

/// The model a raw id is counted as after the user's "map to" aliases (chains followed); `None` for the installed ones. A
/// chain that runs into a cycle is ignored as a whole: the id stays itself.
pub fn canonical_model(model: &str, aliases: Option<&IndexMap<String, String>>) -> String {
    todo!()
}

/// True when the aliases (as a graph) contain a cycle.
pub fn aliases_have_cycle(aliases: &IndexMap<String, String>) -> bool {
    todo!()
}

/// The user's override for a model: exact trimmed id, then the id without a context tag or date suffix.
pub fn override_for(model: &str) -> Option<UsageModelRates> {
    todo!()
}

/// Fully resolved per-1M rates (no optional fields).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rates {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write5m: f64,
    pub cache_write1h: f64,
}

rt::string_enum! {
    /// Where a price came from.
    pub enum UsageRateSource { Override = "override", Builtin = "builtin" }
}

/// What [`rates_for`] answers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelRates {
    pub rates: Rates,
    pub source: UsageRateSource,
}

/// The per-1M rates for a model (already aliased) at a speed tier (TS default: standard), or `None` when it has no price. An
/// override's omitted cache rates inherit the built-in rate of the same model, else reads and writes bill at the input rate and
/// 1h writes at the 5m rate; overrides have no speed tiers.
pub fn rates_for(model: &str, speed: UsageSpeed) -> Option<ModelRates> {
    todo!()
}

/// Token sums to price.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SliceTokens {
    /// Uncached input.
    pub input: i64,
    pub cache_read: i64,
    /// Total cache writes, `cache_write1h` included.
    pub cache_write: i64,
    pub cache_write1h: i64,
    pub output: i64,
}

/// What [`price_slice`] answers.
#[derive(Clone, Debug, PartialEq)]
pub struct PricedSlice {
    pub cost_usd: f64,
    pub parts: UsageCostParts,
    /// cacheRead × (input rate − cache-read rate).
    pub cache_savings_usd: f64,
    pub rate_source: UsageRateSource,
}

/// Price token sums of one model (after aliasing) at one speed tier; `None` when it has no price.
pub fn price_slice(model: &str, speed: UsageSpeed, tokens: &SliceTokens) -> Option<PricedSlice> {
    todo!()
}

/// What [`estimate_cost_parts`] answers, in USD.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EstimatedCostParts {
    pub input: f64,
    pub output: f64,
    /// Reads and writes.
    pub cache: f64,
}

/// The popover's and MCP's cost split for a raw model id (aliases and overrides applied), standard tier. `None` for a model
/// with no price.
pub fn estimate_cost_parts(model: &str, tok: &SliceTokens) -> Option<EstimatedCostParts> {
    todo!()
}

/// The built-in table by model name, for the price editor's placeholders.
pub fn pricing_table() -> Vec<UsageBuiltinPrice> {
    todo!()
}
