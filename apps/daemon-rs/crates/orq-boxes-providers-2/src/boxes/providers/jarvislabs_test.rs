//! Port of apps/daemon/src/boxes/providers/jarvislabs.test.ts
//!
//! Jarvislabs adapter. `server-meta.json` was recorded on 2026-10-20 from the public twin of `misc/server_meta`
//! (`general_api/general_server_meta`, same shape); the other fixtures follow the official `jarvislabs` SDK source
//! (transport/instances/scripts modules and their test mocks) and the backend's OpenAPI spec; the 403 body is what the backend
//! returned without a token. No live account was used; ids are made up. Stubbed fetch only.
use super::super::gpu_testing::shorthand::{answer, assert_fails, credentials, instance, js, of_method, ok, route, rows, throttled};
use super::super::gpu_testing::{Reply, Route, SeenRequest, call_options, fixture, routed_fetch, sample_create_request};
use super::jarvislabs_adapter;
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{ProviderCreateRequest, ProviderCredentials};
use orq_boxes_providers_1::boxes::providers::jarvislabs::{JARVIS_STORAGE_GB, jarvis_startup_script, multipart_script};
use rt::url::Url;
use serde_json::{Value, json};

const NOIDA: &str = "https://backendn.jarvislabs.net";
const CHENNAI: &str = "https://backendc.jarvislabs.net";

fn creds() -> ProviderCredentials {
    credentials([("apiKey", "jl_test")])
}
fn f(name: &str) -> String {
    fixture("jarvislabs", name)
}
fn origin(call: &SeenRequest) -> String {
    Url::parse(&call.url).unwrap().origin()
}
fn meta_route() -> Route {
    route("GET", "/misc/server_meta", [ok(f("server-meta.json"))])
}
fn request(size: &str, region: &str) -> ProviderCreateRequest {
    ProviderCreateRequest { size: size.into(), region: region.into(), ..sample_create_request(None) }
}

/// jarvislabs: validate reads the balance on the default host; 403 Not authenticated is ok:false
#[rt::test]
async fn validate_reads_the_balance() {
    let good = routed_fetch(vec![route("GET", "/users/balance", [ok(f("balance.json"))])]);
    assert_eq!(jarvislabs_adapter().validate(&creds(), &call_options(&good.fetch)).await.unwrap(), Ok(()));
    assert_eq!(origin(&good.seen.borrow()[0]), NOIDA);
    assert_eq!(good.seen.borrow()[0].headers["authorization"], "Bearer jl_test");
    let bad = routed_fetch(vec![route("GET", "/users/balance", [answer(403, f("not-authenticated.json"))])]);
    let message = jarvislabs_adapter().validate(&creds(), &call_options(&bad.fetch)).await.unwrap().unwrap_err();
    assert!(message.contains("Not authenticated"), "{message}");
}

