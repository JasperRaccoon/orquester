//! Port of apps/daemon/src/boxes/providers/digitalocean.test.ts
use super::vm_test_support::*;
use orq_boxes_1::boxes::contracts::ProviderCredentials;
use orq_boxes_providers_1::boxes::providers::digitalocean::digitalocean_adapter;

const API: &str = "https://api.digitalocean.com/v2";
const DROPLET_URL: &str = "https://api.digitalocean.com/v2/droplets/300000001";
const KEY_URL: &str = "https://api.digitalocean.com/v2/account/keys/500000001";

fn token() -> ProviderCredentials {
    credentials(&[("token", "dop_v1_test_token")])
}
fn recorded(name: &str) -> Value {
    fixture("digitalocean", name)
}
fn sizes() -> ReplayRoute {
    get(format!("{API}/sizes?page=1&per_page=200"), recorded("sizes"))
}
fn read_routes() -> Vec<ReplayRoute> {
    vec![sizes(), get(format!("{API}/regions?page=1&per_page=200"), recorded("regions"))]
}
fn create_routes(droplet_status: u16, droplet_body: Value) -> Vec<ReplayRoute> {
    vec![
        sizes(),
        post(format!("{API}/account/keys"), recorded("ssh-key-created")).status(201),
        post(format!("{API}/droplets"), droplet_body).status(droplet_status).times(2.0),
        empty("DELETE", KEY_URL, 204),
    ]
}
fn created() -> Vec<ReplayRoute> {
    create_routes(202, recorded("create-droplet"))
}

/// validate: ok with a working token, the provider's message for a bad or missing one
#[rt::test]
async fn validate_tells_a_working_token() {
    let url = format!("{API}/droplets?per_page=1");
    let replay = replay_fetch(vec![get(&url, recorded("droplets-empty")), get(&url, recorded("error-unauthorized")).status(401)]);
    let (adapter, options) = (digitalocean_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&token(), &options).await.unwrap(), Ok(()));
    assert_eq!(replay.request(0).headers["authorization"], "Bearer dop_v1_test_token");
    let bad = refusal(adapter.validate(&credentials(&[("token", "dop_v1_wrong")]), &options).await);
    assert_eq!(bad, "DigitalOcean: Unable to authenticate you (check the key and its permissions)");
    assert_eq!(refusal(adapter.validate(&credentials(&[]), &options).await), "DigitalOcean: API token is missing");
    assert_eq!(replay.requests.borrow().len(), 2);
}

