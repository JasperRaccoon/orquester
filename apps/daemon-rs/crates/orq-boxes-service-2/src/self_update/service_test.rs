//! Port of apps/daemon/src/self-update/service.test.ts
use super::*;
use rt::fetch::{Headers, ReadableStream, Response, ResponseInit, UnderlyingSource, fetch_fn};
use rt::fs::FileTime;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::collections::VecDeque;

fn running() -> String {
    "a".repeat(40)
}
fn head() -> String {
    "b".repeat(40)
}
fn from() -> String {
    "c".repeat(40)
}
fn at(iso: &str) -> i64 {
    date::parse_ms(iso).unwrap()
}

fn git_config(url: &str) -> String {
    format!(
        "[core]\n\tbare = false\n[remote \"upstream\"]\n\turl = git@github.com:someone/else.git\n[remote \"origin\"]\n\turl = {url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
    )
}
/// A checkout whose `.git/config` names `origin`.
fn checkout(url: &str) -> TempDir {
    let root = temp_dir("orq-self-update-");
    root.write(".git/config", git_config(url));
    root
}

enum Answer {
    Body(u16, String),
    Fails(Error),
}
fn json_answer(body: Value) -> Answer {
    Answer::Body(200, json::stringify(&body))
}
struct Request {
    url: String,
    headers: Headers,
}
type Requests = Rc<RefCell<Vec<Request>>>;

/// A fetch answering `answers` in turn; records each request.
fn fake_fetch(answers: Vec<Answer>) -> (FetchFn, Requests) {
    let calls = Requests::default();
    let (recorded, answers) = (calls.clone(), RefCell::new(VecDeque::from(answers)));
    let fetch = fetch_fn(move |url, init| {
        recorded.borrow_mut().push(Request { url, headers: Headers::new(init.headers).unwrap() });
        let answer = answers.borrow_mut().pop_front();
        async move {
            match answer {
                None => Err(Error::new("unexpected fetch")),
                Some(Answer::Fails(error)) => Err(error),
                Some(Answer::Body(status, body)) => Response::new(body, ResponseInit { status, ..Default::default() }),
            }
        }
    });
    (fetch, calls)
}

struct Silent;
impl SelfUpdateLogger for Silent {}
#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl SelfUpdateLogger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
}

/// The service, stopped at the end, and the directories it reads.
struct Service {
    service: Rc<SelfUpdateService>,
    _dirs: [TempDir; 2],
}
impl std::ops::Deref for Service {
    type Target = Rc<SelfUpdateService>;
    fn deref(&self) -> &Self::Target {
        &self.service
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        self.service.stop();
    }
}
fn service(change: impl FnOnce(&mut SelfUpdateDeps)) -> Service {
    let (dir, root) = (temp_dir("orq-self-update-"), checkout("git@github.com:JasperRaccoon/orquester.git"));
    let mut deps = SelfUpdateDeps {
        repo_root: Some(root.path().into()),
        commit: Some(running()),
        logger: Some(Rc::new(Silent)),
        now: Some(Rc::new(|| at("2026-11-13T10:30:00Z"))),
        ..SelfUpdateDeps::new(dir.join("daemon/update-request"))
    };
    change(&mut deps);
    Service { service: SelfUpdateService::new(deps), _dirs: [dir, root] }
}
fn with_fetch(fetch: FetchFn) -> Service {
    service(|deps| deps.fetch = Some(fetch))
}

/// reports behind with the count and the branch head
#[rt::test]
async fn reports_behind_with_the_count() {
    let (fetch, calls) = fake_fetch(vec![json_answer(json!({ "status": "behind", "behind_by": 3, "ahead_by": 0, "base_commit": { "sha": head() } }))]);
    let s = with_fetch(fetch);
    s.check().await;
    let status = s.status().await;
    assert_eq!(status.behind_by, 3);
    assert_eq!(status.latest, Some(head()));
    assert_eq!(status.error, None);
    assert_eq!(status.repo.as_deref(), Some("JasperRaccoon/orquester"));
    assert_eq!(status.current, Some(running()));
    assert_eq!(status.branch, "main");
    assert!(status.checked_at.is_some());
    let calls = calls.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, format!("https://api.github.com/repos/JasperRaccoon/orquester/compare/main...{}", running()));
    assert_eq!(calls[0].headers.get("Accept"), Some("application/vnd.github+json"));
    assert_eq!(calls[0].headers.get("User-Agent"), Some("orquester-daemon"));
}

