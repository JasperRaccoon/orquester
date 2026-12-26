//! Port of apps/daemon/src/workflows/projects.ts
//!
//! Automated workflows: the projects a run works in (spec §5.10). Existing projects resolve by the MCP's rule
//! (`resolve_project`: `<workspacesDir>/<ws>/<project>`, realpath inside fsRoot, an existing directory). Temporary projects are
//! made and removed through the daemon's OWN routes (`POST/DELETE /api/workspaces/:ws/projects…`, in-process over
//! [`DaemonApi`]), so every gate a user meets applies: the workspace's git account for a clone, the non-empty-directory
//! refusal, the tab cascade on delete.
use super::contracts::{CreateTempProject, ProjectContext, ProjectOps};
use async_trait::async_trait;
use orq_api_5::api_pkg::GitStatusResponse;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_2::mcp::addressing::AddressingRoots;
use rt::Result;
use std::rc::Rc;

/// `Pick<GitService, "status">`.
#[async_trait(?Send)]
pub trait GitStatusReader {
    async fn status(&self, cwd: &str) -> Result<GitStatusResponse>;
}

/// `Pick<GitService, "status" | "currentBranch">`: [`ProjectOpsDeps::git`].
#[async_trait(?Send)]
pub trait ProjectGit: GitStatusReader {
    /// `None`: no branch (detached, no repository).
    async fn current_branch(&self, cwd: &str) -> Result<Option<String>>;
}

/// What [`create_project_ops`] runs on.
#[derive(Clone)]
pub struct ProjectOpsDeps {
    /// The daemon's own client, read at every use (bound late: the unix app is built after the services); `None` until then.
    pub api: Rc<dyn Fn() -> Option<Rc<dyn DaemonApi>>>,
    pub git: Rc<dyn ProjectGit>,
    /// Read at every use: `PUT /api/config/daemon` moves both roots in place.
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    pub fs_root: Rc<dyn Fn() -> String>,
}

impl AddressingRoots for ProjectOpsDeps {
    fn fs_root(&self) -> String {
        (self.fs_root)()
    }
    fn workspaces_dir(&self) -> String {
        (self.workspaces_dir)()
    }
}

/// `git status --short`-style text of `path` within `max_bytes` (a line count past the cap): the handoffs' summary of the working
/// tree, which a workflow agent's failover and a chat continued in another agent read alike.
pub async fn read_git_status_short(git: &(impl GitStatusReader + ?Sized), path: &str, max_bytes: i64) -> Result<String> {
    let status = git.status(path).await?;
    todo!("{} {max_bytes}", status.is_repo)
}

/// `createProjectOps`'s object.
struct DaemonProjectOps {
    deps: ProjectOpsDeps,
}

#[async_trait(?Send)]
impl ProjectOps for DaemonProjectOps {
    async fn resolve_existing(&self, project_path: &str) -> Result<Option<ProjectContext>> {
        todo!("{project_path}")
    }
    async fn create_temp(&self, input: CreateTempProject) -> Result<ProjectContext> {
        todo!("{}", input.name)
    }
    async fn delete_project(&self, path: &str) -> Result<()> {
        todo!("{path}")
    }
    fn temp_path_for(&self, workspace: &str, name: &str) -> String {
        rt::path::join(&[&AddressingRoots::workspaces_dir(&self.deps), workspace, name])
    }
    async fn git_status_short(&self, path: &str, max_bytes: i64) -> Result<String> {
        read_git_status_short(&*self.deps.git, path, max_bytes).await
    }
    async fn current_branch(&self, path: &str) -> Result<Option<String>> {
        self.deps.git.current_branch(path).await
    }
}

/// The projects over the daemon's routes and git.
pub fn create_project_ops(deps: ProjectOpsDeps) -> Rc<dyn ProjectOps> {
    Rc::new(DaemonProjectOps { deps })
}
