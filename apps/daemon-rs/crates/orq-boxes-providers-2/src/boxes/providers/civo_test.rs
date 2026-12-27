//! Port of apps/daemon/src/boxes/providers/civo.test.ts
//!
//! Expected USD examples are fixed to the captured catalog and bundled currency/licence assumptions.
use super::vm_test_support::*;
use orq_boxes_1::boxes::contracts::ProviderCredentials;
use orq_boxes_providers_1::boxes::providers::civo::civo_adapter;

const API: &str = "https://api.civo.com/v2";
const INSTANCE_ID: &str = "77777777-7777-4777-8777-000000000001";

fn api_key() -> ProviderCredentials {
    credentials(&[("apiKey", "civo-test-key")])
}
fn recorded(name: &str) -> Value {
    fixture("civo", name)
}
fn instance_url() -> String {
    format!("{API}/instances/{INSTANCE_ID}?region=LON1")
}
fn create_routes(create_status: u16, create_body: Value) -> Vec<ReplayRoute> {
    vec![
        get(format!("{API}/disk_images?region=LON1"), recorded("disk-images")),
        get(format!("{API}/networks?region=LON1"), recorded("networks")),
        get(format!("{API}/sizes"), recorded("sizes")),
        post(format!("{API}/instances"), create_body).status(create_status).times(2.0),
    ]
}
fn created() -> Vec<ReplayRoute> {
    create_routes(200, recorded("instance-created"))
}

/// validate: ok with a working key, Civo's reason for a bad or missing one
#[rt::test]
async fn validate_tells_a_working_key() {
    let url = format!("{API}/instances?page=1&per_page=1");
    let replay = replay_fetch(vec![get(&url, recorded("instances-empty")), get(&url, recorded("error-unauthorized")).status(401)]);
    let (adapter, options) = (civo_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&api_key(), &options).await.unwrap(), Ok(()));
    assert_eq!(replay.request(0).headers["authorization"], "Bearer civo-test-key");
    let bad = refusal(adapter.validate(&credentials(&[("apiKey", "nope")]), &options).await);
    assert_eq!(bad, "Civo: Authentication failed, please check your API key (check the key and its permissions)");
    assert_eq!(refusal(adapter.validate(&credentials(&[]), &options).await), "Civo: API key is missing");
    assert_eq!(replay.requests.borrow().len(), 2);
}

/// offers: instance sizes with table prices, open regions, Ubuntu 24.04 first
#[rt::test]
async fn offers_table_prices_in_open_regions() {
    let replay = replay_fetch(vec![
        get(format!("{API}/regions"), recorded("regions")),
        get(format!("{API}/sizes"), recorded("sizes")),
        // Image names are read from the account's default region.
        get(format!("{API}/disk_images?region=FRA1"), recorded("disk-images")),
    ]);
    let options = replay_options(&replay);
    let offers = civo_adapter().offers(&api_key(), BoxKind::Linux, &options).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "table");
    // No Kubernetes, database, GPU or non-selectable sizes; an unknown family has no price.
    let shown: Vec<_> = offers.sizes.iter().map(|size| (size.id.as_str(), size.hourly_usd)).collect();
    assert_eq!(
        shown,
        [
            ("g3.xsmall", Some(0.0074)),
            ("g3.small", Some(0.0149)),
            ("g3.medium", Some(0.0298)),
            ("g3.large", Some(0.0595)),
            ("g4m.small", Some(0.1071)),
            ("g4c.small", Some(0.1905)),
            ("g4z.huge", None)
        ]
    );
    assert_same(
        &offers.sizes[1],
        json!({
            "id": "g3.small",
            "label": "g3.small — Small, 1 vCPU, 2 GB",
            "vcpu": 1,
            "ramGb": 2,
            "diskGb": 25,
            "gpu": null,
            "hourlyUsd": 0.0149,
            "regions": []
        }),
    );
    // NYC1 is out of capacity, MUM1 sells no compute.
    assert_same(
        &offers.regions,
        json!([
            { "id": "LON1", "label": "London 1 (LON1)", "country": "GB" },
            { "id": "FRA1", "label": "Frankfurt 1 (FRA1)", "country": "DE" },
            { "id": "PHX1", "label": "Phoenix 1 (PHX1)", "country": "US" }
        ]),
    );
    // Available Ubuntu and Debian only.
    assert_same(
        &offers.images,
        json!([
            { "id": "ubuntu-noble", "label": "Ubuntu 24.04 LTS" },
            { "id": "ubuntu-jammy", "label": "Ubuntu 22.04 LTS" },
            { "id": "debian-12", "label": "Debian 12" }
        ]),
    );
    assert_rejects(civo_adapter().offers(&api_key(), BoxKind::LinuxGpu, &options).await, "does not rent linux-gpu");
}

