//! Port of apps/daemon/src/plugins/plugins-routes.test.ts
//!
//! Route-level coverage for /api/plugins (spec §5.3) through the daemon's own router: the real `create_server` and a real `PluginsService`
//! over a temp appdir, in-memory registries of both engines (tsrs is the default on the linux-x64 glibc host it fakes) and a stub preload
//! writer: validation (404/400/409), enabling triggering the first install, the broadcast payload, and auth on the remote transport.
//! Nothing listens.
use crate::assert_matches_re;
use crate::support::{LOCAL, REMOTE, Root, body, call, config, delete_cascades, list, resolved_split, send, server_with, text_of};
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use orq_agent_host_checkpoints_1::plugins::testing::{FakeRegistry, PublishOptions, combined_registry_deps, fake_registry, publish};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::{HostLibc, TSC_RS_ENGINE, TSRS_ENGINE, TsCheckerEngineSpec, TsRustInstallerDeps};
use orq_api_5::api_pkg::{
    DEVICES_PLUGIN_ID, EPHEMERAL_VMS_PLUGIN_ID, EXCALIDRAW_PLUGIN_ID, EventMessage, GPT_IMAGE_PLUGIN_ID, KNOWLEDGE_GRAPH_PLUGIN_ID,
    PLUGINS_CHANGED_EVENT, PLUGINS_CHANNEL, SECRET_FILES_PLUGIN_ID, TS_RUST_PLUGIN_ID, plugin_routes,
};
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_config_3::config_pkg::plugins_config_path;
use orq_html_preview_1::plugins::plugins_service::{PluginsService, PluginsServiceOptions, WritePluginsJson, WritePreload, publish_plugin_events};
use orq_html_preview_1::plugins::routes::{PluginRoutesDeps, register_plugin_routes};
use orq_root_3::broadcaster::{Broadcaster, Sink};
use orq_root_3::saved_prompts::{SavedPromptsService, SavedPromptsServiceOptions};
use orq_root_7::daemon_index::{ResolvedPaths, Services, TodoLists};
use rt::console::silent;
use rt::env::Env;
use rt::fs::{self, MkdirOptions, sync};
use rt::json::{Value, from_value, parse, stringify};
use rt::path::dirname;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const ID: &str = TS_RUST_PLUGIN_ID;

/// Keeps every event published.
#[derive(Default)]
struct Published(RefCell<Vec<EventMessage>>);
impl Sink for Published {
    fn send(&self, data: &str) -> rt::Result<()> {
        self.0.borrow_mut().push(from_value(parse(data)?)?);
        Ok(())
    }
}

struct NoTodos;
#[async_trait::async_trait(?Send)]
impl TodoLists for NoTodos {}

/// What a service writes: the file, its directory made first.
async fn write(path: String, text: String) -> rt::Result<()> {
    fs::mkdir(&dirname(&path), MkdirOptions::RECURSIVE).await?;
    fs::write_file(&path, text).await
}
/// The plugins of a daemon in `<root>/appdir`, on an x64 host of `platform`.
fn options(root: &Root, installer: TsRustInstallerDeps, platform: &str) -> PluginsServiceOptions {
    let workspaces = root.join("workspaces");
    let write_json: WritePluginsJson = Rc::new(|path, value| Box::pin(write(path, stringify(&value))));
    let write_preload: WritePreload = Rc::new(|path, _| Box::pin(write(path, "// preload\n".into())));
    PluginsServiceOptions {
        installer: Some(installer),
        env: Some(Env::default()),
        platform: Some(platform.into()),
        arch: Some("x64".into()),
        libc: Some(HostLibc::Glibc),
        write_preload: Some(write_preload),
        set_session_preload: Some(Rc::new(|_| {})),
        logger: Some(silent()),
        ..PluginsServiceOptions::new(root.join("appdir"), Rc::new(move || workspaces.clone()), write_json)
    }
}

