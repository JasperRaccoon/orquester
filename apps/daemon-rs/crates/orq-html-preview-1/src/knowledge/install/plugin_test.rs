//! Port of apps/daemon/src/knowledge/install/plugin.test.ts
//!
//! "Knowledge Graph" through the generalized `PluginsService`: install on first enable, checks offering newer patches of the pinned line only, rollback,
//! remove downloads, `last_error`, its own job lane beside ts-rust's, the hourly check, and `KnowledgeRuntimePort` following it all. A fake uv/PyPI/model
//! host stands in for the network and the children.
use crate::plugins::plugins_service::{PLUGIN_CHECK_INTERVAL_MS, PluginsError, PluginsErrorCode, PluginsService, PluginsServiceOptions};
use indexmap::IndexMap;
use orq_agent_host_checkpoints_1::plugins::testing::{FakeRegistry, combined_registry_deps, fake_registry};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::{HostLibc, TS_CHECKER_ENGINE_SPECS};
use orq_api_5::api_pkg::{
    PluginId, PluginInfo, PluginInstalledVersionInfo, PluginJobState, PluginPlatformSupport, PluginsResponse, SetPluginEnabledRequest, TsCheckerEngine,
};
use orq_config_3::config_pkg::{knowledge_runtime_dir, plugins_config_path};
use orq_knowledge_linking_1::knowledge::install::installer::{CommandResult, knowledge_version_dir};
use orq_knowledge_linking_1::knowledge::install::pins::{MYKG_PINNED_VERSION, MYKG_PINNED_WHEEL_SHA256, tiktoken_cache_key};
use orq_knowledge_linking_1::knowledge::install::runtime::{KnowledgeRuntimeTracker, KnowledgeRuntimeTrackerOptions};
use orq_knowledge_linking_1::knowledge::install::testing::{
    FakeKnowledgeHost, FakeKnowledgeHostOptions, FakeModel, FakeModelOptions, fake_knowledge_host, make_model, make_uv_build, pypi_wheel,
};
use orq_knowledge_linking_1::knowledge::install::updater::{KnowledgeGraphUpdaterOptions, create_knowledge_graph_updater};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRuntime, KnowledgeRuntimePort, KnowledgeVectorThresholds};
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::testing::{TempDir, temp_dir};
use rt::{Env, Result, json, path};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

const ID: PluginId = PluginId::KnowledgeGraph;
const NEWER: &str = "0.4.11";
const MODEL_FILE: &str = "onnx/model_quantized.onnx";

struct Harness {
    runtime_dir: String,
    file: String,
    host: Rc<FakeKnowledgeHost>,
    model: FakeModel,
    service: Rc<PluginsService>,
    tracker: Rc<KnowledgeRuntimeTracker>,
    events: Rc<RefCell<Vec<PluginsResponse>>>,
    runtimes: Rc<RefCell<Vec<Option<KnowledgeRuntime>>>>,
    registries: [FakeRegistry; 2],
    _dir: TempDir,
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.tracker.stop();
    }
}

