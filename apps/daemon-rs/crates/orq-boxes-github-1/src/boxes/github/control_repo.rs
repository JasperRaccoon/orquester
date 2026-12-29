//! Port of apps/daemon/src/boxes/github/control-repo.ts
//!
//! The Blacksmith control repo, over the GitHub REST API with a Git hosting account's token (a classic PAT with `repo` +
//! `workflow`; the caller reads it from the accounts store: nothing here touches files). The token is sent only to api.github.com
//! and never appears in errors.
//!
//! Setup: [`check_github_account`] → [`detect_blacksmith_app`] → [`ensure_control_repo`] → [`ensure_control_workflows`] →
//! [`wait_workflow_ready`]. Boxes: [`ensure_control_workflows`] (each create: a changed template is re-committed),
//! [`dispatch_box_run`], [`get_run`], [`get_run_jobs`], [`cancel_run`] / [`force_cancel_run`], [`list_recent_runs`]. Device caches:
//! [`dispatch_workflow_run`].
//!
//! It calls the global `rt::fetch` (through `provider_request`): tests replace that one with `FakeGithub::fetch`.
use super::workflow_template::{
    BLACKSMITH_CONTROL_REPO_NAME, BLACKSMITH_DEVICE_CACHE_WORKFLOW_PATH, BLACKSMITH_WORKFLOW_PATH, BlacksmithWorkflowInputs, BlacksmithWorkflowOptions,
    blacksmith_device_cache_workflow_template, blacksmith_workflow_template,
};
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::ProviderCallOptions;
use orq_boxes_providers_1::boxes::providers::http::{ProviderHttpError, ProviderMethod, ProviderRequest, ProviderResponse, provider_error_message, provider_request};
use rt::abort::AbortSignal;
use rt::date::Date;
use rt::uri::encode_uri_component;
use rt::{Error, ErrorClass, Result, json, str16};
use serde_json::{Value, json};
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

fn headers(options: &GithubCallOptions) -> IndexMap<String, String> {
    IndexMap::from([
        ("Authorization".to_owned(), format!("Bearer {}", options.token)),
        ("Accept".to_owned(), "application/vnd.github+json".to_owned()),
        ("X-GitHub-Api-Version".to_owned(), "2022-11-28".to_owned()),
        ("User-Agent".to_owned(), "orquester-boxes".to_owned()),
    ])
}

/// One request to GitHub: a GET of `path` unless changed.
#[derive(Default)]
struct GhRequest<'a> {
    method: Option<ProviderMethod>,
    path: String,
    body: Option<Value>,
    ok_statuses: &'a [u16],
    attempts: Option<u32>,
}

async fn gh(options: &GithubCallOptions, request: GhRequest<'_>) -> Result<ProviderResponse> {
    provider_request(
        PROVIDER,
        ProviderRequest {
            method: Some(request.method.unwrap_or(ProviderMethod::Get)),
            url: format!("{}{}", options.api_url.as_deref().unwrap_or(DEFAULT_API), request.path),
            headers: headers(options),
            body: request.body,
            ok_statuses: request.ok_statuses.to_vec(),
            attempts: request.attempts,
            ..Default::default()
        },
        &ProviderCallOptions { signal: options.signal.clone() },
    )
    .await
}

/// `data[key]` as the string TS takes it for; `""` when it is not one.
fn text(data: &Value, key: &str) -> String {
    opt_text(data, key).unwrap_or_default()
}
/// `data?.[key] ?? null`.
fn opt_text(data: &Value, key: &str) -> Option<String> {
    json::get_str(data, &[key]).map(str::to_owned)
}

fn repo_path(repository: &str) -> Result<String> {
    match repository.split('/').collect::<Vec<_>>()[..] {
        [owner, name] if !owner.is_empty() && !name.is_empty() => Ok(format!("/repos/{}/{}", encode_uri_component(owner), encode_uri_component(name))),
        _ => Err(Error::new(format!("Not an owner/name repository: {repository}"))),
    }
}

