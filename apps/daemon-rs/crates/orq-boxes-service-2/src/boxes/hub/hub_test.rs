//! Port of apps/daemon/src/boxes/hub/hub.test.ts
use super::test_helpers::{FakeBox, HubServer, MemoryRecords, start_hub_server};
use super::{BOX_HUB_PUBLIC_ROUTES, BoxAgentBuild, BoxAgentBuilds, BoxHubDeps, BoxHubServer, BoxRecordStore, create_box_hub};
use async_trait::async_trait;
use orq_api_5::api_pkg::{BOX_NICS_EVENT, BoxAuth, BoxControlMessage, BoxForwardSpec, BoxHello, BoxNic, BoxPathMap, box_methods, box_routes};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxForwardOutcome, BoxHub, BoxHubExt, BoxProcessExt, BoxRequestOptions, BoxSetForwardsOptions, BoxWaitConnectedOptions,
    GithubOidcExpectation, VerifyGithubOidc,
};
use orq_boxes_client_1::boxes::client::connection::{LinkInfo, LinkedBoxConnection, LinkedBoxConnectionOptions};
use orq_boxes_client_1::boxes::client::relay_codec::{RELAY_PROTOCOL_VERSION, RelayFrame, RelayFrameDecoder, encode_relay_text, parse_relay_json};
use orq_boxes_client_1::boxes::client::{ConnectBoxRelayOptions, connect_box_relay};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, local_sys_info};
use orq_boxes_service_1::boxes::hub::auth::hash_secret;
use orq_boxes_service_1::boxes::hub::relay::BoxRelayServer;
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::bootstrap_second_stage;
use orq_config_3::config_pkg::{StoredBox, box_socket_path};
use rt::events::Emitter;
use rt::fetch::{RequestInit, Response};
use rt::net::{Socket, create_connection};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Promise, Result, re};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::rc::Rc;

fn now() -> i64 {
    rt::date::parse_ms("2026-10-20T10:00:00Z").unwrap()
}

fn fake_jwt(payload: Value) -> String {
    let segment = |value: &Value| rt::base64::encode_url(rt::json::stringify(value));
    format!("{}.{}.c2ln", segment(&json!({ "alg": "RS256", "kid": "k" })), segment(&payload))
}

/// The next message as JSON, whose `t` must be this one.
#[track_caller]
fn expect_t(message: BoxControlMessage, t: &str) -> Value {
    let message = rt::json::to_value(&message);
    assert_eq!(message["t"], t, "expected {t}, got {message}");
    message
}
macro_rules! next {
    ($box:expr, $t:literal) => {
        expect_t($box.next().await, $t)
    };
}

fn five_seconds() -> BoxWaitConnectedOptions {
    BoxWaitConnectedOptions { timeout_ms: Some(5_000), ..Default::default() }
}

fn credential_of(box_id: &str, letter: &str) -> String {
    format!("{box_id}.{}", letter.repeat(43))
}
fn plain(_: &mut StoredBox) {}
/// A Blacksmith box dispatched as run `run_id` of `repository`.
fn dispatched(repository: &'static str, run_id: Value) -> impl FnOnce(&mut StoredBox) {
    move |record| {
        record.provider = "blacksmith".into();
        record.provider_ref = json!({ "repository": repository, "runId": run_id }).as_object().cloned();
    }
}

fn bootstrap(token: &str) -> Value {
    json!({ "kind": "bootstrap", "token": token })
}
fn credential(box_id: &str, credential: &str) -> Value {
    json!({ "kind": "credential", "boxId": box_id, "credential": credential })
}
fn github_oidc(box_id: &str, jwt: &str) -> Value {
    json!({ "kind": "github-oidc", "boxId": box_id, "jwt": jwt })
}
fn hello_with(fake: &FakeBox, auth: Value, overrides: impl FnOnce(&mut BoxHello)) {
    let auth: BoxAuth = rt::json::from_value(auth).unwrap();
    fake.hello(auth, overrides, BoxSysInfoOverrides::default());
}
fn hello(fake: &FakeBox, auth: Value) {
    hello_with(fake, auth, |_| {});
}

/// What holds back a check until it is released, while one is set.
type Gate = Rc<RefCell<Option<Promise<()>>>>;
async fn pass(gate: &Gate) {
    let held = gate.borrow().clone();
    if let Some(held) = held {
        held.await;
    }
}

/// The `gh` login of a connecting box waits on the gate, after it told that it was asked.
#[derive(Clone, Default)]
struct GhGate {
    gate: Gate,
    asked: Emitter<()>,
}

/// TS `gateOidc()`: OIDC verdicts wait (a slow GitHub) until the release.
struct OidcGate {
    gate: Gate,
    held: Deferred<()>,
    reached: Deferred<()>,
    _calls: rt::events::Subscription,
}
impl OidcGate {
    fn release(&self) {
        self.gate.replace(None);
        self.held.resolve(());
    }
    /// The verifier was called (the hello is being authenticated).
    async fn reached(&self) {
        self.reached.promise().await;
    }
}

struct Builds(Gate);
#[async_trait(?Send)]
impl BoxAgentBuilds for Builds {
    async fn current(&self) -> Result<Option<String>> {
        pass(&self.0).await;
        Ok(Some("test".into()))
    }
    async fn resolve(&self, _platform: &str) -> Result<Option<BoxAgentBuild>> {
        Ok(None)
    }
}

