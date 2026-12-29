//! Port of apps/daemon/src/boxes/github/blacksmith-setup.test.ts
use super::*;
use crate::boxes::service::settings::BlacksmithTailnetJoin;
use orq_boxes_github_1::boxes::github::control_repo::BLACKSMITH_APP_INSTALL_URL;
use orq_boxes_github_1::boxes::github::fake_github::{FakeGithub, FakeGithubOptions, FakeInstallation, FakeInstallations};
use orq_boxes_github_1::boxes::github::workflow_template::{BLACKSMITH_DEVICE_CACHE_WORKFLOW_PATH, BLACKSMITH_WORKFLOW_PATH, BlacksmithOs};
use orq_boxes_providers_2::boxes::providers::blacksmith::{DeviceCacheWarmState, blacksmith_adapter};
use rt::abort::AbortController;
use rt::fetch::{FetchOverrideGuard, fetch_fn, override_fetch};
use rt::re;
use rt::url::Url;
use serde_json::{Value, json};
use std::cell::RefCell;

const TOKEN: &str = "ghp_TESTTOKEN0123456789";
const DAEMON_URL: &str = "https://orq.example.com/base";
const REPO: &str = "Org/orquester-macos-boxes";

/// The driver, and the fake GitHub behind this thread's `fetch` while it lives.
struct World {
    github: Rc<FakeGithub>,
    driver: Rc<dyn BlacksmithSetupDriver>,
    _fetch: FetchOverrideGuard,
}
fn setup(options: FakeGithubOptions) -> World {
    let github = FakeGithub::new(options);
    World { _fetch: override_fetch(github.fetch()), github, driver: create_blacksmith_setup_driver(BlacksmithSetupDriverOptions::default()) }
}
fn defaults() -> FakeGithubOptions {
    FakeGithubOptions::new(TOKEN)
}
impl World {
    /// The requests that change something.
    fn writes(&self) -> usize {
        self.github.calls.borrow().iter().filter(|call| call.method == "PUT" || call.method == "POST").count()
    }
    fn file(&self, path: &str) -> String {
        self.github.repos.borrow()[REPO].files[path].content.clone()
    }
}
fn signal() -> AbortSignal {
    AbortSignal::never()
}
fn control(tailscale: Option<BlacksmithTailnetJoin>) -> EnsureControlRepoOptions {
    EnsureControlRepoOptions { daemon_url: DAEMON_URL.into(), tailscale, signal: signal() }
}
fn passed(message: &str) -> BlacksmithCheck {
    Ok(Some(message.into()))
}
fn refused(message: &str, action_url: &str) -> BlacksmithCheck {
    Err(BlacksmithActionNeeded { message: message.into(), action_url: Some(action_url.into()) })
}
fn mock_clock() {
    rt::time::mock_now(rt::date::parse_ms("2026-10-20T12:00:00Z").unwrap());
}
fn dispatch_inputs(content: &str) -> Value {
    yaml_js::parse(content, &yaml_js::Options::default()).unwrap().to_json()["on"]["workflow_dispatch"]["inputs"].clone()
}

/// checkAccount needs a classic token with repo and workflow, and points at the tokens page
#[rt::test]
async fn check_account_needs_a_classic_token() {
    let check = async |options| setup(options).driver.check_account(TOKEN, signal()).await.unwrap();
    assert_eq!(check(defaults()).await, passed("Signed in as octo."));

    let no_workflow = check(FakeGithubOptions { scopes: Some("repo, read:org".into()), ..defaults() }).await.unwrap_err();
    assert!(no_workflow.message.contains("Add the workflow scope"), "{no_workflow:?}");
    assert_eq!(no_workflow.action_url.as_deref(), Some("https://github.com/settings/tokens"));

    let fine_grained = check(FakeGithubOptions { scopes: None, ..defaults() }).await;
    let expected = refused("Use a classic personal access token with the repo and workflow scopes.", "https://github.com/settings/tokens");
    assert_eq!(fine_grained, expected);

    let rejected = check(FakeGithubOptions::new("another-token")).await.unwrap_err();
    assert!(rejected.message.contains("rejected this account's token"), "{rejected:?}");
    assert!(!format!("{rejected:?}").contains(TOKEN));

    let w = setup(defaults());
    w.driver.check_account(TOKEN, signal()).await.unwrap().unwrap();
    let paths: Vec<String> = w.github.calls.borrow().iter().map(|call| call.path.clone()).collect();
    assert_eq!(paths, ["/user"], "the account check makes one org-less call");
}

