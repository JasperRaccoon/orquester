//! What the git and git-account routes make of odd input: cases of `src/index.ts` that its own tests leave out.
use crate::support::{InertSessions, LOCAL, body, call, send, server, session};
use async_trait::async_trait;
use orq_api_5::api_pkg::{AccountSummary, CreateAccountRequest, GitProviderId, RepoSummary, RepoVisibility};
use orq_providers_1::providers::types::CreateRepoOpts;
use orq_root_3::git::{GitService, GitServiceOptions};
use orq_root_7::daemon_index::{GitAccounts, Services};
use rt::process::ExecOutput;
use rt::testing::temp_dir;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// Accounts that keep what they are asked to add, and the visibility of the repositories they are asked to make: none is made.
#[derive(Default)]
struct Accounts(RefCell<Vec<CreateAccountRequest>>, RefCell<Vec<RepoVisibility>>);
#[async_trait(?Send)]
impl GitAccounts for Accounts {
    async fn add(&self, request: CreateAccountRequest) -> rt::Result<AccountSummary> {
        self.0.borrow_mut().push(request);
        Ok(AccountSummary::default())
    }
    async fn list(&self) -> rt::Result<Vec<AccountSummary>> {
        let account = |id: &str, provider| AccountSummary { id: id.into(), provider, ..Default::default() };
        Ok(vec![account("hub", GitProviderId::Github), account("cloud", GitProviderId::BitbucketCloud), account("dc", GitProviderId::BitbucketServer)])
    }
    async fn create_repo(&self, _: &str, opts: &CreateRepoOpts) -> rt::Result<RepoSummary> {
        self.1.borrow_mut().push(opts.visibility);
        Err(rt::Error::new("not made"))
    }
}

#[rt::test]
async fn a_new_account_is_refused_by_its_unknown_provider_and_never_for_a_field_that_is_not_read() {
    let root = temp_dir("orquester-git-accounts-");
    let accounts = Rc::new(Accounts::default());
    let app = server(&root, Services { accounts: Some(accounts.clone()), ..Services::default() }, LOCAL);

    let unknown = send(&app, "POST", "/api/accounts", json!({ "provider": "gitlab", "label": "l", "token": "t" })).await;
    assert_eq!(unknown.status_code, 500);
    assert_eq!(body(&unknown), json!({ "code": "ACCOUNT_ERROR", "message": "Unknown git provider: gitlab" }));
    assert!(accounts.0.borrow().is_empty());

    // No provider is GitHub, which reads neither an email nor an expiry.
    let odd = json!({ "provider": null, "label": "l", "token": "t", "email": 5, "tokenExpiresAt": {} });
    let added = send(&app, "POST", "/api/accounts", odd).await;
    assert_eq!(added.status_code, 200, "{}", added.body());
    assert_eq!(*accounts.0.borrow(), [CreateAccountRequest::Github { label: "l".into(), token: "t".into() }]);
    app.close().await.unwrap();
}

/// git reads what it is given (`--skip=NaN` is 0 to git 2.43); a limit that is not positive is the default one.
#[rt::test]
async fn an_odd_log_skip_or_limit_goes_to_git_as_the_number_it_parses_to() {
    let root = temp_dir("orquester-git-log-");
    let asked: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = asked.clone();
    let git = GitService::with_options(GitServiceOptions {
        runner: Some(Rc::new(move |_, args: Vec<String>, _| {
            seen.borrow_mut().push(args[args.len() - 3..].join(" "));
            Box::pin(async { Ok(ExecOutput { stdout: "sha\u{1f}sh\0".into(), ..Default::default() }) })
        })),
        ..Default::default()
    });
    let app = server(&root, Services { git: Some(git), ..Services::default() }, LOCAL);
    let cases = [
        ("skip=x&limit=x", "--skip=NaN -n 50"),
        ("skip=-5&limit=-4", "--skip=-5 -n 50"),
        ("skip=&limit=", "--skip=0 -n 50"),
        ("skip=7.9&limit=3x", "--skip=7 -n 3"),
        ("skip=-0&limit=0", "--skip=0 -n 50"),
        ("skip=9223372036854775808&limit=99999999999999999999999", "--skip=9223372036854776000 -n 1e+23"),
        ("skip=2&skip=9&limit=4&limit=1", "--skip=2 -n 4"),
    ];
    for (query, expected) in cases {
        let page = body(&call(&app, "GET", &format!("/api/git/log?path={}&{query}", root.path())).await);
        assert_eq!(page[0]["sha"], "sha", "{query}");
        assert_eq!(asked.borrow_mut().pop().unwrap(), expected, "{query}");
    }
    app.close().await.unwrap();
}