/// A hub, its server and the records it reads.
struct Hub {
    hub: Rc<dyn BoxHubServer>,
    server: HubServer,
    records: Rc<MemoryRecords>,
    appdir: TempDir,
    oidc_calls: Rc<RefCell<Vec<(String, GithubOidcExpectation)>>>,
    oidc_called: Emitter<()>,
    oidc_gate: Gate,
    /// When set, the version handshake waits for it (the box has its welcome; its link is not attached yet).
    builds_gate: Gate,
    /// When set, a connecting box's `gh` login waits for it.
    gh: GhGate,
}
impl Hub {
    /// Without a relay, at [`now`], with a GitHub that vouches for `org/control`.
    async fn new() -> Self {
        let appdir = temp_dir("orq-hub-");
        let records = MemoryRecords::new();
        let oidc_calls: Rc<RefCell<Vec<(String, GithubOidcExpectation)>>> = Rc::default();
        let (oidc_gate, builds_gate, oidc_called) = (Gate::default(), Gate::default(), Emitter::<()>::default());
        let (calls, gate, called) = (oidc_calls.clone(), oidc_gate.clone(), oidc_called.clone());
        let verify: VerifyGithubOidc = Rc::new(move |jwt, expectation, _| {
            calls.borrow_mut().push((jwt.clone(), expectation.clone()));
            called.emit(&());
            let gate = gate.clone();
            Box::pin(async move {
                pass(&gate).await;
                Ok(if jwt.ends_with(".c2ln") && expectation.repository == "org/control" { Ok(()) } else { Err("bad signature".into()) })
            })
        });
        let urls = Rc::new(|| vec!["https://orq.example:8443/t4".to_owned(), "http://100.64.0.1:47831".to_owned()]);
        let gh = GhGate::default();
        let asked_gh = gh.clone();
        let hub = create_box_hub(BoxHubDeps {
            gh_login: Some(Rc::new(move |_| {
                asked_gh.asked.emit(&());
                let gate = asked_gh.gate.clone();
                Box::pin(async move {
                    pass(&gate).await;
                    Ok(None)
                })
            })),
            builds: Some(Rc::new(Builds(builds_gate.clone()))),
            now: Some(Rc::new(now)),
            relay: Some(false),
            ..BoxHubDeps::new(appdir.path(), records.clone(), verify, urls)
        });
        let server = start_hub_server(hub.clone()).await.unwrap();
        Self { hub, server, records, appdir, oidc_calls, oidc_called, oidc_gate, builds_gate, gh }
    }
    /// With the per-box relay sockets.
    async fn with_relay() -> Self {
        let appdir = temp_dir("orq-hub-relay-");
        let records = MemoryRecords::new();
        let verify: VerifyGithubOidc = Rc::new(|_, _, _| Box::pin(async { Ok(Err("unused".into())) }));
        let hub = create_box_hub(BoxHubDeps::new(appdir.path(), records.clone(), verify, Rc::new(Vec::new)));
        let server = start_hub_server(hub.clone()).await.unwrap();
        Self {
            hub,
            server,
            records,
            appdir,
            oidc_calls: Rc::default(),
            oidc_called: Emitter::default(),
            oidc_gate: Gate::default(),
            builds_gate: Gate::default(),
            gh: GhGate::default(),
        }
    }
    async fn close(self) {
        self.hub.close().await;
        self.server.app.close().await.unwrap();
    }
    async fn connect(&self) -> Rc<FakeBox> {
        FakeBox::connect(&self.server.url).await.unwrap()
    }
    async fn token(&self, box_id: &str) -> String {
        self.hub.issue_bootstrap_token(box_id, 60_000).await.unwrap()
    }
    async fn wait_connected(&self, box_id: &str) -> Rc<dyn BoxConnection> {
        self.hub.wait_connected(box_id, five_seconds()).await.unwrap()
    }
    fn connected(&self, box_id: &str) -> Option<bool> {
        self.hub.get(box_id).map(|connection| connection.connected())
    }
    fn record(&self, box_id: &str) -> Rc<StoredBox> {
        self.records.get(box_id).unwrap()
    }
    fn gate_oidc(&self) -> OidcGate {
        let (held, reached) = (Deferred::new(), Deferred::new());
        self.oidc_gate.replace(Some(held.promise()));
        let called = reached.clone();
        let calls = self.oidc_called.on(move |()| _ = called.resolve(()));
        OidcGate { gate: self.oidc_gate.clone(), held, reached, _calls: calls }
    }
    /// `setForwards`, started now.
    fn set_forwards(&self, box_id: &'static str, forwards: &[BoxForwardSpec], relisten: bool) -> Promise<Result<Vec<BoxForwardOutcome>>> {
        let (hub, forwards) = (self.hub.clone(), forwards.to_vec());
        rt::spawn(async move { hub.set_forwards(box_id, forwards, BoxSetForwardsOptions { relisten }).await })
    }
    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> Response {
        let headers: Vec<(String, String)> = headers.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect();
        rt::fetch(format!("{}{path}", self.server.url), RequestInit { headers: headers.into(), ..Default::default() }).await.unwrap()
    }
    /// A fake box linked to the hub, by its credential or a new token; returns it and its credential (for a reconnect).
    async fn link(&self, box_id: &str, known: Option<&str>) -> (Rc<FakeBox>, String) {
        let fake = self.connect().await;
        match known {
            Some(known) => hello(&fake, credential(box_id, known)),
            None => hello(&fake, bootstrap(&self.token(box_id).await)),
        }
        let welcome = next!(fake, "welcome");
        self.wait_connected(box_id).await;
        let credential = known.map_or_else(|| welcome["credential"].as_str().unwrap().to_owned(), str::to_owned);
        (fake, credential)
    }
}

