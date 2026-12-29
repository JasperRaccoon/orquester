//! Port of apps/daemon/src/boxes/service/projects.ts
//!
//! Projects that run in a box. The project row stays a directory on the host (an empty stub), so every
//! path-keyed store keeps its identity; its box record says where it really lives.
//!
//! - **Create**: the location and source are checked, the stub directory made, the record written, and setup started in the background;
//!   the route answers at once with the project (its box `provisioning`). Clone, New repo, Empty and Template all work; the clone runs in
//!   the box.
//! - **List**: box projects get their repo fields from the record (there is no local `.git`) and a `box` summary.
//! - **Delete**: the box is destroyed and confirmed gone before anything is removed; a failed destroy keeps the project
//!   (`destroy-failed`, retried by deleting again).
//! - **Archive** changes nothing here: the box keeps running.
use super::lifecycle::{BoxLifecycle, CreateBoxSpec, GIT_ACCOUNT_ID, StoredBoxProject};
use super::placement::{PlacementRequest, resolve_placement};
use super::settings::{BoxHostingAccounts, BoxSettings, CreateBoxRepoOptions};
use indexmap::IndexSet;
use orq_api_5::api_pkg::{BoxDestroyedReason, BoxErrorCode, BoxProviderId, BoxPurpose, ProjectSummary, RepoVisibility, project_box_info};
use orq_config_3::config_pkg::{StoredBox, is_valid_name};
use orq_root_3::workflows::git_remote::{clone_ref_problem, strip_url_credentials};
use orq_root_4::boxes::service::errors::BoxError;
use orq_root_4::boxes::service::registry::{PROJECT_DELETED_FIELD, StoreBoxRegistry, project_deleted};
use orq_root_4::boxes::service::store::BoxStore;
use orq_root_5::repo_id::{normalize_git_url, remote_repo_fields};
use rt::fs::{self, MkdirOptions};
use rt::path::{join, resolve};
use rt::{Error, LocalBoxFuture, Result, date, promise, re, str16};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

const MAX_TEMPLATE_COMMAND: usize = 4096;

/// What [`BoxProjects::create`] makes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CreateBoxProjectInput {
    pub workspace: String,
    /// `<workspacesDir>/<workspace>`.
    pub workspace_dir: String,
    /// The request body as sent: a `CreateProjectRequest`, checked here field by field.
    pub body: Value,
    /// The workspace's bound Git hosting account (clone, New repo, the box's git identity).
    pub git_account_id: Option<String>,
}

/// `(box id, project)`: places the project on one of the owner's own machines (`provider: "byo"`, the size is the machine's id).
pub type LeaseMachine = Rc<dyn Fn(String, StoredBoxProject) -> LocalBoxFuture<'static, Result<Rc<StoredBox>>>>;

/// What [`BoxProjects`] uses.
#[derive(Clone)]
pub struct BoxProjectsDeps {
    pub store: Rc<BoxStore>,
    pub registry: Rc<StoreBoxRegistry>,
    pub lifecycle: Rc<BoxLifecycle>,
    pub settings: Rc<BoxSettings>,
    pub accounts: Rc<dyn BoxHostingAccounts>,
    pub enabled: Rc<dyn Fn() -> bool>,
    /// Epoch ms.
    pub now: Rc<dyn Fn() -> i64>,
    pub lease_machine: LeaseMachine,
}

fn invalid(message: impl Into<String>) -> Error {
    BoxError::new(400, BoxErrorCode::BoxInvalidRequest, message).into()
}

/// [`invalid`] for a name that is taken.
fn conflict(message: impl Into<String>) -> Error {
    BoxError::new(409, BoxErrorCode::BoxInvalidRequest, message).into()
}

/// Whether a request's `location` is a box location (`kind: "box"`); nothing else of it is checked.
pub fn is_box_location(location: &Value) -> bool {
    location.get("kind").and_then(Value::as_str) == Some("box")
}

