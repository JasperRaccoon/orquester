//! Port of apps/daemon/src/recent-projects.ts
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::RecentProjectSummary;
use orq_config_3::config_pkg::{MAX_RECENT_PROJECTS, RecentProject, WorkspacesConfig, is_valid_name, parse_recent_projects_config};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::console::{self, Logger, console};
use rt::events::Emitter;
use rt::fs;
use rt::path::{is_absolute, relative, resolve};
use rt::{LocalBoxFuture, Promise, date, json, sort, str16};
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

/// The pair the project routes name a project by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DescribedProject {
    pub name: String,
    pub workspace: String,
}

/// Derive the {name, workspace} pair the project routes use from a path, which must be exactly
/// `<workspacesDir>/<workspace>/<project>`: the shape `listProjects` builds. Anything else (the workspaces root, a workspace dir, a
/// file deeper in a project, a path outside the tree) is not a project: `None`. Both segments go through the project routes'
/// `is_valid_name` gate, so a dot-directory the file browser hides (`.git`, `.stage`) can never be recorded as a project either.
pub fn describe_project_path(workspaces_dir: &str, path: &str) -> Option<DescribedProject> {
    let rel = relative(&resolve(&[workspaces_dir]), &resolve(&[path]));
    if rel.is_empty() || rel == ".." || rel.starts_with("../") || is_absolute(&rel) {
        return None;
    }
    match rel.split('/').collect::<Vec<_>>()[..] {
        [workspace, name] if is_valid_name(workspace) && is_valid_name(name) => {
            Some(DescribedProject { name: name.to_owned(), workspace: workspace.to_owned() })
        }
        _ => None,
    }
}

/// Newest first. Only used to restore an order from disk: live ordering comes from moving the marked entry to the front, since
/// `last_interacted_at` has millisecond resolution and two marks can land in the same tick. Ties break on path so a reload is at
/// least deterministic.
fn by_recency(a: &RecentProject, b: &RecentProject) -> Ordering {
    str16::compare(&b.last_interacted_at, &a.last_interacted_at).then_with(|| str16::compare(&a.path, &b.path))
}

fn summary_of(entry: &RecentProject, is_archived: Option<bool>) -> RecentProjectSummary {
    RecentProjectSummary {
        name: entry.name.clone(),
        workspace: entry.workspace.clone(),
        path: entry.path.clone(),
        last_interacted_at: entry.last_interacted_at.clone(),
        interaction_count: entry.interaction_count,
        is_archived,
    }
}

/// `recent-projects.json` as it is written.
#[derive(Serialize)]
struct RecentProjectsFile<'a> {
    version: i64,
    projects: &'a [RecentProject],
}

/// Reads the workspaces side-table (`workspaces.json`); the route layer owns the tolerant parse.
pub type ReadWorkspacesMeta = Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<WorkspacesConfig>>>;

/// The events of [`RecentProjectsService::lifecycle`].
#[derive(Clone, Default)]
pub struct RecentProjectsLifecycle {
    /// "changed", with the full list.
    pub changed: Emitter<Vec<RecentProjectSummary>>,
}

/// Daemon-owned list of recently interacted-with projects. In-memory list mirrored to `recent-projects.json` with an atomic
/// tmp+rename write and reloaded on boot: the durability model of the todo/session indexes. Server-side (not per-browser
/// localStorage) so every device sees the same list. Shared as `Rc<RecentProjectsService>`.
pub struct RecentProjectsService {
    index: Rc<RecentProjectsIndex>,
    /// The latest write of the index, for the next one to wait on.
    writes: RefCell<Promise<()>>,
    /// `<workspace>/<project>` keys behind the archive curtain, as of the last `refresh_archived()`.
    archived: RefCell<IndexSet<String>>,
    /// Workspace names archived wholesale, as of the last `refresh_archived()`.
    archived_workspaces: RefCell<IndexSet<String>>,
    pub lifecycle: RecentProjectsLifecycle,
    /// Root the `<workspace>/<project>` shape of an entry's path is measured from; read per mark, for a running daemon can move it.
    workspaces_dir: Rc<dyn Fn() -> String>,
    read_workspaces_meta: Option<ReadWorkspacesMeta>,
}

/// The list and its file.
struct RecentProjectsIndex {
    path: String,
    entries: RefCell<Vec<RecentProject>>,
    /// The index is on disk but could not be read: nothing is written over it until it is.
    unread: Cell<bool>,
    logger: Rc<dyn Logger>,
}