fn forward(box_port: u16, target: &str) -> BoxForwardSpec {
    BoxForwardSpec { box_port, target: target.into() }
}
fn request_anything(connection: &Rc<dyn BoxConnection>) {
    let connection = connection.clone();
    rt::spawn(async move { _ = connection.request_raw("proc.list", json!({}), BoxRequestOptions::default()).await }).detach();
}
fn same_connection(a: &Rc<dyn BoxConnection>, b: &Rc<dyn BoxConnection>) -> bool {
    Rc::as_ptr(a).cast::<()>() == Rc::as_ptr(b).cast::<()>()
}

/// box hub authentication › bootstrap → welcome with a credential; the token is single-use; the credential works
#[rt::test]
async fn bootstrap_gets_a_credential_that_reconnects() {
    let hub = Hub::new().await;
    hub.records.add("box-boot-0001", plain);
    let token = hub.token("box-boot-0001").await;
    assert!(re!("^box-boot-0001\\.[A-Za-z0-9_-]{43}$").test(&token));
    assert_eq!(hub.record("box-boot-0001").bootstrap_token_hash, Some(hash_secret(&token)));

    let first = hub.connect().await;
    hello(&first, bootstrap(&token));
    let welcome = next!(first, "welcome");
    assert_eq!(welcome["boxId"], "box-boot-0001");
    assert!(welcome["config"]["heartbeatMs"].as_f64().unwrap() > 0.0);
    assert_eq!(welcome["config"]["paths"], json!({ "kind": "identity" }));
    let issued = welcome["credential"].as_str().unwrap().to_owned();
    assert!(issued.starts_with("box-boot-0001."));
    let stored = hub.record("box-boot-0001");
    assert_eq!(stored.credential_hash, Some(hash_secret(&issued)));
    assert_eq!(stored.bootstrap_token_hash, None);
    assert_eq!(stored.bootstrap_expires_at, None);
    let connection = hub.wait_connected("box-boot-0001").await;
    assert!(connection.connected());

    // Replay of the spent token is refused.
    let replay = hub.connect().await;
    hello(&replay, bootstrap(&token));
    assert_eq!(next!(replay, "reject")["code"], "AUTH_FAILED");
    replay.closed.clone().await;

    // The credential reconnects (and replaces the first link).
    let again = hub.connect().await;
    hello(&again, credential("box-boot-0001", &issued));
    let second = next!(again, "welcome");
    assert_eq!(second.get("credential"), None);
    assert_eq!(first.closed.clone().await, 4000);
    assert!(same_connection(&hub.hub.get("box-boot-0001").unwrap(), &connection), "the connection object survives reconnects");
    again.close();
    again.closed.clone().await;
    hub.close().await;
}

/// box hub authentication › an expired bootstrap token is refused
#[rt::test]
async fn an_expired_bootstrap_token_is_refused() {
    let hub = Hub::new().await;
    hub.records.add("box-expired-01", plain);
    let token = hub.token("box-expired-01").await;
    let expire = Box::new(|record: &mut StoredBox| {
        record.bootstrap_expires_at = Some(rt::date::iso(now() - 1));
        Ok(())
    });
    hub.records.update("box-expired-01", expire).await.unwrap();
    let fake = hub.connect().await;
    hello(&fake, bootstrap(&token));
    let reject = next!(fake, "reject");
    assert_eq!(reject["code"], "AUTH_FAILED");
    assert!(reject["message"].as_str().unwrap().contains("expired"), "{reject}");
    hub.close().await;
}

/// box hub authentication › a wrong credential, a forged token and a destroyed box are refused
#[rt::test]
async fn wrong_credentials_and_destroyed_boxes_are_refused() {
    let hub = Hub::new().await;
    hub.records.add("box-cred-0001", |record| record.credential_hash = Some(hash_secret(&credential_of("box-cred-0001", "A"))));
    let wrong = hub.connect().await;
    hello(&wrong, credential("box-cred-0001", &credential_of("box-cred-0001", "B")));
    assert_eq!(next!(wrong, "reject")["code"], "AUTH_FAILED");

    let other_box = hub.connect().await;
    // A credential minted for another box id never authenticates this one.
    hello(&other_box, credential("box-cred-0001", &credential_of("box-other-01", "A")));
    assert_eq!(next!(other_box, "reject")["code"], "AUTH_FAILED");

    let forged = hub.connect().await;
    hello(&forged, bootstrap("nonsense"));
    assert_eq!(next!(forged, "reject")["code"], "AUTH_FAILED");

    hub.records.add("box-gone-0001", |record| {
        record.state = "destroyed".into();
        record.credential_hash = Some(hash_secret(&credential_of("box-gone-0001", "A")));
    });
    let gone = hub.connect().await;
    hello(&gone, credential("box-gone-0001", &credential_of("box-gone-0001", "A")));
    assert_eq!(next!(gone, "reject")["code"], "BOX_DESTROYED");
    hub.close().await;
}

/// box hub authentication › protocol mismatch and a non-hello first frame
#[rt::test]
async fn protocol_mismatch_and_a_non_hello_first_frame() {
    let hub = Hub::new().await;
    let old = hub.connect().await;
    hello_with(&old, bootstrap("x"), |hello| hello.protocol = 2);
    assert_eq!(next!(old, "reject")["code"], "PROTOCOL_MISMATCH");

    let rude = hub.connect().await;
    rude.send(&json!({ "t": "ping", "id": 1 }));
    assert_eq!(rude.closed.clone().await, 1002);
    hub.close().await;
}

