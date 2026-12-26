//! Port of apps/daemon/src/knowledge/test-fakes.ts
//!
//! Test doubles for the knowledge service: the plugin record it follows and the runtime it reads.
use super::service::KnowledgeEmbedderSourceFactory;
use super::settings::KnowledgeSettingsPlugins;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{PluginId, PluginInfo, PluginsResponse};
use orq_knowledge_linking_1::knowledge::install::runtime::KnowledgeRuntimePlugins;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRuntime, KnowledgeRuntimePort};
use orq_knowledge_search_3::knowledge::search::test_fakes::FakeEmbedder;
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
        todo!()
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
    async fn update_plugin_settings(&self, id: PluginId, patch: IndexMap<String, Option<Value>>) -> Result<Value> {
        let _ = (id, patch);
        todo!()
    }
    fn on_changed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |_| listener())
    }
}
#[async_trait(?Send)]
impl KnowledgeRuntimePlugins for FakeKnowledgePlugins {
    async fn get(&self, id: PluginId) -> Result<PluginInfo> {
        let _ = id;
        todo!()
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
        todo!()
    }
}

/// An embedder factory over fake embedders, following the runtime it is given the way the ONNX source does: an embedder while the runtime reads as installed (one
/// made per opening), none (the model released) while it reads as none (the service's gated runtime: the plugin is off).
pub fn fake_embedders() -> Rc<FakeEmbedders> {
    Rc::default()
}
