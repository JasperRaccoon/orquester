//! Port of apps/daemon/src/usage-history.test.ts. (The installed prices are per thread, and so is each test: no `afterEach`.)
use super::*;
use orq_api_5::api_pkg::UsageModelRates;
use orq_config_3::config_pkg::USAGE_HISTORY_VERSION;
use orq_root_1::usage_pricing::{UsagePricingConfig, set_usage_pricing_config};
use rt::fs::{MkdirOptions, RmOptions};
use rt::testing::{TempDir, temp_dir};
use rt::time::advance;
use serde_json::json;

const M: i64 = 1_000_000;

fn at(iso: &str) -> i64 {
    date::parse_ms(iso).unwrap()
}
fn now() -> i64 {
    at("2026-11-02T20:30:00Z")
}
fn hour_of(iso: &str) -> i64 {
    at(iso).div_euclid(HOUR_MS)
}
fn rec() -> UsageRecord {
    UsageRecord {
        source: UsageHistoryScope::Transcripts,
        agent: "claude".into(),
        model: "claude-opus-5-5".into(),
        hour: hour_of("2026-11-02T10:00:00Z"),
        session: Some("s1".into()),
        speed: UsageSpeed::Standard,
        input: 100,
        output: 10,
        requests: 1,
        ..Default::default()
    }
}
fn session(id: &str) -> Option<String> {
    Some(id.to_owned())
}

/// A scanner stand-in: whatever records it holds right now, and how often they were read.
struct FakeSource {
    records: RefCell<Rc<Vec<UsageRecord>>>,
    reads: Cell<usize>,
}
impl FakeSource {
    fn set(&self, records: Vec<UsageRecord>) {
        self.records.replace(Rc::new(records));
    }
}
impl UsageRecordSource for FakeSource {
    fn history_records(&self) -> Option<Rc<Vec<UsageRecord>>> {
        self.reads.set(self.reads.get() + 1);
        Some(self.records.borrow().clone())
    }
}
fn source(records: Vec<UsageRecord>) -> Rc<FakeSource> {
    Rc::new(FakeSource { records: RefCell::new(Rc::new(records)), reads: Cell::new(0) })
}

struct World {
    dir: TempDir,
    path: String,
    now: Rc<Cell<i64>>,
    workspaces_dir: Rc<RefCell<String>>,
}
impl World {
    fn new() -> Self {
        let dir = temp_dir("orq-usage-history-");
        let (path, root) = (dir.join("usage-history.json"), dir.join("workspaces"));
        Self { dir, path, now: Rc::new(Cell::new(now())), workspaces_dir: Rc::new(RefCell::new(root)) }
    }
    fn make(&self) -> Rc<UsageHistory> {
        let (clock, root) = (self.now.clone(), self.workspaces_dir.clone());
        UsageHistory::new(UsageHistoryOptions {
            path: self.path.clone(),
            workspaces_dir: Rc::new(move || root.borrow().clone()),
            now: Some(Rc::new(move || clock.get())),
            logger: None,
        })
    }
    fn saved(&self) -> Value {
        json::parse(&sync::read_file_to_string(&self.path).unwrap()).unwrap()
    }
    fn tick(&self, ms: i64) {
        self.now.set(self.now.get() + ms);
    }
}
fn query(history: &Rc<UsageHistory>, range: &str, zone: &str) -> UsageHistoryResponse {
    let range = parse_usage_history_range(Some(range)).unwrap();
    history.query(&UsageHistoryQuery { range, time_zone: Some(zone.to_owned()), scanning: false })
}
fn period_of<'a>(answer: &'a UsageHistoryResponse, bucket: &UsageHistoryBucket) -> &'a str {
    &answer.periods[bucket.period as usize]
}