/// box hub authentication › GitHub OIDC: verified against the box's dispatch and the daemon origin
#[rt::test]
async fn github_oidc_is_verified_against_the_dispatch() {
    let hub = Hub::new().await;
    hub.records.add("box-mac-00001", dispatched("org/control", json!(1234)));
    let jwt = fake_jwt(json!({ "aud": "https://orq.example:8443", "repository": "org/control" }));
    let fake = hub.connect().await;
    hello(&fake, github_oidc("box-mac-00001", &jwt));
    assert_eq!(next!(fake, "welcome")["boxId"], "box-mac-00001");
    let (seen, expectation) = hub.oidc_calls.borrow().last().unwrap().clone();
    assert_eq!(
        (seen, expectation.repository.as_str(), expectation.run_id.as_str(), expectation.audience.as_str()),
        (jwt.clone(), "org/control", "1234", "https://orq.example:8443")
    );
    fake.close();
    fake.closed.clone().await;

    // A token for another audience never reaches the verifier.
    let calls = hub.oidc_calls.borrow().len();
    let wrong_aud = hub.connect().await;
    hello(&wrong_aud, github_oidc("box-mac-00001", &fake_jwt(json!({ "aud": "https://evil.example" }))));
    assert_eq!(next!(wrong_aud, "reject")["code"], "AUTH_FAILED");
    assert_eq!(hub.oidc_calls.borrow().len(), calls);

    // The verifier's verdict is final.
    hub.records.add("box-mac-00002", dispatched("org/other", json!("9")));
    let refused = hub.connect().await;
    hello(&refused, github_oidc("box-mac-00002", &jwt));
    assert_eq!(next!(refused, "reject")["code"], "AUTH_FAILED");
    hub.close().await;
}

/// box hub authentication › agent-binary route: box auth only
#[rt::test]
async fn the_agent_binary_route_takes_box_auth_only() {
    let hub = Hub::new().await;
    let known = credential_of("box-dl-000001", "A");
    let hash = hash_secret(&known);
    hub.records.add("box-dl-000001", |record| record.credential_hash = Some(hash));
    let token = hub.token("box-dl-000001").await;
    let status = async |headers: &[(&str, &str)]| hub.get("/api/boxes/agent/linux-x64", headers).await.status();
    let bearer = |secret: &str| format!("Bearer {secret}");
    assert_eq!(status(&[]).await, 401);
    assert_eq!(status(&[("authorization", &bearer(&credential_of("box-dl-000001", "C")))]).await, 401);
    // Authenticated, but no build: 404 (not 401).
    assert_eq!(status(&[("authorization", &bearer(&token))]).await, 404);
    assert_eq!(status(&[("authorization", &bearer(&known))]).await, 404);
    // Downloading does not spend the bootstrap token.
    assert_eq!(hub.record("box-dl-000001").bootstrap_token_hash, Some(hash_secret(&token)));
    hub.records.add("box-mac-dl-001", dispatched("org/control", json!("77")));
    let oidc = format!("GitHubOIDC {}", fake_jwt(json!({ "aud": "http://100.64.0.1:47831" })));
    assert_eq!(status(&[("authorization", &oidc), ("x-orq-box-id", "box-mac-dl-001")]).await, 404);
    assert_eq!(status(&[("authorization", &oidc), ("x-orq-box-id", "box-dl-000001")]).await, 401);
    hub.close().await;
}

/// box hub authentication › bootstrap-script route: box auth only, one generic script per variant
#[rt::test]
async fn the_bootstrap_script_route_takes_box_auth_only() {
    let hub = Hub::new().await;
    hub.records.add("box-stage-0001", plain);
    let token = hub.token("box-stage-0001").await;
    let get = async |variant: &str, headers: &[(&str, &str)]| hub.get(&format!("/api/boxes/bootstrap/{variant}"), headers).await;
    let bearer = format!("Bearer {token}");
    assert_eq!(get("container", &[]).await.status(), 401);
    let wrong = format!("Bearer {}", credential_of("box-stage-0001", "C"));
    assert_eq!(get("container", &[("authorization", &wrong)]).await.status(), 401);
    // Authenticated: an unknown variant is 404, not 401.
    assert_eq!(get("windows", &[("authorization", &bearer)]).await.status(), 404);
    for variant in ["posix", "container"] {
        let response = get(variant, &[("authorization", &bearer)]).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.header("content-type"), Some("text/x-shellscript"));
        assert_eq!(response.header("cache-control"), Some("no-store"));
        let script = response.text().await.unwrap();
        assert_eq!(Some(&script), bootstrap_second_stage(variant).as_ref());
        assert!(!script.contains(&token) && !script.contains("box-stage-0001"), "the second stage is generic");
    }
    // Fetching the script does not spend the token: the binary download that follows still works.
    assert_eq!(hub.record("box-stage-0001").bootstrap_token_hash, Some(hash_secret(&token)));
    assert_eq!(hub.get("/api/boxes/agent/linux-x64", &[("authorization", &bearer)]).await.status(), 404);
    hub.close().await;
}

/// box hub authentication › revoke closes the link and refuses the box from then on
#[rt::test]
async fn revoke_closes_the_link_and_refuses_the_box() {
    let hub = Hub::new().await;
    hub.records.add("box-revoke-01", plain);
    let (fake, issued) = hub.link("box-revoke-01", None).await;
    hub.hub.revoke("box-revoke-01").await.unwrap();
    assert_eq!(fake.closed.clone().await, 4001);
    assert_eq!(hub.record("box-revoke-01").credential_hash, None);
    let again = hub.connect().await;
    hello(&again, credential("box-revoke-01", &issued));
    assert_eq!(next!(again, "reject")["code"], "BOX_DESTROYED");
    hub.close().await;
}