/// V8 has other words for a property that is missing than for one of the wrong type. To `git add`, what has no length is no
/// file, and a file is what a process gets of it.
#[rt::test]
async fn a_field_of_the_wrong_type_is_answered_with_the_error_of_reading_it() {
    let root = temp_dir("orquester-odd-fields-");
    let asked: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = asked.clone();
    let git = GitService::with_options(GitServiceOptions {
        runner: Some(Rc::new(move |_, args: Vec<String>, _| {
            seen.borrow_mut().push(args[args.len() - 2..].join(" "));
            Box::pin(async { Ok(ExecOutput::default()) })
        })),
        ..Default::default()
    });
    let sessions = InertSessions::listing(vec![session(json!({ "id": "s1" }))]);
    let accounts = Some(Rc::new(Accounts::default()) as Rc<dyn GitAccounts>);
    let app = server(&root, Services { git: Some(git), sessions: Some(sessions), accounts, ..Services::default() }, LOCAL);
    let cases = [
        ("POST", "/api/sessions/reorder", json!({}), "Cannot read properties of undefined (reading 'forEach')"),
        ("POST", "/api/sessions/reorder", json!({ "ids": null }), "Cannot read properties of null (reading 'forEach')"),
        ("POST", "/api/sessions/reorder", json!({ "ids": "s1" }), "ids.forEach is not a function"),
        ("PUT", "/api/sessions/s1", json!({ "title": 5 }), "title.trim is not a function"),
        ("POST", "/api/accounts/a/token", json!({ "token": 5 }), "token?.trim is not a function"),
        ("POST", "/api/git/checkout", json!({ "branch": 5 }), "branch?.trim is not a function"),
        ("POST", "/api/git/discard", json!({ "files": 5 }), "files.map is not a function"),
        ("POST", "/api/git/discard", json!({ "files": [null] }), "Cannot read properties of null (reading 'replace')"),
    ];
    for (method, path, mut given, expected) in cases {
        given["path"] = root.path().into();
        let refused = send(&app, method, path, given.clone()).await;
        assert_eq!((refused.status_code, body(&refused)["message"].as_str()), (500, Some(expected)), "{path} {given}");
    }
    assert!(asked.borrow().is_empty());
    for (files, expected) in [(json!(5), "add -A"), (json!("x"), "-- :(top,literal)x"), (json!(["a", 5]), ":(top,literal)a :(top,literal)5")] {
        send(&app, "POST", "/api/git/stage", json!({ "path": root.path(), "files": files })).await;
        assert_eq!(asked.borrow_mut().pop().unwrap(), expected);
    }
    // A parameter given several times is a list: no string, but neither missing nor empty.
    let path = root.path();
    let text = "The \"paths[0]\" argument must be of type string. Received an instance of Array";
    for (url, status, expected) in [
        (format!("/api/git/status?path={path}&path="), 500, text),
        (format!("/api/git/commit?path={path}&sha=a&sha=b"), 500, "sha.trim is not a function"),
        (format!("/api/git/log?path={path}&path=b"), 500, text),
        ("/api/git/log?path=".to_owned(), 400, "path required."),
    ] {
        let refused = call(&app, "GET", &url).await;
        assert_eq!((refused.status_code, body(&refused)["message"].as_str()), (status, Some(expected)), "{url}");
    }
    asked.borrow_mut().clear();
    call(&app, "GET", &format!("/api/git/diff?path={path}&file=x&file=y")).await;
    assert_eq!(asked.borrow()[0], "-- :(top,literal)x,y");
    asked.borrow_mut().clear();
    call(&app, "GET", &format!("/api/git/diff?path={path}&file=x&relativeTo=project")).await;
    assert_eq!(asked.borrow()[0], "-- :(literal)x");
    assert_eq!(send(&app, "PUT", "/api/sessions/none", json!({ "title": 5 })).await.status_code, 404);
    let refused = send(&app, "PUT", "/api/agent-accounts/defaults", json!(5)).await;
    assert_eq!(body(&refused)["message"], "Cannot use 'in' operator to search for 'claude' in 5");
    app.close().await.unwrap();
}

#[rt::test]
async fn a_repository_without_a_visibility_gets_the_one_its_provider_reads_into_that() {
    use RepoVisibility::{Private, Public};
    for (account, unsaid) in [("hub", Public), ("cloud", Public), ("dc", Private)] {
        let root = temp_dir("orquester-repo-visibility-");
        root.write("workspaces.json", &json!({ "workspaces": [{ "name": "acme", "createdAt": "", "gitAccountId": account }] }).to_string());
        let accounts = Rc::new(Accounts::default());
        let app = server(&root, Services { accounts: Some(accounts.clone()), ..Services::default() }, LOCAL);
        for said in [json!("private"), json!("public"), json!("internal"), json!(null)] {
            let create = json!({ "source": "create", "name": "site", "owner": "o", "visibility": said });
            send(&app, "POST", "/api/workspaces/acme/projects", create).await;
        }
        assert_eq!(*accounts.1.borrow(), [Private, Public, unsaid, unsaid], "{account}");
        app.close().await.unwrap();
    }
}
