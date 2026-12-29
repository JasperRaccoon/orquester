//! Port of apps/daemon/src/boxes/providers/hetzner.test.ts
//!
//! Expected USD examples are fixed to the captured catalog and bundled currency/licence assumptions.
use super::vm_test_support::*;
use orq_boxes_providers_1::boxes::providers::hetzner::hetzner_adapter;
use rt::Error;
use rt::abort::AbortSignal;
use rt::fetch::{ReadableStream, Response, UnderlyingSource, fetch_fn, override_fetch};
use std::cell::RefCell;
use std::rc::Rc;

const API: &str = "https://api.hetzner.cloud/v1";

fn token() -> orq_boxes_1::boxes::contracts::ProviderCredentials {
    credentials(&[("token", "hcloud-test-token")])
}
fn recorded(name: &str) -> Value {
    fixture("hetzner", name)
}
fn pricing() -> ReplayRoute {
    get(format!("{API}/pricing"), recorded("pricing"))
}

/// validate: ok with a working token, a message for a bad or missing one
#[rt::test]
async fn validate_tells_a_working_token() {
    let url = format!("{API}/servers?per_page=1");
    let replay = replay_fetch(vec![get(&url, recorded("servers-empty")), get(&url, recorded("error-unauthorized")).status(401)]);
    let (adapter, options) = (hetzner_adapter(), replay_options(&replay));
    assert_eq!(adapter.validate(&token(), &options).await.unwrap(), Ok(()));
    assert_eq!(replay.request(0).headers["authorization"], "Bearer hcloud-test-token");

    let bad = refusal(adapter.validate(&credentials(&[("token", "wrong")]), &options).await);
    assert!(bad.contains("token you have provided is invalid"), "{bad}");
    assert!(!bad.contains("wrong"), "{bad}");

    assert_eq!(refusal(adapter.validate(&credentials(&[]), &options).await), "Hetzner: API token is missing");
    assert_eq!(replay.requests.borrow().len(), 2);
}

/// offers: live sizes per available location with the IPv4 price, converted from EUR
#[rt::test]
async fn offers_live_sizes_per_location() {
    let replay = replay_fetch(vec![
        get(format!("{API}/server_types?page=1&per_page=50"), recorded("server-types")),
        get(format!("{API}/locations?page=1&per_page=50"), recorded("locations")),
        get(format!("{API}/images?type=system&status=available&page=1&per_page=50"), recorded("images")),
        pricing(),
    ]);
    let offers = hetzner_adapter().offers(&token(), BoxKind::Linux, &replay_options(&replay)).await.unwrap();
    assert_eq!(offers.price_source.as_str(), "live");

    // cx33 has no location where it can be ordered: not offered.
    assert!(!offers.sizes.iter().any(|size| size.id.starts_with("cx33")));

    let cx23 = offers.sizes.iter().find(|size| size.id == "cx23").expect("cx23 offered");
    assert_eq!((cx23.vcpu, cx23.ram_gb, cx23.disk_gb, &cx23.gpu), (2.0, 4.0, Some(40.0), &None));
    // 0.0088 € server + 0.0008 € primary IPv4 per hour.
    assert_eq!(cx23.hourly_usd, Some(0.0111));

    // cpx02 costs more in Singapore: one offer per price, the dearer one with a suffixed id.
    let cpx02: Vec<_> = offers.sizes.iter().filter(|size| size.id.starts_with("cpx02")).collect();
    let shown: Vec<_> = cpx02.iter().map(|size| (&size.id, &size.regions)).collect();
    assert_same(shown, json!([["cpx02", ["fsn1", "nbg1", "hel1"]], ["cpx02@sin", ["sin"]]]));
    assert!(cpx02[1].hourly_usd > cpx02[0].hourly_usd);

    // cpx11 is only orderable in the US locations, whose price differs from its EU list price.
    let cpx11 = offers.sizes.iter().find(|size| size.id == "cpx11").unwrap();
    assert_eq!(cpx11.regions, ["ash", "hil"]);
    assert_eq!(cpx11.hourly_usd, Some(0.0334));

    assert_cheapest_first(&offers);
    assert_eq!(region_ids(&offers), ["fsn1", "nbg1", "hel1", "ash", "hil", "sin"]);
    assert_same(&offers.regions[0], json!({ "id": "fsn1", "label": "Falkenstein (fsn1)", "country": "DE" }));
    // Ubuntu 24.04 first, one entry per name (x86 and Arm images share it), no Rocky.
    assert_eq!(image_ids(&offers), ["ubuntu-24.04", "ubuntu-26.04", "ubuntu-22.04", "debian-12"]);
}

/// create: one POST with name, labels and cloud-init; price for the chosen location
#[rt::test]
async fn create_posts_once() {
    let replay = replay_fetch(vec![pricing(), post(format!("{API}/servers"), recorded("create-server")).status(201)]);
    let request = test_create_request("cx23", "fsn1");
    let result = hetzner_adapter().create(&token(), &request, &replay_options(&replay)).await.unwrap();
    assert_same(
        replay.posted(),
        json!({
            "name": format!("orq-{TEST_BOX_ID}"),
            "server_type": "cx23",
            "location": "fsn1",
            "image": "ubuntu-24.04",
            "user_data": request.bootstrap.cloud_init,
            "labels": { "orquester-box": TEST_BOX_ID },
            "start_after_create": true,
            "public_net": { "enable_ipv4": true, "enable_ipv6": true }
        }),
    );
    assert_same(&result.ref_, json!({ "serverId": 100000001, "location": "fsn1" }));
    assert_eq!(result.hourly_usd, Some(0.0111));
    assert_eq!(result.windows_password, None);
    assert!(!rt::json::stringify(&result).contains("root_password"));
}

