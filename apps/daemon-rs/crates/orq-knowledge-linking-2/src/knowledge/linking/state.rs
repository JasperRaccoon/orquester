//! Port of apps/daemon/src/knowledge/linking/state.ts
//!
//! Knowledge Graph linking: `state.json` on disk (`knowledge_state_path(appdir)`, schema in `config_pkg/knowledge_linking.rs`). Writes are atomic
//! (temp + rename) and serialized; a file that does not parse is moved aside (`state.json.unreadable-<time>`) and the state starts empty, so a hand
//! edit never stops linking and is never silently overwritten.
//!
//! A file a newer Orquester wrote (a higher `version`, e.g. after a rollback) is kept in place: [`LinkingStateFile::newer`] says so, and the service
//! links nothing on it (its session and runs are still read). A rewrite keeps the newer version and every field this build does not know; a file with
//! a known field this build could not read exactly as written is never written over.
use orq_config_3::config_pkg::{
    KnowledgeLinkingStateRead, KnowledgeLinkingStateRecord, empty_knowledge_linking_state, read_knowledge_linking_state, serialize_knowledge_linking_state,
};
use rt::date::Date;
use rt::fs::{MkdirOptions, WriteFileOptions};
use rt::{Promise, Result, crypto, fs, json, path, re};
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

/// Writes `text` to `file` (temp + rename; 0600, its directory 0700) once `before` is over, whether or not the promise is awaited.
pub(super) fn write_after(before: Promise<()>, file: String, text: String) -> Promise<Result<()>> {
    rt::spawn(async move {
        before.await;
        fs::mkdir(&path::dirname(&file), MkdirOptions { mode: 0o700, ..MkdirOptions::RECURSIVE }).await?;
        let tmp = format!("{file}.{}.tmp", crypto::random_uuid());
        fs::write_file_with(&tmp, text, WriteFileOptions::new().mode(0o600)).await?;
        fs::rename(&tmp, &file).await
    })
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
    /// The state on disk, empty when there is no file. Fails when there is one and reading it fails: linking on an empty state would write over it.
    pub async fn load(&self) -> Result<KnowledgeLinkingStateRecord> {
        self.newer.set(None);
        let text = match fs::read_file_to_string(&self.path).await {
            Err(error) if error.code() == Some("ENOENT") => return Ok(empty_knowledge_linking_state()),
            read => read?,
        };
        Ok(match json::parse(&text).and_then(|value| read_knowledge_linking_state(&value)) {
            Ok(read) => {
                if let KnowledgeLinkingStateRead::Newer { version, intact, .. } = &read {
                    self.newer.set(Some(NewerLinkingState { version: *version, writable: *intact }));
                }
                read.into_state()
            }
            Err(_) => {
                let time = re!(r"[:.]", "g").replace(&(self.now)().to_iso_string().unwrap_or_default(), "-");
                let _ = fs::rename(&self.path, &format!("{}.unreadable-{time}", self.path)).await;
                empty_knowledge_linking_state()
            }
        })
    }
    /// Resolves once every write asked for so far has landed (or failed).
    pub fn flush(&self) -> Promise<()> {
        self.chain.borrow().clone()
    }
    /// Writes `state` as it is now (later calls write after earlier ones), whether or not the promise is awaited. A newer build's file keeps its
    /// version; one that did not read intact is not written at all.
    pub fn save(&self, state: &KnowledgeLinkingStateRecord) -> Promise<Result<()>> {
        let newer = self.newer.get();
        let before = self.flush();
        if newer.is_some_and(|newer| !newer.writable) {
            return rt::spawn(async move {
                before.await;
                Ok(())
            });
        }
        let text = serialize_knowledge_linking_state(state, newer.map(|newer| newer.version));
        let next = write_after(before, self.path.clone(), text);
        let landed = next.clone();
        self.chain.replace(rt::spawn(async move { drop(landed.await) }));
        next
    }
}
