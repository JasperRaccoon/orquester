//! Port of apps/daemon/src/workflows/projects.ts
//!
//! Automated workflows: the projects a run works in (spec §5.10). Existing projects resolve by the MCP's rule
//! (`resolve_project`: `<workspacesDir>/<ws>/<project>`, realpath inside fsRoot, an existing directory). Temporary projects are
//! made and removed through the daemon's OWN routes (`POST/DELETE /api/workspaces/:ws/projects…`, in-process over
//! [`DaemonApi`]), so every gate a user meets applies: the workspace's git account for a clone, the non-empty-directory
//! refusal, the tab cascade on delete.
use super::contracts::{CreateTempProject, ProjectContext, ProjectOps, TempProjectSource};
use async_trait::async_trait;
use orq_api_5::api_pkg::{GitFileChange, GitFileStatus, GitStatusResponse};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_1::mcp::errors::daemon_error;
use orq_mcp_2::mcp::addressing::{AddressingRoots, ProjectRef, project_names_for, resolve_project};
use rt::uri::encode_uri_component;
use rt::{Error, Result, str16};
use serde_json::{Map, Value, json};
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

fn status_letter(status: GitFileStatus) -> &'static str {
    match status {
        GitFileStatus::Modified => "M",
        GitFileStatus::Added => "A",
        GitFileStatus::Deleted => "D",
        GitFileStatus::Renamed => "R",
        GitFileStatus::Copied => "C",
        GitFileStatus::Typechange => "T",
        GitFileStatus::Untracked => "?",
        GitFileStatus::Conflicted => "U",
    }
}

/// `git status --short`-style lines from the daemon's parsed status.
fn short_status_lines(status: &GitStatusResponse) -> Vec<String> {
    let line = |file: &GitFileChange| {
        let letter = status_letter(file.status);
        let xy = match file.status {
            GitFileStatus::Untracked => "??".to_owned(),
            GitFileStatus::Conflicted => "UU".to_owned(),
            _ => format!("{}{}", if file.staged { letter } else { " " }, if file.unstaged { letter } else { " " }),
        };
        match file.old_path.as_deref() {
            Some(old_path) if !old_path.is_empty() => format!("{xy} {old_path} -> {}", file.path),
            _ => format!("{xy} {}", file.path),
        }
    };
    status.files.iter().map(line).collect()
}

/// `git status --short`-style text of `path` within `max_bytes` (a line count past the cap): the handoffs' summary of the working
/// tree, which a workflow agent's failover and a chat continued in another agent read alike.
pub async fn read_git_status_short(git: &(impl GitStatusReader + ?Sized), path: &str, max_bytes: i64) -> Result<String> {
    let status = git.status(path).await?;
    if !status.is_repo {
        return Ok("(not a git repository)".into());
    }
    let lines = short_status_lines(&status);
    if lines.is_empty() {
        return Ok("(no changes)".into());
    }
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        if (out.len() + line.len() + 1) as i64 > max_bytes - 40 {
            out.push_str(&format!("… ({} more)\n", lines.len() - index));
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    Ok(str16::trim_end(&out).to_owned())
}

/// `createProjectOps`'s object.
struct DaemonProjectOps {
    deps: ProjectOpsDeps,
}

impl DaemonProjectOps {
    fn api(&self) -> Result<Rc<dyn DaemonApi>> {
        (self.deps.api)().ok_or_else(|| Error::new("The daemon API is not attached yet."))
    }
}

fn refused(response: &DaemonResponse) -> Error {
    let error = daemon_error(response, None);
    Error::new(format!("{}: {}", error.code, error.message))
}

#[async_trait(?Send)]
impl ProjectOps for DaemonProjectOps {
    async fn resolve_existing(&self, project_path: &str) -> Result<Option<ProjectContext>> {
        Ok(match resolve_project(&self.deps, project_path, None).await {
            Ok(ProjectRef { workspace: Some(workspace), name: Some(name), path }) => Some(ProjectContext { path, name, workspace, temp: false }),
            _ => None,
        })
    }
    async fn create_temp(&self, input: CreateTempProject) -> Result<ProjectContext> {
        let body = match &input.source {
            TempProjectSource::Clone { url, r#ref } => {
                let mut body = Map::new();
                body.insert("source".into(), "clone".into());
                body.insert("name".into(), input.name.as_str().into());
                body.insert("url".into(), url.as_str().into());
                if let Some(r#ref) = r#ref {
                    body.insert("ref".into(), r#ref.as_str().into());
                }
                // A workflow waits on nobody: bounded, prompt-free (the dialog's clone is neither).
                body.insert("unattended".into(), true.into());
                Value::Object(body)
            }
            TempProjectSource::Empty => json!({ "source": "empty", "name": input.name }),
        };
        let path = format!("/api/workspaces/{}/projects", encode_uri_component(&input.workspace));
        let options = DaemonRequestOptions { body: Some(body), ..Default::default() };
        let response = self.api()?.request(DaemonMethod::Post, &path, options).await?;
        if response.status >= 400 {
            return Err(refused(&response));
        }
        // Only `path` is checked: a missing name or workspace is read as "".
        let text = |key: &str| response.body.get(key).and_then(Value::as_str).map(str::to_owned);
        let path = text("path").ok_or_else(|| Error::new("The daemon did not say where the project was created."))?;
        Ok(ProjectContext { path, name: text("name").unwrap_or_default(), workspace: text("workspace").unwrap_or_default(), temp: true })
    }
    async fn delete_project(&self, path: &str) -> Result<()> {
        let names = project_names_for(path, &AddressingRoots::workspaces_dir(&self.deps));
        let (Some(workspace), Some(name)) = (&names.workspace, &names.name) else {
            return Err(Error::new(format!("\"{path}\" is not a project.")));
        };
        let route = format!("/api/workspaces/{}/projects/{}", encode_uri_component(workspace), encode_uri_component(name));
        let response = self.api()?.request(DaemonMethod::Delete, &route, DaemonRequestOptions::default()).await?;
        // 404: already gone (or never made): the goal is reached.
        if response.status >= 400 && response.status != 404 {
            return Err(refused(&response));
        }
        Ok(())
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

#[cfg(test)]
#[path = "projects_test.rs"]
mod projects_test;
