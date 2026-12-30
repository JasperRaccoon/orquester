//! Port of apps/daemon/src/project-create-routes.test.ts
//!
//! The two guards that keep a scaffold flow from landing on top of someone's work: the non-empty-dir 409 on project create, and the bounds on
//! the typed `initialCommand`; and the visibility of a new repository. Inject only: nothing listens.
use crate::assert_matches_re;
use crate::support::{FakeSessions, LOCAL, body, call, config, resolved_split, send, server_with, session};
use async_trait::async_trait;
use fastify::{Fastify, InjectResponse};
use orq_api_5::api_pkg::{AccountSummary, CreateAccountRequest, RepoSummary, RepoVisibility};
use orq_providers_1::providers::types::CreateRepoOpts;
use orq_root_3::broadcaster::{Broadcaster, Sink};
use orq_root_3::git::GitService;
use orq_root_7::daemon_index::{GitAccounts, Services};
use rt::fs::{MkdirOptions, sync};
use rt::json::Value;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const PROJECTS: &str = "/api/workspaces/acme/projects";

/// The app over an inert session factory: valid input passes the HTTP validation seam.
struct Harness {
    root: TempDir,
    app: Fastify,
}
impl Harness {
    fn new() -> Self {
        Self::with(Services::default())
    }
    fn with(services: Services) -> Self {
        let root = temp_dir("orquester-project-create-");
        sync::mkdir(&root.join("workspaces"), MkdirOptions::RECURSIVE).unwrap();
        let sessions = Rc::new(FakeSessions { created: Some(session(json!({ "id": "created" }))), ..FakeSessions::default() });
        let app = server_with(config(), resolved_split(&root), Services { sessions: Some(sessions), ..services }, LOCAL);
        Self { root, app }
    }
    async fn post(&self, url: &str, payload: Value) -> InjectResponse {
        send(&self.app, "POST", url, payload).await
    }
}

/// creating a project refuses an existing NON-EMPTY directory
#[rt::test]
async fn creating_a_project_refuses_an_existing_non_empty_directory() {
    let h = Harness::new();
    h.root.write("workspaces/acme/taken/README.md", "someone's work\n");
    let res = h.post(PROJECTS, json!({ "source": "empty", "name": "taken" })).await;
    assert_eq!(res.status_code, 409);
    assert_eq!(body(&res)["code"], "DIRECTORY_NOT_EMPTY");
    // The guard must not have touched the directory it refused.
    assert_eq!(sync::readdir(&h.root.join("workspaces/acme/taken")).unwrap(), ["README.md"]);
    h.app.close().await.unwrap();
}

/// creating a project still succeeds on a fresh or existing EMPTY directory
#[rt::test]
async fn creating_a_project_still_succeeds_on_a_fresh_or_existing_empty_directory() {
    let h = Harness::new();
    let fresh = h.post(PROJECTS, json!({ "name": "fresh" })).await;
    assert_eq!(fresh.status_code, 200);
    assert_eq!(body(&fresh)["path"], h.root.join("workspaces/acme/fresh"));
    // Re-creating over the empty shell it just made is the legit case (an abandoned project dir), and must not regress into a 409.
    let again = h.post(PROJECTS, json!({ "source": "empty", "name": "fresh" })).await;
    assert_eq!(again.status_code, 200);
    h.app.close().await.unwrap();
}

/// Every event's channel, type and workspace, and the next one's arrival.
#[derive(Default)]
struct Heard(RefCell<(Vec<String>, rt::Deferred<()>)>);
impl Sink for Heard {
    fn send(&self, data: &str) -> rt::Result<()> {
        let event = rt::json::parse(data)?;
        let mut heard = self.0.borrow_mut();
        heard.0.push(["/channel", "/type", "/payload/workspace"].map(|at| event.pointer(at).and_then(Value::as_str).unwrap_or("")).join(" "));
        std::mem::take(&mut heard.1).resolve(());
        Ok(())
    }
}

/// a workspace or project that changes is announced to every client; a refused change is not
#[rt::test]
async fn a_workspace_or_project_that_changes_is_announced_to_every_client_a_refused_change_is_not() {
    let (heard, broadcaster) = (Rc::new(Heard::default()), Rc::new(Broadcaster::new()));
    broadcaster.add(heard.clone());
    let h = Harness::with(Services { broadcaster: Some(broadcaster), ..Services::default() });
    let announced = async |method: &'static str, url: &'static str, payload: Value| {
        let event = heard.0.borrow().1.promise();
        assert_eq!(send(&h.app, method, url, payload).await.status_code, 200);
        event.await;
    };
    announced("POST", "/api/workspaces", json!({ "name": "acme" })).await;
    assert_eq!(h.post(PROJECTS, json!({ "name": ".." })).await.status_code, 400);
    for method in ["GET", "HEAD"] {
        call(&h.app, method, "/api/workspaces").await;
    }
    announced("POST", PROJECTS, json!({ "name": "shop" })).await;
    announced("PUT", "/api/workspaces/acme/projects/shop", json!({ "isArchived": true })).await;
    assert_eq!(heard.0.borrow().0, ["projects workspaces.changed acme"; 3]);
    h.app.close().await.unwrap();
}