/// checkOrg sends each membership problem to the page that fixes it
#[rt::test]
async fn check_org_sends_each_problem_to_its_page() {
    let check = async |options| setup(options).driver.check_org(TOKEN, "Org", signal()).await.unwrap();
    let member = |may_create| FakeGithubOptions { role: Some(GithubOrgRole::Member), members_can_create_private_repos: may_create, ..defaults() };
    assert_eq!(check(defaults()).await, passed("octo is an owner of Org."));
    assert_eq!(check(member(Some(true))).await, passed("octo is a member of Org."));

    let outsider = check(FakeGithubOptions { role: None, ..defaults() }).await;
    assert_eq!(outsider, refused("octo is not a member of Org.", "https://github.com/orgs/Org/people"));

    let sso = "Resource protected by organization SAML enforcement. You must grant your Personal Access token access to this organization.";
    let blocked = check(FakeGithubOptions { membership_refusal: Some(sso.into()), ..defaults() }).await;
    assert_eq!(blocked, refused(&format!("GitHub refused to show octo's membership of Org: {sso}"), "https://github.com/settings/tokens"));

    let invited = check(FakeGithubOptions { membership_state: GithubMembershipState::Pending, ..defaults() }).await;
    assert_eq!(invited, refused("Accept the invitation to Org on GitHub first.", "https://github.com/orgs/Org/invitation"));

    let restricted = check(member(Some(false))).await.unwrap_err();
    assert!(restricted.message.contains("cannot create private repositories in Org"), "{restricted:?}");
    assert_eq!(restricted.action_url.as_deref(), Some("https://github.com/organizations/Org/settings/member_privileges"));

    let unknown = check(member(None)).await.unwrap().unwrap_or_default();
    assert!(unknown.contains("does not say whether members may create private repositories"), "{unknown}");

    let scopes = check(FakeGithubOptions { scopes: Some("repo".into()), ..defaults() }).await.unwrap_err();
    assert_eq!(scopes.action_url.as_deref(), Some("https://github.com/settings/tokens"));
}

/// checkApp: installed, missing, suspended, selected repositories, or not visible to this token
#[rt::test]
async fn check_app_tells_the_installations_apart() {
    let check = async |options| setup(options).driver.check_app(TOKEN, "Org", signal()).await.unwrap();
    let installed = |app_slug: &str, repository_selection: &str, suspended_at: Option<&str>| {
        let app = FakeInstallation {
            app_slug: app_slug.into(),
            repository_selection: repository_selection.into(),
            suspended_at: suspended_at.map(str::to_owned),
        };
        FakeGithubOptions { installations: FakeInstallations::List(vec![app]), ..defaults() }
    };
    assert_eq!(check(defaults()).await, passed("The Blacksmith GitHub App is installed on Org."));

    let missing = check(installed("vercel", "all", None)).await;
    let message = "Install the Blacksmith GitHub App on Org (an org owner must approve it), then run the checks again.";
    assert_eq!(missing, refused(message, BLACKSMITH_APP_INSTALL_URL));

    let suspended = check(installed("blacksmith-sh", "all", Some("2026-10-01T00:00:00Z"))).await.unwrap_err();
    assert!(suspended.message.contains("suspended on Org"), "{suspended:?}");
    assert_eq!(suspended.action_url.as_deref(), Some("https://github.com/organizations/Org/settings/installations"));

    let selected = check(installed("blacksmith-sh", "selected", None)).await.unwrap().unwrap_or_default();
    assert!(selected.contains("include Org/orquester-macos-boxes"), "{selected}");

    // A member's token cannot list installations; the test run tells.
    let hidden = check(FakeGithubOptions { installations: FakeInstallations::Forbidden, ..defaults() }).await.unwrap().unwrap_or_default();
    assert!(hidden.contains("Could not verify the Blacksmith GitHub App on Org"), "{hidden}");
    assert!(hidden.contains(BLACKSMITH_APP_INSTALL_URL), "{hidden}");
}

/// ensureControlRepo creates the private repo, commits the workflow, waits until GitHub lists it, and is idempotent
#[rt::test(paused)]
async fn ensure_control_repo_is_idempotent() {
    mock_clock();
    let w = setup(defaults());
    w.github.workflow_get_404s.set(2);
    let result = w.driver.ensure_control_repo(TOKEN, "Org", control(None)).await.unwrap();
    assert_eq!(result, BlacksmithControlRepo { repo: REPO.into(), workflow_file: BLACKSMITH_WORKFLOW_FILE.into() });
    assert!(w.github.repos.borrow()[REPO].private);
    let inputs = dispatch_inputs(&w.file(BLACKSMITH_WORKFLOW_PATH));
    assert_eq!(inputs["os"]["options"], json!(["macos", "linux"]));
    assert_eq!(inputs["prepare"]["options"], json!(["none", "devices"]));
    assert!(dispatch_inputs(&w.file(BLACKSMITH_DEVICE_CACHE_WORKFLOW_PATH))["request_id"].is_object());

    let writes = w.writes();
    assert_eq!(w.driver.ensure_control_repo(TOKEN, "Org", control(None)).await.unwrap(), result);
    assert_eq!(w.writes(), writes, "a second run writes nothing");
    let setup = BlacksmithAdapterSetup { token: TOKEN.into(), org: "Org".into(), repo: result.repo, workflow_file: result.workflow_file, tailscale: None };
    let credentials = w.driver.adapter_credentials(&setup);
    let validated = blacksmith_adapter().validate(&credentials, &ProviderCallOptions { signal: signal() }).await.unwrap();
    assert_eq!(validated, Ok(()));
}

