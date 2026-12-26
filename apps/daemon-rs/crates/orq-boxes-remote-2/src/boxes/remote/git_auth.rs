//! Port of apps/daemon/src/boxes/remote/git-auth.ts
//!
//! Git authentication for boxes (owner decision: a box never receives a git hosting token, in any form). Two box → host entry points,
//! registered on the hub:
//!
//! - `git.credential` (request): the git credential-helper protocol behind `orq-agent git-credential <get|store|erase>`. It ALWAYS
//!   answers nothing: HTTPS git in a box has no credentials. Box git reaches the account's host over SSH only: [`box_git_config`]
//!   gives the box setup the `url.<ssh>.insteadOf <https>` rewrites and the host keys to trust, and [`box_clone_url`] the SSH form of
//!   a clone URL.
//! - `ssh-agent` (channel): the OpenSSH agent protocol, served on the host with the bound account's key from `<appdir>/daemon/keys`
//!   (never sent to the box) and a RESTRICTED signer:
//!   - `REQUEST_IDENTITIES` lists the account's public key;
//!   - `SIGN_REQUEST` signs only an SSH public-key user-authentication request (RFC 4252 §7, or OpenSSH's
//!     `publickey-hostbound-v00@openssh.com`) for the provider's git user with that very key, never SSHSIG (`ssh-keygen -Y sign`,
//!     commit signing), never arbitrary data;
//!   - `session-bind@openssh.com` (extension) binds the connection to the server's host key once its signature over the session id
//!     verifies AND the key is a known_hosts key of the account's git host; a bind to any other key, a forwarding bind and a second
//!     bind are refused, and refuse every later signature on that connection. Once bound, a signature is only for that session (and,
//!     hostbound, that host key);
//!   - everything else is `SSH_AGENT_FAILURE`.
//!
//!   A signature the box obtains can therefore only log in as the account (as the git user): what SSH git at its host needs, and
//!   nothing more.
//!
//! Scope: a project box can use ONLY its own workspace's account. A temporary box (no project) gets no git identity at all. Nothing
//! here logs a key, a credential request's fields or the data being signed.
//!
//! The GitHub CLI follows the same rule through its own channel: `gh_api.rs`.
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRequestContext};
use orq_config_3::config_pkg::{Account, GitProviderId};
use rt::crypto::KeyObject;
use rt::json::{Map, Value};
use rt::stream::{Bytes, Duplex};
use rt::{Error, LocalBoxFuture, Result};
use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

// Which account a box may use

/// By workspace name: the Git hosting account bound to it (`workspaces.json` `gitAccountId`), or `None`. `A` is the part of the
/// `Account` its reader needs.
pub type WorkspaceAccount<A> = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<A>>>>;

/// The account fields git auth needs (a stored `Account`; host-only, it holds the key path). No token: a box never gets one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxGitAccount {
    pub id: String,
    pub provider: GitProviderId,
    pub login: String,
    pub email: Option<String>,
    pub base_url: Option<String>,
    pub ssh_host: Option<String>,
    pub public_key: String,
    pub key_path: String,
}
impl BoxGitAccount {
    /// The fields that say where its git traffic goes.
    pub fn endpoint(&self) -> BoxGitEndpoint {
        BoxGitEndpoint {
            provider: self.provider,
            login: self.login.clone(),
            email: self.email.clone(),
            base_url: self.base_url.clone(),
            ssh_host: self.ssh_host.clone(),
        }
    }
}
impl From<Account> for BoxGitAccount {
    fn from(account: Account) -> Self {
        let Account { id, provider, login, email, base_url, ssh_host, public_key, key_path, .. } = account;
        Self { id, provider, login, email, base_url, ssh_host, public_key, key_path }
    }
}

/// The account fields that say where its git traffic goes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxGitEndpoint {
    pub provider: GitProviderId,
    pub login: String,
    pub email: Option<String>,
    pub base_url: Option<String>,
    pub ssh_host: Option<String>,
}
impl From<Account> for BoxGitEndpoint {
    fn from(account: Account) -> Self {
        BoxGitAccount::from(account).endpoint()
    }
}

