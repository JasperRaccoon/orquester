//! Port of apps/daemon/src/boxes/providers/runpod.test.ts
//!
//! RunPod adapter against responses recorded from the live v2 API on 2026-10-19 (fixtures/runpod/, redacted: the daemon URL and ssh
//! proxy username are replaced). The live run created one community RTX A4500 pod, saw its start command call back, listed,
//! destroyed it twice (204, then 404) and read it back as 404. Every request here goes to a stubbed fetch.
use super::super::gpu_testing::shorthand::{answer, assert_fails, credentials, instance, js, ok, route, rows, with};
use super::super::gpu_testing::{Reply, call_options, fixture, routed_fetch, sample_create_request};
use super::runpod_adapter;
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{ProviderCreateRequest, ProviderCredentials};
use orq_boxes_providers_1::boxes::providers::http::ProviderHttpError;
use orq_boxes_providers_1::boxes::providers::runpod::{RUNPOD_DEFAULT_IMAGE, parse_runpod_size};
use serde_json::{Value, json};

const POD_ID: &str = "8rejh12qb4vpre";

fn creds() -> ProviderCredentials {
    credentials([("apiKey", "rpa_test")])
}
fn f(name: &str) -> String {
    fixture("runpod", name)
}
fn parsed(name: &str) -> Value {
    rt::json::parse(&f(name)).unwrap()
}

