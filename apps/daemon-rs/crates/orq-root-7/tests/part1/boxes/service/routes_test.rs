//! Port of apps/daemon/src/boxes/service/routes.test.ts
//!
//! The project routes and the plugin's routes, through the real fastify handlers with a box service over fakes. A rented box never connects here:
//! its setup stops at `connect` (the lifecycle tests run it to the end). The paired-machine tests connect theirs by hand.
use crate::boxes::remote::fs::routes_test::NoBrowsers;
use crate::desktops::http_routes_test::Desktops;
use crate::support::{FakeSessions, LOCAL, resolved, server};
use async_trait::async_trait;
use fastify::{Fastify, Inject, InjectResponse};
use orq_api_5::api_pkg::{BoxKind, BoxProviderId};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPrincipal, CallerPrincipal, PRINCIPAL_TOKEN_HEADER};
use orq_boxes_1::boxes::contracts::{BoxRegistry, ProjectLocation};
use orq_boxes_client_1::boxes::testing::{LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_providers_2::boxes::providers::byo::byo_adapter;
use orq_boxes_service_1::boxes::tailscale::local::{CommandRunner, DaemonHttpAddress, LocalTailscaleDeps, RunResult, create_local_tailscale};
use orq_boxes_service_2::boxes::service::testing::{
    FakeAdapter, FakeAdapterOptions, TestService, TestServiceOptions, connect_provider, test_box_service, until,
};
use orq_boxes_service_2::boxes::service::{BoxService, CreateTemporaryBoxRequest};
use orq_boxes_service_2::machines::ports::{MachineAccessPort, MachineBoxPolicy};
use orq_config_3::config_pkg::{MachineCapability, StoredBox};
use orq_mcp_6::mcp::principal::mint_principal_token;
use orq_root_3::saved_prompts::{SavedPromptsService, SavedPromptsServiceOptions};
use orq_root_7::daemon_index::{GitAccounts, Services, TodoLists};
use rt::console::silent;
use rt::events::Subscription;
use rt::fetch::{FetchFn, FetchOverrideGuard, Response, ResponseInit, fetch_fn, override_fetch};
use rt::fs::MkdirOptions;
use rt::json::Value;
use rt::path::join;
use rt::process::ExecException;
use rt::testing::{TempDir, temp_dir};
use rt::{Error, fs};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Nothing is listed or kept: a deleted project has no to-dos and no git binding.
struct Nothing;
impl TodoLists for Nothing {}
#[async_trait(?Send)]
impl GitAccounts for Nothing {}

#[derive(Default)]
struct Options {
    /// The daemon has no public origin.
    no_origin: bool,
    fetch: Option<FetchFn>,
    tailscale: Option<CommandRunner>,
    byo: bool,
}

struct Harness {
    test: TestService,
    root: TempDir,
    workspaces_dir: String,
    adapter: Rc<FakeAdapter>,
    app: Fastify,
    _fetch: Option<FetchOverrideGuard>,
}

async fn harness(options: Options) -> Harness {
    let fetch = options.fetch.map(override_fetch);
    let root = temp_dir("orq-box-routes-");
    let workspaces_dir = root.join("workspaces");
    fs::mkdir(&join(&[&workspaces_dir, "acme"]), MkdirOptions::RECURSIVE).await.unwrap();
    let adapter = FakeAdapter::new(FakeAdapterOptions::default());
    let (no_origin, tailscale) = (options.no_origin, options.tailscale);
    let mut service = TestServiceOptions::new(root.path());
    service.adapters.push(adapter.clone());
    if options.byo {
        service.adapters.push(byo_adapter());
    }
    service.overrides = Some(Box::new(move |deps| {
        if no_origin {
            deps.public_origin = Rc::new(|| None);
        }
        if let Some(run) = tailscale {
            let daemon_http: Rc<dyn Fn() -> DaemonHttpAddress> = Rc::new(|| DaemonHttpAddress { host: "127.0.0.1".into(), port: 47831 });
            deps.daemon_http = Some(daemon_http.clone());
            let user: Rc<dyn Fn() -> String> = Rc::new(|| "orq".into());
            deps.local_tailscale =
                Some(create_local_tailscale(LocalTailscaleDeps { run: Some(run), user: Some(user), ..LocalTailscaleDeps::new(daemon_http) }));
        }
    }));
    let test = test_box_service(service);
    test.service.start().await;
    let dir = workspaces_dir.clone();
    let workspaces: Rc<dyn Fn() -> String> = Rc::new(move || dir.clone());
    let saved_prompts = SavedPromptsService::new(SavedPromptsServiceOptions {
        file: root.join("saved-prompts.json"),
        workspaces_dir: workspaces.clone(),
        fs_root: workspaces,
        git: None,
        logger: Some(silent()),
    });
    let services = Services {
        boxes: Some(test.service.clone()),
        sessions: Some(Rc::new(FakeSessions::default())),
        browsers: Some(Rc::new(NoBrowsers)),
        desktops: Some(Rc::new(Desktops::default())),
        todos: Some(Rc::new(Nothing)),
        saved_prompts: Some(saved_prompts),
        accounts: Some(Rc::new(Nothing)),
        ..Services::default()
    };
    let app = server(resolved(&root.join("daemon"), &workspaces_dir), services, LOCAL);
    Harness { test, root, workspaces_dir, adapter, app, _fetch: fetch }
}

impl Harness {
    /// With the fake provider's credentials stored.
    async fn connected(options: Options) -> Self {
        let h = harness(options).await;
        connect_provider(&h.test.service, &h.adapter).await.unwrap();
        h
    }
    fn service(&self) -> &Rc<BoxService> {
        &self.test.service
    }
    async fn call(&self, method: &str, url: &str) -> InjectResponse {
        crate::support::call(&self.app, method, url).await
    }
    async fn send(&self, method: &str, url: &str, payload: Value) -> InjectResponse {
        crate::support::send(&self.app, method, url, &payload).await
    }
    async fn json(&self, url: &str) -> Value {
        json_of(&self.call("GET", url).await)
    }
    /// `POST /api/workspaces/acme/projects`.
    async fn create(&self, payload: Value) -> InjectResponse {
        self.send("POST", "/api/workspaces/acme/projects", payload).await
    }
    async fn projects(&self) -> Vec<Value> {
        self.json("/api/workspaces/acme/projects").await.as_array().unwrap().clone()
    }
    fn record(&self, box_id: &str) -> Rc<StoredBox> {
        self.service().registry.get(box_id).unwrap()
    }
    /// Resolves once `predicate` holds for the box (checked on every record change).
    async fn until(&self, box_id: &str, predicate: impl Fn(&StoredBox) -> bool + 'static) {
        let (registry, id) = (self.service().registry.clone(), box_id.to_owned());
        until(self.service(), move || registry.get(&id).is_some_and(|record| predicate(&record))).await;
    }
    async fn close(self) {
        self.test.service.stop().await;
        self.app.close().await.unwrap();
    }
}

fn json_of(response: &InjectResponse) -> Value {
    response.json().unwrap_or_else(|_| panic!("{}: {}", response.status_code, response.body()))
}
fn code_of(response: &InjectResponse) -> Value {
    json_of(response)["code"].clone()
}
/// `field` of every entry of `list`.
fn strings(list: &Value, field: &str) -> Vec<String> {
    list.as_array().unwrap().iter().map(|entry| entry[field].as_str().unwrap().to_owned()).collect()
}
fn kind<'a>(kinds: &'a Value, name: &str) -> &'a Value {
    kinds["kinds"].as_array().unwrap().iter().find(|entry| entry["kind"] == name).unwrap()
}
fn location() -> Value {
    json!({ "kind": "box", "boxKind": "linux", "provider": "hetzner", "size": "big", "region": "ash" })
}
/// The location with `field` set to `value` (`Null`: absent).
fn location_with(field: &str, value: Value) -> Value {
    let mut location = location();
    if value.is_null() {
        location.as_object_mut().unwrap().remove(field);
    } else {
        location[field] = value;
    }
    location
}

