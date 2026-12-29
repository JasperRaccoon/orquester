//! The plugins service over a temp appdir and workspaces root, in-memory npm registries of both engines with fixture tarballs and stubbed preload writer and
//! session-env setter: plugins.json ownership, the job queue, the timer, the engine choice, and the preload / session-env decisions. The default host is
//! linux-x64 with glibc, where tsrs is the default engine; the tests not about engines run against it.
use super::*;
use orq_agent_host_checkpoints_1::plugins::testing::{FakeRegistry, PublishOptions, combined_registry_deps, fake_registry, publish};
use orq_agent_host_checkpoints_1::plugins::ts_rust::box_tooling::{TsRustToolingPluginOptions, create_ts_rust_tooling_plugin};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::TS_CHECKER_ENGINE_SPECS;
use orq_api_5::api_pkg::PluginBoxToolingState;
use orq_config_3::config_pkg::{ts_rust_plugin_dir, tsrs_engine_dir};
use rt::fs::{MkdirOptions, RmOptions, WriteFileOptions};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::time::Duration;

const ID: PluginId = PluginId::TsRust;
const TSRS: TsCheckerEngine = TsCheckerEngine::Tsrs;
const TSC_RS: TsCheckerEngine = TsCheckerEngine::TscRs;
const TSRS_VERSION: &str = "0.16.0-ts7.1.0-dev.20260929";

/// What the stubs saw, and what a test makes them do.
#[derive(Default)]
struct Seen {
    workspaces_dir: RefCell<String>,
    /// Every `write_preload` call.
    preload_writes: RefCell<Vec<(String, TsRustPreloadOptions)>>,
    /// Every `set_session_preload` call.
    session_preload: RefCell<Vec<Option<String>>>,
    /// Every plugins.json write, in order.
    writes: RefCell<Vec<Value>>,
    /// Every `"changed"` payload.
    events: RefCell<Vec<PluginsResponse>>,
    /// Set to make the next plugins.json write fail.
    fail_next_write: Cell<bool>,
    /// Set to make every preload write fail.
    fail_preload: Cell<bool>,
}

struct Harness {
    service: Rc<PluginsService>,
    options: PluginsServiceOptions,
    seen: Rc<Seen>,
    base_dir: String,
    file: String,
    /// The host's default engine.
    engine: TsCheckerEngine,
    engine_dirs: PerEngine<String>,
    registries: PerEngine<FakeRegistry>,
    root: String,
    _dir: TempDir,
}

struct Host {
    platform: &'static str,
    arch: &'static str,
    libc: HostLibc,
    start: bool,
    seed: Option<String>,
}
impl Default for Host {
    fn default() -> Self {
        Self { platform: "linux", arch: "x64", libc: HostLibc::Glibc, start: true, seed: None }
    }
}
impl Host {
    fn seed(seed: &Value) -> Self {
        Self { seed: Some(json::stringify(seed)), ..Self::default() }
    }
    fn on(platform: &'static str, arch: &'static str) -> Self {
        Self { platform, arch, ..Self::default() }
    }
}

fn options(seen: &Rc<Seen>, base_dir: &str, host: &Host, registries: &PerEngine<FakeRegistry>) -> PluginsServiceOptions {
    let (dirs, writer, preloads, session) = (seen.clone(), seen.clone(), seen.clone(), seen.clone());
    PluginsServiceOptions {
        installer: Some(combined_registry_deps(&[registries.tsrs.clone(), registries.tsc_rs.clone()])),
        env: Some(Env::from([("PATH".into(), rt::env::get("PATH").unwrap_or_default()), ("ORQUESTER_APPDIR".into(), base_dir.into())])),
        platform: Some(host.platform.into()),
        arch: Some(host.arch.into()),
        libc: Some(host.libc),
        write_preload: Some(Rc::new(move |file, options| {
            let seen = preloads.clone();
            Box::pin(async move {
                if seen.fail_preload.get() {
                    return Err(Error::new("EACCES: permission denied"));
                }
                seen.preload_writes.borrow_mut().push((file.clone(), options));
                fs::mkdir(&path::dirname(&file), MkdirOptions::RECURSIVE).await?;
                fs::write_file(&file, "// preload\n").await
            })
        })),
        set_session_preload: Some(Rc::new(move |path| session.session_preload.borrow_mut().push(path.map(str::to_owned)))),
        logger: Some(rt::console::silent()),
        ..PluginsServiceOptions::new(
            base_dir,
            Rc::new(move || dirs.workspaces_dir.borrow().clone()),
            Rc::new(move |file, value| {
                let seen = writer.clone();
                Box::pin(async move {
                    if seen.fail_next_write.replace(false) {
                        return Err(Error::new("ENOSPC: no space left on device"));
                    }
                    seen.writes.borrow_mut().push(value.clone());
                    fs::mkdir(&path::dirname(&file), MkdirOptions::RECURSIVE).await?;
                    fs::write_file(&file, format!("{}\n", json::stringify_pretty(&value, 2))).await
                })
            }),
        )
    }
}

fn build(options: &PluginsServiceOptions, seen: &Rc<Seen>) -> Rc<PluginsService> {
    let service = PluginsService::new(options.clone()).unwrap();
    let events = seen.clone();
    service.events.on(move |response| events.events.borrow_mut().push(response.clone()));
    service
}

async fn harness(host: Host) -> Harness {
    let dir = temp_dir("orq-plugins-service-");
    let root = dir.path().to_owned();
    let base_dir = path::join(&[&root, "appdir"]);
    let seen = Rc::new(Seen::default());
    seen.workspaces_dir.replace(path::join(&[&root, "workspaces"]));
    for name in ["acme", "beta"] {
        fs::mkdir(&path::join(&[&root, "workspaces", name]), MkdirOptions::RECURSIVE).await.unwrap();
    }
    let file = plugins_config_path(&base_dir);
    if let Some(seed) = &host.seed {
        fs::mkdir(&path::dirname(&file), MkdirOptions::RECURSIVE).await.unwrap();
        fs::write_file(&file, seed).await.unwrap();
    }
    // Each engine's registry serves this host's platform package (a stand-in where the engine has none).
    let package = |engine: TsCheckerEngine| TS_CHECKER_ENGINE_SPECS[engine].platform_package(host.platform, host.arch, host.libc);
    let registry = |engine: TsCheckerEngine| {
        let package = package(engine).unwrap_or_else(|| format!("@{engine}/none"));
        fake_registry(None, Some(TS_CHECKER_ENGINE_SPECS[engine]), Some(&package))
    };
    let registries = PerEngine { tsrs: registry(TSRS), tsc_rs: registry(TSC_RS) };
    let options = options(&seen, &base_dir, &host, &registries);
    let h = Harness {
        service: build(&options, &seen),
        engine: if package(TSRS).is_some() { TSRS } else { TSC_RS },
        engine_dirs: PerEngine { tsrs: tsrs_engine_dir(&base_dir), tsc_rs: ts_rust_plugin_dir(&base_dir) },
        options,
        seen,
        base_dir,
        file,
        registries,
        root,
        _dir: dir,
    };
    if host.start {
        h.service.start().await;
        h.service.settled().await;
    }
    h
}