struct Harness {
    root: Root,
    session_preload: Rc<RefCell<Vec<Option<String>>>>,
    plugins: Rc<PluginsService>,
    published: Rc<Published>,
    registry: FakeRegistry,
    tsc_rs_registry: FakeRegistry,
    app: Fastify,
    /// `Bearer …` on the remote transport, whose requests carry it.
    bearer: Option<String>,
}
impl Harness {
    async fn new() -> Self {
        Self::build(false, None).await
    }
    async fn build(remote: bool, seed: Option<&str>) -> Self {
        let root = Root::new("orq-plugins-routes-", &["workspaces/acme"]);
        sync::write_file(&root.join("workspaces/notes.txt"), "a file, not a workspace").unwrap();
        if let Some(seed) = seed {
            root.mkdir("appdir/daemon");
            sync::write_file(&plugins_config_path(&root.join("appdir")), seed).unwrap();
        }
        let registry = registry_of(&root, &TSRS_ENGINE, "0.7.0").await;
        let tsc_rs_registry = registry_of(&root, &TSC_RS_ENGINE, "0.6.0").await;
        let session_preload: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
        let set = session_preload.clone();
        let installer = combined_registry_deps(&[registry.clone(), tsc_rs_registry.clone()]);
        let plugins = PluginsService::new(PluginsServiceOptions {
            set_session_preload: Some(Rc::new(move |path| set.borrow_mut().push(path.map(str::to_owned)))),
            ..options(&root, installer, "linux")
        })
        .unwrap();
        let broadcaster = Rc::new(Broadcaster::new());
        let published = Rc::new(Published::default());
        broadcaster.add(published.clone());
        publish_plugin_events(&plugins, broadcaster.clone());
        plugins.start().await;

        let TestAuthSessions { auth_sessions, bearer, .. } = test_auth_sessions().await;
        let workspaces = root.join("workspaces");
        let sandbox = workspaces.clone();
        let services = Services {
            auth_sessions: Some(auth_sessions),
            plugins: Some(plugins.clone()),
            broadcaster: Some(broadcaster),
            // The workspace delete route's other cascades: only the plugins notification is under test.
            todos: Some(Rc::new(NoTodos)),
            saved_prompts: Some(SavedPromptsService::new(SavedPromptsServiceOptions {
                file: root.join("saved-prompts.json"),
                workspaces_dir: Rc::new(move || workspaces.clone()),
                fs_root: Rc::new(move || sandbox.clone()),
                git: None,
                logger: Some(silent()),
            })),
            ..delete_cascades(&root.path)
        };
        let resolved = ResolvedPaths {
            base_dir: root.join("appdir"),
            daemon_dir: root.join("appdir/daemon"),
            workspaces_meta_file: root.join("appdir/daemon/workspaces.json"),
            ..resolved_split(&root.path)
        };
        let app = server_with(config(), resolved, services, if remote { REMOTE } else { LOCAL });
        Self { root, session_preload, plugins, published, registry, tsc_rs_registry, app, bearer: remote.then_some(bearer) }
    }
    async fn inject(&self, request: Inject) -> InjectResponse {
        let request = match &self.bearer {
            Some(bearer) => request.header("authorization", bearer.as_str()),
            None => request,
        };
        self.app.inject(request).await.unwrap()
    }
    async fn call(&self, method: &str, url: &str) -> InjectResponse {
        self.inject(Inject::new(method, url)).await
    }
    /// `PUT /api/plugins/<id>`.
    async fn put(&self, id: &str, payload: Value) -> InjectResponse {
        self.inject(Inject::new("PUT", plugin_routes::plugin(id)).json(&payload)).await
    }
    /// The plugin a PUT that succeeds answers.
    async fn set(&self, id: &str, payload: Value) -> Value {
        let response = self.put(id, payload).await;
        assert_eq!(response.status_code, 200, "{}", response.body());
        body(&response)
    }
    /// The first plugin (ts-rust) as listed.
    async fn listed(&self) -> Value {
        body(&self.call("GET", plugin_routes::LIST).await)["plugins"][0].clone()
    }
    /// The payload of the last event.
    fn last(&self) -> Value {
        self.published.0.borrow().last().expect("an event").payload.clone()
    }
    fn asked_latest(&self) -> i64 {
        self.registry.calls.borrow().latest
    }
    fn preload(&self) -> Option<String> {
        self.session_preload.borrow().last().expect("the preload was set").clone()
    }
    /// The engine and the version of the plugin's stored record.
    fn saved(&self, id: &str) -> Value {
        parse(&sync::read_file_to_string(&plugins_config_path(&self.root.join("appdir"))).unwrap()).unwrap()["plugins"][id].clone()
    }
    async fn close(self) {
        self.app.close().await.unwrap();
        self.plugins.stop().await;
    }
}

