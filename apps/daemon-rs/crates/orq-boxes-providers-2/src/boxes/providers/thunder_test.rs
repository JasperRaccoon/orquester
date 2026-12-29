//! Port of apps/daemon/src/boxes/providers/thunder.test.ts
//!
//! Thunder Compute adapter. `unauthorized.json` (an unauthenticated /v1/instances/list) was recorded on 2026-10-20; the
//! instance list follows the OpenAPI spec and the `tnr` CLI's JSON contract fixture (a map keyed by index). No live account was used. Stubbed fetch only.
use super::super::gpu_testing::shorthand::{answer, assert_fails, credentials, instance, js, lines, ok, route, rows, throttled};
use super::super::gpu_testing::{Route, call_options, fixture, routed_fetch, sample_create_request};
use super::thunder_adapter;
use orq_boxes_1::boxes::contracts::{ProviderCreateRequest, ProviderCredentials};
use serde_json::json;

const PENDING_UUID: &str = "66666666-7777-4888-9999-000000000000";

fn creds() -> ProviderCredentials {
    credentials([("apiKey", "tnr_test")])
}
fn f(name: &str) -> String {
    fixture("thunder", name)
}
fn instances() -> Route {
    route("GET", "/v1/instances/list", [ok(f("instances.json"))])
}

/// thunder: offers no box kinds and refuses create with the reason, without calling the API
#[rt::test]
async fn offers_no_kinds_and_refuses_create() {
    assert!(thunder_adapter().kinds().is_empty());
    let note = thunder_adapter().account_note().unwrap().to_owned();
    assert!(note.contains("startup script") && note.contains("UVM"), "{note}");
    let stub = routed_fetch(vec![]);
    let request = ProviderCreateRequest { size: "a100xl_x1".into(), region: "us".into(), ..sample_create_request(None) };
    assert_fails(thunder_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await, "cannot run a startup script");
    assert!(stub.seen.borrow().is_empty());
}

/// thunder: validate lists instances with the bearer token; 401 is ok:false
#[rt::test]
async fn validate_lists_instances() {
    let good = routed_fetch(vec![instances()]);
    assert_eq!(thunder_adapter().validate(&creds(), &call_options(&good.fetch)).await.unwrap(), Ok(()));
    assert_eq!(good.seen.borrow()[0].headers["authorization"], "Bearer tnr_test");
    let bad = routed_fetch(vec![route("GET", "/v1/instances/list", [answer(401, f("unauthorized.json"))])]);
    let message = thunder_adapter().validate(&creds(), &call_options(&bad.fetch)).await.unwrap().unwrap_err();
    assert!(message.contains("Authentication required"), "{message}");
}

/// thunder: status finds the instance by uuid in the list; missing → gone
#[rt::test]
async fn status_finds_the_instance_by_uuid() {
    let stub = routed_fetch(vec![instances()]);
    let ref_ = instance(json!({ "uuid": "c3f1a2b4-5d6e-4f70-8a9b-0c1d2e3f4a5b" }));
    assert_eq!(
        js(&thunder_adapter().status(&creds(), &ref_, &call_options(&stub.fetch)).await.unwrap()),
        json!({ "state": "running", "detail": "RUNNING", "publicIp": "203.0.113.5", "hourlyUsd": null })
    );
    for (uuid, state) in [(PENDING_UUID, "pending"), ("gone", "gone")] {
        let status = thunder_adapter().status(&creds(), &instance(json!({ "uuid": uuid })), &call_options(&stub.fetch)).await.unwrap();
        assert_eq!(status.state.as_str(), state);
    }
}

/// thunder: destroy deletes by the current index and is idempotent
#[rt::test]
async fn destroy_deletes_by_the_current_index() {
    let stub = routed_fetch(vec![
        route("GET", "/v1/instances/list", [ok(f("instances.json")), ok("{}")]),
        route("POST", "/v1/instances/2/delete", [ok(f("deleted.json"))]),
    ]);
    let ref_ = instance(json!({ "uuid": PENDING_UUID }));
    thunder_adapter().destroy(&creds(), &ref_, &call_options(&stub.fetch)).await.unwrap();
    thunder_adapter().destroy(&creds(), &ref_, &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(lines(&stub.seen.borrow()), ["GET /v1/instances/list", "POST /v1/instances/2/delete", "GET /v1/instances/list"]);
}

/// thunder: listManaged keeps orq- names with uuid and index; 429 is retried
#[rt::test]
async fn list_managed_keeps_orq_names_and_429_is_retried() {
    let limited = throttled(r#"{"error":"rate_limited","message":"Too many requests","code":429}"#);
    let stub = routed_fetch(vec![route("GET", "/v1/instances/list", [limited, ok(f("instances.json"))])]);
    let managed = thunder_adapter().list_managed(&creds(), &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(
        rows(&managed, |instance| json!([instance.ref_, instance.box_id, instance.state])),
        json!([
            [{ "uuid": "c3f1a2b4-5d6e-4f70-8a9b-0c1d2e3f4a5b", "index": "0" }, "box-0123abcd", "running"],
            [{ "uuid": PENDING_UUID, "index": "2" }, "box-99887766", "pending"]
        ])
    );
    assert_eq!(stub.seen.borrow().len(), 2);
}
