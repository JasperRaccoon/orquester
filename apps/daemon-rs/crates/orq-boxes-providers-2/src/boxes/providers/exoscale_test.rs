//! Port of apps/daemon/src/boxes/providers/exoscale.test.ts
//!
//! Expected USD examples are fixed to the captured catalog and bundled currency/licence assumptions.
use super::super::fixtures::vm_replay::RecordedRequest;
use super::super::vm_providers::vm_test_support::{get, *};
use super::*;

const GVA: &str = "https://api-ch-gva-2.exoscale.com/v2";
const FRA: &str = "https://api-de-fra-1.exoscale.com/v2";
const DK: &str = "https://api-ch-dk-2.exoscale.com/v2";
const PRICING: &str = "https://portal.exoscale.com/api/pricing";
const API_KEY: &str = "EXOtestkey0000000000000000";
const API_SECRET: &str = "orq-test-secret";
const INSTANCE_ID: &str = "11111111-1111-4111-8111-111111111101";
const OPERATION_ID: &str = "22222222-2222-4222-8222-222222222201";
const MEDIUM_ID: &str = "b6e9d1e8-89fc-4db3-aaa4-9b4c5b1d0844";
const UBUNTU_2404: &str = "ee00bf14-7004-4a9d-b71e-ddbc2e1fd6cd";
const WINDOWS_2022: &str = "e034fe23-9c48-4750-a71e-b18445f0b7dd";

/// The clock at 2026-10-20T12:00:00Z, polls without a wait, and the test key.
fn set_up() -> ProviderCredentials {
    EXOSCALE_TIMING.with(|timing| timing.poll_ms.set(0));
    rt::time::mock_now(rt::date::parse_ms("2026-10-20T12:00:00Z").unwrap());
    credentials(&[("apiKey", API_KEY), ("apiSecret", API_SECRET)])
}
fn recorded(name: &str) -> Value {
    fixture("exoscale", name)
}
fn read(base: &str, path: &str, name: &str) -> ReplayRoute {
    get(format!("{base}{path}"), recorded(name))
}
fn pricing_routes() -> [ReplayRoute; 2] {
    [read(PRICING, "/opencompute", "pricing-opencompute"), read(PRICING, "/licenses", "pricing-licenses")]
}
fn catalog_routes(base: &str) -> [ReplayRoute; 2] {
    [read(base, "/instance-type", "instance-types"), read(base, "/template?visibility=public", "templates")]
}
fn offer_routes() -> Vec<ReplayRoute> {
    [vec![read(GVA, "/zone", "zones")], catalog_routes(GVA).into(), pricing_routes().into()].concat()
}
/// The reads of a create in `base`'s zone, then `rest`.
fn create_routes(base: &str, rest: Vec<ReplayRoute>) -> Vec<ReplayRoute> {
    [catalog_routes(base).into(), pricing_routes().into(), rest].concat()
}
fn instance_ref() -> ProviderInstanceRef {
    reference(json!({ "instanceId": INSTANCE_ID, "zone": "de-fra-1" }))
}

/// Recompute the request's signature from what was actually sent.
#[track_caller]
fn assert_signed(request: &RecordedRequest) {
    let header = request.headers.get("authorization").map_or("", String::as_str);
    let expires: i64 = rt::re!(r"expires=(\d+)").exec(header).expect("an expiry").str(1).parse().unwrap();
    assert_eq!(expires, rt::date::parse_ms("2026-10-20T12:10:00Z").unwrap() / 1000, "signatures remain usable for ten minutes");
    let sent = ExoscaleSignedRequest { method: &request.method, url: &request.url, body: request.raw_body.as_deref().unwrap_or("") };
    assert_eq!(header, exoscale_authorization(API_KEY, API_SECRET, sent, expires).unwrap());
}

