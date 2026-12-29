//! Port of apps/daemon/src/boxes/providers/ionos.test.ts
//!
//! Expected USD examples are fixed to the captured catalog and bundled currency/licence assumptions.
use super::super::vm_providers::vm_test_support::{get, *};
use super::*;

const DC: &str = "11111111-1111-4111-8111-111111111111";
const DC2: &str = "11111111-1111-4111-8111-111111111112";
const DC3: &str = "11111111-1111-4111-8111-111111111113";
const SERVER: &str = "22222222-2222-4222-8222-222222222222";
const REQUEST_URL: &str = "https://api.ionos.com/cloudapi/v6/requests/55555555-5555-4555-8555-555555555555/status";

fn token() -> ProviderCredentials {
    credentials(&[("token", "ionos-test-token")])
}
fn server_ref() -> ProviderInstanceRef {
    reference(json!({ "datacenterId": DC, "serverId": SERVER, "location": "de/fra" }))
}
fn recorded(name: &str) -> Value {
    fixture("ionos", name)
}
fn locations() -> ReplayRoute {
    get(format!("{API}/locations?depth=1"), recorded("locations"))
}
/// A POST answered 202 with the URL of its request.
fn accepted(path: &str, name: &str) -> ReplayRoute {
    post(format!("{API}{path}"), recorded(name)).status(202).header("location", REQUEST_URL)
}
fn create_routes() -> Vec<ReplayRoute> {
    vec![
        locations(),
        accepted("/datacenters", "datacenter-created"),
        get(REQUEST_URL, recorded("request-done")).times(2.0),
        post(format!("{API}/datacenters/{DC}/labels"), recorded("label-created")).status(201),
        accepted(&format!("/datacenters/{DC}/lans"), "lan-created"),
    ]
}
fn servers_of(datacenter: &str, name: &str) -> ReplayRoute {
    get(format!("{API}/datacenters/{datacenter}/servers?depth=1&offset=0&limit=100"), recorded(name))
}

/// validate: ok with a working token, IONOS's message for a bad or missing one
#[rt::test]
async fn validate_tells_a_working_token() {
    let url = format!("{API}/datacenters?depth=0&limit=1");
    let replay = replay_fetch(vec![
        get(&url, json!({ "id": "datacenters", "type": "collection", "items": [] })),
        get(&url, recorded("error-unauthorized")).status(401),
    ]);
    let (adapter, options) = (ionos_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&token(), &options).await.unwrap(), Ok(()));
    assert_eq!(replay.request(0).headers["authorization"], "Bearer ionos-test-token");

    let bad = refusal(adapter.validate(&credentials(&[("token", "wrong-token")]), &options).await);
    assert_eq!(bad, "IONOS Cloud: Unauthorized (check the key and its permissions)");

    assert_eq!(refusal(adapter.validate(&credentials(&[]), &options).await), "IONOS Cloud: API token is missing");
    assert_eq!(replay.requests.borrow().len(), 2);
}