/// creating a project in a box answers at once with the project and its provisioning box
#[rt::test]
async fn creating_a_project_in_a_box_answers_at_once_with_its_provisioning_box() {
    let h = Harness::connected(Options::default()).await;
    let res = h.create(json!({ "source": "empty", "name": "app", "location": location() })).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    let project = json_of(&res);
    assert_eq!(project["path"], join(&[&h.workspaces_dir, "acme", "app"]));
    assert_eq!(project["box"]["state"], "provisioning");
    assert_eq!(project["box"]["provider"], "hetzner");
    assert!(fs::readdir(project["path"].as_str().unwrap()).await.unwrap().is_empty(), "an empty host stub");

    let listed = h.projects().await.into_iter().find(|entry| entry["name"] == "app").unwrap();
    assert_eq!(listed["box"]["boxId"], project["box"]["boxId"]);
    h.close().await;
}

/// a cloned box project lists its repo fields from the record and keeps the template command
#[rt::test]
async fn a_cloned_box_project_lists_its_repo_fields_and_keeps_the_template_command() {
    let h = Harness::connected(Options::default()).await;
    // The workspace's git account comes from workspaces.json.
    fs::mkdir(&h.root.join("daemon"), MkdirOptions::RECURSIVE).await.unwrap();
    let workspace =
        json!({ "name": "acme", "createdAt": "2026-01-01T00:00:00.000Z", "isArchived": false, "archivedProjects": [], "gitAccountId": "acct" });
    let meta = json!({ "version": 1, "workspaces": [workspace] });
    fs::write_file(&h.root.join("daemon/workspaces.json"), rt::json::stringify(&meta)).await.unwrap();
    let cloned = h.create(json!({ "source": "clone", "url": "git@github.com:acme/app.git", "location": location() })).await;
    assert_eq!(cloned.status_code, 200, "{}", cloned.body());
    let app = h.projects().await.into_iter().find(|entry| entry["name"] == "app").unwrap();
    assert_eq!(app["repoKey"], "github.com/acme/app");
    assert_eq!(app["repoName"], "acme/app");
    assert_eq!(app["cloneUrl"], "git@github.com:acme/app.git");
    let project = h.record(app["box"]["boxId"].as_str().unwrap()).project.clone().flatten().unwrap();
    assert_eq!(project.extra["gitAccountId"], "acct");

    let command = "npx create-next-app@latest .";
    let templated = h.create(json!({ "source": "empty", "name": "site", "location": location(), "templateCommand": command })).await;
    assert_eq!(templated.status_code, 200, "{}", templated.body());
    let project = h.record(json_of(&templated)["box"]["boxId"].as_str().unwrap()).project.clone().flatten().unwrap();
    assert_eq!(project.source.as_deref(), Some("template"));
    assert_eq!(project.template_command.as_deref(), Some(command));
    h.close().await;
}

