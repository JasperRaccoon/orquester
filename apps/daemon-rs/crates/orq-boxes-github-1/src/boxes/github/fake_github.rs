//! Port of apps/daemon/src/boxes/github/fake-github.ts
//!
//! Test double: an in-memory GitHub REST API (the parts the control repo client and the Blacksmith adapter use), served through
//! `rt::fetch::override_fetch(github.fetch())`. Shapes follow api.github.com responses; behaviour knobs model the cases that matter
//! (a workflow GitHub has not indexed yet, a 204 dispatch without run details, a cancel that does not land).
use super::control_repo::{GithubMembershipState, GithubOrgRole};
use indexmap::IndexMap;
use rt::fetch::{FetchFn, Headers, RequestInit, Response, ResponseInit, fetch_fn};
use rt::url::Url;
use rt::{Result, json};
use serde_json::{Map, Value, json};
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
    /// The membership request is answered 403 with this message.
    pub membership_refusal: Option<String>,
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
            membership_refusal: None,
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
        let next = self.next_run_id.replace(self.next_run_id.get() + 1);
        let id = run.id.unwrap_or(next);
        let full = Rc::new(RefCell::new(FakeRun {
            id,
            workflow_file: run.workflow_file.unwrap_or_else(|| "orquester-box.yml".into()),
            display_title: run.display_title,
            status: run.status.unwrap_or_else(|| "in_progress".into()),
            conclusion: run.conclusion,
            created_at: run.created_at.unwrap_or_else(rt::date::now_iso),
            inputs: run.inputs,
            job_status: run.job_status.unwrap_or_else(|| "in_progress".into()),
            cancellable: run.cancellable.unwrap_or(true),
        }));
        self.runs.borrow_mut().insert(id, full.clone());
        full
    }

    /// TS's `fetch` property, for `rt::fetch::override_fetch` or to be called by a test's own wrapper.
    pub fn fetch(self: &Rc<Self>) -> FetchFn {
        let github = self.clone();
        fetch_fn(move |input, init| {
            let answer = github.answer(&input, init);
            async move { answer }
        })
    }

    fn answer(&self, input: &str, init: RequestInit) -> Result<Response> {
        let url = Url::parse(input)?;
        let method = init.method.unwrap_or_else(|| "GET".into());
        let body = if init.body.is_none() { None } else { Some(init.body.json()?) };
        self.calls.borrow_mut().push(FakeGithubCall { method: method.clone(), path: format!("{}{}", url.pathname(), url.search()), body: body.clone() });
        if Headers::new(init.headers)?.get("authorization") != Some(&format!("Bearer {}", self.options.token)) {
            return message(401, "Bad credentials");
        }
        self.route(&method, &url, body.as_ref().unwrap_or(&Value::Null))
    }

    fn route(&self, method: &str, url: &Url, body: &Value) -> Result<Response> {
        let path = rt::uri::decode_uri_component(url.pathname())?;
        let options = &self.options;

        if method == "GET" && path == "/user" {
            let headers = options.scopes.iter().map(|scopes| ("x-oauth-scopes", scopes.as_str())).collect();
            return reply_with(200, &json!({ "login": options.login }), headers);
        }
        if method == "GET"
            && let Some(found) = rt::re!(r"^\/user\/memberships\/orgs\/([^/]+)$").exec(&path)
        {
            if let Some(refusal) = &options.membership_refusal {
                return message(403, refusal);
            }
            let Some(role) = options.role.filter(|_| found.str(1) == options.org) else { return message(404, "Not Found") };
            return reply(200, &json!({ "state": options.membership_state, "role": role }));
        }
        if method == "GET"
            && let Some(found) = rt::re!(r"^\/orgs\/([^/]+)$").exec(&path)
        {
            let mut org = json!({ "login": found.str(1) });
            if let Some(allowed) = options.members_can_create_private_repos {
                org["members_can_create_private_repositories"] = allowed.into();
            }
            return reply(200, &org);
        }
        if method == "GET" && rt::re!(r"^\/orgs\/[^/]+\/installations$").test(&path) {
            let FakeInstallations::List(installations) = &options.installations else { return message(403, "Must have admin rights") };
            let list: Vec<Value> = installations
                .iter()
                .map(|installation| {
                    let mut entry = json!({ "app_slug": installation.app_slug, "repository_selection": installation.repository_selection });
                    if let Some(suspended_at) = &installation.suspended_at {
                        entry["suspended_at"] = suspended_at.as_str().into();
                    }
                    entry
                })
                .collect();
            return reply(200, &json!({ "total_count": list.len(), "installations": list }));
        }
        if method == "POST"
            && let Some(found) = rt::re!(r"^\/orgs\/([^/]+)\/repos$").exec(&path)
        {
            let full_name = format!("{}/{}", found.str(1), string(body, "name"));
            if self.repos.borrow().contains_key(&full_name) {
                return reply(422, &json!({ "message": "Repository creation failed.", "errors": [{ "message": "name already exists on this account" }] }));
            }
            let mut files = IndexMap::new();
            if json::truthy_opt(body.get("auto_init")) {
                files.insert("README.md".to_owned(), FakeRepoFile { content: "# readme\n".into(), sha: self.sha() });
            }
            let private = body.get("private") == Some(&Value::Bool(true));
            let repo = FakeRepo { full_name: full_name.clone(), private, default_branch: "main".into(), files };
            let answer = repo_json(&repo);
            self.repos.borrow_mut().insert(full_name, repo);
            return reply(201, &answer);
        }
        if let Some(found) = rt::re!(r"^\/repos\/([^/]+\/[^/]+)(\/.*)?$").exec(&path) {
            if !self.repos.borrow().contains_key(found.str(1)) {
                return message(404, "Not Found");
            }
            return self.repo_route(method, found.str(1), found.str(2), url, body);
        }
        message(404, "Not Found")
    }

    fn sha(&self) -> String {
        self.sha_counter.set(self.sha_counter.get() + 1);
        format!("{:040x}", self.sha_counter.get())
    }

    /// A file of a repo the caller knows is there.
    fn file(&self, repo: &str, path: &str) -> Option<FakeRepoFile> {
        self.repos.borrow().get(repo)?.files.get(path).cloned()
    }

    fn repo_route(&self, method: &str, repo: &str, rest: &str, url: &Url, body: &Value) -> Result<Response> {
        if rest.is_empty() && method == "GET" {
            let answer = self.repos.borrow().get(repo).map_or(Value::Null, repo_json);
            return reply(200, &answer);
        }

        if let Some(found) = rt::re!(r"^\/contents\/(.+)$").exec(rest) {
            let file_path = found.str(1);
            let file = self.file(repo, file_path);
            if method == "GET" {
                let Some(file) = file else { return message(404, "Not Found") };
                return reply(200, &json!({ "sha": file.sha, "encoding": "base64", "content": rt::base64::encode(&file.content) }));
            }
            if method == "PUT" {
                let sent = body.get("sha");
                match &file {
                    Some(file) if sent.and_then(Value::as_str) != Some(&file.sha) => return message(409, "does not match"),
                    None if sent.is_some() => return message(422, "sha wasn't supplied"),
                    _ => {}
                }
                let content = rt::buffer::to_utf8(&rt::base64::decode(string(body, "content")));
                let next = FakeRepoFile { content, sha: self.sha() };
                let answer = json!({ "content": { "sha": next.sha }, "commit": { "sha": self.sha() } });
                if let Some(repo) = self.repos.borrow_mut().get_mut(repo) {
                    repo.files.insert(file_path.to_owned(), next);
                }
                return reply(if file.is_none() { 201 } else { 200 }, &answer);
            }
        }

        if method == "GET"
            && let Some(found) = rt::re!(r"^\/actions\/workflows\/([^/]+)$").exec(rest)
        {
            let path = format!(".github/workflows/{}", found.str(1));
            if self.file(repo, &path).is_none() || self.workflow_get_404s.get() > 0 {
                self.workflow_get_404s.set((self.workflow_get_404s.get() - 1).max(0));
                return message(404, "Not Found");
            }
            return reply(200, &json!({ "id": 77, "name": "Orquester box", "state": "active", "path": path }));
        }

        if method == "POST"
            && let Some(found) = rt::re!(r"^\/actions\/workflows\/([^/]+)\/dispatches$").exec(rest)
        {
            return self.dispatch(repo, found.str(1), body);
        }

        if method == "GET"
            && let Some(found) = rt::re!(r"^\/actions\/workflows\/([^/]+)\/runs$").exec(rest)
        {
            let query = url.search_params();
            let since = query.get("created").and_then(|created| created.strip_prefix(">=")).map_or(0.0, rt::date::parse);
            let all: Vec<_> = self.runs.borrow().values().cloned().collect();
            let mut runs: Vec<FakeRun> = all
                .iter()
                .map(|run| run.borrow().clone())
                .filter(|run| run.workflow_file == found.str(1) && rt::date::parse(&run.created_at) >= since)
                .collect();
            runs.sort_by_key(|run| std::cmp::Reverse(run.id));
            let number = |name: &str, default: &str| rt::num::number(query.get(name).unwrap_or(default)).max(0.0) as usize;
            let (page, per_page) = (number("page", "1"), number("per_page", "30"));
            let shown: Vec<Value> = runs.iter().skip(page.saturating_sub(1) * per_page).take(per_page).map(run_json).collect();
            return reply(200, &json!({ "total_count": runs.len(), "workflow_runs": shown }));
        }

        if let Some(found) = rt::re!(r"^\/actions\/runs\/(\d+)(\/[a-z-]+)?$").exec(rest) {
            let id = rt::num::number(found.str(1)) as i64;
            let Some(run) = self.runs.borrow().get(&id).cloned() else { return message(404, "Not Found") };
            let mut run = run.borrow_mut();
            match (method, found.str(2)) {
                ("GET", "") => return reply(200, &run_json(&run)),
                ("GET", "/jobs") => {
                    let job = json!({
                        "id": run.id + 1,
                        "name": run.display_title,
                        "status": run.job_status,
                        "conclusion": run.conclusion,
                        "started_at": null,
                        "runner_name": null,
                        "labels": [run.inputs.get("runner").map_or("", String::as_str)],
                    });
                    return reply(200, &json!({ "total_count": 1, "jobs": [job] }));
                }
                ("POST", action @ ("/cancel" | "/force-cancel")) => {
                    if run.status == "completed" {
                        return message(409, "Cannot cancel a workflow run that is completed.");
                    }
                    if action == "/force-cancel" || run.cancellable {
                        run.status = "completed".into();
                        run.conclusion = Some("cancelled".into());
                        run.job_status = "completed".into();
                    }
                    return reply(202, &json!({}));
                }
                _ => {}
            }
        }
        message(404, "Not Found")
    }

    fn dispatch(&self, repo: &str, workflow_file: &str, body: &Value) -> Result<Response> {
        if self.dispatch_404s.get() > 0 {
            self.dispatch_404s.set(self.dispatch_404s.get() - 1);
            return message(404, "Not Found");
        }
        if self.dispatch_422s.get() > 0 {
            self.dispatch_422s.set(self.dispatch_422s.get() - 1);
            return message(422, "Workflow does not have 'workflow_dispatch' trigger");
        }
        let no_inputs = Map::new();
        let sent = json::get_object(body, &["inputs"]).unwrap_or(&no_inputs);
        let inputs: IndexMap<String, String> = sent.iter().map(|(name, value)| (name.clone(), json::string(value))).collect();
        if let Some(runner) = inputs.get("runner")
            && !rt::re!(r"^blacksmith-((6|12)vcpu-macos-(15|26|27)|(2|4|8|16|32)vcpu-ubuntu-2404)$").test(runner)
        {
            return message(422, &format!("Provided value '{runner}' for input 'runner' not in the list of allowed values"));
        }
        // GitHub validates inputs against the committed workflow: unknown inputs are refused.
        if let Some(committed) = self.file(repo, &format!(".github/workflows/{workflow_file}")) {
            let workflow = yaml_js::parse(&committed.content, &yaml_js::Options::default())?;
            let declared = ["on", "workflow_dispatch", "inputs"].iter().try_fold(&workflow, |value, key| value.get(key));
            let unexpected: Vec<&String> = inputs.keys().filter(|name| declared.and_then(|declared| declared.get(name)).is_none()).collect();
            if !unexpected.is_empty() {
                return message(422, &format!("Unexpected inputs provided: {}", json::stringify(&unexpected)));
            }
        }
        let input = |name: &str| inputs.get(name).map_or("undefined", String::as_str);
        let display_title =
            if inputs.contains_key("request_id") { format!("orq-cache-{}-{}", input("os"), input("request_id")) } else { format!("orq-{}", input("box_id")) };
        let run = self.add_run(NewFakeRun {
            workflow_file: Some(workflow_file.to_owned()),
            display_title,
            status: Some("queued".into()),
            job_status: Some("queued".into()),
            inputs,
            ..Default::default()
        });
        if self.dispatch_no_details.get() || body.get("return_run_details") != Some(&Value::Bool(true)) {
            return reply(204, &Value::Null);
        }
        let id = run.borrow().id;
        let (run_url, html_url) = (format!("https://api.github.com/x/{id}"), format!("https://github.com/x/actions/runs/{id}"));
        reply(200, &json!({ "workflow_run_id": id, "run_url": run_url, "html_url": html_url }))
    }
}

