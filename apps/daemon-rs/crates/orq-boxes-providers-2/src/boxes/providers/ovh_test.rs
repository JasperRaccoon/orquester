//! Port of apps/daemon/src/boxes/providers/ovh.test.ts
//!
//! Expected USD examples are fixed to the captured catalog and bundled currency/licence assumptions.
use super::super::fixtures::vm_replay::RecordedRequest;
use super::super::vm_providers::vm_test_support::*;
use super::{OvhSignatureInput, ovh_adapter, ovh_signature};
use orq_boxes_1::boxes::contracts::ProviderCredentials;
use rt::uri::encode_uri_component;

const API: &str = "https://eu.api.ovh.com/1.0";
const PROJECT: &str = "11111111111111111111111111111111";
const P: &str = "https://eu.api.ovh.com/1.0/cloud/project/11111111111111111111111111111111";
const SERVER_TIME: &str = "1792368000";
const SSH_KEY_ID: &str = "b3JxLTBhMWIyYzNkNGU1Zg==";
const INSTANCE_ID: &str = "22222222-2222-4222-8222-222222222201";
const APPLICATION_KEY: &str = "ak-test-0001";
const APPLICATION_SECRET: &str = "as-test-secret";
const CONSUMER_KEY: &str = "ck-test-secret";

fn without_project() -> ProviderCredentials {
    credentials(&[("applicationKey", APPLICATION_KEY), ("applicationSecret", APPLICATION_SECRET), ("consumerKey", CONSUMER_KEY)])
}
/// `{ ...credentials, [id]: value }`.
fn creds_with(id: &str, value: &str) -> ProviderCredentials {
    let mut all = without_project();
    all.insert("projectId".into(), PROJECT.into());
    all.insert(id.into(), value.into());
    all
}
fn creds() -> ProviderCredentials {
    creds_with("projectId", PROJECT)
}
fn recorded(name: &str) -> Value {
    fixture("ovh", name)
}
/// `<P><path>`.
fn p(path: &str) -> String {
    format!("{P}{path}")
}
fn key_url() -> String {
    p(&format!("/sshkey/{}", encode_uri_component(SSH_KEY_ID)))
}
fn auth_time() -> ReplayRoute {
    get(format!("{API}/auth/time"), recorded("auth-time")).times(f64::INFINITY)
}
fn catalog_route() -> ReplayRoute {
    get(format!("{API}/order/catalog/public/cloud?ovhSubsidiary=FR"), recorded("catalog"))
}
/// The entries of a fixture list in a region.
fn in_region(name: &str, region: &str) -> Value {
    let mut entries = recorded(name);
    entries.as_array_mut().unwrap().retain(|entry| entry["region"] == region);
    entries
}
fn offers_routes(os: &str) -> Vec<ReplayRoute> {
    let images = get(p(&format!("/image?osType={os}")), recorded(&format!("images-{os}")));
    vec![auth_time(), get(p("/flavor"), recorded("flavors")), images, catalog_route()]
}
fn create_reads(os: &str, region: &str) -> Vec<ReplayRoute> {
    vec![
        auth_time(),
        get(p(&format!("/flavor?region={region}")), in_region("flavors", region)),
        get(p(&format!("/image?osType={os}&region={region}")), in_region(&format!("images-{os}"), region)),
        catalog_route(),
    ]
}
fn create_key() -> ReplayRoute {
    post(p("/sshkey"), recorded("sshkey-created"))
}
fn ref_() -> ProviderInstanceRef {
    reference(json!({ "projectId": PROJECT, "instanceId": INSTANCE_ID, "region": "GRA11", "sshKeyId": SSH_KEY_ID }))
}

/// The local clock stands still, a day ahead of the API's ([`SERVER_TIME`]).
fn stop_the_clock() {
    rt::time::mock_now(rt::date::parse_ms("2026-10-20T12:00:00Z").unwrap());
}

