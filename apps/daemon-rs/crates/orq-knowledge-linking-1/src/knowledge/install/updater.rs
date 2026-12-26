//! Port of apps/daemon/src/knowledge/install/updater.ts
//!
//! "Knowledge Graph" as a [`PluginUpdater`] of `PluginsService`: one target (the myKG runtime), its versions in the record's own fields. The first
//! install is the pinned, tested myKG (from its hashed lock); after that, latest = the newest patch of the pinned myKG minor line on PyPI. Supported
//! where uv ships a standalone build and the pinned lock has wheels (Linux x64/arm64 glibc and musl, macOS arm64). A release that failed to install
//! is not retried by the hourly check while a working one is in place (each try is a large download); a manual check is. A current version holding
//! another embedding model than the pinned one (installed before the model changed) is repaired by the next check with a download of the model
//! alone; when that repair fails, the hourly check leaves it to the next start, turning on, or a manual check.
use super::installer::{
    InstallKnowledgeModelOptions, InstallKnowledgeRuntimeOptions, KnowledgeInstallError, KnowledgeInstallStep, KnowledgeInstallerDeps,
    KnowledgeReadyOptions, MykgRelease, clear_knowledge_staging, default_knowledge_installer_deps, install_knowledge_model, install_knowledge_runtime,
    knowledge_model_repairable, knowledge_mykg_ready, knowledge_runtime_ready, prune_knowledge_versions, remove_knowledge_runtime, resolve_mykg_release,
};
use super::overlay::overlay_digest;
use super::pins::{EMBEDDING_MODEL, EmbeddingModelSpec, MYKG_LINE, MYKG_PINNED_VERSION, TIKTOKEN_ENCODINGS, TiktokenEncodingSpec, UvBuild, uv_build_for};
use async_trait::async_trait;
use orq_agent_host_checkpoints_1::plugins::errors::{PluginsError, PluginsErrorCode};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::HostLibc;
use orq_agent_host_checkpoints_1::plugins::updater::{
    PluginEngineVersionsMut, PluginInfoView, PluginRelease, PluginUpdateTarget, PluginUpdater, own_plugin_versions,
};
use orq_api_5::api_pkg::PluginId;
use orq_config_3::config_pkg::{PluginEngineVersions, PluginInstalledVersion, PluginLastError, PluginState, knowledge_runtime_dir};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::{Env, Error, Promise, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// Options of [`create_knowledge_graph_updater`].
#[derive(Clone)]
pub struct KnowledgeGraphUpdaterOptions {
    pub base_dir: String,
    /// Node's names.
    pub platform: String,
    pub arch: String,
    pub libc: HostLibc,
    /// The daemon's env: only PATH and proxy/TLS settings reach the install's children.
    pub env: Env,
    /// Network, process runner and clock; the real ones by default.
    pub deps: Option<KnowledgeInstallerDeps>,
    /// The uv build: the host's shipped pin when `None`; `Some(None)` is a host without one.
    pub uv: Option<Option<UvBuild>>,
    /// The shipped pins by default.
    pub model: Option<EmbeddingModelSpec>,
    pub encodings: Option<Vec<TiktokenEncodingSpec>>,
}
impl KnowledgeGraphUpdaterOptions {
    /// The daemon's own: the real deps and the shipped pins.
    pub fn new(base_dir: impl Into<String>, platform: impl Into<String>, arch: impl Into<String>, libc: HostLibc, env: Env) -> Self {
        Self {
            base_dir: base_dir.into(),
            platform: platform.into(),
            arch: arch.into(),
            libc,
            env,
            deps: None,
            uv: None,
            model: None,
            encodings: None,
        }
    }
}

/// The updater of the Knowledge Graph runtime.
pub fn create_knowledge_graph_updater(options: KnowledgeGraphUpdaterOptions) -> Rc<dyn PluginUpdater> {
    let uv = options.uv.unwrap_or_else(|| uv_build_for(&options.platform, &options.arch, options.libc));
    Rc::new(KnowledgeGraphUpdater(Rc::new(MykgTarget {
        runtime_dir: knowledge_runtime_dir(&options.base_dir),
        host: format!("{}/{}", options.platform, options.arch),
        env: options.env,
        deps: options.deps.unwrap_or_else(default_knowledge_installer_deps),
        uv,
        model: options.model.unwrap_or_else(|| EMBEDDING_MODEL.clone()),
        encodings: options.encodings.unwrap_or_else(|| TIKTOKEN_ENCODINGS.to_vec()),
        digest: RefCell::default(),
    })))
}

/// The one target: the myKG runtime.
struct MykgTarget {
    runtime_dir: String,
    /// `<platform>/<arch>`.
    host: String,
    env: Env,
    deps: KnowledgeInstallerDeps,
    uv: Option<UvBuild>,
    model: EmbeddingModelSpec,
    encodings: Vec<TiktokenEncodingSpec>,
    /// The shipped overlay does not change while the daemon runs; read once.
    digest: RefCell<Option<Promise<Result<String>>>>,
}
impl MykgTarget {
    async fn current_digest(&self) -> Result<String> {
        let read = self.digest.borrow_mut().get_or_insert_with(|| rt::spawn(overlay_digest(MYKG_LINE, None))).clone();
        let digest = read.clone().await;
        if digest.is_err() {
            self.digest.borrow_mut().take_if(|kept| kept.ptr_eq(&read));
        }
        digest
    }
    /// What an install of this Orquester leaves in place.
    async fn ready_options(&self) -> Result<KnowledgeReadyOptions> {
        Ok(KnowledgeReadyOptions {
            overlay_digest_now: Some(self.current_digest().await?),
            model: Some(self.model.clone()),
            encodings: Some(self.encodings.clone()),
        })
    }
}
#[async_trait(?Send)]
impl PluginUpdateTarget for MykgTarget {
    fn name(&self) -> &str {
        "myKG"
    }
    fn available(&self) -> bool {
        self.uv.is_some()
    }
    /// Turning it on installs the version Orquester tested; later checks offer newer patches.
    fn first_install(&self) -> Option<&str> {
        Some(MYKG_PINNED_VERSION)
    }
    fn versions(&self, state: &PluginState) -> PluginEngineVersions {
        own_plugin_versions(state)
    }
    fn versions_in<'a>(&self, state: &'a mut PluginState) -> PluginEngineVersionsMut<'a> {
        state.into()
    }
    /// An install whose overlay is not the shipped one (an Orquester update changed the prompts), that lacks a tiktoken encoding, or that holds
    /// another embedding model (one installed before the model changed) counts as missing: the next check repairs it.
    async fn has_files(&self, version: &str) -> Result<bool> {
        Ok(knowledge_runtime_ready(&self.runtime_dir, version, &self.ready_options().await?).await)
    }
    /// With an older overlay or model it still runs (as `KnowledgeRuntimeTracker` serves it, search on text until it has the model): a rollback
    /// target.
    async fn has_installed(&self, version: &str) -> Result<bool> {
        Ok(knowledge_mykg_ready(&self.runtime_dir, version, &KnowledgeReadyOptions::default()).await)
    }
    async fn resolve(&self, signal: AbortSignal, pinned: Option<&str>) -> Result<Rc<dyn PluginRelease>> {
        Ok(Rc::new(resolve_mykg_release(&self.deps.fetch_json, signal, pinned).await?))
    }
    async fn install(&self, release: Rc<dyn PluginRelease>, signal: AbortSignal) -> Result<PluginInstalledVersion> {
        let release = release.downcast_ref::<MykgRelease>().ok_or_else(|| Error::type_error("not a myKG release"))?;
        // The same version from the same wheel lacking only the model: download just the model (~113 MiB) into it rather than rebuilding the venv
        // (retrieval spec P0.2).
        if knowledge_model_repairable(&self.runtime_dir, release, &self.ready_options().await?).await {
            let options = InstallKnowledgeModelOptions { signal, model: Some(self.model.clone()) };
            return install_knowledge_model(&self.runtime_dir, release, &self.deps, options).await;
        }
        let Some(uv) = self.uv.clone() else {
            return Err(KnowledgeInstallError::new(KnowledgeInstallStep::Download, format!("uv has no build for {}", self.host)).into());
        };
        let options = InstallKnowledgeRuntimeOptions {
            uv,
            env: self.env.clone(),
            signal,
            model: Some(self.model.clone()),
            encodings: Some(self.encodings.clone()),
            ..Default::default()
        };
        install_knowledge_runtime(&self.runtime_dir, release, &self.deps, options).await
    }
    async fn prune(&self, keep: &[String]) -> Result<()> {
        prune_knowledge_versions(&self.runtime_dir, keep).await
    }
}

