//! Port of apps/daemon/src/boxes/service/registry.ts
//!
//! [`BoxRegistry`] (boxes/contracts) over the box records: which box a host path lives in, and the summaries every other module and
//! route shows. Lookups are in memory and synchronous enough for hot paths (file routes call `locate` per request).
use super::store::BoxStore;
use super::summary::{BoxLendRuntimeLookup, BoxSummaryOptions, to_box_summary};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::BoxSummary;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxHub, BoxProviderRegistry, BoxRegistry, ProjectLocation};
use orq_config_3::config_pkg::StoredBox;
use rt::Result;
use rt::events::Subscription;
use std::cell::RefCell;
use std::rc::Rc;

/// Set on a record when its project was deleted: the record stays (month totals) but no longer owns the path. A key of
/// `StoredBox::extra`.
pub const PROJECT_DELETED_FIELD: &str = "projectDeletedAt";

/// Whether the record's project was deleted.
pub fn project_deleted(record: &StoredBox) -> bool {
    record.extra.get(PROJECT_DELETED_FIELD).is_some_and(|at| at.is_string())
}

/// The [`BoxRegistry`] over a [`BoxStore`].
pub struct StoreBoxRegistry {
    store: Rc<BoxStore>,
    hub: Rc<dyn BoxHub>,
    providers: BoxProviderRegistry,
    now: Rc<dyn Fn() -> i64>,
    /// Project path → its box record, rebuilt after a record change: `locate` runs on hot paths. Shared with the store's listener.
    project_index: Rc<RefCell<Option<Rc<IndexMap<String, Rc<StoredBox>>>>>>,
    lend_runtime: RefCell<Option<BoxLendRuntimeLookup>>,
}

impl StoreBoxRegistry {
    /// Follows `store`'s changes from now on.
    pub fn new(store: Rc<BoxStore>, hub: Rc<dyn BoxHub>, providers: BoxProviderRegistry, now: Rc<dyn Fn() -> i64>) -> Rc<Self> {
        let project_index: Rc<RefCell<Option<_>>> = Rc::default();
        let changed = project_index.clone();
        store.events.on(move |_| {
            changed.replace(None);
        });
        Rc::new(Self { store, hub, providers, now, project_index, lend_runtime: RefCell::default() })
    }

    /// Who knows the state of each lend (`boxes/lends`); summaries list no lends before it is set.
    pub fn set_lend_runtime(&self, lookup: BoxLendRuntimeLookup) {
        self.lend_runtime.replace(Some(lookup));
    }

    /// The summary of a record; `None` when it names a kind, provider or state this build does not know.
    pub fn summarize(&self, record: &StoredBox) -> Option<BoxSummary> {
        let lend_runtime = self.lend_runtime.borrow().clone();
        let connected = self.hub.get(&record.id).is_some_and(|connection| connection.connected());
        to_box_summary(record, &BoxSummaryOptions { providers: self.providers.clone(), connected, now: (self.now)(), lend_runtime })
    }

    /// Every record this build can show, newest first.
    pub fn summaries(&self) -> Vec<BoxSummary> {
        todo!()
    }

    /// The project box record for exactly `path` (or one that contains it), deleted projects excluded.
    pub fn project_record(&self, path: &str) -> Option<Rc<StoredBox>> {
        todo!()
    }
}

#[async_trait(?Send)]
impl BoxRegistry for StoreBoxRegistry {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        self.store.list()
    }
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        self.store.get(box_id)
    }
    fn summary(&self, box_id: &str) -> Option<BoxSummary> {
        self.store.get(box_id).and_then(|record| self.summarize(&record))
    }
    fn locate(&self, path: &str) -> ProjectLocation {
        match self.project_record(path) {
            None => ProjectLocation::Host,
            Some(record) => ProjectLocation::Box { box_id: record.id.clone(), connection: self.hub.get(&record.id), record },
        }
    }
    async fn require_connected(&self, path: &str) -> Result<Option<Rc<dyn BoxConnection>>> {
        todo!()
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.store.events.on(move |box_id| {
            if let Some(box_id) = box_id {
                listener(box_id);
            }
        })
    }
}