async fn harness() -> Harness {
    harness_on("linux").await
}
async fn harness_on(platform: &str) -> Harness {
    let dir = temp_dir("orq-kg-plugin-");
    let base_dir = dir.join("appdir");
    let workspaces = dir.join("workspaces");
    fs::mkdir(&workspaces, MkdirOptions::RECURSIVE).await.unwrap();
    let uv = make_uv_build(dir.path()).await.unwrap();
    let model = make_model(FakeModelOptions::default());
    let host = fake_knowledge_host(FakeKnowledgeHostOptions { uv: uv.clone(), model: model.clone() });
    let registries =
        [TsCheckerEngine::Tsrs, TsCheckerEngine::TscRs].map(|engine| fake_registry(None, Some(TS_CHECKER_ENGINE_SPECS[engine]), None));
    let env = Env::from([("PATH".to_owned(), rt::env::get("PATH").unwrap_or_default())]);
    let updater = create_knowledge_graph_updater(KnowledgeGraphUpdaterOptions {
        deps: Some(host.deps()),
        uv: Some((platform == "linux").then_some(uv.build)),
        model: Some(model.spec.clone()),
        encodings: Some(host.encodings.borrow().clone()),
        ..KnowledgeGraphUpdaterOptions::new(base_dir.clone(), platform, "x64", HostLibc::Glibc, env.clone())
    });
    let service = PluginsService::new(PluginsServiceOptions {
        installer: Some(combined_registry_deps(&registries)),
        env: Some(env),
        platform: Some(platform.into()),
        arch: Some("x64".into()),
        libc: Some(HostLibc::Glibc),
        write_preload: Some(Rc::new(|_, _| Box::pin(async { Ok(()) }))),
        set_session_preload: Some(Rc::new(|_| {})),
        knowledge_graph: Some(updater),
        logger: Some(rt::console::silent()),
        ..PluginsServiceOptions::new(
            base_dir.clone(),
            Rc::new(move || workspaces.clone()),
            Rc::new(|file, value| {
                Box::pin(async move {
                    fs::mkdir(&path::dirname(&file), MkdirOptions::RECURSIVE).await?;
                    fs::write_file(&file, format!("{}\n", json::stringify_pretty(&value, 2))).await
                })
            }),
        )
    });
    let service = service.unwrap();
    let events: Rc<RefCell<Vec<PluginsResponse>>> = Rc::default();
    let heard = events.clone();
    service.events.on(move |response| heard.borrow_mut().push(response.clone()));
    let tracker = KnowledgeRuntimeTracker::new(KnowledgeRuntimeTrackerOptions {
        base_dir: base_dir.clone(),
        plugins: service.clone(),
        model: Some(model.spec.clone()),
        logger: Some(rt::console::silent()),
    });
    let runtimes: Rc<RefCell<Vec<Option<KnowledgeRuntime>>>> = Rc::default();
    let seen = runtimes.clone();
    tracker.on_change(Rc::new(move |runtime| seen.borrow_mut().push(runtime.cloned())));
    service.start().await;
    service.settled().await;
    tracker.start().await;
    Harness {
        runtime_dir: knowledge_runtime_dir(&base_dir),
        file: plugins_config_path(&base_dir),
        host,
        model,
        service,
        tracker,
        events,
        runtimes,
        registries,
        _dir: dir,
    }
}

