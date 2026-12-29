//! Port of apps/daemon/src/providers/types.ts
//!
//! The provider seam: everything forge-specific (REST shapes, clone-URL forms, SSH endpoints, credential-store hosts) lives
//! behind [`GitProvider`], so the accounts service keeps only the provider-agnostic lifecycle (keygen, `includeIf` binding,
//! credential files).
//!
//! Implementations are stateless singletons: the account's secrets and instance coordinates are passed in per call via
//! [`ProviderCreds`]/[`UrlContext`].
use async_trait::async_trait;
use orq_api_5::api_pkg::{OwnerSummary, RepoSummary, RepoVisibility};
use orq_root_5::account_error::AccountError;
use rt::{ErrorClass, str16};
use rt::json::{Map, Value};
use rt::uri::encode_uri_component;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::ops::Deref;
use std::rc::Rc;

/// Per-call credentials + instance coordinates read from the stored account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderCreds {
    /// Provider token (GitHub PAT, Atlassian API token, DC HTTP access token).
    pub token: String,
    /// BB Cloud only: Atlassian account email (REST Basic auth username).
    pub email: Option<String>,
    /// bitbucket-server only: instance base URL including any context path.
    pub base_url: Option<String>,
    /// bitbucket-server only: the DC username, when the API needs it.
    pub username: Option<String>,
    /// bitbucket-server only: absolute path to a PEM CA bundle.
    pub ca_cert_path: Option<String>,
}

/// Who the token authenticates as, normalized across providers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderIdentity {
    /// Provider login (GitHub login, Bitbucket nickname, DC username).
    pub login: String,
    /// Secondary id some APIs need: BB Cloud account UUID (braces included), DC user slug.
    pub login_ref: Option<String>,
    /// `git config user.name`.
    pub name: String,
    /// `git config user.email`.
    pub email: String,
}

/// Result of an SSH-key upload: the remote id, or a URL to paste it manually.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyUpload {
    pub key_id: Option<String>,
    pub manual_url: Option<String>,
}

/// The answer of [`GitProvider::find_ssh_key`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoundSshKey {
    pub key_id: String,
}

/// A repo reference parsed out of a user-entered URL/shorthand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedRepo {
    pub owner: String,
    pub repo: String,
}

/// Clone transports for a repo. `ssh` is absent on HTTPS-only instances; `https` is absent on DC instances where the admin
/// disabled HTTP(S) SCM hosting. At least one is always present (providers throw when a repo exposes neither).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloneUrls {
    pub ssh: Option<String>,
    pub https: Option<String>,
}

/// Host + username for one git-credential-store entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CredentialSpec {
    /// Host, including a non-standard port ("bb.corp.com:8443").
    pub host: String,
    pub username: String,
}

/// How an `ssh -T` greeting reads ([`SshProbe::parse`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshProbeResult {
    pub ok: bool,
    pub login: Option<String>,
    pub message: Option<String>,
}

/// An `ssh -T` probe: where to connect and how to read the greeting.
#[derive(Clone)]
pub struct SshProbe {
    /// SSH target, e.g. "git@github.com".
    pub target: String,
    /// Non-default SSH port, when the provider uses one (DC: 7999).
    pub port: Option<i64>,
    pub parse: Rc<dyn Fn(&str) -> SshProbeResult>,
}

/// The line of a failed `ssh`'s output that says why: its last one, for its warnings and their banner (a changed host key's) come first.
pub fn ssh_failure_line(text: &str) -> String {
    let line = text.split('\n').map(str16::trim).rfind(|line| !line.is_empty() && !line.starts_with('@'));
    str16::slice(line.unwrap_or_default(), 0, 200).into_owned()
}

/// Options for creating a repo; `owner` is an id from [`GitProvider::list_owners`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreateRepoOpts {
    pub owner: String,
    pub name: String,
    pub visibility: RepoVisibility,
    pub description: Option<String>,
}

/// Instance coordinates needed to build URLs for a given account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UrlContext {
    pub base_url: Option<String>,
    pub ssh_host: Option<String>,
}

/// `UrlContext & { login: string; email?: string }`: an account's coordinates, for [`GitProvider::ssh_probe`] and
/// [`GitProvider::credential_spec`]; `&ctx.url` is its [`UrlContext`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountUrlContext {
    pub url: UrlContext,
    pub login: String,
    pub email: Option<String>,
}

rt::string_enum! {
    /// [`PullRequestInfo::state`].
    pub enum PullRequestState { Open = "open", Merged = "merged", Closed = "closed" }
}