/// The box side of the project routes.
pub struct BoxProjects {
    deps: BoxProjectsDeps,
    /// The paths of creates in progress: their records are written only at the end.
    creating: RefCell<IndexSet<String>>,
}
/// Holds a path in [`BoxProjects::creating`] until its create ends.
struct Creating<'a> {
    paths: &'a RefCell<IndexSet<String>>,
    path: &'a str,
}
impl Drop for Creating<'_> {
    fn drop(&mut self) {
        self.paths.borrow_mut().shift_remove(self.path);
    }
}
impl BoxProjects {
    pub fn new(deps: BoxProjectsDeps) -> Rc<Self> {
        Rc::new(Self { deps, creating: RefCell::default() })
    }

    /// Check the request, make the stub directory and the record, and start setup in the background.
    pub async fn create(&self, input: CreateBoxProjectInput) -> Result<ProjectSummary> {
        if !(self.deps.enabled)() {
            let message = "Turn on Ephemeral AI VMs in Settings → Plugins to create projects in boxes.";
            return Err(BoxError::new(409, BoxErrorCode::BoxesDisabled, message).into());
        }
        let CreateBoxProjectInput { workspace, workspace_dir, body, git_account_id } = input;
        let text = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_owned);
        let Some(location) = body.get("location").filter(|location| is_box_location(location)) else {
            return Err(invalid("`location` must be a box location."));
        };
        let asked = |key: &str| location.get(key).cloned().unwrap_or_default();
        let request = PlacementRequest {
            kind: asked("boxKind"),
            provider: asked("provider"),
            size: asked("size"),
            region: asked("region"),
            image: asked("image"),
            lifetime_minutes: asked("lifetimeMinutes"),
            explicit: true,
            lifetime_required: false,
        };
        let placement = resolve_placement(&self.deps.settings, &request).await?;

        let source = match body.get("source") {
            None | Some(Value::Null) => "empty",
            Some(source) => source.as_str().unwrap_or_default(),
        };
        let name: Option<String>;
        let mut url: Option<String> = None;
        let mut ref_: Option<String> = None;
        let mut template_command: Option<String> = None;
        let account_id = git_account_id.filter(|id| !id.is_empty());
        let require_account = || account_id.as_deref().ok_or_else(|| invalid("This workspace has no linked git account."));
        match source {
            "empty" => {
                name = text("name");
                // The Template tab's command (`CreateProjectRequest.templateCommand`), run in the box's first terminal once it is ready.
                if let Some(command) = body.get("templateCommand") {
                    let one_line = |command: &&str| {
                        !str16::trim(command).is_empty() && str16::len(command) <= MAX_TEMPLATE_COMMAND && !re!(r"[\u0000-\u001f\u007f]").test(command)
                    };
                    let Some(command) = command.as_str().filter(one_line) else {
                        return Err(invalid(format!("`templateCommand` must be one line of at most {MAX_TEMPLATE_COMMAND} characters.")));
                    };
                    template_command = Some(command.to_owned());
                }
            }
            "clone" => {
                let typed = body.get("url").and_then(Value::as_str).map(str16::trim).filter(|url| !url.is_empty());
                let Some(typed) = typed else { return Err(invalid("A repository URL is required.")) };
                let named = text("name");
                if body.get("name").is_some() && !named.as_deref().is_some_and(is_valid_name) {
                    return Err(invalid("Invalid name."));
                }
                if let Some(asked) = body.get("ref") {
                    if let Some(problem) = clone_ref_problem(asked) {
                        return Err(invalid(problem));
                    }
                    ref_ = text("ref");
                }
                let resolved = self.deps.accounts.resolve_clone(require_account()?, typed).await?;
                url = Some(resolved.url);
                name = Some(named.unwrap_or(resolved.name));
            }
            "create" => {
                require_account()?;
                name = text("name");
            }
            _ => return Err(invalid("Unknown project source.")),
        }
        let Some(name) = name.filter(|name| is_valid_name(name)) else { return Err(invalid("Invalid name.")) };

