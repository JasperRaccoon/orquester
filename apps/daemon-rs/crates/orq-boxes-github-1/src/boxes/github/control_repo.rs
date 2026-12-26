//! Port of apps/daemon/src/boxes/github/control-repo.ts
//!
//! The Blacksmith control repo (spec §11.2), over the GitHub REST API with a Git hosting account's token (a classic PAT with `repo` +
//! `workflow`; the caller reads it from the accounts store: nothing here touches files). The token is sent only to api.github.com
//! and never appears in errors.
//!
//! Setup: [`check_github_account`] → [`detect_blacksmith_app`] → [`ensure_control_repo`] → [`ensure_control_workflows`] →
//! [`wait_workflow_ready`]. Boxes: [`ensure_control_workflows`] (each create: a changed template is re-committed),
//! [`dispatch_box_run`], [`get_run`], [`get_run_jobs`], [`cancel_run`] / [`force_cancel_run`], [`list_recent_runs`]. Device caches:
//! [`dispatch_workflow_run`].
//!
//! It calls the global `rt::fetch` (through `provider_request`): tests replace that one with `FakeGithub::fetch`.
use super::workflow_template::{BlacksmithWorkflowInputs, BlacksmithWorkflowOptions};
use indexmap::IndexMap;
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::{ErrorClass, Result};
use std::borrow::Cow;
use std::fmt::Display;

const PROVIDER: &str = "GitHub";
const DEFAULT_API: &str = "https://api.github.com";

pub const BLACKSMITH_APP_SLUG: &str = "blacksmith-sh";
pub const BLACKSMITH_APP_INSTALL_URL: &str = "https://github.com/apps/blacksmith-sh/installations/new";
/// Scopes the classic token needs: create the private repo, commit a workflow file, dispatch and cancel runs.
const REQUIRED_GITHUB_SCOPES: &[&str] = &["repo", "workflow"];

/// TS `ProviderCallOptions & { token, apiUrl? }`. Not `Debug`: it holds the token.
#[derive(Clone)]
pub struct GithubCallOptions {
    pub signal: AbortSignal,
    pub token: String,
    /// Default https://api.github.com (GitHub Enterprise: `https://host/api/v3`).
    pub api_url: Option<String>,
}

/// A poll's deadline passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubPollTimeoutError {
    pub message: String,
}
impl GithubPollTimeoutError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for GithubPollTimeoutError {
    fn name(&self) -> Cow<'static, str> {
        "GithubPollTimeoutError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

// Account checks

rt::string_enum! {
    /// An account's role in an org.
    pub enum GithubOrgRole { Admin = "admin", Member = "member" }
}
rt::string_enum! {
    pub enum GithubMembershipState {
        Active = "active",
        /// Invited but not accepted yet.
        Pending = "pending",
    }
}

/// What [`check_github_account`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubAccountCheck {
    pub login: String,
    /// From `X-OAuth-Scopes`; `None` for tokens that report none (fine-grained tokens, apps).
    pub scopes: Option<Vec<String>>,
    /// Required scopes the token lacks (all of them when `scopes` is `None`).
    pub missing_scopes: Vec<String>,
    /// The account's role in the org; `None` when it is not a member.
    pub org_role: Option<GithubOrgRole>,
    pub membership_state: Option<GithubMembershipState>,
    /// Whether the account can create private repos in the org; `None` when GitHub does not say (members of some orgs).
    pub can_create_repo: Option<bool>,
    /// One line for the setup step when something is missing.
    pub problem: Option<String>,
}

/// What [`check_github_token`] answers: the part of [`GithubAccountCheck`] that needs no org.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubTokenCheck {
    pub login: String,
    pub scopes: Option<Vec<String>>,
    pub missing_scopes: Vec<String>,
    pub problem: Option<String>,
}

/// Check the token's scopes alone (one `GET /user`, no org). Fails on network/server failures and a rejected token.
pub async fn check_github_token(options: &GithubCallOptions) -> Result<GithubTokenCheck> {
    todo!()
}

/// Check the token's scopes and its membership in `org` (spec §11.2 step 1). Fails only on network/server failures.
pub async fn check_github_account(org: &str, options: &GithubCallOptions) -> Result<GithubAccountCheck> {
    todo!()
}

/// What [`detect_blacksmith_app`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlacksmithAppStatus {
    /// `None` when the token may not list the org's installations (not an org owner, or no `read:org`).
    pub installed: Option<bool>,
    /// `all` or `selected` repositories, when installed.
    pub repository_selection: Option<String>,
    pub suspended: bool,
    /// Where an org owner installs the app (always set, for the setup step's link).
    pub install_url: String,
}

/// Whether the Blacksmith GitHub App is installed on the org (spec §11.2 step 3).
pub async fn detect_blacksmith_app(org: &str, options: &GithubCallOptions) -> Result<BlacksmithAppStatus> {
    todo!()
}

// Repository and workflow file

/// The control repo as GitHub names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlRepo {
    /// `owner/name`.
    pub repository: String,
    pub default_branch: String,
    pub html_url: String,
    pub created: bool,
}

/// The control repo, or `None` when it does not exist (or the token cannot see it). Fails when it is public or archived.
pub async fn get_control_repo(repository: &str, options: &GithubCallOptions) -> Result<Option<ControlRepo>> {
    todo!()
}

/// Create the private control repo in the org, or return it when it exists (idempotent). `name`: TS `options.name`, default
/// `BLACKSMITH_CONTROL_REPO_NAME`.
pub async fn ensure_control_repo(org: &str, options: &GithubCallOptions, name: Option<&str>) -> Result<ControlRepo> {
    todo!()
}