/// the location is validated before anything is created
#[rt::test]
async fn the_location_is_validated_before_anything_is_created() {
    let h = harness(Options::default()).await;
    let not_connected = h.create(json!({ "name": "a", "location": location() })).await;
    assert_eq!(not_connected.status_code, 409);
    assert_eq!(code_of(&not_connected), "BOX_PROVIDER_NOT_CONFIGURED");
    connect_provider(h.service(), &h.adapter).await.unwrap();
    for (bad, status, code) in [
        (location_with("provider", json!("nope")), 400, "BOX_INVALID_REQUEST"),
        (location_with("boxKind", json!("macos")), 400, "BOX_UNSUPPORTED"),
        (location_with("size", json!("huge")), 400, "BOX_INVALID_REQUEST"),
        (location_with("size", json!("small")), 400, "BOX_INVALID_REQUEST"),
        (location_with("region", Value::Null), 400, "BOX_INVALID_REQUEST"),
    ] {
        let res = h.create(json!({ "name": "a", "location": bad })).await;
        assert_eq!(res.status_code, status, "{bad} → {}", res.body());
        assert_eq!(code_of(&res), code);
    }
    let multiline = h.create(json!({ "name": "a", "location": location(), "templateCommand": "echo hi\nrm -rf /" })).await;
    assert_eq!(multiline.status_code, 400, "{}", multiline.body());
    assert_eq!(code_of(&multiline), "BOX_INVALID_REQUEST");
    let clone = h.create(json!({ "source": "clone", "url": "git@github.com:a/b.git", "location": location() })).await;
    assert_eq!(clone.status_code, 400, "no git account on the workspace");
    assert!(h.adapter.creates.borrow().is_empty());
    assert!(h.service().registry.list().is_empty());
    assert!(fs::readdir(&join(&[&h.workspaces_dir, "acme"])).await.unwrap().is_empty(), "no stub left behind");

    h.test.set_enabled(false);
    let off = h.create(json!({ "name": "a", "location": location() })).await;
    assert_eq!(off.status_code, 409);
    assert_eq!(code_of(&off), "BOXES_DISABLED");
    h.close().await;
}

/// without a route to this daemon no box project can be created
#[rt::test]
async fn without_a_route_to_this_daemon_no_box_project_can_be_created() {
    let h = Harness::connected(Options { no_origin: true, ..Options::default() }).await;
    let res = h.create(json!({ "name": "a", "location": location() })).await;
    assert_eq!(res.status_code, 409);
    assert_eq!(code_of(&res), "BOX_CONNECTION_NOT_CONFIGURED");
    h.close().await;
}

