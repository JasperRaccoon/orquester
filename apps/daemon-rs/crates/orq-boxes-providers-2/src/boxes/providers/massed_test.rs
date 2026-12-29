//! Port of apps/daemon/src/boxes/providers/massed.test.ts
//!
//! Massed Compute adapter against fixtures (fixtures/massed/) built from the OpenAPI spec at vm-docs.massedcompute.com
//! (plugin-redoc-0.yaml) and its documented examples and error strings; the 401 body is what the API returned to an unauthenticated
//! probe. No live account was used; ids and IPs are made up. Stubbed fetch only.
use super::super::gpu_testing::shorthand::{answer, assert_fails, credentials, instance, js, of_method, ok, route, rows, throttled, with};
use super::super::gpu_testing::{Route, call_options, fixture, routed_fetch, sample_create_request};
use super::massed_adapter;
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{ProviderCallOptions, ProviderCreateRequest, ProviderCredentials};
use orq_boxes_providers_1::boxes::providers::gpu_common::detached_start_command;
use orq_boxes_providers_1::boxes::providers::massed::{MassedGpu, massed_gpu, pick_massed_image};
use rt::Error;
use rt::abort::AbortController;
use rt::fetch::{fetch_fn, override_fetch};
use serde_json::json;

const UUID: &str = "8b52a46b-0f3c-4c1e-9a7e-6d13226908f7";
const VALIDATION: &str = "/api/v1/account/token/validation";

fn creds() -> ProviderCredentials {
    credentials([("apiKey", "mc_test")])
}
fn f(name: &str) -> String {
    fixture("massed", name)
}
fn inventory() -> Route {
    route("GET", "/api/v1/gpu-inventory", [ok(f("gpu-inventory.json"))])
}
fn images() -> Route {
    route("GET", "/api/v1/images", [ok(f("images.json"))])
}
fn key_created() -> Route {
    route("POST", "/api/v1/ssh-keys", [ok(f("ssh-key-created.json"))])
}
fn key_deleted() -> Route {
    route("DELETE", "/api/v1/ssh-keys/412", [ok(f("ssh-key-deleted.json"))])
}
fn request(size: &str, region: &str) -> ProviderCreateRequest {
    ProviderCreateRequest { size: size.into(), region: region.into(), ..sample_create_request(None) }
}

/// massed: validate posts the token check; 401 is ok:false
#[rt::test]
async fn validate_posts_the_token_check() {
    let good = routed_fetch(vec![route("POST", VALIDATION, [ok(f("token-valid.json"))])]);
    assert_eq!(massed_adapter().validate(&creds(), &call_options(&good.fetch)).await.unwrap(), Ok(()));
    assert_eq!(good.seen.borrow()[0].headers["authorization"], "Bearer mc_test");
    let bad = routed_fetch(vec![route("POST", VALIDATION, [answer(401, f("unauthorized.json"))])]);
    let message = massed_adapter().validate(&creds(), &call_options(&bad.fetch)).await.unwrap().unwrap_err();
    assert!(message.contains("Authentication not correct"), "{message}");
}