/// `(host, port)`, `port` `None` = 22: known_hosts text the host trusts for it, i.e. the daemon's pinned file and the daemon user's
/// own entries (`service/known_hosts.rs`). Lines for other hosts are ignored here.
pub type BoxKnownHosts = Rc<dyn Fn(&str, Option<u16>) -> LocalBoxFuture<'static, Result<String>>>;

/// `logger.warn(message, meta)`.
pub type BoxGitAuthWarn = Rc<dyn Fn(&str, &Map<String, Value>)>;

/// What [`register_box_git_auth`] uses.
#[derive(Clone)]
pub struct BoxGitAuthDeps {
    pub workspace_account: WorkspaceAccount<BoxGitAccount>,
    pub known_hosts: BoxKnownHosts,
    pub logger: Option<BoxGitAuthWarn>,
}

/// The daemon's stores [`workspace_account_from_files`] reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceAccountFiles {
    pub accounts_file: String,
    pub workspaces_meta_file: String,
}

/// [`WorkspaceAccount`] over the daemon's own stores, read at every call (both are small, and an account rebound or re-keyed in
/// Settings applies at once). `None` when a store cannot be read. `A`: `Account`, [`BoxGitAccount`] or `BoxGhAccount`.
pub fn workspace_account_from_files<A: From<Account> + 'static>(files: WorkspaceAccountFiles) -> WorkspaceAccount<A> {
    todo!()
}

/// The account a box may authenticate as: its project's workspace account; none for a temporary box.
pub async fn account_for_box<A>(context: &BoxRequestContext, workspace_account: &WorkspaceAccount<A>) -> Result<Option<A>> {
    todo!()
}

// SSH-only git: the account's SSH endpoint, the box's git config, clone URLs

/// Where an account's git traffic goes over SSH, and as whom.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxGitSshTarget {
    /// The SSH user the git host authenticates ("git" on GitHub, Bitbucket Cloud and Data Center).
    pub user: String,
    /// Lower-case host name of the SSH endpoint.
    pub host: String,
    /// Non-default SSH port (Data Center: 7999 by default); `None` = 22.
    pub port: Option<u16>,
    /// HTTPS URL prefixes of the account's repositories, each rewritten to [`Self::ssh_base`].
    pub https_prefixes: Vec<String>,
    /// The SSH form those prefixes become: `git@github.com:` or `ssh://git@bb.corp.example:7999/`.
    pub ssh_base: String,
}

/// The SSH endpoint of an account (from its provider's `ssh_probe`), or `None` when the account has none (a Data Center instance with
/// SSH turned off): git in its boxes then has no remote access.
pub fn box_git_ssh_target(account: &BoxGitEndpoint) -> Option<BoxGitSshTarget> {
    todo!()
}

/// One entry of [`BoxGitConfig::entries`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxGitConfigEntry {
    pub key: String,
    pub value: String,
}

/// The box's git configuration for an account: SSH only, with the host keys it may trust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxGitConfig {
    pub target: BoxGitSshTarget,
    /// In order, for `git config --global --add <key> <value>`: the `url.<ssh>.insteadOf <https>` rewrites.
    pub entries: Vec<BoxGitConfigEntry>,
    /// The same entries as gitconfig text (a file for `[include] path = …`, or appended to `~/.gitconfig`).
    pub gitconfig: String,
    /// known_hosts content for the box: the git host's keys from `known_hosts` (and Orquester's pins for github.com), nothing for any
    /// other host. Empty when the host knows none: the box then cannot verify the host, and the host-side agent refuses to bind to it.
    pub known_hosts: String,
}

/// What the box setup writes for a project box whose workspace has `account` (`known_hosts`: the host's known_hosts text for the
/// account's SSH host, as [`BoxGitAuthDeps::known_hosts`] returns it). `None` when the account offers no SSH endpoint. No token or key
/// is involved: only public data.
pub fn box_git_config(account: &BoxGitEndpoint, known_hosts: &str) -> Option<BoxGitConfig> {
    todo!()
}

/// The SSH form of a clone URL of the account's host (`https://github.com/o/r.git` → `git@github.com:o/r.git`; any `user@` in the
/// HTTPS URL is dropped). Any other URL (already SSH, or another host) is returned unchanged.
pub fn box_clone_url(account: &BoxGitEndpoint, url: &str) -> String {
    todo!()
}