/// A pull request, normalised across providers (the git trigger's `pr` payload is built from it). `state` folds GitHub's
/// `closed` + `merged_at` and Bitbucket's `MERGED`/`DECLINED`/`SUPERSEDED` into three values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestInfo {
    pub number: i64,
    pub title: String,
    pub body: String,
    /// The PR's web page.
    pub url: String,
    /// The author's login (GitHub login, Bitbucket nickname, DC username).
    pub author: String,
    /// Source branch name.
    pub head: String,
    /// Target branch name.
    pub base: String,
    /// The source branch's head commit. Bitbucket Cloud's listing carries only an ABBREVIATED hash (12 hex); compare it as a
    /// prefix of a full sha.
    pub head_sha: String,
    pub state: PullRequestState,
    /// ISO timestamp of the PR's last update.
    pub updated_at: String,
}

/// A GitHub release (Bitbucket listings answer `unsupported`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseInfo {
    pub id: String,
    /// The release title; the tag name when the release has none.
    pub name: String,
    pub tag: String,
    pub body: String,
    pub url: String,
    pub prerelease: bool,
    pub draft: bool,
    /// ISO timestamp; null for a draft (never published).
    pub published_at: Option<String>,
}

/// Conditional-request options for the polling listings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConditionalListOptions {
    /// The `etag` of the previous page: an unchanged listing answers [`ConditionalPage::NotModified`].
    pub etag: Option<String>,
    /// Pull requests the caller last saw OPEN. A provider whose listing can miss one (Bitbucket Server/DC lists by creation
    /// date, so a long-lived PR merged today is not on its recent MERGED page) looks each missing one up, so its merge or
    /// decline is still seen. Others ignore it.
    pub known_open: Option<Vec<i64>>,
}

/// One page of a polling listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConditionalPage<T> {
    /// `{ notModified: true }`: the ETag still matches (a 304, free on GitHub's rate limit).
    NotModified,
    Page {
        /// To send next time, when the provider sent one.
        etag: Option<String>,
        /// One page, newest first.
        items: Vec<T>,
        /// A listing the provider does not have (releases outside GitHub): always `items: []`, never an error.
        unsupported: bool,
    },
}
impl<T> ConditionalPage<T> {
    /// `{ items }`.
    pub fn of(items: Vec<T>) -> Self {
        Self::Page { etag: None, items, unsupported: false }
    }
    /// `{ items: [], unsupported: true }`.
    pub fn unsupported() -> Self {
        Self::Page { etag: None, items: Vec::new(), unsupported: true }
    }
}

/// Page size of the polling listings (one page per poll, newest first).
pub const POLL_PAGE_SIZE: i64 = 50;

rt::string_enum! {
    /// Why a remote read failed, for callers that must tell the cases apart (the git trigger poller shows "auth rejected" /
    /// "token lacks read:pullrequest" / backs off on a rate limit).
    pub enum GitRemoteErrorKind {
        Auth = "auth",
        MissingScope = "missing_scope",
        RateLimited = "rate_limited",
        NotFound = "not_found",
        Unsupported = "unsupported",
        Timeout = "timeout",
        Upstream = "upstream",
    }
}

/// `class GitRemoteError extends AccountError`: routes map `status` as for an [`AccountError`], which it also downcasts to;
/// `status` and `message` read through it.
#[derive(Clone, Debug, PartialEq)]
pub struct GitRemoteError {
    pub account: AccountError,
    pub kind: GitRemoteErrorKind,
    /// The upstream HTTP status, when the failure was an HTTP answer.
    pub http_status: Option<i64>,
    /// When the provider said how long to wait (Retry-After / a rate-limit reset).
    pub retry_after_ms: Option<f64>,
}
impl GitRemoteError {
    /// `new GitRemoteError(status, message, kind)`; the other two are [`Self::with_http_status`] and [`Self::with_retry_after_ms`].
    pub fn new(status: i64, message: impl Into<String>, kind: GitRemoteErrorKind) -> Self {
        Self { account: AccountError::new(status, message), kind, http_status: None, retry_after_ms: None }
    }
    /// The constructor's `httpStatus`.
    pub fn with_http_status(self, http_status: impl Into<Option<i64>>) -> Self {
        Self { http_status: http_status.into(), ..self }
    }
    /// The constructor's `retryAfterMs`.
    pub fn with_retry_after_ms(self, retry_after_ms: impl Into<Option<f64>>) -> Self {
        Self { retry_after_ms: retry_after_ms.into(), ..self }
    }
}
impl Deref for GitRemoteError {
    type Target = AccountError;
    fn deref(&self) -> &AccountError {
        &self.account
    }
}
impl ErrorClass for GitRemoteError {
    fn name(&self) -> Cow<'static, str> {
        "GitRemoteError".into()
    }
    fn message(&self) -> String {
        self.account.message.clone()
    }
    fn base(&self) -> Option<&dyn ErrorClass> {
        Some(&self.account)
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::from_iter([("status".to_owned(), self.status.into()), ("kind".to_owned(), self.kind.as_str().into())]);
        if let Some(http_status) = self.http_status {
            props.insert("httpStatus".to_owned(), http_status.into());
        }
        if let Some(wait) = self.retry_after_ms {
            props.insert("retryAfterMs".to_owned(), rt::json::number(wait));
        }
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "name", "kind", "httpStatus", "retryAfterMs"]
    }
}

