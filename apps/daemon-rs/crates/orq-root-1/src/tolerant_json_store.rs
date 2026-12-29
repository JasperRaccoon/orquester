//! Port of apps/daemon/src/tolerant-json-store.ts: the base of the daemon's tolerant JSON stores.
//!
//! - a missing file is an empty store that loaded cleanly;
//! - a file whose OUTER shape does not parse is moved aside to `<file>.corrupt-<stamp>` and the store is read-only until the
//!   next start, so nothing is ever written where the owner's data may have been; a file that cannot be read at all
//!   (permissions, I/O) is read-only too;
//! - writes are chained and atomic (temp file + rename, 0600), and each serializes the state when it RUNS, so the last write
//!   always carries the latest state.
use crate::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::console::{Logger, console};
use rt::json::{Map, Value, stringify_pretty};
use rt::{Error, Promise, Result, fs};
use std::cell::RefCell;
use std::rc::Rc;

/// A store's state, and what its file holds.
pub struct SavedState<S> {
    current: RefCell<Rc<S>>,
    saved: RefCell<Rc<S>>,
}
impl<S> SavedState<S> {
    pub fn new(state: S) -> Rc<Self> {
        let state = Rc::new(state);
        Rc::new(Self { current: RefCell::new(state.clone()), saved: RefCell::new(state) })
    }
    pub fn current(&self) -> Rc<S> {
        self.current.borrow().clone()
    }
    /// A change, to be saved next.
    pub fn change(&self, state: S) {
        self.current.replace(Rc::new(state));
    }
    /// The state as read from the file.
    pub fn reset(&self, state: S) {
        let state = Rc::new(state);
        self.current.replace(state.clone());
        self.saved.replace(state);
    }
}

/// Shared read-only / quarantine / write-chain behaviour.
pub struct TolerantJsonStore {
    file: String,
    pub logger: Rc<dyn Logger>,
    /// "device settings": what is read-only, in the log.
    what: &'static str,
    /// Why writes are refused this run, or `None`.
    read_only_reason: RefCell<Option<String>>,
    writes: RefCell<Promise<()>>,
}
impl TolerantJsonStore {
    /// `what` ("device settings") names the content in the log.
    pub fn new(file: String, logger: Option<Rc<dyn Logger>>, what: &'static str) -> Rc<Self> {
        let logger = logger.unwrap_or_else(console);
        Rc::new(Self { file, logger, what, read_only_reason: RefCell::default(), writes: RefCell::new(Promise::resolved(())) })
    }

    /// Why writes are refused this run, or `None`.
    pub fn read_only_reason(&self) -> Option<String> {
        self.read_only_reason.borrow().clone()
    }

    /// Refuse writes from here on, for `reason`, until the file is read.
    pub fn set_read_only(&self, reason: String) {
        self.read_only_reason.replace(Some(reason));
    }

    /// Read the file and hand its value to `accept` (which may fail: the file is then quarantined). Never fails.
    pub async fn read(&self, accept: impl FnOnce(&Value) -> Result<()>, reset: impl Fn()) {
        *self.read_only_reason.borrow_mut() = None;
        reset();
        match read_json(&self.file).await {
            JsonRead::Missing => {}
            JsonRead::Unreadable(code) => self.refuse_writes(format!("{} could not be read ({code})", self.name())),
            JsonRead::Corrupt(detail) => self.quarantine(&detail).await,
            JsonRead::Value(value) => {
                if let Err(error) = accept(&value) {
                    reset();
                    self.quarantine(error.message()).await;
                }
            }
        }
    }

    /// Queue an atomic write of `serialize()` (called when the write runs: never before the current synchronous work ends).
    /// Never rejects.
    pub fn queue_write(self: &Rc<Self>, serialize: impl FnOnce() -> Map<String, Value> + 'static) -> Promise<()> {
        self.write(serialize).detach();
        self.flush()
    }

    /// Save a change already made to `state`. When the write fails this is an error and the change is taken back, unless a later
    /// one stands on it: a change that would be lost at the next restart is refused. It is queued now and runs to its end even
    /// when the promise is dropped.
    pub fn save_change<S: 'static>(self: &Rc<Self>, state: &Rc<SavedState<S>>, serialize: fn(&S) -> Map<String, Value>) -> Promise<Result<()>> {
        let (this, state) = (self.clone(), state.clone());
        rt::spawn(async move {
            let change = state.current();
            let written = Rc::new(RefCell::new(change.clone()));
            let (latest, writing) = (state.clone(), written.clone());
            let failed = this.write(move || {
                let current = latest.current();
                writing.replace(current.clone());
                serialize(&current)
            });
            let failed = failed.await;
            let Some(failed) = failed else {
                state.saved.replace(written.borrow().clone());
                return Ok(());
            };
            if Rc::ptr_eq(&state.current(), &change) {
                let saved = state.saved.borrow().clone();
                state.current.replace(saved);
            }
            Err(Error::new(format!("{} could not be written ({failed})", this.name())))
        })
    }

    /// Queue a write; resolves with why it failed (logged), or `None`.
    fn write(self: &Rc<Self>, serialize: impl FnOnce() -> Map<String, Value> + 'static) -> Promise<Option<String>> {
        let (this, previous) = (self.clone(), self.flush());
        let write = rt::spawn(async move {
            previous.await;
            rt::promise::tick().await;
            if this.read_only_reason.borrow().is_some() {
                return None;
            }
            let text = format!("{}\n", stringify_pretty(&serialize(), 2));
            let error = write_file_atomic(&this.file, &text, 0o600, false, WriteFileAtomicOptions::default()).await.err()?;
            this.logger.error(&format!("Failed to write {} {error:?}", this.name()));
            Some(error.code().unwrap_or("unknown error").to_owned())
        });
        let written = write.clone();
        self.writes.replace(rt::spawn(async move {
            written.await;
        }));
        write
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.writes.borrow().clone()
    }

    fn name(&self) -> &str {
        self.file.rsplit('/').next().unwrap_or(&self.file)
    }

    fn refuse_writes(&self, reason: String) {
        self.logger.error(&format!("{reason}; {} are read-only until the next start.", self.what));
        self.set_read_only(reason);
    }

    async fn quarantine(&self, detail: &str) {
        let aside = format!("{}.corrupt-{}", self.file, rt::date::now_iso().replace([':', '.'], "-"));
        let reason = match fs::rename(&self.file, &aside).await {
            Ok(()) => format!("{} was corrupt ({detail}) and was moved to {aside}", self.name()),
            Err(error) => format!("{} is corrupt ({detail}) and could not be moved aside ({})", self.name(), error.code().unwrap_or("unknown error")),
        };
        self.refuse_writes(reason);
    }
}

enum JsonRead {
    Value(Value),
    Missing,
    /// The errno.
    Unreadable(String),
    /// Not JSON.
    Corrupt(String),
}

/// Read a JSON file.
async fn read_json(file: &str) -> JsonRead {
    let text = match fs::read_file_to_string(file).await {
        Ok(text) => text,
        Err(error) if error.code() == Some("ENOENT") => return JsonRead::Missing,
        Err(error) => return JsonRead::Unreadable(error.code().unwrap_or("unknown error").to_owned()),
    };
    match rt::json::parse(&text) {
        Ok(value) => JsonRead::Value(value),
        Err(error) => JsonRead::Corrupt(format!("not JSON: {}", error.message())),
    }
}