/// A registry of `engine` whose latest release is `version`.
async fn registry_of(root: &Root, engine: &'static TsCheckerEngineSpec, version: &str) -> FakeRegistry {
    let registry = fake_registry(None, Some(engine), None);
    release(&registry, root, version).await;
    registry
}
async fn release(registry: &FakeRegistry, root: &Root, version: &str) {
    publish(registry, &root.path, version, PublishOptions::default()).await.unwrap();
    registry.latest.replace(version.into());
}
#[track_caller]
fn assert_refused(response: &InjectResponse, status: i64, code: &str) {
    assert_eq!(response.status_code, status, "{}", response.body());
    assert_eq!(body(response)["code"], code);
}

/// GET lists the built-in plugins
#[rt::test]
async fn get_lists_the_built_in_plugins() {
    let h = Harness::new().await;
    let res = h.call("GET", plugin_routes::LIST).await;
    assert_eq!(res.status_code, 200);
    let plugins = body(&res)["plugins"].clone();
    let rows: Vec<Value> =
        list(&plugins).iter().map(|plugin| json!([plugin["id"], plugin["scope"], plugin["updates"], plugin["platform"], plugin["job"]])).collect();
    let row = |id: &str, updates: bool| json!([id, "global", updates, "supported", "idle"]);
    let expected = [
        row(ID, true),
        row(EXCALIDRAW_PLUGIN_ID, false),
        row(SECRET_FILES_PLUGIN_ID, false),
        row(EPHEMERAL_VMS_PLUGIN_ID, false),
        row(KNOWLEDGE_GRAPH_PLUGIN_ID, true),
        row(DEVICES_PLUGIN_ID, false),
        row(GPT_IMAGE_PLUGIN_ID, false),
    ];
    assert_eq!(rows, expected);
    assert_eq!(plugins[0]["enabled"], false);
    assert_eq!(plugins[1]["enabled"], false);
    assert_eq!(plugins[2]["enabled"], false, "Secret files is off by default");
    assert_eq!(plugins[0]["enabledWorkspaces"], json!([]));
    h.close().await;
}

/// a global plugin is switched for the whole server, persists, and broadcasts
#[rt::test]
async fn a_global_plugin_is_switched_for_the_whole_server_persists_and_broadcasts() {
    let h = Harness::new().await;
    let info = h.set(EXCALIDRAW_PLUGIN_ID, json!({ "enabled": true })).await;
    assert_eq!(info["enabled"], true);
    assert_eq!(info["enabledWorkspaces"], json!([]));
    assert_eq!(info["current"], Value::Null);
    h.plugins.settled().await;
    let last = h.last();
    let told = list(&last["plugins"]).iter().find(|plugin| plugin["id"] == EXCALIDRAW_PLUGIN_ID).expect("the plugin");
    assert_eq!(told["enabled"], true);
    assert_eq!(h.saved(EXCALIDRAW_PLUGIN_ID)["enabled"], true);
    // Nothing was downloaded for it.
    assert_eq!(h.asked_latest(), 0);
    assert_eq!(h.set(EXCALIDRAW_PLUGIN_ID, json!({ "enabled": false })).await["enabled"], false);
    h.close().await;
}

