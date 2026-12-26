//! Port of apps/daemon/src/self-update/service.ts
//!
//! Self-update (spec docs/superpowers/specs/2026-11-13-self-update-design.md): whether the commit the daemon runs is behind its install's branch on
//! GitHub, and the trigger for the host updater.
//!
//! The checkout's `origin` is read from its git config as files (no git child). A check asks GitHub's compare API (unauthenticated) at start and
//! hourly; a failed check keeps the last result and records why. The host updater (a root systemd unit) is asked to run by creating the request
//! file; it removes that file when it starts and records its run in the status file, which the daemon only reads.
use orq_api_5::api_pkg::SelfUpdateStatusResponse;
use rt::abort::AbortController;
use rt::fetch::FetchFn;
use rt::time::Timer;
use rt::{Promise, Regex, Result, re};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The logger of [`SelfUpdateDeps`] (only `warn` is used).
pub use rt::console::Logger as SelfUpdateLogger;

/// What [`SelfUpdateService`] uses: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct SelfUpdateDeps {
    /// The checkout the daemon runs from; `None` when it is not in one.
    pub repo_root: Option<String>,
    /// The commit the daemon runs (full sha); `None` when unknown.
    pub commit: Option<String>,
    /// `self_update_request_path(base_dir)`: creating it asks the host updater to run.
    pub request_path: String,
    /// The host updater's status file (`ORQUESTER_SELF_UPDATE_STATUS`); `None` when this install cannot update itself.
    pub status_path: Option<String>,
    /// Default [`rt::fetch::global_fetch`].
    pub fetch: Option<FetchFn>,
    /// Between checks; default one hour.
    pub interval_ms: Option<i64>,
    /// The branch the install tracks; default `main`.
    pub branch: Option<String>,
    pub logger: Option<Rc<dyn SelfUpdateLogger>>,
    /// Epoch ms; default the clock.
    pub now: Option<Rc<dyn Fn() -> i64>>,
}
impl SelfUpdateDeps {
    /// No checkout, commit or updater; every optional one left to its default.
    pub fn new(request_path: impl Into<String>) -> Self {
        Self {
            repo_root: None,
            commit: None,
            request_path: request_path.into(),
            status_path: None,
            fetch: None,
            interval_ms: None,
            branch: None,
            logger: None,
            now: None,
        }
    }
}

/// [`SelfUpdateService::request_update`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelfUpdateRequestResult {
    /// `{ started: true, requestedAt }`, the request time (ISO): the run that starts at or after it is this request's.
    Started { requested_at: String },
    /// `{ busy: true, requestedAt }`: when the update in the way began (its run's start, or its pending request's time).
    Busy { requested_at: String },
    /// This install has no updater.
    Unavailable,
}

const DEFAULT_INTERVAL_MS: i64 = 3_600_000;
const CHECK_TIMEOUT_MS: i64 = 15_000;
/// A run still "running" this long after it started was cut off (the host rebooted or the updater was killed before it could record the outcome): it
/// is reported as failed, so it neither blocks the next request nor keeps a client waiting. A real run (build, health wait, even a revert with its
/// own rebuild and health wait) ends well within it.
const STALE_RUN_MS: i64 = 3 * 60 * 60 * 1000;
/// The path unit takes a request within moments; one still there after this was never taken (the unit is not active), so it is reported, and a new
/// request replaces it.
const STALLED_REQUEST_MS: i64 = 5 * 60 * 1000;
fn sha() -> &'static Regex {
    re!(r"^[0-9a-f]{40}$")
}
fn github_remotes() -> [&'static Regex; 3] {
    [
        re!(r"^git@github\.com:([A-Za-z0-9._-]+)/([A-Za-z0-9._-]+)$", "i"),
        re!(r"^https://(?:[^@/\s]+@)?github\.com/([A-Za-z0-9._-]+)/([A-Za-z0-9._-]+)$", "i"),
        re!(r"^ssh://git@github\.com/([A-Za-z0-9._-]+)/([A-Za-z0-9._-]+)$", "i"),
    ]
}

/// `owner/name` of a GitHub remote URL (scp-like, https, ssh); `None` for any other remote.
pub fn github_repo_from_remote_url(url: &str) -> Option<String> {
    todo!()
}

/// The update check and the host updater's trigger. [`Self::start`] checks now and then every `interval_ms`; [`Self::stop`] ends it.
pub struct SelfUpdateService {
    deps: SelfUpdateDeps,
    branch: String,
    repo: Option<String>,
    latest: RefCell<Option<String>>,
    behind_by: Cell<i64>,
    checked_at: RefCell<Option<String>>,
    error: RefCell<Option<String>>,
    in_flight: RefCell<Option<Promise<()>>>,
    timer: RefCell<Option<Timer>>,
    aborts: RefCell<AbortController>,
}
impl SelfUpdateService {
    /// Reads the checkout's `origin` from its git config.
    pub fn new(deps: SelfUpdateDeps) -> Rc<Self> {
        todo!()
    }
    /// Check now (in the background), then every interval. Again: nothing.
    pub fn start(self: &Rc<Self>) {
        todo!()
    }
    /// End the checks, aborting the one in flight.
    pub fn stop(&self) {
        todo!()
    }
    /// Compare with the branch head now; callers during a check share it. Never fails: the status carries the error.
    pub fn check(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }
    /// The last check and the host updater's last run.
    pub async fn status(&self) -> SelfUpdateStatusResponse {
        todo!()
    }
    /// Ask the host updater to run, by creating the request file. Fails when it cannot be written.
    pub async fn request_update(&self) -> Result<SelfUpdateRequestResult> {
        todo!()
    }
}
