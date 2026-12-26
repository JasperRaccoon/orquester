//! Port of apps/daemon/src/workflows/triggers/repo-resolve.ts
//!
//! Automated workflows: which repository a git trigger watches, and with which account (spec §6.2).
//!
//!   repo.kind "url"      → the URL as given, its `account_id` (none = a public repository).
//!   repo.kind "project"  → an existing project: its `origin` URL (credentials stripped by `GitService::remote_url`) + its workspace's
//!                          `git_account_id`; a temp workflow: its clone URL + that workspace's account; a temp workflow that starts
//!                          empty has no repository → `None`.
use async_trait::async_trait;
use orq_api_5::api_pkg::Workflow;
use orq_config_3::config_pkg::{GitRepoRef, WorkflowProject, WorkflowProjectSource, WorkspaceMeta};
use orq_root_3::git::GitService;
use rt::{LocalBoxFuture, Result, path, str16};
use std::rc::Rc;

/// A repository to watch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRepo {
    pub url: String,
    pub account_id: Option<String>,
}

/// Which repository a trigger of this workflow watches; `None` when it has none.
pub type ResolveRepo = Rc<dyn Fn(Rc<Workflow>, GitRepoRef) -> LocalBoxFuture<'static, Result<Option<ResolvedRepo>>>>;

/// `Pick<GitService, "remoteUrl">`: [`RepoResolverDeps::git`].
#[async_trait(?Send)]
pub trait RepoGit {
    /// The URL of `cwd`'s `origin`, without credentials.
    async fn remote_url(&self, cwd: &str) -> Result<Option<String>>;
}
#[async_trait(?Send)]
impl RepoGit for GitService {
    async fn remote_url(&self, cwd: &str) -> Result<Option<String>> {
        GitService::remote_url(self, cwd, None).await
    }
}

/// The `workspaces.json` side-table entry of a workspace, by its NAME, or `None`. Only `git_account_id` is read.
pub type ReadWorkspaceMeta = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<Option<WorkspaceMeta>>>>;

/// What [`create_repo_resolver`] takes.
#[derive(Clone)]
pub struct RepoResolverDeps {
    pub git: Rc<dyn RepoGit>,
    pub read_workspace_meta: ReadWorkspaceMeta,
    /// `<appdir>/workspaces`, read at every use (`PUT /api/config/daemon` moves it in place). A plain string of TS is `Rc::new(|| dir.into())`.
    pub workspaces_dir: Rc<dyn Fn() -> String>,
}

/// `<workspaces_dir>/<ws>/<project>` → `<ws>`; `None` for any other shape.
fn workspace_of_project(workspaces_dir: &str, project_path: &str) -> Option<String> {
    let rel = path::relative(workspaces_dir, project_path);
    if rel.is_empty() || rel.starts_with("..") || path::is_absolute(&rel) {
        return None;
    }
    let parts: Vec<&str> = rel.split(path::SEP).filter(|part| !part.is_empty()).collect();
    match parts[..] {
        [workspace, _] if parts.iter().all(|part| !matches!(*part, "." | "..")) => Some(workspace.to_owned()),
        _ => None,
    }
}

async fn account_of(deps: &RepoResolverDeps, workspace: &str) -> Option<String> {
    let meta = (deps.read_workspace_meta)(workspace.to_owned()).await.ok()??;
    meta.git_account_id
}

/// `url` trimmed; `None` when that leaves nothing.
fn trimmed(url: &str) -> Option<String> {
    Some(str16::trim(url)).filter(|url| !url.is_empty()).map(str::to_owned)
}

async fn resolve(deps: &RepoResolverDeps, workflow: &Workflow, repo: GitRepoRef) -> Option<ResolvedRepo> {
    if let GitRepoRef::Url { url, account_id, .. } = repo {
        return Some(ResolvedRepo { url: trimmed(&url)?, account_id });
    }
    match &workflow.project {
        WorkflowProject::Existing { project_path, .. } => {
            let workspace = workspace_of_project(&(deps.workspaces_dir)(), project_path)?;
            let url = deps.git.remote_url(project_path).await.ok().flatten().filter(|url| !url.is_empty())?;
            Some(ResolvedRepo { url, account_id: account_of(deps, &workspace).await })
        }
        WorkflowProject::Temp { source: WorkflowProjectSource::Empty { .. }, .. } => None,
        WorkflowProject::Temp { workspace, source: WorkflowProjectSource::Clone { url, .. }, .. } => {
            Some(ResolvedRepo { url: trimmed(url)?, account_id: account_of(deps, workspace).await })
        }
    }
}

/// The resolver over these deps. It never fails: a project or a workspace that cannot be read has no URL or no account.
pub fn create_repo_resolver(deps: RepoResolverDeps) -> ResolveRepo {
    Rc::new(move |workflow, repo| {
        let deps = deps.clone();
        Box::pin(async move { Ok(resolve(&deps, &workflow, repo).await) })
    })
}

#[cfg(test)]
#[path = "repo_resolve_test.rs"]
mod repo_resolve_test;