/// the ledger keeps a deleted transcript's hours, keeps a bucket's high-water by requests and unions its sessions
#[rt::test]
async fn keeps_deleted_hours_and_the_high_water() {
    let history = World::new().make();
    let scanner = source(vec![
        UsageRecord { session: session("a"), requests: 3, input: 300, ..rec() },
        UsageRecord { hour: hour_of("2026-11-01T10:00:00Z"), session: session("old"), input: 50, ..rec() },
    ]);
    assert!(history.ingest(scanner.clone()));

    // The older transcript is gone and the newer one was partly rewritten (fewer requests): both stay.
    scanner.set(vec![UsageRecord { session: session("b"), requests: 2, input: 200, ..rec() }]);
    history.ingest(scanner.clone());
    let answer = query(&history, "7d", "UTC");
    let buckets: Vec<_> = answer.buckets.iter().map(|b| (period_of(&answer, b), b.requests, b.tokens.input)).collect();
    assert_eq!(buckets, [("2026-11-01", 1, 50), ("2026-11-02", 3, 300)]);
    assert_eq!(answer.sessions.total, 3);

    // As many requests or more live: the live bucket wins.
    scanner.set(vec![UsageRecord { session: session("b"), requests: 4, input: 410, ..rec() }]);
    history.ingest(scanner);
    let answer = query(&history, "1d", "UTC");
    let buckets: Vec<_> = answer.buckets.iter().map(|b| (b.requests, b.tokens.input)).collect();
    assert_eq!(buckets, [(4, 410)]);
    assert_eq!(answer.sessions.by_agent["claude"], 2);
}

/// buckets older than 120 days are dropped
#[rt::test]
async fn old_buckets_are_dropped() {
    let w = World::new();
    let history = w.make();
    let now_hour = now().div_euclid(HOUR_MS);
    let at_hour = |hour: i64| UsageRecord { hour, ..rec() };
    history.ingest(source(vec![at_hour(now_hour - 121 * 24), at_hour(now_hour - 119 * 24), at_hour(now_hour - 24)]));
    let oldest = || query(&history, "1d", "UTC").sources.into_iter().find(|s| s.agent == "claude").unwrap().oldest_at;
    assert_eq!(oldest(), Some(date::iso((now_hour - 119 * 24) * HOUR_MS)));
    w.tick(2 * 24 * HOUR_MS);
    history.ingest(source(vec![]));
    assert_eq!(oldest(), Some(date::iso((now_hour - 24) * HOUR_MS)));
}

/// the ledger survives a restart, keeping fields a newer writer added
#[rt::test]
async fn survives_a_restart_keeping_newer_fields() {
    let w = World::new();
    let hour = hour_of("2026-11-02T09:00:00Z");
    // A speed this version doesn't know: the row is a newer writer's, kept as is.
    let newer_row = json!(["transcripts", "claude", "claude-opus-5", "turbo", hour, null, 1, 1, 1, 0, 1, 0, 1, 0, 0, [1]]);
    let file = json!({
        "version": 2,
        "recordedSince": "2026-10-01T00:00:00.000Z",
        "note": "kept",
        "sessions": ["x", "y"],
        "buckets": [
            ["transcripts", "codex", "gpt-5.5", "fast", hour, null, 1, 2, 3, 1, 5, 1, 2, 0, 0, [0, 1], "future-column"],
            newer_row,
            ["transcripts", "codex", "broken"],
        ],
    });
    sync::write_file(&w.path, json::stringify(&file)).unwrap();
    let first = w.make();
    first.load().await;
    first.ingest(source(vec![UsageRecord { session: session("z"), ..rec() }]));
    first.flush().await;
    assert_eq!(sync::stat(&w.path).unwrap().mode & 0o777, 0o600);
    let saved = w.saved();
    assert_eq!(saved["note"], "kept");
    let rows = saved["buckets"].as_array().unwrap();
    assert_eq!(*rows.iter().find(|row| row[1] == "codex").unwrap().as_array().unwrap().last().unwrap(), "future-column");
    assert_eq!(rows.iter().filter(|row| row[3] == "turbo").collect::<Vec<_>>(), [&newer_row]);
    assert_eq!(saved["sessions"][1], "y");

    let second = w.make();
    second.load().await;
    let answer = query(&second, "7d", "Europe/Berlin");
    assert_eq!(answer, query(&first, "7d", "Europe/Berlin"));
    assert_eq!(answer.recorded_since.as_deref(), Some("2026-10-01T00:00:00.000Z"));
    assert_eq!(answer.sessions.total, 3);
    let codex = answer.buckets.iter().find(|b| b.agent == "codex").unwrap();
    assert_eq!(codex.tokens, UsageTokenTotals { input: 1, cache_read: 2, cache_write: 3, cache_write1h: 1, output: 5, reasoning: 1 });
}

