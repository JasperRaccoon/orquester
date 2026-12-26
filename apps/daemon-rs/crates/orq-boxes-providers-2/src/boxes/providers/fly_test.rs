//! Port of apps/daemon/src/boxes/providers/fly.test.ts
//!
//! Expected USD examples are fixed to the captured catalog and bundled currency/licence assumptions.
use super::super::vm_providers::vm_test_support::{get, *};
use super::*;

fn app() -> String {
    format!("orq-{TEST_BOX_ID}")
}
fn token() -> ProviderCredentials {
    credentials(&[("token", "FlyV1 fm2_test-token")])
}
fn recorded(name: &str) -> Value {
    fixture("fly", name)
}
fn create_app() -> ReplayRoute {
    post(format!("{API}/apps"), recorded("create-app")).status(201)
}
fn machine_ref() -> ProviderInstanceRef {
    reference(json!({ "app": app(), "machineId": "1111111a2b3c4d", "region": "fra" }))
}

/// validate: ok with a working token, a message for a bad or missing one
#[rt::test]
async fn validate_tells_a_working_token() {
    let replay = replay_fetch(vec![
        get(format!("{API}/apps?org_slug=personal&limit=1"), recorded("apps-empty")),
        get(format!("{API}/apps?org_slug=my-team&limit=1"), recorded("error-unauthorized")).status(401),
    ]);
    let (adapter, options) = (fly_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&token(), &options).await.unwrap(), Ok(()));
    // A `FlyV1` token is sent as is.
    assert_eq!(replay.request(0).headers["authorization"], "FlyV1 fm2_test-token");

    let bad = refusal(adapter.validate(&credentials(&[("token", "wrong-token"), ("orgSlug", "my-team")]), &options).await);
    assert!(bad.contains("Authenticate: token validation error"), "{bad}");
    assert!(!bad.contains("wrong-token"), "{bad}");
    // Any other token is a bearer token.
    assert_eq!(replay.request(1).headers["authorization"], "Bearer wrong-token");

    let missing = refusal(adapter.validate(&credentials(&[("orgSlug", "personal")]), &options).await);
    assert_eq!(missing, "Fly.io: Access token is missing");
    assert_eq!(replay.requests.borrow().len(), 2);
}