/// box hub authentication › disconnectAll drops live links but keeps the box's credential
#[rt::test]
async fn disconnect_all_keeps_the_credential() {
    let hub = Hub::new().await;
    hub.records.add("box-off-0001", plain);
    let (fake, issued) = hub.link("box-off-0001", None).await;
    hub.hub.disconnect_all("plugin turned off");
    assert_eq!(fake.closed.clone().await, 1008);
    assert_eq!(hub.connected("box-off-0001"), Some(false));
    let (again, _) = hub.link("box-off-0001", Some(&issued)).await;
    again.close();
    hub.close().await;
}

/// box hub authentication › box → host requests reach handlers; unknown methods answer UNKNOWN_METHOD
#[rt::test]
async fn box_requests_reach_their_handlers() {
    let hub = Hub::new().await;
    hub.records.add("box-req-00001", plain);
    hub.hub.handle(
        box_methods::GitCredential,
        Rc::new(|context, params, _| {
            let output = format!("box={} op={}\n", context.box_id, rt::json::string(&rt::json::to_value(&params.operation)));
            Box::pin(async move { Ok(rt::json::from_value(json!({ "output": output })).unwrap()) })
        }),
    );
    let token = hub.token("box-req-00001").await;
    let fake = hub.connect().await;
    hello(&fake, bootstrap(&token));
    next!(fake, "welcome");
    fake.send(&json!({ "t": "req", "id": 1, "method": "git.credential", "params": { "operation": "get", "input": "" } }));
    assert_eq!(next!(fake, "res"), json!({ "t": "res", "id": 1, "ok": true, "result": { "output": "box=box-req-00001 op=get\n" } }));
    fake.send(&json!({ "t": "req", "id": 2, "method": "nope.nothing", "params": {} }));
    let unknown = next!(fake, "res");
    assert_eq!(unknown["ok"], false);
    assert_eq!(unknown["error"]["code"], "UNKNOWN_METHOD");
    fake.send(&json!({ "t": "open", "ch": 1, "spec": { "kind": "ssh-agent" } }));
    assert_eq!(next!(fake, "open-failed")["error"]["code"], "UNKNOWN_CHANNEL");
    fake.send(&json!({ "t": "open", "ch": 3 }));
    assert_eq!(next!(fake, "open-failed")["error"]["code"], "UNKNOWN_CHANNEL", "a frame without a spec is refused");
    fake.close();
    fake.closed.clone().await;
    hub.close().await;
}

/// box hub authentication › the NICs a box reports in its hello, then in sys.nics events, are its connection's (malformed entries dropped)
#[rt::test]
async fn the_nics_a_box_reports_are_its_connections() {
    let hub = Hub::new().await;
    hub.records.add("box-nics-0001", plain);
    let token = hub.token("box-nics-0001").await;
    let fake = hub.connect().await;
    let wired = BoxNic {
        name: "enp6s0".into(),
        mac: "02:00:5e:10:00:01".into(),
        ipv4: Some("192.168.50.21".into()),
        prefix_length: Some(24),
        broadcast: Some("192.168.50.255".into()),
        wired: true,
        wol_enabled: None,
    };
    let bad = BoxNic { name: "bad".into(), mac: "not-a-mac".into(), ipv4: None, prefix_length: None, broadcast: None, wired: true, wol_enabled: None };
    let nics = rt::json::to_value(&[wired.clone(), bad]);
    hello_with(&fake, bootstrap(&token), |hello| hello.nics = Some(rt::json::from_value(nics).unwrap()));
    next!(fake, "welcome");
    let connection = hub.hub.wait_connected("box-nics-0001", BoxWaitConnectedOptions::default()).await.unwrap();
    assert_eq!(connection.nics(), Some(vec![wired.clone()]));

    let changed = Deferred::new();
    let seen = changed.clone();
    let events = connection.on_event(BOX_NICS_EVENT, Rc::new(move |_| _ = seen.resolve(())));
    let unplugged = BoxNic { ipv4: None, prefix_length: None, broadcast: None, wol_enabled: Some(true), ..wired };
    fake.send(&json!({ "t": "event", "name": BOX_NICS_EVENT, "data": { "nics": [unplugged] } }));
    changed.promise().await;
    events.off();
    assert_eq!(connection.nics(), Some(vec![unplugged]));
    fake.close();
    fake.closed.clone().await;
    hub.close().await;
}