struct KnowledgeGraphUpdater(Rc<MykgTarget>);
#[async_trait(?Send)]
impl PluginUpdater for KnowledgeGraphUpdater {
    fn id(&self) -> PluginId {
        PluginId::KnowledgeGraph
    }
    fn check_failed_message(&self) -> &str {
        "Knowledge Graph runtime update check failed"
    }
    fn skip_failed_on_schedule(&self) -> bool {
        true
    }
    fn supported(&self) -> bool {
        self.0.uv.is_some()
    }
    fn unsupported(&self) -> PluginsError {
        PluginsError::new(409, PluginsErrorCode::PluginUnsupported, format!("The Knowledge Graph runtime has no build for {}.", self.0.host))
    }
    fn target(&self, _state: &PluginState) -> Rc<dyn PluginUpdateTarget> {
        self.0.clone()
    }
    async fn clear_staging(&self) -> Result<()> {
        clear_knowledge_staging(&self.0.runtime_dir).await
    }
    fn clear_records(&self, state: &mut PluginState) {
        state.current = None;
        state.previous = None;
        state.skipped_version = None;
    }
    async fn remove_files(&self) -> Result<()> {
        remove_knowledge_runtime(&self.0.runtime_dir).await
    }
    fn error_record(&self, error: &Error, at: &str, version: Option<&str>) -> PluginLastError {
        let step = error.downcast_ref::<KnowledgeInstallError>().map_or("check", |error| error.step.as_str());
        let version = version.filter(|version| !version.is_empty());
        PluginLastError {
            at: at.to_owned(),
            step: step.to_owned(),
            message: error.message().to_owned(),
            extra: version.map(|version| ("version".to_owned(), version.into())).into_iter().collect(),
        }
    }
    fn view(&self, _state: &PluginState) -> PluginInfoView {
        PluginInfoView::default()
    }
    fn now(&self) -> Date {
        (self.0.deps.now)()
    }
}
