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
use orq_api_5::api_pkg::BoxChannelKind;
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRequestContext};
use orq_config_3::config_pkg::{Account, GitProviderId, parse_accounts_config, parse_workspaces_config};
use orq_providers_1::providers::provider_for;
use orq_providers_1::providers::types::{AccountUrlContext, UrlContext};
use rt::crypto::{self, DsaEncoding, KeyObject};
use rt::json::{Map, Value};
use rt::stream::{Bytes, Duplex};
use rt::{Error, LocalBoxFuture, Promise, Result, base64, buffer, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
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

async fn bound_account_id(workspaces_meta_file: &str, workspace: &str) -> Result<Option<String>> {
    let meta = parse_workspaces_config(&rt::json::parse(&rt::fs::read_file_to_string(workspaces_meta_file).await?)?)?;
    Ok(meta.workspaces.into_iter().find(|entry| entry.name == workspace).and_then(|entry| entry.git_account_id))
}

async fn stored_account(accounts_file: &str, account_id: &str) -> Result<Option<Account>> {
    let accounts = parse_accounts_config(&rt::json::parse(&rt::fs::read_file_to_string(accounts_file).await?)?)?;
    Ok(accounts.accounts.into_iter().find(|account| account.id == account_id))
}

/// [`WorkspaceAccount`] over the daemon's own stores, read at every call (both are small, and an account rebound or re-keyed in
/// Settings applies at once). `None` when a store cannot be read. `A`: `Account`, [`BoxGitAccount`] or `BoxGhAccount`.
pub fn workspace_account_from_files<A: From<Account> + 'static>(files: WorkspaceAccountFiles) -> WorkspaceAccount<A> {
    let files = Rc::new(files);
    Rc::new(move |workspace| {
        let (files, workspace) = (files.clone(), workspace.to_owned());
        Box::pin(async move {
            let Ok(account_id) = bound_account_id(&files.workspaces_meta_file, &workspace).await else { return Ok(None) };
            let Some(account_id) = account_id.filter(|id| !id.is_empty()) else { return Ok(None) };
            Ok(stored_account(&files.accounts_file, &account_id).await.ok().flatten().map(A::from))
        })
    })
}

