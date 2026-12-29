//! Port of apps/daemon/src/accounts.ts
use crate::known_hosts::{EnsureKnownHostsOptions, ensure_known_hosts};
use orq_api_5::api_pkg::{AccountSummary, AccountTestResult, CreateAccountRequest, GitProviderId, OwnerSummary, RepoSummary};
use orq_config_3::config_pkg::{
    Account, AccountsConfig, GitProviderId as StoredProviderId, create_default_accounts_config, is_valid_name, parse_accounts_config, serialize_accounts_config,
};
use orq_providers_1::providers::bitbucket_server::{invalidate_dispatcher, probe_server, server_version_supports_ed25519};
use orq_providers_1::providers::provider_for;
use orq_providers_1::providers::types::{
    AccountUrlContext, CloneUrls, ConditionalListOptions, ConditionalPage, CreateRepoOpts, GitProvider, GitRemoteError, GitRemoteErrorKind, ParsedRepo, ProviderCreds,
    ProviderIdentity, PullRequestInfo, ReleaseInfo, UrlContext, build_credential_file_line,
};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use orq_root_1::shell_quote::sh_quote;
use orq_root_3::workflows::git_remote::{
    DEFAULT_CLONE_TIMEOUT_MS, LsRemoteResult, clone_args, clone_ref_problem, is_full_sha, is_missing_remote_ref, may_be_abbreviated_sha, parse_ls_remote,
    parse_remote_url, redact_url_userinfo, remote_url_problem, resolve_abbreviated_sha,
};
use orq_root_5::account_error::AccountError;
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions, sync};
use rt::json::{self, Value};
use rt::process::{self, ExecFileOptions, ExecOutput};
use rt::time::now_ms;
use rt::url::Url;
use rt::{Env, Error, LocalBoxFuture, Result, path, str16};
use serde::{Deserialize, Serialize};
use std::rc::Rc;

/// What [`AccountsExec`] runs a command with.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccountsExecOptions {
    pub cwd: Option<String>,
    /// The complete environment.
    pub env: Option<Env>,
    /// Milliseconds.
    pub timeout: Option<i64>,
    /// Bytes.
    pub max_buffer: Option<usize>,
}

/// The process runner [`AccountsService`] runs git through for clone and ls-remote (injectable so tests assert the argv/env without running
/// git): file, arguments, options. Same contract as `rt::process::exec_file`: a non-zero exit is an `rt::process::ExecException` carrying
/// `stdout`/`stderr`/`exit_code` (and `killed` on a timeout).
pub type AccountsExec = Rc<dyn Fn(String, Vec<String>, AccountsExecOptions) -> LocalBoxFuture<'static, Result<ExecOutput>>>;

/// Options for [`AccountsService::clone_repo`] / [`AccountsService::clone_from_input`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloneOptions {
    /// Branch, tag or commit to check out. A full sha is cloned then checked out detached (fetched by id when the clone did not bring it); a
    /// name is cloned with `--branch` (a tag leaves a detached HEAD); an abbreviated hex that names no branch/tag is retried as a commit.
    pub r#ref: Option<String>,
    /// An automated caller (a workflow's temporary project): the clone is bounded (`timeout_ms`, default 10 min) and never waits on a prompt
    /// (`GIT_TERMINAL_PROMPT=0`). Without it: no ceiling, git's own prompting untouched.
    pub unattended: bool,
    /// Ceiling on the whole clone, every step included (default: 10 min when `unattended`, else none).
    pub timeout_ms: Option<i64>,
    /// Never wait on a prompt (`GIT_TERMINAL_PROMPT=0`) without the `unattended` ceiling.
    pub no_prompt: bool,
}

rt::string_enum! {
    /// [`CloneResult::transport`].
    pub enum CloneTransport { Ssh = "ssh", Https = "https" }
}

/// How a clone got through: its transport, and why it is not the one it started on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneResult {
    pub transport: CloneTransport,
    /// Set when the SSH key was refused and the clone was made over HTTPS instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// The answer of [`AccountsService::clone_from_input`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClonedRepo {
    /// The project dir it was cloned into.
    pub name: String,
    #[serde(flatten)]
    pub result: CloneResult,
}

/// `Pick<RepoSummary, "sshUrl" | "httpsUrl"> & { private?: boolean }`: a repo the daemon just created.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreatedRepo {
    pub ssh_url: String,
    pub https_url: Option<String>,
    /// `Some(false)`: known to be public.
    pub r#private: Option<bool>,
}
impl From<&RepoSummary> for CreatedRepo {
    fn from(repo: &RepoSummary) -> Self {
        Self { ssh_url: repo.ssh_url.clone(), https_url: repo.https_url.clone(), r#private: Some(repo.r#private) }
    }
}

/// The answer of [`AccountsService::resolve_clone_target`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloneTarget {
    pub url: String,
    /// The default dir name.
    pub name: String,
}

/// Whether a failed SSH git command was refused at the SSH layer (the key, or the host key) rather than by the repository: `Permission
/// denied (publickey)`, an unverifiable host key, or ssh giving up after too many keys. A missing repo or a read-only deploy key is not this.
pub fn is_ssh_key_refusal(stderr: &str) -> bool {
    rt::re!(r"Permission denied \(publickey[^)]*\)|Host key verification failed|Too many authentication failures|no matching host key type found", "i").test(stderr)
}

/// Options for [`AccountsService::ls_remote`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LsRemoteOptions {
    /// Default 30 s.
    pub timeout_ms: Option<i64>,
    /// Also resolve the remote's HEAD → `default_branch` (default true). git cannot narrow the advertisement to HEAD + heads + tags, so
    /// asking for HEAD reads the remote's WHOLE ref list (a GitHub remote's `refs/pull/*` included); `Some(false)` reads only `refs/heads/`
    /// and `refs/tags/`. A poller can resolve the default branch less often than it polls.
    pub default_branch: Option<bool>,
}

/// Default ceiling on one `git ls-remote`.
const LS_REMOTE_TIMEOUT_MS: i64 = 30_000;

/// A remote advertising every PR ref runs to megabytes; never truncate the list.
const GIT_MAX_BUFFER: usize = 64 * 1024 * 1024;

/// `promisify(execFile)(file, args, options)`.
async fn run(file: &str, args: &[impl AsRef<str>], options: AccountsExecOptions) -> Result<ExecOutput> {
    let AccountsExecOptions { cwd, env, timeout, max_buffer } = options;
    process::exec_file(file, args, ExecFileOptions { cwd, env, timeout: timeout.unwrap_or(0), max_buffer, ..Default::default() }).await
}

/// True when a rejected exec was killed by its `timeout`.
fn timed_out(error: &Error) -> bool {
    error.prop("killed") == Some(&Value::Bool(true)) && error.code() != Some("ERR_CHILD_PROCESS_STDIO_MAXBUFFER")
}

/// `Math.round(ms / 1000)`.
fn rounded_seconds(ms: i64) -> i64 {
    (ms + 500).div_euclid(1000)
}

/// Classify a failed remote git command (ls-remote, clone) by its stderr.
fn remote_git_error(what: &str, error: &Error, timeout_ms: i64) -> GitRemoteError {
    if timed_out(error) {
        return GitRemoteError::new(504, format!("{what} timed out after {} s.", rounded_seconds(timeout_ms)), GitRemoteErrorKind::Timeout);
    }
    let detail = redact_url_userinfo(&err_text(error));
    if rt::re!(
        r"Authentication failed|Permission denied|could not read (Username|Password)|terminal prompts disabled|HTTP (401|403)|Invalid username or password",
        "i"
    )
    .test(&detail)
    {
        return GitRemoteError::new(400, format!("{what}: authentication was rejected. {detail}"), GitRemoteErrorKind::Auth);
    }
    if rt::re!(r"Repository not found|not found|does not appear to be a git repository|HTTP 404", "i").test(&detail) {
        return GitRemoteError::new(404, format!("{what}: the repository was not found. {detail}"), GitRemoteErrorKind::NotFound);
    }
    GitRemoteError::new(502, format!("{what}: {detail}"), GitRemoteErrorKind::Upstream)
}

/// Every provider id, for the "that URL belongs to another provider" hint.
const PROVIDER_IDS: [GitProviderId; 3] = [GitProviderId::Github, GitProviderId::BitbucketCloud, GitProviderId::BitbucketServer];

/// `value || undefined`.
fn truthy(value: &Option<String>) -> Option<&str> {
    json::non_empty(value.as_deref())
}

type JsonMap = json::Map<String, Value>;
/// The object at `key`.
fn record<'m>(map: &'m mut JsonMap, key: &str) -> Option<&'m mut JsonMap> {
    map.get_mut(key)?.as_object_mut()
}

fn provider_of(account: &Account) -> Result<&'static dyn GitProvider> {
    provider_for(account.provider.as_str())
}

