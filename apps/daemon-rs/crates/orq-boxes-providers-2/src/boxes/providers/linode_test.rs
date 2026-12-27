//! Port of apps/daemon/src/boxes/providers/linode.test.ts
use super::vm_test_support::*;
use orq_boxes_1::boxes::contracts::ProviderCredentials;
use orq_boxes_providers_1::boxes::providers::linode::linode_adapter;

const API: &str = "https://api.linode.com/v4";
const INSTANCE_URL: &str = "https://api.linode.com/v4/linode/instances/600000001";

fn token() -> ProviderCredentials {
    credentials(&[("token", "linode-test-token")])
}
fn recorded(name: &str) -> Value {
    fixture("linode", name)
}
fn read_routes() -> Vec<ReplayRoute> {
    vec![
        get(format!("{API}/linode/types?page=1&page_size=500"), recorded("types")),
        get(format!("{API}/regions?page=1&page_size=500"), recorded("regions")),
        get(format!("{API}/regions/availability?page=1&page_size=500"), recorded("availability")),
    ]
}
fn nanode() -> ReplayRoute {
    get(format!("{API}/linode/types/g6-nanode-1"), recorded("type-nanode"))
}

/// validate: ok with a working token, Linode's reason for a bad or missing one
#[rt::test]
async fn validate_tells_a_working_token() {
    let url = format!("{API}/linode/instances?page=1&page_size=25");
    let replay = replay_fetch(vec![get(&url, recorded("instances-empty")), get(&url, recorded("error-unauthorized")).status(401)]);
    let (adapter, options) = (linode_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&token(), &options).await.unwrap(), Ok(()));
    assert_eq!(replay.request(0).headers["authorization"], "Bearer linode-test-token");
    let bad = refusal(adapter.validate(&credentials(&[("token", "wrong-token")]), &options).await);
    assert_eq!(bad, "Linode: Invalid Token (check the key and its permissions)");
    assert_eq!(refusal(adapter.validate(&credentials(&[("token", "")]), &options).await), "Linode: API token is missing");
    assert_eq!(replay.requests.borrow().len(), 2);
}

