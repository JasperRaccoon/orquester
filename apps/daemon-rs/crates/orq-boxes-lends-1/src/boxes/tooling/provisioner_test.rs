//! Port of apps/daemon/src/boxes/tooling/provisioner.test.ts
//!
//! The box tooling provisioner end to end: Better TS Typecheck's plugin over an overridden `fetch` serving a fake npm registry and real tarballs, the
//! host archive cache, and a "box" that is this machine (`local_box_connection`) with its data dir in a temp dir. The box preload it writes is then run
//! under node against a fake `typescript` package, to prove the redirect fires and falls back safely. A scripted Windows box checks the Windows install
//! path and env.
use super::*;
use orq_agent_host_checkpoints_1::plugins::testing::{FixtureOptions, FixtureTarball, make_ts_rust_tarball};
use orq_agent_host_checkpoints_1::plugins::ts_rust::box_tooling::{
    TsRustToolingPluginOptions, TsRustToolingSource, TsRustToolingState, create_ts_rust_tooling_plugin,
};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::{NPM_REGISTRY, PerEngine, TS_CHECKER_ENGINE_SPECS};
use orq_api_5::api_pkg::{
    BoxChannelKind, BoxForwardSpec, BoxFsDirEntry, BoxFsKind, BoxFsStat, BoxSummary, TS_RUST_PLUGIN_ID, TsCheckerEngine, box_path_map_for,
};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxExecOptions, BoxFileData, BoxForwardOutcome, BoxProcess, BoxProcessEvents, BoxRawRequestHandler, BoxSetForwardsOptions,
    BoxWaitConnectedOptions, ProjectLocation,
};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_remote_2::boxes::remote::exec::env::box_tooling_env;
use orq_boxes_sync_1::boxes::tooling::install::TOOLING_INSTALL_MARKER;
use orq_config_3::config_pkg::{BoxToolingArchiveKey, StoredBox, box_tooling_archive_path, box_tooling_cache_dir};
use rt::events::Emitter;
use rt::fetch::{FetchOverrideGuard, Response, ResponseInit, fetch_fn, override_fetch};
use rt::fs::{MkdirOptions, RmOptions, WriteFileOptions};
use rt::process::{Signal, SpawnSyncOptions, SpawnSyncReturns, node_path, spawn_sync};
use rt::stream::{PassThrough, Readable, Writable};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, json, re, uri};
use serde_json::{Value, json};

const V1: &str = "0.16.0-ts7.1.0-dev.20260929";
const V2: &str = "0.17.0";

/// The stand-in tsrs: answers the smoke test, else echoes its arguments.
const STUB: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "Version 7.1.0-dev"; exit 0; fi
printf 'tsrs %s\n' "$*"
exit "${STUB_EXIT:-0}"
"#;

struct Release {
    tarball: FixtureTarball,
    /// What the registry claims, when it is not the tarball's own integrity.
    claimed: Option<String>,
}

/// An npm registry over `fetch`: one main package, one platform package, tarballs from `releases`.
struct Registry {
    engine: TsCheckerEngine,
    platform_package: &'static str,
    latest: RefCell<&'static str>,
    releases: RefCell<IndexMap<String, Release>>,
    meta: RefCell<Vec<String>>,
    tarballs: RefCell<Vec<String>>,
}
impl Registry {
    fn new(engine: TsCheckerEngine, platform_package: &'static str) -> Rc<Self> {
        let latest = RefCell::new(V1);
        Rc::new(Self { engine, platform_package, latest, releases: RefCell::default(), meta: RefCell::default(), tarballs: RefCell::default() })
    }
    fn tarball_url(&self, version: &str) -> String {
        let base = self.platform_package.split_once('/').unwrap().1;
        format!("{NPM_REGISTRY}/{}/-/{base}-{version}.tgz", self.platform_package)
    }
    async fn answer(&self, url: String) -> Result<Response> {
        let not_found = || Response::new("not found", ResponseInit { status: 404, ..Default::default() });
        if url == format!("{NPM_REGISTRY}/{}/latest", TS_CHECKER_ENGINE_SPECS[self.engine].main_package) {
            return Response::from_json(&json!({ "version": *self.latest.borrow() }), ());
        }
        if let Some(version) = url.strip_prefix(&format!("{NPM_REGISTRY}/{}/", self.platform_package.replacen('/', "%2f", 1))) {
            let version = uri::decode_uri_component(version)?;
            self.meta.borrow_mut().push(version.clone());
            let releases = self.releases.borrow();
            let Some(release) = releases.get(&version) else { return not_found() };
            let integrity = release.claimed.as_ref().unwrap_or(&release.tarball.integrity);
            let dist = json!({ "tarball": self.tarball_url(&version), "integrity": integrity });
            return Response::from_json(&json!({ "name": self.platform_package, "version": version, "dist": dist }), ());
        }
        let found = self.releases.borrow().iter().find(|(version, _)| url == self.tarball_url(version)).map(|(version, release)| (version.clone(), release.tarball.tgz.clone()));
        let Some((version, tgz)) = found else { return not_found() };
        self.tarballs.borrow_mut().push(version);
        Response::new(fs::read_file(&tgz).await?, ())
    }
    /// It answers every `fetch` until the guard drops.
    fn serve(self: &Rc<Self>) -> FetchOverrideGuard {
        let this = self.clone();
        override_fetch(fetch_fn(move |url, _| {
            let this = this.clone();
            async move { this.answer(url).await }
        }))
    }
}

