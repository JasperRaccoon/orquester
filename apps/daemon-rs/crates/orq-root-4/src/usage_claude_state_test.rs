//! Port of apps/daemon/src/usage-claude-state.test.ts
//!
//! The Claude usage source's endpoint budget and persisted state: one request per account per window, a `Retry-After` and the last
//! reading that survive a restart, and live readings (off a chat thread's model responses) that make a poll unnecessary.
use crate::usage_sources::{
    ClaudeLiveUsage, ClaudeSourceOptions, ClaudeSourceState, ClaudeUsageRecord, ClaudeUsageSource, ClaudeUsageStateStore, claude_live_usage_from_windows,
    create_claude_source,
};
use crate::usage_state::UsageStateFile;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentUsage, ProviderUsageWindow, ProviderUsageWindowKind, ScopedUsageWindow, UsageLastKnown, UsageWindow};
use rt::fetch::{FetchOverrideGuard, Response, ResponseInit, fetch_fn, override_fetch};
use rt::fs::{RmOptions, sync};
use rt::json::Value;
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, date, json};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

const MIN: i64 = 60_000;
const DAY: i64 = 24 * 60 * MIN;
fn start() -> i64 {
    date::parse_ms("2026-09-28T14:00:00Z").unwrap()
}

fn claude_home() -> TempDir {
    let home = temp_dir("usage-state-");
    write_creds(&home, json!({ "accessToken": "tok", "expiresAt": start() + 2 * DAY, "subscriptionType": "max" }));
    home
}
fn write_creds(home: &TempDir, oauth: Value) {
    home.write(".credentials.json", json!({ "claudeAiOauth": oauth }).to_string());
}

/// One answer of the usage endpoint.
struct Answer {
    status: u16,
    body: Value,
    retry_after: Option<&'static str>,
    /// Resolved once the request is made, and what the answer then waits for.
    held: Option<(Deferred<()>, Deferred<()>)>,
}
fn ok(body: Value) -> Answer {
    Answer { status: 200, body, retry_after: None, held: None }
}
fn limited(retry_after: &'static str) -> Answer {
    Answer { status: 429, body: json!({}), retry_after: Some(retry_after), held: None }
}
struct Endpoint {
    calls: Rc<Cell<usize>>,
    _fetch: FetchOverrideGuard,
}
/// The endpoint gives `answers` in order, then a 500 each time.
fn endpoint(answers: impl IntoIterator<Item = Answer>) -> Endpoint {
    let (calls, answers) = (Rc::new(Cell::new(0)), RefCell::new(answers.into_iter().collect::<VecDeque<_>>()));
    let count = calls.clone();
    let fetch = override_fetch(fetch_fn(move |_, _| {
        count.set(count.get() + 1);
        let answer = answers.borrow_mut().pop_front().unwrap_or(Answer { status: 500, body: json!({}), retry_after: None, held: None });
        let headers: Vec<_> = answer.retry_after.iter().map(|after| ("retry-after", *after)).collect();
        let response = Response::new(answer.body.to_string(), ResponseInit { status: answer.status, headers: headers.into(), ..Default::default() });
        async move {
            if let Some((asked, release)) = answer.held {
                asked.resolve(());
                release.promise().await;
            }
            response
        }
    }));
    Endpoint { calls, _fetch: fetch }
}
fn usage_body(session: i64, weekly: i64) -> Value {
    json!({
        "five_hour": { "utilization": session, "resets_at": date::iso(start() + 3 * 60 * MIN) },
        "seven_day": { "utilization": weekly, "resets_at": date::iso(start() + 5 * DAY) }
    })
}
fn scoped(percent: i64, resets_at: i64) -> Value {
    json!([{ "kind": "weekly_scoped", "percent": percent, "resets_at": date::iso(resets_at), "scope": { "model": { "display_name": "Fable" } } }])
}

/// `new Map()` as the store.
#[derive(Default)]
struct Records(RefCell<IndexMap<String, ClaudeUsageRecord>>);
impl ClaudeUsageStateStore for Records {
    fn get(&self, key: &str) -> Option<ClaudeUsageRecord> {
        self.0.borrow().get(key).cloned()
    }
    fn set(&self, key: &str, record: ClaudeUsageRecord) {
        self.0.borrow_mut().insert(key.to_owned(), record);
    }
}

