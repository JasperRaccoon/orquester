//! Port of apps/daemon/src/github-links/service.ts
//!
//! GitHub link previews: the title, state, author and the rest of a pull request, issue or commit a chat link names, for its pill and
//! hover card (contracts in `api_pkg::forge_links`).
//!
//! - **Credentials.** A stored GitHub account's token reads the item when one is available (`resolve_credential` picks it); otherwise the
//!   read is anonymous, which covers public repos. A token that GitHub refuses (401, an SSO-gated 403) falls back to one anonymous read.
//!   The token travels only in the `Authorization` header: never in a URL, a log line, an error message or a response.
//! - **Cache.** Results are kept in memory per credential and item: open items briefly, closed and merged ones longer, commits longest.
//!   Failures are cached too (a missing item for minutes, GitHub being down for seconds) so a long transcript cannot hammer GitHub with
//!   the same dead link.
//! - **Dedupe and concurrency.** Concurrent asks for one item share one read, and at most `max_concurrent` reads run at once.
//! - **Rate limits.** A spent quota (429, or a 403 that says so) blocks that credential until GitHub's reset, answering `RATE_LIMITED`
//!   without a call.
//!
//! GitHub is read through `rt::fetch` (tests replace it with `rt::fetch::override_fetch`) and the clock is `rt::time::now_ms`.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    GITHUB_COMMIT_BODY_MAX, GITHUB_TITLE_MAX, GitHubChecksSummary, GitHubCommitPreview, GitHubIssuePreview, GitHubIssueState, GitHubIssueStateReason,
    GitHubItemState, GitHubLinkPreview, GitHubLinkPreviewErrorCode, GitHubPreviewTarget, GitHubPullPreview, github_preview_key,
};
use orq_providers_1::providers::types::retry_after_ms as parse_retry_after;
use rt::abort::AbortSignal;
use rt::console::{Logger, console};
use rt::fetch::RequestInit;
use rt::json::{self, Value};
use rt::time::now_ms;
use rt::uri::encode_uri_component;
use rt::url::Url;
use rt::{Deferred, ErrorClass, LocalBoxFuture, Promise, Result, re, str16};
use serde_json::Map;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

const GITHUB_API: &str = "https://api.github.com";

const OPEN_TTL_MS: i64 = 2 * 60_000;
const CLOSED_TTL_MS: i64 = 10 * 60_000;
const COMMIT_TTL_MS: i64 = 30 * 60_000;
const NOT_FOUND_TTL_MS: i64 = 5 * 60_000;
const UPSTREAM_TTL_MS: i64 = 30_000;
const RATE_LIMIT_MIN_MS: i64 = 30_000;
const RATE_LIMIT_DEFAULT_MS: i64 = 60_000;
const RATE_LIMIT_MAX_MS: i64 = 15 * 60_000;
const DEFAULT_TIMEOUT_MS: i64 = 8_000;
const DEFAULT_MAX_CONCURRENT: usize = 4;
const DEFAULT_MAX_ENTRIES: usize = 500;

/// A stored token to read with. Lives only inside the daemon. Not `Debug`: it holds a token.
#[derive(Clone, PartialEq, Eq)]
pub struct GitHubReadCredential {
    /// The account it belongs to; part of the cache key, never the token itself.
    pub account_id: String,
    pub token: String,
}

/// A refusal whose `message` is user-facing and never carries a token or a response body. The error class; the wire body of the same name
/// is `api_pkg::GitHubLinkPreviewError`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubLinkPreviewError {
    pub code: GitHubLinkPreviewErrorCode,
    pub message: String,
    pub retry_after_ms: Option<i64>,
    /// The HTTP status of `code`.
    pub status: i64,
}

impl GitHubLinkPreviewError {
    /// `status` follows from `code`.
    pub fn new(code: GitHubLinkPreviewErrorCode, message: impl Into<String>, retry_after_ms: Option<i64>) -> Self {
        let status = match code {
            GitHubLinkPreviewErrorCode::InvalidLink => 400,
            GitHubLinkPreviewErrorCode::NotFound => 404,
            GitHubLinkPreviewErrorCode::RateLimited => 429,
            GitHubLinkPreviewErrorCode::Upstream => 502,
        };
        Self { code, message: message.into(), retry_after_ms, status }
    }
}

