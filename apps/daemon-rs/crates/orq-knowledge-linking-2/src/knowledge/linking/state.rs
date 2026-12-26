//! Port of apps/daemon/src/knowledge/linking/state.ts
//!
//! Knowledge Graph linking: `state.json` on disk (`knowledge_state_path(appdir)`, schema in `config_pkg/knowledge_linking.rs`). Writes are atomic
//! (temp + rename) and serialized; a file that does not read is moved aside (`state.json.unreadable-<time>`) and the state starts empty, so a hand
//! edit never stops linking and is never silently overwritten.
//!
//! A file a newer Orquester wrote (a higher `version`, e.g. after a rollback) is kept in place: [`LinkingStateFile::newer`] says so, and the service
//! links nothing on it (its session and runs are still read). A rewrite keeps the newer version and every field this build does not know; a file with
//! a known field this build could not read exactly as written is never written over.
use orq_config_3::config_pkg::KnowledgeLinkingStateRecord;
use rt::date::Date;
use rt::{Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The file is a newer build's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NewerLinkingState {
    /// The file's version.
    pub version: i64,
    /// Whether a rewrite is allowed (every known field read as written).
    pub writable: bool,
}

/// `state.json`.
pub struct LinkingStateFile {
    pub path: String,
    now: Rc<dyn Fn() -> Date>,
    /// Resolves once every write so far landed or failed.
    chain: RefCell<Promise<()>>,
    newer: Cell<Option<NewerLinkingState>>,
}
impl LinkingStateFile {
    /// `now`: `new Date()` when `None`.
    pub fn new(path: impl Into<String>, now: Option<Rc<dyn Fn() -> Date>>) -> Self {
        Self {
            path: path.into(),
            now: now.unwrap_or_else(|| Rc::new(Date::now)),
            chain: RefCell::new(Promise::resolved(())),
            newer: Cell::new(None),
        }
    }
    /// Set by [`load`](Self::load) when the file is a newer build's; `None` otherwise.
    pub fn newer(&self) -> Option<NewerLinkingState> {
        self.newer.get()
    }
    /// The state on disk; empty when there is no file or it does not read (it is moved aside). Never fails.
    pub async fn load(&self) -> KnowledgeLinkingStateRecord {
        todo!()
    }
    /// Resolves once every write asked for so far has landed (or failed).
    pub fn flush(&self) -> Promise<()> {
        self.chain.borrow().clone()
    }
    /// Writes `state` as it is now (later calls write after earlier ones), whether or not the promise is awaited. A newer build's file keeps its
    /// version; one that did not read intact is not written at all.
    pub fn save(&self, state: &KnowledgeLinkingStateRecord) -> Promise<Result<()>> {
        todo!()
    }
}
