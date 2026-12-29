//! Port of apps/daemon/src/usage-tokens.test.ts. (The environment and the installed prices are per thread, and so is each test:
//! nothing to restore.)
use super::*;
use orq_api_5::api_pkg::UsageModelRates;
use orq_root_1::usage_pricing::{EstimatedCostParts, UsagePricingConfig, estimate_cost_parts, set_usage_pricing_config};
use rt::fs::{RmOptions, sync};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

const NONE: SliceTokens = SliceTokens { input: 0, cache_read: 0, cache_write: 0, cache_write1h: 0, output: 0 };

fn t0() -> i64 {
    at("2026-07-07T00:00:00Z")
}
fn at(iso: &str) -> i64 {
    rt::date::parse_ms(iso).unwrap()
}
fn hour_of(iso: &str) -> i64 {
    at(iso).div_euclid(HOUR_MS)
}
fn sum(parts: Option<EstimatedCostParts>) -> f64 {
    let parts = parts.unwrap();
    parts.input + parts.output + parts.cache
}
#[track_caller]
fn assert_close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-9, "{actual} vs {expected}");
}
fn lines(events: &[Value]) -> String {
    events.iter().map(json::stringify).collect::<Vec<_>>().join("\n")
}
fn jsonl(events: &[Value]) -> String {
    lines(events) + "\n"
}

/// A scanner over a fresh home. The scanner reads the host's transcripts through two variables, so they are unset.
struct World {
    home: TempDir,
    scanner: Rc<UsageTokensScanner>,
}
impl World {
    fn new() -> Self {
        Self::with(temp_dir("orq-usage-tokens-"), |_| {})
    }
    fn with(home: TempDir, change: impl FnOnce(&mut UsageTokensScannerOptions)) -> Self {
        rt::env::delete("CLAUDE_CONFIG_DIR");
        rt::env::delete("CODEX_HOME");
        let mut opts = UsageTokensScannerOptions {
            userhome: home.path().to_owned(),
            cache_file: home.join("c.json"),
            now: Rc::new(t0),
            account_homes: None,
            on_scanned: None,
            read_chunk_bytes: None,
            logger: None,
        };
        change(&mut opts);
        Self { home, scanner: UsageTokensScanner::new(opts) }
    }
    fn claude(&self, file: &str, text: &str) -> String {
        self.home.write(&format!(".claude/projects/p/{file}"), text)
    }
    fn codex(&self, file: &str, text: &str) -> String {
        self.home.write(&format!(".codex/sessions/{file}"), text)
    }
    async fn scan(&self) -> Vec<UsageTokenRow> {
        self.scanner.snapshot(true).await.unwrap().rows
    }
    fn persisted(&self) -> Value {
        json::parse(&sync::read_file_to_string(&self.home.join("c.json")).unwrap()).unwrap()
    }
    fn history(&self) -> Rc<Vec<UsageRecord>> {
        self.scanner.history_records().unwrap()
    }
}
/// One count of an agent's rows, summed.
fn total(rows: &[UsageTokenRow], agent: &str, of: fn(&UsageTokenRow) -> i64) -> i64 {
    rows.iter().filter(|row| row.agent == agent).map(of).sum()
}
fn input(row: &UsageTokenRow) -> i64 {
    row.input_tokens
}
fn output(row: &UsageTokenRow) -> i64 {
    row.output_tokens
}

/// 1h-TTL cache writes bill at 2x input, 5m at 1.25x
#[test]
fn one_hour_cache_writes_bill_at_2x_input() {
    // 1M total writes, 400k of them 1h: 600k*6.25 + 400k*10 = 3.75 + 4.00
    let cost = estimate_cost_parts("claude-opus-4-8", &SliceTokens { cache_write: 1_000_000, cache_write1h: 400_000, ..NONE });
    assert_eq!(cost.unwrap().cache, 7.75);
}

/// scanCodex reads the real event_msg/token_count/info shape and sums per-turn usage
#[rt::test]
async fn scan_codex_reads_the_real_shape() {
    let w = World::new();
    w.codex(
        "s.jsonl",
        &lines(&[
            json!({ "timestamp": "2026-07-07T00:00:00Z", "type": "event_msg", "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": 125 }, "last_token_usage": { "input_tokens": 100, "output_tokens": 20, "cached_input_tokens": 5, "total_tokens": 125 } } } }),
            json!({ "type": "event_msg", "payload": { "type": "agent_message", "text": "hi" } }),
            json!({ "timestamp": "2026-07-07T00:00:00Z", "type": "event_msg", "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": 185 }, "last_token_usage": { "input_tokens": 50, "output_tokens": 10, "cached_input_tokens": 0, "total_tokens": 60 } } } }),
        ]),
    );
    w.scanner.init().await;
    let rows = w.scan().await;
    // input_tokens INCLUDES cached tokens, so the non-cached remainder is recorded as input: (100-5) + (50-0) = 145; the 5 cached
    // go to the cache reads.
    assert_eq!(total(&rows, "codex", input), 145);
    assert_eq!(total(&rows, "codex", output), 30);
    assert_eq!(total(&rows, "codex", |row| row.cache_read_tokens), 5);
}