/// a project name that is an existing FILE is refused, not a 500
#[rt::test]
async fn a_project_name_that_is_an_existing_file_is_refused() {
    let h = Harness::new();
    h.root.write("workspaces/acme/notes", "x");
    let res = h.post(PROJECTS, json!({ "source": "empty", "name": "notes" })).await;
    assert_eq!(res.status_code, 409);
    assert_eq!(body(&res)["code"], "DIRECTORY_NOT_EMPTY");
    h.app.close().await.unwrap();
}

/// Accounts that refuse every new repository, keeping the visibility asked for, and keep the accounts and the tokens they are asked to add.
#[derive(Default)]
struct NoMoreRepos(RefCell<Vec<RepoVisibility>>, RefCell<Vec<CreateAccountRequest>>, RefCell<Vec<Value>>);
#[async_trait(?Send)]
impl GitAccounts for NoMoreRepos {
    async fn add(&self, request: CreateAccountRequest) -> rt::Result<AccountSummary> {
        self.1.borrow_mut().push(request);
        Ok(AccountSummary::default())
    }
    async fn set_token(&self, id: &str, token: &str, token_expires_at: Option<&str>) -> rt::Result<()> {
        self.2.borrow_mut().push(json!([id, token, token_expires_at]));
        Ok(())
    }
    async fn create_repo(&self, _: &str, opts: &CreateRepoOpts) -> rt::Result<RepoSummary> {
        self.0.borrow_mut().push(opts.visibility);
        Err(rt::Error::new("no more repositories"))
    }
}

/// a new repository is public only when the request says so
#[rt::test]
async fn a_new_repository_is_public_only_when_the_request_says_so() {
    use RepoVisibility::{Private, Public};
    let accounts = Rc::new(NoMoreRepos::default());
    let h = Harness::with(Services { accounts: Some(accounts.clone()), ..Default::default() });
    h.root.write("daemon/workspaces.json", json!({ "workspaces": [{ "name": "acme", "createdAt": "", "gitAccountId": "acc-1" }] }).to_string());
    for visibility in [json!({ "visibility": "public" }), json!({ "visibility": "private" }), json!({ "visibility": "internal" }), json!({})] {
        let mut create = json!({ "source": "create", "owner": "octo", "name": "site" });
        create.as_object_mut().unwrap().extend(visibility.as_object().unwrap().clone());
        assert_eq!(body(&h.post(PROJECTS, create).await)["message"], "no more repositories");
    }
    assert_eq!(*accounts.0.borrow(), [Public, Private, Private, Private]);
    h.app.close().await.unwrap();
}

/// initialCommand is rejected when it is over-long or carries control bytes
#[rt::test]
async fn initial_command_is_rejected_when_it_is_over_long_or_carries_control_bytes() {
    let h = Harness::new();
    let create = |command: &str| h.post("/api/sessions", json!({ "kind": "shell", "refId": "sh", "initialCommand": command }));
    let bad = [
        &"a".repeat(4097),
        "echo hi\nrm -rf /",
        // An OSC title sequence: legitimate in a raw keystroke stream, never in a launch command a client asks the daemon to type on its
        // behalf.
        "echo \u{1b}]0;pwned\u{7}",
        "echo hi\r",
    ];
    for command in bad {
        let res = create(command).await;
        assert_eq!(res.status_code, 400, "{:?}", &command[..command.len().min(20)]);
        assert_eq!(body(&res)["code"], "INVALID_INITIAL_COMMAND");
    }
    // A valid request succeeds, so a blanket refusal cannot satisfy this test.
    let ok = create("npm create vite@latest . -- --template react-ts").await;
    assert_eq!(ok.status_code, 200, "{}", ok.body());
    h.app.close().await.unwrap();
}

/// a terminal launch naming an Agent Profile is refused, never silently Global
#[rt::test]
async fn a_terminal_launch_naming_an_agent_profile_is_refused() {
    let h = Harness::new();
    for kind in ["shell", "agent"] {
        let res = h.post("/api/sessions", json!({ "kind": kind, "refId": "sh", "profileId": "prof-1" })).await;
        assert_eq!(res.status_code, 400, "{kind}");
        let body = body(&res);
        assert_eq!(body["code"], "INVALID_PROFILE");
        assert_matches_re!(body["message"].as_str().unwrap(), "agent-chat");
    }
    // Absent or null: a plain terminal launch.
    for payload in [json!({ "kind": "shell", "refId": "sh" }), json!({ "kind": "shell", "refId": "sh", "profileId": null })] {
        let res = h.post("/api/sessions", payload.clone()).await;
        assert_eq!(res.status_code, 200, "{payload}");
    }
    h.app.close().await.unwrap();
}