/// The account a box may authenticate as: its project's workspace account; none for a temporary box.
pub async fn account_for_box<A>(context: &BoxRequestContext, workspace_account: &WorkspaceAccount<A>) -> Result<Option<A>> {
    let Some(Some(project)) = &context.record.project else { return Ok(None) };
    if context.record.purpose != "project" || project.workspace.is_empty() {
        return Ok(None);
    }
    workspace_account(&project.workspace).await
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
    let ctx = AccountUrlContext {
        url: UrlContext { base_url: account.base_url.clone(), ssh_host: account.ssh_host.clone() },
        login: account.login.clone(),
        email: account.email.clone(),
    };
    let provider = provider_for(account.provider.as_str()).ok()?;
    let probe = provider.ssh_probe(&ctx)?;
    let (user, host) = probe.target.rsplit_once('@')?;
    let host = host.to_lowercase();
    if user.is_empty() || !rt::re!(r"^[A-Za-z0-9._-]+$").test(user) || !rt::re!(r"^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$").test(&host) {
        return None;
    }
    let port = match probe.port {
        None | Some(22) => None,
        Some(port) => Some(u16::try_from(port).ok().filter(|port| *port > 0)?),
    };
    let authority = match port {
        None => host.clone(),
        Some(port) => format!("{host}:{port}"),
    };
    let user = user.to_owned();
    if account.provider == GitProviderId::BitbucketServer {
        // `{base}/scm/KEY/slug.git` ⇄ `ssh://git@{sshHost}/KEY/slug.git` (personal `~user` repos too).
        let base = account.base_url.as_deref().filter(|base| !base.is_empty())?.trim_end_matches('/');
        let ssh_base = format!("ssh://{user}@{authority}/");
        return Some(BoxGitSshTarget { user, host, port, https_prefixes: vec![format!("{base}/scm/")], ssh_base });
    }
    // GitHub and Bitbucket Cloud: `https://<web host>/owner/repo.git` ⇄ `git@<ssh host>:owner/repo.git`.
    let web_host = provider.credential_spec(&ctx).ok()?.host.to_lowercase();
    let ssh_base = if port.is_none() { format!("{user}@{host}:") } else { format!("ssh://{user}@{authority}/") };
    Some(BoxGitSshTarget { user, host, port, https_prefixes: vec![format!("https://{web_host}/")], ssh_base })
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

/// A git config value or subsection name, quoted as git's config parser reads it.
fn git_config_quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// What the box setup writes for a project box whose workspace has `account` (`known_hosts`: the host's known_hosts text for the
/// account's SSH host, as [`BoxGitAuthDeps::known_hosts`] returns it). `None` when the account offers no SSH endpoint. No token or key
/// is involved: only public data.
pub fn box_git_config(account: &BoxGitEndpoint, known_hosts: &str) -> Option<BoxGitConfig> {
    let target = box_git_ssh_target(account)?;
    let entries = target
        .https_prefixes
        .iter()
        .map(|prefix| BoxGitConfigEntry { key: format!("url.{}.insteadOf", target.ssh_base), value: prefix.clone() })
        .collect();
    let rewrites: String = target.https_prefixes.iter().map(|prefix| format!("\tinsteadOf = {}\n", git_config_quote(prefix))).collect();
    let gitconfig = format!("[url {}]\n{rewrites}", git_config_quote(&target.ssh_base));
    let known_hosts = known_hosts_text(&target, known_hosts);
    Some(BoxGitConfig { target, entries, gitconfig, known_hosts })
}

/// The SSH form of a clone URL of the account's host (`https://github.com/o/r.git` → `git@github.com:o/r.git`; any `user@` in the
/// HTTPS URL is dropped). Any other URL (already SSH, or another host) is returned unchanged.
pub fn box_clone_url(account: &BoxGitEndpoint, url: &str) -> String {
    let Some(target) = box_git_ssh_target(account) else { return url.to_owned() };
    let plain = rt::re!(r"^(https?:\/\/)[^@/?#]*@", "i").replace(str16::trim(url), "$1");
    for prefix in &target.https_prefixes {
        if plain.to_lowercase().starts_with(&prefix.to_lowercase()) {
            return format!("{}{}", target.ssh_base, str16::slice_from(&plain, str16::len(prefix) as i64));
        }
    }
    url.to_owned()
}

// Host keys: known_hosts entries for the git host

/// GitHub's published SSH host keys (docs.github.com "GitHub's SSH key fingerprints", checked against `ssh-keyscan github.com` on
/// 2026-10-20), so a daemon user that never connected to github.com still verifies it.
const GITHUB_HOST_KEYS: [(&str, &str); 3] = [
    (
        "ssh-ed25519",
        "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl",
    ),
    (
        "ecdsa-sha2-nistp256",
        "AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBEmKSENjQEezOmxkZMy7opKgwFB9nkt5YRrYMjNuG5N87uRgg6CLrbo5wAdT/y6v0mKV0U2w0WZ2YB/++Tpockg=",
    ),
    (
        "ssh-rsa",
        "AAAAB3NzaC1yc2EAAAADAQABAAABgQCj7ndNxQowgcQnjshcLrqPEiiphnt+VTTvDP6mHBL9j1aNUkY4Ue1gvwnGLVlOhGeYrnZaMgRK6+PKCUXaDbC7qtbW8gIkhL7aGCsOr/C56SJMy/BCZfxd1nWzAOxSDPgVsmerOBYfNqltV9/hWCqBywINIR+5dIg6JTJ72pcEpEjcYgXkE2YEFXV1JHnsKgbLWNlhScqb2UmyRkQyytRLtL+38TGxkxCflmO+5Z8CSSNY7GidjMIZ7Q4zMjA2n1nGrlTDkzwDCsw+wqFPGQA179cnfGWOWRVruj16z6XyvxvjJwbz0wQZ75XK5tKSb7FNyeIEs4TT4jk+S4dhPeAUC5y+bDYirYgM4GC7uEnztnZyaVWQ7B381AK4Qdrwt51ZqExKbQpTUNn+EjqoTwvqNj4kqx5QUCI0ThS/YkOxJCXmPUWZbhjpCg56i+2aB6CmK2JGhn57K5mj0MNdBXA4/WnwH6XoPWJzK5Nyu2zB3nAZp+S5hpQs+p1vN1/wsjk=",
    ),
];

/// One host key of the git host.
struct HostKeyEntry {
    revoked: bool,
    type_: String,
    blob: Bytes,
}

/// The git host's keys a session may be bound to, and the revoked ones (`@revoked` wins). SSH public key blobs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustedHostKeys {
    pub trusted: Vec<Bytes>,
    pub revoked: Vec<Bytes>,
}

