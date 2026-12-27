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
use orq_config_3::config_pkg::{WorkflowStateFile, create_default_workflow_state_file, parse_workflow_state_file};
use orq_root_1::agent_hooks::write_file_atomic;
use rt::console::console;
use rt::{Promise, Result, date, fs, json};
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
        let Inner { path, logger, state, .. } = &*self.0;
        let text = match fs::read_file_to_string(path).await {
            Ok(text) => text,
            Err(error) => {
                if error.code() != Some("ENOENT") {
                    let why = error.code().map_or_else(|| error.to_string(), str::to_owned);
                    logger.warn(&format!("workflow-state.json could not be read ({why}); starting with an empty workflow state."));
                }
                *state.borrow_mut() = create_default_workflow_state_file();
                return;
            }
        };
        let error = match json::parse(&text) {
            Ok(raw) => {
                *state.borrow_mut() = parse_workflow_state_file(&raw);
                return;
            }
            Err(error) => error.message().to_owned(),
        };
        *state.borrow_mut() = create_default_workflow_state_file();
        let aside = format!("{path}.corrupt-{}", date::now_iso().replace([':', '.'], "-"));
        match fs::rename(path, &aside).await {
            Ok(()) => logger.warn(&format!(
                "workflow-state.json is corrupt ({error}); moved it to {aside} and started with an empty workflow state."
            )),
            Err(_) => logger.warn(&format!("workflow-state.json is corrupt ({error}); starting with an empty workflow state.")),
        }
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
        self.schedule_write()
    }

    fn schedule_write(&self) -> Promise<Result<()>> {
        if let Some(queued) = &*self.0.queued.borrow() {
            return queued.clone();
        }
        let (inner, writing) = (self.0.clone(), self.0.writing.borrow().clone());
        let next = rt::spawn(async move {
            let _ = writing.await;
            // Never within `update`: every change of the same turn rides this write.
            rt::promise::tick().await;
            *inner.queued.borrow_mut() = None;
            let content = format!("{}\n", json::stringify_pretty(&*inner.state.borrow(), 2));
            let written = write_file_atomic(&inner.path, &content, 0o600, false, Default::default()).await;
            if let Err(error) = &written {
                inner.logger.error(&format!("workflow-state.json could not be written: {}", error.message()));
            }
            written
        });
        *self.0.queued.borrow_mut() = Some(next.clone());
        *self.0.writing.borrow_mut() = next.clone();
        next
    }

    /// Waits for every write started or queued so far. Never fails.
    pub async fn flush(&self) {
        let writing = self.0.writing.borrow().clone();
        let _ = writing.await;
    }
}

#[cfg(test)]
#[path = "state_store_test.rs"]
mod state_store_test;
