//! Port of apps/daemon/src/url-watcher.ts
//!
//! Detects dev-server URLs in PTY output (Vite/Next/CRA banners), per project. Keeps ORIGINS ONLY (no path or query: avoids token leaks),
//! most recent first, capped at 8. ANSI is stripped before matching. Pure and synchronous; the per-chunk cost is one `contains("http")`
//! guard.
use indexmap::IndexMap;
use rt::re;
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
        if project_path.is_empty() || !chunk.contains("http") {
            return;
        }
        let clean = re!(r"\x1b\[[0-9;]*[A-Za-z]", "g").replace(chunk, "");
        let matches = re!(r"https?:\/\/(?:localhost|127\.0\.0\.1|0\.0\.0\.0)(?::\d{2,5})?", "gi").match_strs(&clean);
        if matches.is_empty() {
            return;
        }
        let mut by_project = self.by_project.borrow_mut();
        let list = by_project.entry(project_path.to_owned()).or_default();
        for raw in matches {
            // Normalize 0.0.0.0 (bind-all banner) to localhost: that's what the server-side Chromium should actually dial.
            let origin = raw.to_lowercase().replacen("0.0.0.0", "localhost", 1);
            if let Some(at) = list.iter().position(|seen| *seen == origin) {
                list.remove(at);
            }
            list.insert(0, origin);
        }
        list.truncate(MAX_PER_PROJECT);
    }

    /// The project's origins, most recent first.
    pub fn suggestions(&self, project_path: &str) -> Vec<String> {
        self.by_project.borrow().get(project_path).cloned().unwrap_or_default()
    }
}
