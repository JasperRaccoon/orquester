//! Port of apps/daemon/src/boxes/providers/byo.test.ts
//!
//! The bring-your-own adapter: nothing is rented, so no call goes anywhere; its offers are the owner's idle, connected machines
//! (built from the records by the box settings).
use super::{byo_adapter, byo_offers};
use indexmap::IndexMap;
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{BoxBootstrap, ProviderCallOptions, ProviderCreateRequest, ProviderInstanceRef, ProviderOffers};
use orq_config_3::config_pkg::StoredBox;
use rt::abort::AbortController;
use rt::fetch::{fetch_fn, override_fetch};
use serde_json::{Value, json};

fn machine(id: &str, extra: Value) -> StoredBox {
    let mut record = json!({
        "id": id,
        "purpose": "machine",
        "kind": "linux",
        "provider": "byo",
        "region": "own",
        "size": "machine",
        "name": format!("orq-1a2b3c4d-{id}"),
        "machineName": format!("Machine {id}"),
        "createdAt": format!("2026-10-2{}T00:00:00.000Z", id.len()),
        "state": "ready"
    });
    record.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    rt::json::from_value(record).unwrap()
}

fn sizes(offers: &ProviderOffers) -> Vec<(&str, Option<f64>)> {
    offers.sizes.iter().map(|size| (size.id.as_str(), size.hourly_usd)).collect()
}
fn regions(offers: &ProviderOffers) -> Vec<&str> {
    offers.regions.iter().map(|region| region.id.as_str()).collect()
}

/// byo: free Linux, macOS and Windows machines, no credentials, no lifetime cap, never creates or lists anything
#[rt::test]
async fn free_machines_that_are_never_created_or_listed() {
    let _fetch = override_fetch(fetch_fn(|_, _| async { panic!("no network call") }));
    let (adapter, none) = (byo_adapter(), IndexMap::new());
    let options = ProviderCallOptions { signal: AbortController::new().signal() };
    assert_eq!(adapter.id().as_str(), "byo");
    assert_eq!(adapter.kinds(), [BoxKind::Linux, BoxKind::Macos, BoxKind::Windows]);
    assert!(adapter.credential_fields().is_empty());
    assert_eq!(adapter.max_lifetime_minutes(), None);
    assert_eq!(adapter.validate(&none, &options).await.unwrap(), Ok(()));
    assert_eq!(adapter.list_managed(&none, &options).await.unwrap(), []);
    let request = ProviderCreateRequest {
        box_id: "x".into(),
        name: "orq-x".into(),
        kind: BoxKind::Linux,
        size: "s".into(),
        region: "own".into(),
        image: None,
        tags: IndexMap::new(),
        bootstrap: BoxBootstrap::default(),
        ssh_public_key: String::new(),
        windows_password: None,
        lifetime_minutes: None,
        prepare: None,
    };
    assert!(adapter.create(&none, &request, &options).await.unwrap_err().message().contains("paired"));
    adapter.destroy(&none, &ProviderInstanceRef::from_iter([("id".to_owned(), "x".into())]), &options).await.unwrap();
    assert_eq!(regions(&adapter.offers(&none, BoxKind::Linux, &options).await.unwrap()), ["own"]);
}

/// byo offers: one free size per idle, connected machine of the kind; never a device host
#[test]
fn offers_one_free_size_per_idle_connected_machine() {
    let records = [
        machine("a", json!({ "deviceHost": true })),
        machine("bb", json!({})),
        machine("ccc", json!({ "state": "offline" })),
        machine("dddd", json!({ "purpose": "temporary", "threadId": "chat" })),
        machine("eeeee", json!({ "kind": "macos", "os": "darwin", "arch": "arm64" })),
        machine("ffffff", json!({ "state": "pairing" })),
        machine("ggggggg", json!({ "provider": "hetzner", "purpose": "project" })),
    ];
    let linux = byo_offers(&records, BoxKind::Linux, |_| true);
    assert_eq!(sizes(&linux), [("bb", Some(0.0))]);
    assert_eq!(regions(&linux), ["own"]);
    assert_eq!(sizes(&byo_offers(&records, BoxKind::Macos, |_| true)), [("eeeee", Some(0.0))]);
    assert!(byo_offers(&records, BoxKind::Linux, |_| false).sizes.is_empty(), "only connected machines");
}