/// `host` or `[host]:port`, as known_hosts names a host.
fn known_hosts_name(host: &str, port: Option<u16>) -> String {
    match port {
        None => host.to_owned(),
        Some(port) => format!("[{host}]:{port}"),
    }
}

/// A shell-style pattern (`*`, `?`) against a name, as OpenSSH's `match_pattern`.
fn glob_match(pattern: &str, name: &str) -> bool {
    let source = rt::re!(r"[.+^${}()|[\]\\]", "g").replace(pattern, r"\$&").replace('*', ".*").replace('?', ".");
    rt::Regex::new(&format!("^{source}$"), "").is_ok_and(|pattern| pattern.test(name))
}

/// Whether a known_hosts host field names `name` (plain patterns with `!` negation, or one hashed `|1|salt|hash`).
pub fn known_hosts_field_matches(field: &str, name: &str) -> bool {
    if field.starts_with("|1|") {
        let mut parts = field.split('|').skip(2);
        let (Some(salt), Some(hash)) = (parts.next(), parts.next()) else { return false };
        if salt.is_empty() || hash.is_empty() {
            return false;
        }
        return crypto::hmac_sha1(base64::decode(salt)).update(name).digest() == base64::decode(hash);
    }
    let mut matched = false;
    for pattern in field.to_lowercase().split(',') {
        if let Some(negated) = pattern.strip_prefix('!') {
            if glob_match(negated, name) {
                return false;
            }
        } else if glob_match(pattern, name) {
            matched = true;
        }
    }
    matched
}

/// The known_hosts entries for the target (and the github.com pins), in order, deduplicated.
fn host_key_entries(host: &str, port: Option<u16>, known_hosts: &str) -> Vec<HostKeyEntry> {
    let name = known_hosts_name(host, port);
    let mut out: Vec<HostKeyEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut add = |revoked: bool, type_: &str, data: &str| {
        let Some(parsed) = public_key_blob(&format!("{type_} {data}")) else { return };
        if seen.insert(format!("{}{type_} {data}", if revoked { "@revoked " } else { "" })) {
            out.push(HostKeyEntry { revoked, type_: type_.to_owned(), blob: parsed.blob });
        }
    };
    for raw in rt::re!(r"\r?\n").split(known_hosts) {
        let line = str16::trim(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = &rt::re!(r"\s+").split(line)[..];
        let mut revoked = false;
        if fields[0].starts_with('@') {
            // A host CA vouches for keys no line lists: not something this agent can check.
            if fields[0] != "@revoked" {
                continue;
            }
            fields = &fields[1..];
            revoked = true;
        }
        let [hosts, type_, data, ..] = fields else { continue };
        if known_hosts_field_matches(hosts, &name) {
            add(revoked, type_, data);
        }
    }
    if host == "github.com" && port.is_none() {
        for (type_, data) in GITHUB_HOST_KEYS {
            add(false, type_, data);
        }
    }
    out
}

/// known_hosts text for the box: the git host's entries only, under its known_hosts name.
fn known_hosts_text(target: &BoxGitSshTarget, known_hosts: &str) -> String {
    let name = known_hosts_name(&target.host, target.port);
    host_key_entries(&target.host, target.port, known_hosts)
        .iter()
        .map(|entry| format!("{}{name} {} {}\n", if entry.revoked { "@revoked " } else { "" }, entry.type_, base64::encode(&entry.blob)))
        .collect()
}

/// The keys of the git host (`host`, `port` as in [`BoxGitSshTarget`]) from a known_hosts text.
pub fn trusted_host_keys(host: &str, port: Option<u16>, known_hosts: &str) -> TrustedHostKeys {
    let entries = host_key_entries(host, port, known_hosts);
    let revoked: Vec<Bytes> = entries.iter().filter(|entry| entry.revoked).map(|entry| entry.blob.clone()).collect();
    let trusted = entries.into_iter().filter(|entry| !entry.revoked && !revoked.contains(&entry.blob)).map(|entry| entry.blob).collect();
    TrustedHostKeys { trusted, revoked }
}

// SSH wire encoding

struct SshReader<'a>(&'a [u8]);
impl<'a> SshReader<'a> {
    fn remaining(&self) -> usize {
        self.0.len()
    }
    fn uint32(&mut self) -> Result<u32> {
        let (value, rest) = self.0.split_first_chunk().ok_or_else(|| Error::new("truncated uint32"))?;
        self.0 = rest;
        Ok(u32::from_be_bytes(*value))
    }
    fn bytes(&mut self, length: usize) -> Result<&'a [u8]> {
        let (value, rest) = self.0.split_at_checked(length).ok_or_else(|| Error::new("truncated field"))?;
        self.0 = rest;
        Ok(value)
    }
    fn string(&mut self) -> Result<&'a [u8]> {
        let length = self.uint32()?;
        self.bytes(length as usize)
    }
}