// Host keys: known_hosts entries for the git host

/// The git host's keys a session may be bound to, and the revoked ones (`@revoked` wins). SSH public key blobs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustedHostKeys {
    pub trusted: Vec<Bytes>,
    pub revoked: Vec<Bytes>,
}

/// Whether a known_hosts host field names `name` (plain patterns with `!` negation, or one hashed `|1|salt|hash`).
pub fn known_hosts_field_matches(field: &str, name: &str) -> bool {
    todo!()
}

/// The keys of the git host (`host`, `port` as in [`BoxGitSshTarget`]) from a known_hosts text.
pub fn trusted_host_keys(host: &str, port: Option<u16>, known_hosts: &str) -> TrustedHostKeys {
    todo!()
}

// Keys

rt::string_enum! {
    /// The account keys the agent signs with.
    pub enum SshKeyType { SshEd25519 = "ssh-ed25519", SshRsa = "ssh-rsa" }
}

/// An account's key pair.
#[derive(Clone)]
pub struct SshIdentity {
    pub type_: SshKeyType,
    /// The public key blob, as `ssh-add -L` prints it base64-encoded.
    pub blob: Bytes,
    pub comment: String,
    /// The private key.
    pub key: KeyObject,
}
impl fmt::Debug for SshIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshIdentity").field("type_", &self.type_).field("comment", &self.comment).finish_non_exhaustive()
    }
}

/// An OpenSSH public key line, read by [`public_key_blob`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKeyLine {
    pub type_: String,
    pub blob: Bytes,
    pub comment: String,
}

/// The blob of an OpenSSH public key line (`ssh-ed25519 AAAA… comment`). `None` when the blob does not name the line's type.
pub fn public_key_blob(line: &str) -> Option<PublicKeyLine> {
    todo!()
}

/// What [`parse_ssh_private_key`] reads.
#[derive(Clone)]
pub struct ParsedSshPrivateKey {
    pub type_: SshKeyType,
    pub key: KeyObject,
    /// The public key the file carries; `None` for a PEM key.
    pub public_blob: Option<Bytes>,
}

/// Parse an UNENCRYPTED private key file as `ssh-keygen -N ""` writes it: the `openssh-key-v1` container (ed25519 and RSA), or a PEM
/// RSA key from an older `ssh-keygen -m PEM`. Fails on anything else (an encrypted key included: the daemon's keys are generated
/// without a passphrase).
pub fn parse_ssh_private_key(text: &str) -> Result<ParsedSshPrivateKey> {
    todo!()
}

/// The identity of an account: its public key (`public_key`, from the account record) and private key (the file `key_path`). `None`
/// when the account has no usable key or the key file does not match the public key it advertises.
pub async fn load_account_identity(public_key: &str, key_path: &str) -> Option<SshIdentity> {
    todo!()
}

// Signatures by a host key (session-bind)

/// The signature shape of an ECDSA key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SshCurve {
    /// Bytes of each coordinate, and of each half of a signature.
    pub size: usize,
    pub hash: &'static str,
}

/// A public key read by [`public_key_from_blob`].
#[derive(Clone)]
pub struct SshPublicKey {
    pub type_: String,
    pub key: KeyObject,
    /// ECDSA only.
    pub curve: Option<SshCurve>,
}

/// A public key from its SSH blob (ed25519, RSA, ECDSA nistp256/384/521), or `None`.
pub fn public_key_from_blob(blob: &[u8]) -> Option<SshPublicKey> {
    todo!()
}

/// Whether `signature` (an SSH signature blob: algorithm + bytes) is `key_blob`'s over `data`.
pub fn verify_ssh_signature(key_blob: &[u8], data: &[u8], signature: &[u8]) -> bool {
    todo!()
}

// The agent protocol