/// Display host for an account summary (what the UI shows next to the login).
fn display_host(account: &Account) -> String {
    match account.provider {
        StoredProviderId::BitbucketCloud => "bitbucket.org".to_owned(),
        StoredProviderId::BitbucketServer => {
            let url = truthy(&account.base_url).and_then(|base_url| Url::parse(base_url).ok());
            url.map(|url| url.host().to_owned()).unwrap_or_default()
        }
        StoredProviderId::Github => "github.com".to_owned(),
    }
}

/// The `core.sshCommand` / `GIT_SSH_COMMAND` for an account. GitHub uses the user's own `~/.ssh/known_hosts`; every other provider is pinned
/// to the daemon-owned known_hosts file, which carries the bitbucket.org host keys and TOFU'd DC entries.
///
/// The key path is quoted: core.sshCommand is parsed shell-like and the path may contain spaces.
fn ssh_command_for(account: &Account, known_hosts_path: Option<&str>) -> String {
    let base = format!("ssh -i \"{}\" -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new", account.key_path);
    match json::non_empty(known_hosts_path) {
        Some(known_hosts_path) if account.provider != StoredProviderId::Github => format!("{base} -o UserKnownHostsFile=\"{known_hosts_path}\""),
        _ => base,
    }
}

/// Choose the transport to clone over. SSH is preferred (the account's key is pinned for it and no token ever touches the URL) EXCEPT while
/// a Bitbucket DC key upload is still pending: that key was never installed on the instance, so SSH auth is guaranteed to fail even though
/// the instance keeps advertising an SSH clone URL. The token-backed HTTPS URL is the transport that works until `confirm_key` clears the
/// flag. An empty URL is a choice too, and then there is none.
fn pick_clone_url(account: &Account, urls: CloneUrls) -> Result<String> {
    let picked = if account.key_upload_pending == Some(true) { urls.https.or(urls.ssh) } else { urls.ssh.or(urls.https) };
    picked
        .filter(|url| !url.is_empty())
        .ok_or_else(|| AccountError::new(502, "The repository exposes no clone URL (neither HTTP(S) nor SSH).").into())
}

/// Derive the repo name (the dir `git clone` would create) from a clone URL.
fn repo_name_from(clone_url: &str) -> String {
    let tail = clone_url.rsplit('/').next().unwrap_or("");
    rt::re!(r"\.git$", "i").replace(tail, "")
}

/// Read a DC instance's SSH endpoint ("host" / "host:port") off the clone URLs the API reported for its repos. Admins can move SSH to
/// another host/port, so it is never derived from the base URL: an instance with no readable repo simply has no SSH endpoint yet (see
/// `ensure_ssh_host`).
fn ssh_host_from_repos(repos: &[RepoSummary]) -> Option<String> {
    let ssh = repos.iter().map(|repo| &repo.ssh_url).find(|ssh_url| ssh_url.starts_with("ssh://"))?;
    let url = Url::parse(ssh).ok()?;
    let port = if url.port().is_empty() { String::new() } else { format!(":{}", url.port()) };
    Some(format!("{}{port}", url.hostname()))
}

/// The base URL is stored without them, but an older record may have some.
fn without_trailing_slashes(url: &str) -> &str {
    url.trim_end_matches('/')
}

fn is_http_url(url: &str) -> bool {
    rt::re!(r"^https?:\/\/", "i").test(url)
}

/// `rm(path, { force: true }).catch(() => undefined)`.
async fn remove_file(path: &str) {
    let _ = fs::rm(path, RmOptions::FORCE).await;
}

async fn remove_dir(path: &str) {
    let _ = fs::rm(path, RmOptions::RECURSIVE_FORCE).await;
}

/// Write a 0600 file, one that already exists included.
async fn write_private_file(path: &str, content: &str) -> Result<()> {
    fs::write_file_with(path, content, WriteFileOptions { mode: 0o600, ..Default::default() }).await?;
    let _ = fs::chmod(path, 0o600).await;
    Ok(())
}

/// Remove what a failed connect generated, so a retry is idempotent.
async fn clean_up_key(key_path: &str, ca_path: Option<&str>) {
    remove_file(key_path).await;
    remove_file(&format!("{key_path}.pub")).await;
    if let Some(ca_path) = ca_path {
        invalidate_dispatcher(ca_path);
        remove_file(ca_path).await;
    }
}

/// The checked fields of a [`CreateAccountRequest`].
struct NewAccount {
    provider: GitProviderId,
    label: String,
    token: String,
    email: Option<String>,
    base_url: Option<String>,
    username: Option<String>,
    ca_cert_pem: Option<String>,
    token_expires_at: Option<String>,
}
impl NewAccount {
    fn from_request(req: &CreateAccountRequest) -> Result<Self> {
        let trimmed = |text: &str| str16::trim(text).to_owned();
        let given = |text: &Option<String>| text.as_deref().map(str16::trim).filter(|text| !text.is_empty()).map(str::to_owned);
        let none = Self {
            provider: req.provider(),
            label: String::new(),
            token: String::new(),
            email: None,
            base_url: None,
            username: None,
            ca_cert_pem: None,
            token_expires_at: None,
        };
        // Bitbucket tokens always expire; the expiry is user-entered (no API exposes it).
        let new = match req {
            CreateAccountRequest::Github { label, token } => Self { label: trimmed(label), token: trimmed(token), ..none },
            CreateAccountRequest::BitbucketCloud { label, email, token, token_expires_at } => {
                Self { label: trimmed(label), token: trimmed(token), email: Some(trimmed(email)), token_expires_at: given(token_expires_at), ..none }
            }
            CreateAccountRequest::BitbucketServer { label, base_url, username, token, ca_cert_pem, token_expires_at } => Self {
                label: trimmed(label),
                token: trimmed(token),
                base_url: Some(without_trailing_slashes(str16::trim(base_url)).to_owned()),
                username: Some(trimmed(username)),
                ca_cert_pem: given(ca_cert_pem),
                token_expires_at: given(token_expires_at),
                ..none
            },
        };
        let refused = |message: &str| Err(AccountError::new(400, message).into());
        if new.label.is_empty() {
            return refused("A label is required.");
        }
        if new.token.is_empty() {
            return refused(if new.provider == GitProviderId::Github { "A GitHub token is required." } else { "A provider token is required." });
        }
        if new.email.as_deref() == Some("") {
            return refused("The Atlassian account email is required.");
        }
        if new.base_url.as_deref() == Some("") {
            return refused("The Bitbucket Server base URL is required.");
        }
        if new.username.as_deref() == Some("") {
            return refused("The Bitbucket Server username is required.");
        }
        Ok(new)
    }
}

/// The provider, repo and credentials a REST listing runs with.
struct RestTarget {
    provider: &'static dyn GitProvider,
    repo: ParsedRepo,
    creds: Option<ProviderCreds>,
}

/// What `remote_transport` is asked for.
#[derive(Clone, Copy, Default)]
struct RemoteTransportOptions {
    batch_ssh: bool,
    no_prompt: bool,
}

/// The `-c` config and env a remote git command runs with.
struct RemoteTransport {
    config_args: Vec<String>,
    env: Env,
}

/// What [`AccountsService::github_read_credential`] is asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GithubReadCredentialOptions {
    /// The repository's owner.
    pub owner: String,
    /// The account bound to the project's workspace.
    pub preferred_account_id: Option<String>,
}

/// A stored GitHub token, for an `Authorization` header and nowhere else.
#[derive(Clone, PartialEq, Eq)]
pub struct GithubReadCredential {
    pub account_id: String,
    pub token: String,
}
/// Without the token.
impl std::fmt::Debug for GithubReadCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubReadCredential").field("account_id", &self.account_id).finish_non_exhaustive()
    }
}

/// The optional parts of [`AccountsService`].
#[derive(Clone, Default)]
pub struct AccountsServiceOptions {
    /// Runs git for clone and ls-remote (a fake in tests).
    pub exec: Option<AccountsExec>,
    /// `Some(false)` keeps `ensure_known_hosts` off the network (tests).
    pub refresh_known_hosts: Option<bool>,
}

