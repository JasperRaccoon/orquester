//! Port of apps/daemon/src/accounts-remote.test.ts
//!
//! The service's remote reads for the git trigger (ls-remote, PR/release listings) and the clone-at-a-ref path, driven through a fake exec and
//! a stubbed fetch: no git process touches a network, no request reaches a forge.
use super::*;
use rt::fetch::{FetchOverrideGuard, Headers, Response, ResponseInit, fetch_fn, override_fetch};
use rt::testing::TempDir;
use serde_json::json;
use std::cell::RefCell;

const SHA: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const TAG_OBJECT: &str = "7ada497f806e271f569e1399b5e61d17fcb77cb4";
const HELLO_SSH: &str = "git@github.com:octo-org/hello-world.git";
const REPO_SSH: &str = "git@github.com:o/r.git";
const REPO_HTTPS: &str = "https://github.com/o/r.git";

/// The accounts, their keys dir and a workspace, in a temp dir.
struct World {
    root: TempDir,
    keys_dir: String,
    workspace: String,
    ca_path: String,
}
impl World {
    fn new() -> Self {
        let root = rt::testing::temp_dir("orq-accounts-remote-");
        let (keys_dir, workspace) = (root.join("keys"), root.join("ws"));
        std::fs::create_dir_all(&workspace).unwrap();
        let ca_path = root.write("keys/dc.ca.pem", "-----BEGIN CERTIFICATE-----\nnot-a-real-cert\n-----END CERTIFICATE-----\n");
        let account = |fields: Value| {
            let mut account = json!({
                "gitName": "Test", "gitEmail": "test@example.invalid", "publicKey": "ssh-ed25519 AAAA test", "createdAt": "2026-09-28T00:00:00.000Z",
            });
            json::spread(account.as_object_mut().unwrap(), &fields);
            account
        };
        let accounts = [
            account(json!({ "id": "gh", "label": "gh", "provider": "github", "login": "octocat", "keyPath": "/k/gh", "token": "ghp_secret" })),
            account(json!({ "id": "gh-ssh-only", "label": "gh2", "provider": "github", "login": "octocat", "keyPath": "/k/gh2" })),
            account(json!({
                "id": "dc", "label": "dc", "provider": "bitbucket-server", "login": "jdoe", "baseUrl": "https://bb.corp.example/bitbucket",
                "caCertPath": ca_path, "sshHost": "bb.corp.example:7999", "keyPath": "/k/dc", "token": "dc-secret",
            })),
            account(json!({
                "id": "cloud", "label": "cloud", "provider": "bitbucket-cloud", "login": "jdoe", "email": "jdoe@example.invalid",
                "keyPath": "/k/cloud", "token": "ATATTsecret",
            })),
        ];
        root.write("accounts.json", json!({ "version": 1, "accounts": accounts }).to_string());
        Self { root, keys_dir, workspace, ca_path }
    }
    fn service(&self, exec: AccountsExec) -> Rc<AccountsService> {
        let options = AccountsServiceOptions { exec: Some(exec), refresh_known_hosts: Some(false) };
        AccountsService::new(self.root.join("accounts.json"), self.keys_dir.clone(), options)
    }
    fn in_workspace(&self, name: &str) -> String {
        path::join(&[&self.workspace, name])
    }
}

#[derive(Clone, Debug)]
struct Call {
    file: String,
    args: Vec<String>,
    options: AccountsExecOptions,
}
impl Call {
    fn env(&self, name: &str) -> Option<String> {
        self.options.env.as_ref()?.get(name).cloned()
    }
    fn ssh(&self) -> String {
        self.env("GIT_SSH_COMMAND").unwrap_or_default()
    }
}

/// A fake exec answering from a function (an error: a failed git) and recording every call.
struct FakeExec {
    exec: AccountsExec,
    calls: Rc<RefCell<Vec<Call>>>,
}
impl FakeExec {
    fn new(reply: impl Fn(&[String]) -> Result<String> + 'static) -> Self {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let log = calls.clone();
        let exec: AccountsExec = Rc::new(move |file, args, options| {
            let out = reply(&args).map(|stdout| ExecOutput { stdout, stderr: String::new() });
            log.borrow_mut().push(Call { file, args, options });
            Box::pin(async move { out })
        });
        Self { exec, calls }
    }
    fn silent() -> Self {
        Self::new(|_| Ok(String::new()))
    }
    fn failing(error: Error) -> Self {
        Self::new(move |_| Err(error.clone()))
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.borrow().clone()
    }
}