async fn abortable_delay(ms: i64, signal: &AbortSignal) -> Result<()> {
    signal.throw_if_aborted()?;
    match rt::time::timeout(ms, signal.wait()).await {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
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

struct PollOptions<'a, M: Fn() -> String> {
    signal: &'a AbortSignal,
    deadline_ms: i64,
    /// Default 1 s.
    first_delay_ms: Option<i64>,
    timeout_message: M,
}

const MAX_POLL_DELAY_MS: i64 = 10_000;

/// Poll with exponential backoff until `attempt` returns a value or the deadline passes.
async fn poll_until<T>(attempt: impl AsyncFn() -> Result<Option<T>>, options: PollOptions<'_, impl Fn() -> String>) -> Result<T> {
    let deadline = rt::time::now_ms() + options.deadline_ms;
    let mut delay = options.first_delay_ms.unwrap_or(1000);
    loop {
        if let Some(result) = attempt().await? {
            return Ok(result);
        }
        let left = deadline - rt::time::now_ms();
        if left <= 0 {
            return Err(GithubPollTimeoutError::new((options.timeout_message)()).into());
        }
        abortable_delay(delay.min(left), options.signal).await?;
        delay = (delay * 2).min(MAX_POLL_DELAY_MS);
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
    /// The account's role in the org; `None` when it is not a member or GitHub refused to say.
    pub org_role: Option<GithubOrgRole>,
    pub membership_state: Option<GithubMembershipState>,
    /// GitHub's reason when it refused to show the membership (a token the org's SSO does not accept, a rate limit).
    pub membership_refusal: Option<String>,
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
    let user = gh(options, GhRequest { path: "/user".into(), ..Default::default() }).await?;
    let scopes: Option<Vec<String>> = user
        .headers
        .get("x-oauth-scopes")
        .map(|header| header.split(',').map(str16::trim).filter(|scope| !scope.is_empty()).map(str::to_owned).collect());
    let has = |scope: &str| scopes.as_ref().is_some_and(|scopes| scopes.iter().any(|known| known == scope));
    let missing_scopes: Vec<String> = REQUIRED_GITHUB_SCOPES.iter().filter(|scope| !has(scope)).map(|&scope| scope.to_owned()).collect();
    let problem = if scopes.is_none() {
        Some(format!("Use a classic personal access token with the {} scopes.", REQUIRED_GITHUB_SCOPES.join(" and ")))
    } else if !missing_scopes.is_empty() {
        Some(format!(
            "Add the {} scope{} to this token on GitHub (Settings → Developer settings → Personal access tokens).",
            missing_scopes.join(" and "),
            if missing_scopes.len() > 1 { "s" } else { "" }
        ))
    } else {
        None
    };
    Ok(GithubTokenCheck { login: text(&user.data, "login"), scopes, missing_scopes, problem })
}

/// Check the token's scopes and its membership in `org`. Fails on network/server failures and a rejected token.
pub async fn check_github_account(org: &str, options: &GithubCallOptions) -> Result<GithubAccountCheck> {
    let GithubTokenCheck { login, scopes, missing_scopes, problem } = check_github_token(options).await?;

    let path = format!("/user/memberships/orgs/{}", encode_uri_component(org));
    let membership = gh(options, GhRequest { path, ok_statuses: &[403, 404], ..Default::default() }).await?;
    let member = membership.status == 200;
    let membership_refusal = (membership.status == 403).then(|| provider_error_message(&membership.data, "HTTP 403"));
    let is = |key: &str, value: &str| json::get_str(&membership.data, &[key]) == Some(value);
    let org_role = member.then(|| if is("role", "admin") { GithubOrgRole::Admin } else { GithubOrgRole::Member });
    let membership_state = member.then(|| if is("state", "pending") { GithubMembershipState::Pending } else { GithubMembershipState::Active });

    let can_create_repo = match (org_role, membership_state) {
        (Some(GithubOrgRole::Admin), Some(GithubMembershipState::Active)) => Some(true),
        (Some(GithubOrgRole::Member), Some(GithubMembershipState::Active)) => {
            let path = format!("/orgs/{}", encode_uri_component(org));
            let org_info = gh(options, GhRequest { path, ok_statuses: &[403, 404], ..Default::default() }).await?;
            let given = |key: &str| org_info.data.get(key).filter(|value| !value.is_null());
            given("members_can_create_private_repositories").or_else(|| given("members_can_create_repositories")).and_then(Value::as_bool)
        }
        _ => membership_refusal.is_none().then_some(false),
    };

    // The token's scopes come first.
    let problem = if problem.is_some() {
        problem
    } else if let Some(refusal) = &membership_refusal {
        Some(format!("GitHub refused to show {login}'s membership of {org}: {refusal}"))
    } else if org_role.is_none() {
        Some(format!("{login} is not a member of {org}."))
    } else if membership_state == Some(GithubMembershipState::Pending) {
        Some(format!("Accept the invitation to {org} on GitHub first."))
    } else if can_create_repo == Some(false) {
        Some(format!("{login} cannot create private repositories in {org}; ask an org owner to allow it or to make them an owner."))
    } else {
        None
    };
    Ok(GithubAccountCheck { login, scopes, missing_scopes, org_role, membership_state, membership_refusal, can_create_repo, problem })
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

/// Whether the Blacksmith GitHub App is installed on the org.
pub async fn detect_blacksmith_app(org: &str, options: &GithubCallOptions) -> Result<BlacksmithAppStatus> {
    let status = |installed| BlacksmithAppStatus { installed, repository_selection: None, suspended: false, install_url: BLACKSMITH_APP_INSTALL_URL.to_owned() };
    let path = format!("/orgs/{}/installations", encode_uri_component(org));
    let is_blacksmith = |installation: &Value| json::get_str(installation, &["app_slug"]) == Some(BLACKSMITH_APP_SLUG);
    Ok(match find_in_pages(options, &path, "installations", is_blacksmith, &[403, 404]).await? {
        PageSearch::Forbidden => status(None),
        PageSearch::NotFound => status(Some(false)),
        PageSearch::Found(found) => BlacksmithAppStatus {
            repository_selection: opt_text(&found, "repository_selection"),
            suspended: json::truthy_opt(found.get("suspended_at")),
            ..status(Some(true))
        },
    })
}

/// What [`find_in_pages`] answers: TS `T | null | "forbidden"`.
enum PageSearch {
    Found(Value),
    NotFound,
    Forbidden,
}

/// Walk a paginated list (`?per_page=100&page=n`) until `matches` finds an item.
async fn find_in_pages(options: &GithubCallOptions, path: &str, field: &str, matches: impl Fn(&Value) -> bool, ok_statuses: &[u16]) -> Result<PageSearch> {
    for page in 1..=20 {
        let response = gh(options, GhRequest { path: format!("{path}?per_page=100&page={page}"), ok_statuses, ..Default::default() }).await?;
        if response.status != 200 {
            return Ok(PageSearch::Forbidden);
        }
        let items = json::get_array(&response.data, &[field]).map_or(&[][..], Vec::as_slice);
        if let Some(hit) = items.iter().find(|item| matches(item)) {
            return Ok(PageSearch::Found(hit.clone()));
        }
        if items.len() < 100 {
            return Ok(PageSearch::NotFound);
        }
    }
    Ok(PageSearch::NotFound)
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

fn to_control_repo(data: &Value, created: bool) -> Result<ControlRepo> {
    let repository = text(data, "full_name");
    if !json::truthy_opt(data.get("private")) {
        return Err(Error::new(format!("{repository} exists but is public; make it private or delete it first")));
    }
    if json::truthy_opt(data.get("archived")) {
        return Err(Error::new(format!("{repository} is archived; unarchive it first")));
    }
    Ok(ControlRepo { repository, default_branch: text(data, "default_branch"), html_url: text(data, "html_url"), created })
}

/// The control repo, or `None` when it does not exist (or the token cannot see it). Fails when it is public or archived.
pub async fn get_control_repo(repository: &str, options: &GithubCallOptions) -> Result<Option<ControlRepo>> {
    let response = gh(options, GhRequest { path: repo_path(repository)?, ok_statuses: &[404], ..Default::default() }).await?;
    if response.status == 404 { Ok(None) } else { to_control_repo(&response.data, false).map(Some) }
}

/// Create the private control repo in the org, or return it when it exists (idempotent). `name`: TS `options.name`, default
/// `BLACKSMITH_CONTROL_REPO_NAME`.
pub async fn ensure_control_repo(org: &str, options: &GithubCallOptions, name: Option<&str>) -> Result<ControlRepo> {
    let name = name.unwrap_or(BLACKSMITH_CONTROL_REPO_NAME);
    let path = repo_path(&format!("{org}/{name}"))?;
    let existing = gh(options, GhRequest { path: path.clone(), ok_statuses: &[404], ..Default::default() }).await?;
    if existing.status == 200 {
        return to_control_repo(&existing.data, false);
    }

    let body = json!({
        "name": name,
        "private": true,
        "auto_init": true,
        "description": "Orquester macOS boxes (managed by Orquester; runs on Blacksmith)",
        "has_issues": false,
        "has_projects": false,
        "has_wiki": false,
    });
    let create = GhRequest {
        method: Some(ProviderMethod::Post),
        path: format!("/orgs/{}/repos", encode_uri_component(org)),
        body: Some(body),
        ok_statuses: &[422],
        attempts: Some(1),
    };
    let created = gh(options, create).await?;
    if created.status == 201 {
        return to_control_repo(&created.data, true);
    }
    // 422 "name already exists": created concurrently, or by an earlier attempt whose response was lost.
    let again = gh(options, GhRequest { path, ..Default::default() }).await?;
    to_control_repo(&again.data, false)
}

/// What [`ensure_workflow_file`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowFileResult {
    pub changed: bool,
    /// The commit that wrote the file (`None` when unchanged).
    pub commit_sha: Option<String>,
}

/// The git blob id of `content` (what the contents API reports as a file's `sha`).
fn git_blob_sha(content: &str) -> String {
    rt::crypto::sha1().update(format!("blob {}\0", content.len())).update(content).digest_hex()
}

/// Commit `content` at `path` on the default branch unless it is already there (idempotent, updates when the template changes). The
/// committed file's blob sha is compared with the content's first; the decoded content decides when they differ. `label`: TS
/// `options.label`, what the commit message calls the file (default "the Orquester box workflow").
pub async fn ensure_workflow_file(repo: &ControlRepo, path: &str, content: &str, options: &GithubCallOptions, label: Option<&str>) -> Result<WorkflowFileResult> {
    let label = label.unwrap_or("the Orquester box workflow");
    let wanted = git_blob_sha(content);
    let encoded: Vec<String> = path.split('/').map(encode_uri_component).collect();
    let file_path = format!("{}/contents/{}", repo_path(&repo.repository)?, encoded.join("/"));
    let unchanged = WorkflowFileResult { changed: false, commit_sha: None };
    for _ in 0..3 {
        let read = GhRequest {
            path: format!("{file_path}?ref={}", encode_uri_component(&repo.default_branch)),
            ok_statuses: &[404],
            ..Default::default()
        };
        let current = gh(options, read).await?;
        let mut sha = None;
        if current.status == 200 {
            sha = opt_text(&current.data, "sha");
            if sha.as_ref() == Some(&wanted) {
                return Ok(unchanged);
            }
            if json::get_str(&current.data, &["encoding"]) == Some("base64")
                && rt::buffer::to_utf8(&rt::base64::decode(text(&current.data, "content"))) == content
            {
                return Ok(unchanged);
            }
        }
        let mut body = json!({
            "message": if sha.is_none() { format!("Add {label}") } else { format!("Update {label}") },
            "content": rt::base64::encode(content),
            "branch": repo.default_branch,
        });
        if let Some(sha) = sha {
            body["sha"] = sha.into();
        }
        let write = GhRequest {
            method: Some(ProviderMethod::Put),
            path: file_path.clone(),
            body: Some(body),
            // 409/422: the file changed between the read and the write (sha mismatch): read again.
            ok_statuses: &[409, 422],
            attempts: Some(1),
        };
        let written = gh(options, write).await?;
        if written.status == 200 || written.status == 201 {
            let commit_sha = json::get_str(&written.data, &["commit", "sha"]).map(str::to_owned);
            return Ok(WorkflowFileResult { changed: true, commit_sha });
        }
    }
    Err(Error::new(format!("{PROVIDER}: could not write {path} in {} (it keeps changing)", repo.repository)))
}

struct ControlWorkflowFile {
    path: &'static str,
    label: &'static str,
    content: String,
}

/// The control repo's workflow files and their contents for these options.
fn control_workflow_files(options: &BlacksmithWorkflowOptions) -> Result<[ControlWorkflowFile; 2]> {
    Ok([
        ControlWorkflowFile { path: BLACKSMITH_WORKFLOW_PATH, label: "the Orquester box workflow", content: blacksmith_workflow_template(options)? },
        ControlWorkflowFile {
            path: BLACKSMITH_DEVICE_CACHE_WORKFLOW_PATH,
            label: "the Orquester device cache workflow",
            content: blacksmith_device_cache_workflow_template(),
        },
    ])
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
    let mut changed = Vec::new();
    for file in control_workflow_files(template_options)? {
        let result = ensure_workflow_file(repo, file.path, &file.content, options, Some(file.label)).await?;
        if result.changed {
            changed.push(file.path.to_owned());
        }
    }
    Ok(ControlWorkflowsResult { changed })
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
    let attempt = async || {
        let path = format!("{}/actions/workflows/{}", repo_path(repository)?, encode_uri_component(workflow_file));
        let response = gh(options, GhRequest { path, ok_statuses: &[404], ..Default::default() }).await?;
        if response.status != 200 {
            return Ok(None);
        }
        let state = text(&response.data, "state");
        if state != "active" {
            return Err(Error::new(format!("{PROVIDER}: the workflow {workflow_file} is {state}; enable it in the repo's Actions tab")));
        }
        Ok(Some(RegisteredWorkflow { id: json::get_int(&response.data, &["id"]).unwrap_or_default(), state }))
    };
    let poll = PollOptions {
        signal: &options.signal,
        deadline_ms: deadline_ms.unwrap_or(120_000),
        first_delay_ms: None,
        timeout_message: || format!("{PROVIDER}: {workflow_file} did not appear in {repository}'s workflows"),
    };
    poll_until(attempt, poll).await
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

fn to_run(data: &Value) -> WorkflowRun {
    WorkflowRun {
        id: json::get_int(data, &["id"]).unwrap_or_default(),
        display_title: opt_text(data, "display_title").unwrap_or_else(|| text(data, "name")),
        status: text(data, "status"),
        conclusion: opt_text(data, "conclusion"),
        created_at: text(data, "created_at"),
        run_started_at: opt_text(data, "run_started_at"),
        html_url: text(data, "html_url"),
        event: text(data, "event"),
        path: text(data, "path"),
    }
}

/// 422s that mean "GitHub has not indexed this version of the workflow yet" (right after a commit): retried until the deadline. Any
/// other 422 (a bad input value) fails at once.
fn is_not_yet_indexed(error: &Error) -> bool {
    let Some(error) = error.downcast_ref::<ProviderHttpError>() else { return false };
    error.status == 404 || (error.status == 422 && rt::re!(r"workflow_dispatch|unexpected inputs|no ref found|not found", "i").test(&error.message))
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
    let DispatchBoxRunRequest { repository, workflow_file, ref_, inputs } = request;
    let run_name = format!("orq-{}", inputs.box_id);
    let inputs = json::from_value(json::to_value(&inputs))?;
    dispatch_workflow_run(DispatchWorkflowRunRequest { repository, workflow_file, ref_, inputs, run_name }, options, deadline_ms).await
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
    let DispatchWorkflowRunRequest { repository, workflow_file, ref_, inputs, run_name } = &request;
    let dispatched_after = rt::time::now_ms() - 5_000;
    let dispatch = async || {
        let dispatch = GhRequest {
            method: Some(ProviderMethod::Post),
            path: format!("{}/actions/workflows/{}/dispatches", repo_path(repository)?, encode_uri_component(workflow_file)),
            body: Some(json!({ "ref": ref_, "inputs": inputs, "return_run_details": true })),
            // A dispatch is not idempotent: a lost response must not start a second box.
            attempts: Some(1),
            ..Default::default()
        };
        match gh(options, dispatch).await {
            Ok(response) => Ok(Some(response.data)),
            Err(error) if is_not_yet_indexed(&error) => Ok(None),
            Err(error) => Err(error),
        }
    };
    let poll = PollOptions {
        signal: &options.signal,
        deadline_ms: deadline_ms.unwrap_or(120_000),
        first_delay_ms: None,
        timeout_message: || format!("{PROVIDER}: {repository} does not accept dispatches of {workflow_file} yet"),
    };
    let dispatched = poll_until(dispatch, poll).await?;
    if let Some(run_id) = json::get_int(&dispatched, &["workflow_run_id"]) {
        return Ok(DispatchResult { run_id, html_url: opt_text(&dispatched, "html_url") });
    }

    let find = async || {
        let runs = list_recent_runs(repository, workflow_file, options, Date::from_ms(dispatched_after)).await?;
        Ok(runs.into_iter().find(|candidate| candidate.display_title == *run_name))
    };
    let poll = PollOptions {
        signal: &options.signal,
        deadline_ms: 60_000,
        first_delay_ms: None,
        timeout_message: || format!("{PROVIDER}: the dispatched run {run_name} did not show up"),
    };
    let run = poll_until(find, poll).await?;
    Ok(DispatchResult { run_id: run.id, html_url: Some(run.html_url) })
}

/// `/repos/…/actions/runs/<id>`.
fn run_path(repository: &str, run_id: impl Display) -> Result<String> {
    Ok(format!("{}/actions/runs/{}", repo_path(repository)?, encode_uri_component(&run_id.to_string())))
}

/// A run, or `None` when it no longer exists. `run_id`: a number or its text.
pub async fn get_run(repository: &str, run_id: impl Display, options: &GithubCallOptions) -> Result<Option<WorkflowRun>> {
    let response = gh(options, GhRequest { path: run_path(repository, run_id)?, ok_statuses: &[404], ..Default::default() }).await?;
    Ok((response.status != 404).then(|| to_run(&response.data)))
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
    let path = format!("{}/jobs?per_page=100", run_path(repository, run_id)?);
    let response = gh(options, GhRequest { path, ok_statuses: &[404], ..Default::default() }).await?;
    if response.status == 404 {
        return Ok(Vec::new());
    }
    let string = |job: &Value, key: &str| job.get(key).filter(|value| !value.is_null()).map(json::string).unwrap_or_default();
    let jobs = json::get_array(&response.data, &["jobs"]).into_iter().flatten().map(|job| WorkflowJob {
        id: json::get_int(job, &["id"]).unwrap_or_default(),
        name: string(job, "name"),
        status: string(job, "status"),
        conclusion: opt_text(job, "conclusion"),
        started_at: opt_text(job, "started_at"),
        runner_name: opt_text(job, "runner_name"),
        labels: json::get_array(job, &["labels"]).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
    });
    Ok(jobs.collect())
}

/// POSTs a run's `action`; whether GitHub accepted it (404 and 409 are not errors).
async fn post_run_action(repository: &str, run_id: impl Display, action: &str, options: &GithubCallOptions) -> Result<bool> {
    let request = GhRequest {
        method: Some(ProviderMethod::Post),
        path: format!("{}/{action}", run_path(repository, run_id)?),
        ok_statuses: &[404, 409],
        ..Default::default()
    };
    Ok(gh(options, request).await?.status == 202)
}

/// Request cancellation. `false` when the run had already finished or no longer exists.
pub async fn cancel_run(repository: &str, run_id: impl Display, options: &GithubCallOptions) -> Result<bool> {
    post_run_action(repository, run_id, "cancel", options).await
}

/// Cancel without waiting for `always()` steps: the last resort when a cancel does not land.
pub async fn force_cancel_run(repository: &str, run_id: impl Display, options: &GithubCallOptions) -> Result<bool> {
    post_run_action(repository, run_id, "force-cancel", options).await
}

/// Runs of the workflow created since `since` (TS `options.since`; newest first), across pages.
pub async fn list_recent_runs(repository: &str, workflow_file: &str, options: &GithubCallOptions, since: Date) -> Result<Vec<WorkflowRun>> {
    let mut runs = Vec::new();
    let created = format!(">={}", rt::re!(r"\.\d{3}Z$").replace(&since.to_iso_string()?, "Z"));
    for page in 1..=10 {
        let path = format!(
            "{}/actions/workflows/{}/runs?per_page=100&page={page}&created={}",
            repo_path(repository)?,
            encode_uri_component(workflow_file),
            encode_uri_component(&created)
        );
        let response = gh(options, GhRequest { path, ok_statuses: &[404], ..Default::default() }).await?;
        if response.status == 404 {
            return Ok(runs);
        }
        let items = json::get_array(&response.data, &["workflow_runs"]).map_or(&[][..], Vec::as_slice);
        runs.extend(items.iter().map(to_run));
        if items.len() < 100 {
            break;
        }
    }
    Ok(runs)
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
    let run_id = &run_id;
    let attempt = async || {
        Ok(match get_run(repository, run_id, options).await? {
            None => Some(RunWaitOutcome::Gone),
            Some(run) if run.status == "completed" => Some(RunWaitOutcome::Completed(run)),
            Some(_) => None,
        })
    };
    let poll = PollOptions {
        signal: &options.signal,
        deadline_ms,
        first_delay_ms: Some(2000),
        timeout_message: || format!("run {run_id} still running"),
    };
    match poll_until(attempt, poll).await {
        Err(error) if error.is::<GithubPollTimeoutError>() => Ok(RunWaitOutcome::Timeout),
        result => result,
    }
}

#[cfg(test)]
#[path = "control_repo_test.rs"]
mod control_repo_test;