        let path = join(&[&workspace_dir, &name]);
        if !self.creating.borrow_mut().insert(path.clone()) {
            return Err(conflict(format!("\"{name}\" is already being created.")));
        }
        let reserved = path.clone();
        let _creating = Creating { paths: &self.creating, path: &reserved };
        let empty = match fs::readdir(&path).await {
            Ok(occupants) => occupants.is_empty(),
            Err(error) => error.code() == Some("ENOENT"),
        };
        if !empty {
            return Err(conflict(format!("\"{name}\" already exists and is not empty.")));
        }
        if self.exact(&path).is_some_and(|existing| existing.state != "destroyed") {
            return Err(conflict(format!("\"{name}\" already has a box.")));
        }

        if source == "create" {
            let options = CreateBoxRepoOptions {
                owner: text("owner").unwrap_or_default(),
                name: name.clone(),
                // Only an explicit "public" makes the code public.
                visibility: if text("visibility").as_deref() == Some("public") { RepoVisibility::Public } else { RepoVisibility::Private },
                description: text("description").filter(|description| !description.is_empty()),
            };
            url = Some(self.deps.accounts.create_repo(require_account()?, options).await?);
        }

        let remote_url = url.map(|url| strip_url_credentials(str16::trim(&url))).filter(|url| !url.is_empty());
        let remote = remote_url.as_deref().and_then(remote_repo_fields);
        let repo_id = remote_url.as_deref().and_then(normalize_git_url).filter(|id| !id.is_empty());
        let (clone_url, repo_key, repo_name) = match remote {
            Some(remote) => (Some(remote.clone_url), Some(remote.repo_key), Some(remote.repo_name)),
            None => (None, None, None),
        };
        let mut project = StoredBoxProject {
            workspace: workspace.clone(),
            name: name.clone(),
            path: path.clone(),
            source: Some(if template_command.is_some() { "template" } else { source }.into()),
            remote_url,
            clone_url: clone_url.clone(),
            repo_key: repo_key.clone(),
            repo_name: repo_name.clone(),
            repo_id: repo_id.clone(),
            r#ref: ref_,
            template_command,
            ..Default::default()
        };
        if let Some(account_id) = &account_id {
            project.extra.insert(GIT_ACCOUNT_ID.into(), account_id.as_str().into());
        }

