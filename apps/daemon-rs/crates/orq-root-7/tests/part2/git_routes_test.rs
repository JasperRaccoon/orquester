//! What the git and git-account routes make of odd input: cases of `src/index.ts` that its own tests leave out.
use crate::support::{FakeSessions, LOCAL, body, call, send, server, session};
use async_trait::async_trait;
use orq_api_5::api_pkg::{AccountSummary, CreateAccountRequest};
use orq_root_3::git::{GitService, GitServiceOptions};
use orq_root_7::daemon_index::{GitAccounts, Services};
use rt::process::ExecOutput;
use rt::testing::temp_dir;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// Accounts that keep what they are asked to add.
#[derive(Default)]
struct Accounts(RefCell<Vec<CreateAccountRequest>>);
#[async_trait(?Send)]
impl GitAccounts for Accounts {
    async fn add(&self, request: CreateAccountRequest) -> rt::Result<AccountSummary> {
        self.0.borrow_mut().push(request);
        Ok(AccountSummary::default())
    }
}

/// an unknown git provider is a 400 that names it
#[rt::test]
async fn a_new_account_is_refused_by_its_unknown_provider_and_never_for_a_field_that_is_not_read() {
    let root = temp_dir("orquester-git-accounts-");
    let accounts = Rc::new(Accounts::default());
    let app = server(&root, Services { accounts: Some(accounts.clone()), ..Services::default() }, LOCAL);

    let unknown = send(&app, "POST", "/api/accounts", json!({ "provider": "gitlab", "label": "l", "token": "t" })).await;
    assert_eq!(unknown.status_code, 400);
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

/// a field of the wrong type is a 400 that names it
#[rt::test]
async fn a_field_of_the_wrong_type_is_a_400_that_names_it() {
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
    let sessions = FakeSessions::listing(vec![session(json!({ "id": "s1" }))]);
    let accounts = Some(Rc::new(Accounts::default()) as Rc<dyn GitAccounts>);
    let app = server(&root, Services { git: Some(git), sessions: Some(sessions), accounts, ..Services::default() }, LOCAL);
    let cases = [
        ("POST", "/api/sessions/reorder", json!({}), "ids must be a list of strings."),
        ("POST", "/api/sessions/reorder", json!({ "ids": "s1" }), "ids must be a list of strings."),
        ("PUT", "/api/sessions/s1", json!({ "title": 5 }), "title must be a string."),
        ("POST", "/api/accounts/a/token", json!({ "token": 5 }), "token must be a string."),
        ("POST", "/api/git/checkout", json!({ "path": ["a"] }), "path must be a string."),
        ("POST", "/api/git/checkout", json!({ "branch": 5 }), "branch must be a string."),
        ("POST", "/api/git/commit", json!({ "summary": "s", "description": 5 }), "description must be a string."),
        ("POST", "/api/git/stash", json!({ "message": 5 }), "message must be a string."),
        ("POST", "/api/git/stage", json!({ "files": 5 }), "files must be a list of strings."),
        ("POST", "/api/git/discard", json!({ "files": [null] }), "files must be a list of strings."),
    ];
    for (method, path, mut given, message) in cases {
        if given.get("path").is_none() {
            given["path"] = root.path().into();
        }
        let refused = send(&app, method, path, given).await;
        assert_eq!((refused.status_code, body(&refused)), (400, json!({ "code": "INVALID_REQUEST", "message": message })), "{path}");
    }
    // A parameter given several times is a list: no string, but neither missing nor empty.
    let path = root.path();
    for (url, message) in [
        (format!("/api/git/status?path={path}&path="), "path must be a string."),
        (format!("/api/git/commit?path={path}&sha=a&sha=b"), "sha must be a string."),
        (format!("/api/git/diff?path={path}&file=x&file=y"), "file must be a string."),
        ("/api/git/log?path=".to_owned(), "path required."),
    ] {
        let refused = call(&app, "GET", &url).await;
        assert_eq!((refused.status_code, body(&refused)["message"].as_str()), (400, Some(message)), "{url}");
    }
    assert!(asked.borrow().is_empty());
    call(&app, "GET", &format!("/api/git/diff?path={path}&file=x&relativeTo=project")).await;
    assert_eq!(asked.borrow()[0], "-- :(literal)x");
    app.close().await.unwrap();
}