/// scanClaude reads the 1h cache-write split and skips zero-usage rows
#[rt::test]
async fn scan_claude_reads_the_1h_split() {
    let w = World::new();
    w.claude(
        "t.jsonl",
        &lines(&[
            json!({
                "timestamp": "2026-07-07T00:00:00Z",
                "requestId": "r1",
                "message": {
                    "id": "m1",
                    "model": "claude-opus-4-8",
                    "usage": {
                        "input_tokens": 2,
                        "output_tokens": 10,
                        "cache_read_input_tokens": 100,
                        "cache_creation_input_tokens": 50,
                        "cache_creation": { "ephemeral_5m_input_tokens": 20, "ephemeral_1h_input_tokens": 30 },
                    },
                },
            }),
            // Zero-usage synthetic row must not surface at all.
            json!({ "timestamp": "2026-07-07T00:00:00Z", "message": { "model": "<synthetic>", "usage": { "input_tokens": 0, "output_tokens": 0 } } }),
        ]),
    );
    w.scanner.init().await;
    let rows = w.scan().await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].cache_write_tokens, rows[0].cache_write1h_tokens), (50, Some(30)));
}

fn opus_turn(message: &str, request: &str, input: i64, output: i64) -> Value {
    json!({ "timestamp": "2026-07-07T00:00:00Z", "requestId": request, "message": { "id": message, "model": "claude-opus-4-8", "usage": { "input_tokens": input, "output_tokens": output } } })
}

/// scanClaude dedupes repeated message.id+requestId across files
#[rt::test]
async fn scan_claude_dedupes_across_files() {
    let w = World::new();
    // A resumed session copies the same turn (same id + requestId) into a second file.
    let turn = opus_turn("msg_1", "req_1", 10, 4);
    w.claude("a.jsonl", &json::stringify(&turn));
    w.claude("b.jsonl", &json::stringify(&turn));
    w.scanner.init().await;
    let rows = w.scan().await;
    let row = rows.iter().find(|row| row.agent == "claude").unwrap();
    assert_eq!((row.input_tokens, row.output_tokens), (10, 4), "counted once, not 20");
}

/// recompute caches unchanged files and stays correct on partial rescan
#[rt::test]
async fn recompute_stays_correct_on_partial_rescan() {
    let w = World::new();
    w.claude("a.jsonl", &json::stringify(&opus_turn("mA", "rA", 10, 0)));
    w.scanner.init().await;
    w.scan().await;
    // A second, distinct turn in a new file: the total must reflect both, with no double count.
    w.claude("b.jsonl", &json::stringify(&opus_turn("mB", "rB", 5, 0)));
    assert_eq!(total(&w.scan().await, "claude", input), 15);
    // No changes: cached rows must not double count.
    assert_eq!(total(&w.scan().await, "claude", input), 15);
}

/// an unchanged refresh has a fresh persisted timestamp and repairs caller mutations
#[rt::test]
async fn an_unchanged_refresh_has_a_fresh_timestamp() {
    let now = Rc::new(Cell::new(t0()));
    let clock = now.clone();
    let w = World::with(temp_dir("orq-utok-refresh-"), |opts| opts.now = Rc::new(move || clock.get()));
    w.claude("a.jsonl", &jsonl(&[opus_turn("mA", "rA", 10, 4)]));
    let mut first = w.scanner.snapshot(true).await.unwrap();
    first.rows[0].input_tokens = 999;
    first.rows[0].cost_breakdown.as_mut().unwrap().as_mut().unwrap().input = 999.0;
    now.set(now.get() + 1000);
    let refreshed = w.scanner.snapshot(true).await.unwrap();
    assert_eq!((refreshed.rows[0].input_tokens, refreshed.rows[0].output_tokens), (10, 4));
    let breakdown = refreshed.rows[0].cost_breakdown.clone().flatten().unwrap();
    assert!((breakdown.input - 0.00005).abs() < 1e-12);
    assert_eq!(refreshed.as_of, rt::date::iso(now.get()));
    assert_eq!(first.as_of, rt::date::iso(t0()), "an earlier snapshot keeps its timestamp");
    assert_eq!(w.persisted(), json::to_value(&refreshed));
}

/// refresh invalidates totals and dedup winners after deletion, same-size rewrite, truncation and recreation
#[rt::test]
async fn refresh_invalidates_totals_and_dedup_winners() {
    let w = World::new();
    let turn = |tokens: i64, id: &str| {
        jsonl(&[json!({
            "timestamp": "2026-07-07T00:00:00Z", "requestId": id, "isSidechain": true, "agentId": "sub",
            "message": { "id": id, "model": "claude-opus-4-8", "usage": { "input_tokens": tokens, "cache_read_input_tokens": tokens } },
        })])
    };
    let first_input = async || w.scan().await.first().map(input);
    let first_cache_read = || w.scanner.subagent_requests(0).unwrap()[0].cache_read;
    let a = w.claude("a.jsonl", &turn(10, "same"));
    let b = w.claude("b.jsonl", &turn(20, "same"));
    assert_eq!(first_input().await, Some(10), "sorted first file wins dedup");
    sync::rm(&a, RmOptions::default()).unwrap();
    assert_eq!(first_input().await, Some(20), "deleting the winner exposes its duplicate");
    assert_eq!(first_cache_read(), 20);
    sync::write_file(&b, turn(21, "same")).unwrap();
    sync::utimes(&b, t0() / 1000, t0() / 1000).unwrap();
    assert_eq!(first_input().await, Some(21), "a same-size edit changes totals");
    assert_eq!(first_cache_read(), 21);
    sync::write_file(&b, turn(21, "same") + &turn(8, "extra")).unwrap();
    w.scan().await;
    sync::write_file(&b, turn(7, "same")).unwrap();
    assert_eq!(first_input().await, Some(7), "a nonempty shorter rewrite replaces the previous turn");
    sync::write_file(&b, "").unwrap();
    assert_eq!(first_input().await, None, "truncation clears old usage");
    assert!(w.scanner.subagent_requests(0).unwrap().is_empty());
    sync::write_file(&a, turn(10, "same")).unwrap();
    assert_eq!(first_input().await, Some(10), "a previously missing path is scanned again");
}