/// a corrupt ledger is moved aside, and a newer version is kept as a backup the ledger never overwrites
#[rt::test]
async fn a_corrupt_or_newer_ledger_is_moved_aside() {
    let w = World::new();
    sync::write_file(&w.path, "{not json").unwrap();
    let from_corrupt = w.make();
    from_corrupt.load().await;
    assert!(query(&from_corrupt, "7d", "").buckets.is_empty());
    assert!(sync::readdir(&w.dir).unwrap().iter().any(|name| name.starts_with("usage-history.json.corrupt-")));

    let newer = r#"{"version":3,"buckets":"whatever"}"#;
    sync::write_file(&w.path, newer).unwrap();
    let from_newer = w.make();
    from_newer.load().await;
    assert_eq!(query(&from_newer, "7d", "").recorded_since, None);
    from_newer.ingest(source(vec![rec()]));
    from_newer.flush().await;
    assert_eq!(w.saved()["version"], USAGE_HISTORY_VERSION);

    // The newer daemon runs again, then this one: its second file is backed up beside the first.
    let newer_again = r#"{"version":3,"buckets":"later"}"#;
    sync::write_file(&w.path, newer_again).unwrap();
    w.make().load().await;
    let mut names = sync::readdir(&w.dir).unwrap();
    names.retain(|name| name.starts_with("usage-history.json.v3.") && name.ends_with(".bak"));
    let mut backups: Vec<_> = names.iter().map(|name| sync::read_file_to_string(&w.dir.join(name)).unwrap()).collect();
    backups.sort();
    assert_eq!(backups, [newer_again, newer]);
}

/// a ledger that can't be read is never overwritten
#[rt::test]
async fn an_unreadable_ledger_is_never_overwritten() {
    let w = World::new();
    // A link to itself reads as ELOOP: unreadable as EACCES or EIO would be, whoever runs the test.
    sync::symlink(&w.path, &w.path).unwrap();
    let history = w.make();
    history.load().await;
    history.ingest(source(vec![rec()]));
    history.flush().await;
    assert!(sync::lstat(&w.path).unwrap().is_symbolic_link());
}

/// changes are written at most once a minute, and only when something changed
#[rt::test(paused)]
async fn changes_are_written_at_most_once_a_minute() {
    let w = World::new();
    let history = w.make();
    let scanner = source(vec![UsageRecord { input: 1, ..rec() }]);
    let saved_input = || w.saved()["buckets"][0][6].as_i64();

    history.ingest(scanner.clone());
    advance(0).await;
    history.flush().await;
    assert_eq!(saved_input(), Some(1));

    scanner.set(vec![UsageRecord { input: 2, ..rec() }]);
    history.ingest(scanner.clone());
    w.tick(30_000);
    advance(30_000).await;
    assert_eq!(saved_input(), Some(1));
    w.tick(30_000);
    advance(30_000).await;
    history.flush().await;
    assert_eq!(saved_input(), Some(2));

    sync::rm(&w.path, RmOptions::default()).unwrap();
    history.ingest(scanner);
    w.tick(60_000);
    advance(60_000).await;
    history.flush().await;
    assert_eq!(sync::read_file(&w.path).unwrap_err().code(), Some("ENOENT"));
}

/// a source's first scan is merged at once, later scans at most every five minutes or when the ledger is read or flushed
#[rt::test(paused)]
async fn later_scans_are_merged_every_five_minutes() {
    let w = World::new();
    let history = w.make();
    let scanner = source(vec![UsageRecord { input: 1, ..rec() }]);

    history.scanned(scanner.clone());
    assert_eq!(scanner.reads.get(), 1);
    assert!(history.has_ingested(&*scanner));

    scanner.set(vec![UsageRecord { input: 2, ..rec() }]);
    history.scanned(scanner.clone());
    history.scanned(scanner.clone());
    w.tick(60_000);
    advance(60_000).await;
    assert_eq!(scanner.reads.get(), 1, "two scans within the interval are not merged yet");
    w.tick(4 * 60_000);
    advance(4 * 60_000).await;
    assert_eq!(scanner.reads.get(), 2, "and then once");

    scanner.set(vec![UsageRecord { input: 3, ..rec() }]);
    history.scanned(scanner.clone());
    assert_eq!(query(&history, "1d", "UTC").buckets[0].tokens.input, 3, "a reader merges the deferred scan first");
    assert_eq!(scanner.reads.get(), 3);

    scanner.set(vec![UsageRecord { input: 4, ..rec() }]);
    history.scanned(scanner.clone());
    history.flush().await;
    assert_eq!(scanner.reads.get(), 4);
    assert_eq!(w.saved()["buckets"][0][6], 4);
}