/// create: resolves image and network in the region, one POST with hostname, tags and the shell script
#[rt::test]
async fn create_resolves_image_and_network() {
    let replay = replay_fetch(created());
    let request = test_create_request("g3.small", "LON1");
    let result = civo_adapter().create(&api_key(), &request, &replay_options(&replay)).await.unwrap();
    assert_same(
        replay.posted(),
        json!({
            "hostname": format!("orq-{TEST_BOX_ID}"),
            "size": "g3.small",
            "region": "LON1",
            "count": 1,
            "template_id": "11111111-1111-4111-8111-000000000001",
            "network_id": "22222222-2222-4222-8222-000000000001",
            "public_ip": "create",
            "initial_user": "civo",
            // Civo runs `script` as a root shell script at the end of cloud-init.
            "script": request.bootstrap.posix_script,
            "tags": format!("orquester-box orquester-box={TEST_BOX_ID}")
        }),
    );
    assert_same(&result, json!({ "ref": { "instanceId": INSTANCE_ID, "region": "LON1" }, "hourlyUsd": 0.0149 }));
    assert!(!rt::json::stringify(&result).contains("redacted-password"));
}

/// create: a chosen image is looked up by name; an unknown one fails before anything is created
#[rt::test]
async fn create_looks_the_image_up_by_name() {
    let request = |image: &str| ProviderCreateRequest { image: Some(image.into()), ..test_create_request("g3.small", "LON1") };
    let replay = replay_fetch(created());
    civo_adapter().create(&api_key(), &request("debian-12"), &replay_options(&replay)).await.unwrap();
    assert_eq!(replay.posted()["template_id"], "11111111-1111-4111-8111-000000000003");

    let missing = replay_fetch(created());
    let result = civo_adapter().create(&api_key(), &request("ubuntu-focal"), &replay_options(&missing)).await;
    assert_rejects(result, "Civo: no disk image ubuntu-focal in LON1");
    assert_eq!(missing.count("POST"), 0);
}

/// create: a failed create is never retried and surfaces Civo's reason
#[rt::test]
async fn a_failed_create_is_not_retried() {
    let replay = replay_fetch(create_routes(500, recorded("error-server")));
    let error = http_error(civo_adapter().create(&api_key(), &test_create_request("g3.small", "LON1"), &replay_options(&replay)).await);
    assert_eq!((error.status, error.message.as_str()), (500, "Civo: An unexpected error occurred, please try again later"));
    assert_eq!(replay.count("POST"), 1);
}