/// The longest a provider's Retry-After is honoured, by the git-trigger poller and the per-host rate gate alike: a huge value
/// (or an HTTP date far ahead; DC limits are admin-configured) must not stall a host until the daemon restarts.
pub const MAX_RETRY_AFTER_MS: f64 = 60.0 * 60_000.0;

/// Parse a `Retry-After` header (seconds or an HTTP date) into ms; `None` when absent/unreadable. `now` defaults to the clock.
pub fn retry_after_ms(value: Option<&str>, now: Option<i64>) -> Option<f64> {
    let now = now.unwrap_or_else(rt::time::now_ms);
    let value = value.filter(|value| !value.is_empty())?;
    let seconds = rt::num::number(value);
    if seconds.is_finite() && seconds >= 0.0 {
        return Some(seconds * 1000.0);
    }
    let at = rt::date::parse(value);
    (!at.is_nan()).then(|| (at - now as f64).max(0.0))
}

/// One git-hosting provider. All methods are pure or REST-only (no fs/git).
#[async_trait(?Send)]
pub trait GitProvider {
    /// Who the token authenticates as.
    async fn get_identity(&self, creds: &ProviderCreds) -> rt::Result<ProviderIdentity>;
    /// Register `public_key` under `label`.
    async fn upload_ssh_key(&self, creds: &ProviderCreds, identity: &ProviderIdentity, public_key: &str, label: &str) -> rt::Result<KeyUpload>;
    /// The remote id of an already registered `public_key`.
    async fn find_ssh_key(&self, creds: &ProviderCreds, identity: &ProviderIdentity, public_key: &str) -> rt::Result<Option<FoundSshKey>>;
    /// Delete a registered key by its remote id.
    async fn remove_ssh_key(&self, creds: &ProviderCreds, identity: &ProviderIdentity, key_id: &str) -> rt::Result<()>;
    /// Every repo the account can reach.
    async fn list_repos(&self, creds: &ProviderCreds) -> rt::Result<Vec<RepoSummary>>;
    /// The owners a repo can be created under.
    async fn list_owners(&self, creds: &ProviderCreds, identity: &ProviderIdentity) -> rt::Result<Vec<OwnerSummary>>;
    /// Create a repo.
    async fn create_repo(&self, creds: &ProviderCreds, identity: &ProviderIdentity, opts: &CreateRepoOpts) -> rt::Result<RepoSummary>;
    /// The repo a user-entered URL/shorthand names on this provider.
    fn parse_repo_url(&self, input: &str, ctx: &UrlContext) -> Option<ParsedRepo>;
    /// A repo's clone URLs.
    async fn clone_urls(&self, creds: &ProviderCreds, r#ref: &ParsedRepo) -> rt::Result<CloneUrls>;
    /// `None` when the provider/instance offers no SSH transport.
    fn ssh_probe(&self, ctx: &AccountUrlContext) -> Option<SshProbe>;
    /// The credential-store entry's host and username; fails on a DC account with no (or an unreadable) base URL.
    fn credential_spec(&self, ctx: &AccountUrlContext) -> rt::Result<CredentialSpec>;

    /// One page (≤ [`POLL_PAGE_SIZE`]) of the repo's pull requests in every state, most recently updated first. `creds: None`
    /// reads anonymously (public repos on GitHub / Bitbucket Cloud; a DC instance needs an account).
    async fn list_pull_requests(
        &self,
        creds: Option<&ProviderCreds>,
        repo: &ParsedRepo,
        opts: &ConditionalListOptions,
    ) -> rt::Result<ConditionalPage<PullRequestInfo>>;
    /// One page of releases, newest first (GitHub only; others answer `unsupported`).
    async fn list_releases(
        &self,
        creds: Option<&ProviderCreds>,
        repo: &ParsedRepo,
        opts: &ConditionalListOptions,
    ) -> rt::Result<ConditionalPage<ReleaseInfo>>;
}

/// One git-credential-store line; username+token percent-encoded.
pub fn build_credential_file_line(spec: &CredentialSpec, token: &str) -> String {
    format!("https://{}:{}@{}\n", encode_uri_component(&spec.username), encode_uri_component(token), spec.host)
}

/// `value && typeof value === "object"`: arrays are too.
pub(super) fn is_object(value: &Value) -> bool {
    value.is_object() || value.is_array()
}

/// The first two fields of an OpenSSH public key ("<type> <base64>"): the form the forges store.
pub(super) fn key_body(public_key: &str) -> String {
    rt::re!(r"\s+").split_limit(rt::str16::trim(public_key), 2).join(" ")
}

/// V8's `TypeError` for `null.<property>`.
pub(super) fn read_of_null(property: &str) -> rt::Error {
    rt::Error::type_error(format!("Cannot read properties of null (reading '{property}')"))
}
#[cfg(test)]
#[path = "credential_line_test.rs"]
mod credential_line_test;