/// days are the zone's calendar days across a DST change and at a quarter-hour offset; 24h is the last 24 UTC hours
#[rt::test]
async fn days_are_the_zones_calendar_days() {
    let history = World::new().make();
    let record = |iso: &str, id: &str| UsageRecord { hour: hour_of(iso), session: session(id), ..rec() };
    history.ingest(source(vec![
        record("2026-11-01T06:00:00Z", "la-oct31"),      // 23:00 PDT Oct 31
        record("2026-11-01T07:00:00Z", "la-nov1-start"), // 00:00 PDT Nov 1
        record("2026-11-02T07:00:00Z", "la-nov1-end"),   // 23:00 PST Nov 1 (the day had 25 hours)
        record("2026-11-02T08:00:00Z", "la-nov2"),       // 00:00 PST Nov 2
        record("2026-11-02T18:00:00Z", "ktm-nov2"),      // 23:45 Nov 2 in Kathmandu
        record("2026-11-02T19:00:00Z", "ktm-nov3"),      // 00:45 Nov 3 in Kathmandu
        record("2026-11-01T20:00:00Z", "utc-25h-ago"),
        record("2026-11-02T20:00:00Z", "utc-this-hour"),
    ]));
    let period_requests = |answer: &UsageHistoryResponse| {
        let mut out: IndexMap<String, i64> = IndexMap::new();
        for b in &answer.buckets {
            *out.entry(period_of(answer, b).to_owned()).or_default() += b.requests;
        }
        out.into_iter().collect::<Vec<_>>()
    };

    let la = query(&history, "2d", "America/Los_Angeles");
    assert_eq!(la.periods, ["2026-11-01", "2026-11-02"]);
    assert_eq!(la.since, "2026-11-01T07:00:00.000Z");
    assert_eq!(la.until, "2026-11-03T08:00:00.000Z");
    assert_eq!(period_requests(&la), [("2026-11-01".to_owned(), 3), ("2026-11-02".to_owned(), 4)]);

    let ktm = query(&history, "1d", "Asia/Kathmandu");
    assert_eq!(ktm.periods, ["2026-11-03"]);
    assert_eq!(ktm.since, "2026-11-02T18:15:00.000Z");
    assert_eq!(period_requests(&ktm), [("2026-11-03".to_owned(), 2)]); // 00:45 and 01:45

    let day = query(&history, "24h", "Asia/Kathmandu");
    assert_eq!(day.resolution, UsageHistoryResolution::Hour);
    assert_eq!(day.periods.len(), 24);
    assert_eq!(day.periods[0], "2026-11-01T21:00:00.000Z");
    assert_eq!(day.until, "2026-11-02T21:00:00.000Z");
    assert_eq!(day.buckets.iter().find(|b| b.period == 23).unwrap().requests, 1);
    assert_eq!(day.sessions.total, 5); // 07Z to 20Z on Nov 2; 20Z on Nov 1 is 25 hours ago

    let fallback = query(&history, "1d", "Mars/Olympus_Mons");
    assert_eq!(fallback.time_zone, "UTC");
    assert_eq!(fallback.periods, ["2026-11-02"]);
}

/// a day whose midnight a DST change skips starts at the change
#[rt::test]
async fn a_day_without_a_midnight_starts_at_the_change() {
    let w = World::new();
    let bounds = |zone: &str, at: &str| {
        w.now.set(date::parse_ms(at).unwrap());
        let answer = query(&w.make(), "1d", zone);
        [answer.since, answer.until]
    };
    // 00:00 jumps to 01:00 on 2026-09-06.
    assert_eq!(bounds("America/Santiago", "2026-09-06T15:00:00Z"), ["2026-09-06T04:00:00.000Z", "2026-09-07T03:00:00.000Z"]);
    assert_eq!(bounds("America/Santiago", "2026-09-05T15:00:00Z"), ["2026-09-05T04:00:00.000Z", "2026-09-06T04:00:00.000Z"]);
    // The same change east of UTC, on 2026-04-24.
    assert_eq!(bounds("Africa/Cairo", "2026-04-24T12:00:00Z"), ["2026-04-23T22:00:00.000Z", "2026-04-24T21:00:00.000Z"]);
}

