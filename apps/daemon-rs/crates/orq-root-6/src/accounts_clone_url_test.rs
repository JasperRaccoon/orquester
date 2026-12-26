//! Port of apps/daemon/src/accounts-clone-url.test.ts
use super::*;
use rt::testing::TempDir;
use serde_json::json;
use std::cell::RefCell;

const SSH_URL: &str = "ssh://git@bb.corp.com:7999/PRJ/repo.git";
const HTTPS_URL: &str = "https://bb.corp.com/scm/PRJ/repo.git";

struct Harness {
    root: TempDir,
    service: Rc<AccountsService>,
    commands: Rc<RefCell<Vec<Vec<String>>>>,
}
impl Harness {
    /// `fail`: the stderr a git command fails with.
    fn new(key_upload_pending: bool, token: &str, fail: fn(&[String]) -> Option<&'static str>) -> Self {
        let root = rt::testing::temp_dir("orq-clone-transport-");
        let keys = root.join("keys");
        std::fs::create_dir(&keys).unwrap();
        let mut account = json!({
            "id": "dc", "label": "corp", "provider": "bitbucket-server", "login": "user", "baseUrl": "https://bb.corp.com",
            "gitName": "User", "gitEmail": "u@example.invalid", "publicKey": "ssh-ed25519 AAAA", "keyPath": path::join(&[&keys, "dc"]),
            "keyUploadPending": key_upload_pending, "createdAt": "2026-01-01T00:00:00.000Z",
        });
        if !token.is_empty() {
            account["token"] = json!(token);
        }
        let config = root.write("accounts.json", json!({ "version": 1, "accounts": [account] }).to_string());
        let commands = Rc::new(RefCell::new(Vec::new()));
        let log = commands.clone();
        let exec: AccountsExec = Rc::new(move |_file, args, _options| {
            let answer = match fail(&args) {
                Some(stderr) => Err(Error::new(format!("Command failed: git\n{stderr}")).with_prop("stderr", stderr).with_prop("code", 128)),
                None => Ok(ExecOutput { stdout: String::new(), stderr: String::new() }),
            };
            log.borrow_mut().push(args);
            Box::pin(async move { answer })
        });
        let service = AccountsService::new(config, keys, AccountsServiceOptions { exec: Some(exec), refresh_known_hosts: Some(false) });
        Self { root, service, commands }
    }
    async fn clone_created(&self, repo: CreatedRepo, dest: &str) -> Result<CloneResult> {
        self.service.clone_created_repo("dc", &repo, dest, &self.root).await
    }
    fn commands(&self) -> usize {
        self.commands.borrow().len()
    }
    fn command_has(&self, index: usize, url: &str) -> bool {
        self.commands.borrow()[index].iter().any(|arg| arg == url)
    }
}

fn repo() -> CreatedRepo {
    CreatedRepo { ssh_url: SSH_URL.to_owned(), https_url: Some(HTTPS_URL.to_owned()), r#private: None }
}

fn refused_over_ssh(args: &[String]) -> Option<&'static str> {
    let ssh = args.iter().any(|arg| arg == SSH_URL);
    ssh.then_some("git@bb.corp.com: Permission denied (publickey).\nfatal: Could not read from remote repository.")
}

/// "prefers SSH when the account's key is installed on the provider"
#[rt::test]
async fn prefers_ssh_when_the_key_is_installed() {
    let h = Harness::new(false, "fake-token", |_| None);
    assert_eq!(h.clone_created(repo(), "repo").await.unwrap(), CloneResult { transport: CloneTransport::Ssh, notice: None });
    assert!(h.command_has(0, SSH_URL));
    assert!(!h.command_has(0, HTTPS_URL));
}

/// "falls back to HTTPS while a DC key upload is still pending"
#[rt::test]
async fn falls_back_to_https_while_a_key_upload_is_pending() {
    let h = Harness::new(true, "fake-token", |_| None);
    h.clone_created(repo(), "repo").await.unwrap();
    assert!(h.command_has(0, HTTPS_URL));
    assert!(!h.command_has(0, SSH_URL));
}

/// "uses whichever transport exists when only one is offered"
#[rt::test]
async fn uses_whichever_transport_exists() {
    let h = Harness::new(true, "fake-token", |_| None);
    h.clone_created(CreatedRepo { ssh_url: HTTPS_URL.to_owned(), ..repo() }, "https").await.unwrap();
    h.clone_created(CreatedRepo { https_url: None, ..repo() }, "ssh").await.unwrap();
    assert!(h.command_has(0, HTTPS_URL));
    assert!(h.command_has(1, SSH_URL));
    let error = h.clone_created(CreatedRepo::default(), "none").await.unwrap_err();
    assert_eq!(error.downcast_ref::<AccountError>().unwrap().status, 502);
    assert_eq!(h.commands(), 2);
}

/// "a created repo whose SSH key is refused is cloned over its reported HTTPS URL"
#[rt::test]
async fn a_refused_key_is_retried_over_the_reported_https_url() {
    let h = Harness::new(false, "fake-token", refused_over_ssh);
    let result = h.clone_created(repo(), "repo").await.unwrap();
    assert_eq!(result.transport, CloneTransport::Https);
    assert!(h.command_has(1, HTTPS_URL));
}

/// "with no token, a refused key is retried over HTTPS only for a repo known to be public"
#[rt::test]
async fn with_no_token_only_a_public_repo_is_retried_over_https() {
    let h = Harness::new(false, "", refused_over_ssh);
    assert!(h.clone_created(CreatedRepo { r#private: Some(true), ..repo() }, "private").await.is_err());
    assert_eq!(h.commands(), 1);
    let result = h.clone_created(CreatedRepo { r#private: Some(false), ..repo() }, "public").await.unwrap();
    assert_eq!(result.transport, CloneTransport::Https);
    assert_eq!(h.commands(), 3);
}