impl Harness {
    async fn info(&self) -> PluginInfo {
        self.service.get(ID).await.unwrap()
    }
    async fn settle(&self) {
        self.service.settled().await;
        self.tracker.start().await;
    }
    async fn turn(&self, on: bool) -> PluginInfo {
        self.service.update(ID, SetPluginEnabledRequest { enabled: Some(on), engine: None }).await.unwrap()
    }
    /// Turned on and installed.
    async fn enabled() -> Self {
        let h = harness().await;
        h.turn(true).await;
        h.settle().await;
        h
    }
    async fn check(&self) {
        self.service.check_now(ID).await.unwrap();
        self.settle().await;
    }
    /// An hour passes for the timer alone.
    async fn hour(&self) {
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(PLUGIN_CHECK_INTERVAL_MS as u64)).await;
        tokio::time::resume();
        rt::time::sleep(1).await;
        self.settle().await;
    }
    async fn on_disk(&self) -> Value {
        read_json(&self.file).await["plugins"][ID.as_str()].clone()
    }
    async fn versions(&self) -> Vec<String> {
        let mut names = fs::readdir(&path::join(&[&self.runtime_dir, "versions"])).await.unwrap_or_default();
        names.sort();
        names
    }
    /// `sub` in `version`'s dir.
    fn in_version(&self, version: &str, sub: &[&str]) -> String {
        let dir = knowledge_version_dir(&self.runtime_dir, version);
        let mut parts = vec![dir.as_str()];
        parts.extend(sub);
        path::join(&parts)
    }
    fn publish(&self, version: &str, sha: char) {
        let wheel = pypi_wheel(version, &sha.to_string().repeat(64), false);
        self.host.pypi.borrow_mut().insert(version.to_owned(), vec![wheel]);
    }
    fn publish_newer(&self) {
        self.publish(NEWER, 'b');
    }
    fn downloads(&self) -> usize {
        self.host.calls.borrow().downloads.len()
    }
    fn uv_runs(&self) -> usize {
        self.host.calls.borrow().run.iter().filter(|call| call.command.ends_with("/uv")).count()
    }
    fn model_urls(&self) -> Vec<String> {
        self.model.spec.files.iter().map(|file| self.model.spec.file_url(&file.path)).collect()
    }
    fn active(&self) -> Option<KnowledgeRuntime> {
        self.tracker.current()
    }
    fn active_version(&self) -> Option<String> {
        self.active().map(|runtime| runtime.mykg_version)
    }
    fn model_ready(&self) -> Option<bool> {
        self.active().and_then(|runtime| runtime.embedding_model_ready)
    }
    fn ts_rust_calls(&self) -> usize {
        self.registries.iter().map(|registry| registry.calls.borrow().latest as usize + registry.calls.borrow().meta.len()).sum()
    }
    /// Make `version` look installed by an Orquester build that shipped another prompt overlay; its manifest.
    async fn stale_overlay(&self, version: &str) -> String {
        let file = self.in_version(version, &["runtime.json"]);
        let mut manifest = read_json(&file).await;
        manifest["overlay"]["digest"] = "0".repeat(64).into();
        fs::write_file(&file, json::stringify(&manifest)).await.unwrap();
        file
    }
    /// Make `version` look installed by an Orquester build that shipped all-MiniLM-L6-v2: its manifest names that model and only that model's files are in
    /// `models/`.
    async fn old_model(&self, version: &str) {
        let file = self.in_version(version, &["runtime.json"]);
        let mut manifest = read_json(&file).await;
        manifest["embeddingModel"] =
            json!({ "id": "Xenova/all-MiniLM-L6-v2", "revision": "751bff37182d3f1213fa05d7196b954e230abad9", "dimensions": 384 });
        fs::write_file(&file, json::stringify(&manifest)).await.unwrap();
        rm(&self.in_version(version, &["models"])).await;
        let old = self.in_version(version, &["models", "Xenova", "all-MiniLM-L6-v2", MODEL_FILE]);
        fs::mkdir(&path::dirname(&old), MkdirOptions::RECURSIVE).await.unwrap();
        fs::write_file(&old, "old model").await.unwrap();
    }
}

async fn read_json(file: &str) -> Value {
    json::parse(&fs::read_file_to_string(file).await.unwrap()).unwrap()
}
async fn rm(path: &str) {
    fs::rm(path, RmOptions { recursive: true, ..Default::default() }).await.unwrap();
}
fn version(installed: &Option<PluginInstalledVersionInfo>) -> Option<&str> {
    installed.as_ref().map(|installed| installed.version.as_str())
}
fn error_step(info: &PluginInfo) -> Option<&str> {
    info.last_error.as_ref().map(|error| error.step.as_str())
}
#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>, code: PluginsErrorCode) {
    let error = result.expect_err("a refusal");
    let refusal = error.downcast_ref::<PluginsError>().unwrap_or_else(|| panic!("{error:?}"));
    assert_eq!((refusal.status, refusal.code), (409, code));
}

/// off by default, no installed version or active job; nothing fetched
#[rt::test]
async fn off_by_default() {
    let h = harness().await;
    let plugin = h.info().await;
    assert!(!plugin.enabled);
    assert_eq!((plugin.current, plugin.previous, plugin.job), (None, None, PluginJobState::Idle));
    let calls = h.host.calls.borrow().clone();
    assert!(calls.json.is_empty() && calls.downloads.is_empty() && calls.texts.is_empty() && calls.run.is_empty());
    assert_eq!(h.active(), None);
}

