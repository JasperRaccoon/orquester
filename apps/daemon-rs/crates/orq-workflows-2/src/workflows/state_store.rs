//! Port of apps/daemon/src/workflows/state-store.ts
//!
//! `<appdir>/daemon/workflow-state.json`: the runtime state that changes without an edit (schedule cursors, git trigger cursors, account
//! cooldowns, REST ETags). Spec §3, §5.4, §6.
//!
//! The state is a CACHE of progress, never an authority: a bad entry is dropped by the tolerant parse, and a file that cannot be read or
//! parsed starts the daemon with an empty state (logged, never a failure at boot). A corrupt file is moved aside first (best effort).
//!
//! Memory is the live copy: `update` applies its mutator at once (so `get()` sees it immediately) and resolves once a write holding the change
//! has landed. Writes are serialized and coalesced (every update queued while a write runs is carried by the ONE write that follows it), each
//! atomic (temp file + rename) at 0600.
use orq_config_3::config_pkg::{WorkflowStateFile, create_default_workflow_state_file};
use rt::console::console;
use rt::{Promise, Result};
use std::cell::RefCell;
use std::rc::Rc;

/// `warn` and `error`, of any injected logger.
pub use rt::console::Logger as WorkflowStateStoreLogger;

/// What [`WorkflowStateStore::new`] takes.
#[derive(Clone, Default)]
pub struct WorkflowStateStoreOptions {
    /// `workflow_state_path(base_dir)`.
    pub path: String,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn WorkflowStateStoreLogger>>,
}

/// What the spawned writes share with the store.
struct Inner {
    path: String,
    logger: Rc<dyn WorkflowStateStoreLogger>,
    state: RefCell<WorkflowStateFile>,
    /// The latest write (settled or not); the next one chains after it.
    writing: RefCell<Promise<Result<()>>>,
    /// A write queued behind `writing` that has not started yet: it will carry every change made until it starts.
    queued: RefCell<Option<Promise<Result<()>>>>,
}

/// The runtime state. Shared as `Rc<WorkflowStateStore>`.
pub struct WorkflowStateStore(Rc<Inner>);

impl WorkflowStateStore {
    /// An empty state; [`WorkflowStateStore::load`] reads the file.
    pub fn new(options: WorkflowStateStoreOptions) -> Rc<Self> {
        Rc::new(Self(Rc::new(Inner {
            path: options.path,
            logger: options.logger.unwrap_or_else(console),
            state: RefCell::new(create_default_workflow_state_file()),
            writing: RefCell::new(Promise::resolved(Ok(()))),
            queued: RefCell::default(),
        })))
    }

    /// Reads the file. Never fails: missing → empty; unreadable or corrupt → empty, logged.
    pub async fn load(&self) {
        todo!()
    }

    /// A snapshot: mutating it changes nothing.
    pub fn get(&self) -> WorkflowStateFile {
        self.0.state.borrow().clone()
    }

    /// Reads the live state without copying it. `read` must not call back into the store's `update`.
    pub fn with<R>(&self, read: impl FnOnce(&WorkflowStateFile) -> R) -> R {
        read(&self.0.state.borrow())
    }

    /// Applies `mutator` to a copy of the state and swaps it in at once, before this returns (a mutator that fails changes nothing and its
    /// error is the answer). Resolves when a write carrying the change has landed; fails when that write does: the change stays in memory and
    /// rides the next write.
    pub fn update(&self, mutator: impl FnOnce(&mut WorkflowStateFile) -> Result<()>) -> Promise<Result<()>> {
        let mut draft = self.get();
        if let Err(error) = mutator(&mut draft) {
            return Promise::resolved(Err(error));
        }
        *self.0.state.borrow_mut() = draft;
        todo!("schedule the write")
    }

    /// Waits for every write started or queued so far. Never fails.
    pub async fn flush(&self) {
        let writing = self.0.writing.borrow().clone();
        let _ = writing.await;
    }
}
