//! Port of apps/daemon/src/boxes/providers/cloudrift.test.ts
//!
//! CloudRift adapter. `instance-types.json` and `recipes.json` were recorded from CloudRift's public (unauthenticated) catalog
//! endpoints on 2026-10-20, trimmed to three types; their availability and kernel-module fields were set by hand so the test has
//! stock to offer. The instance, rent and terminate bodies follow the OpenAPI spec (api.cloudrift.ai/api-docs/openapi.json); the
//! plain-text errors are the API's documented wording. No live account was used. Stubbed fetch only.
use super::super::gpu_testing::shorthand::{answer, assert_fails, credentials, instance, js, ok, plain, route, rows};
use super::super::gpu_testing::{Route, call_options, fixture, routed_fetch, sample_create_request};
use super::cloudrift_adapter;
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{ProviderCreateRequest, ProviderCredentials};
use orq_boxes_providers_1::boxes::providers::gpu_common::detached_start_command;
use serde_json::{Value, json};

const INSTANCE_ID: &str = "f8c403e6-3a1b-4c55-9d0e-7b2a1c9e0d11";

fn creds() -> ProviderCredentials {
    credentials([("apiKey", "rift_secret_key_123")])
}
fn f(name: &str) -> String {
    fixture("cloudrift", name)
}
fn image_of(name: &str) -> Value {
    let recipes = rt::json::parse(&f("recipes.json")).unwrap();
    let groups = recipes["data"]["groups"].as_array().unwrap();
    let recipe = groups.iter().flat_map(|group| group["recipes"].as_array().unwrap()).find(|recipe| recipe["name"] == name).unwrap();
    recipe["details"]["VirtualMachine"]["image_url"].clone()
}
fn catalog_routes() -> Vec<Route> {
    vec![
        route("POST", "/api/v1/instance-types/list", [ok(f("instance-types.json"))]),
        route("POST", "/api/v1/recipes/list", [ok(f("recipes.json"))]),
    ]
}
fn list_route(name: &str) -> Route {
    route("POST", "/api/v1/instances/list", [ok(f(name))])
}
fn request(size: &str, region: &str) -> ProviderCreateRequest {
    ProviderCreateRequest { size: size.into(), region: region.into(), ..sample_create_request(None) }
}

/// cloudrift: validate posts /auth/me with X-API-Key; a bad key never leaks into the message
#[rt::test]
async fn validate_never_leaks_a_bad_key() {
    let good = routed_fetch(vec![route("POST", "/api/v1/auth/me", [ok(f("auth-me.json"))])]);
    assert_eq!(cloudrift_adapter().validate(&creds(), &call_options(&good.fetch)).await.unwrap(), Ok(()));
    assert_eq!(good.seen.borrow()[0].headers["x-api-key"], "rift_secret_key_123");

    let bad = routed_fetch(vec![route("POST", "/api/v1/auth/me", [plain(403, "API key rift_secret_key_123 not found")])]);
    let message = cloudrift_adapter().validate(&creds(), &call_options(&bad.fetch)).await.unwrap().unwrap_err();
    assert!(message.contains("API key … not found"), "{message}");
    assert!(!message.contains("rift_secret_key_123"));
}