fn source(home: &TempDir, clock: &Rc<Cell<i64>>, state: Option<ClaudeSourceState>) -> Rc<ClaudeUsageSource> {
    let clock = clock.clone();
    create_claude_source(ClaudeSourceOptions {
        userhome: home.path().into(),
        claude_home: Some(home.path().into()),
        now: Rc::new(move || clock.get()),
        logger: None,
        state,
    })
}
/// What a source made by a daemon that starts at `now` reads first.
async fn restarted(home: &TempDir, now: i64, store: &Rc<impl ClaudeUsageStateStore + 'static>) -> Option<AgentUsage> {
    let state = ClaudeSourceState { store: store.clone(), key: "claude:a".into() };
    source(home, &Rc::new(Cell::new(now)), Some(state)).read().await.unwrap()
}
fn percent(window: &Option<UsageWindow>) -> Option<f64> {
    window.as_ref().map(|window| window.percent)
}
fn window(percent: f64, resets_at: Option<&str>, minutes: f64) -> UsageWindow {
    UsageWindow { percent, resets_at: resets_at.map(str::to_owned), window_minutes: Some(minutes), ..Default::default() }
}

/// asks the endpoint at most once per window, even with nothing to show
#[rt::test]
async fn one_request_per_window() {
    let home = claude_home();
    let clock = Rc::new(Cell::new(start()));
    let api = endpoint([limited("10"), ok(usage_body(4, 20))]);
    let source = source(&home, &clock, None);

    let first = source.read().await.unwrap().unwrap();
    assert_eq!(first.session, None);
    assert!(first.stale);
    // A burst of recomputes (the transcript watcher's nudges) inside the window asks nothing.
    for offset in [5_000, MIN, 4 * MIN] {
        clock.set(start() + offset);
        source.read().await.unwrap();
    }
    assert_eq!(api.calls.get(), 1, "a Retry-After shorter than the window is floored at the window");
    clock.set(start() + 5 * MIN);
    let fresh = source.read().await.unwrap().unwrap();
    assert_eq!(api.calls.get(), 2);
    assert_eq!(percent(&fresh.session), Some(4.0));
    assert!(!fresh.stale);
    // A good reading is served, not re-asked, for the next window.
    clock.set(clock.get() + 2 * MIN);
    assert!(!source.read().await.unwrap().unwrap().stale);
    assert_eq!(api.calls.get(), 2);
}

/// a restart keeps the last reading and waits out the window the previous process opened
#[rt::test]
async fn a_restart_keeps_the_reading_and_the_window() {
    let home = claude_home();
    let store = Rc::new(Records::default());
    let api = endpoint([ok(usage_body(10, 90)), ok(usage_body(11, 91))]);
    assert_eq!(percent(&restarted(&home, start(), &store).await.unwrap().weekly), Some(90.0));
    // The daemon restarts two minutes later: the new source shows the numbers at once, asks nothing.
    let usage = restarted(&home, start() + 2 * MIN, &store).await.unwrap();
    assert_eq!(percent(&usage.weekly), Some(90.0));
    assert!(!usage.stale);
    assert_eq!(api.calls.get(), 1);
    // Past the window it asks again.
    assert_eq!(percent(&restarted(&home, start() + 6 * MIN, &store).await.unwrap().weekly), Some(91.0));
    assert_eq!(api.calls.get(), 2);
}