/// the first empty scan replaces a persisted snapshot from removed transcripts
#[rt::test]
async fn the_first_empty_scan_replaces_a_persisted_snapshot() {
    let w = World::new();
    w.home.write("c.json", json::stringify(&json!({ "rows": [{ "agent": "claude", "inputTokens": 999 }], "asOf": "old" })));
    w.scanner.init().await;
    assert_eq!(w.scanner.snapshot(false).await.unwrap().rows.len(), 1);
    assert!(w.scan().await.is_empty());
}

fn codex_count(at: &str, total: i64, last: Value) -> Value {
    json!({ "timestamp": at, "type": "event_msg", "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": total }, "last_token_usage": last } } })
}

/// codex parser state (model, cumulative gate) carries across appended chunks
#[rt::test]
async fn codex_parser_state_carries_across_appends() {
    let w = World::new();
    let usage = |input: i64, output: i64| json!({ "input_tokens": input, "output_tokens": output, "cached_input_tokens": 0 });
    let file = w.codex(
        "s/s.jsonl",
        &jsonl(&[
            json!({ "type": "turn_context", "payload": { "model": "gpt-5.4-codex" } }),
            codex_count("2026-07-07T00:00:00Z", 100, usage(80, 20)),
        ]),
    );
    w.scanner.init().await;
    w.scan().await;
    // Append: a duplicate cumulative total (must be gated out) and a real new turn with no model on it (must inherit
    // gpt-5.4-codex from the first chunk).
    let more = [codex_count("2026-07-07T00:01:00Z", 100, usage(80, 20)), codex_count("2026-07-07T00:02:00Z", 150, usage(40, 10))];
    sync::append_file(&file, jsonl(&more)).unwrap();
    let rows = w.scan().await;
    let row = rows.iter().find(|row| row.agent == "codex").unwrap();
    assert_eq!(row.model, "gpt-5.4-codex");
    // 80 + 40 (duplicate gated), 20 + 10.
    assert_eq!((row.input_tokens, row.output_tokens), (120, 30));
    assert!(row.cost_usd.unwrap() > 0.0);
    assert_eq!(row.cost_source.as_str(), "api_equivalent");
}

/// an unterminated tail line is counted once, then not double-counted when completed
#[rt::test]
async fn an_unterminated_tail_is_counted_once() {
    let w = World::new();
    let file = w.claude("t.jsonl", &json::stringify(&opus_turn("m1", "r1", 10, 0)));
    w.scanner.init().await;
    assert_eq!(total(&w.scan().await, "claude", input), 10);
    // Terminate the tail and append a second turn.
    sync::append_file(&file, format!("\n{}", jsonl(&[opus_turn("m2", "r2", 5, 0)]))).unwrap();
    assert_eq!(total(&w.scan().await, "claude", input), 15);
}

/// a background scan whose cache file cannot be written is logged and still handed to the ledger
#[rt::test]
async fn a_failed_cache_write_keeps_the_scan() {
    struct Lines(futures::channel::mpsc::UnboundedSender<String>);
    impl Logger for Lines {
        fn warn(&self, line: &str) {
            let _ = self.0.unbounded_send(line.to_owned());
        }
    }
    let (log, mut lines) = futures::channel::mpsc::unbounded();
    let scans = Rc::new(Cell::new(0));
    let seen = scans.clone();
    let w = World::with(temp_dir("orq-usage-tokens-"), |opts| {
        opts.cache_file = opts.userhome.clone(); // a directory
        opts.on_scanned = Some(Rc::new(move || seen.set(seen.get() + 1)));
        opts.logger = Some(Rc::new(Lines(log)));
    });
    w.scanner.request_recompute();
    let warned = futures::StreamExt::next(&mut lines).await.unwrap();
    assert!(warned.starts_with("Usage: transcript scan failed: EISDIR"), "{warned}");
    assert_eq!(scans.get(), 1);
}

/// managed-account home transcripts are counted with and without a system home
#[rt::test]
async fn managed_account_transcripts_are_counted() {
    let home = temp_dir("orq-utok-acct-");
    let account_home = home.join("agent-accounts/claude/a1/home");
    let account = AccountHome { agent: TranscriptAgent::Claude, home: account_home };
    let w = World::with(home, |opts| opts.account_homes = Some(Rc::new(move || vec![account.clone()])));
    w.home.write("agent-accounts/claude/a1/home/projects/p/t.jsonl", json::stringify(&opus_turn("ma", "ra", 9, 2)));
    w.scanner.init().await;
    let managed = w.scan().await;
    assert_eq!(managed.len(), 1);
    assert_eq!((managed[0].agent.as_str(), managed[0].input_tokens, managed[0].output_tokens), ("claude", 9, 2));

    w.claude("t.jsonl", &json::stringify(&opus_turn("ms", "rs", 4, 1)));
    let rows = w.scan().await;
    assert!(rows.iter().all(|row| row.agent == "claude"));
    assert_eq!((total(&rows, "claude", input), total(&rows, "claude", output)), (13, 3));
}