/// What [`ensure_workflow_file`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowFileResult {
    pub changed: bool,
    /// The commit that wrote the file (`None` when unchanged).
    pub commit_sha: Option<String>,
}

/// Commit `content` at `path` on the default branch unless it is already there (idempotent, updates when the template changes). The
/// committed file's blob sha is compared with the content's first; the decoded content decides when they differ. `label`: TS
/// `options.label`, what the commit message calls the file (default "the Orquester box workflow").
pub async fn ensure_workflow_file(repo: &ControlRepo, path: &str, content: &str, options: &GithubCallOptions, label: Option<&str>) -> Result<WorkflowFileResult> {
    todo!()
}

/// What [`ensure_control_workflows`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ControlWorkflowsResult {
    /// The paths it wrote.
    pub changed: Vec<String>,
}

/// Commit every control-repo workflow whose committed content differs from this build's template (setup, and each box create: orgs
/// set up by an older build pick up new inputs).
pub async fn ensure_control_workflows(repo: &ControlRepo, template_options: &BlacksmithWorkflowOptions, options: &GithubCallOptions) -> Result<ControlWorkflowsResult> {
    todo!()
}

/// A workflow GitHub has registered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredWorkflow {
    pub id: i64,
    pub state: String,
}

/// Wait until GitHub has registered the workflow file (it 404s for a short while after the commit). `deadline_ms`: TS
/// `options.deadlineMs`, default 2 minutes; past it, a [`GithubPollTimeoutError`].
pub async fn wait_workflow_ready(repository: &str, workflow_file: &str, options: &GithubCallOptions, deadline_ms: Option<i64>) -> Result<RegisteredWorkflow> {
    todo!()
}

// Runs

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowRun {
    pub id: i64,
    /// The run name (`run-name`): `orq-<boxId>` for box runs.
    pub display_title: String,
    /// queued | in_progress | completed | waiting | requested | pending.
    pub status: String,
    /// success | failure | cancelled | timed_out | … once completed.
    pub conclusion: Option<String>,
    pub created_at: String,
    pub run_started_at: Option<String>,
    pub html_url: String,
    pub event: String,
    pub path: String,
}

/// A dispatched run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchResult {
    pub run_id: i64,
    pub html_url: Option<String>,
}

/// What [`dispatch_box_run`] starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchBoxRunRequest {
    pub repository: String,
    pub workflow_file: String,
    /// TS `ref`: the branch.
    pub ref_: String,
    pub inputs: BlacksmithWorkflowInputs,
}

/// Start one box run: `workflow_dispatch` with `return_run_details: true` (GitHub answers with the run id). Retries 404/"not indexed
/// yet" 422 with backoff until `deadline_ms` (TS `options.deadlineMs`, default 2 minutes). Where GitHub answers 204 without
/// details, the run is found by its `orq-<boxId>` name.
pub async fn dispatch_box_run(request: DispatchBoxRunRequest, options: &GithubCallOptions, deadline_ms: Option<i64>) -> Result<DispatchResult> {
    todo!()
}

/// What [`dispatch_workflow_run`] starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchWorkflowRunRequest {
    pub repository: String,
    pub workflow_file: String,
    /// TS `ref`: the branch.
    pub ref_: String,
    pub inputs: IndexMap<String, String>,
    /// The run name the workflow's `run-name` gives these inputs, to find the run when GitHub answers 204.
    pub run_name: String,
}

/// Start a run of any control-repo workflow ([`dispatch_box_run`]'s rules).
pub async fn dispatch_workflow_run(request: DispatchWorkflowRunRequest, options: &GithubCallOptions, deadline_ms: Option<i64>) -> Result<DispatchResult> {
    todo!()
}

/// A run, or `None` when it no longer exists. `run_id`: a number or its text.
pub async fn get_run(repository: &str, run_id: impl Display, options: &GithubCallOptions) -> Result<Option<WorkflowRun>> {
    todo!()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowJob {
    pub id: i64,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub started_at: Option<String>,
    pub runner_name: Option<String>,
    pub labels: Vec<String>,
}

/// The run's jobs; empty when the run no longer exists.
pub async fn get_run_jobs(repository: &str, run_id: impl Display, options: &GithubCallOptions) -> Result<Vec<WorkflowJob>> {
    todo!()
}

/// Request cancellation. `false` when the run had already finished or no longer exists.
pub async fn cancel_run(repository: &str, run_id: impl Display, options: &GithubCallOptions) -> Result<bool> {
    todo!()
}

/// Cancel without waiting for `always()` steps: the last resort when a cancel does not land.
pub async fn force_cancel_run(repository: &str, run_id: impl Display, options: &GithubCallOptions) -> Result<bool> {
    todo!()
}

/// Runs of the workflow created since `since` (TS `options.since`; newest first), across pages.
pub async fn list_recent_runs(repository: &str, workflow_file: &str, options: &GithubCallOptions, since: Date) -> Result<Vec<WorkflowRun>> {
    todo!()
}

/// What [`wait_run_completed`] saw: TS `WorkflowRun | null | "timeout"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunWaitOutcome {
    Completed(WorkflowRun),
    /// The run disappeared.
    Gone,
    /// Still running when the deadline passed.
    Timeout,
}

/// Wait (backoff + deadline) until a run is completed. `deadline_ms`: TS `options.deadlineMs`.
pub async fn wait_run_completed(repository: &str, run_id: impl Display, options: &GithubCallOptions, deadline_ms: i64) -> Result<RunWaitOutcome> {
    todo!()
}
