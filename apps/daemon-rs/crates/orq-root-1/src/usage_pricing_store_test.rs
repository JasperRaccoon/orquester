//! Port of apps/daemon/src/usage-pricing-store.test.ts. (The installed prices are per thread, and so is each test: no
//! `afterEach`.)
use super::*;
use crate::usage_pricing::usage_pricing_config;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

struct Fixture {
    dir: TempDir,
    path: String,
    prices: Rc<UsagePricingStore>,
}
async fn store(content: Option<&str>) -> Fixture {
    let dir = temp_dir("orq-usage-pricing-");
    let path = dir.join("usage-pricing.json");
    if let Some(content) = content {
        sync::write_file(&path, content).unwrap();
    }
    let prices = UsagePricingStore::new(UsagePricingStoreOptions { path: path.clone(), now: Some(Rc::new(|| 1234)), logger: None });
    prices.load().await;
    Fixture { dir, path, prices }
}
/// `assert.deepEqual(usagePricingConfig(), { overrides, aliases })`.
#[track_caller]
fn assert_installed(overrides: Value, aliases: Value) {
    let UsagePricingConfig { overrides: own, aliases: mapped } = usage_pricing_config();
    assert_eq!((json::to_value(&own), json::to_value(&mapped)), (overrides, aliases));
}

/// loading installs the valid entries, keeps unknown fields, and a corrupt file is moved aside for the defaults
#[rt::test]
async fn loading_installs_the_valid_entries() {
    let Fixture { dir: _dir, path, prices } = store(Some(
        r#"{"future":{"keep":true},"overrides":{"house-model":{"input":2,"output":8},"broken":{"input":-1,"output":1}},"aliases":{"my-proxy":"claude-opus-5-5","self":"self"}}"#,
    ))
    .await;
    assert_installed(json!({ "house-model": { "input": 2, "output": 8 } }), json!({ "my-proxy": "claude-opus-5-5" }));
    prices.update(json!({ "aliases": { "my-proxy": null } })).await.unwrap();
    let saved = json::parse(&sync::read_file_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["future"], json!({ "keep": true }));
    // Entries this version can't use are not the edit's to drop.
    assert_eq!(saved["aliases"], json!({ "self": "self" }));
    assert_eq!(saved["overrides"], json!({ "house-model": { "input": 2, "output": 8 }, "broken": { "input": -1, "output": 1 } }));
    assert_eq!(sync::stat(&path).unwrap().mode & 0o777, 0o600);

    let stale = UsageModelRates { input: 1.0, output: 1.0, ..Default::default() };
    set_usage_pricing_config(UsagePricingConfig { overrides: [("stale".to_owned(), stale)].into(), aliases: IndexMap::new() });
    let corrupt = store(Some("{oops")).await;
    assert_installed(json!({}), json!({}));
    assert_eq!(sync::readdir(&corrupt.dir).unwrap(), ["usage-pricing.json.corrupt-1234"]);
}

/// prices that can't be read are never replaced: edits are refused
#[rt::test]
async fn unreadable_prices_are_never_replaced() {
    let dir = temp_dir("orq-usage-pricing-");
    let path = dir.join("usage-pricing.json");
    // A link to itself reads as ELOOP: unreadable as EACCES or EIO would be, whoever runs the test.
    sync::symlink(&path, &path).unwrap();
    let prices = UsagePricingStore::new(UsagePricingStoreOptions { path: path.clone(), ..Default::default() });
    prices.load().await;
    assert_installed(json!({}), json!({}));
    let refused = prices.update(json!({ "overrides": { "m": { "input": 1, "output": 1 } } })).await.unwrap_err();
    assert!(refused.is::<UsagePricingUnavailableError>(), "{refused}");
    assert!(sync::lstat(&path).unwrap().is_symbolic_link());
}

/// a patch sets and removes entries; a saved override keeps its input and output when a patch omits them
#[rt::test]
async fn a_patch_sets_and_removes_entries() {
    let Fixture { dir: _dir, prices, .. } = store(None).await;
    prices.update(json!({ "overrides": { " house-model ": { "input": 2, "output": 8, "cacheRead": 0.5 } }, "aliases": { "a": "b" } })).await.unwrap();
    prices.update(json!({ "overrides": { "house-model": { "output": 9 } } })).await.unwrap();
    assert_installed(json!({ "house-model": { "input": 2, "output": 9 } }), json!({ "a": "b" }));
    prices.update(json!({ "overrides": { "house-model": null }, "aliases": { "a": null } })).await.unwrap();
    assert_installed(json!({}), json!({}));
}

/// an invalid patch is refused whole and changes nothing
#[rt::test]
async fn an_invalid_patch_changes_nothing() {
    let Fixture { dir: _dir, path, prices } = store(None).await;
    prices.update(json!({ "aliases": { "a": "b" } })).await.unwrap();
    let before = sync::read_file_to_string(&path).unwrap();
    let long_id = "x".repeat(201);
    let cases = [
        (json!({ "overrides": { "m": { "input": -1, "output": 1 } } }), "input price of m"),
        // Infinity has no JSON form: it comes off the wire as null.
        (json!({ "overrides": { "m": { "input": 1, "output": json::number(f64::INFINITY) } } }), "output price of m"),
        (json!({ "overrides": { "m": { "input": 1 } } }), "needs an input and an output"),
        (json!({ "overrides": { "  ": { "input": 1, "output": 1 } } }), "Enter a model ID"),
        (json!({ "aliases": { long_id: "y" } }), "at most 200"),
        (json!({ "aliases": { "c": "c" } }), "different model"),
        (json!({ "overrides": { "ok": { "input": 1, "output": 1 } }, "aliases": { "b": "a" } }), "cycle"),
    ];
    for (patch, message) in cases {
        let error = prices.update(patch).await.unwrap_err();
        assert!(error.is::<UsagePricingValidationError>() && error.message().contains(message), "{message}: {error}");
    }
    assert_eq!(sync::read_file_to_string(&path).unwrap(), before);
    assert_installed(json!({}), json!({ "a": "b" }));
}

/// Not in TS: the bytes TS writes. An edit's own rates come first, then the `input` and `output` it kept.
#[rt::test]
async fn an_edit_is_written_as_ts_writes_it() {
    let Fixture { dir: _dir, path, prices } = store(Some(r#"{"overrides":{"m":{"input":2,"output":8},"z":{"tier":1}},"later":1}"#)).await;
    prices.update(json!({ "overrides": { "m": { "output": 9, "cacheRead": 0.5 } } })).await.unwrap();
    let written = |path: &str| json::stringify(&json::parse(&sync::read_file_to_string(path).unwrap()).unwrap());
    assert_eq!(written(&path), r#"{"later":1,"version":1,"overrides":{"z":{"tier":1},"m":{"output":9,"cacheRead":0.5,"input":2}},"aliases":{}}"#);
    // Two spellings of one id: the later one stands on the earlier one.
    prices.update(json!({ "overrides": { " m ": { "input": 1, "output": 1 }, "m": { "cacheWrite5m": 3 } } })).await.unwrap();
    assert_eq!(written(&path), r#"{"later":1,"version":1,"overrides":{"z":{"tier":1},"m":{"cacheWrite5m":3,"input":1,"output":1}},"aliases":{}}"#);
}