/// subagent requests are reported once each, with their time and cache usage, apart from the main thread
#[rt::test]
async fn subagent_requests_are_reported_once_each() {
    let w = World::new();
    let turn = |id: &str, timestamp: &str, extra: Value, usage: Value| {
        let mut event = json!({ "timestamp": timestamp, "requestId": format!("req_{id}") });
        json::spread(event.as_object_mut().unwrap(), &extra);
        event["message"] = json!({ "id": format!("msg_{id}"), "model": "claude-opus-5", "usage": usage });
        event
    };
    let sub = || json!({ "isSidechain": true, "agentId": "a1" });
    w.claude(
        "sess/subagents/agent-a1.jsonl",
        &lines(&[
            turn("1", "2026-07-06T00:00:00Z", sub(), json!({ "cache_creation_input_tokens": 70, "cache_read_input_tokens": 5 })),
            turn(
                "2",
                "2026-07-06T23:50:00Z",
                sub(),
                json!({
                    "cache_creation_input_tokens": 50,
                    "cache_read_input_tokens": 100,
                    "cache_creation": { "ephemeral_5m_input_tokens": 20, "ephemeral_1h_input_tokens": 30 },
                    // The advisor's call is no request of the subagent's.
                    "iterations": [{ "type": "advisor_message", "model": "claude-fable-5", "input_tokens": 1, "cache_read_input_tokens": 400, "cache_creation_input_tokens": 300 }],
                }),
            ),
            // A streamed message is logged once per content block, with the same usage.
            turn("2", "2026-07-06T23:50:01Z", sub(), json!({ "cache_creation_input_tokens": 50, "cache_read_input_tokens": 100 })),
        ]),
    );
    // Older transcripts mark a subagent only by where its file lives.
    let old = w.claude(
        "sess/subagents/agent-old.jsonl",
        &lines(&[turn("3", "2026-07-06T23:55:00Z", json!({}), json!({ "cache_creation_input_tokens": 9, "cache_read_input_tokens": 1 }))]),
    );
    w.claude(
        "sess.jsonl",
        &lines(&[turn("4", "2026-07-06T23:59:00Z", json!({ "isSidechain": false }), json!({ "cache_creation_input_tokens": 11, "cache_read_input_tokens": 22 }))]),
    );
    w.scanner.init().await;
    w.scan().await;
    assert_eq!(
        w.scanner.subagent_requests(at("2026-07-06T12:00:00Z")).unwrap(),
        [
            SubagentRequest { sub: "a1".into(), ts: at("2026-07-06T23:50:00Z"), cache_read: 100, cache_write: 50, cache_write1h: 30 },
            SubagentRequest { sub: old, ts: at("2026-07-06T23:55:00Z"), cache_read: 1, cache_write: 9, cache_write1h: 0 },
        ]
    );
    assert_eq!(w.scanner.subagent_requests(0).unwrap().len(), 3);
}

/// subagent requests are unknown until the transcripts have been scanned once
#[rt::test]
async fn subagent_requests_are_unknown_until_scanned() {
    let w = World::new();
    w.scanner.init().await;
    assert_eq!(w.scanner.subagent_requests(0), None);
    w.scanner.recompute().await.unwrap();
    assert_eq!(w.scanner.subagent_requests(0), Some(vec![]));
}

/// claude-opus-5-5 has its own row: it reproduces the CLI's charges in claude fixtures 17, 18 and 19 (1-hour cache writes)
#[test]
fn claude_opus_5_5_has_its_own_row() {
    let cost = |input: i64, output: i64, cache_read: i64, cache_write: i64| {
        sum(estimate_cost_parts("claude-opus-5-5", &SliceTokens { input, output, cache_read, cache_write, cache_write1h: cache_write }))
    };
    assert_close(cost(4, 333, 29_426, 6_900), 0.0677612); // fixture 17, turn 1
    assert_close(cost(4, 202, 29_295, 6_651), 0.063123); // fixture 18
    assert_close(cost(4, 176, 31_004, 4_847), 0.0485128); // fixture 19, turn 1
}

/// a trailing context tag is dropped before the lookup: claude-opus-4-8[1m] bills at standard opus 4.8 rates (claude fixture 01:
/// 0.21547)
#[test]
fn a_trailing_context_tag_is_dropped() {
    assert!(estimate_cost_parts("claude-fable-5[1m]", &SliceTokens { input: 1, ..NONE }).is_some());
    let tokens = SliceTokens { input: 2, output: 4, cache_read: 0, cache_write: 21_536, cache_write1h: 21_536 };
    assert_close(sum(estimate_cost_parts("claude-opus-4-8[1m]", &tokens)), 0.21547);
}