impl ErrorClass for GitHubLinkPreviewError {
    fn name(&self) -> Cow<'static, str> {
        "GitHubLinkPreviewError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::new();
        if let Some(retry_after_ms) = self.retry_after_ms {
            props.insert("retryAfterMs".into(), retry_after_ms.into());
        }
        props.insert("status".into(), self.status.into());
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["code", "retryAfterMs", "status", "name"]
    }
}

/// What [`ResolveGitHubCredential`] is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolveGitHubCredentialInput {
    pub owner: String,
    pub project_path: Option<String>,
}

/// `resolveCredential`. An error reads as "no account".
pub type ResolveGitHubCredential = Rc<dyn Fn(ResolveGitHubCredentialInput) -> LocalBoxFuture<'static, Result<Option<GitHubReadCredential>>>>;

/// What a [`GitHubLinkPreviewService`] is made from.
#[derive(Clone)]
pub struct GitHubLinkPreviewServiceOptions {
    /// Picks the stored token for `owner`, preferring the account bound to `project_path`'s workspace.
    pub resolve_credential: ResolveGitHubCredential,
    /// 8 s when `None`.
    pub timeout_ms: Option<i64>,
    /// 4 when `None`, at least 1.
    pub max_concurrent: Option<usize>,
    /// 500 when `None`, at least 1.
    pub max_entries: Option<usize>,
    /// `console` when `None`; only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

impl GitHubLinkPreviewServiceOptions {
    /// Only `resolve_credential` given.
    pub fn new(resolve_credential: ResolveGitHubCredential) -> Self {
        Self { resolve_credential, timeout_ms: None, max_concurrent: None, max_entries: None, logger: None }
    }
}

/// `Pick<GitHubLinkPreviewService, "preview">`: what the routes and the daemon's service registry hold, and tests fake.
#[async_trait::async_trait(?Send)]
pub trait GitHubLinkPreviews {
    /// The preview, or a [`GitHubLinkPreviewError`]; any other error is answered as an `UPSTREAM` one.
    async fn preview(&self, target: &GitHubPreviewTarget, project_path: Option<&str>) -> Result<GitHubLinkPreview>;
}

type Outcome = Result<GitHubLinkPreview, GitHubLinkPreviewError>;

#[derive(Clone)]
struct CacheEntry {
    expires_at: i64,
    outcome: Outcome,
}

/// Why GitHub refused a credential; `Auth` is retried anonymously.
#[derive(Clone, Copy, Debug)]
enum Refusal {
    NotFound,
    Auth,
    RateLimited { wait_ms: Option<f64> },
    Upstream { status: Option<u16> },
}

struct RefusalError(Refusal);

impl ErrorClass for RefusalError {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        match self.0 {
            Refusal::NotFound => "not_found",
            Refusal::Auth => "auth",
            Refusal::RateLimited { .. } => "rate_limited",
            Refusal::Upstream { .. } => "upstream",
        }
        .into()
    }
    fn props(&self) -> Map<String, Value> {
        let mut refusal = Map::from_iter([("kind".to_owned(), self.message().into())]);
        match self.0 {
            Refusal::RateLimited { wait_ms: Some(wait_ms) } => _ = refusal.insert("waitMs".into(), json::number(wait_ms)),
            Refusal::Upstream { status: Some(status) } => _ = refusal.insert("status".into(), status.into()),
            _ => {}
        }
        Map::from_iter([("refusal".to_owned(), refusal.into())])
    }
    fn class_name(&self) -> Cow<'static, str> {
        "RefusalError".into()
    }
}

/// `text()` of what is at `path`.
fn text<'v>(json: &'v Value, path: &[&str]) -> &'v str {
    json::get_str(json, path).unwrap_or("")
}

