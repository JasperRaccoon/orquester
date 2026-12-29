//! Port of apps/daemon/src/machines/store.ts
//!
//! `machines.json` (`machines_store_path`): the owner's policy per machine, read through `parse_machines_file` and written through
//! `serialize_machines_file` (config package `machines`).
//!
//! [`TolerantJsonStore`] reads and writes it: while the store is read-only, changes are refused rather than written over the owner's data. Records
//! this build cannot read, and unknown keys, are written back verbatim.
use indexmap::IndexMap;
use orq_config_3::config_pkg::{MachinesFile, StoredMachine, create_default_machines_file, parse_machines_file, serialize_machines_file};
use orq_root_1::tolerant_json_store::{SavedState, TolerantJsonStore};
use rt::console::Logger;
use rt::{ErrorClass, Promise, Result};
use std::borrow::Cow;
use std::rc::Rc;

/// A change that is not in `machines.json`: refused while the store is read-only, or its write failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineStoreError {
    pub read_only: bool,
    pub message: String,
}
impl ErrorClass for MachineStoreError {
    // The class sets no `name` of its own.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn class_name(&self) -> Cow<'static, str> {
        "MachineStoreError".into()
    }
}

/// Options of [`MachinePolicyStore::new`].
#[derive(Clone)]
pub struct MachinePolicyStoreOptions {
    pub path: String,
    /// `console` when `None`; only `error` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The records of `machines.json`. Shared as `Rc<MachinePolicyStore>`.
pub struct MachinePolicyStore {
    base: Rc<TolerantJsonStore>,
    state: Rc<SavedState<MachinesFile>>,
}
impl MachinePolicyStore {
    /// An empty store that refuses writes until [`Self::load`] ran.
    pub fn new(options: MachinePolicyStoreOptions) -> Rc<Self> {
        let base = TolerantJsonStore::new(options.path, options.logger, "machine settings");
        base.set_read_only("machines.json has not been read yet".to_owned());
        Rc::new(Self { base, state: SavedState::new(create_default_machines_file()) })
    }
    /// Read the file; never fails.
    pub async fn load(&self) {
        let accept = |value: &_| {
            self.state.reset(parse_machines_file(value)?);
            Ok(())
        };
        self.base.read(accept, || self.state.reset(create_default_machines_file())).await;
    }
    /// Every readable record, by machine id (a copy).
    pub fn all(&self) -> IndexMap<String, StoredMachine> {
        self.state.current().machines.clone()
    }
    /// Apply `mutate` to a copy of the records and persist the result; the records change before the first await. Fails with [`MachineStoreError`]
    /// while read-only (nothing changes then) and when the write failed (the change is taken back, unless a later one stands on it). `mutate` may
    /// delete, add or move records; returning `false` skips the write.
    pub async fn update(&self, mutate: impl FnOnce(&mut IndexMap<String, StoredMachine>) -> bool) -> Result<()> {
        if let Some(reason) = self.base.read_only_reason() {
            let message = format!("Machine settings can't be saved: {reason}. Fix or remove the file and restart Orquester.");
            return Err(MachineStoreError { read_only: true, message }.into());
        }
        let mut file = (*self.state.current()).clone();
        if !mutate(&mut file.machines) {
            return Ok(());
        }
        // The file is written from copies: the records learn here where their new keys stand.
        file.machines.values().for_each(StoredMachine::note_keys);
        // A record now readable under an id replaces the unreadable one kept there.
        for id in file.machines.keys() {
            file.rejected.shift_remove(id);
        }
        self.state.change(file);
        let saved = self.base.save_change(&self.state, serialize_machines_file).await;
        saved.map_err(|error| MachineStoreError { read_only: false, message: format!("Machine settings can't be saved: {}.", error.message()) }.into())
    }
    /// Resolves once every write queued so far has landed.
    pub fn flush(&self) -> Promise<()> {
        self.base.flush()
    }
}

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