/// deleting a box project destroys the box first; a failed destroy keeps the project
#[rt::test]
async fn deleting_a_box_project_destroys_the_box_first_and_a_failed_destroy_keeps_the_project() {
    let h = Harness::connected(Options::default()).await;
    let created = json_of(&h.create(json!({ "name": "app", "location": location() })).await);
    let (box_id, path) = (created["box"]["boxId"].as_str().unwrap(), created["path"].as_str().unwrap());
    h.until(box_id, |record| record.provider_ref.is_some()).await;

    h.adapter.fail_destroy.replace(Some(Error::new("provider is down")));
    let failed = h.call("DELETE", "/api/workspaces/acme/projects/app").await;
    assert_eq!(failed.status_code, 502);
    assert_eq!(code_of(&failed), "BOX_PROVIDER_ERROR");
    assert!(fs::stat(path).await.unwrap().is_directory(), "the project is kept");
    assert_eq!(h.record(box_id).state, "destroy-failed");
    assert_eq!(h.projects().await[0]["box"]["state"], "destroy-failed");

    h.adapter.fail_destroy.replace(None);
    assert_eq!(h.call("DELETE", "/api/workspaces/acme/projects/app").await.status_code, 204);
    assert!(fs::stat(path).await.is_err());
    let record = h.record(box_id);
    assert_eq!(record.state, "destroyed");
    assert_eq!(record.destroyed_reason, Some(Some("deleted".to_owned())));
    assert!(record.extra["projectDeletedAt"].is_string());
    assert!(h.adapter.instances.borrow().is_empty());
    // The path is free again: a new project of the same name is not taken for the old box's.
    assert!(matches!(h.service().registry.locate(path), ProjectLocation::Host));
    h.close().await;
}

/// Every request is answered with Orquester's 401; the URLs asked.
fn answers_401() -> (FetchFn, Rc<RefCell<Vec<String>>>) {
    let fetched: Rc<RefCell<Vec<String>>> = Rc::default();
    let urls = fetched.clone();
    let fetch = fetch_fn(move |url, _| {
        urls.borrow_mut().push(url);
        async { Response::new("unauthorized", ResponseInit { status: 401, ..ResponseInit::default() }) }
    });
    (fetch, fetched)
}

/// plugin routes: boxes, providers, kinds and offers, connection, refusals
#[rt::test]
async fn plugin_routes_answer_boxes_providers_offers_connection_and_refusals() {
    let (fetch, fetched) = answers_401();
    let h = harness(Options { fetch: Some(fetch), ..Options::default() }).await;
    let hetzner = "/api/boxes/providers/hetzner";
    let bad = h.send("PUT", hetzner, json!({ "credentials": { "apiKey": "wrong-key-0000" } })).await;
    assert_eq!(bad.status_code, 400);
    assert_eq!(code_of(&bad), "BOX_PROVIDER_ERROR");
    assert!(!h.service().settings.configured(BoxProviderId::Hetzner), "nothing saved");
    assert_eq!(h.send("PUT", hetzner, json!({ "credentials": {} })).await.status_code, 400);

    let good = h.send("PUT", hetzner, json!({ "credentials": { "apiKey": FakeAdapter::VALID_KEY } })).await;
    assert_eq!(good.status_code, 200, "{}", good.body());
    assert_eq!(json_of(&good)["status"], "connected");
    assert_eq!(json_of(&good)["keyHint"], "1234");
    assert!(!good.body().contains(FakeAdapter::VALID_KEY), "the key never comes back");
    let providers = h.json("/api/boxes/providers").await;
    assert_eq!(providers["providers"][0]["status"], "connected");
    assert!(providers["providers"][0].get("windowsImage").is_none());
    let image = h.call("POST", "/api/boxes/providers/hetzner/windows-image").await;
    assert_eq!(image.status_code, 409);
    assert_eq!(code_of(&image), "BOX_UNSUPPORTED");
    assert_eq!(h.call("POST", "/api/boxes/providers/nope/windows-image").await.status_code, 404);

    let kinds = h.json("/api/boxes/kinds").await;
    let linux = json!({ "kind": "linux", "providers": ["hetzner"], "fromHourlyUsd": 0.05, "maxLifetimeMinutes": null, "unavailableReason": null });
    assert_eq!(*kind(&kinds, "linux"), linux);
    assert!(kind(&kinds, "macos")["unavailableReason"].as_str().unwrap().contains("No connected provider"));
    let offers = h.call("GET", "/api/boxes/providers/hetzner/offers?kind=linux").await;
    assert_eq!(offers.status_code, 200);
    assert_eq!(json_of(&offers)["sizes"].as_array().unwrap().len(), 2);
    assert_eq!(h.adapter.offers_calls.get(), 1, "kinds and offers share the cached fetch");
    assert_eq!(h.call("GET", "/api/boxes/providers/hetzner/offers?kind=windows").await.status_code, 400);

    // A project box cannot be destroyed on its own.
    let created = json_of(&h.create(json!({ "name": "app", "location": location() })).await);
    let box_id = created["box"]["boxId"].as_str().unwrap();
    let boxes = h.json("/api/boxes").await;
    assert_eq!(boxes["boxes"].as_array().unwrap().len(), 1);
    assert_eq!(boxes["totals"]["activeCount"], 1);
    assert_eq!(boxes["totals"]["hourlyUsd"], 0.2);
    let refused = h.call("DELETE", &format!("/api/boxes/{box_id}")).await;
    assert_eq!(refused.status_code, 409);
    assert_eq!(code_of(&refused), "BOX_IS_PROJECT");
    assert_eq!(h.call("GET", "/api/boxes/nope").await.status_code, 404);
    let log = h.call("GET", &format!("/api/boxes/{box_id}/setup-log")).await;
    assert_eq!(log.status_code, 200);
    assert!(log.header("content-type").unwrap().contains("text/plain"));
    // Its provider cannot be forgotten while the box exists.
    assert_eq!(h.call("DELETE", hetzner).await.status_code, 409);

    // Connection: the default public URL is the daemon's origin; the test expects Orquester's 401.
    let connection = h.json("/api/boxes/connection").await;
    assert_eq!(connection["mode"], "public-url");
    assert_eq!(connection["publicUrl"], "https://orq.example.test");
    let put = async |payload: Value| h.send("PUT", "/api/boxes/connection", payload).await;
    assert_eq!(put(json!({ "publicUrl": "http://plain.example" })).await.status_code, 400);
    assert_eq!(put(json!({ "tailscaleOAuthClientId": "only-id" })).await.status_code, 400);
    let saved = put(json!({ "publicUrl": "https://boxes.example.test/", "tailscaleApiToken": "tskey-api-secretvalue" })).await;
    assert_eq!(saved.status_code, 200);
    assert_eq!(json_of(&saved)["publicUrl"], "https://boxes.example.test");
    assert_eq!(json_of(&saved)["tailscale"]["configured"], true);
    assert!(!saved.body().contains("tskey-api-secretvalue"));
    let tested = json_of(&h.call("POST", "/api/boxes/connection/test").await);
    assert_eq!(fetched.borrow().last().unwrap(), "https://boxes.example.test/api/boxes/agent/linux-x64");
    assert_eq!(tested["reachable"], "ok");

    // Off: reads still answer, changes do not.
    h.test.set_enabled(false);
    assert_eq!(h.call("GET", "/api/boxes/providers").await.status_code, 200);
    assert_eq!(h.call("GET", "/api/boxes").await.status_code, 200);
    for refused in [
        h.send("PUT", hetzner, json!({ "credentials": {} })).await,
        h.call("GET", "/api/boxes/kinds").await,
        h.call("POST", "/api/boxes/connection/test").await,
    ] {
        assert_eq!(refused.status_code, 409, "{}", refused.body());
        assert_eq!(code_of(&refused), "BOXES_DISABLED");
    }
    h.close().await;
}

