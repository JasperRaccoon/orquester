//! Port of apps/daemon/src/boxes/github/fake-github.ts
//!
//! Test double: an in-memory GitHub REST API (the parts the control repo client and the Blacksmith adapter use), served through
//! `rt::fetch::override_fetch(github.fetch())`. Shapes follow api.github.com responses; behaviour knobs model the cases that matter
//! (a workflow GitHub has not indexed yet, a 204 dispatch without run details, a cancel that does not land).
use super::control_repo::{GithubMembershipState, GithubOrgRole};
use indexmap::IndexMap;
use rt::fetch::FetchFn;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// One workflow run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeRun {
    pub id: i64,
    pub workflow_file: String,
    pub display_title: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub created_at: String,
    pub inputs: IndexMap<String, String>,
    pub job_status: String,
    /// Whether a plain cancel completes the run (false = only force-cancel does).
    pub cancellable: bool,
}

/// TS `Partial<FakeRun> & { displayTitle }`, what [`FakeGithub::add_run`] takes; `None` fields get its defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewFakeRun {
    /// Default: the next id from 9000000001.
    pub id: Option<i64>,
    /// Default: `orquester-box.yml`.
    pub workflow_file: Option<String>,
    pub display_title: String,
    /// Default: `in_progress`.
    pub status: Option<String>,
    pub conclusion: Option<String>,
    /// Default: now.
    pub created_at: Option<String>,
    pub inputs: IndexMap<String, String>,
    /// Default: `in_progress`.
    pub job_status: Option<String>,
    /// Default: true.
    pub cancellable: Option<bool>,
}

/// A GitHub App installation on the org.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeInstallation {
    pub app_slug: String,
    pub repository_selection: String,
    pub suspended_at: Option<String>,
}

/// What `GET /orgs/:org/installations` answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeInstallations {
    List(Vec<FakeInstallation>),
    /// 403.
    Forbidden,
}

/// The account and org the fake has: `FakeGithubOptions { org: …, ..FakeGithubOptions::new(TOKEN) }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeGithubOptions {
    /// Any other token is answered 401.
    pub token: String,
    pub login: String,
    /// The `X-OAuth-Scopes` header; `None`: not sent.
    pub scopes: Option<String>,
    pub org: String,
    /// `None`: not a member.
    pub role: Option<GithubOrgRole>,
    /// `Pending` = invited, not accepted yet.
    pub membership_state: GithubMembershipState,
    /// Omitted from GET /orgs/:org when `None` (GitHub does not say).
    pub members_can_create_private_repos: Option<bool>,
    pub installations: FakeInstallations,
}
impl FakeGithubOptions {
    /// The defaults: `octo`, an active admin of `Org` with every scope, Blacksmith installed on all repositories.
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            login: "octo".into(),
            scopes: Some("repo, workflow, admin:org".into()),
            org: "Org".into(),
            role: Some(GithubOrgRole::Admin),
            membership_state: GithubMembershipState::Active,
            members_can_create_private_repos: Some(false),
            installations: FakeInstallations::List(vec![FakeInstallation {
                app_slug: "blacksmith-sh".into(),
                repository_selection: "all".into(),
                suspended_at: None,
            }]),
        }
    }
}

/// A committed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeRepoFile {
    pub content: String,
    pub sha: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeRepo {
    pub full_name: String,
    pub private: bool,
    pub default_branch: String,
    /// Path → file.
    pub files: IndexMap<String, FakeRepoFile>,
}

/// One request the fake got.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeGithubCall {
    pub method: String,
    /// The path with its query.
    pub path: String,
    /// The JSON body; `None` without one.
    pub body: Option<Value>,
}

/// The in-memory GitHub.
pub struct FakeGithub {
    pub options: FakeGithubOptions,
    /// `owner/name` → repo.
    pub repos: RefCell<IndexMap<String, FakeRepo>>,
    /// Run id → run; a test holds and changes the run it added.
    pub runs: RefCell<IndexMap<i64, Rc<RefCell<FakeRun>>>>,
    pub calls: RefCell<Vec<FakeGithubCall>>,
    /// Dispatches answered 404 (workflow not registered yet) before they are accepted.
    pub dispatch_404s: Cell<i64>,
    /// Dispatches answered 422 "does not have 'workflow_dispatch' trigger" before they are accepted.
    pub dispatch_422s: Cell<i64>,
    /// Answer accepted dispatches 204 without run details (older GitHub).
    pub dispatch_no_details: Cell<bool>,
    /// GET workflow answers 404 this many times after a commit.
    pub workflow_get_404s: Cell<i64>,
    next_run_id: Cell<i64>,
    sha_counter: Cell<i64>,
}
impl FakeGithub {
    pub fn new(options: FakeGithubOptions) -> Rc<Self> {
        Rc::new(Self {
            options,
            repos: RefCell::default(),
            runs: RefCell::default(),
            calls: RefCell::default(),
            dispatch_404s: Cell::new(0),
            dispatch_422s: Cell::new(0),
            dispatch_no_details: Cell::new(false),
            workflow_get_404s: Cell::new(0),
            next_run_id: Cell::new(9_000_000_001),
            sha_counter: Cell::new(0),
        })
    }

    /// Adds a run and answers it.
    pub fn add_run(&self, run: NewFakeRun) -> Rc<RefCell<FakeRun>> {
        todo!()
    }

    /// TS's `fetch` property, for `rt::fetch::override_fetch` or to be called by a test's own wrapper.
    pub fn fetch(self: &Rc<Self>) -> FetchFn {
        todo!()
    }
}
