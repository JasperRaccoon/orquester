//! Port of apps/daemon/src/url-watcher.ts
//!
//! Detects dev-server URLs in PTY output (Vite/Next/CRA banners), per project. Keeps ORIGINS ONLY (no path or query: avoids token leaks),
//! most recent first, capped at 8. ANSI is stripped before matching. Pure and synchronous; the per-chunk cost is one `contains("http")`
//! guard.
use indexmap::IndexMap;
use std::cell::RefCell;

const MAX_PER_PROJECT: usize = 8;

/// The dev-server origins seen, by project path.
#[derive(Debug, Default)]
pub struct UrlWatcher {
    by_project: RefCell<IndexMap<String, Vec<String>>>,
}
impl UrlWatcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads one chunk of a project's PTY output.
    pub fn ingest(&self, project_path: &str, chunk: &str) {
        todo!()
    }

    /// The project's origins, most recent first.
    pub fn suggestions(&self, project_path: &str) -> Vec<String> {
        self.by_project.borrow().get(project_path).cloned().unwrap_or_default()
    }
}