/// expired or cleared credentials keep historical quotas across restarts and recover on login
#[rt::test]
async fn historical_quotas_outlive_the_credentials() {
    let home = claude_home();
    let file = home.join("usage-state.json");
    let store = UsageStateFile::new(&file, None);
    let mut body = usage_body(37, 98);
    body["limits"] = scoped(42, start() + DAY);
    let api = endpoint([ok(body), ok(json!({ "five_hour": { "utilization": 2 }, "seven_day": { "utilization": 3 } }))]);
    let fresh = restarted(&home, start(), &store).await.unwrap();
    assert_eq!(fresh.last_known, None);
    store.flush().await;
    let reloaded = UsageStateFile::new(&file, None);
    reloaded.load().await;
    let later = start() + 10 * DAY;
    let expired = restarted(&home, later, &reloaded).await.unwrap();
    // The windows' fixed lengths (5h, 7d) survive the restart with them.
    let expected = Some(UsageLastKnown {
        session: Some(window(37.0, Some("2026-09-28T17:00:00.000Z"), 300.0)),
        weekly: Some(window(98.0, Some("2026-10-03T14:00:00.000Z"), 10080.0)),
        scoped_windows: Some(vec![ScopedUsageWindow { label: "Fable".into(), window: window(42.0, Some("2026-09-29T14:00:00.000Z"), 10080.0) }]),
        as_of: Some("2026-09-28T14:00:00.000Z".into()),
    });
    assert_eq!(expired.last_known, expected);
    assert_eq!(expired.weekly, None, "historical quotas are not used as current limits");
    assert!(expired.stale);
    assert_eq!(api.calls.get(), 1);

    write_creds(&home, json!({ "accessToken": "", "refreshToken": "", "expiresAt": 0, "refreshTokenExpiresAt": start() }));
    let cleared = restarted(&home, later, &reloaded).await.unwrap();
    assert!(cleared.available);
    assert_eq!(cleared.needs_reauth, Some(true));
    assert_eq!(cleared.last_known, expected);

    sync::rm(&home.join(".credentials.json"), RmOptions::default()).unwrap();
    assert_eq!(restarted(&home, later, &reloaded).await.unwrap().last_known, expected);

    write_creds(&home, json!({ "accessToken": "renewed", "expiresAt": later + 60 * MIN }));
    let recovered = restarted(&home, later, &reloaded).await.unwrap();
    assert!(!recovered.stale);
    assert_eq!(recovered.needs_reauth, Some(false));
    assert_eq!(recovered.last_known, None);
    assert_eq!(recovered.as_of, Some(date::iso(later)));
    assert_eq!(api.calls.get(), 2);
    reloaded.flush().await;
}

/// another login in the same home starts without the previous one's reading and backoff
#[rt::test]
async fn another_login_starts_without_the_previous_reading() {
    let home = claude_home();
    let store = Rc::new(Records::default());
    let sign_in = |account: &str| {
        home.write(".claude.json", json!({ "oauthAccount": { "accountUuid": account, "organizationUuid": "o-1" } }).to_string());
    };
    let api = endpoint([ok(usage_body(10, 90)), limited("1800"), ok(usage_body(1, 2))]);
    let weekly = async |at: i64| percent(&restarted(&home, start() + at, &store).await.unwrap().weekly);

    // A login the home does not name yet is not a change once it does.
    weekly(0).await;
    sign_in("u-1");
    assert_eq!(weekly(MIN).await, Some(90.0));
    assert_eq!(weekly(6 * MIN).await, Some(90.0));
    assert_eq!(api.calls.get(), 2);

    sign_in("u-2");
    assert_eq!(weekly(7 * MIN).await, Some(2.0));
    assert_eq!(api.calls.get(), 3);
    // Signed out: the last reading stays.
    home.write(".claude.json", "{}");
    assert_eq!(weekly(8 * MIN).await, Some(2.0));
}

/// an answer that arrives after another login signed in is not taken for that login's
#[rt::test]
async fn an_answer_for_the_previous_login_is_dropped() {
    let home = claude_home();
    let sign_in = |account: &str| {
        home.write(".claude.json", json!({ "oauthAccount": { "accountUuid": account } }).to_string());
    };
    let (asked, release) = (Deferred::new(), Deferred::new());
    let _api = endpoint([Answer { held: Some((asked.clone(), release.clone())), ..ok(usage_body(10, 90)) }, ok(usage_body(1, 2))]);
    let source = source(&home, &Rc::new(Cell::new(start())), None);
    sign_in("u-1");
    let reading = source.clone();
    let first = rt::spawn(async move { reading.read().await.unwrap() });
    asked.promise().await;
    sign_in("u-2");
    assert_eq!(percent(&source.read().await.unwrap().unwrap().weekly), Some(2.0));
    release.resolve(());
    first.await;
    assert_eq!(percent(&source.read().await.unwrap().unwrap().weekly), Some(2.0));
}