impl RecentProjectsIndex {
    /// See [`RecentProjectsService::load`].
    async fn load(&self) {
        let was_unread = self.unread.replace(false);
        let text = match fs::read_file_to_string(&self.path).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return,
            Err(error) => {
                self.unread.set(true);
                if !was_unread {
                    self.logger.warn(&format!("Failed to read recent projects index: {error}"));
                }
                return;
            }
        };
        let mut stored = match json::parse(&text).and_then(|value| parse_recent_projects_config(&value)) {
            Ok(config) => config.projects,
            Err(error) => return self.quarantine(&error.message(), was_unread).await,
        };
        sort::sort_by(&mut stored, by_recency);
        let counts: IndexMap<String, i64> = stored.iter().map(|entry| (entry.path.clone(), entry.interaction_count)).collect();
        let mut entries = self.entries.borrow_mut();
        for entry in entries.iter_mut() {
            entry.interaction_count += counts.get(&entry.path).copied().unwrap_or(0);
        }
        stored.retain(|entry| !entries.iter().any(|marked| marked.path == entry.path));
        entries.extend(stored);
        entries.truncate(MAX_RECENT_PROJECTS);
    }

    async fn quarantine(&self, detail: &str, was_unread: bool) {
        let aside = format!("{}.corrupt-{}", self.path, date::now_iso().replace([':', '.'], "-"));
        if fs::rename(&self.path, &aside).await.is_ok() {
            self.logger.warn(&format!("recent-projects.json did not parse ({detail}); it was moved to {aside}, and the list starts empty."));
            return;
        }
        self.unread.set(true);
        if !was_unread {
            self.logger.warn(&format!("recent-projects.json did not parse ({detail}) and could not be moved aside; recent projects are not saved."));
        }
    }

    async fn write(&self) {
        if self.unread.get() {
            self.load().await;
        }
        if self.unread.get() {
            return;
        }
        let text = format!("{}\n", json::stringify_pretty(&RecentProjectsFile { version: 1, projects: &self.entries.borrow() }, 2));
        if let Err(error) = write_file_atomic(&self.path, &text, 0o600, false, WriteFileAtomicOptions::default()).await {
            console::error(&format!("Failed to persist recent projects index {error:?}"));
        }
    }
}

impl RecentProjectsService {
    /// `logger`: `console` when `None`. Without `read_workspaces_meta` nothing is ever reported archived.
    pub fn new(
        index_path: &str,
        workspaces_dir: Rc<dyn Fn() -> String>,
        logger: Option<Rc<dyn Logger>>,
        read_workspaces_meta: Option<ReadWorkspacesMeta>,
    ) -> Self {
        Self {
            index: Rc::new(RecentProjectsIndex {
                path: index_path.to_owned(),
                entries: RefCell::default(),
                unread: Cell::new(false),
                logger: logger.unwrap_or_else(console),
            }),
            writes: RefCell::new(Promise::resolved(())),
            archived: RefCell::default(),
            archived_workspaces: RefCell::default(),
            lifecycle: RecentProjectsLifecycle::default(),
            workspaces_dir,
            read_workspaces_meta,
        }
    }

    /// Reads the index, behind the entries marked before it could be read. A missing file is the first run, one that does not parse is
    /// moved aside, and one that cannot be read or moved stays as it is, tried again before each write.
    pub async fn load(&self) {
        self.index.load().await;
    }

    /// The list as clients see it, minus entries whose directory is gone: a deleted project must not linger. Best-effort: a `stat`
    /// that fails for any reason other than "not there" keeps the entry. Prunes the persisted file (and notifies) only when
    /// something actually disappeared.
    pub async fn list(&self) -> Vec<RecentProjectSummary> {
        self.refresh_archived().await;
        let looked = self.index.entries.borrow().clone();
        let stat = |path: String| async move {
            match fs::stat(&path).await {
                Ok(stat) => stat.is_directory(),
                Err(error) => error.code() != Some("ENOENT"),
            }
        };
        let alive = rt::promise::all_settled(looked.iter().map(|entry| stat(entry.path.clone()))).await;
        // By entry, not by position: a mark or another `list()` may have changed the list during the stats.
        let gone: Vec<RecentProject> = looked.into_iter().zip(alive).filter(|(_, alive)| !alive).map(|(entry, _)| entry).collect();
        let pruned = {
            let mut entries = self.index.entries.borrow_mut();
            let before = entries.len();
            entries.retain(|entry| !gone.contains(entry));
            entries.len() < before
        };
        if pruned {
            self.persist().await;
            self.lifecycle.changed.emit(&self.decorate());
        }
        self.decorate()
    }

