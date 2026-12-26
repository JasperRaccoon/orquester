//! Port of apps/daemon/src/boxes/service/summary.test.ts
use super::testing::{FakeAdapter, FakeAdapterOptions};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxDestroyedReason, BoxLentAccountStatus, BoxProviderId};
use orq_boxes_1::boxes::contracts::{BoxProviderAdapter, BoxProviderRegistry};
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::summary::{
    BoxLendRuntime, BoxLendRuntimeLookup, BoxSummaryOptions, boxes_totals, estimated_cost_usd, lent_accounts_of, month_cost_usd, to_box_summary, utc_month_start,
};
use serde_json::json;
use std::rc::Rc;

/// TS `box(extra)`: a ready Hetzner project box at $0.5 an hour.
fn stored(extra: impl FnOnce(&mut StoredBox)) -> StoredBox {
    let mut record = StoredBox {
        id: "aaaaaaaaaaaa".into(),
        purpose: "project".into(),
        kind: "linux".into(),
        provider: "hetzner".into(),
        region: "fsn1".into(),
        size: "small".into(),
        name: "orq-aaaaaaaaaaaa".into(),
        created_at: "2026-10-20T10:00:00.000Z".into(),
        state: "ready".into(),
        hourly_usd: Some(Some(0.5)),
        ..Default::default()
    };
    extra(&mut record);
    record
}

fn at(iso: &str) -> i64 {
    rt::date::parse_ms(iso).unwrap()
}

fn destroyed_at(record: &mut StoredBox, iso: &str) {
    record.state = "destroyed".into();
    record.destroyed_at = Some(Some(iso.into()));
}

fn ref_(id: i64) -> Option<serde_json::Map<String, serde_json::Value>> {
    json!({ "id": id }).as_object().cloned()
}

fn providers(adapter: Rc<FakeAdapter>) -> BoxProviderRegistry {
    Rc::new(IndexMap::from([(BoxProviderId::Hetzner, adapter as Rc<dyn BoxProviderAdapter>)]))
}

/// estimated cost is uptime × the hourly price, frozen once destroyed
#[rt::test]
async fn estimated_cost_is_uptime_by_price() {
    assert_eq!(estimated_cost_usd(&stored(|_| {}), at("2026-10-20T13:00:00.000Z")), 1.5);
    let destroyed = stored(|record| {
        destroyed_at(record, "2026-10-20T11:30:00.000Z");
        record.provider_ref = ref_(1);
    });
    assert_eq!(estimated_cost_usd(&destroyed, at("2026-10-25T00:00:00.000Z")), 0.75);
    assert_eq!(estimated_cost_usd(&stored(|record| record.hourly_usd = Some(None)), at("2026-10-21T00:00:00.000Z")), 0.0);
}

/// a box whose create call failed never had an instance and costs nothing
#[rt::test]
async fn a_failed_create_costs_nothing() {
    let failed = stored(|record| {
        destroyed_at(record, "2026-10-20T10:00:30.000Z");
        record.destroyed_reason = Some(Some("provisioning-failed".into()));
    });
    let now = at("2026-10-20T11:00:00.000Z");
    assert_eq!(estimated_cost_usd(&failed, now), 0.0);
    assert_eq!(month_cost_usd(&failed, now), 0.0);
    // Still being created: the instance may exist, so its time counts.
    assert_eq!(estimated_cost_usd(&stored(|record| record.state = "provisioning".into()), now), 0.5);
}

/// the month estimate counts only this UTC month's part of each box's uptime
#[rt::test]
async fn the_month_estimate_counts_only_this_month() {
    let now = at("2026-11-01T02:00:00.000Z");
    assert_eq!(utc_month_start(now), at("2026-11-01T00:00:00.000Z"));
    // Running since October: only the 2 hours of November count.
    assert_eq!(month_cost_usd(&stored(|record| record.created_at = "2026-10-31T20:00:00.000Z".into()), now), 1.0);
    // Destroyed in October: nothing this month.
    let october = stored(|record| {
        record.created_at = "2026-10-31T20:00:00.000Z".into();
        destroyed_at(record, "2026-10-31T23:00:00.000Z");
    });
    assert_eq!(month_cost_usd(&october, now), 0.0);
    let records = [
        stored(|record| {
            record.id = "a".into();
            record.created_at = "2026-11-01T00:00:00.000Z".into();
            record.hourly_usd = Some(Some(1.0));
        }),
        stored(|record| {
            record.id = "b".into();
            record.created_at = "2026-11-01T00:00:00.000Z".into();
            record.hourly_usd = Some(Some(0.25));
            destroyed_at(record, "2026-11-01T01:00:00.000Z");
            record.provider_ref = ref_(2);
        }),
        stored(|record| {
            record.id = "c".into();
            record.created_at = "2026-11-01T01:00:00.000Z".into();
            record.hourly_usd = Some(None);
            record.state = "provisioning".into();
        }),
    ]
    .map(Rc::new);
    let totals = boxes_totals(&records, now);
    assert_eq!((totals.active_count, totals.hourly_usd, totals.month_estimated_usd), (2, 1.0, 2.25));
}