fn ssh_uint32(value: usize) -> [u8; 4] {
    (value as u32).to_be_bytes()
}

fn ssh_string(value: impl AsRef<[u8]>) -> Vec<u8> {
    let bytes = value.as_ref();
    [&ssh_uint32(bytes.len()), bytes].concat()
}

/// An mpint's magnitude without the sign-padding zero bytes.
fn magnitude(mpint: &[u8]) -> &[u8] {
    let start = mpint.iter().position(|byte| *byte != 0).unwrap_or(mpint.len().saturating_sub(1));
    &mpint[start..]
}

/// [`magnitude`], base64url (JWK).
fn mpint_to_base64_url(mpint: &[u8]) -> String {
    base64::encode_url(magnitude(mpint))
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
    let fields = rt::re!(r"\s+").split(str16::trim(line));
    let [type_, data, comment @ ..] = &fields[..] else { return None };
    if type_.is_empty() || data.is_empty() {
        return None;
    }
    let blob = base64::decode(data);
    if buffer::to_utf8(SshReader(&blob).string().ok()?) != *type_ {
        return None;
    }
    Some(PublicKeyLine { type_: type_.to_string(), blob: blob.into(), comment: comment.join(" ") })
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
    let Some(found) = rt::re!(r"-----BEGIN OPENSSH PRIVATE KEY-----([\s\S]*?)-----END OPENSSH PRIVATE KEY-----").exec(text) else {
        // PEM (PKCS#1 / PKCS#8), read directly.
        let key = crypto::create_private_key(text)?;
        let type_ = match key.asymmetric_key_type() {
            "rsa" => SshKeyType::SshRsa,
            "ed25519" => SshKeyType::SshEd25519,
            other => return Err(Error::new(format!("Unsupported private key type: {other}"))),
        };
        return Ok(ParsedSshPrivateKey { type_, key, public_blob: None });
    };
    let data = base64::decode(rt::re!(r"\s+", "g").replace(found.str(1), ""));
    let Some(container) = data.strip_prefix(b"openssh-key-v1\0") else { return Err(Error::new("Not an openssh-key-v1 file")) };
    let mut reader = SshReader(container);
    let cipher = reader.string()?;
    let kdf = reader.string()?;
    reader.string()?; // kdf options
    if cipher != b"none" || kdf != b"none" {
        return Err(Error::new("Encrypted private keys are not supported"));
    }
    let count = reader.uint32()?;
    if count != 1 {
        return Err(Error::new(format!("Expected one key, found {count}")));
    }
    let public_blob = Some(Bytes::copy_from_slice(reader.string()?));
    let mut section = SshReader(reader.string()?);
    if section.uint32()? != section.uint32()? {
        return Err(Error::new("Private key check bytes do not match"));
    }
    let type_ = buffer::to_utf8(section.string()?);
    match SshKeyType::from_name(&type_) {
        Some(SshKeyType::SshEd25519) => {
            let public = section.string()?;
            let private = section.string()?;
            if public.len() != 32 || private.len() != 64 {
                return Err(Error::new("Malformed ed25519 key"));
            }
            let jwk = json!({ "kty": "OKP", "crv": "Ed25519", "d": base64::encode_url(&private[..32]), "x": base64::encode_url(public) });
            Ok(ParsedSshPrivateKey { type_: SshKeyType::SshEd25519, key: crypto::create_private_key_jwk(&jwk)?, public_blob })
        }
        Some(SshKeyType::SshRsa) => {
            let mut jwk = Map::new();
            jwk.insert("kty".into(), "RSA".into());
            // `iqmp` is read past: like `dp` and `dq` (which TS works out here), `rt::crypto` derives it from the primes.
            for name in ["n", "e", "d", "qi", "p", "q"] {
                jwk.insert(name.into(), mpint_to_base64_url(section.string()?).into());
            }
            Ok(ParsedSshPrivateKey { type_: SshKeyType::SshRsa, key: crypto::create_private_key_jwk(&Value::Object(jwk))?, public_blob })
        }
        None => Err(Error::new(format!("Unsupported private key type: {type_}"))),
    }
}

