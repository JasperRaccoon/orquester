//! Port of apps/daemon/src/boxes/providers/vastai.test.ts
//!
//! vast.ai adapter against fixtures (fixtures/vastai/) built from the shapes in vast.ai's OpenAPI spec
//! (docs.vast.ai/api-reference/openapi.yaml) and the official SDK/CLI (vast-ai/vast-cli, vastai/api/*.py) — no live account was used;
//! ids, IPs and keys are made up or redacted. Every request goes to a stubbed fetch.
use super::super::gpu_testing::shorthand::{answer, assert_fails, credentials, instance, js, of_method, ok, route, rows, with};
use super::super::gpu_testing::{Route, call_options, fixture, routed_fetch, sample_create_request};
use super::vastai_adapter;
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{BootstrapInput, BoxBootstrap, ProviderCreateRequest, ProviderCredentials};
use orq_boxes_providers_1::boxes::providers::http::ProviderHttpError;
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::build_bootstrap;
use serde_json::{Value, json};

fn creds() -> ProviderCredentials {
    credentials([("apiKey", "vast_test")])
}
fn f(name: &str) -> String {
    fixture("vastai", name)
}
fn search() -> Route {
    route("POST", "/api/v0/bundles/", [ok(f("bundles.json"))])
}
fn request(size: &str, region: &str) -> ProviderCreateRequest {
    ProviderCreateRequest { size: size.into(), region: region.into(), ..sample_create_request() }
}

/// vastai: validate reads the current user; a bad key is ok:false
#[rt::test]
async fn validate_reads_the_current_user() {
    let good = routed_fetch(vec![route("GET", "/api/v0/users/current/", [ok(f("users-current.json"))])]);
    assert_eq!(vastai_adapter().validate(&creds(), &call_options(&good.fetch)).await.unwrap(), Ok(()));
    assert_eq!(good.seen.borrow()[0].headers["authorization"], "Bearer vast_test");

    let bad = routed_fetch(vec![route("GET", "/api/v0/users/current/", [answer(401, f("unauthorized.json"))])]);
    let message = vastai_adapter().validate(&creds(), &call_options(&bad.fetch)).await.unwrap().unwrap_err();
    assert!(message.contains("Invalid user key"), "{message}");
}

/// vastai: offers search verified on-demand single-GPU offers and keep the best offer per GPU model and country
#[rt::test]
async fn offers_keep_the_best_offer_per_gpu_model_and_country() {
    let stub = routed_fetch(vec![search()]);
    let offers = vastai_adapter().offers(&creds(), BoxKind::LinuxGpu, &call_options(&stub.fetch)).await.unwrap();
    let body = stub.seen.borrow()[0].body.clone();
    assert_eq!(body["verified"], json!({ "eq": true }));
    assert_eq!(body["rentable"], json!({ "eq": true }));
    assert_eq!(body["reliability"], json!({ "gte": 0.98 }));
    assert_eq!(body["num_gpus"], json!({ "eq": 1 }));
    assert_eq!(body["type"], "on-demand");
    assert_eq!(body["allocated_storage"], 64);
    assert_eq!(body["order"], json!([["dph_total", "asc"]]));
    assert_eq!(body["cuda_max_good"], json!({ "gte": 12.8 }), "a listed price and country hold for every image, the default one too");

    assert_eq!(offers.price_source.as_str(), "live");
    assert_eq!(
        rows(&offers.sizes, |size| json!([size.id, size.hourly_usd])),
        json!([["RTX 3090", 0.169], ["RTX 4090", 0.299], ["RTX 4090@DE", 0.339], ["H100 SXM", 1.659]])
    );
    let rtx4090 = &offers.sizes[1];
    assert_eq!(js(&rtx4090.gpu), json!({ "model": "RTX 4090", "count": 1, "vramGb": 24 }));
    assert_eq!((rtx4090.vcpu, rtx4090.ram_gb), (12.0, 126.0));
    assert_eq!(rtx4090.regions, ["any", "US"]);
    let german = &offers.sizes[2];
    assert_eq!(german.regions, ["DE"]);
    assert_eq!((german.vcpu, german.ram_gb), (6.0, 63.0), "a country's entry shows that country's offer");
    assert!(german.label.contains("6 vCPU · 63 GB RAM"), "{}", german.label);
    assert_eq!(rows(&offers.regions, |region| json!(region.id)), json!(["any", "CA", "DE", "US"]));
    assert_eq!(offers.images[0].id, "vastai/base-image:cuda-12.8.1-auto");
    let none = vastai_adapter().offers(&creds(), BoxKind::Linux, &call_options(&stub.fetch)).await.unwrap();
    assert!(none.sizes.is_empty());
}