/// codex rollouts an Agent Profile home writes through its sessions link are counted once
#[rt::test]
async fn codex_rollouts_behind_links_are_counted_once() {
    // A prepared profile CODEX_HOME links `sessions` to the account's, which links to the system one; the scanner walks the system
    // and account dirs (deduped by realpath), never prepared homes.
    let home = temp_dir("orq-utok-profile-");
    let account_home = home.join("agent-accounts/codex/a1/home");
    let account = AccountHome { agent: TranscriptAgent::Codex, home: account_home.clone() };
    let w = World::with(home, |opts| opts.account_homes = Some(Rc::new(move || vec![account.clone()])));
    let profile_home = w.home.join("session-profiles/prepared/editor/codex/a1/v-1");
    let system_sessions = w.home.join(".codex/sessions");
    for dir in [&system_sessions, &account_home, &profile_home] {
        sync::mkdir(dir, MkdirOptions::RECURSIVE).unwrap();
    }
    sync::symlink(&system_sessions, &format!("{account_home}/sessions")).unwrap();
    sync::symlink(&format!("{account_home}/sessions"), &format!("{profile_home}/sessions")).unwrap();
    let count = codex_count("2026-07-07T00:00:00Z", 12, json!({ "input_tokens": 10, "output_tokens": 2, "cached_input_tokens": 0, "total_tokens": 12 }));
    sync::write_file(&format!("{profile_home}/sessions/p.jsonl"), json::stringify(&count)).unwrap();
    w.scanner.init().await;
    let rows = w.scan().await;
    assert_eq!((total(&rows, "codex", input), total(&rows, "codex", output)), (10, 2));
}

struct Turn<'a> {
    id: &'a str,
    at: &'a str,
    model: &'a str,
    session: &'a str,
    cwd: &'a str,
    usage: Value,
}
impl<'a> Turn<'a> {
    fn new(id: &'a str, at: &'a str, usage: Value) -> Self {
        Self { id, at, model: "claude-opus-5", session: "sess-1", cwd: "/work/ws/proj", usage }
    }
    fn event(&self) -> Value {
        json!({
            "type": "assistant",
            "timestamp": self.at,
            "requestId": format!("req_{}", self.id),
            "sessionId": self.session,
            "cwd": self.cwd,
            "message": { "id": format!("msg_{}", self.id), "model": self.model, "usage": self.usage },
        })
    }
}

/// history records carry each Claude request's hour, session, cwd and speed; advisor calls are rows of their own model;
/// synthetic lines never count
#[rt::test]
async fn history_records_carry_each_claude_request() {
    let w = World::new();
    assert!(w.scanner.history_records().is_none(), "unknown before the first scan");
    let advised = Turn::new(
        "1",
        "2026-07-07T10:15:00Z",
        json!({
            "input_tokens": 10, "output_tokens": 20, "cache_read_input_tokens": 30, "cache_creation_input_tokens": 40, "cache_creation": { "ephemeral_1h_input_tokens": 15 },
            "iterations": [
                { "type": "message", "input_tokens": 999, "output_tokens": 999 },
                { "type": "advisor_message", "model": "claude-fable-5", "input_tokens": 1, "output_tokens": 2, "cache_read_input_tokens": 3, "cache_creation_input_tokens": 4 },
                { "type": "advisor_message", "model": "<synthetic>", "input_tokens": 500, "output_tokens": 500 },
            ],
        }),
    )
    .event();
    w.claude(
        "a.jsonl",
        &jsonl(&[
            advised.clone(),
            Turn::new("2", "2026-07-07T10:45:00Z", json!({ "input_tokens": 5, "output_tokens": 5, "speed": "fast" })).event(),
            Turn { session: "sess-2", cwd: "/work/ws/other", ..Turn::new("3", "2026-07-07T11:05:00Z", json!({ "input_tokens": 7, "output_tokens": 1 })) }.event(),
            Turn { model: "<synthetic>", ..Turn::new("4", "2026-07-07T11:06:00Z", json!({ "input_tokens": 100, "output_tokens": 100 })) }.event(),
        ]),
    );
    // A resumed transcript repeats the advised turn, advisor iteration included: both count once.
    w.claude("b.jsonl", &jsonl(&[advised]));
    let rows = w.scan().await;
    assert!(rows.iter().all(|row| row.model != "<synthetic>"));
    let records = w.history();
    let pick = |model: &str, speed: UsageSpeed, session: &str| -> Vec<UsageRecord> {
        records.iter().filter(|r| r.model == model && r.speed == speed && r.session.as_deref() == Some(session)).cloned().collect()
    };
    assert_eq!(
        pick("claude-opus-5", UsageSpeed::Standard, "sess-1"),
        [UsageRecord {
            source: UsageHistoryScope::Transcripts,
            agent: "claude".into(),
            model: "claude-opus-5".into(),
            hour: hour_of("2026-07-07T10:15:00Z"),
            cwd: Some("/work/ws/proj".into()),
            session: Some("sess-1".into()),
            speed: UsageSpeed::Standard,
            input: 10,
            cache_read: 30,
            cache_write: 40,
            cache_write1h: 15,
            output: 20,
            reasoning: 0,
            requests: 1,
            reported_cost_usd: 0.0,
            reported_requests: 0,
        }]
    );
    let advisor: Vec<_> = pick("claude-fable-5", UsageSpeed::Standard, "sess-1").iter().map(|r| (r.hour, r.input, r.output, r.cache_read, r.cache_write, r.requests)).collect();
    assert_eq!(advisor, [(hour_of("2026-07-07T10:00:00Z"), 1, 2, 3, 4, 1)]);
    let fast: Vec<_> = pick("claude-opus-5", UsageSpeed::Fast, "sess-1").iter().map(|r| (r.hour, r.input, r.requests)).collect();
    assert_eq!(fast, [(hour_of("2026-07-07T10:00:00Z"), 5, 1)]);
    let other: Vec<_> = pick("claude-opus-5", UsageSpeed::Standard, "sess-2").into_iter().map(|r| (r.hour, r.cwd)).collect();
    assert_eq!(other, [(hour_of("2026-07-07T11:00:00Z"), Some("/work/ws/other".to_owned()))]);
    assert_eq!(records.len(), 4, "nothing else: neither the synthetic line nor the copy");
    // The Cost tab prices the fast request at the fast tier (opus 5: 2x every rate) and the advisor at its own model.
    let standard = sum(estimate_cost_parts("claude-opus-5", &SliceTokens { input: 17, output: 21, cache_read: 30, cache_write: 40, cache_write1h: 15 }));
    let fast_at_standard = sum(estimate_cost_parts("claude-opus-5", &SliceTokens { input: 5, output: 5, ..NONE }));
    let cost = rows.iter().find(|row| row.model == "claude-opus-5").unwrap().cost_usd.unwrap();
    assert!((cost - (standard + 2.0 * fast_at_standard)).abs() < 1e-12, "{cost}");
    assert_eq!(rows.iter().find(|row| row.model == "claude-fable-5").unwrap().input_tokens, 1);
}