/// Owns connected git accounts: their server-side SSH keys, their provider identity, and the per-workspace git binding (`includeIf` + an
/// include file). Everything forge-specific (REST, URL grammars, credential hosts, SSH probes) is delegated to a `GitProvider`.
///
/// Security invariants:
/// - The private key never leaves the host; no method returns `key_path`.
/// - The provider token is persisted at rest (accounts.json, 0600) for REST and never crosses the wire: clients only see `repo_access`. On a
///   bound workspace it is ALSO written to local 0600 files (a git-credentials store, gh hosts.yml for GitHub, a `<id>.env` helper for
///   Bitbucket) so that workspace's terminals/agents can authenticate HTTPS git as the account: same-host, same-user trust boundary, off any
///   command line.
/// - Every git/ssh/ssh-keygen call takes an arg array, no shell, because labels/identity/paths are user- or network-controlled.
/// - All global git edits go through `git config --global`; HOME is pinned so the include lands in the same `~` that PTY sessions read.
pub struct AccountsService {
    /// Absolute path to accounts.json.
    config_path: String,
    /// Absolute path to `<appdir>/daemon/keys` (0700).
    keys_dir_path: String,
    /// Pinned HOME: the one `~` the daemon (and its terminals) use.
    home: String,
    exec: AccountsExec,
    refresh_known_hosts: bool,
}
impl AccountsService {
    /// `config_path`: accounts.json; `keys_dir_path`: the 0700 keys dir. HOME is read now.
    pub fn new(config_path: impl Into<String>, keys_dir_path: impl Into<String>, options: AccountsServiceOptions) -> Rc<Self> {
        Rc::new(Self {
            config_path: config_path.into(),
            keys_dir_path: keys_dir_path.into(),
            home: rt::env::get("HOME").unwrap_or_else(rt::os::homedir),
            exec: options.exec.unwrap_or_else(|| Rc::new(|file, args, options| Box::pin(async move { run(&file, &args, options).await }))),
            refresh_known_hosts: options.refresh_known_hosts.unwrap_or(true),
        })
    }

    // Persistence.

    /// Read accounts.json. A missing file is the normal first-run case (empty config); anything else (unreadable, invalid JSON, schema
    /// mismatch) fails instead of silently returning an empty config, because the next `write` would persist that loss.
    async fn read(&self) -> Result<AccountsConfig> {
        let unreadable = |_| Error::from(AccountError::new(500, "accounts.json is unreadable; refusing to overwrite it."));
        match fs::read_file_to_string(&self.config_path).await {
            Ok(raw) => json::parse(&raw).and_then(|value| parse_accounts_config(&value)).map_err(unreadable),
            Err(error) if error.code() == Some("ENOENT") => Ok(create_default_accounts_config()),
            Err(error) => Err(unreadable(error)),
        }
    }
    /// Always 0600: accounts.json holds the provider token at rest (same care as keys/, 0700). Atomic and durable: a full disk or a crash
    /// mid-write keeps the previous file. `serialize_accounts_config` mirrors legacy githubLogin/githubKeyId on github records so a
    /// rolled-back (pre-provider) daemon can still parse the file.
    async fn write(&self, config: &AccountsConfig) -> Result<()> {
        let content = format!("{}\n", json::stringify_pretty(&serialize_accounts_config(config), 2));
        write_file_atomic(&self.config_path, &content, 0o600, false, WriteFileAtomicOptions { durable: true }).await
    }
    /// Without `key_path`/`remote_key_id`/`token`/`ca_cert_path`: the public projection the API returns. `repo_access` reflects whether a
    /// token is persisted, never the token.
    fn to_summary(&self, account: &Account) -> AccountSummary {
        let pending = account.key_upload_pending == Some(true);
        let manual_key_url = |base_url: &str| format!("{}/plugins/servlet/ssh/account/keys", without_trailing_slashes(base_url));
        AccountSummary {
            id: account.id.clone(),
            label: account.label.clone(),
            provider: GitProviderId::from_name(account.provider.as_str()).unwrap_or(GitProviderId::Github),
            login: account.login.clone(),
            // Mirrored for stale clients that still read `githubLogin`.
            github_login: account.login.clone(),
            host: display_host(account),
            git_name: account.git_name.clone(),
            git_email: account.git_email.clone(),
            public_key: account.public_key.clone(),
            repo_access: truthy(&account.token).is_some(),
            token_expires_at: truthy(&account.token_expires_at).map(str::to_owned),
            key_pending: pending.then_some(true),
            manual_key_url: truthy(&account.base_url).filter(|_| pending).map(manual_key_url),
            created_at: account.created_at.clone(),
        }
    }
    /// Internal lookup (keeps `key_path` in process; never returned to clients).
    async fn require_account(&self, id: &str) -> Result<Account> {
        let account = self.read().await?.accounts.into_iter().find(|account| account.id == id);
        account.ok_or_else(|| AccountError::new(404, "Account not found.").into())
    }
    /// Never fails: `token` may be "" for tokenless (SSH-only) accounts. Paths that need REST keep the `assert_token` gate in front of
    /// provider calls.
    fn creds_of(&self, account: &Account) -> ProviderCreds {
        ProviderCreds {
            token: account.token.clone().unwrap_or_default(),
            email: account.email.clone(),
            base_url: account.base_url.clone(),
            username: Some(account.login.clone()),
            ca_cert_path: account.ca_cert_path.clone(),
        }
    }
    fn identity_of(&self, account: &Account) -> ProviderIdentity {
        ProviderIdentity {
            login: account.login.clone(),
            login_ref: account.login_ref.clone(),
            name: account.git_name.clone(),
            email: account.git_email.clone(),
        }
    }
    /// Instance coordinates a provider needs to build URLs/probes for an account.
    fn url_ctx(&self, account: &Account) -> AccountUrlContext {
        AccountUrlContext {
            url: UrlContext { base_url: account.base_url.clone(), ssh_host: account.ssh_host.clone() },
            login: account.login.clone(),
            email: account.email.clone(),
        }
    }
    /// DC only: `ssh_host` is discovered from a repo's clone links at connect time, so an account connected before its instance had any
    /// readable repo has none, and would keep reporting "HTTPS-only" forever. Re-resolve it lazily (best-effort, before SSH-dependent
    /// operations) and persist what we find.
    async fn ensure_ssh_host(&self, account: Account) -> Result<Account> {
        if account.provider != StoredProviderId::BitbucketServer || truthy(&account.ssh_host).is_some() || truthy(&account.token).is_none() {
            return Ok(account);
        }
        // Offline/forbidden: keep the account as-is.
        let Ok(repos) = provider_of(&account)?.list_repos(&self.creds_of(&account)).await else { return Ok(account) };
        // Genuinely HTTPS-only (SSH disabled on the instance).
        let Some(ssh_host) = ssh_host_from_repos(&repos).filter(|ssh_host| !ssh_host.is_empty()) else { return Ok(account) };
        let mut config = self.read().await?;
        let Some(stored) = config.accounts.iter_mut().find(|stored| stored.id == account.id) else { return Ok(account) };
        stored.ssh_host = Some(ssh_host);
        let stored = stored.clone();
        self.write(&config).await?;
        Ok(stored)
    }
    /// The daemon-owned known_hosts path for non-GitHub accounts (created/seeded on demand), or `None` for GitHub, and `None` if the file
    /// cannot be written, in which case ssh falls back to the user's own file.
    async fn known_hosts(&self, account: &Account) -> Option<String> {
        if account.provider == StoredProviderId::Github {
            return None;
        }
        ensure_known_hosts(&self.keys_dir_path, EnsureKnownHostsOptions { refresh: Some(self.refresh_known_hosts) }).await.ok()
    }

    // CRUD. Errors of every method are AccountErrors with the status the route replies with, unless said otherwise.

