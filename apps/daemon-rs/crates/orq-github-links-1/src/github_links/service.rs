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
use orq_api_5::api_pkg::{GitHubLinkPreview, GitHubLinkPreviewErrorCode, GitHubPreviewTarget};
use rt::console::{Logger, console};
use rt::json::Value;
use rt::{Deferred, ErrorClass, LocalBoxFuture, Promise, Result};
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

/// A tiny FIFO semaphore: at most `limit` reads in flight.
struct Limiter {
    limit: usize,
    active: Cell<usize>,
    waiting: RefCell<VecDeque<Deferred<()>>>,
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
        todo!()
    }
}

#[async_trait::async_trait(?Send)]
impl GitHubLinkPreviews for GitHubLinkPreviewService {
    async fn preview(&self, target: &GitHubPreviewTarget, project_path: Option<&str>) -> Result<GitHubLinkPreview> {
        GitHubLinkPreviewService::preview(self, target, project_path).await
    }
}
