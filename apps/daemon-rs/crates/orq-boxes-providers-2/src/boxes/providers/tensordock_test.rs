//! Port of apps/daemon/src/boxes/providers/tensordock.test.ts
//!
//! TensorDock adapter against fixtures (fixtures/tensordock/) built from the v2 API docs (dashboard.tensordock.com/api/docs/*:
//! getting-started, fetch-hostnodes, instance-creation, instance-management) — no live account was used; ids and IPs are made up.
//! The 401 body is the plain-text `Unauthorized` the API returned to an unauthenticated probe. Stubbed fetch only.
use super::super::gpu_testing::shorthand::{answer, assert_fails, credentials, instance, js, of_method, ok, plain, route, rows, with};
use super::super::gpu_testing::{Reply, Route, call_options, fixture, routed_fetch, sample_create_request};
use super::tensordock_adapter;
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{ProviderCreateRequest, ProviderCredentials};
use orq_boxes_providers_1::boxes::providers::tensordock::{
    TENSORDOCK_DEFAULT_IMAGE, TENSORDOCK_RAM_GB, TENSORDOCK_STORAGE_GB, TENSORDOCK_VCPU, tensordock_cloud_init,
};
use serde_json::json;

const AUSTIN: &str = "1d6a3b52-0c7e-4f5e-9a51-6f1a2b3c4d5e";
const FRANKFURT: &str = "7f3e9c10-2b4d-4a6e-8c1f-0a9b8c7d6e5f";
const NOT_FOUND: &str = r#"{"error":"Instance not found"}"#;

fn creds() -> ProviderCredentials {
    credentials([("apiKey", "td_test")])
}
fn f(name: &str) -> String {
    fixture("tensordock", name)
}
fn unauthorized() -> Reply {
    plain(401, "Unauthorized")
}
fn locations() -> Route {
    route("GET", "/api/v2/locations", [ok(f("locations.json"))])
}
fn request(size: &str, region: &str) -> ProviderCreateRequest {
    ProviderCreateRequest { size: size.into(), region: region.into(), ..sample_create_request(None) }
}

/// tensordock: Linux + GPU only, and validate checks the token on /instances
#[rt::test]
async fn linux_gpu_only_and_validate_checks_the_token() {
    assert_eq!(tensordock_adapter().kinds(), [BoxKind::LinuxGpu]);
    assert!(tensordock_adapter().account_note().unwrap().contains("Windows"));

    let good = routed_fetch(vec![route("GET", "/api/v2/instances", [ok(f("instances-list.json"))])]);
    assert_eq!(tensordock_adapter().validate(&creds(), &call_options(&good.fetch)).await.unwrap(), Ok(()));
    assert_eq!(good.seen.borrow()[0].headers["authorization"], "Bearer td_test");

    let bad = routed_fetch(vec![route("GET", "/api/v2/instances", [unauthorized()])]);
    let message = tensordock_adapter().validate(&creds(), &call_options(&bad.fetch)).await.unwrap().unwrap_err();
    assert!(message.contains("Unauthorized"), "{message}");
}