/// turning it on installs the pinned runtime in its own lane; the runtime port follows
#[rt::test]
async fn turning_on_installs_the_pinned_runtime() {
    let h = harness().await;
    assert!(h.turn(true).await.enabled);
    h.settle().await;

    let plugin = h.info().await;
    let current = plugin.current.unwrap();
    assert_eq!(current.version, MYKG_PINNED_VERSION);
    assert_eq!(current.integrity, format!("sha256:{MYKG_PINNED_WHEEL_SHA256}"));
    assert_eq!(plugin.last_check_at.as_deref(), Some("2026-10-23T12:00:00.000Z"));
    assert_eq!(plugin.job, PluginJobState::Idle);
    assert_eq!(h.versions().await, [MYKG_PINNED_VERSION]);
    let stored = h.on_disk().await;
    assert_eq!(stored["enabled"], true);
    assert_eq!(stored["current"]["version"], MYKG_PINNED_VERSION);

    // Its jobs went out as its own; ts-rust stayed idle and fetched nothing.
    let jobs_of = |id| {
        let job = |event: &PluginsResponse| event.plugins.iter().find(|plugin| plugin.id == id).unwrap().job;
        h.events.borrow().iter().map(job).collect::<Vec<_>>()
    };
    use PluginJobState::{Checking, Idle, Installing};
    assert_eq!(jobs_of(ID), [Idle, Checking, Installing, Idle]);
    assert!(jobs_of(PluginId::TsRust).iter().all(|job| *job == Idle));
    assert_eq!(h.ts_rust_calls(), 0);

    let runtime = KnowledgeRuntime {
        mykg_version: MYKG_PINNED_VERSION.into(),
        mykg_bin: h.in_version(MYKG_PINNED_VERSION, &["venv", "bin", "mykg"]),
        python_bin: h.in_version(MYKG_PINNED_VERSION, &["venv", "bin", "python"]),
        embedding_model_dir: h.in_version(MYKG_PINNED_VERSION, &["models"]),
        embedding_model_id: "Fixture/mini-model".into(),
        embedding_dimensions: 384,
        embedding_model_ready: Some(true),
        embedding_query_prefix: Some("query: ".into()),
        embedding_passage_prefix: Some("passage: ".into()),
        embedding_max_tokens: Some(512),
        embedding_thresholds: Some(KnowledgeVectorThresholds { minimum: 0.8, good: 0.84, strong: 0.88, duplicate: 0.95 }),
        tiktoken_cache_dir: h.in_version(MYKG_PINNED_VERSION, &["tiktoken"]),
    };
    assert_eq!(h.active().as_ref(), Some(&runtime));
    assert_eq!(*h.runtimes.borrow(), [Some(runtime)]);

    // On again: nothing more to install.
    let downloads = h.downloads();
    h.turn(true).await;
    h.settle().await;
    assert_eq!(h.downloads(), downloads);
}

/// Turning it on answers the job of that same turn: the pinned release needs no network, and what it resolves to is still only seen a turn later. (Not a TS test:
/// Node gives this by itself.)
#[rt::test]
async fn turning_on_answers_that_it_is_checking() {
    let h = harness().await;
    assert_eq!(h.turn(true).await.job, PluginJobState::Checking);
    h.settle().await;
}

/// the first install is the pinned version even when PyPI has a newer patch; the next check offers that
#[rt::test]
async fn the_first_install_is_the_pinned_version() {
    let h = harness().await;
    h.publish_newer();
    h.turn(true).await;
    h.settle().await;
    let current = h.info().await.current.unwrap();
    assert_eq!(current.version, MYKG_PINNED_VERSION, "the tested version first");
    assert_eq!(current.integrity, format!("sha256:{MYKG_PINNED_WHEEL_SHA256}"));
    assert!(h.host.calls.borrow().json.is_empty(), "resolved from the pin, no PyPI lookup");

    h.check().await;
    let plugin = h.info().await;
    assert_eq!((version(&plugin.current), version(&plugin.previous)), (Some(NEWER), Some(MYKG_PINNED_VERSION)));

    // After "Remove downloads", turning it on again is a first install again.
    h.turn(false).await;
    h.service.remove_downloads(ID).await.unwrap();
    h.turn(true).await;
    h.settle().await;
    let plugin = h.info().await;
    assert_eq!((version(&plugin.current), version(&plugin.previous)), (Some(MYKG_PINNED_VERSION), None));
    assert_eq!(h.versions().await, [MYKG_PINNED_VERSION]);
}