/// create: a regional size id is sent as the plain server type
#[rt::test]
async fn create_sends_the_plain_server_type() {
    let replay = replay_fetch(vec![pricing(), post(format!("{API}/servers"), recorded("create-server")).status(201)]);
    let request = ProviderCreateRequest { image: Some("debian-12".into()), ..test_create_request("cpx02@sin", "sin") };
    hetzner_adapter().create(&token(), &request, &replay_options(&replay)).await.unwrap();
    let body = replay.posted();
    assert_eq!(body["server_type"], "cpx02");
    assert_eq!(body["image"], "debian-12");
}

/// create: a failed create is never retried and surfaces Hetzner's message
#[rt::test]
async fn a_failed_create_is_not_retried() {
    let replay = replay_fetch(vec![pricing(), post(format!("{API}/servers"), recorded("error-unavailable")).status(503).times(2.0)]);
    let error = http_error(hetzner_adapter().create(&token(), &test_create_request("cx23", "fsn1"), &replay_options(&replay)).await);
    assert_eq!(error.status, 503);
    assert!(error.message.starts_with("Hetzner: server type cx23 is unavailable in this location"), "{}", error.message);
    assert_eq!(replay.count("POST"), 1);
}

/// a connection lost while the answer is read is retried, and ends a create as Hetzner's error
#[rt::test]
async fn a_connection_lost_while_the_answer_is_read() {
    let methods = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&methods);
    let _fetch = override_fetch(fetch_fn(move |_, init| {
        seen.borrow_mut().push(init.method.unwrap_or_default());
        let answer = if seen.borrow().len() == 2 {
            Response::from_json(&recorded("pricing"), ())
        } else {
            let source = UnderlyingSource::new().start(|controller| controller.error(Error::type_error("terminated")));
            Response::new(ReadableStream::new(source), ())
        };
        async move { answer }
    }));
    let options = ProviderCallOptions { signal: AbortSignal::timeout(10_000) };
    let error = http_error(hetzner_adapter().create(&token(), &test_create_request("cx23", "fsn1"), &options).await);
    assert_eq!((error.status, error.message.as_str()), (0, "Hetzner: terminated"));
    assert_eq!(*methods.borrow(), ["GET", "GET", "POST"]);
}

/// status: maps server states, 404 is gone, 429 is retried
#[rt::test]
async fn status_maps_states() {
    let url = format!("{API}/servers/100000001");
    let running = recorded("server-running");
    let reported = |state: &str| get(&url, with(&running, &["server", "status"], state));
    let replay = replay_fetch(vec![
        get(&url, recorded("error-rate-limit")).status(429).header("retry-after", "0"),
        get(&url, running.clone()),
        reported("starting"),
        reported("off"),
        reported("unknown"),
        get(&url, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options, token) = (hetzner_adapter(), replay_options(&replay), token());
    let ref_ = reference(json!({ "serverId": 100000001, "location": "fsn1" }));
    let read = async || adapter.status(&token, &ref_, &options).await.unwrap();
    assert_same(read().await, status("running", json!(null), json!("203.0.113.10")));
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    let stopped = read().await;
    assert_eq!(stopped.state, ProviderInstanceState::Stopped);
    assert_eq!(stopped.detail.as_deref(), Some("Hetzner reports the server off"));
    // Hetzner's `unknown` is transient (pending), never a failure that destroys the box.
    assert_eq!(read().await.state, ProviderInstanceState::Pending);
    assert_eq!(read().await.state, ProviderInstanceState::Gone);
    assert_eq!(replay.pending().len(), 0);
}

/// destroy: deletes the server and is idempotent
#[rt::test]
async fn destroy_is_idempotent() {
    let url = format!("{API}/servers/100000001");
    let replay = replay_fetch(vec![
        route("DELETE", &url, recorded("delete-server")),
        route("DELETE", &url, recorded("error-not-found")).status(404),
    ]);
    let (adapter, options) = (hetzner_adapter(), replay_options(&replay));
    let ref_ = reference(json!({ "serverId": 100000001, "location": "fsn1" }));
    adapter.destroy(&token(), &ref_, &options).await.unwrap();
    adapter.destroy(&token(), &ref_, &options).await.unwrap();
    assert_eq!(replay.pending().len(), 0);
    assert_rejects(adapter.destroy(&token(), &reference(json!({})), &options).await, "instance reference has no serverId");
}

/// listManaged: filters by the orquester-box label and follows pages
#[rt::test]
async fn list_managed_follows_pages() {
    let servers = recorded("servers-managed")["servers"].as_array().unwrap().clone();
    let page = |number: i64, servers: &[Value], next: Value| {
        get(
            format!("{API}/servers?label_selector=orquester-box&page={number}&per_page=50"),
            json!({ "servers": servers, "meta": { "pagination": { "page": number, "next_page": next } } }),
        )
    };
    let replay = replay_fetch(vec![page(1, &servers[..1], json!(2)), page(2, &servers[1..], json!(null))]);
    let managed = hetzner_adapter().list_managed(&token(), &replay_options(&replay)).await.unwrap();
    assert_same(
        managed,
        json!([
            {
                "ref": { "serverId": 100000001, "location": "fsn1" },
                "name": format!("orq-{TEST_BOX_ID}"),
                "boxId": TEST_BOX_ID,
                "createdAt": "2026-10-19T23:00:37.000Z",
                "state": "running"
            },
            {
                "ref": { "serverId": 100000002, "location": "hel1" },
                "name": "orq-ffeeddccbbaa",
                "boxId": "ffeeddccbbaa",
                "createdAt": "2026-10-19T21:12:00.000Z",
                "state": "pending"
            }
        ]),
    );
}