/// `String(body?.[key])`.
fn string(body: &Value, key: &str) -> String {
    body.get(key).map_or_else(|| "undefined".into(), json::string)
}

fn reply(status: u16, data: &Value) -> Result<Response> {
    reply_with(status, data, Vec::new())
}
/// `{ message }`.
fn message(status: u16, message: &str) -> Result<Response> {
    reply(status, &json!({ "message": message }))
}
fn reply_with(status: u16, data: &Value, headers: Vec<(&str, &str)>) -> Result<Response> {
    if status == 204 || data.is_null() {
        return Response::new((), ResponseInit { status, headers: headers.into(), ..Default::default() });
    }
    let headers = [vec![("content-type", "application/json")], headers].concat();
    Response::new(json::stringify(data), ResponseInit { status, headers: headers.into(), ..Default::default() })
}

fn repo_json(repo: &FakeRepo) -> Value {
    json!({
        "full_name": repo.full_name,
        "default_branch": repo.default_branch,
        "html_url": format!("https://github.com/{}", repo.full_name),
        "private": repo.private,
    })
}

fn run_json(run: &FakeRun) -> Value {
    json!({
        "id": run.id,
        "display_title": run.display_title,
        "name": "Orquester box",
        "status": run.status,
        "conclusion": run.conclusion,
        "created_at": run.created_at,
        "run_started_at": run.created_at,
        "html_url": format!("https://github.com/x/actions/runs/{}", run.id),
        "event": "workflow_dispatch",
        "path": format!(".github/workflows/{}", run.workflow_file),
    })
}