/// checks offer newer patches of the pinned line only; updates keep current and previous
#[rt::test]
async fn checks_offer_newer_patches_of_the_pinned_line() {
    let h = Harness::enabled().await;
    h.publish("0.5.0", 'f');
    h.check().await;
    assert_eq!(version(&h.info().await.current), Some(MYKG_PINNED_VERSION), "0.5.0 is not offered");

    h.publish_newer();
    h.check().await;
    let plugin = h.info().await;
    assert_eq!((version(&plugin.current), version(&plugin.previous)), (Some(NEWER), Some(MYKG_PINNED_VERSION)));
    assert_eq!(h.active_version().as_deref(), Some(NEWER));

    h.publish("0.4.12", 'c');
    h.check().await;
    let plugin = h.info().await;
    assert_eq!((version(&plugin.current), version(&plugin.previous)), (Some("0.4.12"), Some(NEWER)));
    assert_eq!(h.versions().await, [NEWER, "0.4.12"], "older versions are pruned");
    let runtimes: Vec<_> = h.runtimes.borrow().iter().map(|runtime| runtime.as_ref().unwrap().mykg_version.clone()).collect();
    assert_eq!(runtimes, [MYKG_PINNED_VERSION, NEWER, "0.4.12"]);
}

/// rollback swaps current and previous and skips the version rolled back from
#[rt::test]
async fn rollback_swaps_and_skips() {
    let h = Harness::enabled().await;
    h.publish_newer();
    h.check().await;

    let rolled = h.service.rollback(ID).await.unwrap();
    h.settle().await;
    assert_eq!((version(&rolled.current), version(&rolled.previous)), (Some(MYKG_PINNED_VERSION), Some(NEWER)));
    assert_eq!(rolled.skipped_version.as_deref(), Some(NEWER));
    assert_eq!(h.active_version().as_deref(), Some(MYKG_PINNED_VERSION));

    // The skipped version is not reinstalled by a check.
    let downloads = h.downloads();
    h.check().await;
    assert_eq!(version(&h.info().await.current), Some(MYKG_PINNED_VERSION));
    assert_eq!(h.downloads(), downloads);

    // A rollback target whose files are gone is refused.
    rm(&h.in_version(NEWER, &[])).await;
    refused(h.service.rollback(ID).await, PluginsErrorCode::NoPreviousVersion);
}

/// a previous version installed with an older overlay is still a rollback target; the next check repairs it
#[rt::test]
async fn an_older_overlay_is_still_a_rollback_target() {
    let h = Harness::enabled().await;
    h.publish_newer();
    h.check().await;
    let manifest = h.stale_overlay(MYKG_PINNED_VERSION).await;

    let rolled = h.service.rollback(ID).await.unwrap();
    h.settle().await;
    assert_eq!(version(&rolled.current), Some(MYKG_PINNED_VERSION));
    assert_eq!(rolled.skipped_version.as_deref(), Some(NEWER));
    assert_eq!(h.active_version().as_deref(), Some(MYKG_PINNED_VERSION));

    // The check reinstalls the version rolled back to (with the shipped overlay), not the skipped one.
    h.check().await;
    let plugin = h.info().await;
    assert_eq!((version(&plugin.current), version(&plugin.previous)), (Some(MYKG_PINNED_VERSION), Some(NEWER)));
    assert_eq!(plugin.skipped_version.as_deref(), Some(NEWER));
    assert_ne!(read_json(&manifest).await["overlay"]["digest"], "0".repeat(64));
}

/// an update over a current version with an older overlay keeps it as the rollback target
#[rt::test]
async fn an_update_keeps_a_stale_current_as_previous() {
    let h = Harness::enabled().await;
    h.stale_overlay(MYKG_PINNED_VERSION).await;
    h.publish_newer();
    h.check().await;
    let plugin = h.info().await;
    assert_eq!((version(&plugin.current), version(&plugin.previous)), (Some(NEWER), Some(MYKG_PINNED_VERSION)));
    assert_eq!(h.versions().await, [MYKG_PINNED_VERSION, NEWER]);
}