/// version refusals: a bundled plugin's version routes 409; the per-workspace route is gone
#[rt::test]
async fn a_bundled_plugins_version_routes_are_refused_and_the_per_workspace_route_is_gone() {
    let h = Harness::new().await;
    let x = EXCALIDRAW_PLUGIN_ID;
    assert_refused(&h.put(x, json!({ "enabled": 1 })).await, 400, "INVALID_REQUEST");
    assert_refused(&h.put(ID, json!({ "enabled": "yes" })).await, 400, "INVALID_REQUEST");
    assert_refused(&h.call("POST", &plugin_routes::check(x)).await, 409, "PLUGIN_BUNDLED");
    assert_refused(&h.call("POST", &plugin_routes::rollback(x)).await, 409, "PLUGIN_BUNDLED");
    assert_refused(&h.call("DELETE", &plugin_routes::downloads(x)).await, 409, "PLUGIN_BUNDLED");
    let legacy = format!("{}/workspaces/acme", plugin_routes::plugin(ID));
    assert_eq!(send(&h.app, "PUT", &legacy, json!({ "enabled": true })).await.status_code, 404);
    assert_eq!(h.asked_latest(), 0);
    h.close().await;
}

/// refusals: unknown plugin 404, no previous version 409
#[rt::test]
async fn an_unknown_plugin_and_a_rollback_with_no_previous_version_are_refused() {
    let h = Harness::new().await;
    let refused = |response: InjectResponse, status: i64, code: &str| {
        assert_refused(&response, status, code);
        assert!(body(&response)["message"].is_string());
    };
    refused(h.put("nope", json!({ "enabled": true })).await, 404, "PLUGIN_NOT_FOUND");
    refused(h.call("POST", &plugin_routes::check("nope")).await, 404, "PLUGIN_NOT_FOUND");
    refused(h.call("POST", &plugin_routes::rollback("nope")).await, 404, "PLUGIN_NOT_FOUND");
    refused(h.call("DELETE", &plugin_routes::downloads("nope")).await, 404, "PLUGIN_NOT_FOUND");
    refused(h.call("POST", &plugin_routes::rollback(ID)).await, 409, "NO_PREVIOUS_VERSION");
    assert_eq!(h.asked_latest(), 0);
    h.close().await;
}

