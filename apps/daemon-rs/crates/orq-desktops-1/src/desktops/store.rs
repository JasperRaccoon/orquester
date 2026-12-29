//! Port of apps/daemon/src/desktops/store.ts
use indexmap::IndexMap;
use orq_config_3::config_pkg::{
    DesktopRecord, DesktopsFile, RecentLaunchRecord, create_default_desktops_file, parse_desktops_file, serialize_desktops_file,
};
use orq_root_1::tolerant_json_store::TolerantJsonStore;
use rt::Promise;
use rt::console::Logger;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What the store writes: the live records and the recent launches, read when the write RUNS.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopsSnapshot {
    pub desktops: Vec<DesktopRecord>,
    /// projectPath → launches, newest first.
    pub recent: IndexMap<String, Vec<RecentLaunchRecord>>,
}

#[derive(Clone)]
pub struct DesktopStoreOptions {
    /// `<appdir>/daemon/desktops.json`.
    pub file: String,
    /// Its `warn` and `error`; default the console.
    pub logger: Option<Rc<dyn Logger>>,
}

/// `desktops.json` ([`TolerantJsonStore`]): records and top-level keys this build cannot use are kept verbatim and written back by every write.
///
/// `loaded` is false after any read failure: the manager then never reaps a live desktop session it cannot find a record for (the sessions
/// index's rule).
pub struct DesktopStore {
    base: Rc<TolerantJsonStore>,
    /// The file as last read: what of it this build cannot use goes back into every write.
    last_read: RefCell<DesktopsFile>,
    snapshot: RefCell<Option<Rc<dyn Fn() -> DesktopsSnapshot>>>,
    loaded: Cell<bool>,
}
impl DesktopStore {
    /// A store that has read nothing yet.
    pub fn new(options: DesktopStoreOptions) -> Rc<Self> {
        Rc::new(Self {
            base: TolerantJsonStore::new(options.file, options.logger, "desktops"),
            last_read: RefCell::new(create_default_desktops_file()),
            snapshot: RefCell::default(),
            loaded: Cell::new(false),
        })
    }

    /// Why writes are refused this run, or `None`.
    pub fn read_only_reason(&self) -> Option<String> {
        self.base.read_only_reason()
    }

    /// The index was read cleanly (or did not exist).
    pub fn loaded(&self) -> bool {
        self.loaded.get()
    }

    /// Read the index; never fails. The records returned are the usable ones.
    pub async fn load(&self) -> DesktopsFile {
        self.loaded.set(false);
        self.base
            .read(
                |value| {
                    self.last_read.replace(parse_desktops_file(value)?);
                    Ok(())
                },
                || _ = self.last_read.replace(create_default_desktops_file()),
            )
            .await;
        self.loaded.set(self.read_only_reason().is_none());
        let file = self.last_read.borrow().clone();
        let rejected = file.rejected.len();
        if rejected > 0 {
            self.base.logger.warn(&format!("desktops.json: {rejected} desktop record(s) this build cannot read are kept in the file untouched."));
        }
        file
    }

    /// Ids of the records kept verbatim because this build cannot read them.
    pub fn rejected_ids(&self) -> Vec<String> {
        let file = self.last_read.borrow();
        file.rejected.iter().filter_map(|entry| entry.get("id")?.as_str()).filter(|id| !id.is_empty()).map(str::to_owned).collect()
    }

    /// The state every write serializes (set once by the manager; hold only a `Weak` of it there).
    pub fn set_snapshot(&self, snapshot: Rc<dyn Fn() -> DesktopsSnapshot>) {
        *self.snapshot.borrow_mut() = Some(snapshot);
    }

    /// Queue a write of the current snapshot. Never fails (a failure is logged); it runs even when the promise is dropped.
    pub fn persist(self: &Rc<Self>) -> Promise<()> {
        let snapshot = self.snapshot.borrow().clone();
        let Some(snapshot) = snapshot else { return self.flush() };
        let this = self.clone();
        self.base.queue_write(move || {
            let DesktopsSnapshot { desktops, recent } = snapshot();
            serialize_desktops_file(&DesktopsFile { desktops, recent, ..this.last_read.borrow().clone() })
        })
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.base.flush()
    }
}

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