/// with the plugin off, live boxes are still listed and a temporary box can be destroyed
#[rt::test]
async fn with_the_plugin_off_live_boxes_are_listed_and_a_temporary_box_can_be_destroyed() {
    let h = Harness::connected(Options::default()).await;
    let request = CreateTemporaryBoxRequest {
        thread_id: Some("t".into()),
        kind: BoxKind::Linux,
        provider: None,
        size: None,
        region: None,
        image: None,
        lifetime_minutes: 30,
        purpose_note: "x".into(),
    };
    let id = h.service().start_temporary_box(request).await.unwrap().id;
    h.until(&id, |record| record.provider_ref.is_some()).await;
    h.test.set_enabled(false);
    assert_eq!(strings(&h.json("/api/boxes").await["boxes"], "id"), [id.as_str()]);
    let res = h.call("DELETE", &format!("/api/boxes/{id}")).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    assert_eq!(json_of(&res)["box"]["state"], "destroyed");
    assert!(h.adapter.instances.borrow().is_empty(), "destroyed at the provider");
    h.close().await;
}

// --- Tailscale on this machine: status and "Set up for me" ---

const TS_NAME: &str = "my-pc.tail1234.ts.net";
const SERVE: &str = "tailscale serve --bg --https=10000 http://127.0.0.1:47831";

fn command_failed(stderr: &str) -> Error {
    ExecException { exit_code: Some(1), stderr: stderr.into(), ..ExecException::new(format!("Command failed\n{stderr}")) }.into()
}

/// A fake `tailscale`/`sudo`: running, not serving until a serve command succeeds; the lines it ran.
fn fake_tailscale(serve_denied: bool, sudo: bool) -> (CommandRunner, Rc<RefCell<Vec<String>>>) {
    let calls: Rc<RefCell<Vec<String>>> = Rc::default();
    let (ran, serving) = (calls.clone(), Cell::new(false));
    let status = json!({ "BackendState": "Running", "Self": { "DNSName": format!("{TS_NAME}."), "TailscaleIPs": ["100.64.0.7"] } });
    let web = json!({ format!("{TS_NAME}:10000"): { "Handlers": { "/": { "Proxy": "http://127.0.0.1:47831" } } } });
    let served = json!({ "TCP": { "10000": { "HTTPS": true } }, "Web": web });
    let run: CommandRunner = Rc::new(move |file, args, _| {
        let line = [&[file], &args[..]].concat().join(" ");
        ran.borrow_mut().push(line.clone());
        let stdout = match line.as_str() {
            "tailscale status --json" => Ok(rt::json::stringify(&status)),
            "tailscale serve status --json" => Ok(if serving.get() { rt::json::stringify(&served) } else { "{}".into() }),
            "sudo -n true" if sudo => Ok(String::new()),
            "sudo -n true" => Err(command_failed("sudo: a password is required")),
            line if line.starts_with("tailscale serve --bg") && serve_denied => Err(command_failed("Access denied: serve config denied")),
            line if line.starts_with("tailscale serve --bg") || line.starts_with("sudo -n tailscale serve --bg") => {
                serving.set(true);
                Ok(String::new())
            }
            line => Err(command_failed(&format!("unexpected: {line}"))),
        };
        Box::pin(async move { stdout.map(|stdout| RunResult { stdout, stderr: String::new() }) })
    });
    (run, calls)
}
async fn set_up(h: &Harness) -> InjectResponse {
    h.call("POST", "/api/boxes/connection/tailscale-serve").await
}