/// The identity of an account: its public key (`public_key`, from the account record) and private key (the file `key_path`). `None`
/// when the account has no usable key or the key file does not match the public key it advertises.
pub async fn load_account_identity(public_key: &str, key_path: &str) -> Option<SshIdentity> {
    let advertised = public_key_blob(public_key)?;
    let type_ = SshKeyType::from_name(&advertised.type_)?;
    let parsed = parse_ssh_private_key(&rt::fs::read_file_to_string(key_path).await.ok()?).ok()?;
    if parsed.type_ != type_ || parsed.public_blob.is_some_and(|blob| blob != advertised.blob) {
        return None;
    }
    Some(SshIdentity { type_, blob: advertised.blob, comment: advertised.comment, key: parsed.key })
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

/// The JWK name and signature shape of an SSH ECDSA curve.
fn ecdsa_curve(name: &str) -> Option<(&'static str, SshCurve)> {
    Some(match name {
        "nistp256" => ("P-256", SshCurve { size: 32, hash: "sha256" }),
        "nistp384" => ("P-384", SshCurve { size: 48, hash: "sha384" }),
        "nistp521" => ("P-521", SshCurve { size: 66, hash: "sha512" }),
        _ => return None,
    })
}

/// An mpint magnitude left-padded (or trimmed of sign bytes) to `size` bytes.
fn fixed_width(mpint: &[u8], size: usize) -> Option<Vec<u8>> {
    let magnitude = magnitude(mpint);
    Some([&vec![0; size.checked_sub(magnitude.len())?], magnitude].concat())
}

/// A public key from its SSH blob (ed25519, RSA, ECDSA nistp256/384/521), or `None`.
pub fn public_key_from_blob(blob: &[u8]) -> Option<SshPublicKey> {
    let mut reader = SshReader(blob);
    let type_ = buffer::to_utf8(reader.string().ok()?);
    if type_ == "ssh-ed25519" {
        let x = reader.string().ok()?;
        if x.len() != 32 || reader.remaining() != 0 {
            return None;
        }
        let key = crypto::create_public_key_jwk(&json!({ "kty": "OKP", "crv": "Ed25519", "x": base64::encode_url(x) })).ok()?;
        return Some(SshPublicKey { type_, key, curve: None });
    }
    if type_ == "ssh-rsa" {
        let e = reader.string().ok()?;
        let n = reader.string().ok()?;
        if reader.remaining() != 0 {
            return None;
        }
        let key = crypto::create_public_key_jwk(&json!({ "kty": "RSA", "n": mpint_to_base64_url(n), "e": mpint_to_base64_url(e) })).ok()?;
        return Some(SshPublicKey { type_, key, curve: None });
    }
    let name = type_.strip_prefix("ecdsa-sha2-")?;
    let (crv, curve) = ecdsa_curve(name)?;
    if reader.string().ok()? != name.as_bytes() {
        return None;
    }
    let point = reader.string().ok()?;
    if reader.remaining() != 0 || point.len() != 1 + 2 * curve.size || point[0] != 0x04 {
        return None;
    }
    let (x, y) = point[1..].split_at(curve.size);
    let jwk = json!({ "kty": "EC", "crv": crv, "x": base64::encode_url(x), "y": base64::encode_url(y) });
    let key = crypto::create_public_key_jwk(&jwk).ok()?;
    Some(SshPublicKey { type_, key, curve: Some(curve) })
}

/// Whether `signature` (an SSH signature blob: algorithm + bytes) is `key_blob`'s over `data`.
pub fn verify_ssh_signature(key_blob: &[u8], data: &[u8], signature: &[u8]) -> bool {
    let Some(key) = public_key_from_blob(key_blob) else { return false };
    // A malformed signature fails the check.
    let verified = || -> Result<bool> {
        let mut reader = SshReader(signature);
        let algorithm = buffer::to_utf8(reader.string()?);
        let bytes = reader.string()?;
        if reader.remaining() != 0 {
            return Ok(false);
        }
        if key.type_ == "ssh-ed25519" {
            return Ok(algorithm == "ssh-ed25519" && crypto::verify(None, data, &key.key, bytes)?);
        }
        if key.type_ == "ssh-rsa" {
            let hash = match algorithm.as_str() {
                "rsa-sha2-512" => "sha512",
                "rsa-sha2-256" => "sha256",
                "ssh-rsa" => "sha1",
                _ => return Ok(false),
            };
            return crypto::verify(Some(hash), data, &key.key, bytes);
        }
        let Some(curve) = key.curve.filter(|_| algorithm == key.type_) else { return Ok(false) };
        let mut parts = SshReader(bytes);
        let r = fixed_width(parts.string()?, curve.size);
        let s = fixed_width(parts.string()?, curve.size);
        let (Some(r), Some(s), 0) = (r, s, parts.remaining()) else { return Ok(false) };
        crypto::verify_with(Some(curve.hash), data, &key.key, &[r, s].concat(), DsaEncoding::IeeeP1363)
    };
    verified().unwrap_or(false)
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

/// OpenSSH's own ceiling for one agent message.
const MAX_AGENT_MESSAGE: usize = 256 * 1024;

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
    let mut reader = SshReader(data);
    let session_id = reader.string().ok()?;
    if session_id.is_empty() || reader.bytes(1).ok()? != [SSH_MSG_USERAUTH_REQUEST] {
        return None;
    }
    let user = reader.string().ok()?;
    if reader.string().ok()? != b"ssh-connection" {
        return None;
    }
    let method = UserauthMethod::from_name(&buffer::to_latin1(reader.string().ok()?))?;
    if reader.bytes(1).ok()? != [1] {
        return None;
    }
    let algorithm = buffer::to_latin1(reader.string().ok()?);
    let key_blob = reader.string().ok()?;
    let host_key = if method == UserauthMethod::Hostbound { Some(reader.string().ok()?) } else { None };
    if reader.remaining() != 0 {
        return None;
    }
    Some(UserauthRequest {
        session_id: Bytes::copy_from_slice(session_id),
        user: Bytes::copy_from_slice(user),
        method,
        algorithm,
        key_blob: Bytes::copy_from_slice(key_blob),
        host_key: host_key.map(Bytes::copy_from_slice),
    })
}

/// The signature algorithm this key and a request's flags produce, and its hash.
fn signature_algorithm(identity: &SshIdentity, flags: u32) -> (&'static str, Option<&'static str>) {
    match identity.type_ {
        SshKeyType::SshEd25519 => ("ssh-ed25519", None),
        SshKeyType::SshRsa if flags & SSH_AGENT_RSA_SHA2_512 != 0 => ("rsa-sha2-512", Some("sha512")),
        SshKeyType::SshRsa if flags & SSH_AGENT_RSA_SHA2_256 != 0 => ("rsa-sha2-256", Some("sha256")),
        SshKeyType::SshRsa => ("ssh-rsa", Some("sha1")),
    }
}

fn frame(type_: u8, body: &[u8]) -> Vec<u8> {
    [&ssh_uint32(body.len() + 1), &[type_][..], body].concat()
}

/// One signature by `identity` (RSA: the hash the `rsa-sha2-*` flags ask for).
pub fn sign_for_agent(identity: &SshIdentity, data: &[u8], flags: u32) -> Result<Vec<u8>> {
    let (algorithm, hash) = signature_algorithm(identity, flags);
    Ok([ssh_string(algorithm), ssh_string(crypto::sign(hash, data, &identity.key)?)].concat())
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
        let reply = match message.split_first() {
            Some((&SSH_AGENTC_REQUEST_IDENTITIES, _)) => Ok(self.identities()),
            Some((&SSH_AGENTC_SIGN_REQUEST, body)) => self.sign(body),
            Some((&SSH_AGENTC_EXTENSION, body)) => self.extension(body),
            _ => Ok(None),
        };
        // An `Err` is a malformed request.
        reply.ok().flatten().unwrap_or_else(|| frame(SSH_AGENT_FAILURE, &[]))
    }
    fn identities(&self) -> Option<Vec<u8>> {
        let mut body = ssh_uint32(usize::from(self.policy.is_some())).to_vec();
        if let Some(policy) = &self.policy {
            body.extend(ssh_string(&policy.identity.blob));
            body.extend(ssh_string(&policy.identity.comment));
        }
        Some(frame(SSH_AGENT_IDENTITIES_ANSWER, &body))
    }
    /// `None`: refused.
    fn sign(&self, body: &[u8]) -> Result<Option<Vec<u8>>> {
        let Some(policy) = self.policy.as_ref().filter(|_| !self.poisoned.get()) else { return Ok(None) };
        let mut reader = SshReader(body);
        let blob = reader.string()?;
        let data = reader.string()?;
        let flags = if reader.remaining() >= 4 { reader.uint32()? } else { 0 };
        if blob != policy.identity.blob {
            return Ok(None);
        }
        let Some(request) = parse_userauth_request(data) else { return Ok(None) };
        if request.user != policy.user.as_bytes()
            || request.key_blob != policy.identity.blob
            || request.algorithm != signature_algorithm(&policy.identity, flags).0
        {
            return Ok(None);
        }
        let allowed = match &*self.binding.borrow() {
            Some(binding) => request.session_id == binding.session_id && request.host_key.is_none_or(|key| key == binding.host_key),
            // A host-bound request names a host key: only one this connection was bound to.
            None => request.host_key.is_none(),
        };
        if !allowed {
            return Ok(None);
        }
        Ok(Some(frame(SSH_AGENT_SIGN_RESPONSE, &ssh_string(sign_for_agent(&policy.identity, data, flags)?))))
    }
    /// `None`: refused.
    fn extension(&self, body: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut reader = SshReader(body);
        if reader.string()? != SESSION_BIND_EXTENSION.as_bytes() {
            return Ok(None);
        }
        let host_key = Bytes::copy_from_slice(reader.string()?);
        let session_id = Bytes::copy_from_slice(reader.string()?);
        let signature = reader.string()?;
        // This agent never travels further: a forwarded hop is refused.
        let forwarding = reader.bytes(1)? != [0];
        let bound = reader.remaining() == 0
            && !self.poisoned.get()
            && self.binding.borrow().is_none()
            && !forwarding
            && !session_id.is_empty()
            && self.policy.as_ref().is_some_and(|SshAgentPolicy { host_keys, .. }| {
                !host_keys.revoked.contains(&host_key) && host_keys.trusted.contains(&host_key)
            })
            && verify_ssh_signature(&host_key, &session_id, signature);
        if !bound {
            self.poisoned.set(true);
            return Ok(None);
        }
        *self.binding.borrow_mut() = Some(SshAgentBinding { host_key, session_id });
        Ok(Some(frame(SSH_AGENT_SUCCESS, &[])))
    }
}