/// vastai: create rents the cheapest matching offer once, with label, onstart and env
#[rt::test]
async fn create_rents_the_cheapest_matching_offer_once() {
    let stub = routed_fetch(vec![search(), route("PUT", "/api/v0/asks/", [ok(f("rent-ok.json"))])]);
    let request = request("RTX 4090", "US");
    let result = vastai_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await.unwrap();
    let seen = stub.seen.borrow();
    assert_eq!(seen[0].body["gpu_name"], json!({ "eq": "RTX 4090" }));
    assert_eq!(seen[0].body["geolocation"], json!({ "in": ["US"] }));
    assert_eq!(seen[0].body["cuda_max_good"], json!({ "gte": 12.8 }));
    // The cheapest RTX 4090 offer the search returned.
    assert_eq!(rt::url::Url::parse(&seen[1].url).unwrap().pathname(), "/api/v0/asks/22001002/");
    let rent = &seen[1].body;
    assert_eq!(rent["client_id"], "me");
    assert_eq!(rent["label"], "orq-box-0123abcd");
    assert_eq!(rent["runtype"], "ssh");
    assert_eq!(rent["onstart"], request.bootstrap.posix_script);
    assert_eq!(rent["disk"], 64);
    assert_eq!(rent["image"], "vastai/base-image:cuda-12.8.1-auto");
    assert_eq!(rent["cancel_unavail"], true);
    // The bootstrap secrets stay out of the container's environment.
    assert_eq!(rent["env"], json!({ "ORQ_DAEMON_URL": request.bootstrap.env["ORQ_DAEMON_URL"], "ORQUESTER_BOX_ID": "box-0123abcd" }));
    assert_eq!(result.ref_, instance(json!({ "instanceId": 31002002, "offerId": 22001002, "gpuName": "RTX 4090" })));
    assert_eq!(result.hourly_usd, Some(0.299));
    assert!(!rt::json::stringify(&result).contains("instance_api_key"));
}

