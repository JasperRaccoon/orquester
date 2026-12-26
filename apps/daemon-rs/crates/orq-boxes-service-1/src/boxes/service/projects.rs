//! Port of apps/daemon/src/boxes/service/projects.ts
//!
//! Projects that run in a box (spec §8.1, §8.7, §8.11). The project row stays a directory on the host (an empty stub), so every
//! path-keyed store keeps its identity; its box record says where it really lives.
//!
//! - **Create**: the location and source are checked, the stub directory made, the record written, and setup started in the background;
//!   the route answers at once with the project (its box `provisioning`). Clone, New repo, Empty and Template all work; the clone runs in
//!   the box.
//! - **List**: box projects get their repo fields from the record (there is no local `.git`) and a `box` summary.
//! - **Delete**: the box is destroyed and confirmed gone before anything is removed; a failed destroy keeps the project
//!   (`destroy-failed`, retried by deleting again).
//! - **Archive** changes nothing here: the box keeps running.
use super::lifecycle::{BoxLifecycle, StoredBoxProject};
use super::settings::{BoxHostingAccounts, BoxSettings};
use orq_api_5::api_pkg::ProjectSummary;
use orq_config_3::config_pkg::StoredBox;
use orq_root_4::boxes::service::registry::StoreBoxRegistry;
use orq_root_4::boxes::service::store::BoxStore;
use rt::{LocalBoxFuture, Result};
use serde_json::Value;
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

/// Whether a request's `location` is a box location (`kind: "box"`); nothing else of it is checked.
pub fn is_box_location(location: &Value) -> bool {
    location.get("kind").and_then(Value::as_str) == Some("box")
}

/// The box side of the project routes.
pub struct BoxProjects {
    deps: BoxProjectsDeps,
}
impl BoxProjects {
    pub fn new(deps: BoxProjectsDeps) -> Rc<Self> {
        Rc::new(Self { deps })
    }

    /// Check the request, make the stub directory and the record, and start setup in the background.
    pub async fn create(&self, input: CreateBoxProjectInput) -> Result<ProjectSummary> {
        todo!()
    }

    /// `listProjects` rows with their box: repo fields from the record, and the `box` summary.
    pub fn decorate(&self, projects: Vec<ProjectSummary>) -> Vec<ProjectSummary> {
        todo!()
    }

    /// Before a project's directory is removed: destroy its box and wait until the provider confirms. Fails (keep the project) when it
    /// cannot.
    pub async fn before_delete(&self, project_path: &str) -> Result<()> {
        todo!()
    }

    /// After the project's directory is gone: the record stays (costs) but no longer owns the path.
    pub async fn after_delete(&self, project_path: &str) -> Result<()> {
        todo!()
    }

    /// Before a whole workspace is removed: destroy every box of its projects. Fails (keep the workspace) when any destroy does.
    pub async fn before_workspace_delete(&self, workspace_dir: &str) -> Result<()> {
        todo!()
    }

    /// After the workspace's directory is gone: as [`Self::after_delete`] for each of its projects.
    pub async fn after_workspace_delete(&self, workspace_dir: &str) -> Result<()> {
        todo!()
    }
}