impl Harness {
    /// The default engine's registry.
    fn registry(&self) -> &FakeRegistry {
        &self.registries[self.engine]
    }
    /// The default engine's `sub` dir.
    fn engine_path(&self, sub: &[&str]) -> String {
        let mut parts = vec![self.engine_dirs[self.engine].as_str()];
        parts.extend(sub);
        path::join(&parts)
    }
    /// Publish `version` of `engine`, and make it the latest when `latest`.
    async fn publish(&self, engine: TsCheckerEngine, version: &str) {
        publish(&self.registries[engine], &self.root, version, PublishOptions::default()).await.unwrap();
    }
    fn latest(&self, version: &str) {
        self.registry().latest.replace(version.into());
    }
    fn latest_calls(&self) -> i64 {
        self.registry().calls.borrow().latest
    }
    /// The default engine at `versions`, the first one installed.
    async fn installed(&self, versions: &[&str]) {
        for version in versions {
            self.publish(self.engine, version).await;
        }
        self.latest(versions[0]);
        self.enable().await;
    }
    /// Build and start a fresh service over the same dirs, as a restart does.
    async fn restart(&mut self) {
        self.service.stop().await;
        self.service = build(&self.options, &self.seen);
        self.service.start().await;
        self.service.settled().await;
    }
    async fn plugin(&self) -> PluginInfo {
        self.plugin_of(ID).await
    }
    async fn plugin_of(&self, id: PluginId) -> PluginInfo {
        self.service.list().await.unwrap().plugins.into_iter().find(|plugin| plugin.id == id).unwrap()
    }
    async fn on_disk(&self) -> Value {
        json::parse(&fs::read_file_to_string(&self.file).await.unwrap()).unwrap()
    }
    /// The stored ts-rust record.
    async fn stored(&self) -> Value {
        self.on_disk().await["plugins"][ID.as_str()].clone()
    }
    /// The default engine's versions in the stored ts-rust record.
    async fn stored_engine(&self) -> Value {
        let stored = self.stored().await;
        if self.engine == TSRS { stored.get("tsrs").cloned().unwrap_or(json!({})) } else { stored }
    }
    async fn versions(&self, engine: TsCheckerEngine) -> Vec<String> {
        let mut names = fs::readdir(&path::join(&[&self.engine_dirs[engine], "versions"])).await.unwrap_or_default();
        names.sort();
        names
    }
    async fn update(&self, id: PluginId, enabled: Option<bool>, engine: Option<TsCheckerEngine>) -> Result<PluginInfo> {
        self.service.update(id, SetPluginEnabledRequest { enabled, engine }).await
    }
    async fn turn(&self, on: bool) -> PluginInfo {
        self.update(ID, Some(on), None).await.unwrap()
    }
    /// Turn the plugin on and wait for the first install it queues.
    async fn enable(&self) -> PluginInfo {
        let info = self.turn(true).await;
        self.service.settled().await;
        info
    }
    async fn check(&self) {
        self.service.check_now(ID).await.unwrap();
        self.service.settled().await;
    }
    fn last_session_preload(&self) -> Option<String> {
        self.seen.session_preload.borrow().last().cloned().unwrap()
    }
    fn preload_path(&self) -> Option<String> {
        Some(ts_rust_preload_path(&self.base_dir))
    }
    fn preload_options(&self) -> Vec<TsRustPreloadOptions> {
        self.seen.preload_writes.borrow().iter().map(|(_, options)| options.clone()).collect()
    }
    /// ts-rust in the last `"changed"` payload.
    fn last_event(&self) -> PluginInfo {
        self.seen.events.borrow().last().unwrap().plugins[0].clone()
    }
    /// The options the preload is written with on a host where both engines have a build.
    fn both_engines(&self, root: &str, configured: Option<&str>) -> TsRustPreloadOptions {
        TsRustPreloadOptions {
            state_path: self.file.clone(),
            workspaces_root: root.into(),
            configured_workspaces_root: configured.map(str::to_owned),
            supported_engines: Some(vec![TSRS, TSC_RS]),
            default_engine: Some(TSRS),
        }
    }
}

fn version(installed: &Option<PluginInstalledVersionInfo>) -> Option<&str> {
    installed.as_ref().map(|installed| installed.version.as_str())
}
async fn exists(path: &str) -> bool {
    fs::stat(path).await.is_ok()
}
async fn rm(path: &str) {
    fs::rm(path, RmOptions { recursive: true, ..Default::default() }).await.unwrap();
}
#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>, status: u16, code: PluginsErrorCode) {
    let error = result.expect_err("a refusal");
    let refusal = error.downcast_ref::<PluginsError>().unwrap_or_else(|| panic!("expected a PluginsError, got {error:?}"));
    assert_eq!((refusal.status, refusal.code), (status, code));
}
/// `mock.timers.tick(ms)` of `setInterval` alone: the clock jumps, then runs on.
async fn tick_interval() {
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(PLUGIN_CHECK_INTERVAL_MS as u64)).await;
    tokio::time::resume();
    // Both timers are due at the same turn of a busy host, and either task can go first: one more turn, and the interval's callback has run.
    rt::time::sleep(1).await;
    tokio::task::yield_now().await;
}

/// a first start with no plugins.json: nothing written, nothing fetched, no preload
#[rt::test]
async fn a_first_start_writes_and_fetches_nothing() {
    let h = harness(Host::default()).await;
    let initial = h.plugin().await;
    assert!(!initial.enabled);
    assert_eq!((initial.current, initial.previous, initial.job), (None, None, PluginJobState::Idle));
    assert!(!exists(&h.file).await);
    assert_eq!(h.latest_calls(), 0);
    assert!(h.seen.preload_writes.borrow().is_empty());
    assert_eq!(*h.seen.session_preload.borrow(), [None]);
}

/// turning the plugin on writes the preload, turns on the session preload and installs the default engine
#[rt::test]
async fn turning_on_writes_the_preload_and_installs_the_default_engine() {
    let h = harness(Host::default()).await;
    h.publish(TSRS, "0.7.0").await;
    h.latest("0.7.0");

    let info = h.enable().await;
    assert!(info.enabled);
    assert!(info.enabled_workspaces.is_empty());
    let root = fs::realpath(&h.seen.workspaces_dir.borrow().clone()).await.unwrap();
    assert_eq!(*h.seen.preload_writes.borrow(), [(h.preload_path().unwrap(), h.both_engines(&root, None))]);
    assert_eq!(h.last_session_preload(), h.preload_path());

    let after = h.plugin().await;
    let current = after.current.unwrap();
    assert_eq!((&*current.version, &*current.installed_at), ("0.7.0", "2026-10-14T12:00:00.000Z"));
    assert_eq!(after.previous, None);
    assert_eq!(after.last_check_at.as_deref(), Some("2026-10-14T12:00:00.000Z"));
    assert_eq!(after.job, PluginJobState::Idle);
    assert_eq!(h.versions(TSRS).await, ["0.7.0"]);
    let stored = h.stored().await;
    assert_eq!(stored["tsrs"]["current"]["version"], "0.7.0");
    assert_eq!(stored.get("current"), None, "tsc-rs's own fields are untouched");
    assert_eq!(stored.get("engine"), None, "the default engine is not written");
    assert_eq!(stored["enabled"], true);
    assert_eq!(stored.get("enabledWorkspaces"), None, "no per-workspace list is written");

    // Progress went out in order: the toggle, then checking → installing → idle with the install.
    let jobs: Vec<_> = h.seen.events.borrow().iter().map(|event| event.plugins[0].job).collect();
    assert_eq!(jobs, [PluginJobState::Idle, PluginJobState::Checking, PluginJobState::Installing, PluginJobState::Idle]);
    assert_eq!(version(&h.last_event().current), Some("0.7.0"));

    // Turning it on again installs nothing more.
    h.enable().await;
    assert_eq!(h.latest_calls(), 1);
    assert!(h.plugin().await.enabled);
}

