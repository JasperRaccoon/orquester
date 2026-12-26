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
use orq_config_3::config_pkg::{GitRepoRef, WorkspaceMeta};
use orq_root_3::git::GitService;
use rt::{LocalBoxFuture, Result};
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

/// The resolver over these deps. It never fails: a project or a workspace that cannot be read has no URL or no account.
pub fn create_repo_resolver(deps: RepoResolverDeps) -> ResolveRepo {
    todo!()
}