/// signature: EXO2-HMAC-SHA256 over method+path, body, query values, headers and expiry
#[test]
fn the_signature_covers_the_request() {
    // Expected values computed independently with Python's hmac/hashlib/base64.
    let sign = |method: &str, path: &str, body: &str| {
        let url = format!("{GVA}{path}");
        exoscale_authorization("EXOkey", API_SECRET, ExoscaleSignedRequest { method, url: &url, body }, 1_599_140_767).unwrap()
    };
    assert_eq!(
        sign("GET", "/template?visibility=public", ""),
        "EXO2-HMAC-SHA256 credential=EXOkey,signed-query-args=visibility,expires=1599140767,signature=YueUguyXqVXvry5iSN7ZAJhZTRQ4wrpFwEQC/TlALCg="
    );
    assert_eq!(
        sign("POST", "/security-group", r#"{"name":"my-security-group"}"#),
        "EXO2-HMAC-SHA256 credential=EXOkey,expires=1599140767,signature=c/77zK1TYqWQDX5p94Z3CPyWH4aAYOO6hniKppTiqCQ="
    );
    // The documented example's shape: query values concatenated in name order, names listed with semicolons.
    assert_eq!(
        sign("GET", "/resource/a02baf5a-a3e4-49a0-857b-8a08d276c1c0?p2=v2&p1=v1", ""),
        "EXO2-HMAC-SHA256 credential=EXOkey,signed-query-args=p1;p2,expires=1599140767,signature=hADXt9gGQ6BCJir3gUhN/0TY21mbN1hVFM53wxJOjYM="
    );
}

/// validate: ok with a working key, a message for a bad or missing one
#[rt::test(paused)]
async fn validate_tells_a_working_key() {
    let key = set_up();
    let replay = replay_fetch(vec![read(GVA, "/instance", "instances-empty"), read(GVA, "/instance", "error-forbidden").status(403)]);
    let (adapter, options) = (exoscale_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&key, &options).await.unwrap(), Ok(()));
    let first = replay.request(0);
    assert_signed(&first);
    let shape = rt::re!(r"^EXO2-HMAC-SHA256 credential=EXOtestkey0000000000000000,expires=\d+,signature=");
    assert!(shape.test(&first.headers["authorization"]));

    let bad = refusal(adapter.validate(&credentials(&[("apiKey", "EXOwrong"), ("apiSecret", "wrong-secret")]), &options).await);
    assert!(bad.contains("Invalid key or request signature"), "{bad}");
    assert!(!bad.contains("wrong-secret"), "{bad}");

    let missing = refusal(adapter.validate(&credentials(&[("apiKey", "EXOkey")]), &options).await);
    assert_eq!(missing, "Exoscale: API secret is missing");
    assert_eq!(replay.requests.borrow().len(), 2);
}

