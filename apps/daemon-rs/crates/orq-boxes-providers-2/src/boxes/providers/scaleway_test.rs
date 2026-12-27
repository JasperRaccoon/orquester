//! Port of apps/daemon/src/boxes/providers/scaleway.test.ts
//!
//! Expected USD examples are fixed to the captured catalog and bundled currency/licence assumptions.
use super::super::fixtures::vm_replay::{RecordedRequest, RoutePattern};
use super::super::vm_providers::vm_test_support::*;
use super::scaleway_adapter;
use orq_boxes_1::boxes::contracts::ProviderCredentials;
use serde_json::Map;

const API: &str = "https://api.scaleway.com";
const PROJECT: &str = "33333333-3333-4333-8333-333333333333";
const SERVER_ID: &str = "11111111-1111-4111-8111-111111111111";
const VOLUME_ID: &str = "44444444-4444-4444-8444-444444444444";
const ZONES: [&str; 10] =
    ["fr-par-1", "fr-par-2", "fr-par-3", "nl-ams-1", "nl-ams-2", "nl-ams-3", "pl-waw-1", "pl-waw-2", "pl-waw-3", "it-mil-1"];
const WITH_FIXTURES: [&str; 3] = ["fr-par-1", "fr-par-2", "fr-par-3"];

fn creds() -> ProviderCredentials {
    credentials(&[("secretKey", "scw-test-secret-key"), ("projectId", PROJECT)])
}
fn recorded(name: &str) -> Value {
    fixture("scaleway", name)
}
fn zone_api(zone: &str) -> String {
    format!("{API}/instance/v1/zones/{zone}")
}
fn servers_url() -> String {
    format!("{}/servers", zone_api("fr-par-1"))
}
fn server_url() -> String {
    format!("{}/{SERVER_ID}", servers_url())
}
fn action_url() -> String {
    format!("{}/action", server_url())
}
fn user_data_url() -> String {
    format!("{}/user_data/cloud-init", server_url())
}
fn volume_url() -> String {
    format!("{API}/block/v1/zones/fr-par-1/volumes/{VOLUME_ID}")
}
fn ref_() -> ProviderInstanceRef {
    reference(json!({ "serverId": SERVER_ID, "zone": "fr-par-1", "volumeIds": [VOLUME_ID] }))
}
fn volume_missing() -> Value {
    json!({ "message": "resource is not found", "type": "not_found" })
}
fn volume_gone() -> ReplayRoute {
    get(volume_url(), volume_missing()).status(404)
}
fn server_gone() -> ReplayRoute {
    get(server_url(), recorded("error-not-found")).status(404)
}
fn delete_volume() -> ReplayRoute {
    empty("DELETE", volume_url(), 204)
}

/// The Block Storage listing of tagged volumes in a zone.
fn volumes_route(zone: &str, volumes: Vec<Value>) -> ReplayRoute {
    get(
        format!("{API}/block/v1/zones/{zone}/volumes?project_id={PROJECT}&tags=orquester-box&page=1&page_size=100"),
        json!({ "total_count": volumes.len(), "volumes": volumes }),
    )
}
/// A page of a `servers` map or list, with its count header.
fn servers_page(url: String, body: Value) -> ReplayRoute {
    let count = body["servers"].as_object().map(Map::len).or_else(|| body["servers"].as_array().map(Vec::len)).unwrap();
    get(url, body).header("x-total-count", &count.to_string())
}
fn products_url(zone: &str, page: u32) -> String {
    format!("{}/products/servers?page={page}&per_page=100", zone_api(zone))
}