/// Asked at most once per stream.
pub type ResolveSshAgentPolicy = Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<Option<SshAgentPolicy>>>>;

/// Serve the agent protocol on one stream (one box-side agent connection). The policy is resolved once, on the first request (its
/// failure goes to `on_error` and leaves an agent without an identity); requests are answered in order. An oversized frame ends the
/// stream.
pub fn serve_ssh_agent(stream: impl Into<Duplex>, resolve_policy: ResolveSshAgentPolicy, on_error: Option<Rc<dyn Fn(&Error)>>) {
    let stream: Duplex = stream.into();
    let resolve_policy = Cell::new(Some(resolve_policy));
    let session = move || -> Option<Promise<Rc<SshAgentSession>>> {
        let policy = resolve_policy.take()?();
        let on_error = on_error.clone();
        Some(rt::spawn(async move {
            let policy = policy.await.unwrap_or_else(|error| {
                if let Some(on_error) = &on_error {
                    on_error(&error);
                }
                None
            });
            Rc::new(SshAgentSession::new(policy))
        }))
    };
    let session: Rc<dyn Fn() -> Promise<Rc<SshAgentSession>>> = {
        let resolved: RefCell<Option<Promise<Rc<SshAgentSession>>>> = RefCell::new(None);
        Rc::new(move || {
            if let Some(started) = session() {
                *resolved.borrow_mut() = Some(started);
            }
            resolved.borrow().clone().unwrap_or_else(|| Promise::resolved(Rc::new(SshAgentSession::new(None))))
        })
    };
    let pending: RefCell<Vec<u8>> = RefCell::default();
    let queue = RefCell::new(Promise::resolved(()));
    let weak = stream.downgrade();
    stream.on_data(move |chunk| {
        let Some(stream) = weak.upgrade() else { return };
        pending.borrow_mut().extend_from_slice(chunk);
        loop {
            let message = {
                let mut pending = pending.borrow_mut();
                let Some(length) = pending.first_chunk().map(|length| u32::from_be_bytes(*length) as usize) else { break };
                if length == 0 || length > MAX_AGENT_MESSAGE {
                    None
                } else if pending.len() < 4 + length {
                    break;
                } else {
                    Some(pending.drain(..4 + length).skip(4).collect::<Vec<u8>>())
                }
            };
            let Some(message) = message else {
                stream.destroy();
                return;
            };
            let (previous, session, stream) = (queue.borrow().clone(), session.clone(), stream.clone());
            let answered = rt::spawn(async move {
                previous.await;
                let reply = session().await.reply(&message);
                if !stream.destroyed() && stream.writable() {
                    stream.write(reply);
                }
            });
            *queue.borrow_mut() = answered;
        }
    });
    // The box side went away: nothing to answer.
    stream.on_error(|_| {});
}