/// offers: Linux types with live prices including the root disk, zones and curated templates
#[rt::test(paused)]
async fn offers_linux_types_with_the_root_disk() {
    let key = set_up();
    let replay = replay_fetch(offer_routes());
    let offers = exoscale_adapter().offers(&key, BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");
    // micro (512 MB), mega (needs authorization), storage and GPU types are not offered.
    assert_eq!(
        size_ids(&offers),
        ["standard.tiny", "standard.small", "standard.medium", "standard.large", "memory.extra-large", "cpu.extra-large"]
    );
    let tiny = &offers.sizes[0];
    assert_eq!((tiny.vcpu, tiny.ram_gb, tiny.disk_gb, &tiny.gpu), (1.0, 1.0, Some(40.0), &None));
    // standard.tiny $0.01458/h + 40 GiB × $0.00014 per GiB-hour.
    assert_eq!(tiny.hourly_usd, Some(0.0202));
    // Zones the account does not list (at-vie-1 here) are dropped from a type's regions.
    assert_eq!(tiny.regions, ["ch-dk-2", "de-fra-1", "ch-gva-2"]);
    assert_eq!(offers.sizes.iter().find(|size| size.id == "memory.extra-large").unwrap().regions, ["de-fra-1"]);
    assert_same(
        &offers.regions,
        json!([
            { "id": "ch-gva-2", "label": "Geneva (ch-gva-2)", "country": "CH" },
            { "id": "ch-dk-2", "label": "Zurich (ch-dk-2)", "country": "CH" },
            { "id": "de-fra-1", "label": "Frankfurt (de-fra-1)", "country": "DE" }
        ]),
    );
    assert_eq!(
        image_labels(&offers),
        [
            "Linux Ubuntu 24.04 LTS 64-bit",
            "Linux Ubuntu 26.04 LTS 64-bit",
            "Linux Ubuntu 22.04 LTS 64-bit",
            "Linux Debian 13 (Trixie) 64-bit",
            "Linux Debian 12 (Bookworm) 64-bit"
        ]
    );
    assert_eq!(offers.images[0].id, UBUNTU_2404);
    // Public price lists are read without credentials.
    let requests = replay.requests.borrow();
    let pricing = requests.iter().find(|entry| entry.url.starts_with(PRICING)).unwrap();
    assert_eq!(pricing.headers.get("authorization"), None);
}

/// offers: Windows sizes from 4 GB with the licence tier by vCPU count
#[rt::test(paused)]
async fn offers_windows_with_the_licence_tier() {
    let key = set_up();
    let replay = replay_fetch(offer_routes());
    let offers = exoscale_adapter().offers(&key, BoxKind::Windows, &replay_options(&replay)).await.unwrap();
    assert_eq!(size_ids(&offers), ["standard.medium", "standard.large", "memory.extra-large", "cpu.extra-large"]);
    let medium = &offers.sizes[0];
    assert_eq!(medium.disk_gb, Some(60.0));
    // 2 vCPUs: the up-to-7-vCPU licence.
    assert_eq!(medium.hourly_usd, Some(0.0662));
    // 8 vCPUs: the 8-or-more licence.
    assert_eq!(offers.sizes.iter().find(|size| size.id == "cpu.extra-large").unwrap().hourly_usd, Some(0.264));
    assert_same(
        &offers.images,
        json!([
            { "id": WINDOWS_2022, "label": "Windows Server 2022" },
            { "id": "2501a755-0298-4a44-bd87-3c8fde04e73a", "label": "Windows Server 2025" }
        ]),
    );
}

/// create: one signed POST with name, labels, base64 cloud-init and the resolved ids
#[rt::test(paused)]
async fn create_posts_once_signed() {
    let key = set_up();
    let replay = replay_fetch(create_routes(FRA, vec![post(format!("{FRA}/instance"), recorded("create-operation"))]));
    let request = test_create_request("standard.medium", "de-fra-1");
    let result = exoscale_adapter().create(&key, &request, &replay_options(&replay)).await.unwrap();

    // Every read came first.
    assert_eq!(replay.count("POST"), 1);
    let sent = replay.last();
    assert_eq!(sent.method, "POST");
    assert_same(
        &sent.body,
        json!({
            "name": format!("orq-{TEST_BOX_ID}"),
            "instance-type": { "id": MEDIUM_ID },
            "template": { "id": UBUNTU_2404 },
            "disk-size": 40,
            "user-data": rt::base64::encode(&request.bootstrap.cloud_init),
            "labels": { "orquester-box": TEST_BOX_ID },
            "public-ip-assignment": "inet4"
        }),
    );
    assert_eq!(sent.headers["content-type"], "application/json");
    assert_signed(&sent);
    assert_same(&result.ref_, json!({ "instanceId": INSTANCE_ID, "zone": "de-fra-1" }));
    assert_eq!(result.hourly_usd, Some(0.0523));
    assert_eq!(result.windows_password, None);
}

/// Not in the TS suite: a template the catalogue lists without an id sends no id, not a null one.
#[rt::test(paused)]
async fn create_leaves_out_an_id_the_catalogue_lacks() {
    let key = set_up();
    let mut routes = create_routes(FRA, vec![post(format!("{FRA}/instance"), recorded("create-operation"))]);
    for entry in routes[1].body.as_mut().unwrap()["templates"].as_array_mut().unwrap() {
        entry.as_object_mut().unwrap().shift_remove("id");
    }
    let replay = replay_fetch(routes);
    exoscale_adapter().create(&key, &test_create_request("standard.medium", "de-fra-1"), &replay_options(&replay)).await.unwrap();
    assert_same(&replay.posted()["template"], json!({}));
}

/// create: Windows gets cloudbase-init user data, the template's disk floor and the generated password
#[rt::test(paused)]
async fn create_windows_reads_the_password() {
    let key = set_up();
    let replay = replay_fetch(create_routes(
        GVA,
        vec![
            post(format!("{GVA}/instance"), recorded("create-operation")),
            read(GVA, &format!("/instance/{INSTANCE_ID}:password"), "instance-password"),
        ],
    ));
    let request = ProviderCreateRequest {
        kind: BoxKind::Windows,
        image: Some(WINDOWS_2022.into()),
        ..test_create_request("standard.medium", "ch-gva-2")
    };
    let result = exoscale_adapter().create(&key, &request, &replay_options(&replay)).await.unwrap();
    let body = replay.posted();
    let user_data = String::from_utf8(rt::base64::decode(body["user-data"].as_str().unwrap())).unwrap();
    assert_eq!(user_data, format!("#ps1_sysnative\r\n{}", request.bootstrap.powershell_script));
    assert_same(&body["template"], json!({ "id": WINDOWS_2022 }));
    assert_same(&body["disk-size"], json!(60));
    assert_eq!(result.hourly_usd, Some(0.0662));
    assert_eq!(result.windows_password.as_deref(), Some("Redacted-Windows-Password-1"));
    assert_signed(&replay.last());
}

/// create: polls the operation until it names the instance
#[rt::test(paused)]
async fn create_polls_the_operation() {
    let key = set_up();
    let operation = format!("{FRA}/operation/{OPERATION_ID}");
    let replay = replay_fetch(create_routes(
        FRA,
        vec![
            post(format!("{FRA}/instance"), recorded("create-operation-unreferenced")),
            get(&operation, recorded("create-operation-unreferenced")),
            get(&operation, with(&recorded("create-operation"), &["state"], "success")),
        ],
    ));
    let request = test_create_request("standard.small", "de-fra-1");
    let result = exoscale_adapter().create(&key, &request, &replay_options(&replay)).await.unwrap();
    assert_same(&result.ref_, json!({ "instanceId": INSTANCE_ID, "zone": "de-fra-1" }));
    assert_eq!(replay.pending().len(), 0);
}

/// create: a failed operation surfaces Exoscale's message
#[rt::test(paused)]
async fn a_failed_operation_says_why() {
    let key = set_up();
    let replay = replay_fetch(create_routes(
        FRA,
        vec![
            post(format!("{FRA}/instance"), recorded("create-operation-unreferenced")),
            read(FRA, &format!("/operation/{OPERATION_ID}"), "operation-failed"),
        ],
    ));
    let result = exoscale_adapter().create(&key, &test_create_request("standard.medium", "de-fra-1"), &replay_options(&replay)).await;
    assert_rejects(result, "Exoscale: creating the instance failed (Insufficient capacity for instance type standard.medium)");
}

/// create: a 5xx on the create is never retried; unknown sizes and images fail before it
#[rt::test(paused)]
async fn a_failed_create_is_not_retried() {
    let key = set_up();
    let refused = post(format!("{FRA}/instance"), recorded("error-unavailable")).status(503).times(2.0);
    let replay = replay_fetch(create_routes(FRA, vec![refused]));
    let request = test_create_request("standard.medium", "de-fra-1");
    let error = http_error(exoscale_adapter().create(&key, &request, &replay_options(&replay)).await);
    assert_eq!((error.status, error.message.as_str()), (503, "Exoscale: Service temporarily unavailable"));
    assert_eq!(replay.count("POST"), 1);

    let reads = replay_fetch([catalog_routes(FRA), catalog_routes(FRA)].concat());
    let options = replay_options(&reads);
    let no_type = exoscale_adapter().create(&key, &test_create_request("gpu2.small", "de-fra-1"), &options).await;
    assert_rejects(no_type, "Exoscale: no instance type gpu2.small for linux boxes in de-fra-1");
    let unknown = "00000000-0000-4000-8000-000000000000";
    let no_template = exoscale_adapter().create(&key, &ProviderCreateRequest { image: Some(unknown.into()), ..request }, &options).await;
    assert_rejects(no_template, &format!("no template {unknown} in de-fra-1"));
    assert_eq!(reads.count("POST"), 0);
}

/// status: maps instance states in the ref's zone, 404 is gone, 429 is retried
#[rt::test(paused)]
async fn status_maps_states() {
    let key = set_up();
    let running = recorded("instance-running");
    let url = format!("{FRA}/instance/{INSTANCE_ID}");
    let in_state = |state: &str| get(&url, with(&running, &["state"], state));
    let replay = replay_fetch(vec![
        get(&url, recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(&url, running.clone()),
        in_state("starting"),
        in_state("stopped"),
        in_state("destroying"),
        in_state("error"),
        in_state("something-new"),
        get(&url, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options, ref_) = (exoscale_adapter(), replay_options(&replay), instance_ref());
    let read = async || adapter.status(&key, &ref_, &options).await.unwrap();
    assert_same(read().await, status("running", json!(null), json!("203.0.113.20")));
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    let stopped = read().await;
    assert_eq!((stopped.state, stopped.detail.as_deref()), (ProviderInstanceState::Stopped, Some("Exoscale reports the instance stopped")));
    assert_eq!(read().await.state, ProviderInstanceState::Gone);
    assert_eq!(read().await.state, ProviderInstanceState::Error);
    // A state the adapter does not know is transient (pending), never a failure that destroys the box.
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    assert_same(read().await, status("gone", json!("The instance no longer exists in Exoscale"), json!(null)));
    assert_eq!(replay.pending().len(), 0);
    replay.requests.borrow().iter().for_each(assert_signed);
}

/// destroy: deletes the instance in its zone and is idempotent
#[rt::test(paused)]
async fn destroy_is_idempotent() {
    let key = set_up();
    let url = format!("{FRA}/instance/{INSTANCE_ID}");
    let replay = replay_fetch(vec![
        route("DELETE", &url, recorded("delete-operation")),
        route("DELETE", &url, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options) = (exoscale_adapter(), replay_options(&replay));
    adapter.destroy(&key, &instance_ref(), &options).await.unwrap();
    adapter.destroy(&key, &instance_ref(), &options).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    assert_signed(&replay.request(0));
    let without_zone = reference(json!({ "instanceId": INSTANCE_ID }));
    assert_rejects(adapter.destroy(&key, &without_zone, &options).await, "instance reference has no zone");
}

/// listManaged: every zone, by label or orq- name, with the zone in the ref
#[rt::test(paused)]
async fn list_managed_walks_every_zone() {
    let key = set_up();
    let replay = replay_fetch(vec![
        read(GVA, "/zone", "zones"),
        read(GVA, "/instance", "instances-gva"),
        read(DK, "/instance", "instances-empty"),
        read(FRA, "/instance", "instances-fra"),
    ]);
    let managed = exoscale_adapter().list_managed(&key, &replay_options(&replay)).await.unwrap();
    assert_same(
        managed,
        json!([
            {
                "ref": { "instanceId": INSTANCE_ID, "zone": "ch-gva-2" },
                "name": format!("orq-{TEST_BOX_ID}"),
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:00:37.000Z",
                "state": "running"
            },
            {
                "ref": { "instanceId": "11111111-1111-4111-8111-111111111102", "zone": "de-fra-1" },
                "name": "orq-ffeeddccbbaa",
                "boxId": "ffeeddccbbaa",
                "createdAt": "2026-10-19T21:12:00.000Z",
                "state": "pending"
            }
        ]),
    );
    assert_eq!(replay.pending().len(), 0);
}