/// codex records: session from the first meta, cwd from the meta then the latest turn context, cache writes and reasoning split
/// out, speed from the thread settings
#[rt::test]
async fn codex_records_session_cwd_and_speed() {
    let w = World::new();
    w.codex(
        "r.jsonl",
        &jsonl(&[
            json!({ "timestamp": "2026-07-07T09:00:00Z", "type": "session_meta", "payload": { "id": "codex-s1", "cwd": "/work/ws/a", "model": "gpt-6-sol" } }),
            // A copied ancestor's meta says nothing of this rollout.
            json!({ "timestamp": "2026-07-07T09:00:00Z", "type": "session_meta", "payload": { "id": "ancestor", "cwd": "/elsewhere" } }),
            codex_count("2026-07-07T09:10:00Z", 100, json!({ "input_tokens": 100, "cached_input_tokens": 60, "cache_write_input_tokens": 15, "output_tokens": 20, "reasoning_output_tokens": 8 })),
            json!({ "timestamp": "2026-07-07T09:20:00Z", "type": "event_msg", "payload": { "type": "thread_settings_applied", "thread_settings": { "model": "gpt-6-sol", "service_tier": "priority" } } }),
            json!({ "timestamp": "2026-07-07T09:20:00Z", "type": "turn_context", "payload": { "cwd": "/work/ws/b", "model": "gpt-6-sol" } }),
            codex_count("2026-07-07T10:30:00Z", 200, json!({ "input_tokens": 50, "cached_input_tokens": 0, "output_tokens": 10 })),
        ]),
    );
    w.scan().await;
    let record = |hour: &str| UsageRecord {
        source: UsageHistoryScope::Transcripts,
        agent: "codex".into(),
        model: "gpt-6-sol".into(),
        session: Some("codex-s1".into()),
        hour: hour_of(hour),
        requests: 1,
        ..Default::default()
    };
    assert_eq!(
        *w.history(),
        [
            UsageRecord { cwd: Some("/work/ws/a".into()), input: 25, cache_read: 60, cache_write: 15, output: 20, reasoning: 8, ..record("2026-07-07T09:00:00Z") },
            UsageRecord { cwd: Some("/work/ws/b".into()), speed: UsageSpeed::Fast, input: 50, output: 10, ..record("2026-07-07T10:00:00Z") },
        ]
    );
}

/// a codex fork's copied history is not billed, the first real request after the burst is; a rollout that is no fork bills the
/// same events
#[rt::test]
async fn a_codex_forks_copied_history_is_not_billed() {
    let w = World::new();
    let rollout = |payload: Value| {
        jsonl(&[
            json!({ "timestamp": "2026-07-07T12:00:00Z", "type": "session_meta", "payload": payload }),
            json!({ "timestamp": "2026-07-07T12:00:00.500Z", "type": "turn_context", "payload": { "model": "gpt-6-sol" } }),
            // The parent's history, replayed within milliseconds of each other.
            codex_count("2026-07-07T12:00:00.600Z", 1_000, json!({ "input_tokens": 900, "output_tokens": 100 })),
            codex_count("2026-07-07T12:00:01.300Z", 3_000, json!({ "input_tokens": 1_800, "output_tokens": 200 })),
            // The fork's own first request, seconds later.
            codex_count("2026-07-07T12:00:09.000Z", 3_050, json!({ "input_tokens": 40, "output_tokens": 10 })),
        ])
    };
    w.codex("fork.jsonl", &rollout(json!({ "id": "child", "forked_from_id": "parent" })));
    w.codex("spawn.jsonl", &rollout(json!({ "id": "sub", "source": { "subagent": { "thread_spawn": { "parent_thread_id": "parent" } } } })));
    w.codex("plain.jsonl", &rollout(json!({ "id": "plain" })));
    w.scan().await;
    let records = w.history();
    let of = |session: &str| {
        let record = records.iter().find(|r| r.session.as_deref() == Some(session)).unwrap();
        (record.input, record.output, record.requests)
    };
    assert_eq!(of("child"), (40, 10, 1));
    assert_eq!(of("sub"), (40, 10, 1), "a spawned subagent without forked_from_id is a fork too");
    assert_eq!(of("plain"), (2_740, 310, 3));
}