/// offers linux: live prices, available regions only, no GPU or sub-1 GB sizes
#[rt::test]
async fn offers_linux_in_available_regions() {
    let replay = replay_fetch(read_routes());
    let offers = digitalocean_adapter().offers(&token(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");
    assert_eq!(size_ids(&offers), ["s-1vcpu-1gb", "s-2vcpu-4gb", "g-2vcpu-8gb"]);
    // Singapore is not open for new Droplets: dropped from the size's regions.
    assert_same(
        &offers.sizes[0],
        json!({
            "id": "s-1vcpu-1gb",
            "label": "s-1vcpu-1gb — Basic, 1 vCPU, 1 GB",
            "vcpu": 1,
            "ramGb": 1,
            "diskGb": 25,
            "gpu": null,
            "hourlyUsd": 0.0089,
            "regions": ["ams3", "fra1", "nyc1", "nyc3"]
        }),
    );
    assert_eq!(region_ids(&offers), ["nyc1", "nyc3", "ams3", "fra1"]);
    assert_same(&offers.regions[3], json!({ "id": "fra1", "label": "Frankfurt 1 (fra1)", "country": "DE" }));
    assert_eq!(image_ids(&offers), ["ubuntu-24-04-x64", "ubuntu-22-04-x64", "debian-12-x64"]);
}

/// offers linux-gpu: only GPU plans with their GPU, the AI/ML-ready image
#[rt::test]
async fn offers_linux_gpu_with_their_gpu() {
    let replay = replay_fetch(read_routes());
    let options = replay_options(&replay);
    let offers = digitalocean_adapter().offers(&token(), BoxKind::LinuxGpu, &options).await.unwrap();
    let shown: Vec<_> = offers.sizes.iter().map(|size| (size.id.as_str(), size.hourly_usd.unwrap())).collect();
    assert_eq!(shown, [("gpu-4000adax1-20gb", 0.76), ("gpu-mi300x1-192gb", 1.99), ("gpu-h100x1-80gb", 3.39), ("gpu-h100x8-640gb", 23.92)]);
    let size = |id: &str| offers.sizes.iter().find(|size| size.id == id).unwrap();
    let h100 = size("gpu-h100x1-80gb");
    assert_same(&h100.gpu, json!({ "model": "NVIDIA H100", "count": 1, "vramGb": 80 }));
    assert_eq!(h100.ram_gb, 240.0);
    assert_eq!(h100.regions, ["nyc2", "tor1"]);
    assert!(h100.label.contains("1× NVIDIA H100 80 GB"), "{}", h100.label);
    // The 8-GPU plan's VRAM is shown per GPU.
    assert_same(&size("gpu-h100x8-640gb").gpu, json!({ "model": "NVIDIA H100", "count": 8, "vramGb": 80 }));
    assert_eq!(region_ids(&offers), ["nyc2", "tor1", "atl1", "sfo3"]);
    assert_same(&offers.images, json!([{ "id": "gpu-ai-ml-ready", "label": "AI/ML-ready Ubuntu (GPU drivers and CUDA)" }]));
    assert_rejects(digitalocean_adapter().offers(&token(), BoxKind::Windows, &options).await, "does not rent windows");
}

/// create: registers the box key, one Droplet POST with name, tags, cloud-init and the key
#[rt::test]
async fn create_registers_the_key_and_posts_once() {
    let replay = replay_fetch(created());
    let request = test_create_request("s-1vcpu-1gb", "fra1");
    let result = digitalocean_adapter().create(&token(), &request, &replay_options(&replay)).await.unwrap();

    let posts: Vec<Value> = replay.requests.borrow().iter().filter(|entry| entry.method == "POST").map(|entry| entry.body.clone()).collect();
    let name = format!("orq-{TEST_BOX_ID}");
    assert_same(
        posts,
        json!([
            { "name": name, "public_key": request.ssh_public_key },
            {
                "name": name,
                "region": "fra1",
                "size": "s-1vcpu-1gb",
                "image": "ubuntu-24-04-x64",
                "ssh_keys": [500000001],
                "user_data": request.bootstrap.cloud_init,
                "tags": ["orquester-box", format!("orquester-box:{TEST_BOX_ID}")],
                "ipv6": true,
                "monitoring": false,
                "backups": false
            }
        ]),
    );
    assert_same(result, json!({ "ref": { "dropletId": 300000001, "region": "fra1", "sshKeyId": "500000001" }, "hourlyUsd": 0.0089 }));
    // The key stays while the Droplet lives.
    assert_eq!(replay.count("DELETE"), 0);
}

/// create linux-gpu: the AI/ML-ready image matching the plan
#[rt::test]
async fn create_linux_gpu_picks_the_matching_image() {
    for (size, region, image, hourly_usd) in [
        ("gpu-h100x1-80gb", "nyc2", "gpu-h100x1-base", 3.39),
        ("gpu-4000adax1-20gb", "sfo3", "gpu-h100x1-base", 0.76),
        ("gpu-h100x8-640gb", "tor1", "gpu-h100x8-base", 23.92),
        ("gpu-mi300x1-192gb", "atl1", "gpu-amd-base", 1.99),
    ] {
        let replay = replay_fetch(created());
        let request = ProviderCreateRequest { kind: BoxKind::LinuxGpu, ..test_create_request(size, region) };
        let result = digitalocean_adapter().create(&token(), &request, &replay_options(&replay)).await.unwrap();
        let requests = replay.requests.borrow();
        let droplet = &requests.iter().find(|entry| entry.url == format!("{API}/droplets")).unwrap().body;
        assert_eq!(droplet["image"], image, "{size}");
        assert_eq!(droplet["size"], size);
        assert_eq!(result.hourly_usd, Some(hourly_usd));
    }
}

/// create: a failed Droplet create is never retried, surfaces DO's message and removes the key
#[rt::test]
async fn a_failed_create_removes_the_key() {
    let replay = replay_fetch(create_routes(500, recorded("error-server")));
    let error = http_error(digitalocean_adapter().create(&token(), &test_create_request("s-1vcpu-1gb", "fra1"), &replay_options(&replay)).await);
    assert_eq!((error.status, error.message.as_str()), (500, "DigitalOcean: Unexpected server-side error"));
    let requests = replay.requests.borrow();
    assert_eq!(requests.iter().filter(|entry| entry.url == format!("{API}/droplets")).count(), 1);
    assert_eq!(requests.iter().filter(|entry| entry.method == "DELETE" && entry.url == KEY_URL).count(), 1);
}

/// status: maps Droplet states, 404 is gone, 429 is retried
#[rt::test]
async fn status_maps_states() {
    let active = recorded("droplet-active");
    let reported = |state: &str| get(DROPLET_URL, with(&active, &["droplet", "status"], state));
    let replay = replay_fetch(vec![
        get(DROPLET_URL, recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(DROPLET_URL, active.clone()),
        get(DROPLET_URL, recorded("create-droplet")),
        reported("off"),
        reported("something-new"),
        reported("archive"),
        get(DROPLET_URL, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options, token) = (digitalocean_adapter(), replay_options(&replay), token());
    let ref_ = reference(json!({ "dropletId": 300000001, "region": "fra1", "sshKeyId": "500000001" }));
    let read = async || adapter.status(&token, &ref_, &options).await.unwrap();
    assert_same(read().await, status("running", json!(null), json!("203.0.113.10")));
    assert_same(read().await, status("pending", json!("DigitalOcean reports the Droplet new"), json!(null)));
    assert_eq!(read().await.state, ProviderInstanceState::Stopped);
    // A state the adapter does not know is transient (pending), never a failure that destroys the box.
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    assert_eq!(read().await.state, ProviderInstanceState::Gone);
    assert_same(read().await, status("gone", json!("The Droplet no longer exists in DigitalOcean"), json!(null)));
    assert_eq!(replay.pending().len(), 0);
}

/// destroy: deletes the Droplet and its key, idempotent on 404
#[rt::test]
async fn destroy_is_idempotent() {
    let replay = replay_fetch(vec![
        empty("DELETE", DROPLET_URL, 204),
        empty("DELETE", KEY_URL, 204),
        route("DELETE", DROPLET_URL, recorded("error-not-found")).status(404),
        route("DELETE", KEY_URL, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options) = (digitalocean_adapter(), replay_options(&replay));
    let ref_ = reference(json!({ "dropletId": 300000001, "region": "fra1", "sshKeyId": "500000001" }));
    adapter.destroy(&token(), &ref_, &options).await.unwrap();
    adapter.destroy(&token(), &ref_, &options).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    assert_rejects(adapter.destroy(&token(), &reference(json!({})), &options).await, "instance reference has no dropletId");
}

/// destroy: a reconciled Droplet's key is found by the box name
#[rt::test]
async fn destroy_finds_the_key_by_the_box_name() {
    let replay = replay_fetch(vec![
        empty("DELETE", format!("{API}/droplets/300000002"), 204),
        get(format!("{API}/account/keys?page=1&per_page=200"), recorded("ssh-keys")),
        empty("DELETE", format!("{API}/account/keys/500000002"), 204),
        empty("DELETE", format!("{API}/account/keys/500000009"), 204).times(f64::INFINITY),
    ]);
    let ref_ = reference(json!({ "dropletId": 300000002, "region": "nyc3", "sshKeyName": "orq-ffeeddccbbaa" }));
    digitalocean_adapter().destroy(&token(), &ref_, &replay_options(&replay)).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    // The owner's own key is never touched.
    assert!(!replay.requests.borrow().iter().any(|entry| entry.url.ends_with("/500000009")));
}

/// listManaged: filters by the orquester-box tag and follows pages
#[rt::test]
async fn list_managed_follows_pages() {
    let droplets = recorded("droplets-managed")["droplets"].as_array().unwrap().clone();
    let page = |number: i64, droplets: &[Value], pages: Value| {
        get(
            format!("{API}/droplets?tag_name=orquester-box&page={number}&per_page=200"),
            json!({ "droplets": droplets, "links": { "pages": pages }, "meta": { "total": 2 } }),
        )
    };
    let replay = replay_fetch(vec![
        page(1, &droplets[..1], json!({ "next": format!("{API}/droplets?page=2&per_page=200&tag_name=orquester-box") })),
        page(2, &droplets[1..], json!({ "prev": format!("{API}/droplets?page=1&per_page=200&tag_name=orquester-box") })),
    ]);
    let managed = digitalocean_adapter().list_managed(&token(), &replay_options(&replay)).await.unwrap();
    assert_same(
        managed,
        json!([
            {
                "ref": { "dropletId": 300000001, "region": "fra1", "sshKeyName": format!("orq-{TEST_BOX_ID}") },
                "name": format!("orq-{TEST_BOX_ID}"),
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:00:37.000Z",
                "state": "running"
            },
            {
                "ref": { "dropletId": 300000002, "region": "nyc3", "sshKeyName": "orq-ffeeddccbbaa" },
                "name": "orq-ffeeddccbbaa",
                "boxId": "ffeeddccbbaa",
                "createdAt": "2026-10-19T21:12:00.000Z",
                "state": "pending"
            }
        ]),
    );
}
