//! Port of apps/daemon/src/knowledge/test-fakes.ts
//!
//! Test doubles for the knowledge service: the plugin record it follows and the runtime it reads.
use super::service::KnowledgeEmbedderSourceFactory;
use super::settings::KnowledgeSettingsPlugins;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{PluginId, PluginInfo, PluginJobState, PluginPlatformSupport, PluginScope, PluginSource, PluginsResponse};
use orq_knowledge_linking_1::knowledge::install::runtime::KnowledgeRuntimePlugins;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRuntime, KnowledgeRuntimePort};
use orq_knowledge_search_3::knowledge::search::test_fakes::{FakeEmbedder, FakeEmbedderOptions, FakeEmbedderSource};
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedder, KnowledgeEmbedderSource};
use rt::Result;
use rt::events::{Emitter, Subscription};
use rt::json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The slice of `PluginsService` the service uses, with a switch the test flips ([`set`](Self::set)).
#[derive(Default)]
pub struct FakeKnowledgePlugins {
    /// `"changed"`, with the plugin's switch and no installed version.
    pub events: Emitter<PluginsResponse>,
    pub settings: RefCell<Map<String, Value>>,
    pub enabled: Cell<bool>,
}
impl FakeKnowledgePlugins {
    /// TS's `enabled` defaults to false.
    pub fn new(enabled: bool) -> Rc<Self> {
        Rc::new(Self { enabled: Cell::new(enabled), ..Self::default() })
    }
    /// Turn the plugin on or off, as `PUT /api/plugins/knowledge-graph` would.
    pub fn set(&self, enabled: bool) {
        self.enabled.set(enabled);
        self.emit();
    }
    fn emit(&self) {
        self.events.emit(&PluginsResponse { plugins: vec![self.info()] });
    }
    /// The plugin as the plugins service lists it: only its id, its switch and its (absent) version are read.
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: PluginId::KnowledgeGraph,
            name: String::new(),
            description: String::new(),
            source: PluginSource::default(),
            provider: String::new(),
            scope: PluginScope::Global,
            updates: true,
            platform: PluginPlatformSupport::Supported,
            enabled: self.enabled.get(),
            enabled_workspaces: Vec::new(),
            current: None,
            previous: None,
            skipped_version: None,
            last_check_at: None,
            last_error: None,
            job: PluginJobState::Idle,
            engine: None,
            engines: None,
            boxes: None,
        }
    }
}
#[async_trait(?Send)]
impl KnowledgeSettingsPlugins for FakeKnowledgePlugins {
    fn is_enabled(&self, _id: PluginId) -> bool {
        self.enabled.get()
    }
    fn plugin_settings(&self, _id: PluginId) -> Option<Value> {
        Some(Value::Object(self.settings.borrow().clone()))
    }
    /// A key set to `None` is removed.
    async fn update_plugin_settings(&self, _id: PluginId, patch: IndexMap<String, Option<Value>>) -> Result<Value> {
        {
            let mut settings = self.settings.borrow_mut();
            for (key, value) in patch {
                match value {
                    Some(value) => settings.insert(key, value),
                    None => settings.shift_remove(&key),
                };
            }
        }
        self.emit();
        Ok(Value::Object(self.settings.borrow().clone()))
    }
    fn on_changed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |_| listener())
    }
}
#[async_trait(?Send)]
impl KnowledgeRuntimePlugins for FakeKnowledgePlugins {
    async fn get(&self, _id: PluginId) -> Result<PluginInfo> {
        Ok(self.info())
    }
    fn on_changed(&self, listener: Rc<dyn Fn(&PluginsResponse)>) -> Subscription {
        self.events.on(move |response| listener(response))
    }
}

/// A runtime port whose runtime the test sets.
#[derive(Default)]
pub struct FakeRuntime {
    runtime: RefCell<Option<KnowledgeRuntime>>,
    changed: Emitter<Option<KnowledgeRuntime>>,
}
impl FakeRuntime {
    /// No runtime yet.
    pub fn new() -> Rc<Self> {
        Rc::default()
    }
    /// The runtime from now on; listeners are told.
    pub fn set(&self, runtime: Option<KnowledgeRuntime>) {
        self.runtime.replace(runtime.clone());
        self.changed.emit(&runtime);
    }
}
impl KnowledgeRuntimePort for FakeRuntime {
    fn current(&self) -> Option<KnowledgeRuntime> {
        self.runtime.borrow().clone()
    }
    fn on_change(&self, listener: Rc<dyn Fn(Option<&KnowledgeRuntime>)>) -> Subscription {
        self.changed.on(move |runtime| listener(runtime.as_ref()))
    }
}

/// What [`fake_embedders`] answers.
#[derive(Default)]
pub struct FakeEmbedders {
    /// Every embedder made, one per opening.
    pub made: RefCell<Vec<Rc<FakeEmbedder>>>,
    /// How often a source's runtime was read as gone.
    pub released: Cell<i64>,
    pub disposed: Cell<i64>,
}
impl FakeEmbedders {
    /// `KnowledgeServiceOptions::embedders`, counting into `self`.
    pub fn factory(self: &Rc<Self>) -> KnowledgeEmbedderSourceFactory {
        let state = self.clone();
        Rc::new(move |runtime| {
            let embedder = FakeEmbedder::new(FakeEmbedderOptions::default());
            state.made.borrow_mut().push(embedder.clone());
            let source = FakeEmbedderSource::new(Some(embedder));
            Rc::new(GatedEmbedders { state: state.clone(), runtime, source, live: Cell::new(true) })
        })
    }
}

/// One source of [`FakeEmbedders::factory`].
struct GatedEmbedders {
    state: Rc<FakeEmbedders>,
    runtime: Rc<dyn KnowledgeRuntimePort>,
    source: Rc<FakeEmbedderSource>,
    live: Cell<bool>,
}
#[async_trait(?Send)]
impl KnowledgeEmbedderSource for GatedEmbedders {
    fn current(&self) -> Option<Rc<dyn KnowledgeEmbedder>> {
        let now = self.runtime.current().is_some();
        if self.live.replace(now) && !now {
            self.state.released.set(self.state.released.get() + 1);
        }
        if now { self.source.current() } else { None }
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.runtime.on_change(Rc::new(move |_| listener()))
    }
    async fn dispose(&self) {
        self.state.disposed.set(self.state.disposed.get() + 1);
    }
}

/// An embedder factory over fake embedders, following the runtime it is given the way the ONNX source does: an embedder while the runtime reads as installed (one
/// made per opening), none (the model released) while it reads as none (the service's gated runtime: the plugin is off).
pub fn fake_embedders() -> Rc<FakeEmbedders> {
    Rc::default()
}