/// connection reports Tailscale on this machine; Set up for me serves the daemon and checks it
#[rt::test]
async fn connection_reports_tailscale_and_set_up_for_me_serves_the_daemon_and_checks_it() {
    let (fetch, fetched) = answers_401();
    let (run, calls) = fake_tailscale(false, false);
    let h = harness(Options { fetch: Some(fetch), tailscale: Some(run), ..Options::default() }).await;

    let before = h.json("/api/boxes/connection").await;
    assert_eq!(
        before["tailscale"]["local"],
        json!({
            "installed": true,
            "running": true,
            "dnsName": TS_NAME,
            "tailnetIp": "100.64.0.7",
            "servePort": 10000,
            "serving": false,
            "suggestedUrl": format!("https://{TS_NAME}:10000"),
            "serveCommand": SERVE
        })
    );
    let snippet = before["tailscale"]["policySnippet"].as_str().unwrap();
    assert!(snippet.contains(r#""dst": ["100.64.0.7"], "ip": ["tcp:10000"]"#), "{snippet}");

    let res = set_up(&h).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    let after = json_of(&res);
    assert_eq!(after["mode"], "tailscale");
    assert_eq!(after["tailscale"]["daemonUrl"], format!("https://{TS_NAME}:10000"));
    assert_eq!(after["tailscale"]["tailnet"], "tail1234.ts.net");
    assert_eq!(after["tailscale"]["local"]["serving"], true);
    assert_eq!(after["reachable"], "ok");
    assert_eq!(*fetched.borrow(), [format!("https://{TS_NAME}:10000/api/boxes/agent/linux-x64")]);
    assert!(calls.borrow().iter().any(|line| line == SERVE));

    // Already serving: nothing is run again.
    let serve_calls = || calls.borrow().iter().filter(|line| line.contains("serve --bg")).count();
    assert_eq!(serve_calls(), 1);
    assert_eq!(set_up(&h).await.status_code, 200);
    assert_eq!(serve_calls(), 1);
    h.close().await;
}

/// Set up for me retries through passwordless sudo when Tailscale refuses the daemon's user
#[rt::test]
async fn set_up_for_me_retries_through_passwordless_sudo_when_tailscale_refuses_the_daemons_user() {
    let (run, calls) = fake_tailscale(true, true);
    let h = harness(Options { fetch: Some(answers_401().0), tailscale: Some(run), ..Options::default() }).await;
    let res = set_up(&h).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    assert_eq!(json_of(&res)["tailscale"]["local"]["serving"], true);
    assert!(calls.borrow().iter().any(|line| *line == format!("sudo -n {SERVE}")));
    h.close().await;
}

/// Set up for me without permission answers 409 with both remedies
#[rt::test]
async fn set_up_for_me_without_permission_answers_409_with_both_remedies() {
    let (run, calls) = fake_tailscale(true, false);
    let h = harness(Options { fetch: Some(answers_401().0), tailscale: Some(run), ..Options::default() }).await;
    let res = set_up(&h).await;
    assert_eq!(res.status_code, 409);
    let body = json_of(&res);
    assert_eq!(body["code"], "BOX_TAILSCALE_NEEDS_PERMISSION");
    assert!(body["message"].as_str().unwrap().contains("sudo tailscale set --operator=orq"));
    assert_eq!(body["commands"], json!(["sudo tailscale set --operator=orq", format!("sudo {SERVE}")]));
    assert!(!calls.borrow().iter().any(|line| line.starts_with("sudo -n tailscale")), "no sudo serve without passwordless sudo");
    // Nothing was stored.
    assert_eq!(h.json("/api/boxes/connection").await["tailscale"]["daemonUrl"], Value::Null);
    h.close().await;
}

/// Set up for me refuses when Tailscale isn't installed or running, or can't tell what it serves
#[rt::test]
async fn set_up_for_me_refuses_when_tailscale_is_not_installed_or_running() {
    let run: CommandRunner = Rc::new(|_, _, _| Box::pin(async { Err(Error::new("spawn tailscale ENOENT").with_code("ENOENT")) }));
    let missing = harness(Options { tailscale: Some(run), ..Options::default() }).await;
    let res = set_up(&missing).await;
    assert_eq!(res.status_code, 409);
    assert_eq!(code_of(&res), "BOX_CONNECTION_NOT_CONFIGURED");
    assert!(json_of(&res)["message"].as_str().unwrap().contains("Tailscale isn't installed on this machine"));
    assert_eq!(missing.json("/api/boxes/connection").await["tailscale"]["local"]["installed"], false);
    missing.close().await;

    let run: CommandRunner =
        Rc::new(|_, _, _| Box::pin(async { Ok(RunResult { stdout: r#"{"BackendState":"Stopped"}"#.into(), stderr: String::new() }) }));
    let stopped = harness(Options { tailscale: Some(run), ..Options::default() }).await;
    let refused = set_up(&stopped).await;
    assert_eq!(refused.status_code, 409);
    assert!(json_of(&refused)["message"].as_str().unwrap().contains("Tailscale isn't running on this machine"));
    stopped.close().await;

    let (answer, calls) = fake_tailscale(false, false);
    let run: CommandRunner = Rc::new(move |file, args, options| {
        if args.join(" ") == "serve status --json" {
            return Box::pin(async { Err(command_failed("serve status failed")) });
        }
        answer(file, args, options)
    });
    let unreadable = harness(Options { tailscale: Some(run), ..Options::default() }).await;
    let unknown = set_up(&unreadable).await;
    assert_eq!(unknown.status_code, 409);
    assert!(json_of(&unknown)["message"].as_str().unwrap().contains("Tailscale didn't answer `tailscale serve status`"));
    assert!(!calls.borrow().iter().any(|line| line.contains("serve --bg")), "no port is served over what may be there");
    unreadable.close().await;
}

/// the Check explains a failure and, in Tailscale mode, how to fix it
#[rt::test]
async fn the_check_explains_a_failure_and_in_tailscale_mode_how_to_fix_it() {
    let fetch = fetch_fn(|_, _| async {
        let cause = Error::new("Hostname/IP does not match certificate's altnames").with_code("ERR_TLS_CERT_ALTNAME_INVALID");
        Err(Error::type_error("fetch failed").with_cause(cause))
    });
    let h = harness(Options { fetch: Some(fetch), tailscale: Some(fake_tailscale(false, false).0), ..Options::default() }).await;
    h.send("PUT", "/api/boxes/connection", json!({ "mode": "tailscale", "tailscaleDaemonUrl": format!("https://{TS_NAME}") })).await;
    let checked = json_of(&h.call("POST", "/api/boxes/connection/test").await);
    assert_eq!(checked["reachable"], "failed");
    let message = checked["reachableMessage"].as_str().unwrap();
    assert!(message.contains(&format!("{TS_NAME}:443")), "{message}");
    assert!(message.contains(SERVE), "{message}");
    h.close().await;
}

fn local(id: &str) -> Rc<LocalBoxConnection> {
    local_box_connection(LocalBoxConnectionOptions { box_id: Some(id.into()), ..LocalBoxConnectionOptions::default() })
}
const BYO_OFFERS: &str = "/api/boxes/providers/byo/offers?kind=linux";

/// your machines: add, flag, new command, remove; a project placed on one keeps it on a failed setup and gives it back on delete
#[rt::test]
async fn your_machines_are_added_flagged_and_removed_and_a_project_gives_its_machine_back() {
    let h = harness(Options { byo: true, ..Options::default() }).await;
    let added = h.send("POST", "/api/boxes/byo", json!({ "kind": "linux", "name": "Build server" })).await;
    assert_eq!(added.status_code, 200, "{}", added.body());
    let pairing = json_of(&added);
    let command = pairing["command"].as_str().unwrap();
    let token = command.strip_prefix("curl -fsSL https://orq.example.test/api/boxes/pair/").and_then(|rest| rest.strip_suffix(" | sh")).unwrap();
    assert!(!token.is_empty() && !token.contains(char::is_whitespace), "{command}");
    let id = pairing["box"]["id"].as_str().unwrap();
    let machine = format!("/api/boxes/byo/{id}");

    let flagged = h.send("PATCH", &machine, json!({ "deviceHost": true })).await;
    assert_eq!(json_of(&flagged)["box"]["deviceHost"], true);
    let renewed = h.call("POST", &format!("{machine}/pairing")).await;
    assert_ne!(json_of(&renewed)["command"], command);
    // The providers list shows the machines as connected, with no credentials to give.
    let providers = h.json("/api/boxes/providers").await;
    let own: Vec<_> = providers["providers"].as_array().unwrap().iter().filter(|entry| entry["id"] == "byo").collect();
    assert_eq!(own.len(), 1);
    assert_eq!(own[0]["status"], "connected");
    assert_eq!(own[0]["credentialFields"], json!([]));

    // Paired and online: offered for Linux (after any rented provider), a project goes on it.
    let connection = local(id);
    let request = connection.request.borrow().clone();
    connection.request.replace(Rc::new(move |method, params, options| {
        if method == "agent.ensurePaths" { Box::pin(async { Err(Error::new("permission denied")) }) } else { request(method, params, options) }
    }));
    h.test.hub.connect(id, connection);
    h.until(id, |record| record.state == "ready").await;
    // Flagged for device simulators: the device service's, never offered to a chat or a project.
    assert_eq!(h.json(BYO_OFFERS).await["sizes"], json!([]));
    h.send("PATCH", &machine, json!({ "deviceHost": false })).await;
    assert_eq!(kind(&h.json("/api/boxes/kinds").await, "linux")["providers"], json!(["byo"]));
    assert_eq!(strings(&h.json(BYO_OFFERS).await["sizes"], "id"), [id]);

    let place = json!({ "kind": "box", "boxKind": "linux", "provider": "byo", "size": id, "region": "own" });
    let created = h.create(json!({ "source": "empty", "name": "own", "location": place })).await;
    assert_eq!(created.status_code, 200, "{}", created.body());
    assert_eq!(json_of(&created)["box"]["boxId"], id);
    h.until(id, |record| record.state == "ready").await;
    let record = h.record(id);
    assert_eq!(record.purpose, "project");
    assert!(record.state_reason.clone().flatten().unwrap_or_default().contains("permission denied"), "{:?}", record.state_reason);
    let busy = h.call("DELETE", &machine).await;
    assert_eq!(busy.status_code, 409);
    assert_eq!(code_of(&busy), "BOX_IN_USE");

    let deleted = h.call("DELETE", "/api/workspaces/acme/projects/own").await;
    assert_eq!(deleted.status_code, 204, "{}", deleted.body());
    let back = h.record(id);
    assert_eq!(back.purpose, "machine");
    assert_eq!(back.state, "ready");
    assert_eq!(back.project, Some(None));

    assert_eq!(json_of(&h.call("DELETE", &machine).await), json!({ "uninstalled": true }));
    assert_eq!(h.json("/api/boxes").await["boxes"], json!([]));
    h.close().await;
}

/// Refuses agents every machine; what was asked of it.
#[derive(Default)]
struct Hidden(RefCell<Vec<(String, MachineCapability)>>);
impl MachineAccessPort for Hidden {
    fn policy_of_box(&self, _: &str) -> Option<MachineBoxPolicy> {
        unreachable!("only allows_box is asked")
    }
    fn allows_box(&self, box_id: &str, capability: MachineCapability) -> bool {
        self.0.borrow_mut().push((box_id.to_owned(), capability));
        false
    }
    fn on_change(&self, _: Rc<dyn Fn()>) -> Subscription {
        Subscription::new(|| ())
    }
}

/// an agent is offered only the owner's machines it may run commands on: a Hidden one is as unknown as a machine never paired
#[rt::test]
async fn an_agent_is_offered_only_the_owners_machines_it_may_run_commands_on() {
    let h = harness(Options { byo: true, ..Options::default() }).await;
    let pairing = json_of(&h.send("POST", "/api/boxes/byo", json!({ "kind": "linux", "name": "jasper" })).await);
    let id = pairing["box"]["id"].as_str().unwrap();
    h.test.hub.connect(id, local(id));
    h.until(id, |record| record.state == "ready").await;
    let access = Rc::new(Hidden::default());
    h.service().set_machine_access(Some(access.clone()));
    let as_agent = async |url: &str| {
        let minted = mint_principal_token(&CallerPrincipal::Agent(AgentPrincipal { thread_id: "chat-1".into(), ..AgentPrincipal::default() }));
        let answer = h.app.inject(Inject::get(url).header(PRINCIPAL_TOKEN_HEADER, minted.token.as_str())).await.unwrap();
        minted.release();
        json_of(&answer)
    };
    assert_eq!(as_agent(BYO_OFFERS).await["sizes"], json!([]));
    assert_eq!(kind(&as_agent("/api/boxes/kinds").await, "linux")["providers"], json!([]));
    let asked = access.0.borrow().clone();
    assert!(!asked.is_empty() && asked.iter().all(|(box_id, capability)| box_id == id && *capability == MachineCapability::Commands), "{asked:?}");
    // The owner still sees the machine (Settings, project placement).
    assert_eq!(strings(&h.json(BYO_OFFERS).await["sizes"], "id"), [id]);
    h.close().await;
}