/// turning tsc-rs on answers its state, installs it, turns on the session preload, and broadcasts every step
#[rt::test]
async fn turning_ts_rust_on_installs_it_turns_on_the_preload_and_broadcasts_every_step() {
    let h = Harness::new().await;
    let info = h.set(ID, json!({ "enabled": true })).await;
    assert_eq!(info["enabled"], true);
    assert_eq!(info["enabledWorkspaces"], json!([]));
    h.plugins.settled().await;
    assert!(h.preload().is_some());

    let events = h.published.0.borrow().clone();
    assert!(!events.is_empty());
    assert!(events.iter().all(|event| event.channel == PLUGINS_CHANNEL && event.r#type == PLUGINS_CHANGED_EVENT));
    let last = h.last();
    assert_eq!(last["plugins"][0]["current"]["version"], "0.7.0");
    assert_eq!(last["plugins"][0]["job"], "idle");
    let jobs: Vec<&Value> = events.iter().map(|event| &event.payload["plugins"][0]["job"]).collect();
    assert_eq!(jobs, ["idle", "checking", "installing", "idle"]);
    assert_eq!(body(&h.call("GET", plugin_routes::LIST).await), last);

    // Remove downloads is refused while the plugin is on.
    assert_refused(&h.call("DELETE", &plugin_routes::downloads(ID)).await, 409, "PLUGIN_ENABLED");
    assert_eq!(h.set(ID, json!({ "enabled": false })).await["enabled"], false);
    assert_eq!(h.preload(), None);
    h.close().await;
}

/// POST check is 202 with no body; rollback and DELETE downloads answer the updated PluginInfo
#[rt::test]
async fn a_check_is_accepted_with_no_body_and_rollback_and_downloads_answer_the_updated_plugin() {
    let h = Harness::new().await;
    let check = async || {
        let accepted = h.call("POST", &plugin_routes::check(ID)).await;
        assert_eq!((accepted.status_code, accepted.body()), (202, ""));
        h.plugins.settled().await;
    };
    check().await;
    assert_eq!(h.asked_latest(), 1);
    assert_eq!(h.listed().await["current"]["version"], "0.7.0");
    release(&h.registry, &h.root, "0.8.0").await;
    check().await;
    assert_eq!(h.listed().await["current"]["version"], "0.8.0");

    let rolled = h.call("POST", &plugin_routes::rollback(ID)).await;
    assert_eq!(rolled.status_code, 200);
    let info = body(&rolled);
    assert_eq!(info["id"], ID);
    assert_eq!(info["current"]["version"], "0.7.0");
    assert_eq!(info["previous"]["version"], "0.8.0");
    assert_eq!(info["skippedVersion"], "0.8.0");
    assert_eq!(info, h.listed().await);

    let removed = h.call("DELETE", &plugin_routes::downloads(ID)).await;
    assert_eq!(removed.status_code, 200);
    assert_eq!((&body(&removed)["current"], &body(&removed)["previous"]), (&Value::Null, &Value::Null));
    h.close().await;
}

/// a corrupt plugins.json is reported, not overwritten
#[rt::test]
async fn a_corrupt_plugins_file_is_reported_not_overwritten() {
    let h = Harness::build(false, Some("{ corrupt")).await;
    assert_refused(&h.call("GET", plugin_routes::LIST).await, 500, "PLUGINS_UNREADABLE");
    assert_refused(&h.put(ID, json!({ "enabled": true })).await, 500, "PLUGINS_UNREADABLE");
    h.close().await;
}

/// the remote transport serves the routes to authenticated clients only
#[rt::test]
async fn the_remote_transport_serves_the_routes_to_authenticated_clients_only() {
    let h = Harness::build(true, None).await;
    assert_eq!(call(&h.app, "GET", plugin_routes::LIST).await.status_code, 401);
    assert_eq!(send(&h.app, "PUT", &plugin_routes::plugin(ID), json!({ "enabled": true })).await.status_code, 401);
    assert_eq!(h.call("GET", plugin_routes::LIST).await.status_code, 200);
    h.set(ID, json!({ "enabled": false })).await;
    h.close().await;
}

/// creating, renaming and deleting workspaces leaves an enabled plugin on
#[rt::test]
async fn creating_renaming_and_deleting_workspaces_leaves_an_enabled_plugin_on() {
    let h = Harness::new().await;
    h.set(ID, json!({ "enabled": true })).await;
    h.plugins.settled().await;
    let preload = h.preload();
    assert!(preload.is_some());
    let plugin_events = || h.published.0.borrow().iter().filter(|event| event.channel == PLUGINS_CHANNEL).count();
    let before = plugin_events();
    let last_enabled = || h.last()["plugins"][0]["enabled"].clone();

    assert_eq!(h.call("DELETE", "/api/workspaces/acme").await.status_code, 204);
    h.plugins.settled().await;
    assert_eq!(h.preload(), preload);
    assert_eq!(last_enabled(), true);

    assert_eq!(send(&h.app, "POST", "/api/workspaces", json!({ "name": "beta" })).await.status_code, 200);
    h.plugins.settled().await;
    assert_eq!(h.preload(), preload);

    let rename = json!({ "path": h.root.join("workspaces/beta"), "newName": "renamed" });
    assert_eq!(send(&h.app, "POST", "/api/fs/rename", rename).await.status_code, 200);
    h.plugins.settled().await;
    assert_eq!(h.preload(), preload);
    assert_eq!(last_enabled(), true);
    assert_eq!(plugin_events(), before, "workspace changes do not announce a plugin change");
    h.close().await;
}

/// PUT chooses the engine: it answers the plugin on the new engine, persists it, and installs it while on
#[rt::test]
async fn put_chooses_the_engine_persists_it_and_installs_it_while_on() {
    let h = Harness::new().await;
    let listed = body(&h.call("GET", plugin_routes::LIST).await);
    assert_eq!(listed["plugins"][0]["engine"], "tsrs");
    let engines: Vec<Value> = list(&listed["plugins"][0]["engines"]).iter().map(|engine| json!([engine["id"], engine["platform"]])).collect();
    assert_eq!(engines, [json!(["tsrs", "supported"]), json!(["tsc-rs", "supported"])]);
    assert_eq!(listed["plugins"][1].get("engine"), None, "a bundled plugin has no engines");

    let on = h.set(ID, json!({ "enabled": true, "engine": "tsc-rs" })).await;
    assert_eq!((&on["engine"], &on["enabled"]), (&json!("tsc-rs"), &json!(true)));
    h.plugins.settled().await;
    assert_eq!(h.listed().await["current"]["version"], "0.6.0");
    assert_eq!(h.asked_latest(), 0);

    let back = h.set(ID, json!({ "engine": "tsrs" })).await;
    assert_eq!(back["enabled"], true, "choosing an engine leaves the plugin on");
    h.plugins.settled().await;
    assert_eq!(h.asked_latest(), 1, "tsrs was installed");
    let saved = h.saved(ID);
    assert_eq!(saved["engine"], "tsrs");
    assert_eq!(saved["current"]["version"], "0.6.0");
    assert_eq!(saved["tsrs"]["current"]["version"], "0.7.0");
    h.close().await;
}

/// PUT refuses an unknown engine, an empty body and an engine for a bundled plugin (400)
#[rt::test]
async fn put_refuses_an_unknown_engine_an_empty_body_and_an_engine_for_a_bundled_plugin() {
    let h = Harness::new().await;
    let bad = [
        (ID, json!({ "engine": "tsgo" })),
        (ID, json!({ "engine": 7 })),
        (ID, json!({ "enabled": true, "engine": "TSRS" })),
        (ID, json!({})),
        (EXCALIDRAW_PLUGIN_ID, json!({ "engine": "tsrs" })),
    ];
    for (id, payload) in bad {
        assert_refused(&h.put(id, payload).await, 400, "INVALID_REQUEST");
    }
    assert_eq!(h.asked_latest() + h.tsc_rs_registry.calls.borrow().latest, 0);
    h.close().await;
}

/// PUT refuses an engine with no build on the daemon's platform (409)
#[rt::test]
async fn put_refuses_an_engine_with_no_build_on_the_daemons_platform() {
    let root = Root::new("orq-plugins-routes-unsupported-", &[]);
    let options = PluginsServiceOptions { libc: None, ..options(&root, fake_registry(None, None, None).deps(), "win32") };
    let plugins = PluginsService::new(options).unwrap();
    let app = Fastify::new(FastifyOptions::default());
    register_plugin_routes(&app, PluginRoutesDeps { plugins: plugins.clone() });
    let url = plugin_routes::plugin(ID);
    let res = send(&app, "PUT", &url, json!({ "engine": "tsrs" })).await;
    assert_refused(&res, 409, "PLUGIN_UNSUPPORTED");
    assert_matches_re!(text_of(&body(&res), "message"), r"tsrs has no build for win32\/x64");
    assert_eq!(send(&app, "PUT", &url, json!({ "engine": "tsc-rs" })).await.status_code, 200);
    app.close().await.unwrap();
    plugins.stop().await;
}