/// an install from before the model change keeps linking; the hourly check brings the model alone
#[rt::test]
async fn an_older_model_is_repaired_alone() {
    let h = Harness::enabled().await;
    h.old_model(MYKG_PINNED_VERSION).await;
    h.service.box_tooling_changed(); // any plugins.changed makes the port look again
    h.settle().await;
    // myKG is intact: the runtime stays (linking runs); the model is not there (search on text).
    assert_eq!(h.active_version().as_deref(), Some(MYKG_PINNED_VERSION));
    assert_eq!(h.model_ready(), Some(false));

    let (uv, downloads) = (h.uv_runs(), h.downloads());
    h.hour().await;
    let plugin = h.info().await;
    assert_eq!(version(&plugin.current), Some(MYKG_PINNED_VERSION));
    assert_eq!(plugin.previous, None, "a repair is no update");
    assert_eq!(plugin.last_error, None);
    assert_eq!(h.uv_runs(), uv, "no venv rebuilt");
    assert_eq!(h.host.calls.borrow().downloads[downloads..], h.model_urls(), "only the model was downloaded");
    let runtime = h.active().unwrap();
    assert_eq!(runtime.embedding_model_ready, Some(true));
    assert_eq!(runtime.embedding_model_id, h.model.spec.id);
    assert_eq!(runtime.embedding_query_prefix.as_deref(), Some("query: "));
    assert_eq!(fs::readdir(&h.in_version(MYKG_PINNED_VERSION, &["models"])).await.unwrap(), ["Fixture"]);
    assert_eq!(h.versions().await, [MYKG_PINNED_VERSION]);
}

/// a failed model repair is not retried every hour; turning on and a manual check retry it
#[rt::test]
async fn a_failed_model_repair_is_not_retried_every_hour() {
    let h = Harness::enabled().await;
    h.old_model(MYKG_PINNED_VERSION).await;
    h.service.box_tooling_changed();
    h.settle().await;
    let model_url = h.model.spec.file_url(MODEL_FILE);
    let good = h.host.downloads.borrow_mut().insert(model_url.clone(), b"tampered".to_vec()).unwrap();
    let tries = || h.host.calls.borrow().downloads.iter().filter(|url| **url == model_url).count();
    let before = tries();
    let model_tries = || tries() - before;

    // The first automatic attempt runs, and fails.
    h.hour().await;
    assert_eq!(model_tries(), 1);
    let failed = h.info().await;
    assert_eq!(version(&failed.current), Some(MYKG_PINNED_VERSION));
    assert_eq!(error_step(&failed), Some("model"));
    assert!(failed.last_error.unwrap().message.contains("does not match its sha256"));
    assert_eq!(h.active_version().as_deref(), Some(MYKG_PINNED_VERSION));
    assert_eq!(h.model_ready(), Some(false));
    let manifest = read_json(&h.in_version(MYKG_PINNED_VERSION, &["runtime.json"])).await;
    assert_eq!(manifest["embeddingModel"]["id"], "Xenova/all-MiniLM-L6-v2", "the version was left as it was");
    assert_eq!(h.on_disk().await["lastError"]["version"], MYKG_PINNED_VERSION);

    // The next hourly checks leave it (each try is a ~130 MB download); the error stays.
    let lookups = h.host.calls.borrow().json.len();
    h.hour().await;
    h.hour().await;
    assert!(h.host.calls.borrow().json.len() > lookups, "the hourly checks ran");
    assert_eq!(model_tries(), 1, "no model download every hour");
    assert_eq!(error_step(&h.info().await), Some("model"));
    assert_eq!(h.active_version().as_deref(), Some(MYKG_PINNED_VERSION), "linking keeps running");

    // Turning the plugin on again retries it (as a start does).
    h.turn(false).await;
    h.turn(true).await;
    h.settle().await;
    assert_eq!(model_tries(), 2);

    // A manual check retries it too; with a good download the model is in place.
    h.host.downloads.borrow_mut().insert(model_url.clone(), good);
    h.check().await;
    assert_eq!(h.info().await.last_error, None);
    assert_eq!(h.model_ready(), Some(true));
}

