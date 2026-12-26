//! Port of apps/daemon/src/boxes/providers/vultr.test.ts
//!
//! Expected USD examples are fixed to the captured catalog and bundled currency/licence assumptions.
use super::vm_test_support::*;
use orq_boxes_1::boxes::contracts::{BoxBootstrap, ProviderCredentials};
use orq_boxes_providers_1::boxes::providers::vultr::{vultr_adapter, vultr_windows_boot_script};

const API: &str = "https://api.vultr.com/v2";
const INSTANCE_ID: &str = "11111111-2222-4333-8444-555555555555";
const SCRIPT_ID: &str = "66666666-7777-4888-8999-aaaaaaaaaaaa";
const MARKER: &str = "#ORQ-POWERSHELL-BEGIN";

fn api_key() -> ProviderCredentials {
    credentials(&[("apiKey", "vultr-test-key")])
}
fn recorded(name: &str) -> Value {
    fixture("vultr", name)
}
fn instance_url() -> String {
    format!("{API}/instances/{INSTANCE_ID}")
}
fn plans() -> ReplayRoute {
    get(format!("{API}/plans?per_page=500"), recorded("plans"))
}
fn os() -> ReplayRoute {
    get(format!("{API}/os?per_page=500"), recorded("os"))
}
fn read_routes() -> Vec<ReplayRoute> {
    vec![plans(), get(format!("{API}/regions?per_page=500"), recorded("regions")), os()]
}
fn create_script() -> ReplayRoute {
    post(format!("{API}/startup-scripts"), recorded("create-startup-script")).status(201)
}
fn windows_request() -> ProviderCreateRequest {
    ProviderCreateRequest { kind: BoxKind::Windows, image: Some("501".into()), ..test_create_request("vc2-2c-4gb", "ewr") }
}
fn decoded(value: &Value) -> String {
    String::from_utf8(rt::base64::decode(value.as_str().unwrap())).unwrap()
}

/// validate: ok with a working key, the provider's message for a bad one
#[rt::test]
async fn validate_tells_a_working_key() {
    let url = format!("{API}/instances?per_page=1");
    let replay = replay_fetch(vec![get(&url, recorded("instances-empty")), get(&url, recorded("error-unauthorized")).status(401)]);
    let (adapter, options) = (vultr_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&api_key(), &options).await.unwrap(), Ok(()));
    assert_eq!(replay.request(0).headers["authorization"], "Bearer vultr-test-key");
    let bad = refusal(adapter.validate(&credentials(&[("apiKey", "nope")]), &options).await);
    assert_eq!(bad, "Vultr: Invalid API token. (check the key and its permissions)");
    assert_eq!(refusal(adapter.validate(&credentials(&[("apiKey", "  ")]), &options).await), "Vultr: API key is missing");
}