pub const SSH_AGENT_FAILURE: u8 = 5;
pub const SSH_AGENT_SUCCESS: u8 = 6;
pub const SSH_AGENTC_REQUEST_IDENTITIES: u8 = 11;
pub const SSH_AGENT_IDENTITIES_ANSWER: u8 = 12;
pub const SSH_AGENTC_SIGN_REQUEST: u8 = 13;
pub const SSH_AGENT_SIGN_RESPONSE: u8 = 14;
pub const SSH_AGENTC_EXTENSION: u8 = 27;
pub const SSH_AGENT_RSA_SHA2_256: u32 = 0x02;
pub const SSH_AGENT_RSA_SHA2_512: u32 = 0x04;
/// RFC 4252 §5: the message number a user-authentication request starts with.
pub const SSH_MSG_USERAUTH_REQUEST: u8 = 50;
pub const SESSION_BIND_EXTENSION: &str = "session-bind@openssh.com";

/// What one box's agent may sign: the account key, for the git user, at the git host.
#[derive(Clone, Debug)]
pub struct SshAgentPolicy {
    pub identity: SshIdentity,
    /// The only SSH user a user-authentication request may name.
    pub user: String,
    /// Host keys a connection may be bound to (`session-bind@openssh.com`).
    pub host_keys: TrustedHostKeys,
}

rt::string_enum! {
    /// The method of a [`UserauthRequest`].
    pub enum UserauthMethod { Publickey = "publickey", Hostbound = "publickey-hostbound-v00@openssh.com" }
}

/// The fields of a public-key user-authentication request (the data an SSH client asks its agent to sign).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserauthRequest {
    pub session_id: Bytes,
    pub user: Bytes,
    pub method: UserauthMethod,
    pub algorithm: String,
    pub key_blob: Bytes,
    /// [`UserauthMethod::Hostbound`]: the server host key the client saw.
    pub host_key: Option<Bytes>,
}

/// `data` as an SSH public-key user-authentication request with a signature (RFC 4252 §7: session id, `SSH_MSG_USERAUTH_REQUEST`,
/// user, "ssh-connection", "publickey" or the hostbound method, TRUE, algorithm, key blob [, host key]) and nothing after it; `None`
/// for anything else, an SSHSIG blob (`ssh-keygen -Y sign`) included.
pub fn parse_userauth_request(data: &[u8]) -> Option<UserauthRequest> {
    todo!()
}

/// One signature by `identity` (RSA: the hash the `rsa-sha2-*` flags ask for).
pub fn sign_for_agent(identity: &SshIdentity, data: &[u8], flags: u32) -> Result<Vec<u8>> {
    todo!()
}

/// What a connection is bound to.
struct SshAgentBinding {
    host_key: Bytes,
    session_id: Bytes,
}

/// The agent state of ONE box-side agent connection (OpenSSH binds per connection: an `ssh` process opens its own).
pub struct SshAgentSession {
    policy: Option<SshAgentPolicy>,
    binding: RefCell<Option<SshAgentBinding>>,
    /// A refused bind: this connection signs nothing any more.
    poisoned: Cell<bool>,
}
impl SshAgentSession {
    /// `policy` `None` = no identity (a temporary box, or no usable key).
    pub fn new(policy: Option<SshAgentPolicy>) -> Self {
        Self { policy, binding: RefCell::new(None), poisoned: Cell::new(false) }
    }
    /// The reply to one request (`message` = type byte + body), framed with its length.
    pub fn reply(&self, message: &[u8]) -> Vec<u8> {
        todo!()
    }
}

/// Asked at most once per stream.
pub type ResolveSshAgentPolicy = Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<Option<SshAgentPolicy>>>>;

/// Serve the agent protocol on one stream (one box-side agent connection). The policy is resolved once, on the first request (its
/// failure goes to `on_error` and leaves an agent without an identity); requests are answered in order. An oversized frame ends the
/// stream.
pub fn serve_ssh_agent(stream: impl Into<Duplex>, resolve_policy: ResolveSshAgentPolicy, on_error: Option<Rc<dyn Fn(&Error)>>) {
    todo!()
}

/// The agent policy of a box: its workspace account's key, git user and git host keys; `None` when it has none.
pub async fn box_agent_policy(context: &BoxRequestContext, deps: &BoxGitAuthDeps) -> Result<Option<SshAgentPolicy>> {
    todo!()
}

// Registration

/// Register the `git.credential` handler and the `ssh-agent` channel on the hub.
pub fn register_box_git_auth(hub: &dyn BoxHub, deps: BoxGitAuthDeps) {
    todo!()
}