/// The plugins service as the box plugin sees it.
struct Source {
    state: RefCell<TsRustToolingState>,
    changed: Emitter<()>,
}
impl Source {
    fn new(state: TsRustToolingState) -> Rc<Self> {
        Rc::new(Self { state: RefCell::new(state), changed: Emitter::new() })
    }
    /// Change the state and say so, as the service does after a write.
    fn set(&self, next: TsRustToolingState) {
        self.state.replace(next);
        self.changed.emit(&());
    }
}
impl TsRustToolingSource for Source {
    fn ts_rust_tooling_state(&self) -> Option<TsRustToolingState> {
        Some(self.state.borrow().clone())
    }
    fn on_changed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changed.on(move |()| listener())
    }
}

fn on_with(tsrs: Option<&str>) -> TsRustToolingState {
    TsRustToolingState { enabled: true, engine: None, current: PerEngine { tsrs: tsrs.map(str::to_owned), tsc_rs: None } }
}
fn off_with(tsrs: Option<&str>) -> TsRustToolingState {
    TsRustToolingState { enabled: false, ..on_with(tsrs) }
}

struct Hub {
    connection: Rc<LocalBoxConnection>,
    others: RefCell<Vec<Rc<LocalBoxConnection>>>,
    changes: Emitter<bool>,
}
impl Hub {
    fn new(connection: &Rc<LocalBoxConnection>) -> Rc<Self> {
        Rc::new(Self { connection: connection.clone(), others: RefCell::default(), changes: Emitter::new() })
    }
    fn set_connected(&self, connected: bool) {
        self.connection.set_connected(connected);
        self.changes.emit(&connected);
    }
}
#[async_trait(?Send)]
impl BoxHub for Hub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        let others = self.others.borrow();
        let found = std::iter::once(&self.connection).chain(others.iter()).find(|connection| connection.box_id() == box_id)?;
        Some(found.clone())
    }
    async fn wait_connected(&self, _: &str, _: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        unreachable!()
    }
    async fn issue_bootstrap_token(&self, _: &str, _: i64) -> Result<String> {
        unreachable!()
    }
    async fn revoke(&self, _: &str) -> Result<()> {
        unreachable!()
    }
    async fn set_forwards(&self, _: &str, _: Vec<BoxForwardSpec>, _: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        unreachable!()
    }
    fn handle_raw(&self, _: &str, _: BoxRawRequestHandler) {
        unreachable!()
    }
    fn handle_channel(&self, _: BoxChannelKind, _: BoxChannelHandler) {
        unreachable!()
    }
    fn on_connection_change(&self, listener: Rc<dyn Fn(&str, bool)>) -> Subscription {
        let box_id = self.connection.box_id().to_owned();
        self.changes.on(move |connected| listener(&box_id, *connected))
    }
}

/// What the box registry says of `box-1`.
#[derive(Default)]
struct Records(RefCell<Option<Rc<StoredBox>>>);
impl Records {
    fn set(&self, purpose: &str, state: &str) {
        self.0.replace(Some(Rc::new(StoredBox { id: "box-1".into(), purpose: purpose.into(), state: state.into(), ..Default::default() })));
    }
}
#[async_trait(?Send)]
impl BoxRegistry for Records {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        unreachable!()
    }
    fn get(&self, _box_id: &str) -> Option<Rc<StoredBox>> {
        self.0.borrow().clone()
    }
    fn summary(&self, _: &str) -> Option<BoxSummary> {
        unreachable!()
    }
    fn locate(&self, _: &str) -> ProjectLocation {
        unreachable!()
    }
    async fn require_connected(&self, _: &str) -> Result<Option<Rc<dyn BoxConnection>>> {
        unreachable!()
    }
    fn on_change(&self, _: Rc<dyn Fn(&str)>) -> Subscription {
        unreachable!()
    }
}