/// rollback to a version with the old model still works; the next check gives it the new model
#[rt::test]
async fn rollback_to_a_version_with_the_old_model() {
    let h = Harness::enabled().await;
    h.publish_newer();
    h.check().await;
    h.old_model(MYKG_PINNED_VERSION).await;

    let rolled = h.service.rollback(ID).await.unwrap();
    h.settle().await;
    assert_eq!((version(&rolled.current), version(&rolled.previous)), (Some(MYKG_PINNED_VERSION), Some(NEWER)));
    assert_eq!(h.active_version().as_deref(), Some(MYKG_PINNED_VERSION));
    assert_eq!(h.model_ready(), Some(false));

    let (uv, downloads) = (h.uv_runs(), h.downloads());
    h.check().await;
    let plugin = h.info().await;
    assert_eq!(version(&plugin.current), Some(MYKG_PINNED_VERSION), "the version rolled back to, not the skipped one");
    assert_eq!(version(&plugin.previous), Some(NEWER));
    assert_eq!(plugin.skipped_version.as_deref(), Some(NEWER));
    assert_eq!(h.uv_runs(), uv);
    assert_eq!(h.host.calls.borrow().downloads[downloads..], h.model_urls());
    assert_eq!(h.model_ready(), Some(true));
    assert_eq!(h.versions().await, [MYKG_PINNED_VERSION, NEWER]);
}

/// a failed install records its step and version; the hourly check does not retry it, a manual one does
#[rt::test]
async fn a_failed_install_is_not_retried_by_the_hourly_check() {
    let h = Harness::enabled().await;
    h.publish_newer();
    h.host.omit_prompts.borrow_mut().insert("pass2/system.txt".into());
    h.check().await;
    let plugin = h.info().await;
    assert_eq!(version(&plugin.current), Some(MYKG_PINNED_VERSION), "current kept");
    assert_eq!(error_step(&plugin), Some("overlay"));
    assert!(plugin.last_error.unwrap().message.contains("pass2/system.txt"));
    assert_eq!(h.on_disk().await["lastError"]["version"], NEWER);
    assert_eq!(h.versions().await, [MYKG_PINNED_VERSION]);
    assert_eq!(h.active_version().as_deref(), Some(MYKG_PINNED_VERSION));

    let downloads = h.downloads();
    let lookups = h.host.calls.borrow().json.len();
    h.hour().await;
    assert!(h.host.calls.borrow().json.len() > lookups, "the hourly check ran");
    assert_eq!(h.downloads(), downloads, "it did not download the failed release again");
    assert_eq!(error_step(&h.info().await), Some("overlay"), "its error stays");

    h.host.omit_prompts.borrow_mut().clear();
    h.check().await;
    let plugin = h.info().await;
    assert_eq!(version(&plugin.current), Some(NEWER));
    assert_eq!(plugin.last_error, None);
}

/// a first install that failed is retried by the hourly check
#[rt::test]
async fn a_failed_first_install_is_retried() {
    let h = harness().await;
    h.host.fail_uv.borrow_mut().insert("pip".into(), "network unreachable".into());
    h.turn(true).await;
    h.settle().await;
    let plugin = h.info().await;
    assert_eq!(error_step(&plugin), Some("packages"));
    assert_eq!(plugin.current, None);

    h.hour().await;
    assert_eq!(version(&h.info().await.current), Some(MYKG_PINNED_VERSION));
}

/// a myKG that rejects the generated config records a smoke-test error and keeps the working version
#[rt::test]
async fn a_rejected_config_keeps_the_working_version() {
    let h = Harness::enabled().await;
    h.publish_newer();
    let stderr = "Traceback (most recent call last):\nKeyError: 'batch_per_file'\n".to_owned();
    h.host.config_check.replace(Some(CommandResult { exit_code: Some(1), stderr, ..Default::default() }));
    h.check().await;
    let plugin = h.info().await;
    assert_eq!(version(&plugin.current), Some(MYKG_PINNED_VERSION));
    assert_eq!(error_step(&plugin), Some("smoke-test"));
    assert_eq!(
        plugin.last_error.unwrap().message,
        "myKG 0.4.11 rejected the generated config (profile agent-claude-code): Traceback (most recent call last): | KeyError: 'batch_per_file'"
    );
    assert_eq!(h.on_disk().await["lastError"]["version"], NEWER);
    assert_eq!(h.versions().await, [MYKG_PINNED_VERSION]);
}

