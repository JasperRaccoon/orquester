//! Port of apps/daemon/src/boxes/providers/hyperstack.test.ts
//!
//! Hyperstack adapter against fixtures (fixtures/hyperstack/) built from the Infrahub OpenAPI spec
//! (infrahub-api-doc.nexgencloud.com/api.json) and its documented examples; the 401 body is what the API returned to a fake key. No
//! live account was used; ids and IPs are made up. Stubbed fetch only.
use super::super::gpu_testing::shorthand::{
    answer, assert_fails, credentials, instance, js, lines, of_method, ok, route, rows, throttled, with,
};
use super::super::gpu_testing::{Route, call_options, fixture, routed_fetch, sample_create_request};
use super::{hyperstack_adapter, hyperstack_environment_name, pick_hyperstack_image};
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{ProviderCreateRequest, ProviderCredentials};
use serde_json::{Value, json};

fn creds() -> ProviderCredentials {
    credentials([("apiKey", "hs_test")])
}
fn f(name: &str) -> String {
    fixture("hyperstack", name)
}
fn offer_routes(pricebook: String) -> Vec<Route> {
    vec![
        route("GET", "/v1/core/flavors", [ok(f("flavors.json"))]),
        route("GET", "/v1/core/regions", [ok(f("regions.json"))]),
        route("GET", "/v1/pricebook", [ok(pricebook)]),
    ]
}
/// The reads of a create in CANADA-1.
fn create_reads() -> Vec<Route> {
    vec![
        route("GET", "/v1/core/flavors?region=CANADA-1", [ok(f("flavors.json"))]),
        route("GET", "/v1/pricebook", [ok(f("pricebook.json"))]),
        route("GET", "/v1/core/images?region=CANADA-1", [ok(f("images.json"))]),
    ]
}
fn a6000_request() -> ProviderCreateRequest {
    ProviderCreateRequest { size: "n3-RTX-A6000x1".into(), region: "CANADA-1".into(), ..sample_create_request(None) }
}

/// hyperstack: validate sends the api_key header; a bad key is ok:false
#[rt::test]
async fn validate_sends_the_api_key_header() {
    let good = routed_fetch(vec![route("GET", "/v1/core/environments", [ok(f("environments.json"))])]);
    assert_eq!(hyperstack_adapter().validate(&creds(), &call_options(&good.fetch)).await.unwrap(), Ok(()));
    assert_eq!(good.seen.borrow()[0].headers["api_key"], "hs_test");
    let bad = routed_fetch(vec![route("GET", "/v1/core/environments", [answer(401, f("unauthorized.json"))])]);
    let message = hyperstack_adapter().validate(&creds(), &call_options(&bad.fetch)).await.unwrap().unwrap_err();
    assert!(message.contains("Invalid API Key"), "{message}");
}

