//! Port of apps/daemon/src/boxes/providers/upcloud.test.ts
//!
//! Expected USD examples are fixed to the captured catalog and bundled currency/licence assumptions.
use super::super::vm_providers::vm_test_support::{get, *};
use super::*;

const SERVER_ID: &str = "00111111-1111-4111-8111-111111111101";
const UBUNTU_2404: &str = "01000000-0000-4000-8000-000030240200";

fn token() -> ProviderCredentials {
    credentials(&[("token", "ucat_01TESTTOKEN0000000000000000")])
}
fn recorded(name: &str) -> Value {
    fixture("upcloud", name)
}
fn read(path: &str, name: &str) -> ReplayRoute {
    get(format!("{API}{path}"), recorded(name))
}
fn server_url() -> String {
    format!("{API}/server/{SERVER_ID}")
}
fn server_ref() -> ProviderInstanceRef {
    reference(json!({ "serverUuid": SERVER_ID, "zone": "de-fra1" }))
}
/// The started server, in another state.
fn in_state(state: &str) -> ReplayRoute {
    get(server_url(), with(&recorded("server-started"), &["server", "state"], state))
}
fn create_routes() -> Vec<ReplayRoute> {
    vec![read("/plan", "plans"), read("/storage/template", "templates"), read("/price?zone=de-fra1", "prices-fra")]
}
fn created() -> Replay {
    let mut routes = create_routes();
    routes.push(post(format!("{API}/server"), recorded("create-server")).status(202));
    replay_fetch(routes)
}

/// validate: bearer token or Basic subaccount; a message for bad or missing credentials
#[rt::test]
async fn validate_takes_a_token_or_a_subaccount() {
    let replay = replay_fetch(vec![read("/account", "account").times(2.0), read("/account", "error-unauthorized").status(401)]);
    let (adapter, options) = (upcloud_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&token(), &options).await.unwrap(), Ok(()));
    assert_eq!(replay.request(0).headers["authorization"], "Bearer ucat_01TESTTOKEN0000000000000000");

    let subaccount = credentials(&[("username", "orq-api"), ("password", "pw-123"), ("token", " ")]);
    assert_eq!(adapter.validate(&subaccount, &options).await.unwrap(), Ok(()));
    assert_eq!(replay.request(1).headers["authorization"], format!("Basic {}", rt::base64::encode("orq-api:pw-123")));

    let bad = refusal(adapter.validate(&credentials(&[("token", "ucat_wrong")]), &options).await);
    assert!(bad.starts_with("UpCloud: Authentication failed using the given username and password."), "{bad}");
    assert!(!bad.contains("ucat_wrong"), "{bad}");

    let missing = refusal(adapter.validate(&credentials(&[("username", "orq-api")]), &options).await);
    assert_eq!(missing, "UpCloud: an API token, or a username and password, is missing");
    assert_eq!(replay.requests.borrow().len(), 3);
}