/// runpod: validate reads one pod page and maps 401 to ok:false with RunPod's wording
#[rt::test]
async fn validate_reads_one_pod_page() {
    let good = routed_fetch(vec![route("GET", "/v2/pods?limit=1", [ok(r#"{"pods":[],"pagination":{"hasNextPage":false}}"#)])]);
    assert_eq!(runpod_adapter().validate(&creds(), &call_options(&good.fetch)).await.unwrap(), Ok(()));
    assert_eq!(good.seen.borrow()[0].headers["authorization"], "Bearer rpa_test");

    let bad = routed_fetch(vec![route("GET", "/v2/pods", [answer(401, f("validate-unauthorized.json"))])]);
    let message = runpod_adapter().validate(&creds(), &call_options(&bad.fetch)).await.unwrap().unwrap_err();
    assert!(message.contains("Subject token is invalid or expired"), "{message}");

    runpod_adapter().validate(&credentials([]), &call_options(&bad.fetch)).await.unwrap().unwrap_err();
}

/// runpod: offers list in-stock NVIDIA types per cloud with live prices and their data centers
#[rt::test]
async fn offers_list_in_stock_types_per_cloud() {
    let stub = routed_fetch(vec![
        route("GET", rt::re!(r"^\/v2\/catalog\/gpus\?.*cloud=COMMUNITY"), [ok(f("gpus-community.json"))]),
        route("GET", rt::re!(r"^\/v2\/catalog\/gpus\?.*cloud=SECURE"), [ok(f("gpus-secure.json"))]),
        route("GET", "/v2/catalog/datacenters", [ok(f("datacenters.json"))]),
    ]);
    let offers = runpod_adapter().offers(&creds(), BoxKind::LinuxGpu, &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");
    let wanted = |url: &str| url.contains("include=AVAILABILITY&product=POD") || url.ends_with("/datacenters");
    assert!(stub.seen.borrow().iter().all(|request| wanted(&request.url)));

    let ids: Vec<&str> = offers.sizes.iter().map(|size| size.id.as_str()).collect();
    // Cheapest first; only types with stock; AMD MI350 (secure, LOW) is left out.
    assert_eq!(ids[0], "community:NVIDIA RTX A4500");
    assert!(ids.contains(&"community:NVIDIA L40"));
    assert!(ids.contains(&"secure:NVIDIA L4"));
    assert!(!ids.iter().any(|id| id.contains("AMD")));
    assert!(!ids.contains(&"community:NVIDIA GeForce RTX 4090"), "RTX 4090 had no community stock");
    assert!(offers.sizes.iter().map(|size| size.hourly_usd.unwrap()).is_sorted());

    let a4500 = &offers.sizes[0];
    assert_eq!(a4500.hourly_usd, Some(0.19));
    assert_eq!(js(&a4500.gpu), json!({ "model": "RTX A4500", "count": 1, "vramGb": 20 }));
    assert_eq!(a4500.regions, ["any"]);
    assert_eq!(offers.sizes.iter().find(|size| size.id == "secure:NVIDIA L4").unwrap().regions, ["any", "US-MO-2"]);

    assert_eq!(offers.regions[0].id, "any");
    let country = |id: &str| offers.regions.iter().find(|region| region.id == id).and_then(|region| region.country.as_deref());
    assert_eq!(country("US-MO-2"), Some("US"));
    assert_eq!(country("EU-RO-1"), Some("RO"));
    assert!(!offers.regions.iter().any(|region| region.id == "AP-JP-1"), "regions without stock are not offered");
    assert_eq!(offers.images[0].id, RUNPOD_DEFAULT_IMAGE);

    let none = runpod_adapter().offers(&creds(), BoxKind::WindowsGpu, &call_options(&stub.fetch)).await.unwrap();
    assert!(none.sizes.is_empty());
}

/// runpod: create sends one POST with name, GPU, cloud, entrypoint and env, and no ports
#[rt::test]
async fn create_sends_one_post() {
    let stub = routed_fetch(vec![route("POST", "/v2/pods", [answer(201, f("pod-create.json"))])]);
    let request =
        ProviderCreateRequest { size: "community:NVIDIA RTX A4500".into(), region: "any".into(), ..sample_create_request(None) };
    let result = runpod_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await.unwrap();
    let seen = stub.seen.borrow();
    assert_eq!(seen.len(), 1);
    let body = &seen[0].body;
    assert_eq!(body["name"], "orq-box-0123abcd");
    assert_eq!(body["cloud"], "COMMUNITY");
    assert_eq!(body["image"], RUNPOD_DEFAULT_IMAGE);
    assert_eq!(body["gpu"], json!({ "id": "NVIDIA RTX A4500", "count": 1, "minCudaVersion": "12.8" }));
    assert_eq!(body["entrypoint"], json!(request.bootstrap.container_command));
    assert_eq!(body["cmd"], json!([]));
    assert_eq!(body["ports"], json!([]));
    assert_eq!(body.get("dataCenterIds"), None);
    assert_eq!(body["env"], with(&json!(request.bootstrap.env), json!({ "ORQUESTER_BOX_ID": "box-0123abcd" })));
    let ref_ = instance(json!({ "podId": POD_ID, "cloud": "COMMUNITY", "gpuId": "NVIDIA RTX A4500", "dataCenterId": null }));
    assert_eq!(result.ref_, ref_);
    assert_eq!(result.hourly_usd, Some(0.19));
}

/// runpod: create pins a data center and never retries (no duplicate rentals)
#[rt::test]
async fn create_pins_a_data_center_and_never_retries() {
    let failure = r#"{"title":"Internal Server Error","status":500,"detail":"upstream timeout"}"#;
    let stub = routed_fetch(vec![route("POST", "/v2/pods", [answer(500, failure)])]);
    let request = ProviderCreateRequest {
        size: "secure:NVIDIA L4".into(),
        region: "US-MO-2".into(),
        image: Some("runpod/base:1.4.1-ubuntu2404".into()),
        ..sample_create_request(None)
    };
    let error = runpod_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await.unwrap_err();
    assert_eq!(error.downcast_ref::<ProviderHttpError>().unwrap().status, 500);
    assert!(error.message().contains("upstream timeout"), "{error}");
    let seen = stub.seen.borrow();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].body["dataCenterIds"], json!(["US-MO-2"]));
    assert_eq!(seen[0].body["gpu"], json!({ "id": "NVIDIA L4", "count": 1 }), "no CUDA floor for the driver-only image");
    assert_fails(parse_runpod_size("H100"), "unknown size");
}

/// runpod: status maps RUNNING, 404 → gone, and other pod states
#[rt::test]
async fn status_maps_pod_states() {
    let ref_ = instance(json!({ "podId": POD_ID }));
    let running = routed_fetch(vec![route("GET", format!("/v2/pods/{POD_ID}"), [ok(f("pod-get-running.json"))])]);
    assert_eq!(
        js(&runpod_adapter().status(&creds(), &ref_, &call_options(&running.fetch)).await.unwrap()),
        json!({ "state": "running", "detail": "RUNNING", "publicIp": null, "hourlyUsd": 0.19 })
    );
    let gone = routed_fetch(vec![route("GET", "/v2/pods/", [answer(404, f("pod-not-found.json"))])]);
    assert_eq!(runpod_adapter().status(&creds(), &ref_, &call_options(&gone.fetch)).await.unwrap().state.as_str(), "gone");

    let pod = parsed("pod-get-running.json");
    for (raw, state) in
        [("PROVISIONING", "pending"), ("STARTING", "pending"), ("EXITED", "stopped"), ("ERROR", "error"), ("TERMINATED", "gone")]
    {
        let body = rt::json::stringify(&with(&pod, json!({ "status": raw, "cost": 0 })));
        let stub = routed_fetch(vec![route("GET", "/v2/pods/", [ok(body)])]);
        let mapped = runpod_adapter().status(&creds(), &ref_, &call_options(&stub.fetch)).await.unwrap();
        assert_eq!((mapped.state.as_str(), mapped.hourly_usd), (state, None), "{raw}");
    }
    let runtime = json!({ "runtime": { "ports": [{ "ip": "203.0.113.7", "public": 4000, "private": 22 }] } });
    let ip = routed_fetch(vec![route("GET", "/v2/pods/", [ok(rt::json::stringify(&with(&pod, runtime)))])]);
    let status = runpod_adapter().status(&creds(), &ref_, &call_options(&ip.fetch)).await.unwrap();
    assert_eq!(status.public_ip.as_deref(), Some("203.0.113.7"));
    assert_fails(runpod_adapter().status(&creds(), &instance(json!({})), &call_options(&ip.fetch)).await, "no pod id");
}

/// runpod: destroy is idempotent (204, then 404 resolves too)
#[rt::test]
async fn destroy_is_idempotent() {
    let no_content = Reply { status: Some(204), ..Default::default() };
    let stub = routed_fetch(vec![route("DELETE", format!("/v2/pods/{POD_ID}"), [no_content, answer(404, f("pod-not-found.json"))])]);
    let ref_ = instance(json!({ "podId": POD_ID }));
    runpod_adapter().destroy(&creds(), &ref_, &call_options(&stub.fetch)).await.unwrap();
    runpod_adapter().destroy(&creds(), &ref_, &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(stub.seen.borrow().len(), 2);

    let conflict = r#"{"title":"Conflict","status":409,"detail":"pod belongs to a cluster"}"#;
    let cluster = routed_fetch(vec![route("DELETE", "/v2/pods/", [answer(409, conflict)])]);
    assert_fails(runpod_adapter().destroy(&creds(), &ref_, &call_options(&cluster.fetch)).await, "belongs to a cluster");
}

/// runpod: listManaged keeps orq- pods, reads the box id from env, and follows the cursor
#[rt::test]
async fn list_managed_keeps_orq_pods_and_follows_the_cursor() {
    let first = parsed("pod-list.json")["pods"][0].clone();
    let other = with(&first, json!({ "id": "zzz", "name": "my-own-pod", "env": {} }));
    let legacy = with(&first, json!({ "id": "yyy", "name": "orq-box-77aa88bb", "env": {} }));
    let page = |pods: Value, next: Value| {
        let more = !next.is_null();
        ok(rt::json::stringify(&json!({ "pods": pods, "pagination": { "hasNextPage": more, "nextCursor": next } })))
    };
    let stub = routed_fetch(vec![
        route("GET", "/v2/pods?limit=500&cursor=c2", [page(json!([legacy]), Value::Null)]),
        route("GET", "/v2/pods?limit=500", [page(json!([first, other]), json!("c2"))]),
    ]);
    let managed = runpod_adapter().list_managed(&creds(), &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(stub.seen.borrow().len(), 2);
    assert_eq!(
        rows(&managed, |instance| json!([instance.name, instance.box_id, instance.state])),
        json!([["orq-test-t3-f6de35", "test-t3-f6de35", "running"], ["orq-box-77aa88bb", "box-77aa88bb", "running"]])
    );
    assert_eq!(managed[0].created_at.as_deref(), Some("2026-10-19T22:57:46.899Z"));
    assert_eq!(managed[0].ref_["podId"], POD_ID);
}
