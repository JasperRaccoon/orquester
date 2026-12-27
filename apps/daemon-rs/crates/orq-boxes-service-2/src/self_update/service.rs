//! Port of apps/daemon/src/self-update/service.ts
//!
//! Self-update (spec docs/superpowers/specs/2026-11-13-self-update-design.md): whether the commit the daemon runs is behind its install's branch on
//! GitHub, and the trigger for the host updater.
//!
//! The checkout's `origin` is read from its git config as files (no git child). A check asks GitHub's compare API (unauthenticated) at start and
//! hourly; a failed check keeps the last result and records why. The host updater (a root systemd unit) is asked to run by creating the request
//! file; it removes that file when it starts and records its run in the status file, which the daemon only reads.
use orq_api_5::api_pkg::{SelfUpdateRun, SelfUpdateRunState, SelfUpdateStatusResponse, parse_self_update_run};
use orq_root_5::build_info::{git_common_dir_of, git_dir_of};
use rt::abort::{AbortController, AbortSignal};
use rt::fetch::{FetchFn, RequestInit, global_fetch};
use rt::fs::{self, MkdirOptions, WriteFileOptions};
use rt::time::Timer;
use rt::{Error, Promise, Regex, Result, date, json, path, re, str16};
use serde_json::Value;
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
    let trimmed = str16::trim(url);
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    let found = github_remotes().into_iter().find_map(|pattern| pattern.exec(trimmed))?;
    let owner = found.str(1);
    let name = re!(r"\.git$", "i").replace(found.str(2), "");
    if name.is_empty() || [".", ".."].contains(&owner) || [".", ".."].contains(&name.as_str()) {
        return None;
    }
    Some(format!("{owner}/{name}"))
}

/// The `url` of `[remote "origin"]` in the checkout's git config; `None` when unreadable or absent.
fn read_origin_url(repo_root: &str) -> Option<String> {
    let git_dir = git_dir_of(repo_root)?;
    let text = fs::sync::read_file_to_string(&path::join(&[&git_common_dir_of(&git_dir), "config"])).ok()?;
    let mut in_origin = false;
    for raw in re!(r"\r?\n").split(&text) {
        let line = str16::trim(raw);
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = re!(r#"^\[\s*([A-Za-z0-9.-]+)(?:\s+"((?:[^"\\]|\\.)*)")?\s*\]"#).exec(line) {
            in_origin = section.str(1).to_lowercase() == "remote" && section.get(2) == Some("origin");
            continue;
        }
        if !in_origin {
            continue;
        }
        let Some(entry) = re!(r"^url\s*=\s*(.*)$", "i").exec(line) else { continue };
        let value = str16::trim(entry.str(1));
        let quoted = value.strip_prefix('"').and_then(|rest| rest.strip_suffix('"'));
        return Some(quoted.unwrap_or(value).to_string());
    }
    None
}