/// offers linux: live prices per regional price, Metadata core regions only, no GPU or accelerated plans
#[rt::test]
async fn offers_linux_per_regional_price() {
    let replay = replay_fetch(read_routes());
    let offers = linode_adapter().offers(&token(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");
    let shown: Vec<_> = offers.sizes.iter().map(|size| (&size.id, size.hourly_usd, &size.regions)).collect();
    assert_same(
        shown,
        json!([
            ["g6-nanode-1", 0.0075, ["us-east", "us-ord", "eu-central"]],
            ["g6-nanode-1@id-cgk", 0.009, ["id-cgk"]],
            ["g6-nanode-1@br-gru", 0.0105, ["br-gru"]],
            ["g6-standard-2", 0.036, ["us-east", "us-ord", "eu-central"]],
            ["g6-standard-2@id-cgk", 0.043, ["id-cgk"]],
            ["g6-standard-2@br-gru", 0.05, ["br-gru"]],
            ["g6-dedicated-2", 0.054, ["us-east", "us-ord", "eu-central", "id-cgk", "br-gru"]],
            // Premium plans only where the region has "Premium Plans" (Paris is in an outage).
            ["g7-premium-2", 0.0645, ["us-east", "us-ord"]]
        ]),
    );
    let mut nanode = offers.sizes[0].clone();
    nanode.regions.clear();
    assert_same(
        nanode,
        json!({
            "id": "g6-nanode-1", "label": "Nanode 1GB — 1 vCPU, 1 GB", "vcpu": 1, "ramGb": 1, "diskGb": 25, "gpu": null, "hourlyUsd": 0.0075, "regions": []
        }),
    );
    // No Singapore (no Metadata service), no distributed edge site, no region in an outage.
    assert_eq!(region_ids(&offers), ["us-east", "us-ord", "eu-central", "id-cgk", "br-gru"]);
    assert_same(&offers.regions[2], json!({ "id": "eu-central", "label": "Frankfurt, DE (eu-central)", "country": "DE" }));
    assert_eq!(image_ids(&offers), ["linode/ubuntu24.04", "linode/ubuntu22.04", "linode/debian12"]);
}

/// offers linux-gpu: GPU plans in GPU regions, sold-out regions dropped
#[rt::test]
async fn offers_linux_gpu_in_gpu_regions() {
    let replay = replay_fetch(read_routes());
    let options = replay_options(&replay);
    let offers = linode_adapter().offers(&token(), BoxKind::LinuxGpu, &options).await.unwrap();
    let shown: Vec<_> = offers.sizes.iter().map(|size| (&size.id, size.hourly_usd, &size.regions, &size.gpu)).collect();
    assert_same(
        shown,
        json!([
            ["g2-gpu-rtx4000a1-s", 0.52, ["us-east", "eu-central"], { "model": "NVIDIA RTX 4000 Ada", "count": 1, "vramGb": 20 }],
            ["g1-gpu-rtx6000-1", 1.5, ["us-east", "us-ord", "eu-central"], { "model": "NVIDIA Quadro RTX 6000", "count": 1, "vramGb": 24 }]
        ]),
    );
    assert_eq!(offers.sizes[1].disk_gb, Some(640.0));
    assert_eq!(region_ids(&offers), ["us-east", "us-ord", "eu-central"]);
    assert_rejects(linode_adapter().offers(&token(), BoxKind::Windows, &options).await, "does not rent windows");
}

/// create: one POST with label, tags, base64 cloud-init, the box key and a throwaway root password
#[rt::test]
async fn create_posts_once_with_a_throwaway_password() {
    let routes = || vec![nanode(), post(format!("{API}/linode/instances"), recorded("instance-created"))];
    let replay = replay_fetch(routes());
    let request = test_create_request("g6-nanode-1@id-cgk", "id-cgk");
    let result = linode_adapter().create(&token(), &request, &replay_options(&replay)).await.unwrap();
    let body = replay.posted();
    let root_pass = body["root_pass"].as_str().unwrap().to_owned();
    assert!((32..=128).contains(&root_pass.len()));
    assert_same(
        body,
        json!({
            "label": format!("orq-{TEST_BOX_ID}"),
            "type": "g6-nanode-1",
            "region": "id-cgk",
            "image": "linode/ubuntu24.04",
            "root_pass": root_pass,
            "authorized_keys": [request.ssh_public_key],
            "tags": ["orquester-box", format!("orquester-box={TEST_BOX_ID}")],
            "metadata": { "user_data": rt::base64::encode(&request.bootstrap.cloud_init) },
            "booted": true,
            "backups_enabled": false
        }),
    );
    // The regional price, and the password is never handed back.
    assert_same(&result, json!({ "ref": { "linodeId": 600000001, "region": "id-cgk" }, "hourlyUsd": 0.009 }));
    assert!(!rt::json::stringify(&result).contains(&root_pass));

    // Each box gets a fresh password.
    let again = replay_fetch(routes());
    linode_adapter().create(&token(), &request, &replay_options(&again)).await.unwrap();
    assert_ne!(again.request(1).body["root_pass"], root_pass.as_str());
}

/// create: a failed create is never retried and surfaces Linode's reasons
#[rt::test]
async fn a_failed_create_is_not_retried() {
    let url = format!("{API}/linode/instances");
    let replay = replay_fetch(vec![nanode(), post(&url, recorded("error-server")).status(500).times(2.0)]);
    let error = http_error(linode_adapter().create(&token(), &test_create_request("g6-nanode-1", "us-east"), &replay_options(&replay)).await);
    assert_eq!((error.status, error.message.as_str()), (500, "Linode: Linode busy."));
    assert_eq!(replay.count("POST"), 1);

    let invalid = replay_fetch(vec![
        get(format!("{API}/linode/types/g6-nanode-1"), recorded("error-not-found")).status(404),
        post(&url, recorded("error-validation")).status(400),
    ]);
    let error = http_error(linode_adapter().create(&token(), &test_create_request("g6-nanode-1", "ap-south"), &replay_options(&invalid)).await);
    assert_eq!(error.message, "Linode: region: Region does not support Metadata.");
}

/// status: maps instance states, 404 is gone, 429 is retried
#[rt::test]
async fn status_maps_states() {
    let running = recorded("instance-running");
    let replay = replay_fetch(vec![
        get(INSTANCE_URL, recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(INSTANCE_URL, running.clone()),
        get(INSTANCE_URL, recorded("instance-created")),
        get(INSTANCE_URL, with(&running, &["status"], "shutting_down")),
        get(INSTANCE_URL, with(&running, &["status"], "billing_suspension")),
        get(INSTANCE_URL, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options, token) = (linode_adapter(), replay_options(&replay), token());
    let ref_ = reference(json!({ "linodeId": 600000001, "region": "us-east" }));
    let read = async || adapter.status(&token, &ref_, &options).await.unwrap();
    // The private 192.168/16 address is skipped.
    assert_same(read().await, status("running", json!(null), json!("203.0.113.10")));
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    let stopping = read().await;
    assert_eq!(stopping.state, ProviderInstanceState::Stopped);
    assert_eq!(stopping.detail.as_deref(), Some("Linode reports the instance shutting down"));
    // A state the adapter does not know is transient (pending), never a failure that destroys the box.
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    assert_same(read().await, status("gone", json!("The instance no longer exists in Akamai Cloud"), json!(null)));
    assert_eq!(replay.pending().len(), 0);
}

/// destroy: deletes the instance and is idempotent
#[rt::test]
async fn destroy_is_idempotent() {
    let replay = replay_fetch(vec![
        route("DELETE", INSTANCE_URL, json!({})),
        route("DELETE", INSTANCE_URL, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options) = (linode_adapter(), replay_options(&replay));
    let ref_ = reference(json!({ "linodeId": 600000001, "region": "us-east" }));
    adapter.destroy(&token(), &ref_, &options).await.unwrap();
    adapter.destroy(&token(), &ref_, &options).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    assert_rejects(adapter.destroy(&token(), &reference(json!({})), &options).await, "instance reference has no linodeId");
}

/// listManaged: X-Filter on the tag, pages followed, only marked instances
#[rt::test]
async fn list_managed_filters_by_tag() {
    let managed = recorded("instances-managed")["data"].as_array().unwrap().clone();
    let page = |number: i64, data: &[Value]| {
        get(
            format!("{API}/linode/instances?page={number}&page_size=500"),
            json!({ "data": data, "page": number, "pages": 2, "results": 3 }),
        )
    };
    let replay = replay_fetch(vec![page(1, &managed[..2]), page(2, &managed[2..])]);
    let result = linode_adapter().list_managed(&token(), &replay_options(&replay)).await.unwrap();
    assert_eq!(replay.request(0).headers["x-filter"], r#"{"tags":"orquester-box"}"#);
    assert_same(
        result,
        json!([
            {
                "ref": { "linodeId": 600000001, "region": "us-east" },
                "name": format!("orq-{TEST_BOX_ID}"),
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:00:37.000Z",
                "state": "running"
            },
            {
                "ref": { "linodeId": 600000002, "region": "eu-central" },
                "name": "orq-ffeeddccbbaa",
                "boxId": "ffeeddccbbaa",
                "createdAt": "2026-10-19T21:12:00.000Z",
                "state": "pending"
            }
        ]),
    );
}