/// Catalog reads for every zone; the zones without fixtures stock nothing.
fn catalog_routes() -> Vec<ReplayRoute> {
    let mut routes = Vec::new();
    for zone in ZONES {
        let page = |name: &str| if WITH_FIXTURES.contains(&zone) { recorded(&format!("{name}-{zone}")) } else { json!({ "servers": {} }) };
        routes.push(servers_page(products_url(zone, 1), page("products-servers")));
        let levels = format!("{}/products/servers/availability?page=1&per_page=100", zone_api(zone));
        routes.push(servers_page(levels, page("availability")));
    }
    routes.push(get(format!("{API}/marketplace/v2/images?arch=x86_64&page=1&page_size=100"), recorded("marketplace-images")));
    routes
}
/// The reads of a create in fr-par-1, then `more`.
fn create_routes(more: impl IntoIterator<Item = ReplayRoute>) -> Vec<ReplayRoute> {
    let images = "local-images?image_label=ubuntu_noble&zone=fr-par-1&type=instance_sbs&page=1&page_size=100";
    let mut routes = vec![
        servers_page(products_url("fr-par-1", 1), recorded("products-servers-fr-par-1")),
        get(format!("{API}/marketplace/v2/{images}"), recorded("local-images-ubuntu-noble")),
    ];
    routes.extend(more);
    routes
}
fn server_created() -> ReplayRoute {
    post(servers_url(), recorded("create-server")).status(201)
}
fn whole_create() -> Vec<ReplayRoute> {
    create_routes([
        server_created(),
        empty("PATCH", user_data_url(), 204),
        route("PATCH", volume_url(), json!({ "id": VOLUME_ID })),
        post(action_url(), recorded("action-poweron")).status(202),
    ])
}
fn find(replay: &Replay, wanted: impl Fn(&RecordedRequest) -> bool) -> Option<RecordedRequest> {
    replay.requests.borrow().iter().find(|entry| wanted(entry)).cloned()
}

/// validate: ok with a working key, a message for a bad key or missing fields
#[rt::test]
async fn validate_tells_a_working_key_from_a_bad_one() {
    let url = format!("{}?project={PROJECT}&per_page=1", servers_url());
    let replay = replay_fetch(vec![get(&url, recorded("servers-empty")), get(&url, recorded("error-unauthorized")).status(401)]);
    let (adapter, options) = (scaleway_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&creds(), &options).await.unwrap(), Ok(()));
    assert_eq!(replay.request(0).headers["x-auth-token"], "scw-test-secret-key");

    let wrong = credentials(&[("secretKey", "wrong-secret"), ("projectId", PROJECT)]);
    let bad = refusal(adapter.validate(&wrong, &options).await);
    assert!(bad.starts_with("Scaleway: authentication is denied"), "{bad}");
    assert!(!bad.contains("wrong-secret"), "{bad}");

    let no_key = credentials(&[("projectId", PROJECT)]);
    assert_eq!(refusal(adapter.validate(&no_key, &options).await), "Scaleway: Secret key is missing");
    let no_project = credentials(&[("secretKey", "k")]);
    assert_eq!(refusal(adapter.validate(&no_project, &options).await), "Scaleway: Project ID is missing");
    let not_uuid = refusal(adapter.validate(&credentials(&[("secretKey", "k"), ("projectId", "my-project")]), &options).await);
    assert!(not_uuid.contains("Project ID must be a UUID"), "{not_uuid}");
    assert_eq!(replay.requests.borrow().len(), 2);
}