    /// The connected accounts, without anything secret.
    pub async fn list(&self) -> Result<Vec<AccountSummary>> {
        Ok(self.read().await?.accounts.iter().map(|account| self.to_summary(account)).collect())
    }
    /// Connect a git account: generate an SSH key, upload it to the provider with the token, read the identity, then persist. On any failure
    /// after keygen, the generated files are cleaned up so a retry is idempotent.
    ///
    /// Bitbucket Cloud needs the Atlassian account email (REST Basic auth username); Bitbucket Server/DC needs the instance base URL + a
    /// username, is probed BEFORE the token is used (wrong-context-path detection + the ed25519-vs-RSA version gate), and may store a
    /// per-account CA bundle.
    pub async fn add(&self, req: CreateAccountRequest) -> Result<AccountSummary> {
        let new = NewAccount::from_request(&req)?;
        self.require_binaries().await?;

        let id = rt::crypto::random_uuid();
        let key_path = path::join(&[&self.keys_dir_path, &id]);
        // ssh-keygen writes the private key 0600 and the .pub 0644.
        self.ensure_keys_dir().await;

        // 1) DC only: persist the CA bundle FIRST: the probe (and every later REST call) must already trust an internal-CA/self-signed
        //    instance.
        let mut ca_cert_path = None;
        if let Some(pem) = &new.ca_cert_pem {
            let path = path::join(&[&self.keys_dir_path, &format!("{id}.ca.pem")]);
            write_private_file(&path, &if pem.ends_with('\n') { pem.clone() } else { format!("{pem}\n") }).await?;
            ca_cert_path = Some(path);
        }
        let ca = ca_cert_path.as_deref();

        // 2) DC only: probe the instance unauthenticated (validates the base URL / context path) and gate the key algorithm on its version.
        let mut key_type = &["-t", "ed25519"][..];
        if let (GitProviderId::BitbucketServer, Some(base_url)) = (new.provider, &new.base_url) {
            match probe_server(base_url, ca).await {
                // ed25519 needs Server ≥ 6.6: older instances only accept RSA.
                Ok(version) if !server_version_supports_ed25519(&version) => key_type = &["-t", "rsa", "-b", "4096"],
                Ok(_) => {}
                Err(error) => {
                    clean_up_key(&key_path, ca).await;
                    if error.is::<AccountError>() {
                        return Err(error);
                    }
                    return Err(AccountError::new(502, format!("Could not reach the Bitbucket Server instance: {}", err_text(&error))).into());
                }
            }
        }

        // 3) Generate the key.
        let title = format!("orquester:{}", new.label);
        let keygen_args = [key_type, &["-f", &key_path, "-N", "", "-C", &title]].concat();
        if let Err(error) = run("ssh-keygen", &keygen_args, AccountsExecOptions::default()).await {
            clean_up_key(&key_path, ca).await;
            return Err(AccountError::new(500, format!("Could not generate an SSH key: {}", err_text(&error))).into());
        }

        match self.connect(&id, &key_path, ca, &title, new).await {
            Ok(summary) => Ok(summary),
            Err(error) => {
                // Clean up the orphaned key on any post-keygen failure.
                clean_up_key(&key_path, ca).await;
                if error.is::<AccountError>() {
                    return Err(error);
                }
                Err(AccountError::new(502, format!("Could not connect the account: {}", err_text(&error))).into())
            }
        }
    }
    /// [`Self::add`] from its generated key on.
    async fn connect(&self, id: &str, key_path: &str, ca_cert_path: Option<&str>, title: &str, new: NewAccount) -> Result<AccountSummary> {
        let provider = provider_for(new.provider.as_str())?;
        let public_key = str16::trim(&fs::read_file_to_string(&format!("{key_path}.pub")).await?).to_owned();
        let ca_cert_path = ca_cert_path.map(str::to_owned);
        let creds = ProviderCreds {
            token: new.token.clone(),
            email: new.email.clone(),
            base_url: new.base_url.clone(),
            username: new.username,
            ca_cert_path: ca_cert_path.clone(),
        };

        // 4) Who does this token authenticate as?
        let identity = provider.get_identity(&creds).await?;
        if identity.login.is_empty() {
            return Err(AccountError::new(502, "The provider did not return a login for this token.").into());
        }

        // 5) Upload the public key (DC may hand back a manual-paste URL instead).
        let upload = provider.upload_ssh_key(&creds, &identity, &public_key, title).await?;

        // 6) Resolve the SSH endpoint. Cloud is fixed (the old host dies 2026-11-12); DC is read best-effort off a repo's clone links (admins
        //    can move it to another host/port); GitHub keeps the ssh default.
        let ssh_host = match new.provider {
            GitProviderId::BitbucketCloud => Some("ssh.bitbucket.org".to_owned()),
            // Unreachable/forbidden listing: `ensure_ssh_host` retries later.
            GitProviderId::BitbucketServer => provider.list_repos(&creds).await.ok().and_then(|repos| ssh_host_from_repos(&repos)),
            GitProviderId::Github => None,
        };

        // 7) Persist (the token is kept at rest, 0600, for REST list/create repos; `to_summary` strips it).
        let or = |value: &str, default: String| if value.is_empty() { default } else { value.to_owned() };
        let account = Account {
            id: id.to_owned(),
            provider: StoredProviderId::from_name(new.provider.as_str()).unwrap_or_default(),
            login_ref: identity.login_ref,
            email: new.email,
            base_url: new.base_url,
            ca_cert_path,
            ssh_host,
            token_expires_at: new.token_expires_at,
            git_name: or(&identity.name, identity.login.clone()),
            git_email: or(&identity.email, format!("{}@users.noreply.local", new.label)),
            label: new.label,
            login: identity.login,
            public_key,
            key_path: key_path.to_owned(),
            remote_key_id: upload.key_id,
            key_upload_pending: truthy(&upload.manual_url).map(|_| true),
            token: Some(new.token),
            created_at: rt::date::now_iso(),
            key_order: Default::default(),
        };
        let mut config = self.read().await?;
        config.accounts.push(account.clone());
        self.write(&config).await?;
        // CLI auth is global (not workspace-scoped), so wire it as soon as the account is connected; the include file's HTTPS creds follow on
        // bind.
        self.sync_cli_auth(&account).await;

        Ok(self.to_summary(&account))
    }
    /// The 0700 keys dir, best-effort.
    async fn ensure_keys_dir(&self) {
        let _ = fs::mkdir(&self.keys_dir_path, MkdirOptions { recursive: true, mode: 0o700 }).await;
    }
    /// Disconnect an account. Blocked (409) while bound to any workspace: the caller passes the names currently bound to it. Otherwise removes
    /// the key from the provider (best-effort) and deletes every local file for the account.
    pub async fn remove(&self, id: &str, bound_workspaces: &[String]) -> Result<()> {
        let account = self.require_account(id).await?;
        if !bound_workspaces.is_empty() {
            let message = format!("In use by {} workspace(s): {}.", bound_workspaces.len(), bound_workspaces.join(", "));
            return Err(AccountError::new(409, message).into());
        }
        // Best-effort: an expired/revoked token or an offline instance must not block the local disconnect. The remote key stays then; the
        // user can delete it in the provider UI.
        if let (Some(key_id), Some(_)) = (truthy(&account.remote_key_id), truthy(&account.token))
            && let Ok(provider) = provider_of(&account)
        {
            let _ = provider.remove_ssh_key(&self.creds_of(&account), &self.identity_of(&account), key_id).await;
        }
        remove_file(&account.key_path).await;
        remove_file(&format!("{}.pub", account.key_path)).await;
        remove_file(&self.credentials_path(&account)).await;
        remove_file(&self.include_path(&account)).await;
        remove_file(&self.cli_env_path(&account)).await;
        if let Some(ca_cert_path) = truthy(&account.ca_cert_path) {
            // Release the pooled TLS dispatcher before deleting its CA bundle.
            invalidate_dispatcher(ca_cert_path);
        }
        remove_file(&self.key_file(&account, "ca.pem")).await;
        let mut config = self.read().await?;
        config.accounts.retain(|account| account.id != id);
        if account.provider == StoredProviderId::Github
            && let Some(token) = truthy(&account.token)
            && !config.accounts.iter().any(|other| other.token.as_deref() == Some(token))
        {
            match self.forget_gh_token(token).await {
                Ok(true) => {
                    // gh is left without a github.com login: the newest other account that has one to give takes over.
                    let mut accounts = config.accounts.iter().rev();
                    if let Some(next) = accounts.find(|other| other.provider == StoredProviderId::Github && truthy(&other.token).is_some()) {
                        self.sync_cli_auth(next).await;
                    }
                }
                Ok(false) => {}
                Err(error) => rt::console::warn(&format!("Could not remove the gh login of git account {id}: {}", err_text(&error))),
            }
        }
        self.write(&config).await
    }
    /// Probe auth: `ssh -T` against the account's provider with this account's key.
    pub async fn test(&self, id: &str) -> Result<AccountTestResult> {
        let account = self.ensure_ssh_host(self.require_account(id).await?).await?;
        let Some(probe) = provider_of(&account)?.ssh_probe(&self.url_ctx(&account)) else {
            let message = "SSH is not available for this account (HTTPS-only).";
            return Ok(AccountTestResult { ok: false, login: None, message: Some(message.to_owned()) });
        };
        // `ssh -T` normally exits non-zero (no shell is granted), so we parse stdout/stderr through the provider rather than trusting the
        // exit code.
        let mut args = vec!["-i".to_owned(), account.key_path.clone()];
        let mut option = |option: String| args.extend(["-o".to_owned(), option]);
        option("IdentitiesOnly=yes".to_owned());
        option("StrictHostKeyChecking=accept-new".to_owned());
        if let Some(known_hosts) = self.known_hosts(&account).await {
            option(format!("UserKnownHostsFile={known_hosts}"));
        }
        option("BatchMode=yes".to_owned());
        if let Some(port) = probe.port.filter(|port| *port != 0) {
            args.extend(["-p".to_owned(), port.to_string()]);
        }
        args.extend(["-T".to_owned(), probe.target.clone()]);
        let output = match run("ssh", &args, AccountsExecOptions { env: Some(self.pinned_env()), ..Default::default() }).await {
            Ok(done) => format!("{}{}", done.stdout, done.stderr),
            Err(error) => format!("{}{}", text_prop(&error, "stdout"), text_prop(&error, "stderr")),
        };
        let probed = (probe.parse)(str16::trim(&output));
        Ok(AccountTestResult { ok: probed.ok, login: probed.login, message: probed.message })
    }

    // Provider token & repos (REST).