/// ranges are 24h or 1 to 90 days
#[test]
fn ranges_are_24h_or_1_to_90_days() {
    for bad in [Some(""), Some("0d"), Some("91d"), Some("07d"), Some("1w"), Some("24H"), None, Some("7")] {
        assert_eq!(parse_usage_history_range(bad), None, "{bad:?}");
    }
    assert_eq!(parse_usage_history_range(Some("90d")), Some(UsageHistoryRange::Day { label: "90d".into(), days: 90 }));
}

/// a session active on several days counts once; projects come from the cwd under the workspaces root, as given or resolved
#[rt::test]
async fn projects_come_from_the_cwd_under_the_root() {
    let base = temp_dir("orq-usage-projects-");
    let (real, link) = (base.join("real-root"), base.join("link-root"));
    sync::mkdir(&real, MkdirOptions::default()).unwrap();
    sync::symlink(&real, &link).unwrap();
    let w = World::new();
    w.workspaces_dir.replace(link.clone());
    let history = w.make();
    history.ingest(source(vec![
        UsageRecord { hour: hour_of("2026-10-30T10:00:00Z"), session: session("long"), cwd: Some(format!("{link}/ws/app")), ..rec() },
        UsageRecord { session: session("long"), cwd: Some(format!("{real}/ws/app/.claude/worktrees/agent-1")), ..rec() },
        UsageRecord { session: session("ws-only"), cwd: Some(format!("{real}/ws")), ..rec() },
        UsageRecord { session: session("elsewhere"), cwd: Some("/tmp/somewhere/else".into()), ..rec() },
        UsageRecord { agent: "codex".into(), model: "gpt-5.5".into(), session: session("long"), cwd: Some(format!("{real}/ws/api")), ..rec() },
    ]));
    let answer = query(&history, "7d", "UTC");
    assert_eq!(
        json::to_value(&answer.sessions),
        json!({
            "total": 4,
            "byAgent": { "claude": 3, "codex": 1 },
            "byModel": { "claude:claude-opus-5-5": 3, "codex:gpt-5.5": 1 },
            "byProject": { "ws/app": 1, "": 2, "ws/api": 1 },
            "byProjectAgent": { "claude:ws/app": 1, "claude:": 2, "codex:ws/api": 1 },
        })
    );
    let projects: Vec<_> = answer.project_buckets.iter().map(|p| (p.project.as_str(), p.agent.as_str(), p.requests)).collect();
    assert_eq!(projects, [("", "claude", 2), ("ws/api", "codex", 1), ("ws/app", "claude", 2)]);
}

/// a new workspaces root moves the projects of all history, and the same usage merged again is not counted twice
#[rt::test]
async fn a_new_workspaces_root_moves_the_projects() {
    let w = World::new();
    w.workspaces_dir.replace("/srv/old-root".into());
    let history = w.make();
    let scanner = source(vec![
        UsageRecord { session: session("a"), cwd: Some("/srv/old-root/ws/app".into()), requests: 2, input: 200, ..rec() },
        UsageRecord { session: session("b"), cwd: Some("/srv/new-root/team/site".into()), requests: 1, input: 100, ..rec() },
    ]);
    history.ingest(scanner.clone());
    let projects = |answer: &UsageHistoryResponse| answer.project_buckets.iter().map(|p| (p.project.clone(), p.requests)).collect::<Vec<_>>();
    assert_eq!(projects(&query(&history, "1d", "UTC")), [(String::new(), 1), ("ws/app".to_owned(), 2)]);

    w.workspaces_dir.replace("/srv/new-root".into());
    history.ingest(scanner);
    let moved = query(&history, "1d", "UTC");
    let buckets: Vec<_> = moved.buckets.iter().map(|b| (b.requests, b.tokens.input)).collect();
    assert_eq!(buckets, [(3, 300)]);
    assert_eq!(projects(&moved), [(String::new(), 2), ("team/site".to_owned(), 1)]);
    assert_eq!(json::to_value(&moved.sessions.by_project), json!({ "": 1, "team/site": 1 }));

    history.flush().await;
    let reloaded = w.make();
    reloaded.load().await;
    assert_eq!(query(&reloaded, "1d", "UTC"), query(&history, "1d", "UTC"));
}

