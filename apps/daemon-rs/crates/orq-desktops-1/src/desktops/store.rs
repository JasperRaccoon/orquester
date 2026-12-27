//! Port of apps/daemon/src/desktops/store.ts
use indexmap::IndexMap;
use orq_config_3::config_pkg::{
    DesktopRecord, DesktopsFile, RecentLaunchRecord, create_default_desktops_file, parse_desktops_file, serialize_desktops_file,
};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::console::{Logger, console};
use rt::{Promise, date, fs, json};
use serde_json::{Map, Value};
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

/// The tolerant `desktops.json` (desktop spec §9), on the saved-prompts model:
///
/// - a missing file is an empty index that loaded cleanly;
/// - a file whose OUTER shape does not parse is moved aside to `desktops.json.corrupt-<stamp>` and the store is read-only until the next boot,
///   so nothing is ever written where the user's records may have been;
/// - a file that cannot be read at all (permissions, I/O) is neither moved nor written over: read-only too;
/// - records and top-level keys this build cannot use are kept verbatim and written back by every write;
/// - writes are chained and atomic (temp file + rename, 0600), and each one serializes the snapshot when it runs, so the last write always
///   carries the latest state.
///
/// `loaded` is false after any read failure: the manager then never reaps a live desktop session it cannot find a record for (the sessions
/// index's rule).
pub struct DesktopStore {
    file: String,
    logger: Rc<dyn Logger>,
    writes: RefCell<Promise<()>>,
    rejected: RefCell<Vec<Value>>,
    extra: RefCell<Map<String, Value>>,
    recent_rejected: RefCell<IndexMap<String, Vec<Value>>>,
    snapshot: RefCell<Option<Rc<dyn Fn() -> DesktopsSnapshot>>>,
    read_only_reason: RefCell<Option<String>>,
    loaded: Cell<bool>,
}
impl DesktopStore {
    /// A store that has read nothing yet.
    pub fn new(options: DesktopStoreOptions) -> Rc<Self> {
        Rc::new(Self {
            file: options.file,
            logger: options.logger.unwrap_or_else(console),
            writes: RefCell::new(Promise::resolved(())),
            rejected: RefCell::default(),
            extra: RefCell::default(),
            recent_rejected: RefCell::default(),
            snapshot: RefCell::default(),
            read_only_reason: RefCell::default(),
            loaded: Cell::new(false),
        })
    }

    /// Why writes are refused this run, or `None`.
    pub fn read_only_reason(&self) -> Option<String> {
        self.read_only_reason.borrow().clone()
    }

    /// The index was read cleanly (or did not exist).
    pub fn loaded(&self) -> bool {
        self.loaded.get()
    }

    /// Read the index; never fails. The records returned are the usable ones.
    pub async fn load(&self) -> DesktopsFile {
        self.rejected.take();
        self.extra.take();
        self.recent_rejected.take();
        self.read_only_reason.take();
        self.loaded.set(false);
        let text = match fs::read_file_to_string(&self.file).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => {
                self.loaded.set(true);
                return create_default_desktops_file();
            }
            Err(error) => {
                let reason = format!("desktops.json could not be read ({})", error.code().unwrap_or("unknown error"));
                self.read_only_reason.replace(Some(reason.clone()));
                self.logger.error(&format!("{reason}; desktops are read-only until the next start. {error:?}"));
                return create_default_desktops_file();
            }
        };
        let parsed = match json::parse(&text).and_then(|raw| parse_desktops_file(&raw)) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.quarantine(error.message()).await;
                return create_default_desktops_file();
            }
        };
        let rejected = parsed.rejected.len();
        self.rejected.replace(parsed.rejected.clone());
        self.extra.replace(parsed.extra.clone());
        self.recent_rejected.replace(parsed.recent_rejected.clone().unwrap_or_default());
        self.loaded.set(true);
        if rejected > 0 {
            self.logger.warn(&format!("desktops.json: {rejected} desktop record(s) this build cannot read are kept in the file untouched."));
        }
        parsed
    }

    /// Ids of the records kept verbatim because this build cannot read them.
    pub fn rejected_ids(&self) -> Vec<String> {
        let rejected = self.rejected.borrow();
        rejected.iter().filter_map(|entry| entry.get("id")?.as_str()).filter(|id| !id.is_empty()).map(str::to_owned).collect()
    }

    /// The state every write serializes (set once by the manager; hold only a `Weak` of it there).
    pub fn set_snapshot(&self, snapshot: Rc<dyn Fn() -> DesktopsSnapshot>) {
        *self.snapshot.borrow_mut() = Some(snapshot);
    }

    /// Queue a write of the current snapshot. Never fails (a failure is logged); it runs even when the promise is dropped.
    pub fn persist(self: &Rc<Self>) -> Promise<()> {
        let (this, previous) = (self.clone(), self.flush());
        let write = rt::spawn(async move {
            previous.await;
            // Never within the caller's own step: the snapshot carries what it still changes after this call.
            rt::promise::after_microtasks(1).await;
            this.write().await;
        });
        self.writes.replace(write.clone());
        write
    }

    async fn write(&self) {
        let snapshot = self.snapshot.borrow().clone();
        let Some(snapshot) = snapshot.filter(|_| self.read_only_reason.borrow().is_none()) else { return };
        let DesktopsSnapshot { desktops, recent } = snapshot();
        let data = serialize_desktops_file(&DesktopsFile {
            version: 1,
            desktops,
            recent,
            recent_rejected: Some(self.recent_rejected.borrow().clone()),
            rejected: self.rejected.borrow().clone(),
            extra: self.extra.borrow().clone(),
        });
        let text = format!("{}\n", json::stringify_pretty(&data, 2));
        if let Err(error) = write_file_atomic(&self.file, &text, 0o600, false, WriteFileAtomicOptions::default()).await {
            self.logger.error(&format!("Failed to persist desktops {error:?}"));
        }
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.writes.borrow().clone()
    }

    async fn quarantine(&self, detail: &str) {
        let aside = format!("{}.corrupt-{}", self.file, rt::re!(r"[:.]", "g").replace(&date::now_iso(), "-"));
        let reason = match fs::rename(&self.file, &aside).await {
            Ok(()) => format!("desktops.json was corrupt ({detail}) and was moved to {aside}"),
            Err(error) => format!("desktops.json is corrupt ({detail}) and could not be moved aside ({})", error.code().unwrap_or("unknown error")),
        };
        self.read_only_reason.replace(Some(reason.clone()));
        self.logger.error(&format!("{reason}; desktops are read-only until the next start."));
    }
}

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