/// A fake `typescript` package: bin/tsc → lib/tsc.js prints "real tsc <args>".
async fn write_typescript_project(project: &str) {
    let ts = format!("{project}/node_modules/typescript");
    for dir in [format!("{ts}/bin"), format!("{ts}/lib"), format!("{project}/node_modules/.bin")] {
        fs::mkdir(&dir, MkdirOptions::RECURSIVE).await.unwrap();
    }
    fs::write_file(&format!("{ts}/package.json"), r#"{"name":"typescript","version":"5.9.3"}"#).await.unwrap();
    fs::write_file(&format!("{ts}/lib/tsc.js"), "process.stdout.write(\"real tsc \" + process.argv.slice(2).join(\" \") + \"\\n\");\n").await.unwrap();
    let bin = "#!/usr/bin/env node\nrequire(\"../lib/tsc.js\");\n";
    fs::write_file_with(&format!("{ts}/bin/tsc"), bin, WriteFileOptions::new().mode(0o755)).await.unwrap();
    fs::symlink("../typescript/bin/tsc", &format!("{project}/node_modules/.bin/tsc")).await.unwrap();
    fs::write_file(&format!("{project}/other.js"), "process.stdout.write(\"other\\n\");\n").await.unwrap();
}

/// A Linux box in the local double.
fn linux_box(box_id: &str, data_dir: &str) -> Rc<LocalBoxConnection> {
    let sys = BoxSysInfoOverrides {
        os: Some(BoxOs::Linux),
        arch: Some(BoxArch::X64),
        libc: Some(Some(BoxLibc::Glibc)),
        data_dir: Some(data_dir.to_owned()),
        ..Default::default()
    };
    local_box_connection(LocalBoxConnectionOptions { box_id: Some(box_id.to_owned()), sys, ..Default::default() })
}

struct Harness {
    root: TempDir,
    appdir: String,
    data_dir: String,
    project: String,
    connection: Rc<LocalBoxConnection>,
    hub: Rc<Hub>,
    registry: Rc<Registry>,
    source: Rc<Source>,
    records: Rc<Records>,
    provisioner: Rc<BoxToolingProvisionerHandle>,
    _fetch: FetchOverrideGuard,
}
impl Harness {
    async fn new(state: TsRustToolingState, connected: bool) -> Self {
        let root = temp_dir("orq-box-tooling-");
        let (appdir, workspaces, data_dir) = (root.join("appdir"), root.join("workspaces"), root.join("box/orq-agent"));
        let project = format!("{workspaces}/acme/app");
        write_typescript_project(&project).await;
        let connection = linux_box("box-1", &data_dir);
        let hub = Hub::new(&connection);
        if !connected {
            hub.set_connected(false);
        }
        let registry = Registry::new(TsCheckerEngine::Tsrs, "@tsrs/linux-x64-gnu");
        let (source, records) = (Source::new(state), Rc::<Records>::default());
        let clock = Cell::new(rt::date::parse_ms("2026-10-20T10:00:00.000Z").unwrap());
        let plugin = create_ts_rust_tooling_plugin(TsRustToolingPluginOptions::new(source.clone()));
        let mut deps = BoxToolingProvisionerDeps::new(&*appdir, hub.clone(), vec![plugin], Rc::new(move || workspaces.clone()));
        deps.registry = Some(records.clone());
        deps.now = Some(Rc::new(move || {
            clock.set(clock.get() + 1000);
            Date::from_ms(clock.get())
        }));
        deps.logger = Some(rt::console::silent());
        let provisioner = create_box_tooling_provisioner(deps);
        Self { appdir, data_dir, project, connection, hub, _fetch: registry.serve(), registry, source, records, provisioner, root }
    }
    async fn publish(&self, version: &str) {
        self.publish_as(version, STUB, false, None).await;
    }
    async fn publish_as(&self, version: &str, script: &str, no_binary: bool, claimed: Option<String>) {
        let options = FixtureOptions { script: Some(script.into()), no_binary };
        let tarball = make_ts_rust_tarball(self.root.path(), version, options, Some(TS_CHECKER_ENGINE_SPECS[TsCheckerEngine::Tsrs])).await.unwrap();
        self.registry.releases.borrow_mut().insert(version.into(), Release { tarball, claimed });
    }
    async fn provision(&self) -> Result<()> {
        self.provisioner.provision("box-1", AbortSignal::timeout(60_000)).await
    }
    async fn session_env(&self) -> rt::Env {
        let connection: Rc<dyn BoxConnection> = self.connection.clone();
        let mut env = rt::Env::new();
        env.insert("PATH".into(), rt::env::get("PATH").unwrap_or_default());
        env.insert("HOME".into(), self.root.path().into());
        env.extend(box_tooling_env(&connection, &self.provisioner.contribution("box-1")).await.unwrap());
        env
    }
    fn node(&self, args: &[&str], env: &rt::Env) -> SpawnSyncReturns {
        spawn_sync(&node_path(), args, SpawnSyncOptions { cwd: Some(self.project.clone()), env: Some(env.clone()), ..Default::default() }).unwrap()
    }
    /// Run `tsc` from the project with the box's session env.
    fn tsc(&self, env: &rt::Env) -> SpawnSyncReturns {
        self.node(&[&format!("{}/node_modules/.bin/tsc", self.project), "--noEmit"], env)
    }
    fn tooling(&self, relative: &str) -> String {
        format!("{}/tooling/{relative}", self.data_dir)
    }
    fn version_dir(&self, version: &str) -> String {
        self.tooling(&format!("tsrs/versions/{version}"))
    }
    fn cached(&self) -> String {
        let key = BoxToolingArchiveKey { tool: "tsrs".into(), version: V1.into(), os: "linux".into(), arch: "x64".into(), libc: Some("glibc".into()) };
        box_tooling_archive_path(&self.appdir, &key)
    }
    async fn state(&self) -> Value {
        read_json(&self.tooling("ts-rust/state.json")).await
    }
    fn status(&self) -> (PluginBoxToolingState, Option<String>) {
        let status = self.provisioner.tooling_status("box-1").remove(0);
        (status.state, status.message)
    }
}

async fn read_json(path: &str) -> Value {
    json::parse(&fs::read_file_to_string(path).await.unwrap()).unwrap()
}
async fn list_dir(path: &str) -> Vec<String> {
    let mut names = fs::readdir(path).await.unwrap_or_default();
    names.sort();
    names
}

/// "provision installs the box's release, writes its preload and state, and the preload redirects tsc in the box"
#[rt::test]
async fn provision_installs_the_release_and_the_preload_redirects_tsc() {
    let h = Harness::new(on_with(None), true).await;
    h.publish(V1).await;
    h.provision().await.unwrap();

    // The verified archive is cached on the host under (tool, version, os, arch, libc).
    assert!(fs::exists(&h.cached()).await);
    // Installed in the box: the binary beside its package files, executable, with its marker.
    let binary = format!("{}/tsrs", h.version_dir(V1));
    assert_ne!(fs::stat(&binary).await.unwrap().mode & 0o100, 0);
    assert!(fs::exists(&format!("{}/lib.d.ts", h.version_dir(V1))).await, "the whole package dir is the version dir");
    let marker = read_json(&format!("{}/{TOOLING_INSTALL_MARKER}", h.version_dir(V1))).await;
    assert_eq!(marker["integrity"], h.registry.releases.borrow()[V1].tarball.integrity);
    assert_eq!(list_dir(&h.tooling("tsrs/.tmp")).await, Vec::<String>::new(), "no staging left");
    assert_eq!(h.state().await, json!({ "enabled": true, "engine": "tsrs", "version": V1 }));
    let preload_path = h.tooling("ts-rust/preload.cjs");
    assert!(!fs::read_file_to_string(&preload_path).await.unwrap().contains(&h.appdir), "no host appdir path in the box preload");

    let expected = SessionToolingContribution { node_require: vec![preload_path.clone()], ..Default::default() };
    assert_eq!(h.provisioner.contribution("box-1"), expected);
    assert_eq!(h.provisioner.tooling_status("box-1").iter().map(|status| status.plugin_id.as_str()).collect::<Vec<_>>(), [TS_RUST_PLUGIN_ID]);
    assert_eq!(h.status(), (PluginBoxToolingState::Ready, Some(format!("tsrs {V1}"))));
    let statuses = h.provisioner.plugin_statuses(TS_RUST_PLUGIN_ID);
    assert_eq!(statuses.iter().map(|status| (status.box_id.as_str(), status.state)).collect::<Vec<_>>(), [("box-1", PluginBoxToolingState::Ready)]);

    // The redirect fires: tsc through node_modules/.bin runs the box's tsrs with tsrs's checker default.
    let env = h.session_env().await;
    assert_eq!(env["NODE_OPTIONS"], format!("--require {}", json::quote(&preload_path)));
    let redirected = h.tsc(&env);
    assert_eq!(redirected.stderr_text(), "");
    assert_eq!(redirected.stdout_text(), "tsrs --noEmit --checkers 4\n");
    assert_eq!(redirected.status, Some(0));
    let other = h.node(&[&format!("{}/other.js", h.project)], &env);
    assert_eq!(other.stdout_text(), "other\n", "anything but tsc runs as it is");

    // Falls back safely: a corrupt state file, then a missing binary, run the real tsc.
    let state_path = h.tooling("ts-rust/state.json");
    let good = fs::read_file(&state_path).await.unwrap();
    fs::write_file(&state_path, "{").await.unwrap();
    assert_eq!(h.tsc(&env).stdout_text(), "real tsc --noEmit\n");
    fs::write_file(&state_path, good).await.unwrap();
    fs::rm(&binary, RmOptions::new()).await.unwrap();
    let missing = h.tsc(&env);
    assert_eq!(missing.stdout_text(), "real tsc --noEmit\n");
    assert_eq!(missing.stderr_text(), "orquester: tsrs failed to start (ENOENT); running tsc\n");
    h.provisioner.stop().await;
}

/// "a second provision reuses the cache and installs nothing"
#[rt::test]
async fn a_second_provision_reuses_the_cache_and_installs_nothing() {
    let h = Harness::new(on_with(None), true).await;
    h.publish(V1).await;
    h.provision().await.unwrap();
    let marker_path = format!("{}/{TOOLING_INSTALL_MARKER}", h.version_dir(V1));
    let marker = fs::read_file_to_string(&marker_path).await.unwrap();
    h.provision().await.unwrap();
    assert_eq!(*h.registry.tarballs.borrow(), [V1], "downloaded once");
    assert_eq!(fs::read_file_to_string(&marker_path).await.unwrap(), marker, "not reinstalled");
    assert_eq!(h.status().0, PluginBoxToolingState::Ready);

    // A cached archive that no longer matches is downloaded again, never sent.
    fs::write_file(&h.cached(), "garbage").await.unwrap();
    fs::rm(&h.version_dir(V1), RmOptions::new().recursive(true)).await.unwrap();
    h.provision().await.unwrap();
    assert_eq!(*h.registry.tarballs.borrow(), [V1, V1]);
    assert!(fs::exists(&format!("{}/tsrs", h.version_dir(V1))).await);
    h.provisioner.stop().await;
}

/// "off, a new version, a disconnected box: every box follows the plugin"
#[rt::test]
async fn off_a_new_version_and_a_disconnected_box_follow_the_plugin() {
    let h = Harness::new(on_with(Some(V1)), true).await;
    h.publish(V1).await;
    h.publish(V2).await;
    h.provision().await.unwrap();
    assert_eq!(*h.registry.meta.borrow(), [V1], "pinned to the host's current version");
    let env_from_before = h.session_env().await;

    // Off: the state file says so at once, new sessions get nothing, and running ones stop redirecting.
    h.source.set(off_with(Some(V1)));
    h.provisioner.settled().await;
    assert_eq!(h.state().await, json!({ "enabled": false }));
    assert!(fs::exists(&h.tooling("ts-rust/preload.cjs")).await, "the preload stays for sessions that require it");
    assert_eq!(h.provisioner.contribution("box-1"), SessionToolingContribution::default());
    assert!(!h.session_env().await.contains_key("NODE_OPTIONS"));
    assert_eq!(h.status().0, PluginBoxToolingState::Off);
    assert_eq!(h.tsc(&env_from_before).stdout_text(), "real tsc --noEmit\n");

    // A new host version: installed in the box, the old one pruned there and from the cache.
    h.source.set(on_with(Some(V2)));
    h.provisioner.settled().await;
    assert_eq!(list_dir(&h.tooling("tsrs/versions")).await, [V2]);
    assert_eq!(list_dir(&format!("{}/tsrs", box_tooling_cache_dir(&h.appdir))).await, [V2]);
    assert_eq!(h.state().await, json!({ "enabled": true, "engine": "tsrs", "version": V2 }));
    assert_eq!(h.tsc(&env_from_before).stdout_text(), "tsrs --noEmit --checkers 4\n");

    // A change while the box is away reaches it when it connects again.
    h.hub.set_connected(false);
    h.source.set(off_with(Some(V2)));
    h.provisioner.settled().await;
    assert_eq!(h.status().0, PluginBoxToolingState::Ready, "nothing ran while disconnected");
    h.hub.set_connected(true);
    h.provisioner.settled().await;
    assert_eq!(h.status().0, PluginBoxToolingState::Off);
    assert_eq!(h.state().await, json!({ "enabled": false }));
    h.provisioner.stop().await;
}

/// Hold the box's archive uploads: the first resolves once one has begun, the second lets them go.
fn hold_upload(connection: &LocalBoxConnection) -> (Deferred<()>, Deferred<()>) {
    let (begun, release) = (Deferred::new(), Deferred::new());
    let (at, held, write) = (begun.clone(), release.promise(), connection.write_file.borrow().clone());
    connection.write_file.replace(Rc::new(move |path, data, options| {
        let (at, held, write) = (at.clone(), held.clone(), write.clone());
        Box::pin(async move {
            if path.ends_with("archive.tgz") {
                at.resolve(());
                held.await;
            }
            write(path, data, options).await
        })
    }));
    (begun, release)
}

/// "a provision that ends keeps the archive another box is uploading"
#[rt::test]
async fn a_provision_that_ends_keeps_the_archive_another_box_is_uploading() {
    let h = Harness::new(on_with(Some(V1)), true).await;
    h.publish(V1).await;
    h.publish(V2).await;
    let other = linux_box("box-2", &h.root.join("box-2/orq-agent"));
    h.hub.others.borrow_mut().push(other.clone());
    let (first_begun, release_first) = hold_upload(&h.connection);
    let (second_begun, release_second) = hold_upload(&other);

    let provision = |box_id: &'static str| {
        let provisioner = h.provisioner.clone();
        rt::spawn(async move { provisioner.provision(box_id, AbortSignal::timeout(60_000)).await })
    };
    let first = provision("box-1");
    first_begun.promise().await;
    h.source.state.replace(on_with(Some(V2)));
    let second = provision("box-2");
    second_begun.promise().await;
    release_first.resolve(());
    first.await.unwrap();
    release_second.resolve(());
    second.await.unwrap();
    assert_eq!(h.provisioner.tooling_status("box-2")[0].message, Some(format!("tsrs {V2}")));
    assert_eq!(list_dir(&format!("{}/tsrs", box_tooling_cache_dir(&h.appdir))).await, [V1, V2]);
    h.provisioner.stop().await;
}