/// ahead, diverged or identical is not out of date
#[rt::test]
async fn ahead_diverged_or_identical_is_current() {
    let (fetch, _) = fake_fetch(vec![
        json_answer(json!({ "status": "ahead", "behind_by": 0, "ahead_by": 2, "base_commit": { "sha": head() } })),
        json_answer(json!({ "status": "diverged", "behind_by": 4, "ahead_by": 1, "base_commit": { "sha": head() } })),
        json_answer(json!({ "status": "identical", "behind_by": 0, "base_commit": { "sha": head() } })),
    ]);
    let s = with_fetch(fetch);
    for _ in 0..3 {
        s.check().await;
        let status = s.status().await;
        assert_eq!(status.behind_by, 0);
        assert_eq!(status.latest, Some(head()));
        assert_eq!(status.error, None);
    }
}

/// a failed check keeps the last result and records the error
#[rt::test]
async fn a_failed_check_keeps_the_last_result() {
    let (fetch, _) = fake_fetch(vec![
        json_answer(json!({ "status": "behind", "behind_by": 3, "base_commit": { "sha": head() } })),
        Answer::Fails(Error::named("TypeError", "fetch failed")),
        Answer::Body(403, r#"{"message":"API rate limit exceeded"}"#.into()),
        Answer::Body(200, "not json".into()),
        json_answer(json!({ "status": "behind", "behind_by": 5, "base_commit": { "sha": head() } })),
    ]);
    let warnings = Rc::new(Warnings::default());
    let logger = warnings.clone();
    let s = service(|deps| {
        deps.fetch = Some(fetch);
        deps.logger = Some(logger);
    });
    s.check().await;
    let checked_at = s.status().await.checked_at;

    for expected in ["reached", "rate limit", "unexpected"] {
        s.check().await;
        let status = s.status().await;
        assert_eq!(status.behind_by, 3);
        assert_eq!(status.latest, Some(head()));
        assert_eq!(status.checked_at, checked_at);
        assert!(status.error.unwrap_or_default().contains(expected), "{expected}");
    }
    assert_eq!(warnings.0.borrow().len(), 3);

    s.check().await;
    let recovered = s.status().await;
    assert_eq!(recovered.behind_by, 5);
    assert_eq!(recovered.error, None);
}

/// an answer that breaks off is a failed check with its own reason, silent once stopped
#[rt::test]
async fn an_answer_that_breaks_off_is_a_failed_check() {
    let stopping = Rc::new(RefCell::new(None::<Rc<SelfUpdateService>>));
    let stopped = stopping.clone();
    let fetch = fetch_fn(move |_, init| {
        let (signal, stopped) = (init.signal.unwrap(), stopped.clone());
        let source = UnderlyingSource::new().high_water_mark(0).pull(move |controller| {
            let timeout = || Error::dom_exception("TimeoutError", "The operation was aborted due to timeout");
            let service = stopped.borrow().clone();
            controller.error(service.map_or_else(timeout, |service| {
                service.stop();
                signal.reason().unwrap()
            }));
            Ok(())
        });
        async move { Response::new(ReadableStream::new(source), ResponseInit::default()) }
    });
    let warnings = Rc::new(Warnings::default());
    let logger = warnings.clone();
    let s = service(|deps| {
        deps.fetch = Some(fetch);
        deps.logger = Some(logger);
    });
    s.check().await;
    assert_eq!(s.status().await.error.as_deref(), Some("GitHub did not answer in time"));
    assert_eq!(warnings.0.borrow().len(), 1);

    stopping.replace(Some(s.service.clone()));
    s.check().await;
    assert_eq!(warnings.0.borrow().len(), 1);
    stopping.replace(None);
}

/// overlapping checks share one request
#[rt::test]
async fn overlapping_checks_share_one_request() {
    let (fetch, calls) = fake_fetch(vec![json_answer(json!({ "status": "behind", "behind_by": 1, "base_commit": { "sha": head() } }))]);
    let s = with_fetch(fetch);
    rt::promise::all_settled([s.check(), s.check()]).await;
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(s.status().await.behind_by, 1);
}

/// no GitHub origin or an unknown commit reports why and never fetches
#[rt::test]
async fn nothing_to_compare_never_fetches() {
    let (fetch, calls) = fake_fetch(vec![]);
    let (gitlab, empty) = (checkout("https://gitlab.com/o/r.git"), temp_dir("orq-self-update-"));
    let services = [
        service(|deps| (deps.fetch, deps.repo_root) = (Some(fetch.clone()), Some(gitlab.path().into()))),
        service(|deps| (deps.fetch, deps.repo_root) = (Some(fetch.clone()), Some(empty.path().into()))),
        service(|deps| (deps.fetch, deps.repo_root) = (Some(fetch.clone()), None)),
        service(|deps| (deps.fetch, deps.commit) = (Some(fetch.clone()), None)),
    ];
    for s in services {
        s.start();
        s.check().await;
        let status = s.status().await;
        assert_eq!(status.behind_by, 0);
        assert_eq!(status.latest, None);
        assert!(status.error.is_some());
    }
    assert!(calls.borrow().is_empty());
}

/// githubRepoFromRemoteUrl reads the GitHub URL forms and rejects others
#[test]
fn github_remote_url_forms() {
    for url in [
        "git@github.com:o/r.git",
        "git@github.com:o/r",
        "https://github.com/o/r.git",
        "https://github.com/o/r",
        "https://user:token@github.com/o/r.git",
        "ssh://git@github.com/o/r.git",
        "ssh://git@github.com/o/r",
    ] {
        assert_eq!(github_repo_from_remote_url(url).as_deref(), Some("o/r"), "{url}");
    }
    for url in [
        "https://gitlab.com/o/r",
        "git@gitlab.com:o/r.git",
        "https://github.com/o/r/tree/main",
        "https://github.com/o",
        "not a url",
        "",
        "https://github.com.evil.com/o/r",
    ] {
        assert_eq!(github_repo_from_remote_url(url), None, "{url}");
    }
}

/// reads origin from the main repository of a linked worktree
#[rt::test]
async fn reads_origin_of_a_linked_worktree() {
    let main = checkout("https://github.com/owner/fork.git");
    main.write(".git/worktrees/wt/commondir", "../..\n");
    let worktree = temp_dir("orq-self-update-");
    worktree.write(".git", format!("gitdir: {}\n", main.join(".git/worktrees/wt")));
    let (fetch, calls) = fake_fetch(vec![json_answer(json!({ "status": "identical", "behind_by": 0, "base_commit": { "sha": head() } }))]);
    let s = service(|deps| (deps.fetch, deps.repo_root) = (Some(fetch), Some(worktree.path().into())));
    s.check().await;
    assert_eq!(s.status().await.repo.as_deref(), Some("owner/fork"));
    assert!(calls.borrow()[0].url.contains("/repos/owner/fork/compare/"));
}

fn set_time(path: &str, ms: i64) {
    fs::sync::utimes(path, FileTime::date(ms), FileTime::date(ms)).unwrap();
}
fn started(requested_at: &str) -> SelfUpdateRequestResult {
    SelfUpdateRequestResult::Started { requested_at: requested_at.into() }
}
fn busy(requested_at: &str) -> SelfUpdateRequestResult {
    SelfUpdateRequestResult::Busy { requested_at: requested_at.into() }
}

/// requestUpdate: unavailable without a status file, busy while running or pending
#[rt::test]
async fn request_update_unavailable_or_busy() {
    let dir = temp_dir("orq-self-update-");
    let request_path = dir.join("daemon/update-request");

    let unavailable = service(|deps| deps.request_path = request_path.clone());
    assert_eq!(unavailable.request_update().await.unwrap(), SelfUpdateRequestResult::Unavailable);
    assert!(!fs::exists(&request_path).await);

    let s = service(|deps| (deps.request_path, deps.status_path) = (request_path.clone(), Some(dir.join("status.json"))));
    dir.write("status.json", json::stringify(&json!({ "state": "running", "from": from(), "startedAt": "2026-11-13T10:00:00Z" })));
    assert_eq!(s.request_update().await.unwrap(), busy("2026-11-13T10:00:00Z"), "follow the running run");
    assert!(!fs::exists(&request_path).await);

    let failed = json!({ "state": "failed", "from": from(), "startedAt": "2026-11-13T10:00:00Z", "finishedAt": "2026-11-13T10:05:00Z", "exitCode": 1 });
    dir.write("status.json", json::stringify(&failed));
    assert_eq!(s.request_update().await.unwrap(), started("2026-11-13T10:30:00.000Z"));
    set_time(&request_path, at("2026-11-13T10:30:00Z"));
    assert_eq!(s.request_update().await.unwrap(), busy("2026-11-13T10:30:00.000Z"), "follow the pending request");
    assert!(!s.status().await.request_stalled);
}

/// a request the host updater never took is reported, and a new request replaces it
#[rt::test]
async fn a_stalled_request_is_replaced() {
    let dir = temp_dir("orq-self-update-");
    let request_path = dir.join("daemon/update-request");
    let now = Rc::new(Cell::new(at("2026-11-13T10:30:00Z")));
    let clock = now.clone();
    let s = service(|deps| {
        deps.request_path = request_path.clone();
        deps.status_path = Some(dir.join("status.json"));
        deps.now = Some(Rc::new(move || clock.get()));
    });
    assert!(matches!(s.request_update().await.unwrap(), SelfUpdateRequestResult::Started { .. }));
    let made = now.get();
    set_time(&request_path, made);

    now.set(now.get() + 60_000);
    assert!(!s.status().await.request_stalled, "still within the updater's pickup time");
    assert_eq!(s.request_update().await.unwrap(), busy(&date::iso(made)));

    now.set(now.get() + 5 * 60_000);
    assert!(s.status().await.request_stalled);
    assert_eq!(s.request_update().await.unwrap(), started(&date::iso(now.get())));
    set_time(&request_path, now.get());
    assert!(!s.status().await.request_stalled, "the new request is fresh");
}

/// status().run is the status file's run, null when missing or garbage
#[rt::test]
async fn status_run_reads_the_status_file() {
    let dir = temp_dir("orq-self-update-");
    let s = service(|deps| deps.status_path = Some(dir.join("status.json")));
    assert_eq!(s.status().await.run, None);
    assert!(s.status().await.can_update);

    let reverted = json!({ "state": "reverted", "from": from(), "startedAt": "2026-11-13T10:00:00Z", "finishedAt": "2026-11-13T10:05:00Z", "exitCode": 3, "extra": 1 });
    dir.write("status.json", json::stringify(&reverted));
    let run = SelfUpdateRun {
        state: SelfUpdateRunState::Reverted,
        from: Some(from()),
        started_at: "2026-11-13T10:00:00Z".into(),
        finished_at: Some("2026-11-13T10:05:00Z".into()),
        exit_code: Some(3),
        waiting_for_build: false,
    };
    assert_eq!(s.status().await.run, Some(run));

    for garbage in ["{not json", r#"{"state":"exploded","startedAt":"x"}"#, "[]"] {
        dir.write("status.json", garbage);
        assert_eq!(s.status().await.run, None);
    }

    // Cut off without an outcome (a reboot mid-run): failed, and no longer blocking a new request.
    dir.write("status.json", json::stringify(&json!({ "state": "running", "from": from(), "startedAt": "2026-11-13T07:00:00Z" })));
    assert_eq!(s.status().await.run.map(|run| run.state), Some(SelfUpdateRunState::Failed));
    assert_eq!(s.request_update().await.unwrap(), started("2026-11-13T10:30:00.000Z"));

    let without = service(|_| {});
    assert!(!without.status().await.can_update);
    assert_eq!(without.status().await.run, None);
}