/// a launch and a resize leave out what is no text or no number, and take whole cells
#[rt::test]
async fn a_launch_and_a_resize_leave_out_what_is_no_text_or_no_number() {
    let root = temp_dir("orquester-launch-fields-");
    let sessions = Rc::new(FakeSessions { created: Some(session(json!({}))), ..FakeSessions::default() });
    let app = server_with(config(), resolved_split(&root), Services { sessions: Some(sessions.clone()), ..Services::default() }, LOCAL);

    let launch = json!({ "kind": "shell", "refId": "sh", "title": 42, "cwd": "/w", "cols": 80.5, "rows": "24" });
    let res = send(&app, "POST", "/api/sessions", launch).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    for payload in [json!({ "cols": 100.9, "rows": 30 }), json!({ "cols": "100", "rows": null }), json!({})] {
        assert_eq!(send(&app, "POST", "/api/sessions/s/resize", payload).await.status_code, 204);
    }
    let launched = sessions.launched.borrow();
    let given: Vec<_> = launched.iter().map(|req| (req.ref_id.as_str(), req.title.as_deref(), req.cwd.as_deref(), req.cols, req.rows)).collect();
    assert_eq!(given, [("sh", None, Some("/w"), Some(80), None)]);
    assert_eq!(*sessions.resized.borrow(), [(100, 30), (0, 0), (0, 0)]);
    app.close().await.unwrap();
}

/// a workspace is not bound to a git account that is no text
#[rt::test]
async fn a_workspace_is_not_bound_to_a_git_account_that_is_no_text() {
    let h = Harness::new();
    sync::mkdir(&h.root.join("daemon"), MkdirOptions::RECURSIVE).unwrap();
    let res = h.post("/api/workspaces", json!({ "name": "acme", "gitAccountId": 42 })).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    assert_eq!(body(&res)["gitAccountId"], Value::Null);
    let stored = rt::json::parse(&sync::read_file_to_string(&h.root.join("daemon/workspaces.json")).unwrap()).unwrap();
    assert_eq!(stored["workspaces"][0]["name"], "acme");
    assert_eq!(stored["workspaces"][0].get("gitAccountId"), None);
    h.app.close().await.unwrap();
}

/// a git account is added from the fields that are text
#[rt::test]
async fn a_git_account_is_added_from_the_fields_that_are_text() {
    let accounts = Rc::new(NoMoreRepos::default());
    let h = Harness::with(Services { accounts: Some(accounts.clone()), ..Default::default() });
    let res = h.post("/api/accounts", json!({ "provider": "github", "label": 5, "token": "t" })).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    assert_eq!(*accounts.1.borrow(), [CreateAccountRequest::Github { label: String::new(), token: "t".into() }]);
    h.app.close().await.unwrap();
}

/// an expiry that is no text is not stored with a git account's token
#[rt::test]
async fn an_expiry_that_is_no_text_is_not_stored_with_a_git_accounts_token() {
    let accounts = Rc::new(NoMoreRepos::default());
    let h = Harness::with(Services { accounts: Some(accounts.clone()), ..Default::default() });
    for expiry in [json!(42), json!("2030-01-01")] {
        let res = h.post("/api/accounts/a/token", json!({ "token": "t", "tokenExpiresAt": expiry })).await;
        assert_eq!(res.status_code, 204, "{}", res.body());
    }
    assert_eq!(*accounts.2.borrow(), [json!(["a", "t", null]), json!(["a", "t", "2030-01-01"])]);
    h.app.close().await.unwrap();
}

/// a stash action whose sha is no text or whose index is no position is a 400
#[rt::test]
async fn a_stash_action_whose_sha_is_no_text_or_whose_index_is_no_position_is_a_400() {
    let root = temp_dir("orquester-stash-fields-");
    let app = server_with(config(), resolved_split(&root), Services { git: Some(GitService::new()), ..Services::default() }, LOCAL);
    let path = root.join("workspaces");
    sync::mkdir(&path, MkdirOptions::RECURSIVE).unwrap();
    for (index, sha, message) in [
        (json!(0), json!(5), "path, index and sha required."),
        (json!(0), json!(["a"]), "path, index and sha required."),
        (json!(1e300), json!("a"), "A stash index is required."),
    ] {
        let res = send(&app, "POST", "/api/git/stash/drop", json!({ "path": path, "index": index, "sha": sha })).await;
        assert_eq!((res.status_code, body(&res)["message"].as_str()), (400, Some(message)));
    }
    app.close().await.unwrap();
}

/// a to-do list or a file asked for with several names is refused
#[rt::test]
async fn a_to_do_list_or_a_file_asked_for_with_several_names_is_refused() {
    let h = Harness::new();
    for url in ["/api/todos?scope=project&refKey=a&refKey=b", "/api/fs/read?path=a&path=b"] {
        assert_eq!(call(&h.app, "GET", url).await.status_code, 400, "{url}");
    }
    h.app.close().await.unwrap();
}