/// A git failure the way promisified execFile reports one.
fn git_failure(stderr: &str) -> Error {
    Error::new(format!("Command failed: git\n{stderr}")).with_prop("stderr", stderr).with_prop("code", 128)
}
fn git_timeout() -> Error {
    git_failure("").with_prop("killed", true).with_prop("signal", "SIGTERM").with_prop("code", Value::Null)
}

/// The `-c key=value` pairs' values, and the command after them.
fn split_config(args: &[String]) -> (Vec<&str>, Vec<&str>) {
    let mut args = args.iter().map(String::as_str).peekable();
    let mut config = vec![];
    while args.next_if_eq(&"-c").is_some() {
        config.extend(args.next());
    }
    (config, args.collect())
}
fn command(args: &[String]) -> Vec<&str> {
    split_config(args).1
}
fn config_of(args: &[String]) -> Vec<&str> {
    split_config(args).0
}
fn has(args: &[String], arg: &str) -> bool {
    args.iter().any(|a| a == arg)
}

fn git_remote_error(error: Error) -> GitRemoteError {
    error.downcast_ref::<GitRemoteError>().unwrap_or_else(|| panic!("no GitRemoteError: {error:?}")).clone()
}
fn account_error(error: Error) -> AccountError {
    error.downcast_ref::<AccountError>().unwrap_or_else(|| panic!("no AccountError: {error:?}")).clone()
}

// lsRemote.