fn text_or_null(json: &Value, path: &[&str]) -> Option<String> {
    json::non_empty(json::get_str(json, path)).map(str::to_owned)
}

fn count_or_null(json: &Value, path: &[&str]) -> Option<i64> {
    json::get_num(json, path).filter(|n| n.is_finite() && *n >= 0.0).map(|n| n as i64)
}

fn count(json: &Value, path: &[&str]) -> i64 {
    count_or_null(json, path).unwrap_or(0)
}

/// `max` in UTF-16 units.
fn cap(value: &str, max: usize) -> String {
    if str16::len(value) > max { format!("{}…", str16::slice(value, 0, max as i64 - 1)) } else { value.into() }
}

/// Only a URL on github.com may come back as an item's `url`; anything else is rebuilt.
fn html_url(json: &Value, fallback: String) -> String {
    match Url::parse(text(json, &["html_url"])) {
        Ok(url) if url.protocol() == "https:" && url.hostname() == "github.com" => url.href().into(),
        _ => fallback,
    }
}

fn repo_path(target: &GitHubPreviewTarget) -> String {
    format!("/repos/{}/{}", encode_uri_component(target.owner()), encode_uri_component(target.repo()))
}

fn is_full_sha(sha: &str) -> bool {
    re!(r"^[0-9a-f]{40}$", "i").test(sha)
}

/// Check runs → counts. Statuses other than `completed` are pending whatever their conclusion.
fn summarize_check_runs(payload: &Value) -> Option<GitHubChecksSummary> {
    let mut summary = GitHubChecksSummary::default();
    for run in json::get_array(payload, &["check_runs"])? {
        summary.total += 1;
        if text(run, &["status"]) != "completed" {
            summary.pending += 1;
            continue;
        }
        match text(run, &["conclusion"]) {
            "success" => summary.passed += 1,
            "failure" | "timed_out" | "cancelled" | "action_required" | "startup_failure" => summary.failed += 1,
            _ => summary.skipped += 1,
        }
    }
    Some(summary)
}

fn map_pull(json: &Value, target: &GitHubPreviewTarget, number: i64) -> GitHubPullPreview {
    let (owner, repo) = (target.owner(), target.repo());
    let merged_at = text_or_null(json, &["merged_at"]);
    let state = if merged_at.is_some() {
        GitHubItemState::Merged
    } else if text(json, &["state"]) != "open" {
        GitHubItemState::Closed
    } else if json::get_bool(json, &["draft"]) == Some(true) {
        GitHubItemState::Draft
    } else {
        GitHubItemState::Open
    };
    let head_owner = text(json, &["head", "repo", "owner", "login"]).to_lowercase();
    let base_owner = text(json, &["base", "repo", "owner", "login"]).to_lowercase();
    let from_fork = !head_owner.is_empty() && !base_owner.is_empty() && head_owner != base_owner;
    GitHubPullPreview {
        owner: owner.into(),
        repo: repo.into(),
        number,
        url: html_url(json, format!("https://github.com/{owner}/{repo}/pull/{number}")),
        title: cap(text(json, &["title"]), GITHUB_TITLE_MAX),
        state,
        author: text_or_null(json, &["user", "login"]),
        created_at: text_or_null(json, &["created_at"]),
        updated_at: text_or_null(json, &["updated_at"]),
        closed_at: text_or_null(json, &["closed_at"]),
        merged_at,
        comments: count(json, &["comments"]).saturating_add(count(json, &["review_comments"])),
        head_ref: text_or_null(json, &["head", "ref"]),
        base_ref: text_or_null(json, &["base", "ref"]),
        head_label: from_fork.then(|| text_or_null(json, &["head", "label"])).flatten(),
        additions: count_or_null(json, &["additions"]),
        deletions: count_or_null(json, &["deletions"]),
        changed_files: count_or_null(json, &["changed_files"]),
        checks: None,
    }
}