/// turning tsc-rs off clears the session preload and the timer, and keeps the install
#[rt::test]
async fn turning_off_clears_the_preload_and_timer_and_keeps_the_install() {
    let h = harness(Host::default()).await;
    h.installed(&["0.7.0"]).await;
    assert_eq!(h.last_session_preload(), h.preload_path());

    let off = h.turn(false).await;
    h.service.settled().await;
    assert!(!off.enabled);
    assert_eq!(version(&off.current), Some("0.7.0"));
    assert_eq!(h.last_session_preload(), None);
    assert_eq!(h.stored().await.get("enabled"), None);
    assert!(!h.last_event().enabled);

    tick_interval().await;
    h.service.settled().await;
    assert_eq!(h.latest_calls(), 1, "the hourly check is disarmed");
}

/// updates move current to previous and prune everything older
#[rt::test]
async fn updates_move_current_to_previous_and_prune() {
    let h = harness(Host::default()).await;
    h.installed(&["0.7.0", "0.8.0", "0.9.0"]).await;

    h.latest("0.8.0");
    h.check().await;
    let info = h.plugin().await;
    assert_eq!((version(&info.current), version(&info.previous)), (Some("0.8.0"), Some("0.7.0")));
    assert_eq!(h.versions(TSRS).await, ["0.7.0", "0.8.0"]);

    h.latest("0.9.0");
    h.check().await;
    let info = h.plugin().await;
    assert_eq!((version(&info.current), version(&info.previous)), (Some("0.9.0"), Some("0.8.0")));
    assert_eq!(h.versions(TSRS).await, ["0.8.0", "0.9.0"]);
}

/// a check when latest is current downloads nothing and clears an old error
#[rt::test]
async fn a_check_at_latest_downloads_nothing_and_clears_the_error() {
    let h = harness(Host::default()).await;
    h.installed(&["0.7.0"]).await;

    let message = "getaddrinfo ENOTFOUND registry.npmjs.org";
    h.registry().fail_with.replace(Some(message.into()));
    h.check().await;
    let expected = PluginLastErrorInfo { at: "2026-10-14T12:00:00.000Z".into(), step: "registry".into(), message: message.into() };
    assert_eq!(h.plugin().await.last_error, Some(expected));

    h.registry().fail_with.replace(None);
    h.check().await;
    let info = h.plugin().await;
    assert_eq!(info.last_error, None);
    assert_eq!(version(&info.current), Some("0.7.0"));
    assert_eq!(h.registry().calls.borrow().tarballs.len(), 1);
}

/// a failed install keeps current, previous and versions/ as they were and records the step
#[rt::test]
async fn a_failed_install_keeps_the_versions_and_records_the_step() {
    let h = harness(Host::default()).await;
    let claimed = Some(format!("sha512-{}", rt::base64::encode([0u8; 64])));
    publish(h.registry(), &h.root, "0.8.0", PublishOptions { claimed_integrity: claimed, ..Default::default() }).await.unwrap();
    let script = Some("#!/bin/sh\nexit 1\n".to_owned());
    publish(h.registry(), &h.root, "0.9.0", PublishOptions { script, ..Default::default() }).await.unwrap();
    h.installed(&["0.7.0"]).await;
    let before = h.stored_engine().await["current"].clone();

    h.latest("0.8.0");
    h.check().await;
    let info = h.plugin().await;
    assert_eq!(info.last_error.unwrap().step, "integrity");
    assert_eq!(h.stored_engine().await["current"], before);
    assert_eq!(info.previous, None);

    h.latest("0.9.0");
    h.check().await;
    let info = h.plugin().await;
    assert_eq!(info.last_error.as_ref().unwrap().step, "smoke-test");
    assert_eq!(version(&info.current), Some("0.7.0"));
    assert_eq!(h.versions(TSRS).await, ["0.7.0"]);
    assert!(fs::readdir(&h.engine_path(&[".tmp"])).await.unwrap().is_empty());
}

/// rollback swaps current and previous, skips the version rolled back from until latest moves past it
#[rt::test]
async fn rollback_swaps_and_skips_until_latest_moves_on() {
    let h = harness(Host::default()).await;
    h.installed(&["0.7.0", "0.8.0", "0.9.0"]).await;
    refused(h.service.rollback(ID).await, 409, PluginsErrorCode::NoPreviousVersion);

    h.latest("0.8.0");
    h.check().await;
    let rolled = h.service.rollback(ID).await.unwrap();
    assert_eq!((version(&rolled.current), version(&rolled.previous)), (Some("0.7.0"), Some("0.8.0")));
    assert_eq!(rolled.skipped_version.as_deref(), Some("0.8.0"));
    assert_eq!(h.versions(TSRS).await, ["0.7.0", "0.8.0"]);

    // latest is still the skipped version: nothing is downloaded.
    h.check().await;
    assert_eq!(h.registry().calls.borrow().tarballs.len(), 2);
    assert_eq!(version(&h.plugin().await.current), Some("0.7.0"));

    h.latest("0.9.0");
    h.check().await;
    let info = h.plugin().await;
    assert_eq!((version(&info.current), version(&info.previous)), (Some("0.9.0"), Some("0.7.0")));
    assert_eq!(info.skipped_version, None);
    assert_eq!(h.versions(TSRS).await, ["0.7.0", "0.9.0"]);
}

/// rollback is refused when the previous version's files are gone
#[rt::test]
async fn rollback_is_refused_when_the_files_are_gone() {
    let h = harness(Host::default()).await;
    h.installed(&["0.7.0", "0.8.0"]).await;
    h.latest("0.8.0");
    h.check().await;
    rm(&h.engine_path(&["versions", "0.7.0"])).await;
    refused(h.service.rollback(ID).await, 409, PluginsErrorCode::NoPreviousVersion);
    assert_eq!(version(&h.plugin().await.current), Some("0.8.0"));
}

/// remove downloads is refused while enabled, then clears the versions but never the preload
#[rt::test]
async fn remove_downloads_clears_the_versions_but_never_the_preload() {
    let h = harness(Host::default()).await;
    h.installed(&["0.7.0", "0.8.0"]).await;
    h.latest("0.8.0");
    h.check().await;
    h.service.rollback(ID).await.unwrap();

    refused(h.service.remove_downloads(ID).await, 409, PluginsErrorCode::PluginEnabled);
    h.turn(false).await;
    assert_eq!(h.last_session_preload(), None);

    let info = h.service.remove_downloads(ID).await.unwrap();
    assert_eq!((info.current, info.previous, info.skipped_version), (None, None, None));
    assert!(!exists(&h.engine_path(&["versions"])).await);
    assert!(exists(&ts_rust_preload_path(&h.base_dir)).await);
    let stored = h.stored_engine().await;
    assert!(["current", "previous", "skippedVersion"].iter().all(|key| stored.get(key).is_none()));
}