/// vastai: create moves to the next offer only when the offer is gone, and never retries a failed rent
#[rt::test]
async fn create_moves_on_only_when_the_offer_is_gone() {
    let taken = routed_fetch(vec![
        search(),
        route("PUT", "/api/v0/asks/22001002/", [answer(410, f("rent-no-such-ask.json"))]),
        route("PUT", "/api/v0/asks/22001003/", [ok(f("rent-ok.json"))]),
    ]);
    let request_any = request("RTX 4090", "any");
    let result = vastai_adapter().create(&creds(), &request_any, &call_options(&taken.fetch)).await.unwrap();
    assert_eq!(result.ref_["offerId"], 22001003);
    assert_eq!(taken.seen.borrow()[0].body.get("geolocation"), None);

    let server_error = answer(500, r#"{"success":false,"error":"server_error","msg":"try later"}"#);
    let failing = routed_fetch(vec![search(), route("PUT", "/api/v0/asks/", [server_error])]);
    assert_fails(vastai_adapter().create(&creds(), &request_any, &call_options(&failing.fetch)).await, "try later");
    assert_eq!(of_method(&failing.seen.borrow(), "PUT").len(), 1);

    let too_small = ok(r#"{"success":false,"error":"invalid_args","msg":"disk too small"}"#);
    let refused = routed_fetch(vec![search(), route("PUT", "/api/v0/asks/", [too_small])]);
    let error = vastai_adapter().create(&creds(), &request_any, &call_options(&refused.fetch)).await.unwrap_err();
    assert!(error.downcast_ref::<ProviderHttpError>().is_some() && error.message().contains("disk too small"), "{error}");

    let none = routed_fetch(vec![route("POST", "/api/v0/bundles/", [ok(r#"{"offers":[]}"#)])]);
    assert_fails(vastai_adapter().create(&creds(), &request("B200@IS", "IS"), &call_options(&none.fetch)).await, "no rentable B200 offer in IS");
}

/// vastai: onstart is the staged first stage of a real bootstrap, with Tailscale, and fits
#[rt::test]
async fn onstart_is_the_staged_first_stage_of_a_real_bootstrap() {
    let stub = routed_fetch(vec![search(), route("PUT", "/api/v0/asks/", [ok(f("rent-ok.json"))])]);
    let token = format!("box-0123abcd.{}", "A".repeat(43));
    let tailscale_key = format!("tskey-auth-kTEST1CNTRL-{}", "x".repeat(40));
    let bootstrap = build_bootstrap(&BootstrapInput {
        box_id: "box-0123abcd".into(),
        daemon_url: "https://orq-host.tail1234.ts.net:8443".into(),
        bootstrap_token: token.clone(),
        tailscale_auth_key: Some(tailscale_key.clone()),
        container: true,
        ..Default::default()
    })
    .unwrap();
    let staged = ProviderCreateRequest { bootstrap: bootstrap.clone(), ..request("RTX 4090", "any") };
    vastai_adapter().create(&creds(), &staged, &call_options(&stub.fetch)).await.unwrap();
    let mut rent = stub.seen.borrow()[1].body.clone();
    let onstart = rt::json::delete(rent.as_object_mut().unwrap(), "onstart").unwrap();
    assert_eq!(onstart.as_str(), Some(bootstrap.staged_posix_script.as_deref().unwrap()));
    assert!(onstart.as_str().unwrap().contains("/api/boxes/bootstrap/container"));
    assert_eq!(
        rent["env"],
        json!({
            "ORQ_DAEMON_URL": "https://orq-host.tail1234.ts.net:8443",
            "ORQ_BOX_ID": "box-0123abcd",
            "ORQUESTER_BOX_ID": "box-0123abcd"
        })
    );
    let rest = rt::json::stringify(&rent);
    assert!(!rest.contains(&token) && !rest.contains(&tailscale_key), "secrets only in onstart");
}

/// vastai: create refuses an onstart script over 4048 characters before renting
#[rt::test]
async fn create_refuses_a_too_long_onstart_script() {
    let stub = routed_fetch(vec![]);
    let base = request("RTX 4090", "any");
    let long = BoxBootstrap { posix_script: "#".repeat(4049), ..base.bootstrap.clone() };
    let long_staged = BoxBootstrap { staged_posix_script: Some("#".repeat(4049)), ..base.bootstrap.clone() };
    for bootstrap in [long, long_staged] {
        let request = ProviderCreateRequest { bootstrap, ..base.clone() };
        assert_fails(vastai_adapter().create(&creds(), &request, &call_options(&stub.fetch)).await, "at most 4048");
    }
    assert!(stub.seen.borrow().is_empty());
}

/// vastai: status maps the instance, and {instances:null} means gone
#[rt::test]
async fn status_maps_the_instance() {
    let running = routed_fetch(vec![route("GET", "/api/v0/instances/31002002/?owner=me", [ok(f("instance-show-running.json"))])]);
    assert_eq!(
        js(&vastai_adapter().status(&creds(), &instance(json!({ "instanceId": 31002002 })), &call_options(&running.fetch)).await.unwrap()),
        json!({
            "state": "running",
            "detail": "success, running vastai/base-image_cuda-12.8.1-auto/ssh",
            "publicIp": "203.0.113.42",
            "hourlyUsd": 0.299
        })
    );

    let ref_ = instance(json!({ "instanceId": 1 }));
    let gone = routed_fetch(vec![route("GET", "/api/v0/instances/", [ok(f("instance-show-null.json"))])]);
    assert_eq!(vastai_adapter().status(&creds(), &ref_, &call_options(&gone.fetch)).await.unwrap().state.as_str(), "gone");

    let base: Value = rt::json::parse(&f("instance-show-running.json")).unwrap()["instances"].clone();
    for (actual, intended, state) in [
        (None, "running", "pending"),
        (Some("loading"), "running", "pending"),
        (Some("exited"), "running", "error"),
        (Some("exited"), "stopped", "stopped"),
        // The host lost touch with vast.ai for a while: transient, never a failure that destroys the box.
        (Some("offline"), "running", "pending"),
        (Some("unknown"), "running", "pending"),
        (Some("stopped"), "stopped", "stopped"),
    ] {
        let body = json!({ "instances": with(&base, json!({ "actual_status": actual, "intended_status": intended })) });
        let stub = routed_fetch(vec![route("GET", "/api/v0/instances/", [ok(rt::json::stringify(&body))])]);
        let status = vastai_adapter().status(&creds(), &ref_, &call_options(&stub.fetch)).await.unwrap();
        assert_eq!(status.state.as_str(), state, "{actual:?}/{intended}");
    }
}

/// vastai: destroy is idempotent (200, 404, and success:false for a gone instance)
#[rt::test]
async fn destroy_is_idempotent() {
    let ref_ = instance(json!({ "instanceId": 31002002 }));
    let done = routed_fetch(vec![route("DELETE", "/api/v0/instances/31002002/", [ok(f("destroy-ok.json"))])]);
    vastai_adapter().destroy(&creds(), &ref_, &call_options(&done.fetch)).await.unwrap();
    assert_eq!(done.seen.borrow()[0].body, json!({}));

    let missing = routed_fetch(vec![route("DELETE", "/api/v0/instances/", [answer(404, f("destroy-not-found.json"))])]);
    vastai_adapter().destroy(&creds(), &ref_, &call_options(&missing.fetch)).await.unwrap();

    let soft_gone = routed_fetch(vec![
        route("DELETE", "/api/v0/instances/", [ok(f("destroy-not-found.json"))]),
        route("GET", "/api/v0/instances/", [ok(f("instance-show-null.json"))]),
    ]);
    vastai_adapter().destroy(&creds(), &ref_, &call_options(&soft_gone.fetch)).await.unwrap();

    let refused = routed_fetch(vec![
        route("DELETE", "/api/v0/instances/", [ok(r#"{"success":false,"msg":"instance is locked"}"#)]),
        route("GET", "/api/v0/instances/", [ok(f("instance-show-running.json"))]),
    ]);
    assert_fails(vastai_adapter().destroy(&creds(), &ref_, &call_options(&refused.fetch)).await, "instance is locked");
}

/// vastai: listManaged pages through v1 instances and keeps orq- labels
#[rt::test]
async fn list_managed_pages_and_keeps_orq_labels() {
    let stub = routed_fetch(vec![
        route("GET", "/api/v1/instances/?limit=25&after_token=tok-2", [ok(f("instances-page2.json"))]),
        route("GET", "/api/v1/instances/?limit=25", [ok(f("instances-page1.json"))]),
    ]);
    let managed = vastai_adapter().list_managed(&creds(), &call_options(&stub.fetch)).await.unwrap();
    assert_eq!(stub.seen.borrow().len(), 2);
    assert_eq!(
        rows(&managed, |instance| json!([instance.name, instance.box_id, instance.state, instance.ref_["instanceId"]])),
        json!([["orq-box-0123abcd", "box-0123abcd", "pending", 31002002], ["orq-box-99887766", "box-99887766", "error", 31002004]])
    );
    assert_eq!(managed[0].created_at, Some(rt::date::iso(1760914666123)));
}
