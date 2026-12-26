//! What the git and git-account routes make of odd input: cases of `src/index.ts` that its own tests leave out.
use crate::support::{LOCAL, body, call, send, server};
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

#[rt::test]
async fn a_log_skip_that_is_no_number_is_an_empty_page_and_such_a_limit_is_the_default_one() {
    let root = temp_dir("orquester-git-log-");
    let git = GitService::with_options(GitServiceOptions {
        runner: Some(Rc::new(|_, args: Vec<String>, _| {
            assert_eq!(args[args.len() - 2..], ["-n", "50"]);
            Box::pin(async { Ok(ExecOutput { stdout: "sha\u{1f}sh\0".into(), ..Default::default() }) })
        })),
        ..Default::default()
    });
    let app = server(&root, Services { git: Some(git), ..Services::default() }, LOCAL);
    let page = async |query: &str| body(&call(&app, "GET", &format!("/api/git/log?path={}{query}", root.path())).await);
    assert_eq!(page("&limit=x").await[0]["sha"], "sha");
    assert_eq!(page("&skip=x").await, json!([]));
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