fn map_issue(json: &Value, target: &GitHubPreviewTarget, number: i64) -> GitHubIssuePreview {
    let (owner, repo) = (target.owner(), target.repo());
    let closed = text(json, &["state"]) == "closed";
    GitHubIssuePreview {
        owner: owner.into(),
        repo: repo.into(),
        number,
        url: html_url(json, format!("https://github.com/{owner}/{repo}/issues/{number}")),
        title: cap(text(json, &["title"]), GITHUB_TITLE_MAX),
        state: if closed { GitHubIssueState::Closed } else { GitHubIssueState::Open },
        state_reason: if closed { GitHubIssueStateReason::from_name(text(json, &["state_reason"])) } else { None },
        author: text_or_null(json, &["user", "login"]),
        created_at: text_or_null(json, &["created_at"]),
        updated_at: text_or_null(json, &["updated_at"]),
        closed_at: text_or_null(json, &["closed_at"]),
        comments: count(json, &["comments"]),
    }
}

fn map_commit(json: &Value, target: &GitHubPreviewTarget, target_sha: &str) -> GitHubCommitPreview {
    let (owner, repo) = (target.owner(), target.repo());
    let message = text(json, &["commit", "message"]).replace("\r\n", "\n");
    let (title, body) = message.split_once('\n').unwrap_or((&message, ""));
    let sha = text(json, &["sha"]);
    let sha = if is_full_sha(sha) { sha.to_lowercase() } else { target_sha.into() };
    GitHubCommitPreview {
        owner: owner.into(),
        repo: repo.into(),
        url: html_url(json, format!("https://github.com/{owner}/{repo}/commit/{sha}")),
        sha,
        title: cap(str16::trim(title), GITHUB_TITLE_MAX),
        body: cap(str16::trim(body), GITHUB_COMMIT_BODY_MAX),
        author: text_or_null(json, &["author", "login"]).or_else(|| text_or_null(json, &["commit", "author", "name"])),
        authored_at: text_or_null(json, &["commit", "author", "date"]),
        committed_at: text_or_null(json, &["commit", "committer", "date"]),
    }
}

fn ttl_for(preview: &GitHubLinkPreview) -> i64 {
    match preview {
        GitHubLinkPreview::Commit(_) => COMMIT_TTL_MS,
        GitHubLinkPreview::Pull(pull) if matches!(pull.state, GitHubItemState::Open | GitHubItemState::Draft) => OPEN_TTL_MS,
        GitHubLinkPreview::Issue(issue) if issue.state == GitHubIssueState::Open => OPEN_TTL_MS,
        _ => CLOSED_TTL_MS,
    }
}

fn describe(target: &GitHubPreviewTarget) -> String {
    let repo = format!("{}/{}", target.owner(), target.repo());
    match target {
        GitHubPreviewTarget::Commit { sha, .. } => format!("{repo}@{}", str16::slice(sha, 0, 7)),
        GitHubPreviewTarget::Pull { number, .. } | GitHubPreviewTarget::Issue { number, .. } => format!("{repo}#{number}"),
    }
}

/// A tiny FIFO semaphore: at most `limit` reads in flight.
struct Limiter {
    limit: usize,
    active: Cell<usize>,
    waiting: RefCell<VecDeque<Deferred<()>>>,
}

impl Limiter {
    /// The slot passes straight to the first in the queue: a new ask never gets in between. Not for a future that may be dropped.
    async fn run<T>(&self, task: impl Future<Output = T>) -> T {
        if self.active.get() >= self.limit {
            let turn = Deferred::new();
            self.waiting.borrow_mut().push_back(turn.clone());
            turn.promise().await;
        } else {
            self.active.set(self.active.get() + 1);
        }
        let result = task.await;
        let next = self.waiting.borrow_mut().pop_front();
        match next {
            Some(turn) => {
                turn.resolve(());
            }
            None => self.active.set(self.active.get() - 1),
        }
        result
    }
}

/// Shared with the reads in flight, which go on when the asker's future is dropped.
struct State {
    resolve_credential: ResolveGitHubCredential,
    timeout_ms: i64,
    max_entries: usize,
    logger: Rc<dyn Logger>,
    limiter: Limiter,
    /// Oldest first.
    cache: RefCell<IndexMap<String, CacheEntry>>,
    inflight: RefCell<IndexMap<String, Promise<Outcome>>>,
    /// Credential key → when its spent quota resets.
    blocked_until: RefCell<IndexMap<String, i64>>,
}