/// The agent policy of a box: its workspace account's key, git user and git host keys; `None` when it has none.
pub async fn box_agent_policy(context: &BoxRequestContext, deps: &BoxGitAuthDeps) -> Result<Option<SshAgentPolicy>> {
    let Some(account) = account_for_box(context, &deps.workspace_account).await? else { return Ok(None) };
    let Some(target) = box_git_ssh_target(&account.endpoint()) else { return Ok(None) };
    let Some(identity) = load_account_identity(&account.public_key, &account.key_path).await else { return Ok(None) };
    let known_hosts = (deps.known_hosts)(&target.host, target.port).await?;
    Ok(Some(SshAgentPolicy { identity, user: target.user, host_keys: trusted_host_keys(&target.host, target.port, &known_hosts) }))
}

// Registration

/// Register the `git.credential` handler and the `ssh-agent` channel on the hub.
pub fn register_box_git_auth(hub: &dyn BoxHub, deps: BoxGitAuthDeps) {
    // A box never gets a git hosting token: every helper operation answers nothing (git then fails an HTTPS auth without prompting).
    // Box git uses SSH through the agent below.
    hub.handle_raw("git.credential", Rc::new(|_, _, _| Box::pin(async { Ok(json!({ "output": "" })) })));

    hub.handle_channel(
        BoxChannelKind::SshAgent,
        Rc::new(move |context, _spec, stream| {
            let (logger, box_id) = (deps.logger.clone(), context.box_id.clone());
            let deps = deps.clone();
            serve_ssh_agent(
                stream,
                Box::new(move || Box::pin(async move { box_agent_policy(&context, &deps).await })),
                Some(Rc::new(move |error| {
                    if let Some(warn) = &logger {
                        let mut meta = Map::new();
                        meta.insert("boxId".into(), box_id.as_str().into());
                        meta.insert("error".into(), error.name().into());
                        warn("box ssh-agent key load failed", &meta);
                    }
                })),
            );
            Ok(())
        }),
    );
}

#[cfg(test)]
#[path = "git_auth_test.rs"]
mod git_auth_test;