/// massed: offers list GPU products with capacity, their regions and the images
#[rt::test]
async fn offers_list_products_with_capacity() {
    let stub = routed_fetch(vec![inventory(), images()]);
    let offers = massed_adapter().offers(&creds(), BoxKind::LinuxGpu, &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");
    assert_eq!(
        rows(&offers.sizes, |size| json!([size.id, size.hourly_usd, size.regions])),
        json!([["gpu_1x_a6000", 0.57, ["any", "us-central-1"]], ["gpu_1x_l40", 0.99, ["any", "us-central-3", "us-central-1"]]])
    );
    let l40 = &offers.sizes[1];
    assert_eq!(js(&l40.gpu), json!({ "model": "L40", "count": 1, "vramGb": null }));
    assert_eq!((l40.vcpu, l40.disk_gb), (26.0, Some(625.0)));
    assert_eq!(rows(&offers.regions, |region| json!(region.id)), json!(["any", "us-central-1", "us-central-3"]));
    assert_eq!(rows(&offers.images, |image| json!(image.id)), json!(["3", "7", "9"]));
}

/// massed: create registers the box key, launches once with the start command, and prices from inventory
#[rt::test]
async fn create_registers_the_key_and_launches_once() {
    let launch = route("POST", "/api/v1/instance/launch", [answer(202, f("launch.json"))]);
    let stub = routed_fetch(vec![inventory(), images(), key_created(), launch]);
    let request = request("gpu_1x_l40", "any");
    let result = massed_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await.unwrap();
    let posts = of_method(&stub.seen.borrow(), "POST");
    assert_eq!(posts[0].body, json!({ "name": "orq-box-0123abcd", "publicKey": request.ssh_public_key }));
    assert_eq!(
        posts[1].body,
        json!({
            "imageId": 7,
            "productName": "gpu_1x_l40",
            "regionName": "any",
            "instanceName": "orq-box-0123abcd",
            "command": detached_start_command(&request.bootstrap.posix_script),
            "sshKeys": ["orq-box-0123abcd"]
        })
    );
    assert_eq!(posts.len(), 2);
    assert_eq!(js(&result), json!({ "ref": { "uuid": UUID, "sshKeyId": 412, "product": "gpu_1x_l40" }, "hourlyUsd": 0.99 }));
}

/// massed: a refused launch removes the key; the launch is never retried
#[rt::test]
async fn a_refused_launch_removes_the_key() {
    let launch = route("POST", "/api/v1/instance/launch", [answer(400, f("launch-no-availability.json"))]);
    let stub = routed_fetch(vec![inventory(), key_created(), launch, key_deleted()]);
    let refused = ProviderCreateRequest { image: Some("3".into()), ..request("gpu_1x_a6000", "us-central-1") };
    assert_fails(massed_adapter().create(&creds(), &refused, &call_options(&stub.fetch)).await, "No Availability");
    let seen = stub.seen.borrow();
    assert_eq!(seen.iter().filter(|call| call.url.ends_with("/instance/launch")).count(), 1);
    assert_eq!(of_method(&seen, "DELETE").len(), 1);
    assert!(!seen.iter().any(|call| call.url.ends_with("/images")), "an explicit image skips the image list");

    let unknown = routed_fetch(vec![inventory(), images()]);
    assert_fails(massed_adapter().create(&creds(), &request("gpu_8x_b200", "any"), &call_options(&unknown.fetch)).await, "unknown product");
}

/// massed: a launch that fails on Massed's side removes the key; one cut off by the daemon's stop keeps it
#[rt::test]
async fn a_launch_failing_on_their_side_removes_the_key() {
    let routes = |launch| vec![inventory(), key_created(), route("POST", "/api/v1/instance/launch", [launch]), key_deleted()];
    let request = ProviderCreateRequest { image: Some("3".into()), ..request("gpu_1x_a6000", "us-central-1") };
    for (launch, message) in [(answer(503, r#"{"message":"Service unavailable"}"#), "Service unavailable"), (ok("{}"), "carried no instance id")] {
        let stub = routed_fetch(routes(launch));
        assert_fails(massed_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await, message);
        assert_eq!(of_method(&stub.seen.borrow(), "DELETE").len(), 1);
    }

    let stop = AbortController::new();
    let stopped = routed_fetch(routes(ok("{}")));
    let (inner, stopping) = (stopped.fetch.clone(), stop.clone());
    let _fetch = override_fetch(fetch_fn(move |url, init| {
        if url.ends_with("/instance/launch") {
            stopping.abort_with(Error::new("the daemon stops"));
        }
        let answer = match init.signal.as_ref().unwrap().throw_if_aborted() {
            Ok(()) => Ok(inner(url, init)),
            Err(reason) => Err(reason),
        };
        async move { answer?.await }
    }));
    let options = ProviderCallOptions { signal: stop.signal() };
    assert_fails(massed_adapter().create(&creds(), &request, &options).await, "the daemon stops");
    assert!(of_method(&stopped.seen.borrow(), "DELETE").is_empty());
}

/// massed: status maps booted/booting/terminated and 404 → gone
#[rt::test]
async fn status_maps_booted_booting_and_terminated() {
    let ref_ = instance(json!({ "uuid": UUID }));
    let running = routed_fetch(vec![route("GET", format!("/api/v1/instance/{UUID}"), [ok(f("instance.json"))])]);
    assert_eq!(
        js(&massed_adapter().status(&creds(), &ref_, &call_options(&running.fetch)).await.unwrap()),
        json!({ "state": "running", "detail": "rented", "publicIp": "198.51.100.77", "hourlyUsd": 0.99 })
    );
    let gone = routed_fetch(vec![route("GET", "/api/v1/instance/", [answer(404, f("instance-not-found.json"))])]);
    assert_eq!(massed_adapter().status(&creds(), &ref_, &call_options(&gone.fetch)).await.unwrap().state.as_str(), "gone");
    let base = rt::json::parse(&f("instance.json")).unwrap()["runningInstance"].clone();
    for (status, booted, state) in [("rented", 0, "pending"), ("booting", 0, "pending"), ("stopped", 1, "stopped"), ("terminated", 0, "gone")] {
        let body = json!({ "runningInstance": with(&base, json!({ "status": status, "os_booted": booted })) });
        let stub = routed_fetch(vec![route("GET", "/api/v1/instance/", [ok(rt::json::stringify(&body))])]);
        let mapped = massed_adapter().status(&creds(), &ref_, &call_options(&stub.fetch)).await.unwrap();
        assert_eq!(mapped.state.as_str(), state, "{status}");
    }
}

/// massed: destroy terminates and deletes the key; repeated and reconciler destroys succeed
#[rt::test]
async fn destroy_terminates_and_deletes_the_key() {
    let terminate = |status: u16, body: String| route("POST", "/api/v1/instance/terminate", [answer(status, body)]);
    let with_key = instance(json!({ "uuid": UUID, "sshKeyId": 412 }));
    let first = routed_fetch(vec![terminate(202, f("terminate.json")), key_deleted()]);
    massed_adapter().destroy(&creds(), &with_key, &call_options(&first.fetch)).await.unwrap();
    assert_eq!(first.seen.borrow()[0].body, json!({ "instanceUuids": [UUID] }));

    let again = routed_fetch(vec![
        terminate(400, f("terminate-rejected.json")),
        route("GET", format!("/api/v1/instance/{UUID}"), [answer(404, f("instance-not-found.json"))]),
        route("DELETE", "/api/v1/ssh-keys/412", [answer(404, r#"{"message":"SSH key not found"}"#)]),
    ]);
    massed_adapter().destroy(&creds(), &with_key, &call_options(&again.fetch)).await.unwrap();

    let by_name = routed_fetch(vec![
        terminate(202, f("terminate.json")),
        route("GET", "/api/v1/ssh-keys", [ok(f("ssh-keys.json"))]),
        key_deleted(),
    ]);
    let ref_ = instance(json!({ "uuid": UUID, "keyName": "orq-box-0123abcd" }));
    massed_adapter().destroy(&creds(), &ref_, &call_options(&by_name.fetch)).await.unwrap();
    assert_eq!(of_method(&by_name.seen.borrow(), "DELETE").len(), 1);

    let live = routed_fetch(vec![
        terminate(403, r#"{"message":"Read only token"}"#.into()),
        route("GET", format!("/api/v1/instance/{UUID}"), [ok(f("instance.json"))]),
    ]);
    let ref_ = instance(json!({ "uuid": UUID }));
    assert_fails(massed_adapter().destroy(&creds(), &ref_, &call_options(&live.fetch)).await, "Read only token");
}

/// massed: listManaged keeps orq- names
#[rt::test]
async fn list_managed_keeps_orq_names() {
    let stub = routed_fetch(vec![route("GET", "/api/v1/instance", [ok(f("instances.json"))])]);
    let managed = massed_adapter().list_managed(&creds(), &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(
        rows(&managed, |instance| json!([instance.ref_["uuid"], instance.box_id, instance.state, instance.ref_["keyName"]])),
        json!([
            [UUID, "box-0123abcd", "running", "orq-box-0123abcd"],
            ["66666666-7777-4888-9999-000000000000", "box-99887766", "pending", "orq-box-99887766"]
        ])
    );
}

/// massed: helpers parse products and pick the newest Ubuntu; 429 is retried
#[rt::test]
async fn helpers_parse_products_and_429_is_retried() {
    let gpu = |model: &str, count: i64| Some(MassedGpu { model: model.into(), count });
    assert_eq!(massed_gpu("gpu_2x_h100_sxm5", Some("2x H100 SXM5")), gpu("H100 SXM5", 2));
    assert_eq!(massed_gpu("gpu_1x_l40", None), gpu("L40", 1));
    assert_eq!(massed_gpu("cpu_8x", Some("8 vCPU")), None);
    let images = rt::json::parse(&f("images.json")).unwrap();
    assert_eq!(pick_massed_image(images["images"].as_array().unwrap()), Some(7.0));
    let stub =
        routed_fetch(vec![route("POST", VALIDATION, [throttled(r#"{"message":"Too Many Requests"}"#), ok(f("token-valid.json"))])]);
    assert_eq!(massed_adapter().validate(&creds(), &call_options(&stub.fetch)).await.unwrap(), Ok(()));
    assert_eq!(stub.seen.borrow().len(), 2);
}