/// a runtime missing its tiktoken encoding is repaired by the next check
#[rt::test]
async fn a_missing_tiktoken_encoding_is_repaired() {
    let h = Harness::enabled().await;
    let cache = h.active().unwrap().tiktoken_cache_dir;
    let url = h.host.encodings.borrow()[0].url.clone();
    rm(&path::join(&[&cache, &tiktoken_cache_key(&url)])).await;
    let downloads = h.downloads();
    h.check().await;
    assert!(h.downloads() > downloads, "reinstalled");
    let plugin = h.info().await;
    assert_eq!(version(&plugin.current), Some(MYKG_PINNED_VERSION));
    assert_eq!(plugin.previous, None, "a repair is no update");
    assert_eq!(fs::readdir(&cache).await.unwrap().len(), 1);
}

/// remove downloads is refused while on, then deletes the runtime and keeps the settings
#[rt::test]
async fn remove_downloads_keeps_the_settings() {
    let h = Harness::enabled().await;
    let patch = IndexMap::from([("concurrency".to_owned(), Some(json!(2)))]);
    h.service.update_plugin_settings(ID, patch).await.unwrap();
    refused(h.service.remove_downloads(ID).await, PluginsErrorCode::PluginEnabled);

    h.turn(false).await;
    let removed = h.service.remove_downloads(ID).await.unwrap();
    h.settle().await;
    assert_eq!(removed.current, None);
    assert!(fs::stat(&h.runtime_dir).await.is_err());
    assert_eq!(h.on_disk().await["settings"], json!({ "concurrency": 2 }));
    assert_eq!(h.active(), None);
    assert_eq!(h.runtimes.borrow().last(), Some(&None));
}

/// a runtime whose files vanished is repaired by the next check; the port drops it meanwhile
#[rt::test]
async fn a_vanished_runtime_is_repaired() {
    let h = Harness::enabled().await;
    rm(&h.in_version(MYKG_PINNED_VERSION, &["venv", "bin", "mykg"])).await;
    h.service.box_tooling_changed(); // any plugins.changed makes the port look again
    h.settle().await;
    assert_eq!(h.active(), None);

    h.check().await;
    let plugin = h.info().await;
    assert_eq!(version(&plugin.current), Some(MYKG_PINNED_VERSION));
    assert_eq!(plugin.previous, None, "a repair is no update");
    assert_eq!(h.active_version().as_deref(), Some(MYKG_PINNED_VERSION));
}

/// the hourly timer runs for Knowledge Graph alone, and only while it is on
#[rt::test]
async fn the_hourly_timer_runs_for_knowledge_graph_alone() {
    let h = Harness::enabled().await;
    let lookups = || h.host.calls.borrow().json.iter().filter(|url| url.ends_with("/mykg/json")).count();
    let before = lookups();
    h.hour().await;
    assert_eq!(lookups(), before + 1);

    h.turn(false).await;
    h.hour().await;
    assert_eq!(lookups(), before + 1);
    assert_eq!(h.ts_rust_calls(), 0);
}

/// an unsupported host: no turning on, no checks
#[rt::test]
async fn an_unsupported_host_refuses() {
    let h = harness_on("freebsd").await;
    assert_eq!(h.info().await.platform, PluginPlatformSupport::Unsupported);
    let on = SetPluginEnabledRequest { enabled: Some(true), engine: None };
    refused(h.service.update(ID, on).await, PluginsErrorCode::PluginUnsupported);
    refused(h.service.check_now(ID).await, PluginsErrorCode::PluginUnsupported);
    h.turn(false).await;
    assert!(h.host.calls.borrow().json.is_empty());
}
