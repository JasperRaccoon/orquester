//! Port of apps/daemon/src/knowledge/install/runtime.ts
//!
//! [`KnowledgeRuntimePort`] over `PluginsService`: the active runtime is the Knowledge Graph plugin's `current` version from plugins.json, once its
//! files are confirmed in place (the manifest the installer writes after the smoke test, the mykg entry point, the venv's python), with
//! `embedding_model_ready` saying whether the pinned model's files are there too (a runtime installed with an older model links but searches on
//! text). It follows every `plugins.changed` (installs, rollbacks, removals) and tells its listeners when the active runtime changes. Whether the
//! plugin is on is not its business (see `KnowledgeSettingsPort::enabled`).
use super::pins::EmbeddingModelSpec;
use crate::knowledge::ports::{KnowledgeRuntime, KnowledgeRuntimePort};
use async_trait::async_trait;
use orq_api_5::api_pkg::{PluginId, PluginInfo, PluginsResponse};
use rt::Result;
use rt::console::Logger;
use rt::events::Subscription;
use std::cell::RefCell;
use std::rc::Rc;

/// What the tracker needs of the plugins service: its state and its `"changed"` events. `PluginsService` implements it.
#[async_trait(?Send)]
pub trait KnowledgeRuntimePlugins {
    async fn get(&self, id: PluginId) -> Result<PluginInfo>;
    /// `events.on("changed", listener)`.
    fn on_changed(&self, listener: Rc<dyn Fn(&PluginsResponse)>) -> Subscription;
}

/// Options of [`KnowledgeRuntimeTracker::new`].
#[derive(Clone)]
pub struct KnowledgeRuntimeTrackerOptions {
    /// The appdir base (the runtime dir comes from `knowledge_runtime_dir`).
    pub base_dir: String,
    pub plugins: Rc<dyn KnowledgeRuntimePlugins>,
    /// The embedding model the runtime must hold (the pinned one by default; tests pass a fixture).
    pub model: Option<EmbeddingModelSpec>,
    /// `console` when `None`; only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// Follows the installed runtime.
pub struct KnowledgeRuntimeTracker {
    options: KnowledgeRuntimeTrackerOptions,
    active: RefCell<Option<KnowledgeRuntime>>,
}
impl KnowledgeRuntimeTracker {
    pub fn new(options: KnowledgeRuntimeTrackerOptions) -> Rc<Self> {
        todo!()
    }
    /// Follow the plugins service and settle the first state (call after `PluginsService::start`). A state that cannot be read is logged: no
    /// runtime for now.
    pub async fn start(self: &Rc<Self>) {
        todo!()
    }
    /// Stops following.
    pub fn stop(&self) {
        todo!()
    }
}
impl KnowledgeRuntimePort for KnowledgeRuntimeTracker {
    fn current(&self) -> Option<KnowledgeRuntime> {
        self.active.borrow().clone()
    }
    fn on_change(&self, listener: Rc<dyn Fn(Option<&KnowledgeRuntime>)>) -> Subscription {
        todo!()
    }
}