/// remove downloads is refused while the plugin is being turned on
#[rt::test]
async fn remove_downloads_is_refused_while_the_plugin_is_being_turned_on() {
    let h = harness(Host::default()).await;
    h.installed(&["0.7.0"]).await;
    h.turn(false).await;

    let (_, removed) = tokio::join!(h.turn(true), h.service.remove_downloads(ID));
    refused(removed, 409, PluginsErrorCode::PluginEnabled);
    h.service.settled().await;
    let info = h.plugin().await;
    assert!(info.enabled);
    assert_eq!(version(&info.current), Some("0.7.0"));
    assert_eq!(h.versions(h.engine).await, ["0.7.0"]);
}

/// start turns a per-workspace record on for the whole server, keeping its list until turned off
#[rt::test]
async fn start_turns_a_per_workspace_record_on() {
    let seed = json!({ "version": 1, "plugins": { "ts-rust": { "enabledWorkspaces": ["gone", "acme"], "newerField": "x" } } });
    let mut h = harness(Host { start: false, ..Host::seed(&seed) }).await;
    h.publish(TSRS, "0.7.0").await;
    h.latest("0.7.0");
    h.service.start().await;
    h.service.settled().await;

    let info = h.plugin().await;
    assert!(info.enabled);
    assert!(info.enabled_workspaces.is_empty());
    assert_eq!(version(&info.current), Some("0.7.0"), "the start-up check installs it");
    assert_eq!(h.last_session_preload(), h.preload_path());
    let stored = h.stored().await;
    assert_eq!(stored["enabled"], true);
    assert_eq!(stored["enabledWorkspaces"], json!(["gone", "acme"]));
    assert_eq!(stored["newerField"], "x");

    // Turned off, the old list goes too, so neither a restart nor an older build turns it back on.
    h.turn(false).await;
    let stored = h.stored().await;
    assert!(stored.get("enabled").is_none() && stored.get("enabledWorkspaces").is_none());
    h.restart().await;
    assert!(!h.plugin().await.enabled);
    assert_eq!(h.last_session_preload(), None);
    h.service.remove_downloads(ID).await.unwrap();
}

/// an empty per-workspace list stays off and is not rewritten
#[rt::test]
async fn an_empty_per_workspace_list_stays_off() {
    let seed = json!({ "version": 1, "plugins": { "ts-rust": { "enabledWorkspaces": [] } } });
    let h = harness(Host::seed(&seed)).await;
    assert!(!h.plugin().await.enabled);
    assert!(h.seen.writes.borrow().is_empty());
    assert_eq!(h.on_disk().await, seed);
    assert_eq!(h.latest_calls(), 0);
}

/// unknown fields and unknown plugin ids survive a write
#[rt::test]
async fn unknown_fields_and_plugins_survive_a_write() {
    let other = json!({ "enabledWorkspaces": ["acme"], "extra": 1 });
    let seed = json!({
        "version": 1,
        "futureTopLevel": { "keep": true },
        "plugins": { "other-plugin": other, "ts-rust": { "newerField": "x" } },
    });
    let h = harness(Host::seed(&seed)).await;
    h.turn(false).await;
    assert!(h.seen.writes.borrow().is_empty(), "a no-op change writes nothing");
    h.latest("9.9.9");
    h.turn(true).await;
    h.service.settled().await;
    let stored = h.on_disk().await;
    assert_eq!(stored["futureTopLevel"], json!({ "keep": true }));
    assert_eq!(stored["plugins"]["other-plugin"], other);
    assert_eq!(stored["plugins"]["ts-rust"]["newerField"], "x");
    assert_eq!(stored["plugins"]["ts-rust"]["enabled"], true);
}

/// the bundled Excalidraw plugin: an enabled flag only, no jobs, kept beside ts-rust
#[rt::test]
async fn the_bundled_plugin_is_an_enabled_flag_only() {
    let id = PluginId::Excalidraw;
    let h = harness(Host::seed(&json!({ "version": 1, "plugins": { "ts-rust": { "enabled": true, "newerField": "x" } } }))).await;
    let initial = h.plugin_of(id).await;
    assert_eq!(initial.scope.as_str(), "global");
    assert!(!initial.updates && !initial.enabled);
    assert!(h.plugin().await.enabled);

    let on = h.update(id, Some(true), None).await.unwrap();
    assert!(on.enabled && on.enabled_workspaces.is_empty());
    assert_eq!(on.job, PluginJobState::Idle);
    let stored = h.on_disk().await;
    assert_eq!(stored["plugins"]["excalidraw"], json!({ "enabled": true }));
    assert_eq!(stored["plugins"]["ts-rust"]["enabled"], true);
    assert_eq!(stored["plugins"]["ts-rust"]["newerField"], "x");
    h.service.settled().await;
    assert!(h.seen.events.borrow().last().unwrap().plugins.iter().any(|plugin| plugin.id == id && plugin.enabled));

    h.update(id, Some(false), None).await.unwrap();
    assert_eq!(h.on_disk().await["plugins"]["excalidraw"].get("enabled"), None);

    refused(h.service.check_now(id).await, 409, PluginsErrorCode::PluginBundled);
    refused(h.service.rollback(id).await, 409, PluginsErrorCode::PluginBundled);
    refused(h.service.remove_downloads(id).await, 409, PluginsErrorCode::PluginBundled);
}

/// a malformed excalidraw record is unreadable and kept
#[rt::test]
async fn a_malformed_bundled_record_is_unreadable_and_kept() {
    let malformed = json!({ "version": 1, "plugins": { "excalidraw": { "enabled": "yes" } } });
    let h = harness(Host::seed(&malformed)).await;
    refused(h.update(PluginId::Excalidraw, Some(false), None).await, 500, PluginsErrorCode::PluginsUnreadable);
    assert_eq!(fs::read_file_to_string(&h.file).await.unwrap(), json::stringify(&malformed));
}

