//! Port of apps/daemon/src/boxes/service/registry.ts
//!
//! [`BoxRegistry`] (boxes/contracts) over the box records: which box a host path lives in, and the summaries every other module and
//! route shows. Lookups are in memory and synchronous enough for hot paths (file routes call `locate` per request).
use super::errors::BoxError;
use super::store::BoxStore;
use super::summary::{BoxLendRuntimeLookup, BoxSummaryOptions, to_box_summary};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxErrorCode, BoxSummary};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxHub, BoxProviderRegistry, BoxRegistry, ProjectLocation};
use orq_config_3::config_pkg::StoredBox;
use rt::path::{dirname, resolve};
use rt::{Result, fs, sort, str16};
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
        let mut summaries: Vec<_> = self.store.list().iter().filter_map(|record| self.summarize(record)).collect();
        sort::sort_by(&mut summaries, |a, b| str16::compare(&b.created_at, &a.created_at));
        summaries
    }

    fn index(&self) -> Rc<IndexMap<String, Rc<StoredBox>>> {
        if let Some(index) = &*self.project_index.borrow() {
            return index.clone();
        }
        let mut index: IndexMap<String, Rc<StoredBox>> = IndexMap::new();
        for record in self.store.list() {
            let Some(project) = record.project.as_ref().and_then(Option::as_ref) else { continue };
            if record.purpose != "project" || project_deleted(&record) {
                continue;
            }
            let root = resolve(&[&project.path]);
            // Its canonical path too: a chat's principal names its project that way, and the workspaces root may be a symlink.
            // Resolved here, once per record change, so `locate` stays free of syscalls. None on this host (yet): only the path as
            // given.
            let canonical = fs::sync::realpath_native(&root).unwrap_or_else(|_| root.clone());
            let keys = if canonical == root { vec![root] } else { vec![root, canonical] };
            for key in keys {
                // The newest record wins when a stale one (an older build's) names the same path.
                if index.get(&key).is_none_or(|current| str16::compare(&record.created_at, &current.created_at).is_gt()) {
                    index.insert(key, record.clone());
                }
            }
        }
        let index = Rc::new(index);
        self.project_index.replace(Some(index.clone()));
        index
    }

    /// The project box record for exactly `path` (or one that contains it), deleted projects excluded.
    pub fn project_record(&self, path: &str) -> Option<Rc<StoredBox>> {
        let index = self.index();
        if index.is_empty() {
            return None;
        }
        // Walk up from the path: a box project is a directory, so a file under it maps to it too.
        let mut current = resolve(&[path]);
        loop {
            if let Some(record) = index.get(&current) {
                return Some(record.clone());
            }
            let parent = dirname(&current);
            if parent == current {
                return None;
            }
            current = parent;
        }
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
        let ProjectLocation::Box { record, connection, .. } = self.locate(path) else { return Ok(None) };
        let connection = connection.filter(|connection| connection.connected());
        if record.state == "ready"
            && let Some(connection) = connection
        {
            return Ok(Some(connection));
        }
        let why = match record.state.as_str() {
            "destroyed" => "This project's box was destroyed.".to_owned(),
            "provisioning" => "This project's box is still being set up.".into(),
            "unreachable" | "ready" => "This project's box is reconnecting.".into(),
            state => format!("This project's box is {state}."),
        };
        Err(BoxError::new(409, BoxErrorCode::BoxNotReady, why).into())
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.store.events.on(move |box_id| {
            if let Some(box_id) = box_id {
                listener(box_id);
            }
        })
    }
}