/// codex parser state (session, cwd, speed, fork suppression) carries across appended chunks and an unterminated tail
#[rt::test]
async fn codex_fork_state_carries_across_chunks_and_tail() {
    let w = World::new();
    let whole = jsonl(&[
        json!({ "timestamp": "2026-07-07T12:00:00Z", "type": "session_meta", "payload": { "id": "child", "cwd": "/work/ws/a", "forked_from_id": "parent" } }),
        json!({ "timestamp": "2026-07-07T12:00:00.100Z", "type": "event_msg", "payload": { "type": "thread_settings_applied", "thread_settings": { "model": "gpt-6-sol", "service_tier": "ultrafast" } } }),
        codex_count("2026-07-07T12:00:00.200Z", 1_000, json!({ "input_tokens": 900, "output_tokens": 100 })),
    ]);
    let tail = json::stringify(&codex_count("2026-07-07T12:00:00.700Z", 2_000, json!({ "input_tokens": 900, "output_tokens": 100 })));
    let file = w.codex("fork.jsonl", &(whole + &tail));
    w.scan().await;
    assert_eq!(*w.history(), [], "the unterminated copy is still inside the burst");
    let more = jsonl(&[
        codex_count("2026-07-07T12:00:01.100Z", 2_500, json!({ "input_tokens": 450, "output_tokens": 50 })),
        codex_count("2026-07-07T12:00:05.000Z", 2_530, json!({ "input_tokens": 20, "output_tokens": 10 })),
    ]);
    sync::append_file(&file, format!("\n{more}")).unwrap();
    w.scan().await;
    assert_eq!(
        *w.history(),
        [UsageRecord {
            source: UsageHistoryScope::Transcripts,
            agent: "codex".into(),
            model: "gpt-6-sol".into(),
            hour: hour_of("2026-07-07T12:00:00Z"),
            cwd: Some("/work/ws/a".into()),
            session: Some("child".into()),
            speed: UsageSpeed::Ultrafast,
            input: 20,
            output: 10,
            requests: 1,
            ..Default::default()
        }]
    );
}

/// a request without its own timestamp counts in the Cost tab but not in the history records, whose hours must not move
#[rt::test]
async fn an_undated_request_stays_out_of_the_history() {
    let w = World::new();
    let mut undated = Turn::new("u", "", json!({ "input_tokens": 7, "output_tokens": 1 })).event();
    json::delete(undated.as_object_mut().unwrap(), "timestamp");
    w.claude("a.jsonl", &jsonl(&[undated, Turn::new("d", "2026-07-07T08:00:00Z", json!({ "input_tokens": 3, "output_tokens": 1 })).event()]));
    assert_eq!(total(&w.scan().await, "claude", input), 10);
    let records: Vec<_> = w.history().iter().map(|r| (r.hour, r.input)).collect();
    assert_eq!(records, [(hour_of("2026-07-07T08:00:00Z"), 3)]);
}

/// history records are de-duplicated across transcripts, and a deleted winner's copy takes its place
#[rt::test]
async fn history_records_are_deduplicated() {
    let w = World::new();
    let turn = Turn::new("x", "2026-07-07T08:00:00Z", json!({ "input_tokens": 3, "output_tokens": 4 })).event();
    let winner = w.claude("a.jsonl", &jsonl(&[turn.clone()]));
    w.claude("b.jsonl", &jsonl(&[turn, Turn::new("y", "2026-07-07T08:30:00Z", json!({ "input_tokens": 1, "output_tokens": 1 })).event()]));
    let sums = || w.history().iter().map(|r| (r.input, r.output, r.requests)).collect::<Vec<_>>();
    w.scan().await;
    assert_eq!(sums(), [(4, 5, 2)]);
    sync::rm(&winner, RmOptions::default()).unwrap();
    w.scan().await;
    assert_eq!(sums(), [(4, 5, 2)], "b's copy now counts, still once");
}

/// a price change reprices the Cost tab's rows from the scanned sums, without a rescan, and persists them
#[rt::test]
async fn a_price_change_reprices_from_the_scanned_sums() {
    let w = World::new();
    let turn = Turn { model: "mystery-model", ..Turn::new("1", "2026-07-07T08:00:00Z", json!({ "input_tokens": 1_000_000, "output_tokens": 1_000_000 })) };
    let transcript = w.claude("a.jsonl", &jsonl(&[turn.event()]));
    w.scanner.init().await;
    assert_eq!(w.scan().await[0].cost_usd, None, "unpriced at first");
    // Gone from disk: only the scanned sums can answer now.
    sync::rm(&transcript, RmOptions::default()).unwrap();
    let rates = UsageModelRates { input: 2.0, output: 8.0, ..Default::default() };
    set_usage_pricing_config(UsagePricingConfig { overrides: [("mystery-model".to_owned(), rates)].into(), ..Default::default() });
    let repriced = w.scanner.snapshot(false).await.unwrap();
    assert_eq!((repriced.rows[0].input_tokens, repriced.rows[0].cost_usd), (1_000_000, Some(10.0)));
    assert_eq!(repriced.rows[0].cost_breakdown, Some(Some(UsageCostBreakdown { input: 2.0, output: 8.0, cache: 0.0 })));
    assert_eq!(w.persisted(), json::to_value(&repriced));
    set_usage_pricing_config(UsagePricingConfig { aliases: [("mystery-model".to_owned(), "claude-opus-5".to_owned())].into(), ..Default::default() });
    assert_eq!(w.scanner.snapshot(false).await.unwrap().rows[0].cost_usd, Some(30.0), "an alias prices it as its target (opus 5: 5 + 25)");
}