/// ensureControlRepo over the tailnet commits the workflow that joins it with the federated identity
#[rt::test(paused)]
async fn ensure_control_repo_over_the_tailnet() {
    mock_clock();
    let w = setup(defaults());
    let tailscale = BlacksmithTailnetJoin { oauth_client_id: "kJ2x7CNTRL".into(), audience: "api.tailscale.com/kJ2x7CNTRL".into() };
    w.driver.ensure_control_repo(TOKEN, "Org", control(Some(tailscale.clone()))).await.unwrap();
    let content = w.file(BLACKSMITH_WORKFLOW_PATH);
    assert!(content.contains("uses: tailscale/github-action@v4"));
    assert!(content.contains(r#"oauth-client-id: "kJ2x7CNTRL""#));

    // The adapter re-commits from the same template at create: the join travels in its credentials.
    let credentials = w.driver.adapter_credentials(&BlacksmithAdapterSetup {
        token: TOKEN.into(),
        org: "Org".into(),
        repo: REPO.into(),
        workflow_file: BLACKSMITH_WORKFLOW_FILE.into(),
        tailscale: Some(tailscale),
    });
    let expected = json!({
        "githubToken": TOKEN,
        "org": "Org",
        "repo": REPO,
        "tailscaleClientId": "kJ2x7CNTRL",
        "tailscaleAudience": "api.tailscale.com/kJ2x7CNTRL"
    });
    assert_eq!(rt::json::to_value(&credentials), expected);
    let request = DeviceCacheWarmRequest { os: BlacksmithOs::Linux, size: None, image: None };
    let run = w.driver.dispatch_device_cache_warm(&credentials, &request, signal()).await.unwrap();
    let id: i64 = run.run_id.parse().unwrap();
    assert_eq!(w.github.runs.borrow()[&id].borrow().workflow_file, "orquester-device-cache.yml");
    assert!(w.file(BLACKSMITH_WORKFLOW_PATH).contains(r#"oauth-client-id: "kJ2x7CNTRL""#));
    let status = w.driver.device_cache_warm_status(&credentials, &run.run_id, signal()).await.unwrap();
    assert_eq!(status.state, DeviceCacheWarmState::Queued);
}

/// ensureControlRepo refuses a daemon URL the workflow cannot use, before touching GitHub
#[rt::test]
async fn ensure_control_repo_refuses_an_unusable_daemon_url() {
    let w = setup(defaults());
    let ensure = async |daemon_url: &str| {
        let options = EnsureControlRepoOptions { daemon_url: daemon_url.into(), ..control(None) };
        w.driver.ensure_control_repo(TOKEN, "Org", options).await.unwrap_err()
    };
    let http = ensure("http://orq.example.com").await;
    assert!(http.message().contains("over https"), "{http}");
    ensure("not a url").await;
    assert_eq!(w.github.calls.borrow().len(), 0);
}

/// every call honours the caller's signal and the injected API URL
#[rt::test]
async fn every_call_honours_the_signal_and_the_api_url() {
    let github = FakeGithub::new(defaults());
    let seen: Rc<RefCell<Vec<String>>> = Rc::default();
    let (via, origins) = (github.fetch(), seen.clone());
    let _fetch = override_fetch(fetch_fn(move |input, init| {
        let (via, origins) = (via.clone(), origins.clone());
        async move {
            if let Some(signal) = &init.signal {
                signal.throw_if_aborted()?;
            }
            let url = Url::parse(&input)?;
            origins.borrow_mut().push(url.origin().to_string());
            let path = re!(r"^\/api\/v3").replace(url.pathname(), "").to_string();
            via(format!("https://api.github.com{path}{}", url.search()), init).await
        }
    }));
    let driver = create_blacksmith_setup_driver(BlacksmithSetupDriverOptions { api_url: Some("https://ghe.example.com/api/v3".into()) });

    assert!(driver.check_account(TOKEN, signal()).await.unwrap().is_ok());
    seen.borrow_mut().dedup();
    assert_eq!(*seen.borrow(), ["https://ghe.example.com"]);

    let aborted = AbortController::new();
    aborted.abort_with(Error::new("stopped"));
    let options = EnsureControlRepoOptions { signal: aborted.signal(), ..control(None) };
    let errors = [
        driver.ensure_control_repo(TOKEN, "Org", options).await.unwrap_err(),
        driver.check_org(TOKEN, "Org", aborted.signal()).await.unwrap_err(),
        driver.check_app(TOKEN, "Org", aborted.signal()).await.unwrap_err(),
    ];
    for error in errors {
        assert!(error.message().contains("stopped"), "{error}");
    }
    assert_eq!(github.repos.borrow().len(), 0);
}
