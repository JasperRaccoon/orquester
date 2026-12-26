//! Port of apps/daemon/src/agent-profile/testing.ts
//!
//! Test doubles for the agent profile service and routes: an in-memory [`ProfileAdapter`] whose every call is recorded and can be held open.
//! Used by tests only.
use super::adapters::types::{
    AdapterFuture, AdapterMutationResult, AdapterSnapshot, KeepBothRequest, KeepBothTaken, PluginSourceLocation, PortableItem, ProfileAdapter,
};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AgentProfileAgentId, ProfileConflictPolicy, ProfileInstructionsResponse, ProfileItem, ProfileItemDetail, ProfileItemDraft, ProfileItemKind,
    ProfileItemSource, ProfileItemSourceType,
};
use rt::{Deferred, LocalBoxFuture, Promise};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// An editable user item. TS's `patch` argument is a struct update: `ProfileItem { id, ..fake_item(kind, name) }`.
pub fn fake_item(kind: ProfileItemKind, name: &str) -> ProfileItem {
    ProfileItem {
        id: format!("{kind}:{name}"),
        kind,
        name: name.to_owned(),
        enabled: true,
        toggleable: true,
        editable: true,
        deletable: true,
        locked: false,
        source: ProfileItemSource { r#type: ProfileItemSourceType::User, label: "User".to_owned(), ..Default::default() },
        revision: format!("rev-{name}"),
        ..Default::default()
    }
}

#[derive(Clone, Debug, Default)]
pub struct FakeProfileAdapterOptions {
    /// Default: `/fake/<agent>/config`.
    pub paths: Option<Vec<String>>,
}

/// What a TS test's `class Adapter extends FakeProfileAdapter` overrides or adds. A `None` method is the fake's own (or undefined).
#[derive(Clone, Default)]
pub struct FakeAdapterOverrides {
    /// Called with the id instead of the fake's `export_item`; `None` is `super.exportItem(id)`.
    pub export_item: Option<Rc<dyn Fn(&str) -> Option<LocalBoxFuture<'static, rt::Result<PortableItem>>>>>,
    pub plugin_source: Option<Rc<dyn Fn(String, String) -> LocalBoxFuture<'static, rt::Result<PluginSourceLocation>>>>,
    pub keep_both_names: Option<Rc<dyn Fn(Vec<KeepBothRequest>, Option<KeepBothTaken>) -> LocalBoxFuture<'static, rt::Result<Vec<String>>>>>,
}

/// An adapter over an in-memory item list. `calls` records every call by its TS name (`"setEnabled"`, …), which is also what `hold` and
/// `fail_next` take: `hold(method)` makes the next call of that method wait until released; `fail_next(method, error)` makes it fail.
pub struct FakeProfileAdapter {
    pub agent: AgentProfileAgentId,
    pub items: RefCell<Vec<ProfileItem>>,
    pub instructions_text: RefCell<String>,
    pub calls: RefCell<Vec<String>>,
    pub closed: Cell<i64>,
    pub paths: RefCell<Vec<String>>,
    /// Portable items handed to `import_item`, in order.
    pub imported: RefCell<Vec<PortableItem>>,
    /// The temp skill dirs `export_item` created.
    pub exported_dirs: RefCell<Vec<String>>,
    pub overrides: RefCell<FakeAdapterOverrides>,
    holds: RefCell<IndexMap<String, VecDeque<Deferred<()>>>>,
    failures: RefCell<IndexMap<String, rt::Error>>,
    snapshot_waiters: RefCell<Vec<Deferred<()>>>,
}
impl FakeProfileAdapter {
    /// `new FakeProfileAdapter(agent)`.
    pub fn new(agent: AgentProfileAgentId) -> Rc<Self> {
        Self::with_options(agent, FakeProfileAdapterOptions::default())
    }

    /// `new FakeProfileAdapter(agent, options)`.
    pub fn with_options(agent: AgentProfileAgentId, options: FakeProfileAdapterOptions) -> Rc<Self> {
        Rc::new(Self {
            agent,
            items: RefCell::default(),
            instructions_text: RefCell::default(),
            calls: RefCell::default(),
            closed: Cell::new(0),
            paths: RefCell::new(options.paths.unwrap_or_else(|| vec![format!("/fake/{agent}/config")])),
            imported: RefCell::default(),
            exported_dirs: RefCell::default(),
            overrides: RefCell::default(),
            holds: RefCell::default(),
            failures: RefCell::default(),
            snapshot_waiters: RefCell::default(),
        })
    }

    /// The next call of `method` blocks until the returned deferred resolves.
    pub fn hold(&self, method: &str) -> Deferred<()> {
        todo!()
    }

    /// The next call of `method` fails with `error`.
    pub fn fail_next(&self, method: &str, error: impl Into<rt::Error>) {
        todo!()
    }

    /// Resolves after the next `snapshot()` call has produced its result.
    pub fn next_snapshot(&self) -> Promise<()> {
        todo!()
    }
}
#[async_trait(?Send)]
impl ProfileAdapter for FakeProfileAdapter {
    fn agent(&self) -> AgentProfileAgentId {
        self.agent
    }
    async fn snapshot(&self) -> rt::Result<AdapterSnapshot> {
        todo!()
    }
    async fn read_item(&self, id: &str) -> rt::Result<ProfileItemDetail> {
        todo!()
    }
    async fn create(&self, draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        todo!()
    }
    async fn update(&self, id: &str, revision: &str, draft: ProfileItemDraft) -> rt::Result<AdapterMutationResult> {
        todo!()
    }
    async fn set_enabled(&self, id: &str, revision: &str, enabled: bool) -> rt::Result<AdapterMutationResult> {
        todo!()
    }
    async fn remove(&self, id: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        todo!()
    }
    async fn read_instructions(&self) -> rt::Result<ProfileInstructionsResponse> {
        todo!()
    }
    async fn write_instructions(&self, text: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        todo!()
    }
    fn plugin_source<'a>(&'a self, marketplace: &'a str, plugin: &'a str) -> Option<AdapterFuture<'a, PluginSourceLocation>> {
        todo!()
    }
    fn keep_both_names<'a>(
        &'a self,
        requests: &'a [KeepBothRequest],
        also_taken: Option<&'a KeepBothTaken>,
    ) -> Option<AdapterFuture<'a, Vec<String>>> {
        todo!()
    }
    async fn export_item(&self, id: &str) -> rt::Result<PortableItem> {
        todo!()
    }
    async fn import_item(&self, item: PortableItem, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        todo!()
    }
    fn watch_paths(&self) -> Vec<String> {
        self.paths.borrow().clone()
    }
    async fn close(&self) -> rt::Result<()> {
        self.closed.set(self.closed.get() + 1);
        Ok(())
    }
}