/// The request carries the application and consumer keys and a signature over exactly what was sent.
#[track_caller]
fn assert_signed(request: &RecordedRequest) {
    assert_eq!(request.headers["x-ovh-application"], APPLICATION_KEY);
    assert_eq!(request.headers["x-ovh-consumer"], CONSUMER_KEY);
    let timestamp = &request.headers["x-ovh-timestamp"];
    assert_eq!(timestamp, SERVER_TIME, "the API clock, not the local one");
    let expected = ovh_signature(OvhSignatureInput {
        application_secret: APPLICATION_SECRET,
        consumer_key: CONSUMER_KEY,
        method: &request.method,
        url: &request.url,
        body: request.raw_body.as_deref().unwrap_or(""),
        timestamp,
    });
    assert_eq!(request.headers["x-ovh-signature"], expected);
    assert!(!request.headers.values().any(|value| value.contains(APPLICATION_SECRET)));
}
/// The first recorded request `wanted` accepts.
fn find(replay: &Replay, wanted: impl Fn(&RecordedRequest) -> bool) -> Option<RecordedRequest> {
    replay.requests.borrow().iter().find(|entry| wanted(entry)).cloned()
}
fn of_method(replay: &Replay, method: &str) -> Vec<RecordedRequest> {
    replay.requests.borrow().iter().filter(|entry| entry.method == method).cloned().collect()
}
/// `[id, hourlyUsd, regions]` of every size.
fn priced(offers: &ProviderOffers) -> Value {
    offers.sizes.iter().map(|size| json!([size.id, size.hourly_usd, size.regions])).collect()
}