/// a 429's Retry-After survives a restart and the last reading is served greyed meanwhile
#[rt::test]
async fn a_retry_after_survives_a_restart() {
    let home = claude_home();
    let store = Rc::new(Records::default());
    let api = endpoint([ok(usage_body(10, 50)), limited("1800"), ok(usage_body(12, 52))]);
    restarted(&home, start(), &store).await;
    let greyed = restarted(&home, start() + 6 * MIN, &store).await.unwrap();
    assert_eq!(api.calls.get(), 2);
    assert!(greyed.stale, "a failed refresh greys the reading");
    assert_eq!(percent(&greyed.weekly), Some(50.0));
    // Restarted 20 minutes later: still inside the 30-minute Retry-After.
    restarted(&home, start() + 26 * MIN, &store).await;
    assert_eq!(api.calls.get(), 2);
    assert_eq!(percent(&restarted(&home, start() + 37 * MIN, &store).await.unwrap().weekly), Some(52.0));
    assert_eq!(api.calls.get(), 3);
}

/// a live reading replaces the account windows, keeps the scoped ones, and skips the poll
#[rt::test]
async fn a_live_reading_skips_the_poll() {
    let home = claude_home();
    let clock = Rc::new(Cell::new(start()));
    let mut body = usage_body(10, 50);
    body["limits"] = scoped(30, start() + 2 * DAY);
    let api = endpoint([ok(body), ok(usage_body(99, 99))]);
    let source = source(&home, &clock, None);
    source.read().await.unwrap();
    let live = |percent| Some(Some(UsageWindow { percent, ..Default::default() }));

    clock.set(start() + 4 * MIN);
    assert!(source.ingest_live(ClaudeLiveUsage { session: live(14.0), weekly: live(52.0), observed_at: clock.get() }));
    // Older than what is held: ignored.
    assert!(!source.ingest_live(ClaudeLiveUsage { session: live(1.0), weekly: None, observed_at: start() - MIN }));
    // Past the endpoint's window, but the live reading is 2 minutes old.
    clock.set(start() + 6 * MIN);
    let served = source.read().await.unwrap().unwrap();
    assert_eq!(api.calls.get(), 1, "a fresh live reading makes the poll pointless");
    assert_eq!((percent(&served.session), percent(&served.weekly)), (Some(14.0), Some(52.0)));
    assert_eq!(served.scoped_windows.unwrap()[0].window.percent, 30.0);
    assert_eq!(served.as_of, Some(date::iso(start() + 4 * MIN)));
    assert_eq!(served.plan.as_deref(), Some("Max"));
    // Once the live feed goes quiet the endpoint is asked again.
    clock.set(start() + 10 * MIN);
    assert_eq!(percent(&source.read().await.unwrap().unwrap().session), Some(99.0));
    assert_eq!(api.calls.get(), 2);
}

/// a live reading on an account with no reading yet stands on its own
#[rt::test]
async fn a_live_reading_stands_on_its_own() {
    let home = claude_home();
    let api = endpoint([]);
    let source = source(&home, &Rc::new(Cell::new(start())), None);
    let live = |percent| Some(Some(UsageWindow { percent, ..Default::default() }));
    source.ingest_live(ClaudeLiveUsage { session: live(3.0), weekly: live(16.0), observed_at: start() });
    let served = source.read().await.unwrap().unwrap();
    assert_eq!(api.calls.get(), 0);
    assert!(served.available && !served.stale);
    assert_eq!(percent(&served.weekly), Some(16.0));
}

/// a stamp from the future (the clock moved back) does not block the endpoint
#[rt::test]
async fn a_stamp_from_the_future_does_not_block() {
    let home = claude_home();
    let store = Rc::new(Records::default());
    store.set(
        "claude:a",
        ClaudeUsageRecord { last_good: None, last_fetch_at: start() + 60 * MIN, retry_at: (start() + 100 * DAY) as f64, ..Default::default() },
    );
    let _api = endpoint([ok(usage_body(5, 6))]);
    assert_eq!(percent(&restarted(&home, start(), &store).await.unwrap().session), Some(5.0));
}