impl State {
    fn remember(&self, key: &str, outcome: &Outcome) {
        let now = now_ms();
        let ttl = match outcome {
            Ok(preview) => ttl_for(preview),
            Err(error) => match error.code {
                GitHubLinkPreviewErrorCode::NotFound => NOT_FOUND_TTL_MS,
                GitHubLinkPreviewErrorCode::RateLimited => error.retry_after_ms.unwrap_or(RATE_LIMIT_DEFAULT_MS),
                _ => UPSTREAM_TTL_MS,
            },
        };
        let mut cache = self.cache.borrow_mut();
        cache.shift_remove(key);
        cache.insert(key.into(), CacheEntry { expires_at: now + ttl, outcome: outcome.clone() });
        while cache.len() > self.max_entries {
            cache.shift_remove_index(0);
        }
    }

    fn rate_limited(&self, credential_key: &str) -> Option<GitHubLinkPreviewError> {
        let mut blocked_until = self.blocked_until.borrow_mut();
        let wait = *blocked_until.get(credential_key)? - now_ms();
        if wait <= 0 {
            blocked_until.shift_remove(credential_key);
            return None;
        }
        Some(GitHubLinkPreviewError::new(
            GitHubLinkPreviewErrorCode::RateLimited,
            "GitHub's rate limit is spent; previews resume shortly.",
            Some(wait),
        ))
    }

    async fn load(&self, target: &GitHubPreviewTarget, credential: Option<&GitHubReadCredential>, credential_key: &str) -> Outcome {
        self.read_with(target, credential, credential_key).await.map_err(|error| {
            if let Some(error) = error.downcast_ref::<GitHubLinkPreviewError>() {
                return error.clone();
            }
            self.logger.warn(&format!("[github-links] preview of {} failed unexpectedly: {}", describe(target), error.name()));
            GitHubLinkPreviewError::new(GitHubLinkPreviewErrorCode::Upstream, "GitHub could not be read.", None)
        })
    }

    /// Read with the credential; a refused token falls back to one anonymous read.
    async fn read_with(&self, target: &GitHubPreviewTarget, credential: Option<&GitHubReadCredential>, credential_key: &str) -> Result<GitHubLinkPreview> {
        let read = self.read_as(target, credential.map(|credential| credential.token.as_str()), credential_key).await;
        match read {
            Err(error) if credential.is_some() && matches!(error.downcast_ref(), Some(RefusalError(Refusal::Auth))) => {
                self.read_as(target, None, "anonymous").await
            }
            read => read,
        }
    }

    async fn read_as(&self, target: &GitHubPreviewTarget, token: Option<&str>, credential_key: &str) -> Result<GitHubLinkPreview> {
        // An empty token is none.
        let token = json::non_empty(token);
        if let Some(blocked) = self.rate_limited(credential_key) {
            return Err(blocked.into());
        }
        let error = match self.limiter.run(self.read(target, token)).await {
            Ok(preview) => return Ok(preview),
            Err(error) => error,
        };
        let Some(RefusalError(refusal)) = error.downcast_ref() else { return Err(error) };
        let refused = match *refusal {
            // Retried anonymously by the caller when a token was used; anonymously it means "not readable".
            Refusal::Auth if token.is_some() => return Err(error),
            Refusal::Auth => {
                GitHubLinkPreviewError::new(GitHubLinkPreviewErrorCode::NotFound, format!("GitHub would not show {}.", describe(target)), None)
            }
            Refusal::NotFound => {
                let hint = if token.is_some() { "" } else { " (a private repository needs a connected GitHub account)" };
                GitHubLinkPreviewError::new(GitHubLinkPreviewErrorCode::NotFound, format!("{} was not found{hint}.", describe(target)), None)
            }
            Refusal::RateLimited { wait_ms } => {
                let wait = wait_ms.map_or(RATE_LIMIT_DEFAULT_MS, |wait| wait as i64).clamp(RATE_LIMIT_MIN_MS, RATE_LIMIT_MAX_MS);
                self.blocked_until.borrow_mut().insert(credential_key.into(), now_ms() + wait);
                let message = if token.is_some() {
                    "GitHub's rate limit for this account is spent."
                } else {
                    "GitHub's anonymous rate limit is spent; connect a GitHub account for more."
                };
                GitHubLinkPreviewError::new(GitHubLinkPreviewErrorCode::RateLimited, message, Some(wait))
            }
            Refusal::Upstream { status } => {
                let status = status.map(|status| format!(" (HTTP {status})")).unwrap_or_default();
                GitHubLinkPreviewError::new(GitHubLinkPreviewErrorCode::Upstream, format!("GitHub could not be read{status}."), None)
            }
        };
        Err(refused.into())
    }

