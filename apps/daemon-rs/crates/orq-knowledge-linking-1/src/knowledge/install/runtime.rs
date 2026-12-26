//! Port of apps/daemon/src/knowledge/install/runtime.ts
//!
//! [`KnowledgeRuntimePort`] over `PluginsService`: the active runtime is the Knowledge Graph plugin's `current` version from plugins.json, once its
//! files are confirmed in place (the manifest the installer writes after the smoke test, the mykg entry point, the venv's python), with
//! `embedding_model_ready` saying whether the pinned model's files are there too (a runtime installed with an older model links but searches on
//! text). It follows every `plugins.changed` (installs, rollbacks, removals) and tells its listeners when the active runtime changes. Whether the
//! plugin is on is not its business (see `KnowledgeSettingsPort::enabled`).
use super::installer::{KnowledgeReadyOptions, knowledge_model_ready, knowledge_mykg_ready, knowledge_runtime_of};
use super::pins::{EMBEDDING_MODEL, EmbeddingModelSpec};
use crate::knowledge::ports::{KnowledgeRuntime, KnowledgeRuntimePort};
use async_trait::async_trait;
use orq_api_5::api_pkg::{PluginId, PluginInfo, PluginsResponse};
use orq_config_3::config_pkg::knowledge_runtime_dir;
use rt::console::{Logger, console};
use rt::events::{Emitter, Subscription};
use rt::{Promise, Result};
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
    runtime_dir: String,
    plugins: Rc<dyn KnowledgeRuntimePlugins>,
    model: Option<EmbeddingModelSpec>,
    logger: Rc<dyn Logger>,
    changed: Emitter<Option<KnowledgeRuntime>>,
    active: RefCell<Option<KnowledgeRuntime>>,
    queue: RefCell<Promise<()>>,
    /// The `"changed"` listener, while following.
    following: RefCell<Option<Subscription>>,
}
impl KnowledgeRuntimeTracker {
    pub fn new(options: KnowledgeRuntimeTrackerOptions) -> Rc<Self> {
        Rc::new(Self {
            runtime_dir: knowledge_runtime_dir(&options.base_dir),
            plugins: options.plugins,
            model: options.model,
            logger: options.logger.unwrap_or_else(console),
            changed: Emitter::new(),
            active: RefCell::default(),
            queue: RefCell::new(Promise::resolved(())),
            following: RefCell::default(),
        })
    }
    /// Follow the plugins service and settle the first state (call after `PluginsService::start`). A state that cannot be read is logged, and
    /// leaves no runtime until the service next tells of a change.
    pub async fn start(self: &Rc<Self>) {
        if self.following.borrow().is_none() {
            let tracker = Rc::downgrade(self);
            let on_plugins = move |response: &PluginsResponse| {
                let Some(tracker) = tracker.upgrade() else { return };
                if let Some(info) = response.plugins.iter().find(|plugin| plugin.id == PluginId::KnowledgeGraph) {
                    tracker.refresh(version_of(info)).detach();
                }
            };
            let subscription = self.plugins.on_changed(Rc::new(on_plugins));
            self.following.replace(Some(subscription));
        }
        let version = match self.plugins.get(PluginId::KnowledgeGraph).await {
            Ok(info) => version_of(&info),
            Err(error) => {
                self.logger.warn(&format!("knowledge: could not read the plugin state; no runtime for now {error:?}"));
                None
            }
        };
        self.refresh(version).await;
    }
    /// Stops following.
    pub fn stop(&self) {
        if let Some(subscription) = self.following.take() {
            subscription.off();
        }
    }
    /// Re-check `version` (the record's current, or none) and publish when the active runtime changed. Serialized.
    fn refresh(self: &Rc<Self>, version: Option<String>) -> Promise<()> {
        let tracker = self.clone();
        let before = self.queue.borrow().clone();
        let run = rt::spawn(async move {
            // Never inside the caller, as a promise's `then`.
            rt::promise::after_microtasks(1).await;
            before.await;
            tracker.settle(version).await;
        });
        self.queue.replace(run.clone());
        run
    }
    async fn settle(&self, version: Option<String>) {
        let dir = &self.runtime_dir;
        let next = match version {
            // myKG alone makes a runtime (linking runs); without the model's files search runs on text until an update check brings them.
            Some(version) if knowledge_mykg_ready(dir, &version, &KnowledgeReadyOptions::default()).await => {
                let model = self.model.as_ref().unwrap_or(&EMBEDDING_MODEL);
                let model_ready = knowledge_model_ready(dir, &version, Some(model)).await;
                Some(knowledge_runtime_of(dir, &version, Some(model), model_ready))
            }
            _ => None,
        };
        if *self.active.borrow() == next {
            return;
        }
        self.active.replace(next.clone());
        self.changed.emit(&next);
    }
}
impl KnowledgeRuntimePort for KnowledgeRuntimeTracker {
    fn current(&self) -> Option<KnowledgeRuntime> {
        self.active.borrow().clone()
    }
    fn on_change(&self, listener: Rc<dyn Fn(Option<&KnowledgeRuntime>)>) -> Subscription {
        self.changed.on(move |runtime| listener(runtime.as_ref()))
    }
}

/// `info.current?.version ?? null`.
fn version_of(info: &PluginInfo) -> Option<String> {
    info.current.as_ref().map(|current| current.version.clone())
}