/// offers: bundled preset prices per live region, regional groups, curated images
#[rt::test]
async fn offers_preset_prices_per_region() {
    let replay = replay_fetch(vec![get(format!("{API}/platform/regions"), recorded("regions"))]);
    let offers = fly_adapter().offers(&token(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "table");

    // The deprecated region is dropped; the live order is kept.
    assert_eq!(region_ids(&offers), ["ams", "fra", "iad", "ord", "sin", "xyz"]);
    assert_same(&offers.regions[2], json!({ "id": "iad", "label": "Ashburn, Virginia (US) (iad)", "country": "US" }));
    assert_eq!(offers.regions[5].country, None);

    // One offer per regional price: the cheapest group keeps the plain id.
    let shared: Vec<_> = offers.sizes.iter().filter(|size| size.id.starts_with("shared-cpu-2x-4gb")).collect();
    let shown: Vec<_> = shared.iter().map(|size| (&size.id, &size.regions)).collect();
    assert_same(
        shown,
        json!([
            ["shared-cpu-2x-4gb", ["iad"]],
            ["shared-cpu-2x-4gb@ams", ["ams"]],
            ["shared-cpu-2x-4gb@fra", ["fra"]],
            ["shared-cpu-2x-4gb@ord", ["ord"]],
            ["shared-cpu-2x-4gb@sin", ["sin"]],
            ["shared-cpu-2x-4gb@xyz", ["xyz"]]
        ]),
    );
    assert_eq!(shared[0].hourly_usd, Some(0.0353));
    assert_eq!(shared[2].hourly_usd, Some(0.0407));
    // A region the price table does not know has no price rather than a wrong one.
    assert_eq!(shared[5].hourly_usd, None);
    assert_eq!((shared[0].vcpu, shared[0].ram_gb, shared[0].disk_gb, &shared[0].gpu), (2.0, 4.0, Some(20.0), &None));

    // performance-1x includes its 2 GB: $33/30 days in Ashburn, as on the pricing page.
    let perf = offers.sizes.iter().find(|size| size.id == "performance-1x-2gb").unwrap().hourly_usd.unwrap();
    assert_eq!(perf, 0.0458);
    assert!((perf * 720.0 - 33.0).abs() < 0.05);

    // No sub-1 GB presets; cheapest first.
    assert!(!offers.sizes.iter().any(|size| size.ram_gb < 1.0));
    assert_cheapest_first(&offers);
    assert_eq!(image_ids(&offers), ["buildpack-deps:noble-scm", "buildpack-deps:noble", "buildpack-deps:jammy-scm", "buildpack-deps:bookworm-scm"]);
}

/// create: one app and one Machine named after the box, the script delivered as a file
#[rt::test]
async fn create_one_app_and_one_machine() {
    let app = app();
    let replay = replay_fetch(vec![create_app(), post(format!("{API}/apps/{app}/machines"), recorded("create-machine"))]);
    let request = test_create_request("shared-cpu-2x-4gb@fra", "fra");
    let team = credentials(&[("token", "FlyV1 fm2_test-token"), ("orgSlug", "my-team")]);
    let result = fly_adapter().create(&team, &request, &replay_options(&replay)).await.unwrap();

    assert_same(replay.request(0).body, json!({ "name": app, "app_name": app, "org_slug": "my-team", "idempotency_key": TEST_BOX_ID }));
    let machine = replay.request(1).body;
    assert_same(
        &machine,
        json!({
            "name": app,
            "region": "fra",
            "config": {
                "image": "buildpack-deps:noble-scm",
                "guest": { "cpu_kind": "shared", "cpus": 2, "memory_mb": 4096 },
                "init": { "exec": ["/bin/sh", "/orq/bootstrap.sh"] },
                "env": { "ORQ_BOOTSTRAP": "1" },
                "files": [{ "guest_path": "/orq/bootstrap.sh", "raw_value": rt::base64::encode(&request.bootstrap.posix_script), "mode": 448 }],
                "restart": { "policy": "on-failure" },
                "rootfs": { "persist": "restart", "size_gb": 20 },
                "auto_destroy": false,
                "metadata": { "orquester-box": TEST_BOX_ID }
            }
        }),
    );
    // The script is never in argv.
    assert!(!rt::json::stringify(&machine).contains("orq-bootstrap-posix"));
    assert_same(&result.ref_, json!({ "app": app, "machineId": "1111111a2b3c4d", "region": "fra" }));
    assert_eq!(result.hourly_usd, Some(0.0407));
}

/// create: a failed Machine create is not retried and removes the app
#[rt::test]
async fn a_failed_machine_create_removes_the_app() {
    let app = app();
    let replay = replay_fetch(vec![
        create_app(),
        post(format!("{API}/apps/{app}/machines"), recorded("error-capacity")).status(500).times(2.0),
        empty("DELETE", format!("{API}/apps/{app}?force=true"), 202),
    ]);
    let request = ProviderCreateRequest { image: Some("buildpack-deps:noble".into()), ..test_create_request("performance-2x-8gb", "iad") };
    let error = http_error(fly_adapter().create(&token(), &request, &replay_options(&replay)).await);
    assert_eq!(error.status, 500);
    assert!(error.message.starts_with("Fly.io: insufficient resources available"), "{}", error.message);
    assert_eq!(replay.count("POST"), 2);
    assert_eq!(replay.last().method, "DELETE");
    assert_eq!(replay.pending().len(), 1);
}

/// create: a failed app create is not retried; a taken name says so
#[rt::test]
async fn a_failed_app_create_is_not_retried() {
    let request = test_create_request("shared-cpu-1x-1gb", "iad");
    let url = format!("{API}/apps");
    let unavailable = replay_fetch(vec![post(&url, recorded("error-rate-limit")).status(503).times(2.0)]);
    assert_rejects(fly_adapter().create(&token(), &request, &replay_options(&unavailable)).await, "rate limit");
    assert_eq!(unavailable.requests.borrow().len(), 1);

    let taken = replay_fetch(vec![post(&url, recorded("error-name-taken")).status(422)]);
    let error = http_error(fly_adapter().create(&token(), &request, &replay_options(&taken)).await);
    assert_eq!(error.status, 422);
    assert!(error.message.contains(&format!("the app name {} is already taken on Fly.io", app())), "{}", error.message);
}

/// create: rejects unknown sizes and invalid app names before any call
#[rt::test]
async fn create_refuses_unknown_sizes_and_names_first() {
    let replay = replay_fetch(vec![]);
    let options = replay_options(&replay);
    let result = fly_adapter().create(&token(), &test_create_request("shared-cpu-1x-256mb", "iad"), &options).await;
    assert_rejects(result, "unknown size");
    let request = ProviderCreateRequest { name: "orq-ABC12345".into(), ..test_create_request("shared-cpu-1x-1gb", "iad") };
    assert_rejects(fly_adapter().create(&token(), &request, &options).await, "not a valid Fly app name");
    assert_eq!(replay.requests.borrow().len(), 0);
}

/// status: maps Machine states, 404 is gone, 429 is retried
#[rt::test]
async fn status_maps_states() {
    let started = recorded("machine-started");
    let url = format!("{API}/apps/{}/machines/1111111a2b3c4d", app());
    let reported = |state: &str| get(&url, with(&started, &["state"], state));
    let replay = replay_fetch(vec![
        get(&url, recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(&url, started.clone()),
        reported("starting"),
        reported("stopped"),
        reported("failed"),
        reported("something-new"),
        reported("destroyed"),
        get(&url, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options, token, ref_) = (fly_adapter(), replay_options(&replay), token(), machine_ref());
    let read = async || adapter.status(&token, &ref_, &options).await.unwrap();
    assert_same(read().await, status("running", json!(null), json!(null)));
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    let stopped = read().await;
    assert_eq!(stopped.state, ProviderInstanceState::Stopped);
    assert_eq!(stopped.detail.as_deref(), Some("Fly.io reports the Machine stopped"));
    assert_eq!(read().await.state, ProviderInstanceState::Error);
    // A state the adapter does not know is transient (pending), never a failure that destroys the box.
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    assert_eq!(read().await.state, ProviderInstanceState::Gone);
    assert_eq!(read().await.state, ProviderInstanceState::Gone);
    assert_eq!(replay.pending().len(), 0);
}

/// status: without a Machine id, the app's Machine; a deleted app is gone
#[rt::test]
async fn status_without_a_machine_id() {
    let url = format!("{API}/apps/{}/machines?summary=true", app());
    let replay = replay_fetch(vec![get(&url, recorded("machines-list")), get(&url, recorded("error-app-not-found")).status(404)]);
    let (adapter, options, ref_) = (fly_adapter(), replay_options(&replay), reference(json!({ "app": app() })));
    assert_eq!(adapter.status(&token(), &ref_, &options).await.unwrap().state, ProviderInstanceState::Running);
    assert_eq!(adapter.status(&token(), &ref_, &options).await.unwrap().state, ProviderInstanceState::Gone);
}

/// destroy: force-deletes the app and is idempotent
#[rt::test]
async fn destroy_is_idempotent() {
    let url = format!("{API}/apps/{}?force=true", app());
    let replay = replay_fetch(vec![empty("DELETE", &url, 202), route("DELETE", &url, recorded("error-app-not-found")).status(404)]);
    let (adapter, options) = (fly_adapter(), replay_options(&replay));
    adapter.destroy(&token(), &machine_ref(), &options).await.unwrap();
    adapter.destroy(&token(), &machine_ref(), &options).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    assert_rejects(adapter.destroy(&token(), &reference(json!({})), &options).await, "instance reference has no app");
}

/// listManaged: the org's orq- apps with their Machine
#[rt::test]
async fn list_managed_reads_only_orquester_apps() {
    let app = app();
    let machines = |app: &str, body: Value| get(format!("{API}/apps/{app}/machines?summary=true"), body);
    let replay = replay_fetch(vec![
        get(format!("{API}/apps?org_slug=personal"), recorded("apps-managed")),
        machines(&app, recorded("machines-list")),
        machines("orq-ffeeddccbbaa", json!([])),
        machines("my-website", json!([])).times(f64::INFINITY),
    ]);
    let managed = fly_adapter().list_managed(&token(), &replay_options(&replay)).await.unwrap();
    // my-website is not Orquester's and is never touched.
    assert!(!replay.requests.borrow().iter().any(|entry| entry.url.contains("my-website")));
    assert_same(
        managed,
        json!([
            {
                "ref": { "app": app, "machineId": "1111111a2b3c4d", "region": "fra" },
                "name": app,
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:00:37.000Z",
                "state": "running"
            },
            { "ref": { "app": "orq-ffeeddccbbaa" }, "name": "orq-ffeeddccbbaa", "boxId": "ffeeddccbbaa", "createdAt": null, "state": "pending" }
        ]),
    );
}
