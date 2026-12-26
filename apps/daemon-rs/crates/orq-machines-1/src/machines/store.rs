//! Port of apps/daemon/src/machines/store.ts
//!
//! `machines.json` (`machines_store_path`): the owner's policy per machine, read through `parse_machines_file` and written through
//! `serialize_machines_file` (config package `machines`).
//!
//! - A missing file is an empty store.
//! - A file whose outer shape does not parse is moved aside to `<file>.corrupt-<stamp>`; a file that cannot be read at all stays where it is. Either way
//!   the store is read-only until the next start: changes are refused rather than written over the owner's data.
//! - Records this build cannot read, and unknown keys, are written back verbatim.
//! - Writes are chained and atomic (temp file + rename, 0600); each serializes the state when it runs.
use indexmap::IndexMap;
use orq_config_3::config_pkg::{MachinesFile, StoredMachine, create_default_machines_file};
use rt::console::{Logger, console};
use rt::{ErrorClass, Promise, Result};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// A change was refused because the store is read-only this run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineStoreReadOnlyError {
    pub message: String,
}
impl MachineStoreReadOnlyError {
    /// `new MachineStoreReadOnlyError(reason)`.
    pub fn new(reason: &str) -> Self {
        Self { message: format!("Machine settings can't be saved: {reason}. Fix or remove the file and restart Orquester.") }
    }
}
impl ErrorClass for MachineStoreReadOnlyError {
    // The class sets no `name` of its own.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

/// Options of [`MachinePolicyStore::new`].
#[derive(Clone)]
pub struct MachinePolicyStoreOptions {
    pub path: String,
    /// Only `error` is used (default: `console`).
    pub logger: Option<Rc<dyn Logger>>,
}

/// The records of `machines.json`. Shared as `Rc<MachinePolicyStore>`.
pub struct MachinePolicyStore {
    this: Weak<Self>,
    path: String,
    logger: Rc<dyn Logger>,
    file: RefCell<MachinesFile>,
    /// The tail of the write chain.
    writes: RefCell<Promise<()>>,
    read_only_reason: RefCell<Option<String>>,
}
impl MachinePolicyStore {
    /// An empty store that refuses writes until [`Self::load`] ran.
    pub fn new(options: MachinePolicyStoreOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            path: options.path,
            logger: options.logger.unwrap_or_else(console),
            file: RefCell::new(create_default_machines_file()),
            writes: RefCell::new(Promise::resolved(())),
            read_only_reason: RefCell::new(Some("machines.json has not been read yet".to_owned())),
        })
    }
    /// Why writes are refused this run, or `None`. Until [`Self::load`] ran nothing may be written over the file.
    pub fn read_only_reason(&self) -> Option<String> {
        self.read_only_reason.borrow().clone()
    }
    /// Read the file; never fails.
    pub async fn load(&self) {
        todo!()
    }
    /// Every readable record, by machine id (a copy).
    pub fn all(&self) -> IndexMap<String, StoredMachine> {
        self.file.borrow().machines.clone()
    }
    /// One record (a copy).
    pub fn get(&self, machine_id: &str) -> Option<StoredMachine> {
        self.file.borrow().machines.get(machine_id).cloned()
    }
    /// Apply `mutate` to a copy of the records and persist the result; the records change before the first await. Fails with
    /// [`MachineStoreReadOnlyError`] while read-only (nothing changes then). `mutate` may delete, add or move records; returning `false` skips the write.
    pub async fn update(&self, mutate: impl FnOnce(&mut IndexMap<String, StoredMachine>) -> bool) -> Result<()> {
        todo!()
    }
    /// Resolves once every write queued so far has landed.
    pub fn flush(&self) -> Promise<()> {
        self.writes.borrow().clone()
    }
}