    /// Persist a provider token for an existing account. REJECTS a token whose login differs from the account's.
    pub async fn set_token(&self, id: &str, token: &str, token_expires_at: Option<&str>) -> Result<()> {
        let trimmed = str16::trim(token);
        if trimmed.is_empty() {
            return Err(AccountError::new(400, "A token is required.").into());
        }
        let account = self.require_account(id).await?;
        let creds = ProviderCreds { token: trimmed.to_owned(), ..self.creds_of(&account) };
        let identity = provider_of(&account)?.get_identity(&creds).await?;
        if identity.login.is_empty() {
            return Err(AccountError::new(502, "The provider did not return a login for this token.").into());
        }
        if identity.login != account.login {
            let message = format!(
                "This token authenticates as \"{}\", but this account is \"{}\". Use a token for the right account.",
                identity.login, account.login
            );
            return Err(AccountError::new(400, message).into());
        }
        let mut config = self.read().await?;
        let Some(stored) = config.accounts.iter_mut().find(|account| account.id == id) else {
            return Err(AccountError::new(404, "Account not found.").into());
        };
        stored.token = Some(trimmed.to_owned());
        stored.note_keys();
        if let Some(token_expires_at) = json::non_empty(token_expires_at) {
            stored.token_expires_at = Some(token_expires_at.to_owned());
        }
        let stored = stored.clone();
        self.write(&config).await?;
        // Newly-authorized: refresh the per-account include file (adds the HTTPS credential helper for all its bound workspaces at once) and
        // CLI auth.
        self.write_include_file(&stored).await?;
        self.sync_cli_auth(&stored).await;
        Ok(())
    }
    /// Route-friendly 400 precondition for the REST-backed endpoints.
    fn assert_token(&self, account: &Account) -> Result<()> {
        match truthy(&account.token) {
            Some(_) => Ok(()),
            None => Err(AccountError::new(400, "This account has no token. Enable repo access first.").into()),
        }
    }
    /// List repos the account can reach.
    pub async fn list_repos(&self, id: &str) -> Result<Vec<RepoSummary>> {
        let account = self.require_account(id).await?;
        self.assert_token(&account)?;
        provider_of(&account)?.list_repos(&self.creds_of(&account)).await
    }
    /// Owners the account can create repos under: the user + GitHub orgs, Bitbucket Cloud workspaces, or DC projects (+ the personal
    /// `~project`).
    pub async fn list_owners(&self, id: &str) -> Result<Vec<OwnerSummary>> {
        let account = self.require_account(id).await?;
        self.assert_token(&account)?;
        provider_of(&account)?.list_owners(&self.creds_of(&account), &self.identity_of(&account)).await
    }
    /// Create a repo for the account. `owner` is an id from [`Self::list_owners`].
    pub async fn create_repo(&self, id: &str, opts: &CreateRepoOpts) -> Result<RepoSummary> {
        let account = self.require_account(id).await?;
        self.assert_token(&account)?;
        provider_of(&account)?.create_repo(&self.creds_of(&account), &self.identity_of(&account), opts).await
    }
    /// Parse a user-entered repo reference with the bound account's provider grammar, resolve its clone URLs and clone it into `cwd`. A URL
    /// that belongs to a *different* provider gets a specific error instead of a generic parse failure.
    pub async fn clone_from_input(&self, account_id: &str, input: &str, dest_name: Option<&str>, cwd: &str, opts: &CloneOptions) -> Result<ClonedRepo> {
        let account = self.ensure_ssh_host(self.require_account(account_id).await?).await?;
        let urls = self.clone_urls_of(&account, input).await?;
        // SSH first (the account's key is pinned for it); fall back to HTTPS when the transport is unavailable (a DC instance with SSH
        // disabled, or an SSH-only one where the admin turned off HTTP(S) SCM hosting) or when the key upload is still pending (see
        // `pick_clone_url`). DC clone URLs are authoritative (never derived), so whatever the API reported is used.
        let https_url = urls.https.clone();
        let clone_url = pick_clone_url(&account, urls)?;
        let name = dest_name.map_or_else(|| repo_name_from(&clone_url), str::to_owned);
        // The derived name lands in `join(cwd, name)`; a repo literally named "." or ".." would otherwise resolve outside the workspace dir.
        if !is_valid_name(&name) {
            return Err(AccountError::new(400, "The repository resolves to an invalid project name.").into());
        }
        if sync::exists(&path::join(&[cwd, &name])) {
            return Err(AccountError::new(409, "A project with this name already exists.").into());
        }
        let result = self.clone_with_https_fallback(&account, &clone_url, https_url.as_deref(), &name, cwd, opts, false).await?;
        Ok(ClonedRepo { name, result })
    }
    /// Parse `input` with the account's provider grammar and ask the provider for the repo's clone URLs.
    async fn clone_urls_of(&self, account: &Account, input: &str) -> Result<CloneUrls> {
        let provider = provider_of(account)?;
        let Some(parsed) = provider.parse_repo_url(input, &self.url_ctx(account).url) else {
            let mut other = false;
            for provider_id in PROVIDER_IDS.iter().map(|id| id.as_str()).filter(|id| *id != account.provider.as_str()) {
                other = other || provider_for(provider_id)?.parse_repo_url(input, &UrlContext::default()).is_some();
            }
            let message = if other {
                format!("That URL belongs to a different provider — this workspace is bound to a {} account.", account.provider)
            } else {
                "Could not parse the repository URL for this account's provider.".to_owned()
            };
            return Err(AccountError::new(400, message).into());
        };
        provider.clone_urls(&self.creds_of(account), &parsed).await
    }
    /// Clone a repo the daemon just created through the provider API. Picks the transport exactly like [`Self::clone_from_input`] (SSH unless
    /// the account's key upload is still pending).
    pub async fn clone_created_repo(&self, id: &str, repo: &CreatedRepo, dest_name: &str, cwd: &str) -> Result<CloneResult> {
        let account = self.require_account(id).await?;
        let clone_url = pick_clone_url(&account, CloneUrls { ssh: Some(repo.ssh_url.clone()), https: repo.https_url.clone() })?;
        let known_public = repo.r#private == Some(false);
        self.clone_with_https_fallback(&account, &clone_url, repo.https_url.as_deref(), dest_name, cwd, &CloneOptions::default(), known_public).await
    }

    /// `clone_repo` over `url`, and, when that was SSH and the SSH layer refused the key, once more over the repo's own HTTPS URL
    /// (`https_url`, as the provider reported it; never derived), after removing whatever the failed clone left. Only when HTTPS can
    /// authenticate: the account has a token (its 0600 credential store answers git, so the token never reaches argv, a URL or a log), or the
    /// repo is known to be public. The retry never prompts. When it fails too, both failures are reported.
    #[allow(clippy::too_many_arguments)]
    async fn clone_with_https_fallback(
        &self,
        account: &Account,
        url: &str,
        https_url: Option<&str>,
        dest_name: &str,
        cwd: &str,
        opts: &CloneOptions,
        known_public: bool,
    ) -> Result<CloneResult> {
        let ssh = !is_http_url(url);
        let dest = path::join(&[cwd, dest_name]);
        let existed = sync::exists(&dest);
        let Err(ssh_error) = self.clone_repo(&account.id, url, dest_name, cwd, opts).await else {
            return Ok(CloneResult { transport: if ssh { CloneTransport::Ssh } else { CloneTransport::Https }, notice: None });
        };
        let refused = ssh_error.downcast_ref::<GitRemoteError>().is_some_and(|error| error.kind == GitRemoteErrorKind::Auth);
        let https_url = https_url.filter(|https_url| {
            ssh && rt::re!(r"^https:\/\/", "i").test(https_url) && (truthy(&account.token).is_some() || known_public) && refused
        });
        let Some(https_url) = https_url else { return Err(ssh_error) };
        if !existed {
            remove_dir(&dest).await;
        }
        if let Err(https_error) = self.clone_repo(&account.id, https_url, dest_name, cwd, &CloneOptions { no_prompt: true, ..opts.clone() }).await {
            let status = https_error.downcast_ref::<AccountError>().map_or(502, |error| error.status);
            let message = format!("{} Cloning over HTTPS instead also failed: {}", ssh_error.message(), https_error.message());
            return Err(AccountError::new(status, message).into());
        }
        let notice = "The SSH key was refused, so the repository was cloned over HTTPS instead.";
        Ok(CloneResult { transport: CloneTransport::Https, notice: Some(notice.to_owned()) })
    }

    // boxes: a project box clones IN the box (through credentials the host answers per request), so it needs the URL a clone would use without
    // the clone; the Blacksmith setup calls GitHub's REST API with the account's token, host-side only.

    /// [`Self::clone_from_input`]'s parse and transport choice, without cloning: the URL and the default dir name.
    pub async fn resolve_clone_target(&self, account_id: &str, input: &str) -> Result<CloneTarget> {
        let account = self.ensure_ssh_host(self.require_account(account_id).await?).await?;
        let url = pick_clone_url(&account, self.clone_urls_of(&account, input).await?)?;
        Ok(CloneTarget { name: repo_name_from(&url), url })
    }
    /// The URL [`Self::clone_created_repo`] would clone a just-created repo over.
    pub async fn clone_url_for_repo(&self, id: &str, repo: &CreatedRepo) -> Result<String> {
        let account = self.require_account(id).await?;
        pick_clone_url(&account, CloneUrls { ssh: Some(repo.ssh_url.clone()), https: repo.https_url.clone() })
    }
    /// The account's REST token, or `None` when it has none. Host-only: never returned by a route or logged.
    pub async fn hosting_token(&self, id: &str) -> Result<Option<String>> {
        Ok(self.require_account(id).await?.token.filter(|token| !token.is_empty()))
    }