/// offers linux: live plan prices, no GPU, IPv6-only or sub-1 GB plans
#[rt::test]
async fn offers_linux_live_plan_prices() {
    let replay = replay_fetch(read_routes());
    let offers = vultr_adapter().offers(&api_key(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");
    assert_eq!(size_ids(&offers), ["vc2-1c-1gb", "vhf-1c-1gb", "vc2-1c-2gb", "vc2-2c-4gb", "vhp-2c-4gb-amd"]);
    assert_same(
        &offers.sizes[0],
        json!({
            "id": "vc2-1c-1gb",
            "label": "vc2-1c-1gb — 1 vCPU, 1 GB",
            "vcpu": 1,
            "ramGb": 1,
            "diskGb": 25,
            "gpu": null,
            "hourlyUsd": 0.007,
            "regions": ["ewr", "ams", "fra", "nrt"]
        }),
    );
    // Only regions some offered plan can use (Honolulu has none of them).
    assert_eq!(region_ids(&offers), ["ams", "ewr", "fra", "nrt"]);
    assert_same(&offers.regions[1], json!({ "id": "ewr", "label": "New Jersey (ewr)", "country": "US" }));
    // Ubuntu 24.04 first; LTS and Debian only (no interim 26.10, no Fedora).
    assert_eq!(
        image_labels(&offers),
        ["Ubuntu 24.04 LTS x64", "Ubuntu 26.04 LTS x64", "Ubuntu 22.04 LTS x64", "Debian 13 x64 (trixie)", "Debian 12 x64 (bookworm)"]
    );
    assert_eq!(offers.images[0].id, "2284");
}

/// offers windows: 2 GB minimum and the per-vCPU licence fee from the price table
#[rt::test]
async fn offers_windows_with_the_licence_fee() {
    let replay = replay_fetch(read_routes());
    let options = replay_options(&replay);
    let offers = vultr_adapter().offers(&api_key(), BoxKind::Windows, &options).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "table");
    assert_eq!(size_ids(&offers), ["vc2-1c-2gb", "vc2-2c-4gb", "vhp-2c-4gb-amd"]);
    assert_eq!(offers.sizes.iter().find(|size| size.id == "vc2-2c-4gb").unwrap().hourly_usd, Some(0.0708));
    assert_eq!(offers.images[0].label, "Windows 2022 Standard x64");
    assert!(offers.images.iter().all(|image| image.label.starts_with("Windows")));
    assert_rejects(vultr_adapter().offers(&api_key(), BoxKind::LinuxGpu, &options).await, "does not rent linux-gpu");
}

/// create linux: tags, label, base64 cloud-init, one POST
#[rt::test]
async fn create_linux_posts_once() {
    let replay = replay_fetch(vec![os(), plans(), post(format!("{API}/instances"), recorded("create-instance")).status(202)]);
    let request = test_create_request("vc2-1c-1gb", "ewr");
    let result = vultr_adapter().create(&api_key(), &request, &replay_options(&replay)).await.unwrap();
    let mut body = replay.posted();
    let user_data = body.as_object_mut().unwrap().remove("user_data").unwrap();
    let name = format!("orq-{TEST_BOX_ID}");
    assert_same(
        body,
        json!({
            "region": "ewr",
            "plan": "vc2-1c-1gb",
            "os_id": 2284,
            "label": name,
            "hostname": name,
            "tags": ["orquester-box", format!("orquester-box={TEST_BOX_ID}")],
            "enable_ipv6": true,
            "backups": "disabled",
            "activation_email": false
        }),
    );
    assert_eq!(decoded(&user_data), test_bootstrap().cloud_init);
    assert_same(result, json!({ "ref": { "instanceId": INSTANCE_ID }, "hourlyUsd": 0.007 }));
}

/// create windows: a boot script carrying the PowerShell bootstrap, the Administrator password kept
#[rt::test]
async fn create_windows_with_a_boot_script() {
    let replay = replay_fetch(vec![
        plans(),
        create_script(),
        post(format!("{API}/instances"), recorded("create-instance-windows")).status(202),
    ]);
    let request = windows_request();
    let result = vultr_adapter().create(&api_key(), &request, &replay_options(&replay)).await.unwrap();

    let posts: Vec<Value> = replay.requests.borrow().iter().filter(|entry| entry.method == "POST").map(|entry| entry.body.clone()).collect();
    let [script, body] = posts.as_slice() else { panic!("{} POSTs", posts.len()) };
    assert_eq!(script["name"], format!("orq-{TEST_BOX_ID}"));
    assert_eq!(script["type"], "boot");
    let text = decoded(&script["script"]);
    assert_eq!(text, vultr_windows_boot_script(&request.bootstrap));
    assert!(text.ends_with(&format!("{MARKER}\r\n{}", request.bootstrap.powershell_script)));

    assert_eq!(body["os_id"], 501);
    assert_eq!(body["script_id"], SCRIPT_ID);
    assert_eq!(body.get("user_data"), None);
    assert_eq!(body["hostname"], format!("orq-{TEST_BOX_ID}")[..15]);
    assert_same(&result.ref_, json!({ "instanceId": INSTANCE_ID, "startupScriptId": SCRIPT_ID }));
    assert_eq!(result.windows_password.as_deref(), Some("REDACTED"));
    assert_eq!(result.hourly_usd, Some(0.0708));
}

/// create windows: the boot script is removed when the instance create fails, and the create is not retried
#[rt::test]
async fn a_failed_windows_create_removes_the_boot_script() {
    let refused = json!({ "error": "Server add failed: plan not available in region", "status": 500 });
    let replay = replay_fetch(vec![
        plans(),
        create_script(),
        post(format!("{API}/instances"), refused).status(500).times(2.0),
        empty("DELETE", format!("{API}/startup-scripts/{SCRIPT_ID}"), 204),
    ]);
    let error = http_error(vultr_adapter().create(&api_key(), &windows_request(), &replay_options(&replay)).await);
    assert_eq!(error.message, "Vultr: Server add failed: plan not available in region");
    let creates = replay.requests.borrow().iter().filter(|entry| entry.method == "POST" && entry.url.ends_with("/instances")).count();
    assert_eq!(creates, 1);
    assert_eq!(replay.pending().len(), 1, "the second create answer was never needed");
}

/// vultrWindowsBootScript: cmd hands the rest of the file to PowerShell untouched
#[test]
fn the_boot_script_hands_the_file_to_powershell() {
    let bootstrap = BoxBootstrap { powershell_script: "$x = '100%'; Write-Output \"a & b | c\"\n".into(), ..test_bootstrap() };
    let script = vultr_windows_boot_script(&bootstrap);
    let lines: Vec<&str> = script.split("\r\n").collect();
    assert_eq!(lines[0], "@echo off");
    assert!(lines[1].starts_with("powershell.exe -NoProfile -ExecutionPolicy Bypass -Command \""), "{}", lines[1]);
    // Only one literal marker line: the command builds its marker from pieces.
    let parts: Vec<&str> = script.split(MARKER).collect();
    assert_eq!(parts.len(), 2);
    assert_eq!(lines[2], "exit /b %ERRORLEVEL%");
    assert_eq!(parts[1], format!("\r\n{}", bootstrap.powershell_script));
}

/// status: installing reads as pending, 404 as gone, 429 retried
#[rt::test]
async fn status_reads_installing_as_pending() {
    let url = instance_url();
    let replay = replay_fetch(vec![
        get(&url, recorded("instance-installing")),
        get(&url, json!({ "error": "Rate limit reached", "status": 429 })).status(429).header("retry-after", "0"),
        get(&url, recorded("instance-running")),
        get(&url, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options, api_key) = (vultr_adapter(), replay_options(&replay), api_key());
    let ref_ = reference(json!({ "instanceId": INSTANCE_ID }));
    let read = async || adapter.status(&api_key, &ref_, &options).await.unwrap();
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    assert_same(read().await, status("running", json!(null), json!("203.0.113.20")));
    assert_eq!(read().await.state, ProviderInstanceState::Gone);
}

/// status: a stopped or suspended instance reads as stopped
#[rt::test]
async fn status_reads_stopped_and_suspended() {
    let (url, running) = (instance_url(), recorded("instance-running"));
    let replay = replay_fetch(vec![
        get(&url, with(&running, &["instance", "power_status"], "stopped")),
        get(&url, with(&running, &["instance", "status"], "suspended")),
        get(&url, with(&running, &["instance", "status"], "something-new")),
    ]);
    let (adapter, options, api_key) = (vultr_adapter(), replay_options(&replay), api_key());
    let ref_ = reference(json!({ "instanceId": INSTANCE_ID }));
    let read = async || adapter.status(&api_key, &ref_, &options).await.unwrap();
    let stopped = read().await;
    assert_eq!(stopped.state, ProviderInstanceState::Stopped);
    assert_eq!(stopped.detail.as_deref(), Some("Vultr reports the instance active, power stopped"));
    assert_eq!(read().await.state, ProviderInstanceState::Stopped);
    // A state the adapter does not know is transient (pending), never a failure that destroys the box.
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
}

/// destroy: deletes the instance and its boot script, idempotently
#[rt::test]
async fn destroy_is_idempotent() {
    let script_url = format!("{API}/startup-scripts/{SCRIPT_ID}");
    let replay = replay_fetch(vec![
        empty("DELETE", instance_url(), 204),
        empty("DELETE", &script_url, 204),
        route("DELETE", instance_url(), recorded("error-not-found")).status(404),
        route("DELETE", &script_url, json!({ "error": "Startup script not found", "status": 404 })).status(404),
    ]);
    let (adapter, options) = (vultr_adapter(), replay_options(&replay));
    let ref_ = reference(json!({ "instanceId": INSTANCE_ID, "startupScriptId": SCRIPT_ID }));
    adapter.destroy(&api_key(), &ref_, &options).await.unwrap();
    adapter.destroy(&api_key(), &ref_, &options).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
}

/// listManaged: tagged or orq- labelled instances, with the boot script of Windows boxes
#[rt::test]
async fn list_managed_by_tag_or_label() {
    let tagged = recorded("instances-managed")["instances"][0].clone();
    let changed = |fields: Value| {
        let mut instance = tagged.clone();
        rt::json::spread(instance.as_object_mut().unwrap(), &fields);
        instance
    };
    let windows = changed(json!({
        "id": "22222222-3333-4444-8555-666666666666", "label": "orq-ffeeddccbbaa", "tags": [], "os": "Windows 2022 Standard x64"
    }));
    let foreign = changed(json!({ "id": "33333333-4444-4555-8666-777777777777", "label": "my-own-server", "tags": ["web"] }));
    let meta = |total: i64, next: &str| json!({ "total": total, "links": { "next": next, "prev": "" } });
    let replay = replay_fetch(vec![
        get(format!("{API}/instances?per_page=500"), json!({ "instances": [tagged, windows], "meta": meta(3, "cursor-2") })),
        get(format!("{API}/instances?per_page=500&cursor=cursor-2"), json!({ "instances": [foreign], "meta": meta(3, "") })),
        get(
            format!("{API}/startup-scripts?per_page=500"),
            json!({ "startup_scripts": [{ "id": SCRIPT_ID, "name": "orq-ffeeddccbbaa", "type": "boot" }], "meta": meta(1, "") }),
        ),
    ]);
    let listed = vultr_adapter().list_managed(&api_key(), &replay_options(&replay)).await.unwrap();
    assert_same(
        listed,
        json!([
            {
                "ref": { "instanceId": INSTANCE_ID },
                "name": format!("orq-{TEST_BOX_ID}"),
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:06:41.000Z",
                "state": "running"
            },
            {
                "ref": { "instanceId": "22222222-3333-4444-8555-666666666666", "startupScriptId": SCRIPT_ID },
                "name": "orq-ffeeddccbbaa",
                "boxId": "ffeeddccbbaa",
                "createdAt": "2026-10-19T23:06:41.000Z",
                "state": "running"
            }
        ]),
    );
}