/// A stored stamp off the end of the clock (the file holds any number) is one long passed.
#[rt::test]
async fn a_stamp_off_the_clock_does_not_block() {
    let home = claude_home();
    let store = Rc::new(Records::default());
    store.set("claude:a", ClaudeUsageRecord { last_fetch_at: i64::MIN, live_at: i64::MIN, ..Default::default() });
    let _api = endpoint([ok(usage_body(5, 6))]);
    assert_eq!(percent(&restarted(&home, start(), &store).await.unwrap().session), Some(5.0));
}

/// UsageStateFile round-trips, drops what does not parse and moves a corrupt file aside
#[rt::test]
async fn the_state_file_round_trips() {
    let dir = temp_dir("usage-state-file-");
    let file = dir.join("daemon/usage-state.json");
    sync::mkdir(&dir.join("daemon"), Default::default()).unwrap();

    let written = UsageStateFile::new(&file, None);
    written.load().await; // ENOENT: starts empty
    let record = ClaudeUsageRecord {
        last_good: Some(AgentUsage {
            id: "claude".into(),
            available: true,
            stale: false,
            plan: Some("Max 20x".into()),
            session: Some(UsageWindow { percent: 4.0, resets_at: Some("2026-09-28T18:00:00.000Z".into()), ..Default::default() }),
            as_of: Some("2026-09-28T14:00:00.000Z".into()),
            ..Default::default()
        }),
        last_fetch_at: start(),
        retry_at: 0.0,
        live_at: start(),
        failed: false,
        account: Some("u-1/o-1".into()),
    };
    written.set("claude:/a", record.clone());
    written.flush().await;
    assert_eq!(json::parse(&sync::read_file_to_string(&file).unwrap()).unwrap()["version"], 1);

    let read = UsageStateFile::new(&file, None);
    read.load().await;
    assert_eq!(read.get("claude:/a"), Some(record.clone()));

    let sources = json!({
        "good": json::to_value(&record), "bad": "x", "empty": null, "noUsage": { "lastGood": { "id": "codex" }, "lastFetchAt": 5 }
    });
    sync::write_file(&file, json!({ "version": 1, "sources": sources }).to_string()).unwrap();
    let tolerant = UsageStateFile::new(&file, None);
    tolerant.load().await;
    assert_eq!(tolerant.get("good"), Some(record));
    assert_eq!(tolerant.get("bad"), None);
    assert_eq!(tolerant.get("empty"), None);
    assert_eq!(tolerant.get("noUsage"), Some(ClaudeUsageRecord { last_fetch_at: 5, ..Default::default() }));

    sync::write_file(&file, "{not json").unwrap();
    let corrupt = UsageStateFile::new(&file, Some(rt::console::silent()));
    corrupt.load().await;
    assert_eq!(corrupt.get("good"), None);
    assert!(sync::readdir(&dir.join("daemon")).unwrap().iter().any(|name| name.starts_with("usage-state.json.corrupt-")));
}

/// a thread's live windows become the account's session and weekly readings
#[test]
fn live_windows_become_account_readings() {
    let provider = |id: &str, used_percent: f64, resets_at: Option<&str>| ProviderUsageWindow {
        id: id.into(),
        kind: ProviderUsageWindowKind::Session,
        label: id.into(),
        used_percent,
        resets_at: resets_at.map(str::to_owned),
        window_duration_mins: None,
        origin: rt::Origin::new(),
    };
    let at = "2026-09-28T14:00:00.000Z";
    let reset = "2026-09-28T18:00:00.000Z";
    let windows = [provider("session", 4.0, Some(reset)), provider("weekly_all", 116.0, None), provider("scoped:fable", 30.0, None)];
    let expected = ClaudeLiveUsage {
        session: Some(Some(window(4.0, Some(reset), 300.0))),
        weekly: Some(Some(window(100.0, None, 10080.0))),
        observed_at: start(),
    };
    assert_eq!(claude_live_usage_from_windows(&windows, at), Some(expected));
    // Only the session window: the weekly one is left as it was (absent, not null).
    let session = [provider("session", 1.0, None)];
    assert_eq!(claude_live_usage_from_windows(&session, at).unwrap().weekly, None);
    assert_eq!(claude_live_usage_from_windows(&[provider("scoped:fable", 1.0, None)], at), None);
    assert_eq!(claude_live_usage_from_windows(&session, "not a time"), None);
}