    async fn read(&self, target: &GitHubPreviewTarget, token: Option<&str>) -> Result<GitHubLinkPreview> {
        let repo = repo_path(target);
        let number = match target {
            GitHubPreviewTarget::Commit { sha, .. } => {
                let commit = self.get(&format!("{repo}/commits/{}", encode_uri_component(sha)), token).await?;
                return Ok(GitHubLinkPreview::Commit(map_commit(&commit, target, sha)));
            }
            GitHubPreviewTarget::Issue { number, .. } => {
                let issue = self.get(&format!("{repo}/issues/{number}"), token).await?;
                // `/issues/N` names a pull request too; GitHub redirects the page, so read it as one.
                if !json::truthy_opt(json::get(&issue, &["pull_request"])) {
                    return Ok(GitHubLinkPreview::Issue(map_issue(&issue, target, *number)));
                }
                *number
            }
            GitHubPreviewTarget::Pull { number, .. } => *number,
        };
        let json = self.get(&format!("{repo}/pulls/{number}"), token).await?;
        let mut pull = map_pull(&json, target, number);
        let head = text(&json, &["head", "sha"]);
        if matches!(pull.state, GitHubItemState::Open | GitHubItemState::Draft) && is_full_sha(head) {
            pull.checks = self.checks(target, head, token).await;
        }
        Ok(GitHubLinkPreview::Pull(pull))
    }

    /// Best effort, one call: a PR whose checks cannot be read still previews.
    async fn checks(&self, target: &GitHubPreviewTarget, head: &str, token: Option<&str>) -> Option<GitHubChecksSummary> {
        let runs = self.get(&format!("{}/commits/{head}/check-runs?per_page=100", repo_path(target)), token).await.ok()?;
        summarize_check_runs(&runs).filter(|summary| summary.total > 0)
    }

    /// One authenticated-or-anonymous GET; a non-2xx is a [`RefusalError`]. An answer that is no JSON is `null`: nothing is in it.
    async fn get(&self, path: &str, token: Option<&str>) -> Result<Value> {
        let mut headers = vec![];
        if let Some(token) = token {
            headers.push(("Authorization", format!("Bearer {token}")));
        }
        headers.extend([
            ("Accept", "application/vnd.github+json".to_owned()),
            ("X-GitHub-Api-Version", "2022-11-28".to_owned()),
            ("User-Agent", "orquester".to_owned()),
        ]);
        let init = RequestInit {
            method: Some("GET".into()),
            headers: headers.into(),
            signal: Some(AbortSignal::timeout(self.timeout_ms)),
            ..Default::default()
        };
        let Ok(response) = rt::fetch(format!("{GITHUB_API}{path}"), init).await else {
            return Err(RefusalError(Refusal::Upstream { status: None }).into());
        };
        if response.ok() {
            return Ok(response.json().await.unwrap_or(Value::Null));
        }
        // Drain the body without reading it into any message.
        if let Some(body) = response.body() {
            let _ = body.cancel(None).await;
        }
        let status = response.status();
        let retry_after = parse_retry_after(response.header("retry-after"), Some(now_ms()));
        if status == 429 || (status == 403 && (response.header("x-ratelimit-remaining") == Some("0") || retry_after.is_some())) {
            let reset = response.header("x-ratelimit-reset").map_or(0.0, rt::num::number);
            let until_reset = (reset.is_finite() && reset > 0.0).then(|| (reset * 1000.0 - now_ms() as f64).max(0.0));
            return Err(RefusalError(Refusal::RateLimited { wait_ms: retry_after.or(until_reset) }).into());
        }
        Err(RefusalError(match status {
            401 | 403 => Refusal::Auth,
            404 | 410 | 422 => Refusal::NotFound,
            _ => Refusal::Upstream { status: Some(status) },
        })
        .into())
    }
}