/// cloudrift: offers list GPU variants with a free node, priced from cents
#[rt::test]
async fn offers_list_variants_with_a_free_node() {
    let stub = routed_fetch(vec![route("POST", "/api/v1/instance-types/list", [ok(f("instance-types.json"))])]);
    let offers = cloudrift_adapter().offers(&creds(), BoxKind::LinuxGpu, &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(
        stub.seen.borrow()[0].body,
        json!({
            "version": "2026-10-12",
            "data": { "selector": { "ByServiceAndLocation": { "services": ["vm"], "datacenters": null } } }
        })
    );
    assert_eq!(
        rows(&offers.sizes, |size| json!([size.id, size.hourly_usd, size.regions])),
        json!([["rtx49-7c-kn.1", 0.388, ["any", "ap-east-tw-kn-2"]], ["rtx59-16c-nr.1", 0.624, ["any", "us-east-nc-nr-1"]]])
    );
    let rtx5090 = &offers.sizes[1];
    assert_eq!(js(&rtx5090.gpu), json!({ "model": "RTX 5090", "count": 1, "vramGb": 32 }));
    assert_eq!((rtx5090.vcpu, rtx5090.ram_gb, rtx5090.disk_gb), (30.0, 100.0, Some(1000.0)));
    assert_eq!(
        rows(&offers.regions, |region| json!([region.id, region.country])),
        json!([["any", null], ["ap-east-tw-kn-2", "TWN"], ["us-east-nc-nr-1", "USA"]])
    );
}

/// cloudrift: create rents once with the right driver image, one-line cloud-init command, name and tag
#[rt::test]
async fn create_rents_once_with_the_right_driver_image() {
    let mut routes = catalog_routes();
    routes.push(route("POST", "/api/v1/instances/rent", [answer(201, f("rent.json"))]));
    let stub = routed_fetch(routes);
    let request = request("rtx49-7c-kn.1", "any");
    let result = cloudrift_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await.unwrap();
    let rents: Vec<_> = stub.seen.borrow().iter().filter(|call| call.url.ends_with("/instances/rent")).cloned().collect();
    assert_eq!(rents.len(), 1);
    let data = &rents[0].body["data"];
    assert_eq!(
        data["selector"],
        json!({ "ByInstanceTypeAndLocation": { "instance_type": "rtx49-7c-kn.1", "datacenters": ["ap-east-tw-kn-2"] } })
    );
    let vm = &data["config"]["VirtualMachine"];
    // This type loads only proprietary kernel modules.
    assert_eq!(vm["image_url"], image_of("Ubuntu 24.04 Server (R580 proprietary, CUDA 12.9)"));
    assert_eq!(vm["cloudinit_commands"], detached_start_command(&request.bootstrap.posix_script));
    assert_eq!(vm["ssh_key"], json!({ "PublicKeys": [request.ssh_public_key] }));
    assert_eq!(data["with_public_ip"], true);
    assert_eq!(data["name"], "orq-box-0123abcd");
    assert_eq!(data["tags"], json!(["orquester-box=box-0123abcd"]));
    assert_eq!(js(&result), json!({ "ref": { "instanceId": INSTANCE_ID, "instanceType": "rtx49-7c-kn.1" }, "hourlyUsd": 0.388 }));
}

/// cloudrift: create fails without a free node and never retries a failed rent
#[rt::test]
async fn create_fails_without_a_free_node_and_never_retries() {
    let busy = routed_fetch(catalog_routes());
    assert_fails(cloudrift_adapter().create(&creds(), &request("rtx59-16c-nr.2", "any"), &call_options(&busy.fetch)).await, "no free");
    assert_fails(cloudrift_adapter().create(&creds(), &request("nope.1", "any"), &call_options(&busy.fetch)).await, "unknown instance type");

    let mut routes = catalog_routes();
    routes.push(route("POST", "/api/v1/instances/rent", [plain(503, "NodeAllocationModeMixed")]));
    let failing = routed_fetch(routes);
    let request = request("rtx59-16c-nr.1", "us-east-nc-nr-1");
    assert_fails(cloudrift_adapter().create(&creds(), &request, &call_options(&failing.fetch)).await, "NodeAllocationModeMixed");
    let rents: Vec<_> = failing.seen.borrow().iter().filter(|call| call.url.ends_with("/instances/rent")).cloned().collect();
    assert_eq!(rents.len(), 1);
    let vm = &rents[0].body["data"];
    assert_eq!(vm["config"]["VirtualMachine"]["image_url"], image_of("Ubuntu 24.04 Server (R580, CUDA 13.3)"), "open modules, newest CUDA");
    assert_eq!(vm["with_public_ip"], false, "that data center has no public IPs");
}

/// cloudrift: status by id; a missing instance is gone; Failed carries the user message
#[rt::test]
async fn status_by_id() {
    let active = routed_fetch(vec![list_route("list-one.json")]);
    let ref_ = instance(json!({ "instanceId": INSTANCE_ID }));
    assert_eq!(
        js(&cloudrift_adapter().status(&creds(), &ref_, &call_options(&active.fetch)).await.unwrap()),
        json!({ "state": "running", "detail": "Active", "publicIp": "203.0.113.90", "hourlyUsd": null })
    );
    assert_eq!(active.seen.borrow()[0].body["data"]["selector"], json!({ "ById": [INSTANCE_ID] }));

    let missing = routed_fetch(vec![list_route("list-empty.json")]);
    let status = cloudrift_adapter().status(&creds(), &instance(json!({ "instanceId": "x" })), &call_options(&missing.fetch)).await.unwrap();
    assert_eq!(status.state.as_str(), "gone");

    let failed = routed_fetch(vec![list_route("list-by-status.json")]);
    let ref_ = instance(json!({ "instanceId": "00000000-0000-4000-8000-000000000002" }));
    let status = cloudrift_adapter().status(&creds(), &ref_, &call_options(&failed.fetch)).await.unwrap();
    assert_eq!((status.state.as_str(), status.detail.as_deref()), ("error", Some("The VM failed to boot")));
}

/// cloudrift: destroy terminates; an empty terminated list is fine when the instance is gone
#[rt::test]
async fn destroy_terminates() {
    let terminate = |name: &str| route("POST", "/api/v1/instances/terminate", [answer(201, f(name))]);
    let ref_ = instance(json!({ "instanceId": INSTANCE_ID }));
    let done = routed_fetch(vec![terminate("terminate.json")]);
    cloudrift_adapter().destroy(&creds(), &ref_, &call_options(&done.fetch)).await.unwrap();
    assert_eq!(done.seen.borrow().len(), 1);

    let already = routed_fetch(vec![terminate("terminate-none.json"), list_route("list-empty.json")]);
    cloudrift_adapter().destroy(&creds(), &ref_, &call_options(&already.fetch)).await.unwrap();

    let stuck = routed_fetch(vec![terminate("terminate-none.json"), list_route("list-one.json")]);
    assert_fails(cloudrift_adapter().destroy(&creds(), &ref_, &call_options(&stuck.fetch)).await, "did not stop");
}

/// cloudrift: listManaged reads live statuses and keeps tagged or orq- named instances
#[rt::test]
async fn list_managed_keeps_tagged_or_named_instances() {
    let stub = routed_fetch(vec![list_route("list-by-status.json")]);
    let managed = cloudrift_adapter().list_managed(&creds(), &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(
        stub.seen.borrow()[0].body["data"]["selector"],
        json!({ "ByStatus": { "statuses": ["Initializing", "Active", "Deactivating", "Failed"] } })
    );
    assert_eq!(
        rows(&managed, |instance| json!([instance.name, instance.box_id, instance.state])),
        json!([["orq-box-0123abcd", "box-0123abcd", "running"], ["orq-box-99887766", "box-99887766", "error"]])
    );
}