/// a record with a kind, provider or state this build does not know has no summary
#[rt::test]
async fn an_unknown_record_has_no_summary() {
    let options = BoxSummaryOptions {
        providers: providers(FakeAdapter::new(FakeAdapterOptions::default())),
        connected: true,
        now: at("2026-10-20T11:00:00.000Z"),
        lend_runtime: None,
    };
    assert!(to_box_summary(&stored(|_| {}), &options).is_some());
    assert!(to_box_summary(&stored(|record| record.state = "hibernating".into()), &options).is_none());
    assert!(to_box_summary(&stored(|record| record.provider = "aws".into()), &options).is_none());
    let destroyed = stored(|record| {
        record.state = "destroyed".into();
        record.destroyed_reason = Some(Some("provider-gone".into()));
    });
    let summary = to_box_summary(&destroyed, &options).unwrap();
    assert!(!summary.connected, "a destroyed box is never connected");
    assert_eq!(summary.destroyed_reason, Some(BoxDestroyedReason::ProviderGone));
    assert_eq!(summary.provider_label, "Fake Cloud");
}

/// a summary lists active lends only: not ended ones, not an agent this build does not know, never a stored extra
#[rt::test]
async fn a_summary_lists_active_lends_only() {
    let account_id = "11111111-1111-4111-8111-111111111111";
    let active = "22222222-2222-4222-8222-222222222222";
    let (created, expires) = ("2026-10-20T10:00:00.000Z", "2026-10-20T14:00:00.000Z");
    let lend = |extra: serde_json::Value| {
        let mut lend = json!({ "accountId": account_id, "agent": "claude", "label": "me@example.com", "createdAt": created, "expiresAt": expires });
        lend.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        lend
    };
    let record = stored(|record| {
        record.account_lends = Some(json!([
            lend(json!({ "id": active, "threadId": "chat", "purposeNote": "evals", "futureField": "kept" })),
            lend(json!({ "id": "33333333-3333-4333-8333-333333333333", "endedAt": "2026-10-20T11:00:00.000Z", "endReason": "returned" })),
            lend(json!({ "id": "44444444-4444-4444-8444-444444444444", "agent": "gemini" })),
            lend(json!({ "id": "55555555-5555-4555-8555-555555555555", "accountId": "../../../etc" })),
            { "id": "malformed" }
        ]));
    });
    let lend_runtime: BoxLendRuntimeLookup =
        Rc::new(|_, _| BoxLendRuntime { status: BoxLentAccountStatus::Active, status_message: None, token_expires_at: None, home: "/home".into() });
    let options = BoxSummaryOptions {
        providers: providers(FakeAdapter::new(FakeAdapterOptions { id: Some(BoxProviderId::Hetzner), ..Default::default() })),
        connected: true,
        now: at("2026-10-20T12:00:00.000Z"),
        lend_runtime: Some(lend_runtime.clone()),
    };
    assert_eq!(
        rt::json::to_value(&lent_accounts_of(&record, &lend_runtime)),
        json!([{
            "id": active, "accountId": account_id, "agent": "claude", "label": "me@example.com", "threadId": "chat", "purposeNote": "evals",
            "createdAt": created, "expiresAt": expires, "status": "active", "statusMessage": null, "tokenExpiresAt": null, "home": "/home"
        }])
    );
    let shown = rt::json::to_value(&to_box_summary(&record, &options).unwrap());
    let ids: Vec<_> = shown["lentAccounts"].as_array().unwrap().iter().map(|lent| lent["id"].clone()).collect();
    assert_eq!(ids, [json!(active)]);
    assert!(rt::json::to_value(&to_box_summary(&stored(|_| {}), &options).unwrap()).get("lentAccounts").is_none());
}