/// The previews, their cache and their quota bookkeeping. One per daemon.
pub struct GitHubLinkPreviewService {
    state: Rc<State>,
}

impl GitHubLinkPreviewService {
    /// An empty cache; nothing is read until [`Self::preview`].
    pub fn new(options: GitHubLinkPreviewServiceOptions) -> Rc<Self> {
        let GitHubLinkPreviewServiceOptions { resolve_credential, timeout_ms, max_concurrent, max_entries, logger } = options;
        Rc::new(Self {
            state: Rc::new(State {
                resolve_credential,
                timeout_ms: timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS),
                max_entries: max_entries.unwrap_or(DEFAULT_MAX_ENTRIES).max(1),
                logger: logger.unwrap_or_else(console),
                limiter: Limiter {
                    limit: max_concurrent.unwrap_or(DEFAULT_MAX_CONCURRENT).max(1),
                    active: Cell::new(0),
                    waiting: RefCell::default(),
                },
                cache: RefCell::default(),
                inflight: RefCell::default(),
                blocked_until: RefCell::default(),
            }),
        })
    }

    /// The preview, or a [`GitHubLinkPreviewError`]. Never fails with anything else.
    pub async fn preview(&self, target: &GitHubPreviewTarget, project_path: Option<&str>) -> Result<GitHubLinkPreview> {
        let state = &self.state;
        let project_path = json::non_empty(project_path).map(str::to_owned);
        let asked = (state.resolve_credential)(ResolveGitHubCredentialInput { owner: target.owner().into(), project_path }).await;
        // An unreadable accounts file reads as "no account": public repos still preview.
        let credential = asked.unwrap_or(None);
        let credential_key = credential.as_ref().map_or("anonymous".into(), |credential| format!("account:{}", credential.account_id));
        let key = format!("{credential_key}|{}", github_preview_key(target));

        let cached = state.cache.borrow().get(&key).cloned();
        if let Some(cached) = cached {
            let left = cached.expires_at - now_ms();
            if left > 0 {
                return Ok(cached.outcome.map_err(|error| match error.code {
                    // A kept rate limit ends with its entry, so that is the wait left.
                    GitHubLinkPreviewErrorCode::RateLimited => GitHubLinkPreviewError { retry_after_ms: Some(left), ..error },
                    _ => error,
                })?);
            }
            state.cache.borrow_mut().shift_remove(&key);
        }

        let inflight = state.inflight.borrow().get(&key).cloned();
        let pending = inflight.unwrap_or_else(|| {
            let (state, target, asked) = (state.clone(), target.clone(), key.clone());
            let pending = rt::spawn(async move {
                let outcome = state.load(&target, credential.as_ref(), &credential_key).await;
                state.remember(&asked, &outcome);
                state.inflight.borrow_mut().shift_remove(&asked);
                outcome
            });
            // One that is over already took itself off the map.
            if !pending.is_settled() {
                self.state.inflight.borrow_mut().insert(key, pending.clone());
            }
            pending
        });
        Ok(pending.await?)
    }
}

#[async_trait::async_trait(?Send)]
impl GitHubLinkPreviews for GitHubLinkPreviewService {
    async fn preview(&self, target: &GitHubPreviewTarget, project_path: Option<&str>) -> Result<GitHubLinkPreview> {
        GitHubLinkPreviewService::preview(self, target, project_path).await
    }
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