/// box hub authentication › setForwards listens now and resolves with each listen's outcome; a reconnect gets the list in its welcome, not replayed
#[rt::test]
async fn set_forwards_resolves_with_each_outcome() {
    let hub = Hub::new().await;
    hub.records.add("box-fwd-00001", plain);
    let (fake, issued) = hub.link("box-fwd-00001", None).await;
    let connection = hub.wait_connected("box-fwd-00001").await;
    let list = [forward(4100, "fwd-a"), forward(4101, "fwd-b")];
    let set = hub.set_forwards("box-fwd-00001", &list, false);
    for _ in 0..2 {
        let req = next!(fake, "req");
        assert_eq!(req["method"], "forward.listen");
        if req["params"]["boxPort"] == 4101 {
            fake.send(&json!({ "t": "res", "id": req["id"], "ok": false, "error": { "code": "EADDRINUSE", "message": "address already in use" } }));
        } else {
            fake.send(&json!({ "t": "res", "id": req["id"], "ok": true, "result": null }));
        }
    }
    assert_eq!(outcomes(&set.await.unwrap()), [(4100, None), (4101, Some("EADDRINUSE".to_owned()))]);
    // `relisten`: every port is listened again, the unchanged ones too.
    let relistened = hub.set_forwards("box-fwd-00001", &list, true);
    let mut ports = Vec::new();
    for _ in 0..2 {
        let (message, done) = (fake.next(), relistened.clone());
        let ended: Promise<Option<BoxControlMessage>> = rt::spawn(async move {
            _ = done.await;
            None
        });
        let message = rt::promise::race([rt::spawn(async move { Some(message.await) }), ended]).await;
        let req = expect_t(message.expect("a listen was sent for each port"), "req");
        assert_eq!(req["method"], "forward.listen");
        ports.push(req["params"]["boxPort"].as_i64().unwrap());
        fake.send(&json!({ "t": "res", "id": req["id"], "ok": true, "result": null }));
    }
    ports.sort_unstable();
    assert_eq!(ports, [4100, 4101]);
    assert_eq!(relistened.await.unwrap().len(), 2);

    let again = hub.connect().await;
    hello(&again, credential("box-fwd-00001", &issued));
    assert_eq!(next!(again, "welcome")["config"]["forwards"], rt::json::to_value(&list));
    hub.wait_connected("box-fwd-00001").await;
    // The next request the box sees is this one: nothing re-sent the forwards on top of the welcome.
    request_anything(&connection);
    assert_eq!(next!(again, "req")["method"], "proc.list");
    again.close();
    again.closed.clone().await;
    hub.close().await;
}
fn outcomes(outcomes: &[BoxForwardOutcome]) -> Vec<(u16, Option<String>)> {
    outcomes.iter().map(|outcome| (outcome.box_port, outcome.error.as_ref().and_then(|error| error.code().map(str::to_owned)))).collect()
}

/// box hub authentication › a forward list set while a reconnecting box is in its handshake is sent once its link is up
#[rt::test]
async fn a_forward_list_set_during_the_handshake_is_sent_after_it() {
    let hub = Hub::new().await;
    hub.records.add("box-fwd-00002", plain);
    let (fake, issued) = hub.link("box-fwd-00002", None).await;
    let connection = hub.wait_connected("box-fwd-00002").await;
    let set = hub.set_forwards("box-fwd-00002", &[forward(4200, "fwd-old")], false);
    let listen = next!(fake, "req");
    fake.send(&json!({ "t": "res", "id": listen["id"], "ok": true, "result": null }));
    set.await.unwrap();

    let held = Deferred::new();
    hub.builds_gate.replace(Some(held.promise()));
    let again = hub.connect().await;
    hello(&again, credential("box-fwd-00002", &issued));
    assert_eq!(next!(again, "welcome")["config"]["forwards"], json!([{ "boxPort": 4200, "target": "fwd-old" }]));
    // The welcome went out with the old list; the handshake is still running.
    let sent = hub.set_forwards("box-fwd-00002", &[forward(4201, "fwd-new")], false).await.unwrap();
    assert!(sent.is_empty(), "no link to send it on yet");
    hub.builds_gate.replace(None);
    held.resolve(());
    hub.wait_connected("box-fwd-00002").await;
    request_anything(&connection);
    let unlisten = next!(again, "req");
    assert_eq!(json!([unlisten["method"], unlisten["params"]]), json!(["forward.unlisten", { "boxPort": 4200 }]), "the welcome's stale port is given up first");
    again.send(&json!({ "t": "res", "id": unlisten["id"], "ok": true, "result": null }));
    let mut listens = Vec::new();
    for _ in 0..2 {
        let req = next!(again, "req");
        let result = if req["method"] == "proc.list" { json!([]) } else { Value::Null };
        again.send(&json!({ "t": "res", "id": req["id"], "ok": true, "result": result }));
        if req["method"] == "forward.listen" {
            listens.push(req["params"].clone());
        }
    }
    assert_eq!(listens.first(), Some(&json!({ "boxPort": 4201, "target": "fwd-new" })));
    again.close();
    again.closed.clone().await;
    hub.close().await;
}

/// box hub authentication › a box revoked while its GitHub OIDC check is pending is refused, not linked
#[rt::test]
async fn a_box_revoked_during_its_oidc_check_is_refused() {
    let hub = Hub::new().await;
    hub.records.add("box-oidc-rev01", dispatched("org/control", json!(77)));
    let gate = hub.gate_oidc();
    let fake = hub.connect().await;
    let jwt = fake_jwt(json!({ "aud": "https://orq.example:8443", "repository": "org/control" }));
    hello(&fake, github_oidc("box-oidc-rev01", &jwt));
    gate.reached().await;
    hub.hub.revoke("box-oidc-rev01").await.unwrap();
    gate.release();
    assert_eq!(next!(fake, "reject")["code"], "BOX_DESTROYED");
    assert_ne!(hub.connected("box-oidc-rev01"), Some(true));
    hub.close().await;
}

/// box hub authentication › a box whose socket closes while its gh login is resolved is never linked
#[rt::test]
async fn a_box_gone_during_its_gh_login_is_never_linked() {
    let hub = Hub::new().await;
    hub.records.add("box-gh-gone01", plain);
    hub.records.add("box-gh-next01", plain);
    let (held, asked) = (Deferred::new(), Deferred::new());
    hub.gh.gate.replace(Some(held.promise()));
    let reached = asked.clone();
    let _asked = hub.gh.asked.on(move |()| _ = reached.resolve(()));
    let connected: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = connected.clone();
    let _changes = hub.hub.on_connection_change(Rc::new(move |id, up| {
        if up {
            seen.borrow_mut().push(id.to_owned());
        }
    }));
    let gone = hub.connect().await;
    hello(&gone, bootstrap(&hub.token("box-gh-gone01").await));
    asked.promise().await;
    gone.close();
    gone.closed.clone().await;
    hub.gh.gate.replace(None);
    held.resolve(());

    // The next box links after the first one's turn.
    let (next, _) = hub.link("box-gh-next01", None).await;
    assert_eq!(*connected.borrow(), ["box-gh-next01"]);
    assert_eq!(hub.connected("box-gh-gone01"), None);
    next.close();
    next.closed.clone().await;
    hub.close().await;
}