/// hyperstack: offers list in-stock GPU flavors priced from the pricebook plus the public IP
#[rt::test]
async fn offers_list_in_stock_flavors_priced_from_the_pricebook() {
    let stub = routed_fetch(offer_routes(f("pricebook.json")));
    let offers = hyperstack_adapter().offers(&creds(), BoxKind::LinuxGpu, &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");
    assert_eq!(
        rows(&offers.sizes, |size| json!([size.id, size.hourly_usd, size.regions])),
        json!([
            ["n3-RTX-A6000x1", 0.507, ["CANADA-1"]],
            ["n3-H100x1", 1.907, ["NORWAY-1", "CANADA-1"]],
            // No pricebook or table entry for this GPU.
            ["n3-L40Sx1", null, ["US-1"]]
        ])
    );
    let a6000 = &offers.sizes[0];
    assert_eq!(js(&a6000.gpu), json!({ "model": "RTX-A6000", "count": 1, "vramGb": null }));
    assert_eq!((a6000.vcpu, a6000.ram_gb), (28.0, 58.0));
    assert_eq!(offers.sizes[1].disk_gb, Some(850.0));
    assert_eq!(
        rows(&offers.regions, |region| json!([region.id, region.country])),
        json!([["CANADA-1", "CA"], ["NORWAY-1", "NO"], ["US-1", "US"]])
    );
}

/// hyperstack: a GPU missing from the pricebook is priced from the bundled table
#[rt::test]
async fn a_gpu_missing_from_the_pricebook_is_priced_from_the_table() {
    let mut pricebook = rt::json::parse(&f("pricebook.json")).unwrap();
    pricebook.as_array_mut().unwrap().retain(|entry| entry["name"] != "H100-80G-PCIe");
    let stub = routed_fetch(offer_routes(rt::json::stringify(&pricebook)));
    let offers = hyperstack_adapter().offers(&creds(), BoxKind::LinuxGpu, &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "table");
    assert_eq!(offers.sizes.iter().find(|size| size.id == "n3-H100x1").unwrap().hourly_usd, Some(2.507));
}

/// hyperstack: create ensures the region environment, imports the box key pair and starts one labelled VM
#[rt::test]
async fn create_ensures_the_environment_imports_the_key_and_starts_one_vm() {
    let mut routes = create_reads();
    routes.extend([
        route("POST", "/v1/core/environments", [answer(409, f("environment-exists.json"))]),
        route("POST", "/v1/core/keypairs", [ok(f("keypair-imported.json"))]),
        route("POST", "/v1/core/virtual-machines", [ok(f("vm-create.json"))]),
    ]);
    let stub = routed_fetch(routes);
    let request = a6000_request();
    let result = hyperstack_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await.unwrap();
    let posts = of_method(&stub.seen.borrow(), "POST");
    assert_eq!(posts[0].body, json!({ "name": "orquester-canada-1", "region": "CANADA-1" }));
    assert_eq!(
        posts[1].body,
        json!({ "name": "orq-box-0123abcd", "environment_name": "orquester-canada-1", "public_key": request.ssh_public_key })
    );
    assert_eq!(
        posts[2].body,
        json!({
            "name": "orq-box-0123abcd",
            "environment_name": "orquester-canada-1",
            "image_name": "Ubuntu Server 22.04 LTS R550 CUDA 12.4 with Docker",
            "flavor_name": "n3-RTX-A6000x1",
            "key_name": "orq-box-0123abcd",
            "count": 1,
            "assign_floating_ip": true,
            "create_bootable_volume": false,
            "user_data": request.bootstrap.cloud_init,
            "labels": ["orquester-box=box-0123abcd"]
        })
    );
    assert_eq!(posts.len(), 3, "the VM create is sent once");
    assert_eq!(
        js(&result),
        json!({
            "ref": { "vmId": 7613, "region": "CANADA-1", "environment": "orquester-canada-1", "keypairId": 5521, "keyName": "orq-box-0123abcd" },
            "hourlyUsd": 0.507
        })
    );
}

/// hyperstack: a key pair left by an earlier attempt (409) is reused
#[rt::test]
async fn a_key_pair_left_by_an_earlier_attempt_is_reused() {
    let taken = r#"{"status":false,"message":"Keypair orq-box-0123abcd already exists","error_reason":"already_exist"}"#;
    let mut routes = create_reads();
    routes.extend([
        route("POST", "/v1/core/environments", [ok(f("environment-created.json"))]),
        route("POST", "/v1/core/keypairs", [answer(409, taken)]),
        route("GET", "/v1/core/keypairs?search=orq-box-0123abcd", [ok(f("keypairs-search.json"))]),
        route("POST", "/v1/core/virtual-machines", [ok(f("vm-create.json"))]),
    ]);
    let stub = routed_fetch(routes);
    let result = hyperstack_adapter().create(&creds(), &a6000_request(), &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(result.ref_["keypairId"], 5521);
    assert_eq!(stub.seen.borrow().last().unwrap().body["key_name"], "orq-box-0123abcd");
}

/// hyperstack: a rejected VM create removes the key pair it imported; unknown flavors fail early
#[rt::test]
async fn a_rejected_create_removes_the_key_pair() {
    let no_stock = r#"{"status":false,"message":"Insufficient stock for flavor","error_reason":"bad_request"}"#;
    let stub = routed_fetch(vec![
        route("GET", "/v1/core/flavors?region=CANADA-1", [ok(f("flavors.json"))]),
        route("GET", "/v1/pricebook", [ok(f("pricebook.json"))]),
        route("POST", "/v1/core/environments", [ok(f("environment-created.json"))]),
        route("POST", "/v1/core/keypairs", [ok(f("keypair-imported.json"))]),
        route("POST", "/v1/core/virtual-machines", [answer(400, no_stock)]),
        route("DELETE", "/v1/core/keypair/5521", [ok(f("keypair-deleted.json"))]),
    ]);
    let request = ProviderCreateRequest { image: Some("Ubuntu Server 24.04 LTS (Noble Numbat)".into()), ..a6000_request() };
    assert_fails(hyperstack_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await, "Insufficient stock");
    let seen = stub.seen.borrow();
    assert!(!seen.iter().any(|call| call.url.contains("/core/images")), "an explicit image skips the image lookup");
    assert_eq!(of_method(&seen, "DELETE").len(), 1);

    let unknown = routed_fetch(vec![
        route("GET", "/v1/core/flavors?region=US-1", [ok(f("flavors.json"))]),
        route("GET", "/v1/pricebook", [ok(f("pricebook.json"))]),
        route("GET", "/v1/core/images", [ok(f("images.json"))]),
    ]);
    let request = ProviderCreateRequest { size: "n3-B200x1".into(), region: "US-1".into(), ..sample_create_request(None) };
    assert_fails(hyperstack_adapter().create(&creds(), &request, &call_options(&unknown.fetch)).await, "not offered");
}

/// hyperstack: a VM create that fails on Hyperstack's side removes the key pair too
#[rt::test]
async fn a_create_failing_on_their_side_removes_the_key_pair() {
    let stub = routed_fetch(vec![
        route("GET", "/v1/core/flavors?region=CANADA-1", [ok(f("flavors.json"))]),
        route("GET", "/v1/pricebook", [ok(f("pricebook.json"))]),
        route("POST", "/v1/core/environments", [ok(f("environment-created.json"))]),
        route("POST", "/v1/core/keypairs", [ok(f("keypair-imported.json"))]),
        route("POST", "/v1/core/virtual-machines", [answer(503, r#"{"message":"Service unavailable"}"#)]),
        route("DELETE", "/v1/core/keypair/5521", [ok(f("keypair-deleted.json"))]),
    ]);
    let request = ProviderCreateRequest { image: Some("Ubuntu Server 24.04 LTS (Noble Numbat)".into()), ..a6000_request() };
    assert_fails(hyperstack_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await, "Service unavailable");
    assert_eq!(of_method(&stub.seen.borrow(), "DELETE").len(), 1);
}

/// hyperstack: status maps VM states and 404 → gone
#[rt::test]
async fn status_maps_vm_states() {
    let running = routed_fetch(vec![route("GET", "/v1/core/virtual-machines/7613", [ok(f("vm-get.json"))])]);
    let ref_ = instance(json!({ "vmId": 7613 }));
    assert_eq!(
        js(&hyperstack_adapter().status(&creds(), &ref_, &call_options(&running.fetch)).await.unwrap()),
        json!({ "state": "running", "detail": "ACTIVE", "publicIp": "192.0.2.118", "hourlyUsd": null })
    );
    let gone = routed_fetch(vec![route("GET", "/v1/core/virtual-machines/", [answer(404, f("vm-not-found.json"))])]);
    assert_eq!(hyperstack_adapter().status(&creds(), &ref_, &call_options(&gone.fetch)).await.unwrap().state.as_str(), "gone");
    let vm: Value = rt::json::parse(&f("vm-get.json")).unwrap()["instance"].clone();
    for (raw, state) in [
        ("CREATING", "pending"),
        ("BUILD", "pending"),
        ("SHUTOFF", "stopped"),
        ("HIBERNATED", "stopped"),
        ("DELETING", "gone"),
        ("ERROR", "error"),
    ] {
        let body = rt::json::stringify(&json!({ "instance": with(&vm, json!({ "status": raw })) }));
        let stub = routed_fetch(vec![route("GET", "/v1/core/virtual-machines/", [ok(body)])]);
        let status = hyperstack_adapter().status(&creds(), &instance(json!({ "vmId": 1 })), &call_options(&stub.fetch)).await.unwrap();
        assert_eq!(status.state.as_str(), state, "{raw}");
    }
}

/// hyperstack: destroy deletes the VM and its key pair, idempotently, retrying after creation settles
#[rt::test]
async fn destroy_deletes_the_vm_and_its_key_pair() {
    let no_key = r#"{"status":false,"message":"Keypair not found","error_reason":"not_found"}"#;
    let plain = routed_fetch(vec![
        route("DELETE", "/v1/core/virtual-machines/7613", [ok(f("vm-deleted.json")), answer(404, f("vm-not-found.json"))]),
        route("DELETE", "/v1/core/keypair/5521", [ok(f("keypair-deleted.json")), answer(404, no_key)]),
    ]);
    let ref_ = instance(json!({ "vmId": 7613, "keypairId": 5521 }));
    hyperstack_adapter().destroy(&creds(), &ref_, &call_options(&plain.fetch)).await.unwrap();
    hyperstack_adapter().destroy(&creds(), &ref_, &call_options(&plain.fetch)).await.unwrap();
    assert_eq!(plain.seen.borrow().len(), 4);

    let creating = routed_fetch(vec![
        route("DELETE", "/v1/core/virtual-machines/7613", [answer(400, f("vm-creating-cannot-delete.json")), ok(f("vm-deleted.json"))]),
        route("GET", "/v1/core/virtual-machines/7613", [ok(f("vm-get.json"))]),
        route("GET", "/v1/core/keypairs?search=orq-box-0123abcd", [ok(f("keypairs-search.json"))]),
        route("DELETE", "/v1/core/keypair/5521", [ok(f("keypair-deleted.json"))]),
    ]);
    // A ref from list_managed: the key pair is found by its exact name.
    let ref_ = instance(json!({ "vmId": 7613, "keyName": "orq-box-0123abcd" }));
    hyperstack_adapter().destroy(&creds(), &ref_, &call_options(&creating.fetch)).await.unwrap();
    assert_eq!(
        lines(&creating.seen.borrow()),
        [
            "DELETE /v1/core/virtual-machines/7613",
            "GET /v1/core/virtual-machines/7613",
            "DELETE /v1/core/virtual-machines/7613",
            "GET /v1/core/keypairs",
            "DELETE /v1/core/keypair/5521"
        ]
    );
}

/// hyperstack: listManaged keeps labelled or orq- named VMs
#[rt::test]
async fn list_managed_keeps_labelled_or_named_vms() {
    let stub = routed_fetch(vec![route("GET", "/v1/core/virtual-machines?page=1&pageSize=100", [ok(f("vms-list.json"))])]);
    let managed = hyperstack_adapter().list_managed(&creds(), &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(stub.seen.borrow().len(), 1);
    assert_eq!(
        rows(&managed, |vm| json!([vm.ref_["vmId"], vm.box_id, vm.state, vm.ref_["keyName"]])),
        json!([[7613, "box-0123abcd", "running", "orq-box-0123abcd"], [7615, "box-99887766", "stopped", "orq-box-99887766"]])
    );
}

/// Not in the TS suite: a creation time no date can hold fails the listing, as `toISOString` does.
#[rt::test]
async fn list_managed_fails_on_an_impossible_creation_time() {
    let mut listing: Value = serde_json::from_str(&f("vms-list.json")).unwrap();
    listing["instances"][0]["created_at"] = json!(1e300);
    let stub = routed_fetch(vec![route("GET", "/v1/core/virtual-machines?page=1&pageSize=100", [ok(listing.to_string())])]);
    let error = hyperstack_adapter().list_managed(&creds(), &call_options(&stub.fetch)).await.unwrap_err();
    assert_eq!(error.message(), "Invalid time value");
}

/// hyperstack: helpers pick the newest CUDA image and name environments; 429 is retried
#[rt::test]
async fn helpers_pick_the_newest_image_and_429_is_retried() {
    assert_eq!(
        pick_hyperstack_image(&[
            "Ubuntu Server 22.04 LTS R535 CUDA 12.2 with Docker",
            "Ubuntu Server 24.04 LTS R570 CUDA 12.8 with Docker",
            "Ubuntu Server 24.04 LTS (Noble Numbat)",
            "Windows Server 2022"
        ])
        .as_deref(),
        Some("Ubuntu Server 24.04 LTS R570 CUDA 12.8 with Docker")
    );
    assert_eq!(pick_hyperstack_image(&["Windows Server 2022"]), None);
    assert_eq!(hyperstack_environment_name("NORWAY-1"), "orquester-norway-1");

    let stub = routed_fetch(vec![route("GET", "/v1/core/environments", [throttled(""), ok(f("environments.json"))])]);
    assert_eq!(hyperstack_adapter().validate(&creds(), &call_options(&stub.fetch)).await.unwrap(), Ok(()));
    assert_eq!(stub.seen.borrow().len(), 2);
}