/// "failures leave the box as it was and show as the box's status"
#[rt::test]
async fn failures_leave_the_box_as_it_was_and_show_as_its_status() {
    let h = Harness::new(on_with(Some(V1)), true).await;
    h.publish(V1).await;
    h.provision().await.unwrap();
    let before = h.provisioner.contribution("box-1");
    let state = h.state().await;

    let wrong = format!("sha512-{}", rt::base64::encode([0; 64]));
    let cases = [
        ("0.20.0", STUB, false, Some(wrong), "integrity: the download does not match the registry's sha512 integrity"),
        ("0.21.0", "#!/bin/sh\nexit 1\n", false, None, "smoke-test: tsrs --version exited with code 1"),
        ("0.22.0", "#!/bin/sh\necho hello\n", false, None, "smoke-test: tsrs --version printed no \"Version\" line"),
        ("0.23.0", STUB, true, None, "extract: the archive has no tsrs"),
    ];
    for (version, script, no_binary, claimed, message) in cases {
        h.publish_as(version, script, no_binary, claimed).await;
        h.source.state.replace(on_with(Some(version)));
        let error = h.provision().await.unwrap_err();
        assert!(error.message().contains("Plugin tooling failed in box box-1"), "{error}");
        assert_eq!(h.status(), (PluginBoxToolingState::Failed, Some(message.to_owned())), "{version}");
        assert_eq!(h.provisioner.contribution("box-1"), before, "new sessions keep what worked");
        assert_eq!(h.state().await, state, "the box's state file is untouched");
        assert_eq!(list_dir(&h.tooling("tsrs/versions")).await, [V1]);
        assert_eq!(list_dir(&h.tooling("tsrs/.tmp")).await, Vec::<String>::new(), "no staging left");
    }

    // A version the registry does not have fails at resolve.
    h.source.state.replace(on_with(Some("9.9.9")));
    h.provision().await.unwrap_err();
    let message = h.status().1.unwrap();
    assert!(message.starts_with("resolve: HTTP 404"), "{message}");
    h.provisioner.stop().await;
}