/// "lsRemote over SSH pins the account key, BatchMode, no prompt, 30 s, no shell"
#[rt::test]
async fn ls_remote_over_ssh_pins_the_account_key() {
    let world = World::new();
    let fake = FakeExec::new(|_| {
        Ok(format!(
            "ref: refs/heads/main\tHEAD\n{SHA}\tHEAD\n{SHA}\trefs/heads/main\n{TAG_OBJECT}\trefs/tags/v1\n{SHA}\trefs/tags/v1^{{}}\n{SHA}\trefs/pull/7/head"
        ))
    });
    let result = world.service(fake.exec.clone()).ls_remote(Some("gh"), HELLO_SSH, LsRemoteOptions::default()).await.unwrap();
    assert_eq!(
        json::to_value(&result),
        json!({ "heads": { "main": SHA }, "tags": { "v1": { "sha": TAG_OBJECT, "commit": SHA } }, "defaultBranch": "main" })
    );
    let calls = fake.calls();
    let [call] = &calls[..] else { panic!("{} calls", calls.len()) };
    assert_eq!(call.file, "git");
    assert_eq!(command(&call.args)[0], "ls-remote");
    assert!(has(&call.args, "--symref"));
    assert_eq!(call.args[call.args.len() - 2..], ["--", HELLO_SSH]);
    assert_eq!(call.env("GIT_TERMINAL_PROMPT").as_deref(), Some("0"));
    let ssh = call.ssh();
    assert!(rt::re!(r#"(?:^|\s)-i\s+["']?\/k\/gh["']?(?:\s|$)"#).test(&ssh), "{ssh}");
    assert!(rt::re!(r"(?:^|\s)-o\s*IdentitiesOnly=yes(?:\s|$)").test(&ssh), "{ssh}");
    assert!(rt::re!(r"(?:^|\s)-o\s*StrictHostKeyChecking=accept-new(?:\s|$)").test(&ssh), "{ssh}");
    assert!(rt::re!(r"(?:^|\s)-o\s*BatchMode=yes(?:\s|$)").test(&ssh), "{ssh}");
    assert_eq!(call.options.timeout, Some(30_000));
    // The token never reaches argv.
    assert!(!call.args.concat().contains("ghp_secret"));
}

/// "lsRemote over HTTPS uses the credential store and the DC CA bundle; defaultBranch:false narrows"
#[rt::test]
async fn ls_remote_over_https_uses_the_credential_store_and_the_ca_bundle() {
    let world = World::new();
    let fake = FakeExec::new(|_| Ok(format!("{SHA}\trefs/heads/master\n")));
    let url = "https://bb.corp.example/bitbucket/scm/PRJ/api.git";
    let options = LsRemoteOptions { default_branch: Some(false), timeout_ms: Some(5_000) };
    let result = world.service(fake.exec.clone()).ls_remote(Some("dc"), url, options).await.unwrap();
    assert_eq!(json::to_value(&result), json!({ "heads": { "master": SHA }, "tags": {} }));
    let call = fake.calls().remove(0);
    let mut config = config_of(&call.args);
    config.sort_unstable();
    let credentials = path::join(&[&world.keys_dir, "dc.git-credentials"]);
    assert_eq!(config, [format!("credential.helper=store --file={credentials}"), format!("http.sslCAInfo={}", world.ca_path)]);
    assert_eq!(command(&call.args)[0], "ls-remote");
    assert!(has(&call.args, "--heads") && has(&call.args, "--tags"));
    assert_eq!(call.args[call.args.len() - 2..], ["--", url]);
    assert_eq!(call.env("GIT_SSH_COMMAND"), rt::env::get("GIT_SSH_COMMAND"));
    assert_eq!(call.options.timeout, Some(5_000));
    assert!(!format!("{call:?}").contains("dc-secret"));
}

/// "lsRemote on a Bitbucket account pins the daemon-owned known_hosts"
#[rt::test]
async fn ls_remote_on_a_bitbucket_account_pins_the_daemon_known_hosts() {
    let world = World::new();
    let fake = FakeExec::silent();
    let url = "git@ssh.bitbucket.org:acme/web-app.git";
    world.service(fake.exec.clone()).ls_remote(Some("cloud"), url, LsRemoteOptions::default()).await.unwrap();
    let ssh = fake.calls()[0].ssh();
    assert!(rt::re!(r#"(?:^|\s)-i\s+["']?\/k\/cloud["']?(?:\s|$)"#).test(&ssh), "{ssh}");
    assert!(ssh.contains(&format!("UserKnownHostsFile=\"{}\"", path::join(&[&world.keys_dir, "known_hosts"]))), "{ssh}");
    assert!(rt::re!(r"(?:^|\s)-o\s*BatchMode=yes(?:\s|$)").test(&ssh), "{ssh}");
}

/// "lsRemote anonymously resets every credential helper"
#[rt::test]
async fn ls_remote_anonymously_resets_every_credential_helper() {
    let world = World::new();
    let fake = FakeExec::silent();
    let url = "https://github.com/octo-org/hello-world";
    world.service(fake.exec.clone()).ls_remote(None, url, LsRemoteOptions::default()).await.unwrap();
    assert_eq!(config_of(&fake.calls()[0].args), ["credential.helper="]);
}

/// "lsRemote refuses an anonymous SSH read (it would offer this host's own keys) and points at https"
#[rt::test]
async fn ls_remote_refuses_an_anonymous_ssh_read() {
    let world = World::new();
    let fake = FakeExec::silent();
    for url in [HELLO_SSH, "ssh://git@github.com/octo-org/hello-world.git"] {
        let error = world.service(fake.exec.clone()).ls_remote(None, url, LsRemoteOptions::default()).await.unwrap_err();
        assert_eq!(git_remote_error(error).kind, GitRemoteErrorKind::Unsupported, "{url}");
    }
    assert!(fake.calls().is_empty());
}

/// "lsRemote refuses unsafe URLs before running anything"
#[rt::test]
async fn ls_remote_refuses_unsafe_urls() {
    let world = World::new();
    let fake = FakeExec::silent();
    for url in ["--upload-pack=touch /tmp/x", "file:///etc", "ext::sh -c id", "https://h/o/r\nx"] {
        let error = git_remote_error(world.service(fake.exec.clone()).ls_remote(None, url, LsRemoteOptions::default()).await.unwrap_err());
        assert_eq!((error.kind, error.status), (GitRemoteErrorKind::Unsupported, 400), "{url}");
    }
    assert!(fake.calls().is_empty());
}

/// "lsRemote classifies failures: auth, not found, timeout — and redacts userinfo"
#[rt::test]
async fn ls_remote_classifies_failures_and_redacts_userinfo() {
    let world = World::new();
    let failed = async |error: Error, account: Option<&str>, url: &str, options: LsRemoteOptions| {
        git_remote_error(world.service(FakeExec::failing(error).exec).ls_remote(account, url, options).await.unwrap_err())
    };
    let default = LsRemoteOptions::default();

    let failure = git_failure("fatal: Authentication failed for 'https://u:hunter2@github.com/o/r.git/'");
    let error = failed(failure, None, REPO_HTTPS, default).await;
    assert_eq!(error.kind, GitRemoteErrorKind::Auth);
    assert!(!error.message.contains("hunter2"));

    let failure = git_failure("git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.");
    assert_eq!(failed(failure, Some("gh"), REPO_SSH, default).await.kind, GitRemoteErrorKind::Auth);

    let failure = git_failure("remote: Repository not found.\nfatal: repository 'https://github.com/o/r.git/' not found");
    assert_eq!(failed(failure, None, REPO_HTTPS, default).await.kind, GitRemoteErrorKind::NotFound);

    let slow = LsRemoteOptions { timeout_ms: Some(2_000), ..default };
    assert_eq!(failed(git_timeout(), None, REPO_HTTPS, slow).await.kind, GitRemoteErrorKind::Timeout);

    let error = world.service(FakeExec::silent().exec).ls_remote(Some("nope"), REPO_HTTPS, default).await.unwrap_err();
    assert_eq!(account_error(error).status, 404);
}

// cloneRepo at a ref.

/// "cloneRepo without options is the New Project dialog's clone: no ceiling, git's prompting untouched"
#[rt::test]
async fn clone_without_options_has_no_ceiling_and_leaves_prompting() {
    let world = World::new();
    let fake = FakeExec::silent();
    world.service(fake.exec.clone()).clone_repo("gh", REPO_SSH, "r", &world.workspace, &CloneOptions::default()).await.unwrap();
    let calls = fake.calls();
    let [call] = &calls[..] else { panic!("{} calls", calls.len()) };
    assert_eq!(call.args, ["clone", "--", REPO_SSH, "r"]);
    assert_eq!(call.options.cwd.as_ref(), Some(&world.workspace));
    assert_eq!(call.env("GIT_TERMINAL_PROMPT"), rt::env::get("GIT_TERMINAL_PROMPT"));
    assert!(rt::re!(r#"(?:^|\s)-i\s+["']?\/k\/gh["']?(?:\s|$)"#).test(&call.ssh()));
    assert_eq!(call.options.timeout, None);
}

/// "an unattended clone (a workflow's) gets a prompt-free env and a 10 min ceiling"
#[rt::test]
async fn an_unattended_clone_gets_a_prompt_free_env_and_a_ceiling() {
    let world = World::new();
    let fake = FakeExec::silent();
    let options = CloneOptions { unattended: true, ..Default::default() };
    world.service(fake.exec.clone()).clone_repo("gh", REPO_HTTPS, "r2", &world.workspace, &options).await.unwrap();
    let call = fake.calls().remove(0);
    assert_eq!(call.env("GIT_TERMINAL_PROMPT").as_deref(), Some("0"));
    let timeout = call.options.timeout.unwrap_or(0);
    assert!(timeout > 9 * 60_000 && timeout <= 10 * 60_000, "{timeout}");
}

fn at_ref(r#ref: &str) -> CloneOptions {
    CloneOptions { r#ref: Some(r#ref.to_owned()), ..Default::default() }
}

/// "cloneRepo removes the clone when the sha cannot be checked out"
#[rt::test]
async fn a_clone_whose_sha_cannot_be_checked_out_is_removed() {
    let world = World::new();
    let dest = world.in_workspace("wf-d");
    let fake = FakeExec::new(|args| match command(args)[0] {
        "clone" => Ok(String::new()),
        _ => Err(git_failure(&format!("fatal: couldn't find remote ref {SHA}"))),
    });
    std::fs::create_dir_all(&dest).unwrap(); // what the real clone would have created
    let error = world.service(fake.exec.clone()).clone_repo("gh", REPO_SSH, "wf-d", &world.workspace, &at_ref(SHA)).await.unwrap_err();
    let error = account_error(error);
    assert_eq!(error.status, 400);
    assert!(error.message.contains(SHA));
    assert!(!sync::exists(&dest));
}

/// "cloneRepo: a missing branch name is a clone failure, a bad ref never runs, a timeout says so"
#[rt::test]
async fn a_missing_branch_a_bad_ref_and_a_timeout_each_fail_their_way() {
    let world = World::new();
    let missing = FakeExec::failing(git_failure("fatal: Remote branch nope not found in upstream origin"));
    let error = world.service(missing.exec.clone()).clone_repo("gh", REPO_SSH, "wf-f", &world.workspace, &at_ref("nope")).await.unwrap_err();
    assert_eq!(account_error(error).status, 502);
    assert_eq!(missing.calls().len(), 1);

    let none = FakeExec::silent();
    for r#ref in ["-b", "has space", &"x".repeat(251), ""] {
        let error = world.service(none.exec.clone()).clone_repo("gh", REPO_SSH, "wf-g", &world.workspace, &at_ref(r#ref)).await.unwrap_err();
        assert_eq!(account_error(error).status, 400, "{ref:?}");
    }
    assert!(none.calls().is_empty());

    let options = CloneOptions { timeout_ms: Some(3_000), ..Default::default() };
    let slow = world.service(FakeExec::failing(git_timeout()).exec);
    let error = git_remote_error(slow.clone_repo("gh", REPO_SSH, "wf-h", &world.workspace, &options).await.unwrap_err());
    assert_eq!((error.kind, error.status), (GitRemoteErrorKind::Timeout, 504));
}

// clone: SSH key refused, then HTTPS.

const REFUSED: &str = "Cloning into 'r'...\ngit@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.\n";

/// "isSshKeyRefusal tells an SSH-layer refusal from a repository's answer"
#[test]
fn is_ssh_key_refusal_tells_a_refusal_from_a_repositorys_answer() {
    for (stderr, refused) in [
        (REFUSED, true),
        ("git@ssh.bitbucket.org: Permission denied (publickey,keyboard-interactive).", true),
        ("Host key verification failed.\nfatal: Could not read from remote repository.", true),
        ("Received disconnect from 1.2.3.4 port 22:2: Too many authentication failures", true),
        ("ERROR: Repository not found.\nfatal: Could not read from remote repository.", false),
        ("conq: repository access denied. access via a deployment key is read-only.", false),
        ("fatal: unable to access 'https://x/': Could not resolve host: x", false),
        ("", false),
    ] {
        assert_eq!(is_ssh_key_refusal(stderr), refused, "{stderr}");
    }
}

/// "a clone whose SSH key is refused is retried once over HTTPS through the credential store"
#[rt::test]
async fn a_refused_key_is_retried_once_over_https() {
    let world = World::new();
    let dest = world.in_workspace("fb-r");
    let left_behind_at_retry = Rc::new(RefCell::new(Vec::new()));
    let fake = {
        let (dest, left_behind) = (dest.clone(), left_behind_at_retry.clone());
        FakeExec::new(move |args| {
            if command(args).get(2).is_some_and(|url| url.starts_with("https://")) {
                left_behind.borrow_mut().push(sync::exists(&dest));
                return Ok(String::new());
            }
            // What a real failed clone can leave behind.
            std::fs::create_dir_all(&dest).unwrap();
            Err(git_failure(REFUSED))
        })
    };
    let service = world.service(fake.exec.clone());
    let cloned = service.clone_from_input("gh", "o/r", Some("fb-r"), &world.workspace, &CloneOptions::default()).await.unwrap();
    assert_eq!(cloned.name, "fb-r");
    assert_eq!(cloned.result.transport, CloneTransport::Https);
    assert!(cloned.result.notice.is_some(), "the caller receives a fallback notice");
    let calls = fake.calls();
    let commands: Vec<_> = calls.iter().map(|call| command(&call.args)).collect();
    assert_eq!(commands, [["clone", "--", REPO_SSH, "fb-r"], ["clone", "--", REPO_HTTPS, "fb-r"]]);
    assert_eq!(*left_behind_at_retry.borrow(), [false], "the failed clone's directory is gone before the retry");
    let retry = &calls[1];
    let store = rt::re!(r"^credential\.helper=store --file=.*gh\.git-credentials$");
    assert!(config_of(&retry.args).iter().any(|pair| store.test(pair)));
    assert_eq!(retry.env("GIT_TERMINAL_PROMPT").as_deref(), Some("0"), "the retry never waits on a prompt");
    assert!(!retry.args.join(" ").contains("ghp_secret"), "the token stays out of argv");
    assert!(!json::stringify(&cloned).contains("ghp_secret"));
}

/// "a clone that went through over SSH says so"
#[rt::test]
async fn a_clone_that_went_through_over_ssh_says_so() {
    let world = World::new();
    let fake = FakeExec::silent();
    let service = world.service(fake.exec.clone());
    let cloned = service.clone_from_input("gh", "o/r", Some("fb-ok"), &world.workspace, &CloneOptions::default()).await.unwrap();
    assert_eq!(json::to_value(&cloned), json!({ "name": "fb-ok", "transport": "ssh" }));
    assert_eq!(fake.calls().len(), 1);
}

/// "no HTTPS retry for a failure that is not a key refusal, nor for an account with no token"
#[rt::test]
async fn no_https_retry_for_another_failure_nor_without_a_token() {
    let world = World::new();
    let default = CloneOptions::default();
    let not_found = FakeExec::failing(git_failure("ERROR: Repository not found.\nfatal: Could not read from remote repository."));
    let service = world.service(not_found.exec.clone());
    let error = account_error(service.clone_from_input("gh", "o/r", Some("fb-nf"), &world.workspace, &default).await.unwrap_err());
    assert_eq!(error.status, 502);
    assert!(error.message.contains("Repository not found"));
    assert_eq!(not_found.calls().len(), 1);

    let tokenless = FakeExec::failing(git_failure(REFUSED));
    let service = world.service(tokenless.exec.clone());
    let error = service.clone_from_input("gh-ssh-only", "o/r", Some("fb-nt"), &world.workspace, &default).await.unwrap_err();
    let error = git_remote_error(error);
    assert_eq!((error.kind, error.status), (GitRemoteErrorKind::Auth, 400));
    assert!(error.message.contains("key was refused"));
    assert_eq!(tokenless.calls().len(), 1, "no credential for HTTPS: nothing to retry with");
}

/// "when the HTTPS retry fails too, both failures are reported"
#[rt::test]
async fn when_the_https_retry_fails_too_both_failures_are_reported() {
    let world = World::new();
    let fake = FakeExec::new(|args| {
        let ssh = command(args).get(2).is_some_and(|url| url.starts_with("git@"));
        let https = "remote: Invalid username or token.\nfatal: Authentication failed for 'https://github.com/o/r.git/'";
        Err(git_failure(if ssh { REFUSED } else { https }))
    });
    let service = world.service(fake.exec.clone());
    let error = service.clone_from_input("gh", "o/r", Some("fb-both"), &world.workspace, &CloneOptions::default()).await.unwrap_err();
    let message = account_error(error).message;
    let both = rt::re!(r"key was refused.*Cloning over HTTPS instead also failed: .*Authentication failed", "s");
    assert!(both.test(&message), "{message}");
    assert_eq!(fake.calls().len(), 2);
}

// PR / release listings: provider + repo resolution.

/// Every URL asked for with its authorization, while the stub is in place.
struct Stub {
    urls: Rc<RefCell<Vec<String>>>,
    _guard: FetchOverrideGuard,
}
impl Stub {
    fn new(body: &'static str) -> Self {
        let urls = Rc::new(RefCell::new(Vec::new()));
        let log = urls.clone();
        let guard = override_fetch(fetch_fn(move |url, init| {
            let headers = Headers::new(init.headers).unwrap();
            let auth = headers.get("authorization");
            log.borrow_mut().push(format!("{url} auth={}", auth.as_deref().unwrap_or("none")));
            let init = ResponseInit { status: 200, headers: vec![("content-type", "application/json")].into(), ..Default::default() };
            let answer = Response::new(body.to_owned(), init);
            async move { answer }
        }));
        Self { urls, _guard: guard }
    }
    fn first(&self) -> String {
        self.urls.borrow()[0].clone()
    }
}

/// "listPullRequests resolves the account's provider and repo from any URL form"
#[rt::test]
async fn list_pull_requests_resolves_provider_and_repo_from_any_url_form() {
    let world = World::new();
    let service = world.service(FakeExec::silent().exec);
    let list = async |account: Option<&str>, url: &str| service.list_pull_requests(account, url, &ConditionalListOptions::default()).await.unwrap();

    let stub = Stub::new("[]");
    assert_eq!(list(Some("gh"), "git@github.com:Octo-Org/Hello-World.git").await, ConditionalPage::of(vec![]));
    assert!(rt::re!(r"^https:\/\/api\.github\.com\/repos\/Octo-Org\/Hello-World\/pulls\?").test(&stub.first()), "{}", stub.first());
    assert!(stub.first().ends_with("auth=Bearer ghp_secret"));
    drop(stub);

    let stub = Stub::new(r#"{"values":[]}"#);
    list(Some("dc"), "ssh://git@bb.corp.example:7999/PRJ/api.git").await;
    drop(stub);

    let anonymous = Stub::new("[]");
    list(None, "https://github.com/o/r").await;
    assert!(anonymous.first().ends_with("auth=none"));
    drop(anonymous);

    // An account without a token reads anonymously.
    let tokenless = Stub::new("[]");
    list(Some("gh-ssh-only"), "https://github.com/o/r").await;
    assert!(tokenless.first().ends_with("auth=none"));
    drop(tokenless);

    let cloud = Stub::new(r#"{"values":[]}"#);
    list(None, "git@ssh.bitbucket.org:acme/web-app.git").await;
    let expected = rt::re!(r"^https:\/\/api\.bitbucket\.org\/2\.0\/repositories\/acme\/web-app\/pullrequests\?");
    assert!(expected.test(&cloud.first()), "{}", cloud.first());
}

/// "listPullRequests refuses a URL the account's provider cannot parse, and anonymous unknown hosts"
#[rt::test]
async fn list_pull_requests_refuses_foreign_urls_and_unknown_hosts() {
    let world = World::new();
    let _stub = Stub::new("[]");
    let service = world.service(FakeExec::silent().exec);
    let refused = async |account: Option<&str>, url: &str| {
        git_remote_error(service.list_pull_requests(account, url, &ConditionalListOptions::default()).await.unwrap_err())
    };
    assert_eq!(refused(Some("gh"), "https://bitbucket.org/a/b").await.kind, GitRemoteErrorKind::Unsupported);
    assert_eq!(refused(None, "https://gitlab.com/a/b").await.kind, GitRemoteErrorKind::Unsupported);
    refused(None, "a/b").await;
}

/// "an abbreviated commit no ref resolves fails clearly and removes the clone (never fetches a prefix)"
#[rt::test]
async fn an_abbreviated_commit_no_ref_resolves_fails_and_removes_the_clone() {
    let world = World::new();
    let short = &SHA[..12];
    let dest = world.in_workspace("wf-g");
    let fake = FakeExec::new(move |args| {
        let command = command(args);
        match command[0] {
            _ if command.contains(&"--branch") => Err(git_failure(&format!("fatal: Remote branch {short} not found in upstream origin"))),
            "checkout" => Err(git_failure("error: pathspec did not match")),
            "ls-remote" => Ok(format!("{}\trefs/heads/main\n", "f".repeat(40))),
            _ => Ok(String::new()),
        }
    });
    std::fs::create_dir_all(&dest).unwrap();
    let service = world.service(fake.exec.clone());
    let url = "git@ssh.bitbucket.org:acme/web-app.git";
    let error = service.clone_repo("cloud", url, "wf-g", &world.workspace, &at_ref(short)).await.unwrap_err();
    assert_eq!(account_error(error).status, 400);
    assert!(!fake.calls().iter().any(|call| command(&call.args)[0] == "fetch"));
    assert!(!sync::exists(&dest));
}

/// "an abbreviated commit is resolved against the remote's whole ref list, however large"
#[rt::test]
async fn an_abbreviated_commit_is_resolved_against_the_whole_ref_list() {
    let world = World::new();
    let short = &SHA[..12];
    let fake = FakeExec::new(move |args| {
        let command = command(args);
        match command[0] {
            _ if command.contains(&"--branch") => Err(git_failure(&format!("fatal: Remote branch {short} not found in upstream origin"))),
            "checkout" if command.contains(&short) => Err(git_failure("error: pathspec did not match")),
            "ls-remote" => Ok(format!("{SHA}\trefs/pull/7/head\n")),
            _ => Ok(String::new()),
        }
    });
    world.service(fake.exec.clone()).clone_repo("gh", REPO_SSH, "wf-big", &world.workspace, &at_ref(short)).await.unwrap();
    let calls = fake.calls();
    let listing = calls.iter().find(|call| command(&call.args)[0] == "ls-remote").unwrap();
    assert!(listing.options.max_buffer.unwrap_or(0) >= 64 * 1024 * 1024);
    assert!(calls.iter().any(|call| command(&call.args) == ["fetch", "origin", SHA]));
}

// The files other tools sign in with.

/// "HTTPS git as an account bound to no workspace finds its credential store, also after git emptied it"
#[rt::test]
async fn https_git_as_an_unbound_account_finds_its_credential_store() {
    let world = World::new();
    let store = path::join(&[&world.keys_dir, "cloud.git-credentials"]);
    let line = rt::re!(r"^https:\/\/[^:]+:ATATTsecret@bitbucket\.org\n$");
    for _ in 0..2 {
        let service = world.service(FakeExec::silent().exec);
        service.ls_remote(Some("cloud"), "https://bitbucket.org/acme/web-app.git", LsRemoteOptions::default()).await.unwrap();
        assert!(line.test(&std::fs::read_to_string(&store).unwrap()));
        std::fs::write(&store, "").unwrap();
    }
}

/// A service of its own whose HOME is a temp dir, with one GitHub account that has a token.
struct AtHome {
    home: TempDir,
    service: Rc<AccountsService>,
}
impl AtHome {
    fn new() -> Self {
        let home = rt::testing::temp_dir("orq-accounts-home-");
        let keys = home.join("keys");
        std::fs::create_dir(&keys).unwrap();
        std::fs::create_dir(home.join("ws")).unwrap();
        let account = json!({
            "id": "gh", "label": "gh", "provider": "github", "login": "octocat", "keyPath": home.join("keys/gh"), "token": "ghp_secret",
            "gitName": "Test", "gitEmail": "test@example.invalid", "publicKey": "ssh-ed25519 AAAA test", "createdAt": "2026-09-28T00:00:00.000Z",
        });
        let config = home.write("accounts.json", json!({ "version": 1, "accounts": [account] }).to_string());
        rt::env::set("HOME", home.path());
        let service = AccountsService::new(config, keys, AccountsServiceOptions { refresh_known_hosts: Some(false), ..Default::default() });
        Self { home, service }
    }
    async fn bind(&self) {
        self.service.bind_workspace("gh", &self.home.join("ws")).await.unwrap();
    }
    async fn disconnect(&self) {
        self.service.remove("gh", &[]).await.unwrap();
    }
    fn write_hosts(&self, text: &str) {
        self.home.write(".config/gh/hosts.yml", text);
    }
    fn hosts_text(&self) -> String {
        std::fs::read_to_string(self.home.join(".config/gh/hosts.yml")).unwrap()
    }
    fn hosts(&self) -> Value {
        yaml_js::parse(&self.hosts_text(), &yaml_js::Options::default()).unwrap().to_json()
    }
}

/// "binding and disconnecting a GitHub account leaves gh's other logins alone"
#[rt::test]
async fn binding_and_disconnecting_leaves_ghs_other_logins_alone() {
    let world = AtHome::new();
    world.write_hosts(
        "ghe.corp.example:
    user: corp
    oauth_token: ghe-token
    git_protocol: https
github.com:
    users:
        alice:
            oauth_token: alice-token
    git_protocol: https
    user: alice
    oauth_token: alice-token
",
    );
    let enterprise = json!({ "user": "corp", "oauth_token": "ghe-token", "git_protocol": "https" });
    world.bind().await;
    assert_eq!(
        world.hosts(),
        json!({
            "ghe.corp.example": enterprise,
            "github.com": {
                "users": { "alice": { "oauth_token": "alice-token" }, "octocat": { "oauth_token": "ghp_secret" } },
                "git_protocol": "https", "user": "octocat", "oauth_token": "ghp_secret",
            },
        })
    );
    world.disconnect().await;
    assert_eq!(
        world.hosts(),
        json!({
            "ghe.corp.example": enterprise,
            "github.com": {
                "users": { "alice": { "oauth_token": "alice-token" } },
                "git_protocol": "https", "user": "alice", "oauth_token": "alice-token",
            },
        })
    );
}

/// "disconnecting a GitHub account signs gh out of it, and only of it"
#[rt::test]
async fn disconnecting_signs_gh_out_of_that_account_only() {
    let world = AtHome::new();
    world.bind().await;
    assert_eq!(world.hosts(), json!({ "github.com": { "git_protocol": "ssh", "oauth_token": "ghp_secret", "user": "octocat" } }));
    world.disconnect().await;
    assert_eq!(world.hosts(), json!({}));

    let other = AtHome::new();
    let foreign = "github.com:\n    oauth_token: alice-token # hers\n";
    other.write_hosts(foreign);
    other.disconnect().await;
    assert_eq!(other.hosts_text(), foreign);
}

/// "disconnecting the GitHub account gh uses signs gh in as the newest other one with a token"
#[rt::test]
async fn disconnecting_the_account_gh_uses_signs_gh_in_as_the_newest_other_one() {
    let world = AtHome::new();
    let mut config: Value = serde_json::from_str(&std::fs::read_to_string(world.home.join("accounts.json")).unwrap()).unwrap();
    let accounts = config["accounts"].as_array_mut().unwrap();
    for (login, token) in [("older", Some("ghp_older")), ("newer", Some("ghp_newer")), ("keyonly", None)] {
        let mut account = accounts[0].clone();
        account["id"] = login.into();
        account["login"] = login.into();
        account["keyPath"] = world.home.join(&format!("keys/{login}")).into();
        match token {
            Some(token) => account["token"] = token.into(),
            None => drop(account.as_object_mut().unwrap().shift_remove("token")),
        }
        accounts.push(account);
    }
    world.home.write("accounts.json", config.to_string());

    world.bind().await;
    world.service.remove("older", &[]).await.unwrap();
    assert_eq!(world.hosts()["github.com"]["user"], "octocat", "gh keeps the login it uses");
    world.disconnect().await;
    assert_eq!(world.hosts(), json!({ "github.com": { "git_protocol": "ssh", "oauth_token": "ghp_newer", "user": "newer" } }));
}

/// "a hosts.yml gh could not read is left as it is"
#[rt::test]
async fn a_hosts_yml_gh_could_not_read_is_left_as_it_is() {
    let world = AtHome::new();
    let broken = "github.com: {oauth_token: other-token\n";
    world.write_hosts(broken);
    world.bind().await;
    assert_eq!(world.hosts_text(), broken);
    let error = world.service.read_gh_hosts().await.unwrap_err();
    assert!(!error.message().contains("other-token"));
}

/// "an account whose gh login cannot be written is connected with its key"
#[rt::test]
async fn an_account_whose_gh_login_cannot_be_written_is_connected_with_its_key() {
    let world = AtHome::new();
    world.home.write(".config", "a file, not a directory");
    let _stub = Stub::new(r#"{"login":"mona","name":"Mona","email":"mona@example.invalid","id":7}"#);
    let request = CreateAccountRequest::Github { label: "mona".to_owned(), token: "ghp_mona".to_owned() };
    let account = world.service.add(request).await.unwrap();
    assert_eq!(account.login, "mona");
    assert!(world.service.list().await.unwrap().iter().any(|listed| listed.id == account.id));
    assert!(sync::exists(&world.home.join(&format!("keys/{}", account.id))));
}
