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
use orq_config_3::config_pkg::{MachinesFile, StoredMachine, create_default_machines_file, parse_machines_file, serialize_machines_file};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::console::{Logger, console};
use rt::promise::after_microtasks;
use rt::{ErrorClass, Promise, Result, date, fs, json, re};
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
    fn class_name(&self) -> Cow<'static, str> {
        "MachineStoreReadOnlyError".into()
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
        self.file.replace(create_default_machines_file());
        self.read_only_reason.replace(None);
        let text = match fs::read_file_to_string(&self.path).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return,
            Err(error) => {
                self.refuse_writes(format!("machines.json could not be read ({})", error.code().unwrap_or("unknown error")));
                return;
            }
        };
        match json::parse(&text).and_then(|value| parse_machines_file(&value)) {
            Ok(file) => {
                self.file.replace(file);
            }
            Err(error) => {
                self.file.replace(create_default_machines_file());
                self.quarantine(error.message()).await;
            }
        }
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
        if let Some(reason) = self.read_only_reason() {
            return Err(MachineStoreReadOnlyError::new(&reason).into());
        }
        let mut next = self.all();
        if !mutate(&mut next) {
            return Ok(());
        }
        // The file is written from copies: the records learn here where their new keys stand.
        next.values().for_each(StoredMachine::note_keys);
        {
            let mut file = self.file.borrow_mut();
            // A record now readable under an id replaces the unreadable one kept there.
            for id in next.keys() {
                file.rejected.shift_remove(id);
            }
            file.machines = next;
        }
        self.queue_write().await;
        Ok(())
    }
    /// Resolves once every write queued so far has landed.
    pub fn flush(&self) -> Promise<()> {
        self.writes.borrow().clone()
    }

    fn queue_write(&self) -> Promise<()> {
        let previous = self.flush();
        let Some(this) = self.this.upgrade() else { return previous };
        let write = rt::spawn(async move {
            previous.await;
            // `writes.then(write)`: never within the caller's own turn.
            after_microtasks(1).await;
            this.write().await;
        });
        self.writes.replace(write.clone());
        write
    }
    async fn write(&self) {
        if self.read_only_reason.borrow().is_some() {
            return;
        }
        let text = format!("{}\n", json::stringify_pretty(&serialize_machines_file(&self.file.borrow()), 2));
        if let Err(error) = write_file_atomic(&self.path, &text, 0o600, false, WriteFileAtomicOptions::default()).await {
            self.logger.error(&format!("[machines] Failed to write machines.json {}", error.message()));
        }
    }

    /// Move a file that does not parse aside; the store is read-only from here on.
    async fn quarantine(&self, detail: &str) {
        let aside = format!("{}.corrupt-{}", self.path, re!(r"[:.]", "g").replace(&date::now_iso(), "-"));
        self.refuse_writes(match fs::rename(&self.path, &aside).await {
            Ok(()) => format!("machines.json was corrupt ({detail}) and was moved to {aside}"),
            Err(error) => {
                format!("machines.json is corrupt ({detail}) and could not be moved aside ({})", error.code().unwrap_or("unknown error"))
            }
        });
    }
    fn refuse_writes(&self, reason: String) {
        self.logger.error(&format!("[machines] {reason}; machine settings are read-only until the next start."));
        self.read_only_reason.replace(Some(reason));
    }
}

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
