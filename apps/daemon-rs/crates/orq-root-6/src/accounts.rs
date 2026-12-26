//! Port of apps/daemon/src/accounts.ts
use orq_api_5::api_pkg::{AccountSummary, AccountTestResult, CreateAccountRequest, GitProviderId, OwnerSummary, RepoSummary};
use orq_providers_1::providers::types::{ConditionalListOptions, ConditionalPage, CreateRepoOpts, PullRequestInfo, ReleaseInfo};
use orq_root_3::workflows::git_remote::LsRemoteResult;
use rt::process::ExecOutput;
use rt::{Env, LocalBoxFuture, Result};
use serde::{Deserialize, Serialize};
use std::rc::Rc;

/// Re-exported so importers keep working after the class moved to its own module.
pub use orq_root_5::account_error::AccountError;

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

/// Every provider id, for the "that URL belongs to another provider" hint.
const PROVIDER_IDS: [GitProviderId; 3] = [GitProviderId::Github, GitProviderId::BitbucketCloud, GitProviderId::BitbucketServer];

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
        todo!()
    }

    // CRUD. Errors of every method are AccountErrors with the status the route replies with, unless said otherwise.

    /// The connected accounts, without anything secret.
    pub async fn list(&self) -> Result<Vec<AccountSummary>> {
        todo!()
    }
    /// Connect a git account: generate an SSH key, upload it to the provider with the token, read the identity, then persist. On any failure
    /// after keygen, the generated files are cleaned up so a retry is idempotent.
    ///
    /// Bitbucket Cloud needs the Atlassian account email (REST Basic auth username); Bitbucket Server/DC needs the instance base URL + a
    /// username, is probed BEFORE the token is used (wrong-context-path detection + the ed25519-vs-RSA version gate), and may store a
    /// per-account CA bundle.
    pub async fn add(&self, req: CreateAccountRequest) -> Result<AccountSummary> {
        todo!()
    }
    /// Disconnect an account. Blocked (409) while bound to any workspace: the caller passes the names currently bound to it. Otherwise removes
    /// the key from the provider (best-effort) and deletes every local file for the account.
    pub async fn remove(&self, id: &str, bound_workspaces: &[String]) -> Result<()> {
        todo!()
    }
    /// Probe auth: `ssh -T` against the account's provider with this account's key.
    pub async fn test(&self, id: &str) -> Result<AccountTestResult> {
        todo!()
    }

    // Provider token & repos (REST).

    /// Persist a provider token for an existing account. REJECTS a token whose login differs from the account's.
    pub async fn set_token(&self, id: &str, token: &str, token_expires_at: Option<&str>) -> Result<()> {
        todo!()
    }
    /// List repos the account can reach.
    pub async fn list_repos(&self, id: &str) -> Result<Vec<RepoSummary>> {
        todo!()
    }
    /// Owners the account can create repos under: the user + GitHub orgs, Bitbucket Cloud workspaces, or DC projects (+ the personal
    /// `~project`).
    pub async fn list_owners(&self, id: &str) -> Result<Vec<OwnerSummary>> {
        todo!()
    }
    /// Create a repo for the account. `owner` is an id from [`Self::list_owners`].
    pub async fn create_repo(&self, id: &str, opts: &CreateRepoOpts) -> Result<RepoSummary> {
        todo!()
    }
    /// Parse a user-entered repo reference with the bound account's provider grammar, resolve its clone URLs and clone it into `cwd`. A URL
    /// that belongs to a *different* provider gets a specific error instead of a generic parse failure.
    pub async fn clone_from_input(&self, account_id: &str, input: &str, dest_name: Option<&str>, cwd: &str, opts: &CloneOptions) -> Result<ClonedRepo> {
        todo!()
    }
    /// Clone a repo the daemon just created through the provider API. Picks the transport exactly like [`Self::clone_from_input`] (SSH unless
    /// the account's key upload is still pending).
    pub async fn clone_created_repo(&self, id: &str, repo: &CreatedRepo, dest_name: &str, cwd: &str) -> Result<CloneResult> {
        todo!()
    }

    // boxes: a project box clones IN the box (through credentials the host answers per request), so it needs the URL a clone would use without
    // the clone; the Blacksmith setup calls GitHub's REST API with the account's token, host-side only.

    /// [`Self::clone_from_input`]'s parse and transport choice, without cloning: the URL and the default dir name.
    pub async fn resolve_clone_target(&self, account_id: &str, input: &str) -> Result<CloneTarget> {
        todo!()
    }
    /// The URL [`Self::clone_created_repo`] would clone a just-created repo over.
    pub async fn clone_url_for_repo(&self, id: &str, repo: &CreatedRepo) -> Result<String> {
        todo!()
    }
    /// The account's REST token, or `None` when it has none. Host-only: never returned by a route or logged.
    pub async fn hosting_token(&self, id: &str) -> Result<Option<String>> {
        todo!()
    }

    /// Clone a repo into a project dir, optionally at a ref (see [`CloneOptions`]), over the account's transport. `cwd` is the workspace dir,
    /// `dest_name` the new project subdir. A clone whose checkout fails is removed again, so a failed ref never leaves a half-made project
    /// behind. Errors surface stderr so the route can map them to 4xx.
    pub async fn clone_repo(&self, id: &str, url: &str, dest_name: &str, cwd: &str, opts: &CloneOptions) -> Result<()> {
        todo!()
    }
    /// `git ls-remote` over the account's clone transport (plus SSH BatchMode); `account_id: None` reads a public repo anonymously. Returns the
    /// remote's branches, its tags (an annotated tag's `commit` is its peeled `^{}` sha) and, unless `default_branch: Some(false)`, the branch
    /// its HEAD names. Failures are `GitRemoteError`s (`auth`, `not_found`, `timeout`, `upstream`) whose message never carries a credential.
    pub async fn ls_remote(&self, account_id: Option<&str>, url: &str, opts: LsRemoteOptions) -> Result<LsRemoteResult> {
        todo!()
    }
    /// One page (≤ 50) of the repo's pull requests, most recently updated first, with ETag support. Never returns a token.
    pub async fn list_pull_requests(&self, account_id: Option<&str>, url: &str, opts: &ConditionalListOptions) -> Result<ConditionalPage<PullRequestInfo>> {
        todo!()
    }
    /// The stored GitHub token a read-only preview of `owner`'s repository runs with (chat link previews), or `None` to read anonymously.
    /// Prefers the account bound to the project's workspace, then the account whose login is `owner`, then any GitHub account with a token.
    pub async fn github_read_credential(&self, opts: &GithubReadCredentialOptions) -> Result<Option<GithubReadCredential>> {
        todo!()
    }
    /// One page of the repo's releases, newest first (GitHub only; others answer `unsupported`).
    pub async fn list_releases(&self, account_id: Option<&str>, url: &str, opts: &ConditionalListOptions) -> Result<ConditionalPage<ReleaseInfo>> {
        todo!()
    }
    /// Finish the Bitbucket DC manual-key flow: the instance refused the token-based key upload, the user pasted the public key on the SSH keys
    /// page, and this verifies it landed (then clears the pending flag).
    pub async fn confirm_key(&self, id: &str) -> Result<AccountSummary> {
        todo!()
    }

    // Per-workspace git binding.

    /// Bind an account to a workspace dir: ensure the include file exists, then register one global `includeIf` rule keyed on the REALPATH of
    /// the dir. Fails with whatever git or the filesystem said.
    pub async fn bind_workspace(&self, account_id: &str, workspace_dir: &str) -> Result<()> {
        todo!()
    }
    /// Remove a workspace's `includeIf` rule (on workspace delete). Best-effort: "not found" is swallowed.
    pub async fn unbind_workspace(&self, workspace_dir: &str) {
        todo!()
    }
}