        fs::mkdir(&path, MkdirOptions::RECURSIVE).await?;
        let created = if placement.adapter.id() == BoxProviderId::Byo {
            (self.deps.lease_machine)(placement.size.id, project).await
        } else {
            let spec = CreateBoxSpec {
                purpose: BoxPurpose::Project,
                kind: placement.kind,
                provider: placement.adapter.id(),
                size: placement.size.id,
                size_label: placement.size.label,
                region: placement.region.id,
                region_label: placement.region.label,
                image: placement.image,
                hourly_usd: placement.size.hourly_usd,
                lifetime_minutes: placement.lifetime_minutes,
                project: Some(project),
                thread_id: None,
                purpose_note: None,
            };
            self.deps.lifecycle.create(spec).await
        };
        let record = match created {
            Ok(record) => record,
            Err(error) => {
                // The directory was empty or not there: the stub goes again.
                let _ = fs::rmdir(&path).await;
                return Err(error);
            }
        };
        let summary = self.deps.registry.summarize(&record);
        Ok(ProjectSummary {
            name,
            workspace,
            path,
            is_archived: Some(false),
            repo_id,
            repo_key,
            repo_name,
            clone_url,
            r#box: summary.as_ref().map(project_box_info),
            ..Default::default()
        })
    }

    /// `listProjects` rows with their box: repo fields from the record, and the `box` summary.
    pub fn decorate(&self, projects: Vec<ProjectSummary>) -> Vec<ProjectSummary> {
        let decorate = |mut project: ProjectSummary| {
            let Some(record) = self.exact(&project.path) else { return project };
            let Some(summary) = self.deps.registry.summarize(&record) else { return project };
            if let Some(stored) = record.project.iter().flatten().next() {
                if stored.repo_id.is_some() {
                    project.repo_id = stored.repo_id.clone();
                }
                let filled = |field: &Option<String>| field.clone().filter(|text| !text.is_empty());
                if let (Some(repo_key), Some(repo_name), Some(clone_url)) = (filled(&stored.repo_key), filled(&stored.repo_name), filled(&stored.clone_url)) {
                    project.repo_key = Some(repo_key);
                    project.repo_name = Some(repo_name);
                    project.clone_url = Some(clone_url);
                }
            }
            project.r#box = Some(project_box_info(&summary));
            project
        };
        projects.into_iter().map(decorate).collect()
    }

    /// Before a project's directory is removed: destroy its box and wait until the provider confirms. Fails (keep the project) when it
    /// cannot.
    pub async fn before_delete(&self, project_path: &str) -> Result<()> {
        for record in self.claiming(project_path) {
            if record.state != "destroyed" {
                self.deps.lifecycle.destroy(&record.id, BoxDestroyedReason::Deleted, None).await?;
            }
        }
        Ok(())
    }

    /// After the project's directory is gone: its records stay (costs) but none owns the path any more.
    pub async fn after_delete(&self, project_path: &str) -> Result<()> {
        self.mark_deleted(self.claiming(project_path)).await
    }

    /// Before a whole workspace is removed: destroy every box of its projects. Fails (keep the workspace) when any destroy does.
    pub async fn before_workspace_delete(&self, workspace_dir: &str) -> Result<()> {
        let records = self.under_workspace(workspace_dir).into_iter().filter(|record| record.state != "destroyed");
        let destroys: Vec<_> = records.map(|record| self.deps.lifecycle.destroy(&record.id, BoxDestroyedReason::Deleted, None)).collect();
        let failed: Vec<Error> = promise::all_settled(destroys).await.into_iter().filter_map(Result::err).collect();
        let Some(first) = failed.first() else { return Ok(()) };
        let plural = if failed.len() == 1 { "" } else { "es" };
        let message = format!("Could not destroy {} box{plural} of this workspace; it was kept. {}", failed.len(), first.message());
        Err(BoxError::new(502, BoxErrorCode::BoxProviderError, str16::trim(&message)).into())
    }

    /// After the workspace's directory is gone: as [`Self::after_delete`] for each of its projects.
    pub async fn after_workspace_delete(&self, workspace_dir: &str) -> Result<()> {
        self.mark_deleted(self.under_workspace(workspace_dir)).await
    }

    async fn mark_deleted(&self, records: Vec<Rc<StoredBox>>) -> Result<()> {
        let at = date::iso((self.deps.now)());
        for record in records {
            let at = at.clone();
            let mark = move |next: &mut StoredBox| {
                next.extra.insert(PROJECT_DELETED_FIELD.into(), at.into());
                Ok(())
            };
            self.deps.store.update(&record.id, mark).await?;
        }
        Ok(())
    }

    /// The record of the project at exactly `project_path`.
    fn exact(&self, project_path: &str) -> Option<Rc<StoredBox>> {
        let record = self.deps.registry.project_record(project_path)?;
        let path = &record.project.as_ref()?.as_ref()?.path;
        (resolve(&[path]) == resolve(&[project_path])).then_some(record)
    }

    /// Every record that names the project's path: the newest owns it, an older one is a box it had before.
    fn claiming(&self, project_path: &str) -> Vec<Rc<StoredBox>> {
        let path = resolve(&[project_path]);
        self.records_at(|root| root == path)
    }

    fn under_workspace(&self, workspace_dir: &str) -> Vec<Rc<StoredBox>> {
        let root = format!("{}/", resolve(&[workspace_dir]));
        self.records_at(|path| path.starts_with(&root))
    }

    fn records_at(&self, matches: impl Fn(&str) -> bool) -> Vec<Rc<StoredBox>> {
        let at = |record: &StoredBox| record.project.iter().flatten().any(|project| matches(&resolve(&[&project.path])));
        let records = self.deps.store.list().into_iter();
        records.filter(|record| record.purpose == "project" && !project_deleted(record) && at(record)).collect()
    }
}