    /// The list as it stands, without the `list()` liveness sweep or its event. Still re-reads the side-table: a response with a
    /// curtain state from minutes ago is a hole in the archived curtain.
    pub async fn snapshot(&self) -> Vec<RecentProjectSummary> {
        self.refresh_archived().await;
        self.decorate()
    }

    /// Stamp each entry with the archive curtain state from the last `refresh_archived()`. Read once per call (not once per entry):
    /// the join is a cosmetic flag on a list of at most `MAX_RECENT_PROJECTS`, not something worth a workspaces.json read each.
    fn decorate(&self) -> Vec<RecentProjectSummary> {
        let (archived, workspaces) = (self.archived.borrow(), self.archived_workspaces.borrow());
        let decorate = |entry: &RecentProject| {
            let hidden = workspaces.contains(&entry.workspace) || archived.contains(&format!("{}/{}", entry.workspace, entry.name));
            summary_of(entry, hidden.then_some(true))
        };
        self.index.entries.borrow().iter().map(decorate).collect()
    }

    /// Rebuild the archived key set from `workspaces.json`. A project counts as archived when it is listed in its workspace's
    /// `archivedProjects` OR the whole workspace is archived: both hide it behind the same curtain in the sidebar, so a recents row
    /// must be treated the same way. Best-effort: an unreadable side-table keeps the previous set rather than un-hiding rows.
    async fn refresh_archived(&self) {
        let Some(read) = &self.read_workspaces_meta else { return };
        let Ok(meta) = read().await else { return };
        let mut projects = IndexSet::new();
        let mut workspaces = IndexSet::new();
        for workspace in &meta.workspaces {
            if workspace.is_archived {
                workspaces.insert(workspace.name.clone());
            }
            for project in &workspace.archived_projects {
                projects.insert(format!("{}/{project}", workspace.name));
            }
        }
        *self.archived.borrow_mut() = projects;
        *self.archived_workspaces.borrow_mut() = workspaces;
    }

    /// Writes run one after another, each with the list as it is when it runs.
    async fn persist(&self) {
        let (index, previous) = (self.index.clone(), self.writes.borrow().clone());
        let written = rt::spawn(async move {
            previous.await;
            index.write().await;
        });
        self.writes.replace(written.clone());
        written.await;
    }

    /// Record one interaction with `raw_path` (already sandbox-validated by the caller). `None` when the path is not a project:
    /// "nothing to record", never an error. The path is normalized (but not realpath'd) so it stays comparable to
    /// `ProjectSummary.path`, and so a trailing slash can't create a duplicate entry.
    pub async fn mark_interacted(&self, raw_path: &str) -> Option<RecentProjectSummary> {
        let described = describe_project_path(&(self.workspaces_dir)(), raw_path)?;
        let path = resolve(&[raw_path]);
        // Only real directories get in: `list()` prunes what disappears, so an
        // entry for a path that never existed (a typo'd client POST) would
        // otherwise sit at the top of the list until the next read.
        if !fs::stat(&path).await.is_ok_and(|stat| stat.is_directory()) {
            return None;
        }
        let recorded = {
            let mut entries = self.index.entries.borrow_mut();
            let count = entries.iter().find(|entry| entry.path == path).map_or(0, |entry| entry.interaction_count);
            entries.retain(|entry| entry.path != path);
            let DescribedProject { name, workspace } = described;
            let record = RecentProject { name, workspace, path, last_interacted_at: date::now_iso(), interaction_count: count + 1, key_order: Default::default() };
            let recorded = summary_of(&record, None);
            entries.insert(0, record);
            entries.truncate(MAX_RECENT_PROJECTS);
            recorded
        };
        self.persist().await;
        // Re-read the curtain before decorating: this list is broadcast to every
        // client, and archiving a project does not itself touch recents; without
        // this, a row stays un-hidden until the next `list()`.
        self.refresh_archived().await;
        let decorated = self.decorate();
        self.lifecycle.changed.emit(&decorated);
        // A `list()` meanwhile may have pruned the directory and left nothing: the interaction was recorded all the same.
        Some(decorated.into_iter().next().unwrap_or(recorded))
    }
}

#[cfg(test)]
#[path = "recent_projects_test.rs"]
mod recent_projects_test;