/// ovhSignature: $1$ + SHA-1 of secret+consumer+method+url+body+timestamp
#[test]
fn ovh_signature_is_sha1_of_the_joined_parts() {
    // Expected values computed independently with `printf '%s' '<AS>+<CK>+GET+<url>++1792368000' | sha1sum`.
    let sign = |method: &str, url: &str, body: &str| {
        ovh_signature(OvhSignatureInput {
            application_secret: "EgWIz07P0HYwtQDs",
            consumer_key: "MtSwSrPpNjqfVSmJhLbPyr2i45lSDRbC",
            method,
            url,
            body,
            timestamp: "1792368000",
        })
    };
    assert_eq!(sign("GET", "https://eu.api.ovh.com/1.0/cloud/project", ""), "$1$d7e9ed9a23b68bf9a3db70ffccc6e1bf21177f55");
    assert_eq!(sign("POST", &p("/sshkey"), r#"{"name":"orq-0a1b2c3d4e5f"}"#), "$1$c91b99ff47bfb3986596303001ea49118ac5b89f");
}

/// validate: ok with working keys, a message for bad, missing or malformed ones
#[rt::test(paused)]
async fn validate_tells_working_keys_from_bad_ones() {
    stop_the_clock();
    let replay =
        replay_fetch(vec![auth_time(), get(P, recorded("project")), get(P, recorded("error-invalid-credential")).status(403)]);
    let (adapter, options) = (ovh_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&creds(), &options).await.unwrap(), Ok(()));
    assert_eq!(replay.request(0).url, format!("{API}/auth/time"));
    // /auth/time is unauthenticated.
    assert_eq!(replay.request(0).headers.get("x-ovh-signature"), None);
    assert_signed(&replay.request(1));

    let bad = refusal(adapter.validate(&creds_with("consumerKey", "ck-wrong"), &options).await);
    assert!(bad.starts_with("OVHcloud: This credential is not valid (check the key"), "{bad}");
    assert!(!bad.contains("ck-wrong") && !bad.contains("as-test-secret"), "{bad}");

    let before = replay.requests.borrow().len();
    assert_eq!(refusal(adapter.validate(&creds_with("consumerKey", " "), &options).await), "OVHcloud: Consumer key is missing");
    assert_eq!(
        refusal(adapter.validate(&creds_with("endpoint", "ovh-asia"), &options).await),
        "OVHcloud: API endpoint must be ovh-eu, ovh-ca or ovh-us"
    );
    assert_eq!(replay.requests.borrow().len(), before);
}

/// validate: an empty project ID picks the account's only project, and asks when there are several
#[rt::test]
async fn validate_picks_the_accounts_only_project() {
    let projects = format!("{API}/cloud/project");
    let replay = replay_fetch(vec![
        auth_time(),
        get(&projects, recorded("projects")),
        get(P, recorded("project")),
        get(&projects, json!([PROJECT, "11111111111111111111111111111112"])),
    ]);
    let options = replay_options(&replay);
    assert_eq!(ovh_adapter().validate(&without_project(), &options).await.unwrap(), Ok(()));
    assert_eq!(
        refusal(ovh_adapter().validate(&without_project(), &options).await),
        "OVHcloud: the account has 2 Public Cloud projects: enter the project ID"
    );
    assert_eq!(replay.pending().len(), 0);
}

/// offers (linux): hourly flavors in stock, catalog prices from EUR, one offer per regional price
#[rt::test(paused)]
async fn offers_linux_one_offer_per_regional_price() {
    stop_the_clock();
    let replay = replay_fetch(offers_routes("linux"));
    let offers = ovh_adapter().offers(&creds(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");
    // The catalog is fetched unsigned; the project calls are signed.
    let catalog = find(&replay, |entry| entry.url.contains("/order/catalog")).unwrap();
    assert_eq!(catalog.headers.get("x-ovh-signature"), None);
    assert_signed(&find(&replay, |entry| entry.url == p("/flavor")).unwrap());

    // No GPU flavors, no bare metal, no monthly-only b2-15, no t1-45 without quota, d2-2 only where in stock.
    assert_same(
        priced(&offers),
        json!([
            ["d2-2", 0.0121, ["GRA11"]],
            ["b3-8", 0.0594, ["GRA11", "BHS5", "EU-WEST-PAR"]],
            ["b2-7", 0.0822, ["GRA11"]],
            ["b3-8@AF-NORTH-LZ-RBA-A", 0.1079, ["AF-NORTH-LZ-RBA-A"]]
        ]),
    );
    let b38 = &offers.sizes[1];
    assert_eq!(b38.label, "b3-8 — 2 vCPU, 8 GB");
    assert_eq!((b38.vcpu, b38.ram_gb, b38.disk_gb), (2.0, 8.0, Some(50.0)));
    assert!(b38.gpu.is_none());
    assert_eq!(offers.sizes.iter().find(|size| size.id == "b2-7").unwrap().ram_gb, 7.0);

    assert_same(
        &offers.regions,
        json!([
            { "id": "AF-NORTH-LZ-RBA-A", "label": "AF-NORTH-LZ-RBA-A", "country": null },
            { "id": "BHS5", "label": "Beauharnois (BHS5)", "country": "CA" },
            { "id": "EU-WEST-PAR", "label": "Paris (EU-WEST-PAR)", "country": "FR" },
            { "id": "GRA11", "label": "Gravelines (GRA11)", "country": "FR" }
        ]),
    );
    // Ubuntu 24.04 first, LTS only, then Debian; one entry per name across regions.
    assert_eq!(image_ids(&offers), ["Ubuntu 24.04", "Ubuntu 22.04", "Debian 13", "Debian 12"]);
}

/// offers (windows): Windows flavors with the licence — per vCore on b3, included in win-* plans
#[rt::test]
async fn offers_windows_flavors_with_the_licence() {
    let replay = replay_fetch(offers_routes("windows"));
    let offers = ovh_adapter().offers(&creds(), BoxKind::Windows, &replay_options(&replay)).await.unwrap();
    assert_same(priced(&offers), json!([["b3-8", 0.1399, ["GRA11"]], ["win-b2-7", 0.2212, ["GRA11"]]]));
    assert_eq!(region_ids(&offers), ["GRA11"]);
    assert_eq!(
        image_ids(&offers),
        [
            "Windows Server 2022 Standard (Desktop)",
            "Windows Server 2025 Standard (Desktop)",
            "Windows Server 2022 Standard (Core)",
            "Windows Server 2019 Standard (Desktop)"
        ]
    );
}

/// offers (GPU kinds): only GPU flavors, described from the catalog
#[rt::test]
async fn offers_gpu_kinds_only_gpu_flavors() {
    let linux = replay_fetch(offers_routes("linux"));
    let linux_gpu = ovh_adapter().offers(&creds(), BoxKind::LinuxGpu, &replay_options(&linux)).await.unwrap();
    // t1-45 has no quota left in the project: not offered.
    assert_same(
        &linux_gpu.sizes,
        json!([{
            "id": "l4-90",
            "label": "l4-90 — 22 vCPU, 90 GB, 1× L4 24 GB",
            "vcpu": 22,
            "ramGb": 90,
            "diskGb": 400,
            "gpu": { "model": "L4", "count": 1, "vramGb": 24 },
            "hourlyUsd": 0.87,
            "regions": ["GRA11"]
        }]),
    );

    let windows = replay_fetch(offers_routes("windows"));
    let windows_gpu = ovh_adapter().offers(&creds(), BoxKind::WindowsGpu, &replay_options(&windows)).await.unwrap();
    let rows: Vec<_> = windows_gpu.sizes.iter().map(|size| (size.id.as_str(), size.hourly_usd, size.gpu.as_ref().unwrap().model.as_str())).collect();
    assert_eq!(rows, [("win-l4-90", Some(1.7516), "L4")]);

    let none = replay_fetch(vec![]);
    assert_rejects(ovh_adapter().offers(&creds(), BoxKind::Macos, &replay_options(&none)).await, "does not rent macos");
}

/// offers (ovh-ca): the Canadian endpoint and catalog, CAD converted to USD
#[rt::test]
async fn offers_ovh_ca_converts_cad_to_usd() {
    let ca = "https://ca.api.ovh.com/1.0";
    let catalog = with(&recorded("catalog"), &["locale"], json!({ "currencyCode": "CAD", "subsidiary": "CA", "taxRate": 0 }));
    let replay = replay_fetch(vec![
        get(format!("{ca}/auth/time"), json!(1792368000)),
        get(format!("{ca}/cloud/project/{PROJECT}/flavor"), recorded("flavors")),
        get(format!("{ca}/cloud/project/{PROJECT}/image?osType=linux"), recorded("images-linux")),
        get(format!("{ca}/order/catalog/public/cloud?ovhSubsidiary=CA"), catalog),
    ]);
    let credentials = creds_with("endpoint", "OVH-CA");
    let offers = ovh_adapter().offers(&credentials, BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.sizes[0].hourly_usd, Some(0.0075));
    assert_eq!(replay.pending().len(), 0);
}

/// create (linux): registers the box's SSH key, then one POST with name, flavor, image and raw cloud-init
#[rt::test(paused)]
async fn create_linux_registers_the_key_then_posts_once() {
    stop_the_clock();
    let mut routes = create_reads("linux", "GRA11");
    routes.extend([create_key(), post(p("/instance"), recorded("instance-created"))]);
    let replay = replay_fetch(routes);
    let request = test_create_request("b3-8", "GRA11");
    let result = ovh_adapter().create(&creds(), &request, &replay_options(&replay)).await.unwrap();

    let posts = of_method(&replay, "POST");
    assert_eq!(posts.len(), 2);
    let name = format!("orq-{TEST_BOX_ID}");
    assert_same(&posts[0].body, json!({ "name": name, "publicKey": request.ssh_public_key }));
    assert_same(
        &posts[1].body,
        json!({
            "name": name,
            // The linux b3-8 in GRA11, and the Ubuntu 24.04 image for every flavor type (not the bare-metal one).
            "flavorId": "33333333-3333-4333-8333-333333333304",
            "imageId": "44444444-4444-4444-8444-444444444401",
            "region": "GRA11",
            "monthlyBilling": false,
            "userData": request.bootstrap.cloud_init,
            "sshKeyId": SSH_KEY_ID
        }),
    );
    for post in &posts {
        assert_eq!(post.headers["content-type"], "application/json");
        assert_signed(post);
    }
    assert_same(&result.ref_, Value::Object(ref_()));
    assert_eq!(result.hourly_usd, Some(0.0594));
    assert_eq!(result.windows_password, None);
}

/// Not in the TS suite: ids the listings lack are left out of the create, and a `null` answer to it is an error, not an instance.
#[rt::test]
async fn create_with_odd_answers() {
    let mut routes = create_reads("linux", "GRA11");
    for listing in &mut routes[1..=2] {
        for entry in listing.body.as_mut().unwrap().as_array_mut().unwrap() {
            entry.as_object_mut().unwrap().shift_remove("id");
        }
    }
    routes.extend([create_key(), post(p("/instance"), Value::Null)]);
    let replay = replay_fetch(routes);
    let request = test_create_request("b3-8", "GRA11");
    let error = ovh_adapter().create(&creds(), &request, &replay_options(&replay)).await.unwrap_err();
    assert_eq!(error.message(), "Cannot read properties of null (reading 'region')");
    let sent = of_method(&replay, "POST").pop().unwrap().body;
    let keys: Vec<&str> = sent.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["name", "region", "monthlyBilling", "userData", "sshKeyId"]);
}

/// create (windows): no SSH key, cloudbase-init user data, licence in the price
#[rt::test]
async fn create_windows_has_no_ssh_key_and_the_licence_in_the_price() {
    let mut routes = create_reads("windows", "GRA11");
    routes.push(post(p("/instance"), with(&recorded("instance-created"), &["sshKeyId"], Value::Null)));
    let replay = replay_fetch(routes);
    let request = ProviderCreateRequest { kind: BoxKind::Windows, ..test_create_request("b3-8", "GRA11") };
    let result = ovh_adapter().create(&creds(), &request, &replay_options(&replay)).await.unwrap();

    assert_eq!(replay.count("POST"), 1);
    assert_same(
        replay.posted(),
        json!({
            "name": format!("orq-{TEST_BOX_ID}"),
            "flavorId": "33333333-3333-4333-8333-333333333308",
            "imageId": "44444444-4444-4444-8444-444444444502",
            "region": "GRA11",
            "monthlyBilling": false,
            "userData": format!("#ps1_sysnative\r\n{}", request.bootstrap.powershell_script)
        }),
    );
    assert_same(&result.ref_, json!({ "projectId": PROJECT, "instanceId": INSTANCE_ID, "region": "GRA11" }));
    assert_eq!(result.hourly_usd, Some(0.1399));
}

/// create: a regional size id resolves to the flavor of that region; unknown sizes fail before anything is created
#[rt::test]
async fn create_resolves_a_regional_size_id() {
    let region = "AF-NORTH-LZ-RBA-A";
    let image = with(&in_region("images-linux", "GRA11")[0], &["region"], region);
    let replay = replay_fetch(vec![
        auth_time(),
        get(p(&format!("/flavor?region={region}")), in_region("flavors", region)),
        get(p(&format!("/image?osType=linux&region={region}")), json!([image])),
        catalog_route(),
        create_key(),
        post(p("/instance"), with(&recorded("instance-created"), &["region"], region)),
    ]);
    let request = test_create_request(&format!("b3-8@{region}"), region);
    let result = ovh_adapter().create(&creds(), &request, &replay_options(&replay)).await.unwrap();
    let post = find(&replay, |entry| entry.url == p("/instance")).unwrap();
    assert_eq!(post.body["flavorId"], "33333333-3333-4333-8333-333333333307");
    assert_eq!(result.hourly_usd, Some(0.1079));

    let unknown = replay_fetch(create_reads("linux", "GRA11"));
    assert_rejects(
        ovh_adapter().create(&creds(), &test_create_request("c3-4", "GRA11"), &replay_options(&unknown)).await,
        "OVHcloud: size c3-4 is not offered for linux in GRA11",
    );
    assert_eq!(unknown.count("POST"), 0);
}

/// create: a failed create is never retried, surfaces OVH's message and removes the SSH key
#[rt::test(paused)]
async fn a_failed_create_is_never_retried_and_removes_the_key() {
    stop_the_clock();
    let mut routes = create_reads("linux", "GRA11");
    routes.extend([
        create_key(),
        post(p("/instance"), recorded("error-internal")).status(500).times(2.0),
        ReplayRoute { method: "DELETE".into(), url: key_url().into(), body: Some(Value::Null), ..Default::default() },
    ]);
    let replay = replay_fetch(routes);
    let error = http_error(ovh_adapter().create(&creds(), &test_create_request("b3-8", "GRA11"), &replay_options(&replay)).await);
    assert_eq!(error.status, 500);
    assert_eq!(error.message, "OVHcloud: Internal server error");
    assert_eq!(replay.requests.borrow().iter().filter(|entry| entry.url == p("/instance")).count(), 1);
    assert_signed(&find(&replay, |entry| entry.method == "DELETE").expect("SSH key deleted"));
}

/// create: a quota refusal on the SSH key creates nothing else
#[rt::test]
async fn a_quota_refusal_on_the_ssh_key_creates_nothing_else() {
    let mut routes = create_reads("linux", "GRA11");
    routes.push(post(p("/sshkey"), recorded("error-quota")).status(400));
    let replay = replay_fetch(routes);
    assert_rejects(
        ovh_adapter().create(&creds(), &test_create_request("b3-8", "GRA11"), &replay_options(&replay)).await,
        "OVHcloud: Quota exceeded for instances in region GRA11",
    );
    assert!(find(&replay, |entry| entry.url == p("/instance")).is_none());
}

/// status: maps instance states, 404 is gone, 429 is retried
#[rt::test]
async fn status_maps_instance_states() {
    let active = recorded("instance-active");
    let url = p(&format!("/instance/{INSTANCE_ID}"));
    let in_state = |state: &str| get(&url, with(&active, &["status"], state));
    let replay = replay_fetch(vec![
        auth_time(),
        get(&url, recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(&url, active.clone()),
        get(&url, with(&with(&active, &["status"], "BUILD"), &["ipAddresses"], json!([]))),
        in_state("SHUTOFF"),
        in_state("SHELVED_OFFLOADED"),
        in_state("ERROR"),
        in_state("UNKNOWN"),
        in_state("DELETING"),
        get(&url, recorded("error-not-found")).status(404),
    ]);
    let (adapter, ref_, options, creds) = (ovh_adapter(), ref_(), replay_options(&replay), creds());
    let read = || async { adapter.status(&creds, &ref_, &options).await.unwrap() };
    // Public IPv4 over the public IPv6 and the private address.
    assert_same(read().await, status("running", Value::Null, json!("203.0.113.20")));
    let building = read().await;
    assert_eq!((building.state.as_str(), building.public_ip), ("pending", None));
    let stopped = read().await;
    assert_eq!((stopped.state.as_str(), stopped.detail.as_deref()), ("stopped", Some("OVHcloud reports the instance SHUTOFF")));
    assert_eq!(read().await.state.as_str(), "stopped");
    assert_eq!(read().await.state.as_str(), "error");
    // OpenStack's UNKNOWN (the hypervisor did not answer) is transient: never a failure that destroys the box.
    assert_eq!(read().await.state.as_str(), "pending");
    assert_eq!(read().await.state.as_str(), "gone");
    assert_same(read().await, status("gone", json!("The instance no longer exists in OVHcloud"), Value::Null));
    assert_eq!(replay.pending().len(), 0);
}

/// destroy: deletes the instance and its SSH key, idempotent on 404
#[rt::test(paused)]
async fn destroy_deletes_the_instance_and_its_key() {
    stop_the_clock();
    let instance_url = p(&format!("/instance/{INSTANCE_ID}"));
    let done = |url: &str| route("DELETE", url, Value::Null);
    let missing = |url: &str| route("DELETE", url, recorded("error-not-found")).status(404);
    let replay = replay_fetch(vec![
        auth_time(),
        done(&instance_url),
        done(&key_url()),
        missing(&instance_url),
        missing(&key_url()),
        done(&instance_url),
    ]);
    let (adapter, options) = (ovh_adapter(), replay_options(&replay));
    adapter.destroy(&creds(), &ref_(), &options).await.unwrap();
    adapter.destroy(&creds(), &ref_(), &options).await.unwrap();
    // A Windows box has no key.
    let windows = reference(json!({ "projectId": PROJECT, "instanceId": INSTANCE_ID, "region": "GRA11" }));
    adapter.destroy(&creds(), &windows, &options).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    for request in of_method(&replay, "DELETE") {
        assert_signed(&request);
    }
    assert_rejects(
        adapter.destroy(&creds(), &reference(json!({ "projectId": PROJECT })), &options).await,
        "instance reference has no instanceId",
    );
}

/// listManaged: every orq- instance of the project, with refs destroy can use
#[rt::test]
async fn list_managed_every_orq_instance_of_the_project() {
    let replay = replay_fetch(vec![
        auth_time(),
        get(format!("{API}/cloud/project"), recorded("projects")),
        get(p("/instance"), recorded("instances")),
    ]);
    assert_same(
        ovh_adapter().list_managed(&without_project(), &replay_options(&replay)).await.unwrap(),
        json!([
            {
                "ref": ref_(),
                "name": format!("orq-{TEST_BOX_ID}"),
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:00:37.000Z",
                "state": "running"
            },
            {
                "ref": { "projectId": PROJECT, "instanceId": "22222222-2222-4222-8222-222222222202", "region": "GRA11" },
                "name": "orq-ffeeddccbbaa",
                "boxId": "ffeeddccbbaa",
                "createdAt": "2026-10-19T21:12:00.000Z",
                "state": "pending"
            }
        ]),
    );
}