/// status: maps instance states, not found is gone, 429 is retried
#[rt::test]
async fn status_maps_states() {
    let (url, active) = (instance_url(), recorded("instance-active"));
    let reported = |state: &str| get(&url, with(&active, &["status"], state));
    let replay = replay_fetch(vec![
        get(&url, recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(&url, active.clone()),
        get(&url, recorded("instance-created")),
        reported("SHUTOFF"),
        reported("FAILED"),
        reported("SOMETHING_NEW"),
        get(&url, recorded("error-not-found")).status(404),
        // Civo's not-found code counts as gone whatever the status.
        get(&url, recorded("error-not-found")).status(400),
    ]);
    let (adapter, options, api_key) = (civo_adapter(), replay_options(&replay), api_key());
    let ref_ = reference(json!({ "instanceId": INSTANCE_ID, "region": "LON1" }));
    let read = async || adapter.status(&api_key, &ref_, &options).await.unwrap();
    assert_same(read().await, status("running", json!(null), json!("203.0.113.10")));
    assert_same(read().await, status("pending", json!("Civo reports the instance BUILDING"), json!(null)));
    assert_eq!(read().await.state, ProviderInstanceState::Stopped);
    assert_eq!(read().await.state, ProviderInstanceState::Error);
    // A state the adapter does not know is transient (pending), never a failure that destroys the box.
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    let gone = status("gone", json!("The instance no longer exists in Civo"), json!(null));
    assert_same(read().await, gone.clone());
    assert_same(read().await, gone);
    assert_eq!(replay.pending().len(), 0);
    let without_region = reference(json!({ "instanceId": INSTANCE_ID }));
    assert_rejects(adapter.status(&api_key, &without_region, &options).await, "instance reference has no region");
}

/// destroy: deletes the instance in its region and is idempotent
#[rt::test]
async fn destroy_is_idempotent() {
    let delete = |name: &str, status: u16| route("DELETE", instance_url(), recorded(name)).status(status);
    let replay = replay_fetch(vec![
        delete("delete-instance", 200),
        delete("error-not-found", 404),
        delete("error-not-found", 400),
        delete("error-unauthorized", 403),
    ]);
    let (adapter, options) = (civo_adapter(), replay_options(&replay));
    let ref_ = reference(json!({ "instanceId": INSTANCE_ID, "region": "LON1" }));
    for _ in 0..3 {
        adapter.destroy(&api_key(), &ref_, &options).await.unwrap();
    }
    let error = http_error(adapter.destroy(&api_key(), &ref_, &options).await);
    assert!(error.message.starts_with("Civo: Authentication failed"), "{}", error.message);
    assert_eq!(replay.pending().len(), 0);
}

/// listManaged: every compute region, pages followed, marked instances only
#[rt::test]
async fn list_managed_walks_every_region() {
    let lon1 = recorded("instances-lon1")["items"].as_array().unwrap().clone();
    let page = |number: i64, items: &[Value]| {
        get(
            format!("{API}/instances?region=LON1&page={number}&per_page=100"),
            json!({ "page": number, "per_page": 100, "pages": 2, "items": items }),
        )
    };
    let region = |region: &str, name: &str| get(format!("{API}/instances?region={region}&page=1&per_page=100"), recorded(name));
    let replay = replay_fetch(vec![
        get(format!("{API}/regions"), recorded("regions")),
        page(1, &lon1[..1]),
        page(2, &lon1[1..]),
        region("FRA1", "instances-empty"),
        // Out of capacity for new instances, still listed.
        region("NYC1", "instances-nyc1"),
        region("PHX1", "instances-empty"),
    ]);
    let managed = civo_adapter().list_managed(&api_key(), &replay_options(&replay)).await.unwrap();
    assert_same(
        managed,
        json!([
            {
                "ref": { "instanceId": INSTANCE_ID, "region": "LON1" },
                "name": format!("orq-{TEST_BOX_ID}"),
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:00:37.000Z",
                "state": "running"
            },
            {
                "ref": { "instanceId": "77777777-7777-4777-8777-000000000002", "region": "NYC1" },
                "name": "orq-ffeeddccbbaa",
                "boxId": "ffeeddccbbaa",
                "createdAt": "2026-10-19T21:12:00.000Z",
                "state": "pending"
            }
        ]),
    );
    assert_eq!(replay.pending().len(), 0);
}