/// a transcript read in chunks smaller than its lines sums like one read whole, and appends continue from it
#[rt::test]
async fn a_transcript_read_in_small_chunks_sums_the_same() {
    let whole = World::new();
    let turn = |n: i64| {
        let mut turn = opus_turn(&format!("m{n}"), &format!("r{n}"), n, 1);
        turn["message"]["content"] = "x".repeat(n as usize * 7).into();
        json::stringify(&turn)
    };
    let codex = |total: i64, input: i64| {
        json::stringify(&codex_count("2026-07-07T00:00:00Z", total, json!({ "input_tokens": input, "output_tokens": 0, "cached_input_tokens": 0, "total_tokens": input })))
    };
    // Lines cut by a chunk boundary, lines longer than a chunk and the Codex state must come out as one read.
    let claude_file = whole.claude("a.jsonl", &format!("{}\n{}\n{}\n{}", turn(1), turn(20), turn(3), turn(4)));
    let codex_file = whole.codex("s.jsonl", &format!("{}\n{}\n{}", codex(10, 10), codex(10, 10), codex(30, 20)));
    let userhome = whole.home.path().to_owned();
    let chunked = World::with(temp_dir("orq-utok-chunks-"), |opts| {
        opts.userhome = userhome;
        opts.read_chunk_bytes = Some(9);
    });
    for w in [&whole, &chunked] {
        w.scanner.init().await;
        let rows = w.scan().await;
        assert_eq!((total(&rows, "claude", input), total(&rows, "codex", input)), (28, 30));
    }
    sync::append_file(&claude_file, format!("\n{}", turn(50))).unwrap();
    sync::append_file(&codex_file, format!("\n{}", codex(35, 5))).unwrap();
    let rows = chunked.scan().await;
    assert_eq!((total(&rows, "claude", input), total(&rows, "codex", input)), (78, 35));
}

/// (Rust only) token counts no agent can mean saturate the sums instead of stopping the scan
#[rt::test]
async fn absurd_token_counts_do_not_stop_the_scan() {
    let w = World::new();
    let usage = || json!({ "input_tokens": 1e300, "output_tokens": 1e300, "cache_read_input_tokens": 1e300, "cache_creation_input_tokens": 1e300, "cache_creation": { "ephemeral_1h_input_tokens": 1e300 } });
    let turns = ["a", "b"].map(|id| Turn::new(id, "2026-07-07T08:00:00Z", usage()).event());
    // The same model, day and hour again at another speed: one more slice for the row to add.
    let mut fast = Turn::new("c", "2026-07-07T08:00:00Z", usage()).event();
    fast["message"]["usage"]["speed"] = "fast".into();
    w.claude("a.jsonl", &jsonl(&[turns.as_slice(), &[fast]].concat()));
    let codex = json!({ "input_tokens": 5, "output_tokens": 1, "reasoning_output_tokens": 1e300 });
    w.codex("s.jsonl", &jsonl(&[codex_count("2026-07-07T08:00:00Z", 10, codex.clone()), codex_count("2026-07-07T08:00:01Z", 20, codex)]));
    let rows = w.scan().await;
    let claude = rows.iter().find(|row| row.agent == "claude").unwrap();
    assert_eq!((claude.input_tokens, claude.output_tokens, claude.cache_read_tokens, claude.cache_write_tokens), (i64::MAX, i64::MAX, i64::MAX, i64::MAX));
    assert_eq!(total(&rows, "codex", input), 10);
    assert_eq!(w.history().iter().map(|record| record.requests).sum::<i64>(), 5);
}

/// (Rust only) a numeric timestamp outside the range of a date is no date: the file's time, and not in the history
#[rt::test]
async fn a_number_no_date_can_hold_is_undated() {
    let w = World::new();
    let turn = |id: &str, at: Value| {
        let mut event = Turn::new(id, "", json!({ "input_tokens": 1, "output_tokens": 1 })).event();
        event["timestamp"] = at;
        event
    };
    let file = w.claude("a.jsonl", &jsonl(&[turn("far", json!(8.65e15)), turn("epoch", json!(at("2026-07-07T08:00:00Z")))]));
    let modified = rt::date::iso(sync::stat(&file).unwrap().mtime_ms() as i64);
    let rows = w.scan().await;
    let days: Vec<_> = rows.iter().map(|row| row.day.as_str()).collect();
    assert_eq!(days, [&modified[..10], "2026-07-07"]);
    assert_eq!(w.history().iter().map(|r| r.hour).collect::<Vec<_>>(), [hour_of("2026-07-07T08:00:00Z")]);
}

/// (Rust only) one odd row in the cache file does not cost the others
#[rt::test]
async fn an_odd_cached_row_does_not_cost_the_others() {
    let w = World::new();
    let row = |model: &str, source: &str| json!({ "agent": "claude", "model": model, "day": "2026-07-07", "inputTokens": 3, "costSource": source });
    w.home.write("c.json", &json::stringify(&json!({ "rows": [row("odd", "from-the-future"), row("kept", "api_equivalent")], "asOf": "2026-07-07T00:00:00.000Z" })));
    w.scanner.init().await;
    let cached = w.scanner.snapshot(false).await.unwrap();
    assert_eq!(cached.rows.iter().map(|row| (row.model.as_str(), row.input_tokens)).collect::<Vec<_>>(), [("kept", 3)]);
    assert_eq!(cached.as_of, "2026-07-07T00:00:00.000Z");
}