/// box hub authentication › before its hello is authenticated a box can send only small frames, and only a little
#[rt::test]
async fn before_authentication_a_box_can_send_only_a_little() {
    let hub = Hub::new().await;
    // One frame over the pre-auth limit: refused by ws before it is buffered.
    let big = hub.connect().await;
    big.send(&json!({ "t": "hello", "padding": "x".repeat(100 * 1024) }));
    assert_eq!(big.closed.clone().await, 1009);

    // Small frames piling up while the hello is being checked.
    hub.records.add("box-oidc-early", dispatched("org/control", json!(78)));
    let gate = hub.gate_oidc();
    let chatty = hub.connect().await;
    let jwt = fake_jwt(json!({ "aud": "https://orq.example:8443", "repository": "org/control" }));
    hello(&chatty, github_oidc("box-oidc-early", &jwt));
    gate.reached().await;
    for _ in 0..3 {
        chatty.send(&json!({ "t": "event", "name": "noise", "data": "y".repeat(40 * 1024) }));
    }
    assert_eq!(chatty.closed.clone().await, 1008);
    gate.release();

    // Once authenticated, large control frames are fine.
    hub.records.add("box-big-frame1", plain);
    let token = hub.token("box-big-frame1").await;
    let linked = hub.connect().await;
    hello(&linked, bootstrap(&token));
    next!(linked, "welcome");
    linked.send(&json!({ "t": "event", "name": "big", "data": "z".repeat(1024 * 1024) }));
    linked.send(&json!({ "t": "req", "id": 1, "method": "nope.nothing", "params": {} }));
    assert_eq!(next!(linked, "res")["id"], 1);
    linked.close();
    linked.closed.clone().await;
    hub.close().await;
}

/// box hub authentication › the user-auth exemption names exactly the box routes
#[rt::test]
async fn the_user_auth_exemption_names_exactly_the_box_routes() {
    let mut routes = BOX_HUB_PUBLIC_ROUTES.to_vec();
    routes.sort_unstable();
    assert_eq!(routes, ["/api/boxes/agent/:platform", "/api/boxes/bootstrap/:variant", "/api/boxes/connect", "/api/boxes/pair/:code"]);
    assert_eq!(box_routes::bootstrap_script("container"), "/api/boxes/bootstrap/container");
}

fn relay_to(box_id: &str) -> ConnectBoxRelayOptions {
    ConnectBoxRelayOptions { box_id: box_id.into(), ..Default::default() }
}

/// box hub relay across a dropped link › relay clients learn the box is away before their channels close, so a viewer waits to reattach
#[rt::test]
async fn relay_clients_learn_the_box_is_away_first() {
    let hub = Hub::with_relay().await;
    hub.records.add("box-relay-0001", plain);
    let (first, _) = hub.link("box-relay-0001", None).await;
    // The hub's relay socket appears once the box has connected.
    let relay = connect_box_relay(&box_socket_path(hub.appdir.path(), "box-relay-0001"), relay_to("box-relay-0001")).await.unwrap();
    let viewer = relay.attach("agent-1", 0).unwrap();
    let spawned = Deferred::new();
    let spawn = spawned.clone();
    viewer.once_spawn(move || _ = spawn.resolve(()));
    let open = next!(first, "open");
    first.send(&json!({ "t": "opened", "ch": open["ch"], "info": { "pid": 42, "droppedBytes": 0 } }));
    spawned.promise().await;
    let connected_at_detach = Deferred::new();
    let (detached, link) = (connected_at_detach.clone(), relay.clone());
    viewer.on_detached(move || _ = detached.resolve(link.connected()));
    first.socket.terminate();
    assert!(!connected_at_detach.promise().await, "the relay reported the drop before the channel closed");
    relay.close();
    hub.close().await;
}

/// A raw relay client and its text frames, kept.
struct RawFrames {
    socket: Socket,
    frames: Rc<RefCell<Vec<Map<String, Value>>>>,
    arrived: Emitter<()>,
}
impl RawFrames {
    fn connect(path: &str) -> Self {
        let socket = create_connection(path);
        let decoder = RelayFrameDecoder::new();
        let raw = RawFrames { socket: socket.clone(), frames: Rc::default(), arrived: Emitter::default() };
        let (frames, arrived) = (raw.frames.clone(), raw.arrived.clone());
        socket.on_data(move |chunk| {
            for frame in decoder.push(chunk).unwrap() {
                let RelayFrame::Text { text } = frame else { continue };
                if let Some(message) = parse_relay_json(&text) {
                    frames.borrow_mut().push(message);
                }
            }
            arrived.emit(&());
        });
        raw
    }
    fn write(&self, message: Value) {
        self.socket.write(encode_relay_text(&rt::json::stringify(&message)));
    }
    /// The first frame that matches, waiting for it.
    async fn wait(&self, matches: impl Fn(&Map<String, Value>) -> bool + 'static) -> Value {
        let found = Deferred::new();
        let (frames, resolved) = (self.frames.clone(), found.clone());
        let check = move || {
            if let Some(frame) = frames.borrow().iter().find(|frame| matches(frame)) {
                resolved.resolve(Value::from(frame.clone()));
            }
        };
        check();
        let arrivals = self.arrived.on(move |()| check());
        let frame = found.promise().await;
        arrivals.off();
        frame
    }
}