/// offers: current non-GPU plans priced per zone, Cloud Native with its disk, Linux templates
#[rt::test]
async fn offers_plans_priced_per_zone() {
    let replay =
        replay_fetch(vec![read("/plan", "plans"), read("/price", "prices"), read("/zone", "zones"), read("/storage/template", "templates")]);
    let offers = upcloud_adapter().offers(&token(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");
    // No 512 MB starter, no plan out of offering, no GPU plan; 1xCPU-1GB costs more in New York.
    let shown: Vec<_> = offers.sizes.iter().map(|size| (&size.id, size.hourly_usd, &size.regions)).collect();
    assert_same(
        shown,
        json!([
            ["DEV-1xCPU-2GB", 0.006, ["de-fra1", "fi-hel1", "us-nyc1"]],
            ["1xCPU-1GB", 0.0086, ["de-fra1", "fi-hel1"]],
            ["1xCPU-1GB@us-nyc1", 0.0104, ["us-nyc1"]],
            ["2xCPU-4GB", 0.0345, ["de-fra1", "fi-hel1", "us-nyc1"]],
            // 2.0833 ¢/h plan + 40 GiB × 0.028 ¢ per GiB-hour of MaxIOPS storage; not sold in New York.
            ["CLOUDNATIVE-2xCPU-8GB", 0.0372, ["de-fra1", "fi-hel1"]]
        ]),
    );
    let cloud_native = offers.sizes.last().unwrap();
    assert_eq!(cloud_native.label, "CLOUDNATIVE-2xCPU-8GB Cloud Native — 2 vCPU, 8 GB");
    assert_eq!(cloud_native.disk_gb, Some(40.0));
    assert_eq!(offers.sizes[1].disk_gb, Some(25.0));
    assert_eq!(offers.sizes[1].gpu, None);
    // Public zones that sell something; London has no prices here, the private cloud is not public.
    assert_same(
        &offers.regions,
        json!([
            { "id": "de-fra1", "label": "Frankfurt #1 (de-fra1)", "country": "DE" },
            { "id": "fi-hel1", "label": "Helsinki #1 (fi-hel1)", "country": "FI" },
            { "id": "us-nyc1", "label": "New York #1 (us-nyc1)", "country": "US" }
        ]),
    );
    assert_eq!(
        image_labels(&offers),
        [
            "Ubuntu Server 24.04 LTS (Noble Numbat)",
            "Ubuntu Server 26.04 LTS (Resolute Raccoon)",
            "Ubuntu Server 22.04 LTS (Jammy Jellyfish)",
            "Debian GNU/Linux 13 (Trixie)",
            "Debian GNU/Linux 12 (Bookworm)"
        ]
    );
    assert_eq!(offers.images[0].id, UBUNTU_2404);
}

/// offers: USD accounts are not converted; Windows is refused
#[rt::test]
async fn offers_do_not_convert_usd() {
    let replay = replay_fetch(vec![
        read("/plan", "plans"),
        get(format!("{API}/price"), with(&recorded("prices"), &["prices", "currency"], "USD")),
        read("/zone", "zones"),
        read("/storage/template", "templates"),
    ]);
    let offers = upcloud_adapter().offers(&token(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.sizes.iter().find(|size| size.id == "2xCPU-4GB").unwrap().hourly_usd, Some(0.0298));
    let options = replay_options(&replay_fetch(vec![]));
    assert_rejects(upcloud_adapter().offers(&token(), BoxKind::Windows, &options).await, "does not rent windows");
}

/// create: one POST with title, labels, cloud-init, metadata and the throwaway SSH key
#[rt::test]
async fn create_posts_once() {
    let replay = created();
    let request = test_create_request("1xCPU-1GB", "de-fra1");
    let result = upcloud_adapter().create(&token(), &request, &replay_options(&replay)).await.unwrap();

    assert_eq!(replay.count("POST"), 1);
    assert_eq!(replay.last().method, "POST", "every read comes before the create");
    let name = format!("orq-{TEST_BOX_ID}");
    assert_same(
        replay.posted(),
        json!({
            "server": {
                "zone": "de-fra1",
                "title": name,
                "hostname": name,
                "plan": "1xCPU-1GB",
                "labels": { "label": [{ "key": "orquester-box", "value": TEST_BOX_ID }] },
                "metadata": "yes",
                "user_data": request.bootstrap.cloud_init,
                "login_user": { "create_password": "no", "ssh_keys": { "ssh_key": [request.ssh_public_key] } },
                "password_delivery": "none",
                "simple_backup": "no",
                "storage_devices": {
                    "storage_device": [{ "action": "clone", "storage": UBUNTU_2404, "title": format!("{name}-disk"), "size": 25 }]
                },
                "networking": {
                    "interfaces": {
                        "interface": [
                            { "type": "public", "ip_addresses": { "ip_address": [{ "family": "IPv4" }] } },
                            { "type": "public", "ip_addresses": { "ip_address": [{ "family": "IPv6" }] } }
                        ]
                    }
                }
            }
        }),
    );
    assert_same(&result.ref_, json!({ "serverUuid": SERVER_ID, "zone": "de-fra1" }));
    assert_eq!(result.hourly_usd, Some(0.0086));
    assert_eq!(result.windows_password, None);
}

/// Not in the TS suite: a template listed without a uuid sends no `storage`, not a null one.
#[rt::test]
async fn create_leaves_out_a_uuid_the_listing_lacks() {
    let mut routes = create_routes();
    for entry in routes[1].body.as_mut().unwrap()["storages"]["storage"].as_array_mut().unwrap() {
        entry.as_object_mut().unwrap().shift_remove("uuid");
    }
    routes.push(post(format!("{API}/server"), recorded("create-server")).status(202));
    let replay = replay_fetch(routes);
    upcloud_adapter().create(&token(), &test_create_request("1xCPU-1GB", "de-fra1"), &replay_options(&replay)).await.unwrap();
    let disk = json!({ "action": "clone", "title": format!("orq-{TEST_BOX_ID}-disk"), "size": 25 });
    assert_same(&replay.posted()["server"]["storage_devices"]["storage_device"], json!([disk]));
}

/// create: a regional Cloud Native size gets its own MaxIOPS disk and the chosen template
#[rt::test]
async fn create_cloud_native_with_its_own_disk() {
    let replay = created();
    let debian = "01000000-0000-4000-8000-000020080100";
    let request = ProviderCreateRequest { image: Some(debian.into()), ..test_create_request("CLOUDNATIVE-2xCPU-8GB@de-fra1", "de-fra1") };
    let result = upcloud_adapter().create(&token(), &request, &replay_options(&replay)).await.unwrap();
    let server = replay.posted()["server"].clone();
    assert_eq!(server["plan"], "CLOUDNATIVE-2xCPU-8GB");
    let disk = json!({ "action": "clone", "storage": debian, "title": format!("orq-{TEST_BOX_ID}-disk"), "size": 40, "tier": "maxiops" });
    assert_same(&server["storage_devices"], json!({ "storage_device": [disk] }));
    assert_eq!(result.hourly_usd, Some(0.0372));
}

/// create: a 5xx on the create is never retried; unknown plans and templates fail before it
#[rt::test]
async fn a_failed_create_is_not_retried() {
    let mut routes = create_routes();
    routes.push(post(format!("{API}/server"), recorded("error-unavailable")).status(503).times(2.0));
    let replay = replay_fetch(routes);
    let error = http_error(upcloud_adapter().create(&token(), &test_create_request("1xCPU-1GB", "de-fra1"), &replay_options(&replay)).await);
    assert_eq!((error.status, error.message.as_str()), (503, "UpCloud: The API service is not in use because of maintenance."));
    assert_eq!(replay.count("POST"), 1);

    let reads = replay_fetch([create_routes(), create_routes()].concat());
    let options = replay_options(&reads);
    let no_plan = upcloud_adapter().create(&token(), &test_create_request("GPU-8xCPU-64GB-1xL40S", "de-fra1"), &options).await;
    assert_rejects(no_plan, "UpCloud: no plan GPU-8xCPU-64GB-1xL40S");
    let windows = "01000000-0000-4000-8000-000010080300";
    let request = ProviderCreateRequest { image: Some(windows.into()), ..test_create_request("1xCPU-1GB", "de-fra1") };
    let no_template = upcloud_adapter().create(&token(), &request, &options).await;
    assert_rejects(no_template, &format!("UpCloud: no Linux template {windows}"));
    assert_eq!(reads.count("POST"), 0);
}

/// status: maps server states, 404 is gone, 429 is retried
#[rt::test]
async fn status_maps_states() {
    let replay = replay_fetch(vec![
        get(server_url(), recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(server_url(), recorded("server-started")),
        in_state("maintenance"),
        in_state("stopped"),
        in_state("error"),
        in_state("something-new"),
        get(server_url(), recorded("error-not-found")).status(404),
    ]);
    let (adapter, options, token, ref_) = (upcloud_adapter(), replay_options(&replay), token(), server_ref());
    let read = async || adapter.status(&token, &ref_, &options).await.unwrap();
    assert_same(read().await, status("running", json!(null), json!("203.0.113.30")));
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    let stopped = read().await;
    assert_eq!((stopped.state, stopped.detail.as_deref()), (ProviderInstanceState::Stopped, Some("UpCloud reports the server stopped")));
    assert_eq!(read().await.state, ProviderInstanceState::Error);
    // A state the adapter does not know is transient (pending), never a failure that destroys the box.
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    assert_same(read().await, status("gone", json!("The server no longer exists in UpCloud"), json!(null)));
    assert_eq!(replay.pending().len(), 0);
}

/// destroy: hard stop, poll until stopped, then delete the server with its storage
#[rt::test]
async fn destroy_stops_then_deletes() {
    UPCLOUD_TIMING.with(|timing| timing.poll_ms.set(0));
    let stop_url = format!("{}/stop", server_url());
    let replay = replay_fetch(vec![
        // Still being created: a stop is refused, the next poll tries again.
        in_state("maintenance"),
        in_state("started"),
        post(&stop_url, recorded("error-state-illegal")).status(409),
        in_state("started"),
        post(&stop_url, recorded("stop-server")),
        in_state("stopped"),
        empty("DELETE", format!("{}?storages=1&backups=delete", server_url()), 204),
    ]);
    upcloud_adapter().destroy(&token(), &server_ref(), &replay_options(&replay)).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    assert_same(replay.posted(), json!({ "stop_server": { "stop_type": "hard" } }));
    let methods: Vec<String> = replay.requests.borrow().iter().map(|entry| entry.method.clone()).collect();
    assert_eq!(methods, ["GET", "GET", "POST", "GET", "POST", "GET", "DELETE"]);
}

/// destroy: idempotent when the server is already gone, and gives up after its deadline
#[rt::test]
async fn destroy_is_idempotent_and_gives_up() {
    UPCLOUD_TIMING.with(|timing| timing.poll_ms.set(0));
    let gone = replay_fetch(vec![
        get(server_url(), recorded("error-not-found")).status(404),
        in_state("stopped"),
        route("DELETE", format!("{}?storages=1&backups=delete", server_url()), recorded("error-not-found")).status(404),
    ]);
    let adapter = upcloud_adapter();
    let options = replay_options(&gone);
    adapter.destroy(&token(), &server_ref(), &options).await.unwrap();
    adapter.destroy(&token(), &server_ref(), &options).await.unwrap();
    assert_eq!(gone.pending().len(), 0);

    let deadline = UPCLOUD_TIMING.with(|timing| timing.destroy_deadline_ms.replace(0));
    let stuck = replay_fetch(vec![in_state("maintenance")]);
    let result = adapter.destroy(&token(), &server_ref(), &replay_options(&stuck)).await;
    UPCLOUD_TIMING.with(|timing| timing.destroy_deadline_ms.set(deadline));
    assert_rejects(result, &format!("UpCloud: the server {SERVER_ID} did not stop in time (state maintenance)"));
    let result = adapter.destroy(&token(), &reference(json!({})), &replay_options(&gone)).await;
    assert_rejects(result, "instance reference has no serverUuid");
}

/// listManaged: the label filter, paged
#[rt::test]
async fn list_managed_pages_the_label_filter() {
    let servers = recorded("servers-managed")["servers"]["server"].as_array().unwrap().clone();
    let page = |offset: usize, servers: Vec<Value>| {
        get(format!("{API}/server?label=orquester-box&limit=100&offset={offset}"), json!({ "servers": { "server": servers } }))
    };
    let replay = replay_fetch(vec![page(0, vec![servers[0].clone(); 100]), page(100, servers[1..].to_vec())]);
    let list = upcloud_adapter().list_managed(&token(), &replay_options(&replay)).await.unwrap();
    assert_eq!(list.len(), 101);
    assert_same(
        &list[0],
        json!({
            "ref": { "serverUuid": SERVER_ID, "zone": "de-fra1" },
            "name": format!("orq-{TEST_BOX_ID}"),
            "boxId": TEST_BOX_ID,
            "createdAt": "2026-10-19T23:00:37.000Z",
            "state": "running"
        }),
    );
    assert_same(
        &list[100],
        json!({
            "ref": { "serverUuid": "00111111-1111-4111-8111-111111111102", "zone": "fi-hel1" },
            "name": "orq-ffeeddccbbaa",
            "boxId": "ffeeddccbbaa",
            "createdAt": "2026-10-19T21:12:00.000Z",
            "state": "pending"
        }),
    );
}