    /// The `-c` config and env a remote git command runs with: exactly what a clone uses. SSH URLs pin the account's key through
    /// `GIT_SSH_COMMAND` (no token in the URL/argv) rather than relying on `includeIf` timing; HTTPS URLs point git at the account's 0600
    /// credential store (plus its CA bundle on DC). With no account (`None`, a public repo) every configured credential helper is reset, so
    /// nothing ambient answers for it; an anonymous SSH read is refused by its callers (it would offer this host's own keys and agent).
    /// `no_prompt` sets `GIT_TERMINAL_PROMPT=0`: an unattended git must fail, never wait on a prompt.
    async fn remote_transport(&self, account: Option<&Account>, url: &str, opts: RemoteTransportOptions) -> Result<RemoteTransport> {
        let mut config_args = vec![];
        let mut env = self.pinned_env();
        if opts.no_prompt {
            env.insert("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());
        }
        let batch = if opts.batch_ssh { " -o BatchMode=yes" } else { "" };
        let mut config = |pair: String| config_args.extend(["-c".to_owned(), pair]);
        match account {
            Some(account) if is_http_url(url) => {
                if let Some(token) = truthy(&account.token) {
                    self.write_credentials(account, token).await?;
                }
                config(format!("credential.helper=store --file={}", self.credentials_path(account)));
                if let Some(ca_cert_path) = truthy(&account.ca_cert_path) {
                    config(format!("http.sslCAInfo={ca_cert_path}"));
                }
            }
            None if is_http_url(url) => config("credential.helper=".to_owned()),
            Some(account) => {
                let command = ssh_command_for(account, self.known_hosts(account).await.as_deref());
                env.insert("GIT_SSH_COMMAND".to_owned(), format!("{command}{batch}"));
            }
            None => {}
        }
        Ok(RemoteTransport { config_args, env })
    }
    /// Clone a repo into a project dir, optionally at a ref (see [`CloneOptions`]), over the account's transport. `cwd` is the workspace dir,
    /// `dest_name` the new project subdir. A clone whose checkout fails is removed again, so a failed ref never leaves a half-made project
    /// behind. Errors surface stderr so the route can map them to 4xx.
    pub async fn clone_repo(&self, id: &str, url: &str, dest_name: &str, cwd: &str, opts: &CloneOptions) -> Result<()> {
        let account = self.require_account(id).await?;
        let r#ref = opts.r#ref.as_deref();
        if let Some(problem) = r#ref.and_then(|r#ref| clone_ref_problem(&r#ref.into())) {
            return Err(AccountError::new(400, problem).into());
        }
        let timeout_ms = opts.timeout_ms.or(opts.unattended.then_some(DEFAULT_CLONE_TIMEOUT_MS));
        let deadline = timeout_ms.map(|timeout_ms| now_ms() + timeout_ms);
        let transport = RemoteTransportOptions { no_prompt: opts.unattended || opts.no_prompt, ..Default::default() };
        let RemoteTransport { config_args, env } = self.remote_transport(Some(&account), url, transport).await?;
        let dest = path::join(&[cwd, dest_name]);
        let git = |args: Vec<String>, at: &str| {
            let options = AccountsExecOptions {
                cwd: Some(at.to_owned()),
                env: Some(env.clone()),
                timeout: deadline.map(|deadline| (deadline - now_ms()).max(1_000)),
                max_buffer: Some(GIT_MAX_BUFFER),
            };
            (self.exec)("git".to_owned(), [config_args.clone(), args].concat(), options)
        };
        let words = |args: &[&str]| args.iter().map(|&arg| arg.to_owned()).collect::<Vec<_>>();

        let clone_failure = |error: &Error| -> Error {
            if timed_out(error) {
                let message = format!("Could not clone the repository: timed out after {} s.", rounded_seconds(timeout_ms.unwrap_or(0)));
                return GitRemoteError::new(504, message, GitRemoteErrorKind::Timeout).into();
            }
            let detail = redact_url_userinfo(&err_text(error));
            // The whole stderr: `err_text` keeps 200 characters, which can cut the line that matters.
            if is_ssh_key_refusal(text_prop(error, "stderr")) {
                let message = format!("Could not clone the repository over SSH: the key was refused. {detail}");
                return GitRemoteError::new(400, message, GitRemoteErrorKind::Auth).into();
            }
            if detail.contains("HTTP 410") {
                let message =
                    "Bitbucket rejected the stored credential (410) — app passwords were removed July 2026; reconnect with a scoped API token.";
                return AccountError::new(400, message).into();
            }
            AccountError::new(502, format!("Could not clone the repository: {detail}")).into()
        };

        // A commit is checked out after a plain clone; a name rides `--branch`, and an abbreviated hex that names no branch or tag is retried
        // as a commit.
        let mut commit = r#ref.filter(|r#ref| is_full_sha(r#ref));
        if let Err(error) = git(clone_args(url, dest_name, r#ref.filter(|_| commit.is_none())), cwd).await {
            let abbreviated = r#ref.filter(|r#ref| may_be_abbreviated_sha(r#ref) && !timed_out(&error) && is_missing_remote_ref(&err_text(&error)));
            if abbreviated.is_none() {
                return Err(clone_failure(&error));
            }
            commit = abbreviated;
            git(clone_args(url, dest_name, None), cwd).await.map_err(|error| clone_failure(&error))?;
        }
        let Some(commit) = commit else { return Ok(()) };
        let checked_out: Result<()> = async {
            let Err(error) = git(words(&["checkout", "--detach", commit]), &dest).await else { return Ok(()) };
            if timed_out(&error) {
                return Err(error);
            }
            // Not among the cloned refs (a fork's PR head, a sha no branch holds any more): fetch it by id (GitHub and Bitbucket serve
            // reachable commits), then check that out. A fetch needs the FULL id: an abbreviation (Bitbucket Cloud lists 12 hex) is first
            // resolved against every ref the remote advertises (GitHub's refs/pull/*, DC's refs/pull-requests/*).
            let mut full = commit.to_owned();
            if !is_full_sha(commit) {
                let listed = git(words(&["ls-remote", "origin"]), &dest).await?;
                full = resolve_abbreviated_sha(&listed.stdout, commit).ok_or_else(|| {
                    Error::new(format!(
                        "{commit} is an abbreviated commit id that no branch or advertised ref of the remote resolves (a PR from a fork?) — use a branch or the full sha"
                    ))
                })?;
            }
            git(words(&["fetch", "origin", &full]), &dest).await?;
            git(words(&["checkout", "--detach", "FETCH_HEAD"]), &dest).await?;
            Ok(())
        }
        .await;
        let Err(error) = checked_out else { return Ok(()) };
        remove_dir(&dest).await;
        if timed_out(&error) {
            return Err(clone_failure(&error));
        }
        let message = format!("Cloned, but could not check out {commit}: {}", redact_url_userinfo(&err_text(&error)));
        Err(AccountError::new(400, message).into())
    }
    /// `git ls-remote` over the account's clone transport (plus SSH BatchMode); `account_id: None` reads a public repo anonymously. Returns the
    /// remote's branches, its tags (an annotated tag's `commit` is its peeled `^{}` sha) and, unless `default_branch: Some(false)`, the branch
    /// its HEAD names. Failures are `GitRemoteError`s (`auth`, `not_found`, `timeout`, `upstream`) whose message never carries a credential.
    pub async fn ls_remote(&self, account_id: Option<&str>, url: &str, opts: LsRemoteOptions) -> Result<LsRemoteResult> {
        let trimmed = str16::trim(url);
        if let Some(problem) = remote_url_problem(trimmed) {
            return Err(GitRemoteError::new(400, problem, GitRemoteErrorKind::Unsupported).into());
        }
        let account = match account_id {
            Some(account_id) => Some(self.require_account(account_id).await?),
            None => None,
        };
        if account.is_none() && !rt::re!(r"^(https?|git):\/\/", "i").test(trimmed) {
            // Anonymous SSH would offer this host's own keys and agent, and trust its known_hosts.
            let message = "Reading a repository over SSH needs a git account. For a public repository use its https:// URL.";
            return Err(GitRemoteError::new(400, message, GitRemoteErrorKind::Unsupported).into());
        }
        let transport = RemoteTransportOptions { batch_ssh: true, no_prompt: true };
        let RemoteTransport { config_args, env } = self.remote_transport(account.as_ref(), trimmed, transport).await?;
        let timeout_ms = opts.timeout_ms.unwrap_or(LS_REMOTE_TIMEOUT_MS);
        let command: &[&str] = if opts.default_branch == Some(false) {
            &["ls-remote", "--heads", "--tags", "--", trimmed]
        } else {
            &["ls-remote", "--symref", "--", trimmed]
        };
        let args = config_args.into_iter().chain(command.iter().map(|&arg| arg.to_owned())).collect();
        let options = AccountsExecOptions {
            cwd: Some(self.home.clone()),
            env: Some(env),
            timeout: Some(timeout_ms),
            max_buffer: Some(GIT_MAX_BUFFER),
        };
        match (self.exec)("git".to_owned(), args, options).await {
            Ok(listed) => Ok(parse_ls_remote(&listed.stdout)),
            Err(error) => Err(remote_git_error("git ls-remote", &error, timeout_ms).into()),
        }
    }
    /// Resolve the provider, the repo and the credentials a REST listing of `url` runs with. With an account, its provider's grammar (anchored
    /// to its instance on DC) must parse the URL; its token authenticates, and an account with no token reads anonymously. With none, the
    /// URL's host picks the provider (github.com, bitbucket.org) and the read is anonymous; any other host has no anonymous REST
    /// (`unsupported`).
    async fn rest_target(&self, account_id: Option<&str>, url: &str) -> Result<RestTarget> {
        let trimmed = str16::trim(url);
        let unsupported = |message: String| GitRemoteError::new(400, message, GitRemoteErrorKind::Unsupported);
        if let Some(account_id) = account_id {
            let account = self.require_account(account_id).await?;
            let provider = provider_of(&account)?;
            let Some(repo) = provider.parse_repo_url(trimmed, &self.url_ctx(&account).url) else {
                return Err(unsupported(format!("That repository URL does not belong to this {} account.", account.provider)).into());
            };
            return Ok(RestTarget { provider, repo, creds: truthy(&account.token).map(|_| self.creds_of(&account)) });
        }
        let host = parse_remote_url(trimmed).map(|parsed| parsed.host);
        let provider = match host.as_deref() {
            Some("github.com") => Some(provider_for(GitProviderId::Github.as_str())?),
            Some("bitbucket.org") => Some(provider_for(GitProviderId::BitbucketCloud.as_str())?),
            _ => None,
        };
        let target = provider.and_then(|provider| Some((provider, provider.parse_repo_url(trimmed, &UrlContext::default())?)));
        let Some((provider, repo)) = target else {
            let message = "Pull requests and releases can be read without an account only on github.com and bitbucket.org.";
            return Err(unsupported(message.to_owned()).into());
        };
        Ok(RestTarget { provider, repo, creds: None })
    }
    /// One page (≤ 50) of the repo's pull requests, most recently updated first, with ETag support. Never returns a token.
    pub async fn list_pull_requests(&self, account_id: Option<&str>, url: &str, opts: &ConditionalListOptions) -> Result<ConditionalPage<PullRequestInfo>> {
        let RestTarget { provider, repo, creds } = self.rest_target(account_id, url).await?;
        provider.list_pull_requests(creds.as_ref(), &repo, opts).await
    }
    /// The stored GitHub token a read-only preview of `owner`'s repository runs with (chat link previews), or `None` to read anonymously.
    /// Prefers the account bound to the project's workspace, then the account whose login is `owner`, then any GitHub account with a token.
    pub async fn github_read_credential(&self, opts: &GithubReadCredentialOptions) -> Result<Option<GithubReadCredential>> {
        let accounts = self.read().await?.accounts;
        let mut candidates = accounts.iter().filter(|account| account.provider == StoredProviderId::Github && truthy(&account.token).is_some());
        let owner = opts.owner.to_lowercase();
        let preferred = truthy(&opts.preferred_account_id);
        let chosen = (candidates.clone().find(|account| preferred == Some(account.id.as_str())))
            .or_else(|| candidates.clone().find(|account| account.login.to_lowercase() == owner))
            .or_else(|| candidates.next());
        Ok(chosen.map(|account| GithubReadCredential { account_id: account.id.clone(), token: account.token.clone().unwrap_or_default() }))
    }
    /// One page of the repo's releases, newest first (GitHub only; others answer `unsupported`).
    pub async fn list_releases(&self, account_id: Option<&str>, url: &str, opts: &ConditionalListOptions) -> Result<ConditionalPage<ReleaseInfo>> {
        let RestTarget { provider, repo, creds } = self.rest_target(account_id, url).await?;
        provider.list_releases(creds.as_ref(), &repo, opts).await
    }
    /// Finish the Bitbucket DC manual-key flow: the instance refused the token-based key upload, the user pasted the public key on the SSH keys
    /// page, and this verifies it landed (then clears the pending flag).
    pub async fn confirm_key(&self, id: &str) -> Result<AccountSummary> {
        let account = self.require_account(id).await?;
        self.assert_token(&account)?;
        let found = provider_of(&account)?.find_ssh_key(&self.creds_of(&account), &self.identity_of(&account), &account.public_key).await?;
        let Some(found) = found else {
            return Err(AccountError::new(404, "The key is not on the server yet — paste it at the SSH keys page, then retry.").into());
        };
        let mut config = self.read().await?;
        let Some(stored) = config.accounts.iter_mut().find(|account| account.id == id) else {
            return Err(AccountError::new(404, "Account not found.").into());
        };
        stored.remote_key_id = Some(found.key_id);
        stored.key_upload_pending = None;
        let summary = self.to_summary(stored);
        self.write(&config).await?;
        Ok(summary)
    }

    // Per-workspace git binding.

    /// `<keys>/<id>.<extension>`: a file of the account's.
    fn key_file(&self, account: &Account, extension: &str) -> String {
        path::join(&[&self.keys_dir_path, &format!("{}.{extension}", account.id)])
    }
    /// Path of the per-account include file (one file per account, reused by all its workspaces).
    fn include_path(&self, account: &Account) -> String {
        self.key_file(account, "gitconfig")
    }
    /// Path of the per-account HTTPS credential store (token at rest, 0600).
    fn credentials_path(&self, account: &Account) -> String {
        self.key_file(account, "git-credentials")
    }
    /// Path of the per-account CLI helper env file (Bitbucket; token at rest, 0600).
    fn cli_env_path(&self, account: &Account) -> String {
        self.key_file(account, "env")
    }
    /// Bring the HTTPS credential store in line with the account's `token`: git erases the line of a credential a server refused, and an
    /// account bound to no workspace has no store until its first use.
    async fn write_credentials(&self, account: &Account, token: &str) -> Result<()> {
        let path = self.credentials_path(account);
        let line = build_credential_file_line(&provider_of(account)?.credential_spec(&self.url_ctx(account))?, token);
        if fs::read_file_to_string(&path).await.is_ok_and(|stored| stored == line) {
            return Ok(());
        }
        write_file_atomic(&path, &line, 0o600, false, WriteFileAtomicOptions::default()).await
    }
    /// Write/refresh the per-account include file: identity + sshCommand, and, when a token is present, HTTPS credentials. This file is pulled
    /// into every repo under a bound workspace via the `includeIf` rule, so everything set here applies to that workspace's
    /// terminals/agents and ONLY them.
    async fn write_include_file(&self, account: &Account) -> Result<String> {
        let include_path = self.include_path(account);
        let ssh_command = ssh_command_for(account, self.known_hosts(account).await.as_deref());
        let file = ["config", "--file", &include_path];
        let set = async |key: &str, value: &str| self.git(&[&file[..], &[key, value]].concat()).await;
        set("user.name", &account.git_name).await?;
        set("user.email", &account.git_email).await?;
        set("core.sshCommand", &ssh_command).await?;

        // HTTPS auth for this account's workspaces: when a token exists, stash it in a 0600 credential-store file and point a host-scoped
        // `credential.helper` at it (here, inside the includeIf'd file, so HTTPS git works for repos under a bound workspace, and only
        // there). The token rides a file git reads, never a command line. The host + username are provider-specific (Bitbucket Cloud
        // authenticates git as the literal `x-bitbucket-api-token-auth`). Tokenless: strip both.
        let spec = provider_of(account)?.credential_spec(&self.url_ctx(account))?;
        let creds_path = self.credentials_path(account);
        let credential_key = format!("credential.https://{}.helper", spec.host);
        match truthy(&account.token) {
            Some(token) => {
                self.write_credentials(account, token).await?;
                set(&credential_key, &format!("store --file={creds_path}")).await?;
            }
            None => {
                remove_file(&creds_path).await;
                let _ = set("--unset", &credential_key).await;
            }
        }

        // DC with an internal/self-signed CA: teach git to trust the same bundle the daemon's REST calls use, scoped to the instance URL.
        if let (Some(ca_cert_path), Some(base_url)) = (truthy(&account.ca_cert_path), truthy(&account.base_url)) {
            set(&format!("http.{base_url}.sslCAInfo"), ca_cert_path).await?;
        }
        Ok(include_path)
    }
    /// Make the account's token usable from terminals/agents.
    ///
    /// GitHub: `<HOME>/.config/gh/hosts.yml` (0600, under the pinned HOME) so the `gh` CLI is authenticated as this account. `gh` itself must
    /// be installed on the host; when absent this file simply sits unused. hosts.yml is keyed by host, so with multiple accounts the
    /// most-recently-synced wins; other hosts' logins and gh's own `users` list are kept.
    ///
    /// Bitbucket (both variants): no `gh` equivalent exists, so write a 0600 `<keys>/<id>.env` helper file agents can `source` on demand; it
    /// is never injected into session env.
    ///
    /// No-op without a token. Best-effort: git and the account work without it, so a file that cannot be written is only logged.
    async fn sync_cli_auth(&self, account: &Account) {
        if let Err(error) = self.write_cli_auth(account).await {
            rt::console::warn(&format!("Could not write the CLI login of git account {}: {}", account.id, err_text(&error)));
        }
    }
    async fn write_cli_auth(&self, account: &Account) -> Result<()> {
        let Some(token) = truthy(&account.token) else { return Ok(()) };
        if account.provider == StoredProviderId::Github {
            let mut hosts = self.read_gh_hosts().await?;
            let mut entry = record(&mut hosts, "github.com").cloned().unwrap_or_default();
            entry.entry("git_protocol").or_insert_with(|| "ssh".into());
            entry.insert("oauth_token".to_owned(), token.into());
            entry.insert("user".to_owned(), account.login.clone().into());
            if let Some(users) = record(&mut entry, "users") {
                let mut user = record(users, &account.login).cloned().unwrap_or_default();
                user.insert("oauth_token".to_owned(), token.into());
                users.insert(account.login.clone(), user.into());
            }
            hosts.insert("github.com".to_owned(), entry.into());
            return self.write_gh_hosts(hosts).await;
        }

        let cloud = account.provider == StoredProviderId::BitbucketCloud;
        let base_url = if cloud { "https://api.bitbucket.org/2.0" } else { account.base_url.as_deref().unwrap_or("") };
        let user = if cloud { account.email.as_deref().unwrap_or("") } else { &account.login };
        // Quoted, because a shell sources this file.
        let body = [
            ("PROVIDER", account.provider.as_str()),
            ("BASE_URL", base_url),
            ("USER", user),
            ("TOKEN", token),
            ("AUTH", if cloud { "basic" } else { "bearer" }),
        ]
        .map(|(name, value)| format!("BITBUCKET_{name}={}\n", sh_quote(value)))
        .concat();
        self.ensure_keys_dir().await;
        write_private_file(&self.cli_env_path(account), &body).await
    }
    fn gh_hosts_path(&self) -> String {
        path::join(&[&self.home, ".config", "gh", "hosts.yml"])
    }
    /// gh's logins by host. A file that is not one is an error (without its text: it holds tokens), never overwritten.
    async fn read_gh_hosts(&self) -> Result<JsonMap> {
        let raw = match fs::read_file_to_string(&self.gh_hosts_path()).await {
            Err(error) if error.code() == Some("ENOENT") => return Ok(JsonMap::new()),
            raw => raw?,
        };
        match yaml_js::parse(&raw, &yaml_js::Options { log_level: yaml_js::LogLevel::Error, ..Default::default() }).map(|hosts| hosts.to_json()) {
            Ok(Value::Object(hosts)) => Ok(hosts),
            Ok(Value::Null) => Ok(JsonMap::new()),
            _ => Err(Error::new("gh's hosts.yml is unreadable; refusing to overwrite it.")),
        }
    }
    async fn write_gh_hosts(&self, hosts: JsonMap) -> Result<()> {
        let text = yaml_js::stringify(Value::Object(hosts), &yaml_js::Options { indent: 4, line_width: 0, ..Default::default() })?;
        write_file_atomic(&self.gh_hosts_path(), &text, 0o600, false, WriteFileAtomicOptions::default()).await
    }
    /// Take `token` out of gh's hosts.yml; another login gh knows for github.com becomes the active one. True when none is left.
    async fn forget_gh_token(&self, token: &str) -> Result<bool> {
        let mut hosts = self.read_gh_hosts().await?;
        let Some(entry) = record(&mut hosts, "github.com") else { return Ok(false) };
        let active = entry.get("oauth_token").and_then(Value::as_str) == Some(token);
        let mut next = None;
        let mut forgotten = false;
        if let Some(users) = record(entry, "users") {
            let known = users.len();
            users.retain(|_, user| user.get("oauth_token").and_then(Value::as_str) != Some(token));
            forgotten = users.len() < known;
            next = users.iter().next().map(|(login, user)| (login.clone(), user.get("oauth_token").cloned()));
        }
        if !active && !forgotten {
            return Ok(false);
        }
        match next {
            _ if !active => {}
            Some((login, token)) => {
                entry.insert("user".to_owned(), login.into());
                match token {
                    Some(token) => entry.insert("oauth_token".to_owned(), token),
                    None => entry.shift_remove("oauth_token"),
                };
            }
            None => {
                hosts.shift_remove("github.com");
            }
        }
        let signed_out = !hosts.contains_key("github.com");
        self.write_gh_hosts(hosts).await?;
        Ok(signed_out)
    }
    /// git's `includeIf` condition for a workspace dir: case-insensitive `gitdir/i` on macOS/Windows (case-insensitive filesystems),
    /// case-sensitive `gitdir:` on Linux. Trailing slash = the dir and everything under it. `real` must already be realpath-resolved (git
    /// resolves symlinks when matching, e.g. macOS /var → /private/var).
    fn gitdir_condition(&self, real: &str) -> String {
        let case_insensitive = matches!(process::platform(), "darwin" | "win32");
        format!("gitdir{}:{real}/", if case_insensitive { "/i" } else { "" })
    }
    /// Bind an account to a workspace dir: ensure the include file exists, then register one global `includeIf` rule keyed on the REALPATH of
    /// the dir. Fails with whatever git or the filesystem said.
    pub async fn bind_workspace(&self, account_id: &str, workspace_dir: &str) -> Result<()> {
        let account = self.require_account(account_id).await?;
        let include_path = self.write_include_file(&account).await?;
        self.sync_cli_auth(&account).await;
        let real = fs::realpath(workspace_dir).await?;
        self.git(&["config", "--global", &format!("includeIf.{}.path", self.gitdir_condition(&real)), &include_path]).await
    }
    /// Remove a workspace's `includeIf` rule (on workspace delete). Best-effort: "not found" is swallowed.
    pub async fn unbind_workspace(&self, workspace_dir: &str) {
        // Dir already gone: fall back to the literal path with the same matcher.
        let real = fs::realpath(workspace_dir).await.unwrap_or_else(|_| workspace_dir.to_owned());
        let condition = self.gitdir_condition(&real);
        // Unset the value, then drop the now-empty section.
        let _ = self.git(&["config", "--global", "--unset", &format!("includeIf.{condition}.path")]).await;
        let _ = self.git(&["config", "--global", "--remove-section", &format!("includeIf.{condition}")]).await;
    }

    // Helpers.

    /// The daemon's env with HOME pinned.
    fn pinned_env(&self) -> Env {
        let mut env = rt::env::all();
        env.insert("HOME".to_owned(), self.home.clone());
        env
    }
    /// Run `git` with HOME pinned (so --global edits the same ~/.gitconfig sessions read).
    async fn git(&self, args: &[&str]) -> Result<()> {
        run("git", args, AccountsExecOptions { env: Some(self.pinned_env()), ..Default::default() }).await?;
        Ok(())
    }
    /// Fail early with a clear, platform-specific message if `git`/`ssh-keygen` are not on PATH. `git --version` exits 0; `ssh-keygen -?`
    /// exits non-zero (usage) but still proves presence: only a spawn ENOENT means "missing".
    async fn require_binaries(&self) -> Result<()> {
        for (bin, arg) in [("git", "--version"), ("ssh-keygen", "-?")] {
            let ran = run(bin, &[arg], AccountsExecOptions::default()).await;
            if ran.is_err_and(|error| error.code() == Some("ENOENT")) {
                let message = format!(
                    "Required tool \"{bin}\" was not found on the daemon host. macOS: install the Xcode Command Line Tools (xcode-select --install). Linux: install git + openssh-client."
                );
                return Err(AccountError::new(500, message).into());
            }
        }
        Ok(())
    }
}

/// A failed exec's whole `stdout` or `stderr`, "" when it has none.
fn text_prop<'e>(error: &'e Error, name: &str) -> &'e str {
    error.prop(name).and_then(Value::as_str).unwrap_or("")
}

fn err_text(error: &Error) -> String {
    match text_prop(error, "stderr") {
        "" => error.message().to_owned(),
        stderr => str16::slice(stderr, 0, 200).into_owned(),
    }
}

#[cfg(test)]
#[path = "accounts_clone_url_test.rs"]
mod accounts_clone_url_test;
#[cfg(test)]
#[path = "accounts_remote_test.rs"]
mod accounts_remote_test;
#[cfg(test)]
#[path = "github_links/credential_test.rs"]
mod credential_test;