fn message_of(error: &Error) -> &'static str {
    match error.name() {
        "TimeoutError" | "AbortError" => "GitHub did not answer in time",
        _ => "GitHub could not be reached",
    }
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
        let repo = deps.repo_root.as_deref().and_then(read_origin_url).and_then(|origin| github_repo_from_remote_url(&origin));
        let error = cannot_check(repo.as_deref(), deps.commit.as_deref()).err();
        Rc::new(Self {
            branch: deps.branch.clone().unwrap_or_else(|| "main".into()),
            deps,
            repo,
            latest: RefCell::default(),
            behind_by: Cell::new(0),
            checked_at: RefCell::default(),
            error: RefCell::new(error.map(str::to_owned)),
            in_flight: RefCell::default(),
            timer: RefCell::default(),
            aborts: RefCell::new(AbortController::new()),
        })
    }
    /// Check now (in the background), then every interval. Again: nothing.
    pub fn start(self: &Rc<Self>) {
        if self.timer.borrow().is_some() {
            return;
        }
        if self.aborts.borrow().signal().aborted() {
            self.aborts.replace(AbortController::new());
        }
        self.check().detach();
        let service = Rc::downgrade(self);
        let timer = rt::time::set_interval(self.deps.interval_ms.unwrap_or(DEFAULT_INTERVAL_MS), move || {
            if let Some(service) = service.upgrade() {
                service.check().detach();
            }
        });
        self.timer.replace(Some(timer.unref()));
    }
    /// End the checks, aborting the one in flight.
    pub fn stop(&self) {
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        let aborts = self.aborts.borrow().clone();
        aborts.abort();
    }
    /// Compare with the branch head now; callers during a check share it. Never fails: the status carries the error.
    pub fn check(self: &Rc<Self>) -> Promise<()> {
        if let Some(in_flight) = self.in_flight.borrow().as_ref() {
            return in_flight.clone();
        }
        let service = self.clone();
        let check = rt::spawn(async move {
            service.compare().await;
            service.in_flight.replace(None);
        });
        if !check.is_settled() {
            self.in_flight.replace(Some(check.clone()));
        }
        check
    }
    /// The last check and the host updater's last run.
    pub async fn status(&self) -> SelfUpdateStatusResponse {
        let status = SelfUpdateStatusResponse {
            current: self.deps.commit.clone(),
            branch: self.branch.clone(),
            repo: self.repo.clone(),
            latest: self.latest.borrow().clone(),
            behind_by: self.behind_by.get(),
            checked_at: self.checked_at.borrow().clone(),
            error: self.error.borrow().clone(),
            can_update: self.deps.status_path.is_some(),
            run: None,
            request_stalled: false,
        };
        let run = self.read_run().await;
        let request_stalled = self.deps.status_path.is_some() && self.request_age_ms().await > STALLED_REQUEST_MS as f64;
        SelfUpdateStatusResponse { run, request_stalled, ..status }
    }
    /// Ask the host updater to run, by creating the request file. Fails when it cannot be written.
    pub async fn request_update(&self) -> Result<SelfUpdateRequestResult> {
        if self.deps.status_path.is_none() {
            return Ok(SelfUpdateRequestResult::Unavailable);
        }
        if let Some(run) = self.read_run().await.filter(|run| run.state == SelfUpdateRunState::Running) {
            return Ok(SelfUpdateRequestResult::Busy { requested_at: run.started_at });
        }
        let request_path = &self.deps.request_path;
        if self.request_age_ms().await > STALLED_REQUEST_MS as f64 {
            let _ = fs::unlink(request_path).await;
        }
        fs::mkdir(&path::dirname(request_path), MkdirOptions::RECURSIVE).await?;
        let requested_at = date::iso(self.now());
        if let Err(error) = fs::write_file_with(request_path, "", WriteFileOptions::new().flag("wx")).await {
            if error.code() != Some("EEXIST") {
                return Err(error);
            }
            // Pending: the run it starts is the next one, which begins after the request was made.
            let age = self.request_age_ms().await;
            let made = if age < 0.0 { self.now() } else { (self.now() as f64 - age) as i64 };
            return Ok(SelfUpdateRequestResult::Busy { requested_at: date::iso(made) });
        }
        Ok(SelfUpdateRequestResult::Started { requested_at })
    }

    fn now(&self) -> i64 {
        self.deps.now.as_ref().map_or_else(rt::time::now_ms, |now| now())
    }

    /// How long the pending request has waited (ms); -1 when there is none.
    async fn request_age_ms(&self) -> f64 {
        let now = self.now() as f64;
        fs::stat(&self.deps.request_path).await.map_or(-1.0, |stats| now - stats.mtime_ms())
    }

    async fn compare(&self) {
        let (repo, commit) = match cannot_check(self.repo.as_deref(), self.deps.commit.as_deref()) {
            Ok(checked) => checked,
            Err(reason) => {
                self.error.replace(Some(reason.into()));
                return;
            }
        };
        let url = format!("https://api.github.com/repos/{repo}/compare/{}...{commit}", rt::uri::encode_uri_component(&self.branch));
        let signal = AbortSignal::any(&[self.aborts.borrow().signal(), AbortSignal::timeout(CHECK_TIMEOUT_MS)]);
        let failure = match self.ask(url, signal).await {
            Ok(Ok(result)) => {
                self.latest.replace(Some(result.latest));
                self.behind_by.set(result.behind_by);
                self.checked_at.replace(Some(date::now_iso()));
                self.error.replace(None);
                return;
            }
            Ok(Err(failure)) => failure,
            Err(error) => {
                if self.aborts.borrow().signal().aborted() {
                    return;
                }
                message_of(&error).into()
            }
        };
        self.error.replace(Some(failure.clone()));
        let logger = self.deps.logger.clone().unwrap_or_else(rt::console::console);
        logger.warn(&format!("self-update: the update check failed ({failure})"));
    }

    /// GitHub's compare answer, or why it is not one; `Err` when it could not be asked.
    async fn ask(&self, url: String, signal: AbortSignal) -> Result<std::result::Result<Compared, String>> {
        let fetch = self.deps.fetch.clone().unwrap_or_else(global_fetch);
        let headers = [("Accept", "application/vnd.github+json"), ("User-Agent", "orquester-daemon"), ("X-GitHub-Api-Version", "2022-11-28")];
        let response = fetch(url, RequestInit { headers: headers.into(), signal: Some(signal), ..Default::default() }).await?;
        if response.ok() {
            let result = parse_compare(&response.json().await.unwrap_or(Value::Null));
            return Ok(result.ok_or_else(|| "GitHub answered an unexpected response".into()));
        }
        if let Some(body) = response.body() {
            let _ = body.cancel(None).await;
        }
        Ok(Err(match response.status() {
            404 => "GitHub doesn't know this repository or commit (a private repository, or a commit that was never pushed)".into(),
            status @ (403 | 429) => format!("GitHub refused the check ({status}, likely its rate limit); it is retried hourly"),
            status => format!("GitHub answered {status}"),
        }))
    }

    async fn read_run(&self) -> Option<SelfUpdateRun> {
        let text = fs::read_file_to_string(self.deps.status_path.as_deref()?).await.ok()?;
        let run = parse_self_update_run(&json::parse(&text).ok()?)?;
        if run.state == SelfUpdateRunState::Running && self.now() as f64 - date::parse(&run.started_at) > STALE_RUN_MS as f64 {
            return Some(SelfUpdateRun { state: SelfUpdateRunState::Failed, ..run });
        }
        Some(run)
    }
}

/// The repository and the running commit, or why there is nothing to compare.
fn cannot_check<'a>(repo: Option<&'a str>, commit: Option<&'a str>) -> std::result::Result<(&'a str, &'a str), &'static str> {
    let repo = repo.ok_or("This install's origin is not a GitHub repository")?;
    Ok((repo, commit.ok_or("The running commit is unknown")?))
}

struct Compared {
    latest: String,
    behind_by: i64,
}

/// The branch head and how far the running commit is behind it, from a compare answer (base = branch).
fn parse_compare(value: &Value) -> Option<Compared> {
    let latest = value.get("base_commit")?.get("sha")?.as_str().filter(|latest| sha().test(latest))?.to_string();
    if value.get("status")?.as_str()? != "behind" {
        return Some(Compared { latest, behind_by: 0 });
    }
    let behind_by = value.get("behind_by")?.as_f64().filter(|n| rt::num::is_integer(*n) && *n >= 0.0)?;
    Some(Compared { latest, behind_by: behind_by as i64 })
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
