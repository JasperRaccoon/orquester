//! Port of apps/daemon/src/recent-projects.ts
use indexmap::IndexSet;
use orq_api_5::api_pkg::RecentProjectSummary;
use orq_config_3::config_pkg::{RecentProject, WorkspacesConfig};
use rt::LocalBoxFuture;
use rt::console::{Logger, console};
use rt::events::Emitter;
use std::cell::RefCell;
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
    todo!("{workspaces_dir} {path}")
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
    entries: RefCell<Vec<RecentProject>>,
    /// `<workspace>/<project>` keys behind the archive curtain, as of the last `list()`.
    archived: RefCell<IndexSet<String>>,
    /// Workspace names archived wholesale, as of the last `list()`.
    archived_workspaces: RefCell<IndexSet<String>>,
    pub lifecycle: RecentProjectsLifecycle,
    index_path: String,
    /// Root the `<workspace>/<project>` shape of an entry's path is measured from.
    workspaces_dir: String,
    logger: Rc<dyn Logger>,
    read_workspaces_meta: Option<ReadWorkspacesMeta>,
}

impl RecentProjectsService {
    /// `logger`: `console` when `None`. Without `read_workspaces_meta` nothing is ever reported archived.
    pub fn new(index_path: &str, workspaces_dir: &str, logger: Option<Rc<dyn Logger>>, read_workspaces_meta: Option<ReadWorkspacesMeta>) -> Self {
        Self {
            entries: RefCell::default(),
            archived: RefCell::default(),
            archived_workspaces: RefCell::default(),
            lifecycle: RecentProjectsLifecycle::default(),
            index_path: index_path.to_owned(),
            workspaces_dir: workspaces_dir.to_owned(),
            logger: logger.unwrap_or_else(console),
            read_workspaces_meta,
        }
    }

    /// Reads the file. A corrupt or unreadable one leaves the list empty (warned about) and is NOT overwritten.
    pub async fn load(&self) {
        todo!()
    }

    /// The list as clients see it, minus entries whose directory is gone: a deleted project must not linger. Best-effort: a `stat`
    /// that fails for any reason other than "not there" keeps the entry. Prunes the persisted file (and notifies) only when
    /// something actually disappeared.
    pub async fn list(&self) -> Vec<RecentProjectSummary> {
        todo!()
    }

    /// The list as it stands, without the `list()` liveness sweep or its event. Still re-reads the side-table: a response with a
    /// curtain state from minutes ago is a hole in the archived curtain.
    pub async fn snapshot(&self) -> Vec<RecentProjectSummary> {
        todo!()
    }

    /// Record one interaction with `raw_path` (already sandbox-validated by the caller). `None` when the path is not a project:
    /// "nothing to record", never an error. The path is normalized (but not realpath'd) so it stays comparable to
    /// `ProjectSummary.path`, and so a trailing slash can't create a duplicate entry.
    pub async fn mark_interacted(&self, raw_path: &str) -> Option<RecentProjectSummary> {
        todo!("{raw_path}")
    }
}
