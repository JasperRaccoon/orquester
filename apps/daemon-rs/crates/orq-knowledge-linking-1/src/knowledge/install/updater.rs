//! Port of apps/daemon/src/knowledge/install/updater.ts
//!
//! "Knowledge Graph" as a [`PluginUpdater`] of `PluginsService`: one target (the myKG runtime), its versions in the record's own fields. The first
//! install is the pinned, tested myKG (from its hashed lock); after that, latest = the newest patch of the pinned myKG minor line on PyPI. Supported
//! where uv ships a standalone build and the pinned lock has wheels (Linux x64/arm64 glibc and musl, macOS arm64). A release that failed to install
//! is not retried by the hourly check while a working one is in place (each try is a large download); a manual check is. A current version holding
//! another embedding model than the pinned one (installed before the model changed) is repaired by the next check with a download of the model
//! alone; when that repair fails, the hourly check leaves it to the next start, turning on, or a manual check.
use super::installer::KnowledgeInstallerDeps;
use super::pins::{EmbeddingModelSpec, TiktokenEncodingSpec, UvBuild};
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::HostLibc;
use orq_agent_host_checkpoints_1::plugins::updater::PluginUpdater;
use rt::Env;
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
    todo!()
}