/// offers: curated vCPU sizes at table prices in the vCPU locations the account lists
#[rt::test]
async fn offers_curated_sizes_at_table_prices() {
    let replay = replay_fetch(vec![locations()]);
    let offers = ionos_adapter().offers(&token(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "table");

    // Karlsruhe and Las Vegas have no vCPU Servers; Frankfurt 2 and the rest are not in this account's list.
    assert_same(
        &offers.regions,
        json!([
            { "id": "de/fra", "label": "Frankfurt (de/fra)", "country": "DE" },
            { "id": "de/txl", "label": "Berlin (de/txl)", "country": "DE" },
            { "id": "us/ewr", "label": "Newark (us/ewr)", "country": "US" }
        ]),
    );
    assert_same(
        offers.sizes.iter().find(|size| size.id == "vcpu-2-4"),
        json!({
            "id": "vcpu-2-4",
            "label": "vCPU Server — 2 vCPU, 4 GB",
            "vcpu": 2,
            "ramGb": 4,
            "diskGb": 30,
            "gpu": null,
            "hourlyUsd": 0.0405,
            "regions": ["de/fra", "de/txl", "us/ewr"]
        }),
    );
    assert_eq!(offers.sizes[0].id, "vcpu-1-2");
    assert_cheapest_first(&offers);

    // Ubuntu 24.04 first; installer ISOs, CentOS and Windows aliases are not offered.
    assert_eq!(image_ids(&offers), ["ubuntu:24.04", "ubuntu:latest", "ubuntu:22.04", "debian:latest", "debian:12", "debian:11"]);
    assert_same(&offers.images[1], json!({ "id": "ubuntu:latest", "label": "Ubuntu (latest)" }));

    let options = replay_options(&replay_fetch(vec![]));
    assert_rejects(ionos_adapter().offers(&token(), BoxKind::Windows, &options).await, "does not rent windows");
}

/// create: a VDC named after the box, labels, a public LAN, then one server with its boot volume and NIC
#[rt::test]
async fn create_builds_the_data_center_then_the_server() {
    let mut routes = create_routes();
    routes.push(accepted(&format!("/datacenters/{DC}/servers"), "server-created"));
    let replay = replay_fetch(routes);
    let request = test_create_request("vcpu-2-4", "de/fra");
    let result = ionos_adapter().create(&token(), &request, &replay_options(&replay)).await.unwrap();

    let name = format!("orq-{TEST_BOX_ID}");
    let requests = replay.requests.borrow().clone();
    let posts: Vec<_> = requests.iter().filter(|entry| entry.method == "POST").map(|entry| (&entry.url, &entry.body)).collect();
    assert_same(
        posts,
        json!([
            [
                format!("{API}/datacenters"),
                { "properties": { "name": name, "description": format!("orquester-box={TEST_BOX_ID}"), "location": "de/fra" } }
            ],
            [format!("{API}/datacenters/{DC}/labels"), { "properties": { "key": "orquester-box", "value": TEST_BOX_ID } }],
            [format!("{API}/datacenters/{DC}/lans"), { "properties": { "name": name, "public": true } }],
            [
                format!("{API}/datacenters/{DC}/servers"),
                {
                    "properties": { "name": name, "type": "VCPU", "cores": 2, "ram": 4096, "availabilityZone": "AUTO" },
                    "entities": {
                        "volumes": {
                            "items": [{
                                "properties": {
                                    "name": name,
                                    "type": "BALANCED",
                                    "size": 30,
                                    "imageAlias": "ubuntu:24.04",
                                    "sshKeys": [request.ssh_public_key],
                                    "userData": rt::base64::encode(&request.bootstrap.cloud_init)
                                }
                            }]
                        },
                        "nics": { "items": [{ "properties": { "name": name, "lan": 1, "dhcp": true, "firewallActive": false } }] }
                    }
                }
            ]
        ]),
    );
    // The VDC and LAN requests are awaited; the server request is not.
    assert_eq!(requests.iter().filter(|entry| entry.url == REQUEST_URL).count(), 2);
    assert!(requests.iter().all(|entry| entry.headers["authorization"] == "Bearer ionos-test-token"));

    assert_same(&result.ref_, json!({ "datacenterId": DC, "serverId": SERVER, "location": "de/fra" }));
    assert_eq!(result.hourly_usd, Some(0.0405));
}

/// create: an image or size the location cannot serve is refused before anything is created
#[rt::test]
async fn create_refuses_what_the_location_cannot_serve() {
    let replay = replay_fetch(vec![locations().times(f64::INFINITY)]);
    let options = replay_options(&replay);
    // Newark lists no ubuntu:24.04: the default falls back to ubuntu:latest, an explicit 24.04 is refused.
    let request = ProviderCreateRequest { image: Some("ubuntu:24.04".into()), ..test_create_request("vcpu-2-4", "us/ewr") };
    assert_rejects(ionos_adapter().create(&token(), &request, &options).await, "image ubuntu:24.04 is not available in us/ewr");
    let unknown_size = ionos_adapter().create(&token(), &test_create_request("vcpu-3-5", "de/fra"), &options).await;
    assert_rejects(unknown_size, "unknown size vcpu-3-5");
    let no_vcpu = ionos_adapter().create(&token(), &test_create_request("vcpu-2-4", "us/las"), &options).await;
    assert_rejects(no_vcpu, "location us/las offers no vCPU Servers");
    assert!(replay.requests.borrow().iter().all(|entry| entry.method == "GET"));
}

/// create: the server POST is never retried; a failure deletes the VDC and surfaces IONOS's message
#[rt::test]
async fn a_failed_server_create_deletes_the_data_center() {
    let mut routes = create_routes();
    routes.push(post(format!("{API}/datacenters/{DC}/servers"), recorded("error-internal")).status(500).times(2.0));
    routes.push(empty("DELETE", format!("{API}/datacenters/{DC}"), 202));
    let replay = replay_fetch(routes);
    let error = http_error(ionos_adapter().create(&token(), &test_create_request("vcpu-2-4", "de/fra"), &replay_options(&replay)).await);
    assert_eq!((error.status, error.message.as_str()), (500, "IONOS Cloud: An internal error occurred. Please try again later."));
    assert_eq!(replay.requests.borrow().iter().filter(|entry| entry.url.ends_with("/servers")).count(), 1);
    let last = replay.last();
    assert_eq!((last.method, last.url), ("DELETE".to_owned(), format!("{API}/datacenters/{DC}")));
}

/// create: a failed VDC request deletes the VDC with the request's reason
#[rt::test]
async fn a_failed_data_center_request_deletes_it() {
    let replay = replay_fetch(vec![
        locations(),
        accepted("/datacenters", "datacenter-created"),
        get(REQUEST_URL, recorded("request-failed")),
        empty("DELETE", format!("{API}/datacenters/{DC}"), 202),
    ]);
    let result = ionos_adapter().create(&token(), &test_create_request("vcpu-2-4", "de/fra"), &replay_options(&replay)).await;
    assert_rejects(result, "IONOS Cloud: creating the data center failed: [VDC-1-1213] Resource limit exceeded: cores");
    assert_eq!(replay.pending().len(), 0);
}

/// status: maps vmState and metadata.state, 404 is gone, 429 is retried
#[rt::test]
async fn status_maps_states() {
    let url = format!("{API}/datacenters/{DC}/servers/{SERVER}?depth=2");
    let running = recorded("server-running");
    let replay = replay_fetch(vec![
        get(&url, recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(&url, running.clone()),
        get(&url, recorded("server-deploying")),
        get(&url, with(&running, &["properties", "vmState"], "SHUTOFF")),
        get(&url, with(&running, &["properties", "vmState"], "CRASHED")),
        get(&url, recorded("error-not-found")).status(404),
        get(format!("{API}/datacenters/{DC}?depth=0"), recorded("error-not-found")).status(404),
    ]);
    let (adapter, options, token, ref_) = (ionos_adapter(), replay_options(&replay), token(), server_ref());
    let read = async || adapter.status(&token, &ref_, &options).await.unwrap();
    assert_same(read().await, status("running", json!(null), json!("203.0.113.30")));
    let deploying = read().await;
    assert_eq!(deploying.state, ProviderInstanceState::Pending);
    assert_eq!((deploying.detail.as_deref(), deploying.public_ip), (Some("IONOS Cloud reports the server BUSY"), None));
    let off = read().await;
    assert_eq!((off.state, off.detail.as_deref()), (ProviderInstanceState::Stopped, Some("IONOS Cloud reports the server SHUTOFF")));
    assert_eq!(read().await.state, ProviderInstanceState::Error);
    assert_same(read().await, status("gone", json!("The server no longer exists in IONOS Cloud"), json!(null)));
    assert_eq!(replay.pending().len(), 0);
}

/// status: a data-center-only ref (from listManaged) is read through the data center; gone only with it
#[rt::test]
async fn status_of_a_data_center_only_ref() {
    let server = format!("{API}/datacenters/{DC}/servers/{SERVER}?depth=2");
    let replay = replay_fetch(vec![
        servers_of(DC, "servers-in-datacenter"),
        get(&server, recorded("server-running")),
        servers_of(DC, "servers-empty"),
        servers_of(DC, "error-not-found").status(404),
        // The server was deleted but its data center (and so its volume) is still there.
        get(&server, recorded("error-not-found")).status(404),
        get(format!("{API}/datacenters/{DC}?depth=0"), recorded("datacenter-created")),
    ]);
    let (adapter, options, token) = (ionos_adapter(), replay_options(&replay), token());
    let dc_only = reference(json!({ "datacenterId": DC, "location": "de/fra" }));
    let read = async |ref_: &ProviderInstanceRef| adapter.status(&token, ref_, &options).await.unwrap();
    assert_eq!(read(&dc_only).await.state, ProviderInstanceState::Running);
    assert_same(read(&dc_only).await, status("error", json!("The IONOS Cloud data center has no server"), json!(null)));
    assert_eq!(read(&dc_only).await.state, ProviderInstanceState::Gone);
    assert_eq!(read(&server_ref()).await.state, ProviderInstanceState::Error);
    assert_eq!(replay.pending().len(), 0);
}

/// destroy: deletes the VDC with everything in it, idempotent on 404
#[rt::test]
async fn destroy_deletes_the_data_center() {
    let url = format!("{API}/datacenters/{DC}");
    let replay = replay_fetch(vec![
        empty("DELETE", &url, 202).header("location", REQUEST_URL),
        route("DELETE", &url, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options) = (ionos_adapter(), replay_options(&replay));
    adapter.destroy(&token(), &server_ref(), &options).await.unwrap();
    adapter.destroy(&token(), &reference(json!({ "datacenterId": DC })), &options).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    assert_rejects(adapter.destroy(&token(), &reference(json!({})), &options).await, "instance reference has no datacenterId");
}

/// listManaged: VDCs named orq-<boxId>, with their server's state; one without a server is still listed
#[rt::test]
async fn list_managed_by_data_center_name() {
    let replay = replay_fetch(vec![
        get(format!("{API}/datacenters?depth=1&offset=0&limit=100"), recorded("datacenters")),
        servers_of(DC, "servers-in-datacenter"),
        servers_of(DC2, "servers-empty"),
        servers_of(DC3, "servers-empty").times(f64::INFINITY),
    ]);
    let managed = ionos_adapter().list_managed(&token(), &replay_options(&replay)).await.unwrap();
    assert_same(
        managed,
        json!([
            {
                "ref": { "datacenterId": DC, "serverId": SERVER, "location": "de/fra" },
                "name": format!("orq-{TEST_BOX_ID}"),
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:00:37.000Z",
                "state": "running"
            },
            {
                "ref": { "datacenterId": DC2, "location": "gb/lhr" },
                "name": "orq-ffeeddccbbaa",
                "boxId": "ffeeddccbbaa",
                "createdAt": "2026-10-19T21:12:00.000Z",
                "state": "error"
            }
        ]),
    );
    assert_eq!(replay.pending().len(), 0);
}

/// listManaged: a data center deleted during the listing is left out
#[rt::test]
async fn list_managed_leaves_out_a_deleted_data_center() {
    let replay = replay_fetch(vec![
        get(format!("{API}/datacenters?depth=1&offset=0&limit=100"), recorded("datacenters")),
        servers_of(DC, "servers-in-datacenter"),
        servers_of(DC2, "error-not-found").status(404),
    ]);
    let managed = ionos_adapter().list_managed(&token(), &replay_options(&replay)).await.unwrap();
    assert_same(managed.iter().map(|instance| &instance.ref_["datacenterId"]).collect::<Vec<_>>(), json!([DC]));
}