/// jarvislabs: offers list container GPUs with free devices, live-priced, per region
#[rt::test]
async fn offers_list_container_gpus_with_free_devices() {
    let stub = routed_fetch(vec![route("GET", "/misc/server_meta?workload_type=container", [ok(f("server-meta.json"))])]);
    let offers = jarvislabs_adapter().offers(&creds(), BoxKind::LinuxGpu, &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(origin(&stub.seen.borrow()[0]), NOIDA);
    assert_eq!(offers.price_source.as_str(), "live");
    // H100 is VM-only there; L4/H200 have both rows but appear once.
    assert_eq!(
        rows(&offers.sizes, |size| json!([size.id, size.hourly_usd, size.regions])),
        json!([
            ["A30", 0.41, ["india-noida-01"]],
            ["L4", 0.44, ["india-noida-01"]],
            ["A100", 0.89, ["india-noida-01"]],
            ["A100-80GB", 1.49, ["india-noida-01"]],
            ["RTX-PRO6000", 2.19, ["india-chennai-01"]],
            ["H200", 4.59, ["india-noida-01"]]
        ])
    );
    let l4 = &offers.sizes[1];
    assert_eq!(js(&l4.gpu), json!({ "model": "L4", "count": 1, "vramGb": 24 }));
    assert_eq!((l4.vcpu, l4.ram_gb, l4.disk_gb), (28.0, 124.0, Some(JARVIS_STORAGE_GB)));
    assert_eq!(rows(&offers.regions, |region| json!([region.id, region.country])), json!([["india-chennai-01", "IN"], ["india-noida-01", "IN"]]));

    // A GPU whose price differs by region is one offer per price.
    let mut meta = rt::json::parse(&f("server-meta.json")).unwrap();
    let mut dearer = meta["server_meta"].as_array().unwrap().iter().find(|row| row["gpu_type"] == "L4").unwrap().clone();
    dearer["workload_type"] = json!("container");
    dearer["effective_num_free_devices"] = json!(1);
    dearer["region"] = json!("india-chennai-01");
    dearer["price_per_hour"] = json!(0.5);
    let mut cheaper = dearer.clone();
    cheaper["region"] = json!("india-noida-01");
    cheaper["price_per_hour"] = json!(0.44);
    let body = rt::json::stringify(&json!({ "server_meta": [dearer, cheaper] }));
    let regional = routed_fetch(vec![route("GET", "/misc/server_meta", [ok(body)])]);
    let offers = jarvislabs_adapter().offers(&creds(), BoxKind::LinuxGpu, &call_options(&regional.fetch)).await.unwrap();
    assert_eq!(
        rows(&offers.sizes, |size| json!([size.id, size.hourly_usd, size.regions])),
        json!([["L4", 0.44, ["india-noida-01"]], ["L4@india-chennai-01", 0.5, ["india-chennai-01"]]])
    );

    for row in meta["server_meta"].as_array_mut().unwrap() {
        if row["gpu_type"] == "A30" {
            row["effective_num_free_devices"] = json!(0);
        }
        if row["gpu_type"] == "L4" {
            row["price_per_hour"] = Value::Null;
        }
    }
    let changed = routed_fetch(vec![route("GET", "/misc/server_meta", [ok(rt::json::stringify(&meta))])]);
    let offers = jarvislabs_adapter().offers(&creds(), BoxKind::LinuxGpu, &call_options(&changed.fetch)).await.unwrap();
    assert!(!offers.sizes.iter().any(|size| size.id == "A30"), "no free devices");
    assert_eq!(offers.sizes.iter().find(|size| size.id == "L4").unwrap().hourly_usd, Some(0.44), "table price");
    assert_eq!(offers.price_source.as_str(), "table");
}

/// jarvislabs: create uploads the startup script, finds its id, creates once on the region host
#[rt::test]
async fn create_uploads_the_script_and_creates_once() {
    let stub = routed_fetch(vec![
        meta_route(),
        route("POST", "/scripts/add?name=orq-box-0123abcd", [ok(f("script-added.json"))]),
        route("GET", "/scripts/", [ok(f("scripts.json"))]),
        route("POST", "/templates/pytorch/create", [ok(f("create.json"))]),
    ]);
    let request = request("RTX-PRO6000@india-chennai-01", "india-chennai-01");
    let result = jarvislabs_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await.unwrap();
    let seen = stub.seen.borrow();
    let upload = seen.iter().find(|call| call.url.contains("/scripts/add")).unwrap();
    assert_eq!(origin(upload), NOIDA);
    let content_type = &upload.headers["content-type"];
    assert!(rt::re!(r"^multipart\/form-data; boundary=----orq[0-9a-f]+$").test(content_type), "{content_type}");
    let body = upload.body.as_str().unwrap();
    assert!(body.contains(&jarvis_startup_script(&request.bootstrap.posix_script)));
    assert!(body.contains(r#"name="script"; filename="orq-bootstrap.sh""#));
    let creates: Vec<&SeenRequest> = seen.iter().filter(|call| call.url.contains("/templates/pytorch/create")).collect();
    assert_eq!(creates.len(), 1);
    assert_eq!(origin(creates[0]), CHENNAI);
    assert_eq!(
        creates[0].body,
        json!({
            "gpu_type": "RTX-PRO6000",
            "num_gpus": 1,
            "hdd": rt::json::number(JARVIS_STORAGE_GB),
            "region": "india-chennai-01",
            "name": "orq-box-0123abcd",
            "is_spot": false,
            "duration": "hour",
            "disk_type": "ssd",
            "http_ports": "",
            "script_id": "27",
            "script_args": "",
            "fs_id": null,
            "arguments": ""
        })
    );
    assert_eq!(
        js(&result),
        json!({ "ref": { "machineId": 314159, "region": "india-chennai-01", "scriptId": 27, "name": "orq-box-0123abcd" }, "hourlyUsd": 2.19 })
    );
}

/// jarvislabs: a create answered without machine_id fails and removes the script
#[rt::test]
async fn a_create_without_machine_id_fails_and_removes_the_script() {
    let stub = routed_fetch(vec![
        meta_route(),
        route("POST", "/scripts/add", [ok(f("script-added.json"))]),
        route("GET", "/scripts/", [ok(f("scripts.json"))]),
        route("POST", "/templates/pytorch/create", [ok(f("create-no-id.json"))]),
        route("DELETE", "/scripts/?script_id=27", [ok(f("script-deleted.json"))]),
    ]);
    let created = jarvislabs_adapter().create(&creds(), &request("L4", "india-noida-01"), &call_options(&stub.fetch)).await;
    assert_fails(created, "Insufficient balance");
    assert_eq!(of_method(&stub.seen.borrow(), "DELETE").len(), 1);

    let missing_script = routed_fetch(vec![
        meta_route(),
        route("POST", "/scripts/add", [ok(r#"{"message":"Script name already exists"}"#)]),
        route("GET", "/scripts/", [ok(f("scripts-empty.json"))]),
    ]);
    let options = call_options(&missing_script.fetch);
    assert_fails(
        jarvislabs_adapter().create(&creds(), &request("L4", "india-noida-01"), &options).await,
        "startup script was not stored (Script name already exists)",
    );
    assert_fails(jarvislabs_adapter().create(&creds(), &request("H100", "india-noida-01"), &options).await, "not offered");
}

/// jarvislabs: a create that fails on Jarvislabs' side leaves no script behind
#[rt::test]
async fn a_create_failing_on_their_side_leaves_no_script() {
    let failed = || Reply { headers: [("retry-after".to_owned(), "0".to_owned())].into(), ..answer(500, r#"{"detail":"Internal Server Error"}"#) };
    let scripts = || ok(f("scripts.json"));
    // The create fails; or the script's id cannot be read before it.
    for lookups in [vec![scripts()], vec![failed(), failed(), failed(), failed(), scripts()]] {
        let stub = routed_fetch(vec![
            meta_route(),
            route("POST", "/scripts/add", [ok(f("script-added.json"))]),
            route("GET", "/scripts/", lookups),
            route("POST", "/templates/pytorch/create", [failed()]),
            route("DELETE", "/scripts/?script_id=27", [ok(f("script-deleted.json"))]),
        ]);
        let created = jarvislabs_adapter().create(&creds(), &request("L4", "india-noida-01"), &call_options(&stub.fetch)).await;
        assert_fails(created, "Internal Server Error");
        assert_eq!(of_method(&stub.seen.borrow(), "DELETE").len(), 1);
    }
}

/// jarvislabs: status reads users/fetch; a not-found reply (any spelling of success) or a destroying instance means gone
#[rt::test]
async fn status_reads_users_fetch() {
    let running = routed_fetch(vec![route("GET", "/users/fetch/314159", [ok(f("fetch-one.json"))])]);
    let status = jarvislabs_adapter().status(&creds(), &instance(json!({ "machineId": 314159 })), &call_options(&running.fetch)).await;
    assert_eq!(js(&status.unwrap()), json!({ "state": "running", "detail": "Running", "publicIp": null, "hourlyUsd": null }));
    for name in ["fetch-missing.json", "fetch-destroying.json"] {
        let stub = routed_fetch(vec![route("GET", "/users/fetch/", [ok(f(name))])]);
        let status = jarvislabs_adapter().status(&creds(), &instance(json!({ "machineId": 1 })), &call_options(&stub.fetch)).await;
        assert_eq!(status.unwrap().state.as_str(), "gone", "{name}");
    }
}

/// jarvislabs: destroy on the region host, tolerating gone instances, then deletes the script
#[rt::test]
async fn destroy_on_the_region_host_then_deletes_the_script() {
    let done = routed_fetch(vec![
        route("POST", "/misc/destroy?machine_id=314159", [ok(f("destroy.json"))]),
        route("DELETE", "/scripts/?script_id=27", [ok(f("script-deleted.json"))]),
    ]);
    let ref_ = instance(json!({ "machineId": 314159, "region": "india-chennai-01", "scriptId": 27 }));
    jarvislabs_adapter().destroy(&creds(), &ref_, &call_options(&done.fetch)).await.unwrap();
    assert_eq!(origin(&done.seen.borrow()[0]), CHENNAI);
    assert_eq!(origin(&done.seen.borrow()[1]), NOIDA);

    let gone = routed_fetch(vec![
        route("POST", "/misc/destroy", [ok(f("destroy-error.json"))]),
        route("GET", "/users/fetch/314159", [ok(f("fetch-missing.json"))]),
        route("GET", "/scripts/", [ok(f("scripts.json"))]),
        route("DELETE", "/scripts/?script_id=27", [answer(404, r#"{"detail":"Not Found"}"#)]),
    ]);
    // A reconciler ref: the script is found by the instance name.
    let ref_ = instance(json!({ "machineId": 314159, "region": "india-noida-01", "name": "orq-box-0123abcd" }));
    jarvislabs_adapter().destroy(&creds(), &ref_, &call_options(&gone.fetch)).await.unwrap();

    let busy = routed_fetch(vec![
        route("POST", "/misc/destroy", [ok(f("destroy-error.json"))]),
        route("GET", "/users/fetch/314159", [ok(f("fetch-one.json"))]),
    ]);
    let ref_ = instance(json!({ "machineId": 314159, "region": "india-noida-01" }));
    assert_fails(jarvislabs_adapter().destroy(&creds(), &ref_, &call_options(&busy.fetch)).await, "Machine is busy");
}

/// jarvislabs: an HTTP-200 error reply is an error, not a gone instance or an empty account
#[rt::test]
async fn an_http_200_error_reply_is_an_error() {
    let busy = r#"{"success":false,"message":"Something went wrong, please try again"}"#;
    let ref_ = instance(json!({ "machineId": 314159 }));
    let status = routed_fetch(vec![route("GET", "/users/fetch/314159", [ok(busy)])]);
    assert_fails(jarvislabs_adapter().status(&creds(), &ref_, &call_options(&status.fetch)).await, "Something went wrong");
    let not_found = routed_fetch(vec![route("GET", "/users/fetch/314159", [answer(404, r#"{"detail":"Not Found"}"#)])]);
    assert_eq!(jarvislabs_adapter().status(&creds(), &ref_, &call_options(&not_found.fetch)).await.unwrap().state.as_str(), "gone");
    let list = routed_fetch(vec![route("GET", "/users/fetch", [ok(busy)])]);
    assert_fails(jarvislabs_adapter().list_managed(&creds(), &call_options(&list.fetch)).await, "Something went wrong");
    // A destroy that cannot tell whether the instance is gone fails rather than calling it done.
    let unsure = routed_fetch(vec![
        route("POST", "/misc/destroy", [ok(f("destroy-error.json"))]),
        route("GET", "/users/fetch/314159", [ok(busy)]),
    ]);
    let ref_ = instance(json!({ "machineId": 314159, "region": "india-noida-01" }));
    jarvislabs_adapter().destroy(&creds(), &ref_, &call_options(&unsure.fetch)).await.unwrap_err();
}

/// jarvislabs: listManaged keeps orq- names with their region
#[rt::test]
async fn list_managed_keeps_orq_names() {
    let stub = routed_fetch(vec![route("GET", "/users/fetch", [ok(f("fetch-all.json"))])]);
    let managed = jarvislabs_adapter().list_managed(&creds(), &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(
        rows(&managed, |instance| json!([instance.ref_["machineId"], instance.ref_["region"], instance.box_id, instance.state])),
        json!([[314159, "india-noida-01", "box-0123abcd", "running"], [161803, "india-chennai-01", "box-99887766", "stopped"]])
    );
}

/// jarvislabs: multipart and startup script helpers; GET 429 is retried
#[rt::test]
async fn helpers_and_429_is_retried() {
    let part = multipart_script("echo hi", "x.sh");
    let boundary = part.content_type.split("boundary=").nth(1).unwrap();
    assert!(part.body.starts_with(&format!("--{boundary}\r\n")));
    assert!(part.body.ends_with(&format!("\r\n--{boundary}--\r\n")));
    assert!(jarvis_startup_script("echo hi").starts_with("#!/bin/bash\nf=$(mktemp)"));
    let stub = routed_fetch(vec![route("GET", "/users/balance", [throttled(r#"{"detail":"Too Many Requests"}"#), ok(f("balance.json"))])]);
    assert_eq!(jarvislabs_adapter().validate(&creds(), &call_options(&stub.fetch)).await.unwrap(), Ok(()));
    assert_eq!(stub.seen.borrow().len(), 2);
}