fn rates(input: f64, output: f64) -> UsageModelRates {
    UsageModelRates { input, output, ..Default::default() }
}

/// a fast cell at built-in rates also says what it costs at standard rates; at an override it does not
#[rt::test]
async fn a_fast_cell_says_its_standard_cost() {
    let history = World::new().make();
    history.ingest(source(vec![
        UsageRecord { speed: UsageSpeed::Fast, input: M, output: M, session: session("f"), ..rec() },
        UsageRecord { input: M, output: 0, session: session("s"), ..rec() },
    ]));
    let cells = || -> Vec<_> { query(&history, "1d", "UTC").buckets.iter().map(|b| (b.speed, b.cost_usd, b.standard_cost_usd)).collect() };
    assert_eq!(cells(), [(UsageSpeed::Fast, Some(48.0), Some(24.0)), (UsageSpeed::Standard, Some(4.0), None)]);
    set_usage_pricing_config(UsagePricingConfig { overrides: [("claude-opus-5-5".to_owned(), rates(1.0, 1.0))].into(), ..Default::default() });
    assert_eq!(cells(), [(UsageSpeed::Fast, Some(2.0), None), (UsageSpeed::Standard, Some(1.0), None)]);
}

/// cells are priced override > reported > built-in > unpriced, after aliases fold models
#[rt::test]
async fn cells_are_priced_in_order() {
    let history = World::new().make();
    history.ingest(source(vec![
        UsageRecord { input: M, cache_read: M, output: 0, session: session("c1"), ..rec() },
        UsageRecord { model: "my-proxy-opus".into(), input: M, output: 0, session: session("c2"), ..rec() },
        UsageRecord { model: "house-model".into(), input: M, output: 0, session: session("c3"), ..rec() },
        UsageRecord {
            source: UsageHistoryScope::OrquesterChats,
            agent: "grok".into(),
            model: "grok-build".into(),
            input: 3 * M,
            output: M,
            requests: 4,
            reported_requests: 3,
            reported_cost_usd: 1.5,
            session: session("g1"),
            ..rec()
        },
    ]));
    let cells = || -> IndexMap<String, UsageHistoryBucket> { query(&history, "1d", "UTC").buckets.into_iter().map(|b| (b.model.clone(), b)).collect() };

    let by_model = cells();
    let opus = &by_model["claude-opus-5-5"];
    assert_eq!((opus.cost_source, opus.cost_usd, opus.cache_savings_usd), (UsageCostSource::Estimated, Some(4.0 + 0.2), 3.8));
    // One of four requests reported nothing.
    let grok = &by_model["grok-build"];
    assert_eq!((grok.cost_source, grok.cost_usd, grok.unpriced_tokens), (UsageCostSource::Reported, Some(1.5), M as f64));
    let house = &by_model["house-model"];
    assert_eq!((house.cost_source, house.cost_usd, house.unpriced_tokens), (UsageCostSource::Unpriced, None, M as f64));

    set_usage_pricing_config(UsagePricingConfig {
        overrides: [("grok-build".to_owned(), rates(1.0, 1.0))].into(),
        aliases: [("my-proxy-opus".to_owned(), "claude-opus-5-5".to_owned())].into(),
    });
    let by_model = cells();
    let grok = &by_model["grok-build"];
    assert_eq!((grok.cost_source, grok.cost_usd), (UsageCostSource::Estimated, Some(4.0)));
    assert!(!by_model.contains_key("my-proxy-opus"));
    let opus = &by_model["claude-opus-5-5"];
    assert_eq!((opus.requests, opus.cost_usd), (2, Some(8.0 + 0.2)));

    let projects = query(&history, "1d", "UTC").project_buckets;
    assert_eq!(projects.iter().find(|p| p.model == "house-model").unwrap().cost_usd, None);
    let seen = history.seen_models();
    let seen: Vec<_> = seen.iter().map(|m| (m.model.as_str(), m.status, m.alias_of.as_deref())).collect();
    assert_eq!(
        seen,
        [
            ("grok-build", UsagePriceStatus::Override, None),
            ("claude-opus-5-5", UsagePriceStatus::Builtin, None),
            ("house-model", UsagePriceStatus::Unpriced, None),
            ("my-proxy-opus", UsagePriceStatus::Alias, Some("claude-opus-5-5")),
        ]
    );
}