/// box hub relay across a dropped link › a relay closed while it is still starting leaves no socket
#[rt::test]
async fn a_relay_closed_while_starting_leaves_no_socket() {
    let appdir = temp_dir("orq-hub-relay-");
    let path = box_socket_path(appdir.path(), "box-relay-0003");
    let info = LinkInfo {
        sys: Rc::new(local_sys_info(BoxSysInfoOverrides::default())),
        paths: BoxPathMap::Identity,
        agent_version: "test".into(),
        procs: Vec::new(),
        capabilities: None,
        ssh_host_key: None,
        nics: None,
    };
    let connection = LinkedBoxConnection::new("box-relay-0003", info, LinkedBoxConnectionOptions::default());
    let relay = BoxRelayServer::new("box-relay-0003", connection, &path, None);
    let starting = relay.clone();
    let started = rt::spawn(async move { starting.start().await });
    relay.close().await;
    started.await.unwrap();
    assert_eq!(rt::fs::lstat(&path).await.unwrap_err().code(), Some("ENOENT"));
}

/// box hub relay across a dropped link › an open relayed while the box is away waits for the link instead of failing
#[rt::test]
async fn an_open_relayed_while_away_waits_for_the_link() {
    let hub = Hub::with_relay().await;
    hub.records.add("box-relay-0002", plain);
    let (first, issued) = hub.link("box-relay-0002", None).await;
    let path = box_socket_path(hub.appdir.path(), "box-relay-0002");
    // The relay socket is up once a client gets through it.
    connect_box_relay(&path, relay_to("box-relay-0002")).await.unwrap().close();
    let away = Deferred::new();
    let dropped = away.clone();
    let changes = hub.hub.on_connection_change(Rc::new(move |id, connected| {
        if id == "box-relay-0002" && !connected {
            dropped.resolve(());
        }
    }));
    first.socket.terminate();
    away.promise().await;
    changes.off();

    // A raw relay client: hello, then an open while the box is not connected.
    let raw = RawFrames::connect(&path);
    let write = |message| raw.write(message);
    write(json!({ "t": "relay-hello", "protocol": RELAY_PROTOCOL_VERSION, "boxId": "box-relay-0002" }));
    let welcome = raw.wait(|frame| frame["t"] == "relay-welcome").await;
    assert_eq!(welcome["connected"], false);
    write(json!({ "t": "open", "ch": 2, "spec": { "kind": "attach", "procId": "agent-2", "fromOffset": 7 } }));
    // Input written before the open went out is delivered after it, in order.
    write(json!({ "t": "resize", "ch": 2, "cols": 90, "rows": 30 }));

    let (again, _) = hub.link("box-relay-0002", Some(&issued)).await;
    let open = next!(again, "open");
    assert_eq!(open["spec"], json!({ "kind": "attach", "procId": "agent-2", "fromOffset": 7 }));
    let resize = next!(again, "resize");
    assert_eq!(json!([resize["ch"], resize["cols"], resize["rows"]]), json!([open["ch"], 90, 30]));
    again.send(&json!({ "t": "opened", "ch": open["ch"], "info": { "pid": 9, "droppedBytes": 0 } }));
    let opened = raw.wait(|frame| frame["t"] == "opened" || frame["t"] == "open-failed").await;
    assert_eq!(opened, json!({ "t": "opened", "ch": 2, "info": { "pid": 9, "droppedBytes": 0 } }));
    again.close();
    again.closed.clone().await;
    raw.socket.destroy();
    hub.close().await;
}

/// A frame of a relayed channel keeps what this daemon's build does not know, both ways, and so do the box's facts.
#[rt::test]
async fn relayed_frames_keep_what_this_build_does_not_know() {
    let hub = Hub::with_relay().await;
    hub.records.add("box-relay-0003", plain);
    let (first, _) = hub.link("box-relay-0003", None).await;
    let path = box_socket_path(hub.appdir.path(), "box-relay-0003");
    connect_box_relay(&path, relay_to("box-relay-0003")).await.unwrap().close();
    let raw = RawFrames::connect(&path);
    raw.write(json!({ "t": "relay-hello", "protocol": RELAY_PROTOCOL_VERSION, "boxId": "box-relay-0003" }));
    raw.wait(|frame| frame["t"] == "relay-welcome").await;

    let spec = json!({ "kind": "exec", "args": [], "command": "x", "priority": "low", "pty": null });
    raw.write(json!({ "t": "open", "ch": 2, "spec": spec, "trace": 1 }));
    let open = next!(first, "open");
    assert_eq!(rt::json::stringify(&open["spec"]), rt::json::stringify(&spec));
    raw.write(json!({ "t": "resize", "ch": 2, "cols": 90, "rows": 30, "pixelWidth": 900 }));
    let resize = next!(first, "resize");
    assert_eq!(rt::json::stringify(&resize), format!(r#"{{"t":"resize","ch":{},"cols":90,"rows":30,"pixelWidth":900}}"#, open["ch"]));

    first.send(&json!({ "t": "exit", "ch": open["ch"], "code": 0, "signal": null, "coreDumped": false }));
    let exit = raw.wait(|frame| frame["t"] == "exit").await;
    assert_eq!(rt::json::stringify(&exit), r#"{"t":"exit","ch":2,"code":0,"signal":null,"coreDumped":false}"#);
    raw.socket.destroy();
    hub.close().await;
}