/// tensordock: offers price the fixed size per location, one offer per price, `any` on the cheapest
#[rt::test]
async fn offers_price_the_fixed_size_per_location() {
    let stub = routed_fetch(vec![locations()]);
    let offers = tensordock_adapter().offers(&creds(), BoxKind::LinuxGpu, &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");
    assert_eq!(
        rows(&offers.sizes, |size| json!([size.id, size.hourly_usd, size.regions])),
        json!([
            // Frankfurt: 0.32 + 8×0.0025 + 32×0.0015 + 100×0.00005.
            ["geforcertx4090-pcie-24gb", 0.393, ["any", FRANKFURT]],
            [format!("geforcertx4090-pcie-24gb@{AUSTIN}"), 0.443, [AUSTIN]],
            ["h100-sxm5-80gb", 2.293, ["any", AUSTIN]]
        ])
    );
    // The A4000 location caps vCPUs below the box size and the 3090 has no stock: neither is offered.
    let size = &offers.sizes[0];
    assert_eq!((size.vcpu, size.ram_gb, size.disk_gb), (TENSORDOCK_VCPU, TENSORDOCK_RAM_GB, Some(TENSORDOCK_STORAGE_GB)));
    assert_eq!(js(&size.gpu), json!({ "model": "GeForce RTX 4090 PCIe 24GB", "count": 1, "vramGb": 24 }));
    assert_eq!(
        rows(&offers.regions, |region| json!([region.id, region.label])),
        json!([["any", "Cheapest location"], [AUSTIN, "Austin, Texas, United States"], [FRANKFURT, "Frankfurt, Hesse, Germany"]])
    );
    let none = tensordock_adapter().offers(&creds(), BoxKind::WindowsGpu, &call_options(&stub.fetch)).await.unwrap();
    assert!(none.sizes.is_empty());
}

/// tensordock: create places on the cheapest location and sends cloud-init, the key and the name once
#[rt::test]
async fn create_places_on_the_cheapest_location() {
    let stub = routed_fetch(vec![locations(), route("POST", "/api/v2/instances", [ok(f("create.json"))])]);
    let request = request("geforcertx4090-pcie-24gb", "any");
    let result = tensordock_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await.unwrap();
    let posts = of_method(&stub.seen.borrow(), "POST");
    assert_eq!(posts.len(), 1);
    let attributes = &posts[0].body["data"]["attributes"];
    assert_eq!(attributes["name"], "orq-box-0123abcd");
    assert_eq!(attributes["image"], TENSORDOCK_DEFAULT_IMAGE);
    assert_eq!(attributes["location_id"], FRANKFURT);
    assert_eq!(
        attributes["resources"],
        js(&json!({
            "vcpu_count": TENSORDOCK_VCPU,
            "ram_gb": TENSORDOCK_RAM_GB,
            "storage_gb": TENSORDOCK_STORAGE_GB,
            "gpus": { "geforcertx4090-pcie-24gb": { "count": 1 } }
        }))
    );
    assert_eq!(attributes["ssh_key"], request.ssh_public_key);
    assert_eq!(attributes["cloud_init"], tensordock_cloud_init(&request.bootstrap.posix_script));
    assert_eq!(
        js(&result),
        json!({
            "ref": { "instanceId": "5c0ffee0-1234-4abc-9def-00000000beef", "locationId": FRANKFURT, "gpu": "geforcertx4090-pcie-24gb" },
            "hourlyUsd": 0.393
        })
    );

    assert_eq!(
        tensordock_cloud_init("echo hi")["write_files"],
        json!([{ "path": "/root/.orq-bootstrap.sh", "content": "echo hi", "owner": "root:root", "permissions": "0700" }])
    );
}

/// tensordock: create honours a chosen location, refuses unavailable sizes and never retries
#[rt::test]
async fn create_honours_a_chosen_location_and_never_retries() {
    let no_capacity = answer(503, r#"{"error":"no capacity on this location"}"#);
    let pinned = routed_fetch(vec![locations(), route("POST", "/api/v2/instances", [no_capacity])]);
    let chosen = request(&format!("geforcertx4090-pcie-24gb@{AUSTIN}"), AUSTIN);
    assert_fails(tensordock_adapter().create(&creds(), &chosen, &call_options(&pinned.fetch)).await, "no capacity");
    let posts = of_method(&pinned.seen.borrow(), "POST");
    assert_eq!(posts.len(), 1, "a create is never retried");
    let attributes = &posts[0].body["data"]["attributes"];
    assert_eq!(attributes["location_id"], AUSTIN);
    assert_eq!(attributes["resources"]["gpus"], json!({ "geforcertx4090-pcie-24gb": { "count": 1 } }));

    let none = routed_fetch(vec![locations()]);
    let options = call_options(&none.fetch);
    assert_fails(tensordock_adapter().create(&creds(), &request("rtx3090-pcie-24gb", "any"), &options).await, "not available");
    let windows = ProviderCreateRequest { kind: BoxKind::WindowsGpu, ..request("x", "any") };
    assert_fails(tensordock_adapter().create(&creds(), &windows, &options).await, "only Linux");
}

/// tensordock: status reads the unwrapped instance; 404 → gone; status words map case-insensitively
#[rt::test]
async fn status_maps_words_case_insensitively() {
    let running = routed_fetch(vec![route("GET", "/api/v2/instances/5c0ffee0", [ok(f("instance-get.json"))])]);
    let ref_ = instance(json!({ "instanceId": "5c0ffee0-1234-4abc-9def-00000000beef" }));
    assert_eq!(
        js(&tensordock_adapter().status(&creds(), &ref_, &call_options(&running.fetch)).await.unwrap()),
        json!({ "state": "running", "detail": "Running", "publicIp": "198.51.100.23", "hourlyUsd": 0.425 })
    );
    let ref_ = instance(json!({ "instanceId": "x" }));
    let gone = routed_fetch(vec![route("GET", "/api/v2/instances/", [answer(404, NOT_FOUND)])]);
    assert_eq!(tensordock_adapter().status(&creds(), &ref_, &call_options(&gone.fetch)).await.unwrap().state.as_str(), "gone");

    let base = rt::json::parse(&f("instance-get.json")).unwrap();
    for (raw, state) in [
        ("deploying", "pending"),
        ("starting", "pending"),
        ("Stopped", "stopped"),
        ("StoppedDisassociated", "stopped"),
        ("error", "error"),
    ] {
        let body = rt::json::stringify(&json!({ "data": with(&base, json!({ "status": raw })) }));
        let stub = routed_fetch(vec![route("GET", "/api/v2/instances/", [ok(body)])]);
        let status = tensordock_adapter().status(&creds(), &ref_, &call_options(&stub.fetch)).await.unwrap();
        assert_eq!(status.state.as_str(), state, "{raw}");
    }
}

/// tensordock: destroy is idempotent
#[rt::test]
async fn destroy_is_idempotent() {
    let stub = routed_fetch(vec![route("DELETE", "/api/v2/instances/", [ok(f("delete.json")), answer(404, NOT_FOUND)])]);
    let ref_ = instance(json!({ "instanceId": "5c0ffee0" }));
    tensordock_adapter().destroy(&creds(), &ref_, &call_options(&stub.fetch)).await.unwrap();
    tensordock_adapter().destroy(&creds(), &ref_, &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(stub.seen.borrow().len(), 2);
    let denied = routed_fetch(vec![route("DELETE", "/api/v2/instances/", [unauthorized()])]);
    assert_fails(tensordock_adapter().destroy(&creds(), &ref_, &call_options(&denied.fetch)).await, "Unauthorized");
}

/// tensordock: listManaged accepts both documented list shapes and keeps orq- names
#[rt::test]
async fn list_managed_accepts_both_list_shapes() {
    let first = routed_fetch(vec![route("GET", "/api/v2/instances", [ok(f("instances-list.json"))])]);
    let managed = tensordock_adapter().list_managed(&creds(), &call_options(&first.fetch)).await.unwrap();
    assert_eq!(
        rows(&managed, |instance| json!([instance.name, instance.box_id, instance.state])),
        json!([["orq-box-0123abcd", "box-0123abcd", "running"]])
    );
    let alt = routed_fetch(vec![route("GET", "/api/v2/instances", [ok(f("instances-list-alt.json"))])]);
    let managed = tensordock_adapter().list_managed(&creds(), &call_options(&alt.fetch)).await.unwrap();
    assert_eq!(
        rows(&managed, |instance| json!([instance.ref_["instanceId"], instance.box_id, instance.state])),
        json!([["66666666-7777-4888-9999-000000000000", "box-99887766", "stopped"]])
    );
}