/// offers: live per-zone prices plus block volume and IPv4, no Windows, GPU or end-of-service types for linux
#[rt::test]
async fn offers_linux_per_zone_prices() {
    let replay = replay_fetch(catalog_routes());
    let offers = scaleway_adapter().offers(&creds(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "table");

    for excluded in ["POP2-2C-8G-WIN", "L4-1-24G", "H100-1-80G", "DEV1-S", "POP2-HC-64C-128G"] {
        assert!(!size_ids(&offers).iter().any(|id| id.starts_with(excluded)), "{excluded} not offered");
    }

    // POP2-2C-8G costs more in fr-par-3: one offer per price, the dearer one with a suffixed id.
    let pop2: Vec<_> = offers.sizes.iter().filter(|size| size.id.starts_with("POP2-2C-8G")).collect();
    assert_same(
        pop2.iter().map(|size| json!([size.id, size.regions, size.hourly_usd])).collect::<Value>(),
        json!([["POP2-2C-8G", ["fr-par-1", "fr-par-2"], 0.0941], ["POP2-2C-8G@fr-par-3", ["fr-par-3"], 0.1367]]),
    );
    assert_eq!((pop2[0].vcpu, pop2[0].ram_gb, pop2[0].disk_gb), (2.0, 8.0, Some(20.0)));
    assert!(pop2[0].gpu.is_none());

    // "scarce" stock is still offered; Arm types too.
    let size = |id: &str| offers.sizes.iter().find(|size| size.id == id).unwrap();
    assert_eq!(size("PLAY2-PICO").regions, ["fr-par-1", "fr-par-2"]);
    assert_eq!(size("PLAY2-PICO").hourly_usd, Some(0.0254));
    assert!(size("BASIC2-A2C-4G").label.contains("Arm64"));

    assert_cheapest_first(&offers);

    assert_same(
        &offers.regions,
        json!([
            { "id": "fr-par-1", "label": "Paris 1 (fr-par-1)", "country": "FR" },
            { "id": "fr-par-2", "label": "Paris 2 (fr-par-2)", "country": "FR" },
            { "id": "fr-par-3", "label": "Paris 3 (fr-par-3)", "country": "FR" }
        ]),
    );
    assert_eq!(image_ids(&offers), ["ubuntu_noble", "ubuntu_resolute", "ubuntu_jammy", "debian_trixie", "debian_bookworm"]);
    assert_same(&offers.images[0], json!({ "id": "ubuntu_noble", "label": "Ubuntu 24.04 Noble Numbat" }));
}

/// offers: linux-gpu lists only GPU types with their GPU, a larger root volume and the GPU OS image first
#[rt::test]
async fn offers_linux_gpu_lists_only_gpu_types() {
    let replay = replay_fetch(catalog_routes());
    let offers = scaleway_adapter().offers(&creds(), BoxKind::LinuxGpu, &replay_options(&replay)).await.unwrap();
    assert_same(
        offers.sizes.iter().map(|size| json!([size.id, size.regions])).collect::<Value>(),
        json!([["L4-1-24G", ["fr-par-1", "fr-par-2"]], ["H100-1-80G", ["fr-par-2"]]]),
    );
    let l4 = &offers.sizes[0];
    assert_same(&l4.gpu, json!({ "model": "L4", "count": 1, "vramGb": 24 }));
    assert_eq!((l4.disk_gb, l4.hourly_usd), (Some(100.0), Some(0.9344)));
    assert_eq!(image_ids(&offers), ["ubuntu_noble_gpu_os_13_nvidia", "ubuntu_noble"]);
    let none = replay_fetch(vec![]);
    assert_rejects(scaleway_adapter().offers(&creds(), BoxKind::Windows, &replay_options(&none)).await, "does not rent windows");
}

/// offers: follows X-Total-Count pages of a zone's catalog
#[rt::test]
async fn offers_follow_the_pages_of_a_zones_catalog() {
    let all = recorded("products-servers-fr-par-1")["servers"].as_object().unwrap().clone();
    let count = all.len().to_string();
    let first: Map<String, Value> = all.iter().take(3).map(|(name, entry)| (name.clone(), entry.clone())).collect();
    let rest: Map<String, Value> = all.iter().skip(3).map(|(name, entry)| (name.clone(), entry.clone())).collect();
    let mut routes = catalog_routes();
    let replaced = products_url("fr-par-1", 1);
    routes.retain(|route| !matches!(&route.url, RoutePattern::Text(url) if *url == replaced));
    routes.extend([
        get(replaced, json!({ "servers": first })).header("x-total-count", &count),
        get(products_url("fr-par-1", 2), json!({ "servers": rest })).header("x-total-count", &count),
    ]);
    let replay = replay_fetch(routes);
    let offers = scaleway_adapter().offers(&creds(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert!(size_ids(&offers).contains(&"BASIC2-A2C-4G"), "a type from page 2 is offered");
    assert_eq!(replay.pending().len(), 0);
}

/// create: tagged server on a block root volume, cloud-init as raw user data, then poweron
#[rt::test]
async fn create_a_tagged_server_then_poweron() {
    let replay = replay_fetch(whole_create());
    let request = test_create_request("POP2-2C-8G", "fr-par-1");
    let result = scaleway_adapter().create(&creds(), &request, &replay_options(&replay)).await.unwrap();

    let name = format!("orq-{TEST_BOX_ID}");
    let tags = json!(["orquester-box", format!("orquester-box={TEST_BOX_ID}")]);
    let create = find(&replay, |entry| entry.method == "POST" && entry.url.ends_with("/servers")).unwrap();
    assert_same(
        &create.body,
        json!({
            "name": name,
            "commercial_type": "POP2-2C-8G",
            "image": "a4a3ce62-effa-4293-bf89-2a5c2ceb9d71",
            "project": PROJECT,
            "tags": tags,
            "dynamic_ip_required": true,
            "volumes": { "0": { "size": 20_000_000_000_u64, "volume_type": "sbs_volume" } },
            "protected": false
        }),
    );
    let user_data = find(&replay, |entry| entry.method == "PATCH").unwrap();
    assert_eq!(user_data.raw_body.as_deref(), Some(request.bootstrap.cloud_init.as_str()));
    assert_eq!(user_data.headers["content-type"], "text/plain");
    assert_same(replay.last().body, json!({ "action": "poweron" }));
    let methods: Vec<String> = replay.requests.borrow().iter().map(|entry| entry.method.clone()).collect();
    assert_eq!(methods, ["GET", "GET", "POST", "PATCH", "PATCH", "POST"]);
    // The root volume bills on its own: it carries the server's name and marker tags.
    let volume_patch = find(&replay, |entry| entry.method == "PATCH" && entry.url == volume_url()).unwrap();
    assert_same(&volume_patch.body, json!({ "name": name, "tags": tags }));

    assert_same(&result.ref_, Value::Object(ref_()));
    assert_eq!(result.hourly_usd, Some(0.0941));
    assert_eq!(result.windows_password, None);
}

/// create: Arm types get the zone's arm64 image; a regional size id is sent as the plain type
#[rt::test]
async fn create_arm_types_get_the_arm64_image() {
    let replay = replay_fetch(whole_create());
    let request = test_create_request("BASIC2-A2C-4G@fr-par-1", "fr-par-1");
    scaleway_adapter().create(&creds(), &request, &replay_options(&replay)).await.unwrap();
    let body = find(&replay, |entry| entry.method == "POST" && entry.url.ends_with("/servers")).unwrap().body;
    assert_eq!(body["commercial_type"], "BASIC2-A2C-4G");
    assert_eq!(body["image"], "037f7fe4-f7c8-40b1-92ba-da0092d62f29");
}

/// create: an image the type cannot boot is refused before anything is created
#[rt::test]
async fn create_refuses_an_image_the_type_cannot_boot() {
    let replay = replay_fetch(create_routes([]));
    let options = replay_options(&replay);
    assert_rejects(
        scaleway_adapter().create(&creds(), &test_create_request("POP2-HC-64C-128G", "fr-par-1"), &options).await,
        "image ubuntu_noble is not available for POP2-HC-64C-128G in fr-par-1",
    );
    assert!(find(&replay, |entry| entry.method != "GET").is_none());
    assert_rejects(
        scaleway_adapter().create(&creds(), &test_create_request("POP2-2C-8G", "us-east-1"), &options).await,
        "unknown zone us-east-1",
    );
}

/// create: a failed create is never retried and surfaces Scaleway's message
#[rt::test]
async fn a_failed_create_is_never_retried() {
    let request = test_create_request("POP2-2C-8G", "fr-par-1");
    let replay = replay_fetch(create_routes([post(servers_url(), recorded("error-internal")).status(500).times(2.0)]));
    let error = http_error(scaleway_adapter().create(&creds(), &request, &replay_options(&replay)).await);
    assert_eq!(error.status, 500);
    assert_eq!(error.message, "Scaleway: internal error");
    assert_eq!(replay.count("POST"), 1);

    let quota = replay_fetch(create_routes([post(servers_url(), recorded("error-quota")).status(403)]));
    let error = http_error(scaleway_adapter().create(&creds(), &request, &replay_options(&quota)).await);
    assert_eq!(error.message, "Scaleway: Quotas exceeded for this resource");
}

/// create: a failure after the server exists deletes the stopped server and its volume
#[rt::test]
async fn a_failure_after_the_server_exists_deletes_it_and_its_volume() {
    let too_large = json!({ "message": "user data is too large", "type": "invalid_arguments" });
    let replay = replay_fetch(create_routes([
        server_created(),
        route("PATCH", user_data_url(), too_large).status(400),
        get(server_url(), recorded("create-server")),
        empty("DELETE", server_url(), 204),
        server_gone(),
        delete_volume(),
    ]));
    assert_rejects(
        scaleway_adapter().create(&creds(), &test_create_request("POP2-2C-8G", "fr-par-1"), &replay_options(&replay)).await,
        "Scaleway: user data is too large",
    );
    assert_eq!(replay.pending().len(), 0);
    assert!(find(&replay, |entry| entry.method == "POST" && entry.url.ends_with("/action")).is_none());
}

/// status: maps server states, 404 is gone, 429 is retried
#[rt::test]
async fn status_maps_server_states() {
    let running = recorded("server-running");
    let with_state = |state: &str, detail: &str| {
        let mut body = running.clone();
        let fields = json!({ "state": state, "state_detail": detail, "public_ips": [], "public_ip": null });
        rt::json::spread(body["server"].as_object_mut().unwrap(), &fields);
        get(server_url(), body)
    };
    let replay = replay_fetch(vec![
        get(server_url(), recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(server_url(), running.clone()),
        with_state("starting", "provisioning node"),
        with_state("stopped in place", ""),
        with_state("locked", ""),
        server_gone(),
        volume_gone(),
    ]);
    let (adapter, ref_, options, creds) = (scaleway_adapter(), ref_(), replay_options(&replay), creds());
    let read = || async { adapter.status(&creds, &ref_, &options).await.unwrap() };
    assert_same(read().await, status("running", Value::Null, json!("203.0.113.20")));
    let starting = json!("Scaleway reports the server starting (provisioning node)");
    let answer = read().await;
    assert_eq!((answer.state.as_str(), json!(answer.detail), answer.public_ip), ("pending", starting, None));
    assert_eq!(read().await.state.as_str(), "stopped");
    // `locked` is a Scaleway hold, not a failure: the box is never destroyed for it.
    assert_eq!(read().await.state.as_str(), "pending");
    assert_same(read().await, status("gone", json!("The server no longer exists in Scaleway"), Value::Null));
    assert_eq!(replay.pending().len(), 0);
}

/// status: a box is gone only once its block volume is; a loose volume's ref reads the volume alone
#[rt::test]
async fn a_box_is_gone_only_once_its_block_volume_is() {
    let volume = || get(volume_url(), json!({ "id": VOLUME_ID, "status": "available" }));
    let replay = replay_fetch(vec![server_gone(), volume(), server_gone(), volume_gone()]);
    let (adapter, options) = (scaleway_adapter(), replay_options(&replay));
    let remains = format!("The server is gone but its block volume {VOLUME_ID} remains in Scaleway");
    assert_same(adapter.status(&creds(), &ref_(), &options).await.unwrap(), status("error", json!(remains), Value::Null));
    assert_eq!(adapter.status(&creds(), &ref_(), &options).await.unwrap().state.as_str(), "gone");

    let loose = reference(json!({ "zone": "fr-par-1", "volumeIds": [VOLUME_ID] }));
    let volume_only = replay_fetch(vec![volume(), volume_gone()]);
    let options = replay_options(&volume_only);
    assert_eq!(adapter.status(&creds(), &loose, &options).await.unwrap().state.as_str(), "error");
    assert_eq!(adapter.status(&creds(), &loose, &options).await.unwrap().state.as_str(), "gone");
    assert_eq!(replay.pending().len() + volume_only.pending().len(), 0);
    let empty_ref = reference(json!({ "zone": "fr-par-1" }));
    assert_rejects(adapter.status(&creds(), &empty_ref, &options).await, "instance reference has no serverId");
}

/// destroy: a loose volume's ref deletes the volume only
#[rt::test]
async fn destroy_a_loose_volumes_ref_deletes_the_volume_only() {
    let replay = replay_fetch(vec![delete_volume()]);
    let loose = reference(json!({ "zone": "fr-par-1", "volumeIds": [VOLUME_ID] }));
    scaleway_adapter().destroy(&creds(), &loose, &replay_options(&replay)).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
}

/// destroy: terminates a running server, then deletes its detached block volume
#[rt::test]
async fn destroy_terminates_then_deletes_the_detached_volume() {
    let task = json!({ "task": { "id": "t", "description": "server_terminate", "status": "pending" } });
    let replay = replay_fetch(vec![
        get(server_url(), recorded("server-running")),
        post(action_url(), task).status(202),
        server_gone(),
        delete_volume(),
    ]);
    scaleway_adapter().destroy(&creds(), &ref_(), &replay_options(&replay)).await.unwrap();
    assert_same(replay.request(1).body, json!({ "action": "terminate" }));
    assert_eq!(replay.pending().len(), 0);
}

/// destroy: idempotent when the server and volume are already gone; volumes found on the server are deleted too
#[rt::test]
async fn destroy_is_idempotent_and_deletes_volumes_found_on_the_server() {
    let gone = replay_fetch(vec![server_gone(), route("DELETE", volume_url(), volume_missing()).status(404)]);
    scaleway_adapter().destroy(&creds(), &ref_(), &replay_options(&gone)).await.unwrap();
    assert_eq!(gone.pending().len(), 0);

    // A ref without volume ids (e.g. from an older record) still cleans the volume the server reports.
    let stopped = replay_fetch(vec![
        get(server_url(), recorded("create-server")),
        empty("DELETE", server_url(), 204),
        server_gone(),
        delete_volume(),
    ]);
    let options = replay_options(&stopped);
    let old = reference(json!({ "serverId": SERVER_ID, "zone": "fr-par-1" }));
    scaleway_adapter().destroy(&creds(), &old, &options).await.unwrap();
    assert_eq!(stopped.pending().len(), 0);

    let no_zone = reference(json!({ "serverId": SERVER_ID }));
    assert_rejects(scaleway_adapter().destroy(&creds(), &no_zone, &options).await, "instance reference has no zone");
}

/// listManaged: lists the orquester-box tag in every zone of the project, and tagged volumes no server holds
#[rt::test]
async fn list_managed_every_zone_and_loose_volumes() {
    let loose = json!({
        "id": "44444444-4444-4444-8444-444444444499",
        "name": "orq-1a2b3c4d-aabbccddeeff",
        "status": "available",
        "tags": ["orquester-box", "orquester-box=aabbccddeeff", "orquester-install=1a2b3c4d"],
        "zone": "fr-par-2",
        "created_at": "2026-10-19T20:00:00.000Z",
        "references": []
    });
    // Still attached (held by a listed server, or `in_use`): not loose.
    let mut held = loose.clone();
    let fields = json!({
        "id": VOLUME_ID, "name": format!("orq-{TEST_BOX_ID}"), "zone": "fr-par-1", "references": [{ "id": "r" }], "status": "in_use"
    });
    rt::json::spread(held.as_object_mut().unwrap(), &fields);
    let routes = ZONES.iter().flat_map(|zone| {
        let body = match *zone {
            "fr-par-1" | "nl-ams-1" => recorded(&format!("servers-managed-{zone}")),
            _ => recorded("servers-empty"),
        };
        let url = format!("{}/servers?tags=orquester-box&project={PROJECT}&page=1&per_page=100", zone_api(zone));
        let volumes = match *zone {
            "fr-par-2" => vec![loose.clone()],
            "fr-par-1" => vec![held.clone()],
            _ => vec![],
        };
        [servers_page(url, body), volumes_route(zone, volumes)]
    });
    let replay = replay_fetch(routes.collect());
    assert_same(
        scaleway_adapter().list_managed(&creds(), &replay_options(&replay)).await.unwrap(),
        json!([
            {
                "ref": ref_(),
                "name": format!("orq-{TEST_BOX_ID}"),
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:00:37.123Z",
                "state": "running"
            },
            {
                "ref": {
                    "serverId": "11111111-1111-4111-8111-111111111112",
                    "zone": "nl-ams-1",
                    "volumeIds": ["44444444-4444-4444-8444-444444444445"]
                },
                "name": "orq-ffeeddccbbaa",
                "boxId": "ffeeddccbbaa",
                "createdAt": "2026-10-19T21:12:00.000Z",
                "state": "pending"
            },
            {
                "ref": { "zone": "fr-par-2", "volumeIds": [loose["id"]] },
                "name": loose["name"],
                "boxId": "aabbccddeeff",
                "createdAt": "2026-10-19T20:00:00.000Z",
                "state": "error"
            }
        ]),
    );
    assert_eq!(replay.pending().len(), 0);
}