/// a corrupt plugins.json is never overwritten, and every operation reports it
#[rt::test]
async fn a_corrupt_file_is_never_overwritten() {
    let h = harness(Host { seed: Some("{ not json".into()), ..Default::default() }).await;
    let code = PluginsErrorCode::PluginsUnreadable;
    refused(h.service.list().await, 500, code);
    refused(h.update(ID, Some(true), None).await, 500, code);
    refused(h.service.check_now(ID).await, 500, code);
    refused(h.service.rollback(ID).await, 500, code);
    refused(h.service.remove_downloads(ID).await, 500, code);
    assert_eq!(fs::read_file_to_string(&h.file).await.unwrap(), "{ not json");
    assert!(h.seen.writes.borrow().is_empty());
    assert_eq!(h.latest_calls(), 0);
    assert_eq!(h.last_session_preload(), None);

    // A file of a version this build does not know is just as untouchable.
    fs::write_file(&h.file, r#"{"version":2,"plugins":{}}"#).await.unwrap();
    refused(h.service.list().await, 500, code);

    // Repaired by hand: the next request reads it again.
    fs::write_file(&h.file, r#"{"version":1,"plugins":{}}"#).await.unwrap();
    assert!(!h.plugin().await.enabled);
}

/// memory changes only once the write landed
#[rt::test]
async fn memory_changes_only_once_the_write_landed() {
    let h = harness(Host::default()).await;
    h.seen.fail_next_write.set(true);
    assert!(h.update(ID, Some(true), None).await.unwrap_err().message().contains("ENOSPC"));
    assert!(!h.plugin().await.enabled);
    assert!(h.seen.preload_writes.borrow().is_empty());
    assert_eq!(h.latest_calls(), 0);
}

/// the session preload stays off when the preload could not be written
#[rt::test]
async fn the_session_preload_stays_off_when_the_preload_was_not_written() {
    let h = harness(Host::default()).await;
    h.seen.fail_preload.set(true);
    h.latest("9.9.9");
    h.enable().await;
    assert_eq!(h.last_session_preload(), None);

    // The next refresh (here: the workspaces dir moving) retries the write.
    h.seen.fail_preload.set(false);
    h.service.workspaces_changed().await;
    assert_eq!(h.last_session_preload(), h.preload_path());
}

/// a moved workspaces dir rewrites the preload with the new root
#[rt::test]
async fn a_moved_workspaces_dir_rewrites_the_preload() {
    let h = harness(Host::default()).await;
    h.latest("9.9.9");
    h.enable().await;
    let moved = path::join(&[&h.root, "elsewhere"]);
    fs::mkdir(&path::join(&[&moved, "acme"]), MkdirOptions::RECURSIVE).await.unwrap();
    h.seen.workspaces_dir.replace(moved.clone());
    h.service.workspaces_changed().await;
    let roots: Vec<_> = h.preload_options().into_iter().map(|options| options.workspaces_root).collect();
    let first = fs::realpath(&path::join(&[&h.root, "workspaces"])).await.unwrap();
    assert_eq!(roots, [first, fs::realpath(&moved).await.unwrap()]);
}

/// a symlinked workspaces dir bakes both its real path and the configured one
#[rt::test]
async fn a_symlinked_workspaces_dir_bakes_both_paths() {
    let h = harness(Host::default()).await;
    h.latest("9.9.9");
    let linked = path::join(&[&h.root, "workspaces-link"]);
    fs::symlink(&path::join(&[&h.root, "workspaces"]), &linked).await.unwrap();
    h.seen.workspaces_dir.replace(linked.clone());
    h.enable().await;
    assert_eq!(h.preload_options(), [h.both_engines(&fs::realpath(&linked).await.unwrap(), Some(&linked))]);
}

/// moving to another symlink of the same workspaces dir rewrites the preload
#[rt::test]
async fn moving_to_another_symlink_rewrites_the_preload() {
    let h = harness(Host::default()).await;
    h.latest("9.9.9");
    let [first, second] = ["workspaces-link", "workspaces-other-link"].map(|name| path::join(&[&h.root, name]));
    for link in [&first, &second] {
        fs::symlink(&path::join(&[&h.root, "workspaces"]), link).await.unwrap();
    }
    h.seen.workspaces_dir.replace(first.clone());
    h.enable().await;
    h.seen.workspaces_dir.replace(second.clone());
    h.service.workspaces_changed().await;
    h.service.settled().await;
    let real = fs::realpath(&first).await.unwrap();
    assert_eq!(h.preload_options(), [h.both_engines(&real, Some(&first)), h.both_engines(&real, Some(&second))]);
    assert_eq!(h.last_session_preload(), h.preload_path());
}

/// start: staging emptied, preload rewritten, and a check while enabled
#[rt::test]
async fn start_empties_staging_rewrites_the_preload_and_checks() {
    let mut h = harness(Host { start: false, ..Host::seed(&json!({ "version": 1, "plugins": { "ts-rust": { "enabled": true } } })) }).await;
    h.publish(TSRS, "0.7.0").await;
    h.latest("0.7.0");
    let left_over = h.engine_path(&[".tmp", "0.6.0-left-over"]);
    fs::mkdir(&left_over, MkdirOptions::RECURSIVE).await.unwrap();

    h.service.start().await;
    h.service.settled().await;
    assert!(!exists(&left_over).await);
    assert_eq!(h.seen.preload_writes.borrow().len(), 1);
    assert_eq!(version(&h.plugin().await.current), Some("0.7.0"));

    // Off: a restart still rewrites the existing preload, but checks nothing.
    h.turn(false).await;
    h.restart().await;
    assert_eq!(h.seen.preload_writes.borrow().len(), 2);
    assert_eq!(h.latest_calls(), 1);
    assert_eq!(h.last_session_preload(), None);
}

/// the hourly check runs only while the plugin is on
#[rt::test]
async fn the_hourly_check_runs_only_while_on() {
    let h = harness(Host::default()).await;
    h.latest("9.9.9");
    h.enable().await;
    assert_eq!(h.latest_calls(), 1);

    tick_interval().await;
    h.service.settled().await;
    assert_eq!(h.latest_calls(), 2);

    h.turn(false).await;
    tick_interval().await;
    h.service.settled().await;
    assert_eq!(h.latest_calls(), 2);

    // A manual check runs anyway.
    h.check().await;
    assert_eq!(h.latest_calls(), 3);
}

/// a check already queued is not queued again; rollback and remove are refused while a job runs
#[rt::test]
async fn a_queued_check_is_not_queued_again() {
    let h = harness(Host::default()).await;
    h.latest("9.9.9");
    let fetch_json = h.registry().deps().fetch_json;
    let release: Deferred<()> = Deferred::new();
    let (blocked, first) = (release.promise(), Rc::new(Cell::new(true)));
    h.registry().deps.borrow_mut().fetch_json = Rc::new(move |url, signal| {
        let (fetch_json, blocked, first) = (fetch_json.clone(), blocked.clone(), first.replace(false));
        Box::pin(async move {
            if first {
                blocked.await;
            }
            fetch_json(url, signal).await
        })
    });

    h.service.check_now(ID).await.unwrap(); // running, blocked in the registry call
    h.service.check_now(ID).await.unwrap(); // queued
    h.service.check_now(ID).await.unwrap(); // already queued: dropped
    assert_eq!(h.plugin().await.job, PluginJobState::Checking);
    refused(h.service.rollback(ID).await, 409, PluginsErrorCode::PluginBusy);
    refused(h.service.remove_downloads(ID).await, 409, PluginsErrorCode::PluginBusy);

    release.resolve(());
    h.service.settled().await;
    assert_eq!(h.latest_calls(), 2);
    assert_eq!(h.plugin().await.job, PluginJobState::Idle);
}

/// stop cancels a running download without recording an error
#[rt::test]
async fn stop_cancels_a_download_without_recording_an_error() {
    let h = harness(Host::default()).await;
    h.publish(TSRS, "0.7.0").await;
    h.latest("0.7.0");
    let started: Deferred<()> = Deferred::new();
    let downloading = started.promise();
    h.registry().deps.borrow_mut().fetch_tarball = Rc::new(move |_, _, signal| {
        started.resolve(());
        Box::pin(async move { Err(signal.wait().await) })
    });

    h.turn(true).await;
    downloading.await;
    h.service.stop().await;
    let stored = h.stored_engine().await;
    assert!(stored.get("lastError").is_none() && stored.get("current").is_none());
    assert!(fs::readdir(&h.engine_path(&[".tmp"])).await.unwrap().is_empty());
}

/// an unsupported platform: no turning on, no checks, no network
#[rt::test]
async fn an_unsupported_platform_refuses_turning_on_and_checks() {
    let h = harness(Host::on("freebsd", "x64")).await;
    assert_eq!(h.plugin().await.platform, PluginPlatformSupport::Unsupported);
    refused(h.update(ID, Some(true), None).await, 409, PluginsErrorCode::PluginUnsupported);
    refused(h.service.check_now(ID).await, 409, PluginsErrorCode::PluginUnsupported);
    assert_eq!(h.latest_calls(), 0);
    assert!(h.seen.preload_writes.borrow().is_empty());
    // Turning off stays possible (a plugins.json carried over from a supported host).
    h.turn(false).await;
    // The bundled plugin does not depend on tsc-rs having a build.
    assert!(h.update(PluginId::Excalidraw, Some(true), None).await.unwrap().enabled);
}

/// a plugins.json repaired by hand brings the runtime back: preload, timer and the held-back install
#[rt::test]
async fn a_repaired_file_brings_the_runtime_back() {
    let h = harness(Host { seed: Some("{ broken".into()), ..Default::default() }).await;
    h.publish(TSRS, "0.7.0").await;
    h.latest("0.7.0");
    assert_eq!(h.last_session_preload(), None);
    tick_interval().await;
    h.service.settled().await;
    assert_eq!(h.latest_calls(), 0, "no timer while the file is unreadable");

    // Repaired with a per-workspace record: it is turned on as at start.
    fs::write_file(&h.file, r#"{"version":1,"plugins":{"ts-rust":{"enabledWorkspaces":["acme"]}}}"#).await.unwrap();
    assert!(h.plugin().await.enabled);
    assert_eq!(h.stored().await["enabled"], true);
    h.service.settled().await;
    assert_eq!(h.last_session_preload(), h.preload_path());
    assert_eq!(version(&h.plugin().await.current), Some("0.7.0"));
    assert_eq!(version(&h.last_event().current), Some("0.7.0"));

    tick_interval().await;
    h.service.settled().await;
    assert_eq!(h.latest_calls(), 2, "the hourly check is armed again");
}

/// a malformed ts-rust record is unreadable and kept; another plugin's record of any shape is not
#[rt::test]
async fn a_malformed_record_is_unreadable_another_plugins_is_not() {
    let malformed = json!({ "version": 1, "plugins": { "ts-rust": { "enabledWorkspaces": "acme" } } });
    let h = harness(Host::seed(&malformed)).await;
    let error = h.service.list().await.unwrap_err();
    assert!(error.message().contains("malformed \"ts-rust\" record"), "{error:?}");
    refused::<()>(Err(error), 500, PluginsErrorCode::PluginsUnreadable);
    refused(h.update(ID, Some(false), None).await, 500, PluginsErrorCode::PluginsUnreadable);
    assert_eq!(fs::read_file_to_string(&h.file).await.unwrap(), json::stringify(&malformed));

    let other = json!({ "enabledWorkspaces": 7, "nested": [{ "a": null }] });
    let repaired = json!({ "version": 1, "plugins": { "future-plugin": other, "odd": "x" } });
    fs::write_file(&h.file, json::stringify(&repaired)).await.unwrap();
    h.latest("9.9.9");
    h.enable().await;
    let stored = h.on_disk().await;
    assert_eq!(stored["plugins"]["future-plugin"], other);
    assert_eq!(stored["plugins"]["odd"], "x");
    assert_eq!(stored["plugins"]["ts-rust"]["enabled"], true);
}

/// a current version whose binary is gone is reinstalled by the next check, previous untouched
#[rt::test]
async fn a_missing_current_is_reinstalled() {
    let h = harness(Host::default()).await;
    h.installed(&["0.7.0", "0.8.0"]).await;
    h.latest("0.8.0");
    h.check().await;

    rm(&h.engine_path(&["versions", "0.8.0"])).await;
    h.check().await;
    let info = h.plugin().await;
    assert_eq!((version(&info.current), version(&info.previous)), (Some("0.8.0"), Some("0.7.0")));
    assert_eq!(info.last_error, None);
    assert_eq!(h.versions(TSRS).await, ["0.7.0", "0.8.0"]);
    assert_eq!(h.registry().calls.borrow().tarballs.len(), 3);
}

/// a missing current is repaired at start, keeping a rollback's skip; a newer release is not paired with it
#[rt::test]
async fn a_missing_current_is_repaired_keeping_the_skip() {
    let mut h = harness(Host::default()).await;
    h.installed(&["0.7.0", "0.8.0", "0.9.0"]).await;
    h.latest("0.8.0");
    h.check().await;
    h.service.rollback(ID).await.unwrap(); // current 0.7.0, previous 0.8.0, skipping 0.8.0

    // latest is still the skipped 0.8.0: the start-up check reinstalls the rolled-back-to 0.7.0.
    rm(&h.engine_path(&["versions", "0.7.0"])).await;
    h.restart().await;
    let info = h.plugin().await;
    assert_eq!((version(&info.current), version(&info.previous)), (Some("0.7.0"), Some("0.8.0")));
    assert_eq!(info.skipped_version.as_deref(), Some("0.8.0"));
    assert_eq!(h.versions(TSRS).await, ["0.7.0", "0.8.0"]);

    // Missing again, and a newer release is out: it becomes current, and the missing one is not made the rollback target.
    rm(&h.engine_path(&["versions", "0.7.0"])).await;
    h.latest("0.9.0");
    h.check().await;
    let info = h.plugin().await;
    assert_eq!((version(&info.current), version(&info.previous)), (Some("0.9.0"), Some("0.8.0")));
    assert_eq!(info.skipped_version, None);
    assert_eq!(h.versions(TSRS).await, ["0.8.0", "0.9.0"]);
}

// The engine choice

/// the default engine is tsrs where it has a build, else tsc-rs; the plugin is supported when either is
#[rt::test]
async fn the_default_engine_per_host() {
    use PluginPlatformSupport::{Supported, Unsupported};
    let cases = [
        ("linux", "x64", HostLibc::Glibc, TSRS, [Supported, Supported]),
        ("linux", "arm64", HostLibc::Musl, TSRS, [Supported, Supported]),
        ("darwin", "arm64", HostLibc::Glibc, TSRS, [Supported, Supported]),
        ("darwin", "x64", HostLibc::Glibc, TSC_RS, [Unsupported, Supported]),
        ("win32", "x64", HostLibc::Glibc, TSC_RS, [Unsupported, Supported]),
        ("freebsd", "x64", HostLibc::Glibc, TSC_RS, [Unsupported, Unsupported]),
    ];
    for (platform, arch, libc, engine, support) in cases {
        let h = harness(Host { platform, arch, libc, ..Default::default() }).await;
        let info = h.plugin().await;
        let place = format!("{platform}/{arch}/{libc}");
        assert_eq!(info.engine, Some(engine), "{place}");
        let engines: Vec<_> = info.engines.unwrap().iter().map(|engine| (engine.id, engine.platform)).collect();
        assert_eq!(engines, [(TSRS, support[0]), (TSC_RS, support[1])], "{place}");
        assert_eq!(info.platform, support[1], "{place}");
        assert_eq!(info.source.label, if engine == TSRS { "oxc-project/tsrs" } else { "pingdotgg/ts-rust" }, "{place}");
        h.service.stop().await;
    }
}

/// the preload is told which engines this host has and its default
#[rt::test]
async fn the_preload_is_told_the_hosts_engines() {
    let h = harness(Host::on("darwin", "x64")).await;
    h.latest("9.9.9");
    h.enable().await;
    let written: Vec<_> = h.preload_options().into_iter().map(|options| (options.supported_engines, options.default_engine)).collect();
    assert_eq!(written, [(Some(vec![TSC_RS]), Some(TSC_RS))]);
}

/// switching engine while on installs the new one when it has nothing; each keeps its own versions
#[rt::test]
async fn switching_engine_while_on_installs_it() {
    let h = harness(Host::default()).await;
    h.publish(TSC_RS, "0.7.0").await;
    h.registries.tsc_rs.latest.replace("0.7.0".into());
    h.installed(&[TSRS_VERSION]).await;
    assert_eq!(version(&h.plugin().await.current), Some(TSRS_VERSION));
    assert_eq!(h.registries.tsc_rs.calls.borrow().latest, 0);

    let switched = h.update(ID, None, Some(TSC_RS)).await.unwrap();
    assert_eq!(switched.engine, Some(TSC_RS));
    assert_eq!(switched.current, None, "tsc-rs has nothing installed yet");
    assert_eq!(switched.source.label, "pingdotgg/ts-rust");
    h.service.settled().await;
    let info = h.plugin().await;
    assert_eq!(version(&info.current), Some("0.7.0"));
    assert!(info.enabled);
    assert_eq!(h.versions(TSC_RS).await, ["0.7.0"]);
    assert_eq!(h.versions(TSRS).await, [TSRS_VERSION], "tsrs's install stays");
    let stored = h.stored().await;
    assert_eq!(stored["engine"], "tsc-rs");
    assert_eq!(stored["current"]["version"], "0.7.0");
    assert_eq!(stored["tsrs"]["current"]["version"], TSRS_VERSION);
    assert_eq!(h.last_event().engine, Some(TSC_RS));

    // Back to tsrs: installed already, so nothing is fetched.
    let info = h.update(ID, None, Some(TSRS)).await.unwrap();
    h.service.settled().await;
    assert_eq!(version(&info.current), Some(TSRS_VERSION));
    assert_eq!(h.registries.tsrs.calls.borrow().latest, 1);
    let stored = h.stored().await;
    assert_eq!(stored["engine"], "tsrs");
    assert_eq!(stored["current"]["version"], "0.7.0");
}

/// switching engine while off installs nothing; turning on then installs the chosen engine
#[rt::test]
async fn switching_engine_while_off_installs_nothing() {
    let h = harness(Host::default()).await;
    h.publish(TSC_RS, "0.7.0").await;
    h.registries.tsc_rs.latest.replace("0.7.0".into());
    let info = h.update(ID, None, Some(TSC_RS)).await.unwrap();
    h.service.settled().await;
    assert!(!info.enabled);
    assert_eq!(info.engine, Some(TSC_RS));
    assert_eq!((h.registries.tsc_rs.calls.borrow().latest, h.registries.tsrs.calls.borrow().latest), (0, 0));

    // Both at once: one write, and the install is the chosen engine's.
    assert!(h.update(ID, Some(true), Some(TSC_RS)).await.unwrap().enabled);
    h.service.settled().await;
    assert_eq!(version(&h.plugin().await.current), Some("0.7.0"));
    assert_eq!(h.registries.tsrs.calls.borrow().latest, 0);
}

/// an engine without a build here is refused and nothing is written; a bundled plugin has no engine
#[rt::test]
async fn an_engine_without_a_build_is_refused() {
    let h = harness(Host::on("darwin", "x64")).await;
    refused(h.update(ID, None, Some(TSRS)).await, 409, PluginsErrorCode::PluginUnsupported);
    refused(h.update(ID, Some(true), Some(TSRS)).await, 409, PluginsErrorCode::PluginUnsupported);
    refused(h.update(PluginId::Excalidraw, None, Some(TSC_RS)).await, 400, PluginsErrorCode::InvalidRequest);
    assert!(h.seen.writes.borrow().is_empty());
    assert_eq!(h.update(ID, None, Some(TSC_RS)).await.unwrap().engine, Some(TSC_RS));
}

/// a carried-over engine without a build here, or an unknown one, reads as the default and is kept
#[rt::test]
async fn a_carried_over_engine_reads_as_the_default() {
    let tsrs = json!({ "current": { "version": "0.16.0", "integrity": "x", "installedAt": "t" } });
    let seed = json!({ "version": 1, "plugins": { "ts-rust": { "engine": "tsrs", "tsrs": tsrs } } });
    let h = harness(Host { platform: "win32", ..Host::seed(&seed) }).await;
    let info = h.plugin().await;
    assert_eq!(info.engine, Some(TSC_RS));
    assert_eq!(info.current, None, "tsrs's version is not shown as tsc-rs's");

    let linux = harness(Host::seed(&json!({ "version": 1, "plugins": { "ts-rust": { "engine": "tsgo", "newerField": 1 } } }))).await;
    assert_eq!(linux.plugin().await.engine, Some(TSRS));
    linux.latest("9.9.9");
    linux.enable().await;
    let stored = linux.stored().await;
    assert_eq!(stored["engine"], "tsgo", "a newer build's engine is kept");
    assert_eq!(stored["newerField"], 1);
}

/// a record from before the engine choice: tsrs becomes active and is installed, tsc-rs's version stays recorded
#[rt::test]
async fn a_record_from_before_the_engine_choice() {
    let current = json!({ "version": "0.7.0", "integrity": "sha512-old", "installedAt": "2026-10-14T10:00:00.000Z" });
    let record = json!({ "enabled": true, "current": current, "lastCheckAt": "2026-10-14T10:00:00.000Z" });
    let h = harness(Host { start: false, ..Host::seed(&json!({ "version": 1, "plugins": { "ts-rust": record } })) }).await;
    // tsc-rs 0.7.0's files, as an older build installed them.
    let old_binary = path::join(&[&h.engine_dirs.tsc_rs, "versions", "0.7.0", "tsc"]);
    fs::mkdir(&path::dirname(&old_binary), MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file_with(&old_binary, "#!/bin/sh\n", WriteFileOptions::new().mode(0o755)).await.unwrap();
    h.publish(TSRS, TSRS_VERSION).await;
    h.latest(TSRS_VERSION);

    h.service.start().await;
    h.service.settled().await;
    let info = h.plugin().await;
    assert_eq!(info.engine, Some(TSRS));
    assert_eq!(version(&info.current), Some(TSRS_VERSION), "the start-up check installed tsrs");
    assert_eq!(info.previous, None, "tsc-rs's version is no tsrs rollback target");
    assert_eq!(h.registries.tsc_rs.calls.borrow().latest, 0);
    let stored = h.stored().await;
    assert_eq!(stored["current"], current);
    assert_eq!(stored["lastCheckAt"], "2026-10-14T10:00:00.000Z");
    assert_eq!(stored.get("engine"), None);
    assert_eq!(stored["tsrs"]["current"]["version"], TSRS_VERSION);
    assert!(exists(&old_binary).await);
}

/// rollback, skip and errors are the active engine's; remove downloads clears both engines
#[rt::test]
async fn versions_and_errors_are_the_active_engines() {
    let h = harness(Host::default()).await;
    h.publish(TSC_RS, "0.7.0").await;
    h.registries.tsc_rs.latest.replace("0.7.0".into());
    h.installed(&["0.15.0", "0.16.0"]).await;
    h.latest("0.16.0");
    h.check().await;
    h.update(ID, None, Some(TSC_RS)).await.unwrap();
    h.service.settled().await;

    // tsc-rs has one version: no rollback, though tsrs has a previous one.
    refused(h.service.rollback(ID).await, 409, PluginsErrorCode::NoPreviousVersion);
    h.registries.tsc_rs.fail_with.replace(Some("ECONNRESET".into()));
    h.check().await;
    assert_eq!(h.plugin().await.last_error.unwrap().message, "ECONNRESET");

    h.update(ID, None, Some(TSRS)).await.unwrap();
    assert_eq!(h.plugin().await.last_error, None, "tsc-rs's error is not tsrs's");
    let info = h.service.rollback(ID).await.unwrap();
    assert_eq!(version(&info.current), Some("0.15.0"));
    assert_eq!(info.skipped_version.as_deref(), Some("0.16.0"));
    let stored = h.stored().await;
    assert_eq!(stored["current"]["version"], "0.7.0");
    assert_eq!(stored.get("skippedVersion"), None);
    assert_eq!(stored["lastError"]["message"], "ECONNRESET");

    h.turn(false).await;
    assert_eq!(h.service.remove_downloads(ID).await.unwrap().current, None);
    for dir in [&h.engine_dirs.tsrs, &h.engine_dirs.tsc_rs] {
        assert!(!exists(&path::join(&[dir, "versions"])).await);
    }
    assert!(exists(&ts_rust_preload_path(&h.base_dir)).await);
    let stored = h.stored().await;
    for record in [&stored, &stored["tsrs"]] {
        assert!(["current", "previous", "skippedVersion"].iter().all(|key| record.get(key).is_none()));
    }
    assert_eq!(stored["engine"], "tsrs", "the choice survives");
}

/// start empties both engines' staging dirs
#[rt::test]
async fn start_empties_both_staging_dirs() {
    let h = harness(Host { start: false, ..Default::default() }).await;
    let left_over = [TSRS, TSC_RS].map(|engine| path::join(&[&h.engine_dirs[engine], ".tmp", "left-over"]));
    for dir in &left_over {
        fs::mkdir(dir, MkdirOptions::RECURSIVE).await.unwrap();
    }
    h.service.start().await;
    h.service.settled().await;
    for dir in &left_over {
        assert!(!exists(dir).await);
    }
}

/// boxes: the tooling state follows on/off, the engine and installs; a box's status shows in PluginInfo.boxes
#[rt::test]
async fn the_box_tooling_state_and_statuses() {
    let h = harness(Host::default()).await;
    h.publish(TSRS, "0.16.0").await;
    h.latest("0.16.0");
    assert_eq!(h.service.ts_rust_tooling_state(), Some(TsRustToolingState::default()));

    // The box plugin hears only about what boxes get, not about job progress.
    let registry = Some(h.registry().deps().fetch_json);
    let tooling = create_ts_rust_tooling_plugin(TsRustToolingPluginOptions { registry, ..TsRustToolingPluginOptions::new(h.service.clone()) });
    let changes = Rc::new(Cell::new(0));
    let heard = changes.clone();
    let subscription = tooling.on_change(Rc::new(move || heard.set(heard.get() + 1)));
    h.enable().await;
    let current = PerEngine { tsrs: Some("0.16.0".to_owned()), tsc_rs: None };
    assert_eq!(h.service.ts_rust_tooling_state(), Some(TsRustToolingState { enabled: true, engine: None, current }));
    assert_eq!(changes.get(), 2, "turned on, then installed");
    // tsc-rs's registry has no release: the switch is a change, its failed install is not.
    h.update(ID, None, Some(TSC_RS)).await.unwrap();
    h.service.settled().await;
    assert_eq!(h.service.ts_rust_tooling_state().unwrap().engine, Some(TSC_RS));
    assert_eq!(changes.get(), 3);
    subscription.off();
    h.turn(false).await;
    h.service.settled().await;
    assert_eq!(changes.get(), 3, "unsubscribed");

    assert_eq!(h.plugin().await.boxes, None, "no box, no field");
    let statuses = vec![PluginBoxToolingStatus {
        box_id: "b1".into(),
        state: PluginBoxToolingState::Failed,
        message: Some("smoke-test: tsc-rs --version exited with code 1".into()),
        updated_at: "2026-10-20T00:00:00.000Z".into(),
    }];
    let source = statuses.clone();
    h.service.set_box_tooling_status_source(Some(Rc::new(move |id| if id == ID { source.clone() } else { Vec::new() })));
    let before = h.seen.events.borrow().len();
    h.service.box_tooling_changed();
    h.service.settled().await;
    assert_eq!(h.seen.events.borrow().len(), before + 1, "a box status change is broadcast");
    assert_eq!(h.last_event().boxes.as_ref(), Some(&statuses));
    assert_eq!(h.plugin().await.boxes, Some(statuses));
    assert_eq!(h.plugin_of(PluginId::Excalidraw).await.boxes, None);
}

/// No TS counterpart: a field set on the record read from the file goes behind those it had; the next read gives the schema's order again.
#[rt::test]
async fn a_field_the_record_did_not_have_is_written_last() {
    let at = "2026-01-01T00:00:00.000Z";
    let record = json!({ "lastCheckAt": at, "newer": 1 });
    let h = harness(Host::seed(&json!({ "version": 1, "plugins": { "ts-rust": record } }))).await;
    let keys = || {
        let writes = h.seen.writes.borrow();
        let record = writes.last().unwrap()["plugins"]["ts-rust"].as_object().unwrap().clone();
        record.keys().cloned().collect::<Vec<_>>().join(",")
    };
    h.update(PluginId::TsRust, None, Some(TSC_RS)).await.unwrap();
    assert_eq!(keys(), "lastCheckAt,newer,engine");
    h.update(PluginId::TsRust, None, Some(TSRS)).await.unwrap();
    assert_eq!(keys(), "lastCheckAt,engine,newer");
    let fresh = harness(Host::default()).await;
    fresh.update(PluginId::TsRust, Some(true), Some(TSC_RS)).await.unwrap();
    assert_eq!(json::stringify(&fresh.seen.writes.borrow()[0]), r#"{"version":1,"plugins":{"ts-rust":{"engine":"tsc-rs","enabled":true}}}"#);
}