/// "a box that is not connected is refused; a set-up project box is provisioned when it connects"
#[rt::test]
async fn a_disconnected_box_is_refused_and_a_set_up_project_box_provisioned_on_connect() {
    let h = Harness::new(on_with(None), false).await;
    h.publish(V1).await;
    let error = h.provision().await.unwrap_err();
    assert!(error.message().contains("not connected"), "{error}");

    // A temporary box gets no tooling; a project box still provisioning gets it from its setup step.
    for (purpose, state) in [("temporary", "ready"), ("project", "provisioning")] {
        h.records.set(purpose, state);
        h.hub.set_connected(true);
        h.provisioner.settled().await;
        h.hub.set_connected(false);
    }
    assert_eq!(h.provisioner.tooling_status("box-1"), []);

    h.records.set("project", "ready");
    h.hub.set_connected(true);
    h.provisioner.settled().await;
    assert_eq!(h.status().0, PluginBoxToolingState::Ready);

    h.provisioner.forget("box-1");
    assert_eq!(h.provisioner.tooling_status("box-1"), []);
    assert_eq!(h.provisioner.contribution("box-1"), SessionToolingContribution::default());
    h.provisioner.stop().await;
}

// A scripted Windows box

/// A process that ends on its own with `code`.
struct ScriptedProcess {
    stdin: PassThrough,
    stdout: PassThrough,
    stderr: PassThrough,
    events: BoxProcessEvents,
}
impl BoxProcess for ScriptedProcess {
    fn stdin(&self) -> Writable {
        self.stdin.clone().into()
    }
    fn stdout(&self) -> Readable {
        self.stdout.clone().into()
    }
    fn stderr(&self) -> Readable {
        self.stderr.clone().into()
    }
    fn pid(&self) -> Option<i64> {
        Some(1)
    }
    fn proc_id(&self) -> Option<&str> {
        None
    }
    fn exit_code(&self) -> Option<i64> {
        None
    }
    fn signal_code(&self) -> Option<String> {
        None
    }
    fn killed(&self) -> bool {
        false
    }
    fn kill(&self, _signal: Option<Signal>) -> bool {
        false
    }
    fn resize(&self, _cols: i64, _rows: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

/// A Windows box run from a script: an in-memory file system keyed by Windows paths, `tar.exe` that "extracts" the tsc-rs layout, and a `tsc.exe` that
/// answers the smoke test. Every path the provisioner sends is recorded.
#[derive(Default)]
struct WindowsBox {
    files: RefCell<IndexMap<String, Vec<u8>>>,
    dirs: RefCell<IndexSet<String>>,
    paths: RefCell<Vec<String>>,
    execs: RefCell<Vec<(String, Option<String>)>>,
    methods: RefCell<Vec<String>>,
}
fn under(path: &str, root: &str) -> bool {
    path == root || path.starts_with(&format!("{root}\\"))
}
impl WindowsBox {
    fn request(&self, method: &str, params: &Value) -> Result<Value> {
        self.methods.borrow_mut().push(method.into());
        let given = |key: &str| params.get(key).and_then(Value::as_str);
        self.paths.borrow_mut().extend(["path", "from", "to"].iter().filter_map(|key| given(key)).map(str::to_owned));
        let path = given("path").unwrap_or_default();
        let stat = |kind, size: usize| BoxFsStat { path: path.into(), kind, size: size as i64, mtime_ms: 0.0, mode: 0o644, identity: None };
        match method {
            "fs.stat" => {
                let file = self.files.borrow().get(path).map(|file| stat(BoxFsKind::File, file.len()));
                Ok(json::to_value(&file.or_else(|| self.dirs.borrow().contains(path).then(|| stat(BoxFsKind::Dir, 0)))))
            }
            "fs.mkdir" => {
                self.dirs.borrow_mut().insert(path.into());
                Ok(Value::Null)
            }
            "fs.rm" => {
                self.files.borrow_mut().retain(|key, _| !under(key, path));
                self.dirs.borrow_mut().retain(|key| !under(key, path));
                Ok(Value::Null)
            }
            "fs.rename" => {
                let (from, to) = (given("from").unwrap(), given("to").unwrap());
                let mut files = self.files.borrow_mut();
                let moved: Vec<String> = files.keys().filter(|key| under(key, from)).cloned().collect();
                for key in moved {
                    let file = files.shift_remove(&key).unwrap();
                    files.insert(format!("{to}{}", &key[from.len()..]), file);
                }
                Ok(Value::Null)
            }
            "fs.readdir" => {
                let (files, dirs) = (self.files.borrow(), self.dirs.borrow());
                let names: IndexSet<&str> =
                    files.keys().chain(dirs.iter()).filter_map(|key| key.strip_prefix(&format!("{path}\\"))?.split('\\').next()).collect();
                let entry = |name: &str| BoxFsDirEntry { name: name.into(), kind: BoxFsKind::Dir, size: 0, mtime_ms: 0.0 };
                Ok(json::to_value(&names.into_iter().map(entry).collect::<Vec<_>>()))
            }
            _ => Err(Error::new(format!("unexpected {method}"))),
        }
    }
    fn exec(self: &Rc<Self>, options: BoxExecOptions) -> Rc<dyn BoxProcess> {
        self.execs.borrow_mut().push((options.command.clone(), options.cwd.clone()));
        let made = Rc::new(ScriptedProcess { stdin: PassThrough::new(), stdout: PassThrough::new(), stderr: PassThrough::new(), events: BoxProcessEvents::new() });
        let (this, process) = (self.clone(), made.clone());
        rt::spawn(async move {
            rt::time::sleep(0).await;
            let command = options.command;
            if command == "tar.exe" {
                let dir = format!("{}\\extract\\package\\lib", options.cwd.unwrap());
                this.files.borrow_mut().extend([(format!("{dir}\\tsc.exe"), b"MZ".to_vec()), (format!("{dir}\\lib.d.ts"), b"//".to_vec())]);
            } else if command.ends_with("\\tsc.exe") {
                process.stdout.write("Version 7.1.0-dev\r\n");
            }
            process.stdout.end();
            process.stderr.end();
            let known = command == "tar.exe" || this.files.borrow().contains_key(&command);
            process.events.emit_exit(Some(if known { 0 } else { 1 }), None);
        })
        .detach();
        made
    }
    fn connection(self: &Rc<Self>) -> Rc<LocalBoxConnection> {
        let connection = local_box_connection(LocalBoxConnectionOptions {
            box_id: Some("win-box".into()),
            sys: BoxSysInfoOverrides {
                os: Some(BoxOs::Win32),
                arch: Some(BoxArch::X64),
                libc: Some(None),
                data_dir: Some("C:\\orq\\agent".into()),
                shell: Some("powershell.exe".into()),
                ..Default::default()
            },
            paths: Some(box_path_map_for(BoxOs::Win32)),
            ..Default::default()
        });
        let this = self.clone();
        connection.request.replace(Rc::new(move |method, params, _| {
            let answer = this.request(&method, &params);
            Box::pin(async move { answer })
        }));
        let this = self.clone();
        connection.write_file.replace(Rc::new(move |path, data, _| {
            let this = this.clone();
            this.paths.borrow_mut().push(path.clone());
            Box::pin(async move {
                let bytes = match data {
                    BoxFileData::Stream(stream) => stream.collect_bytes().await?,
                    BoxFileData::Bytes(bytes) => bytes.to_vec(),
                    BoxFileData::Text(text) => text.into_bytes(),
                };
                this.files.borrow_mut().insert(path, bytes);
                Ok(())
            })
        }));
        let this = self.clone();
        connection.read_file.replace(Rc::new(move |path, _| {
            let file = this.files.borrow().get(&path).cloned();
            Box::pin(async move { file.map(|file| Readable::from_chunks([file])).ok_or_else(|| Error::new(format!("ENOENT {path}"))) })
        }));
        let this = self.clone();
        connection.exec.replace(Rc::new(move |options| Ok(this.exec(options))));
        connection
    }
}

/// "a Windows box: tar.exe, Windows paths only, no chmod, and NODE_OPTIONS with Windows quoting"
#[rt::test]
async fn a_windows_box_gets_windows_paths_no_chmod_and_its_own_quoting() {
    let root = temp_dir("orq-box-tooling-win-");
    let windows = Rc::<WindowsBox>::default();
    let connection = windows.connection();
    // The host runs tsrs; a Windows box gets tsc-rs, at the registry's latest.
    let registry = Registry::new(TsCheckerEngine::TscRs, "@tsc-rs/win32-x64");
    let _fetch = registry.serve();
    registry.latest.replace("0.7.0");
    let spec = TS_CHECKER_ENGINE_SPECS[TsCheckerEngine::TscRs];
    let tarball = make_ts_rust_tarball(root.path(), "0.7.0", FixtureOptions::default(), Some(spec)).await.unwrap();
    registry.releases.borrow_mut().insert("0.7.0".into(), Release { tarball, claimed: None });
    let source = Source::new(TsRustToolingState { engine: Some(TsCheckerEngine::Tsrs), ..on_with(Some(V1)) });
    let plugin = create_ts_rust_tooling_plugin(TsRustToolingPluginOptions::new(source));
    let workspaces = Rc::new(|| "/var/lib/orquester/workspaces".to_owned());
    let mut deps = BoxToolingProvisionerDeps::new(root.join("appdir"), Hub::new(&connection), vec![plugin], workspaces);
    deps.logger = Some(rt::console::silent());
    let provisioner = create_box_tooling_provisioner(deps);
    provisioner.provision("win-box", AbortSignal::timeout(60_000)).await.unwrap();

    assert_eq!(provisioner.tooling_status("win-box")[0].message.as_deref(), Some("tsc-rs 0.7.0"));
    let execs = windows.execs.borrow().clone();
    assert!(execs.iter().any(|(command, _)| command == "tar.exe"));
    assert!(!windows.methods.borrow().iter().any(|method| method == "fs.chmod"), "no chmod on Windows");
    let mut paths = windows.paths.borrow().clone();
    for (command, cwd) in execs {
        paths.push(cwd.unwrap_or_default());
        paths.extend((command != "tar.exe").then_some(command));
    }
    for path in paths {
        assert!(re!(r"^C:\\orq\\").test(&path), "a Windows box path: {path}");
    }
    let file = |path: &str| windows.files.borrow().get(&format!("C:\\orq\\agent\\tooling\\{path}")).cloned();
    assert!(file("tsc-rs\\versions\\0.7.0\\tsc.exe").is_some());
    assert!(file(&format!("tsc-rs\\versions\\0.7.0\\{TOOLING_INSTALL_MARKER}")).is_some());
    let state = String::from_utf8(file("ts-rust\\state.json").unwrap()).unwrap();
    assert_eq!(json::parse(&state).unwrap(), json!({ "enabled": true, "engine": "tsc-rs", "version": "0.7.0" }));
    assert!(file("ts-rust\\preload.cjs").is_some());

    let contribution = provisioner.contribution("win-box");
    let connection: Rc<dyn BoxConnection> = connection;
    let env = box_tooling_env(&connection, &contribution).await.unwrap();
    assert_eq!(json::to_value(&env), json!({ "NODE_OPTIONS": r#"--require "C:\\orq\\agent\\tooling\\ts-rust\\preload.cjs""# }));
    assert_eq!(contribution.node_require, [r"C:\orq\agent\tooling\ts-rust\preload.cjs"]);
    provisioner.stop().await;
}
