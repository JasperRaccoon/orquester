//! Port of apps/daemon/src/usage-chat-threads.test.ts
use super::*;
use rt::fs::{RmOptions, sync};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

fn line(event: Value) -> String {
    format!("{}\n", json::stringify(&event))
}
fn created(adapter: &str, model: &str) -> String {
    line(json!({ "type": "thread.created", "occurredAt": "2026-10-01T00:00:00Z", "payload": { "adapter": adapter, "modelSelection": { "model": model } }, "seq": 1 }))
}
fn settled(at: &str, cost: Option<f64>, input: i64, output: i64, cached: i64) -> String {
    let mut turn = json!({
        "turnId": format!("t-{at}"),
        "tokenUsage": { "usageScope": "main_agent", "usageStatus": "complete", "inputTokens": input, "outputTokens": output, "cachedInputTokens": cached, "hasSubagents": false },
    });
    if let Some(cost) = cost {
        turn["totalCostUsd"] = json!(cost);
    }
    line(json!({
        "type": "thread.session-set",
        "occurredAt": at,
        "payload": { "session": { "status": "ready", "activeTurnId": null }, "turn": turn },
    }))
}

struct World {
    dir: TempDir,
    scanner: Rc<ChatThreadUsageScanner>,
}
impl World {
    fn new(agents: &[&str], now: &str, max_line_bytes: Option<usize>, chunk_bytes: Option<usize>) -> Self {
        let dir = temp_dir("chat-usage-");
        let now = rt::date::parse_ms(now).unwrap();
        let scanner = ChatThreadUsageScanner::new(ChatThreadUsageScannerOptions {
            threads_dir: dir.path().to_owned(),
            max_line_bytes,
            chunk_bytes,
            agents: agents.iter().map(|a| (*a).to_owned()).collect(),
            now: Rc::new(move || now),
            logger: None,
        });
        Self { dir, scanner }
    }
    fn grok() -> Self {
        Self::new(&["grok"], "2026-10-16T00:00:00Z", None, None)
    }
    fn thread(&self, id: &str, text: &str) {
        self.dir.write(&format!("{id}/events.ndjson"), text);
    }
    fn append(&self, id: &str, text: &str) {
        sync::append_file(&self.dir.join(&format!("{id}/events.ndjson")), text).unwrap();
    }
    async fn rows(&self, agent: &str) -> Value {
        json::to_value(&self.scanner.snapshot(agent).await.rows)
    }
    async fn first(&self) -> ChatThreadUsageRow {
        self.scanner.snapshot("grok").await.rows.remove(0)
    }
}

/// sums each settled turn's reported cost and tokens per UTC day and model, for that agent's chats only
#[rt::test]
async fn sums_each_settled_turn_per_day_and_model() {
    let w = World::grok();
    w.thread(
        "g1",
        &[
            created("grok", "grok-4"),
            settled("2026-10-14T10:00:00Z", Some(0.01), 1_000, 100, 400),
            settled("2026-10-14T23:59:59Z", Some(0.02), 2_000, 200, 0),
            // The model changes for the next turn.
            line(json!({ "type": "thread.turn-start-requested", "occurredAt": "2026-10-15T00:00:00Z", "payload": { "turnId": null, "messageId": "m", "interactionMode": "default", "modelSelection": { "model": "grok-4-fast" } } })),
            settled("2026-10-15T08:00:00Z", None, 50, 5, 0),
        ]
        .concat(),
    );
    w.thread("g2", &(created("grok", "grok-4") + &settled("2026-10-14T12:00:00Z", Some(0.005), 10, 1, 0)));
    w.thread("c1", &(created("claude", "opus") + &settled("2026-10-14T12:00:00Z", Some(9.0), 10, 1, 0)));
    let usage = json::to_value(&w.scanner.snapshot("grok").await);
    assert_eq!(usage["scope"], "orquester-chats");
    assert_eq!(
        usage["rows"],
        json!([
            { "day": "2026-10-15", "model": "grok-4-fast", "turns": 1, "costedTurns": 0, "inputTokens": 50, "outputTokens": 5, "cachedInputTokens": 0, "costUsd": null },
            { "day": "2026-10-14", "model": "grok-4", "turns": 3, "costedTurns": 3, "inputTokens": 3_010, "outputTokens": 301, "cachedInputTokens": 400, "costUsd": 0.035 },
        ])
    );
    assert_eq!(w.rows("claude").await, json!([]), "only the agents it was built for");
}

/// appended turns are counted once; a partial last line waits for its newline; a rebuilt log is read again; a removed thread
/// drops out
#[rt::test]
async fn appended_turns_are_counted_once() {
    let w = World::grok();
    w.thread("g1", &(created("grok", "grok-4") + &settled("2026-10-14T10:00:00Z", Some(0.01), 10, 1, 0)));
    assert_eq!(w.first().await.turns, 1);
    let next = settled("2026-10-14T11:00:00Z", Some(0.02), 10, 1, 0);
    w.append("g1", &next[..40]);
    assert_eq!(w.first().await.turns, 1, "half a line is not a turn");
    w.append("g1", &next[40..]);
    let twice = w.first().await;
    assert_eq!((twice.turns, twice.cost_usd), (2, Some(0.03)));
    assert_eq!(w.first().await.turns, 2, "nothing is counted twice");
    // Rebuilt shorter: read from the start.
    w.thread("g1", &(created("grok", "grok-4") + &settled("2026-10-13T10:00:00Z", Some(0.5), 1, 1, 0)));
    let rows = w.scanner.snapshot("grok").await.rows;
    let rows: Vec<_> = rows.iter().map(|row| (row.day.as_str(), row.turns, row.cost_usd)).collect();
    assert_eq!(rows, [("2026-10-13", 1, Some(0.5))]);
    sync::rm(&w.dir.join("g1"), RmOptions::RECURSIVE_FORCE).unwrap();
    assert_eq!(w.rows("grok").await, json!([]));
}

/// history records: each scanned agent's threads summed per UTC hour and model, with the project, the thread as session and
/// input split into uncached, cache reads and writes
#[rt::test]
async fn history_records_per_hour_and_model() {
    let w = World::new(&["grok", "opencode"], "1970-01-01T00:00:00Z", None, None);
    let turn = |at: &str, cost: Option<f64>, usage: Value| {
        let mut token_usage = json!({ "usageScope": "main_agent", "usageStatus": "complete", "hasSubagents": false });
        json::spread(token_usage.as_object_mut().unwrap(), &usage);
        let mut turn = json!({ "turnId": format!("t-{at}"), "tokenUsage": token_usage });
        if let Some(cost) = cost {
            turn["totalCostUsd"] = json!(cost);
        }
        line(json!({ "type": "thread.session-set", "occurredAt": at, "payload": { "turn": turn } }))
    };
    let created_in = |adapter: &str, model: &str, project_path: &str| {
        line(json!({ "type": "thread.created", "occurredAt": "2026-10-01T00:00:00Z", "payload": { "adapter": adapter, "projectPath": project_path, "cwd": format!("{project_path}/sub"), "modelSelection": { "model": model } } }))
    };
    w.thread(
        "oc1",
        &[
            created_in("opencode", "anthropic/claude-sonnet-4-5", "/work/ws/proj"),
            turn("2026-10-14T10:05:00Z", Some(0.02), json!({ "inputTokens": 1_000, "cachedInputTokens": 600, "cacheCreationTokens": 100, "outputTokens": 50, "reasoningTokens": 20 })),
            turn("2026-10-14T10:55:00Z", None, json!({ "inputTokens": 300, "cachedInputTokens": 100, "outputTokens": 10 })),
            turn("2026-10-14T11:00:00Z", Some(0.01), json!({ "inputTokens": 10, "cachedInputTokens": 20, "outputTokens": 1 })),
        ]
        .concat(),
    );
    w.thread(
        "c1",
        &(created_in("claude", "claude-opus-5", "/work/ws/proj") + &turn("2026-10-14T10:05:00Z", Some(9.0), json!({ "inputTokens": 1, "outputTokens": 1 }))),
    );
    assert_eq!(w.scanner.history_records(), None, "unknown before the first scan");
    _ = w.scanner.refresh().await;
    let base = |hour: &str| UsageRecord {
        source: UsageHistoryScope::OrquesterChats,
        agent: "opencode".into(),
        model: "anthropic/claude-sonnet-4-5".into(),
        cwd: Some("/work/ws/proj".into()),
        session: Some("oc1".into()),
        speed: UsageSpeed::Standard,
        hour: rt::date::parse_ms(hour).unwrap() / HOUR_MS,
        ..Default::default()
    };
    assert_eq!(
        *w.scanner.history_records().unwrap(),
        [
            UsageRecord {
                input: 300 + 200,
                cache_read: 700,
                cache_write: 100,
                output: 60,
                reasoning: 20,
                requests: 2,
                reported_cost_usd: 0.02,
                reported_requests: 1,
                ..base("2026-10-14T10:00:00Z")
            },
            // Cached above the input (an odd report): no negative uncached input.
            UsageRecord { input: 0, cache_read: 20, output: 1, requests: 1, reported_cost_usd: 0.01, reported_requests: 1, ..base("2026-10-14T11:00:00Z") },
        ]
    );
    assert_eq!(w.scanner.snapshot("opencode").await.rows[0].turns, 3, "the daily rows answer for opencode too");
}

/// no threads directory yet: no rows
#[rt::test]
async fn no_threads_directory_yet() {
    let w = World::grok();
    sync::rm(w.dir.path(), RmOptions::RECURSIVE_FORCE).unwrap();
    assert_eq!(w.rows("grok").await, json!([]));
}

/// tolerant of every line it cannot use: malformed, unknown or old shapes are skipped, never thrown on
#[rt::test]
async fn tolerant_of_every_line_it_cannot_use() {
    let w = World::grok();
    let junk = [
        "{not json".to_owned(),
        // Cut mid-line, still mentions both markers.
        r#"{"type":"thread.session-set","payload":{"turn":"#.to_owned(),
        "null".to_owned(),
        "42".to_owned(),
        "\"a string\"".to_owned(),
        "[1,2,3]".to_owned(),
        json::stringify(&json!({ "type": "thread.session-set", "payload": null })),
        json::stringify(&json!({ "type": "thread.session-set", "occurredAt": "2026-10-14T10:00:00Z", "payload": { "turn": "not an object" } })),
        json::stringify(&json!({ "type": "thread.session-set", "occurredAt": "not a date", "payload": { "turn": { "turnId": "x", "totalCostUsd": 1 } } })),
        json::stringify(&json!({ "type": "thread.session-set", "payload": { "turn": { "turnId": "no-time", "totalCostUsd": 1 } } })),
        // No turn: not a settlement.
        json::stringify(&json!({ "type": "thread.session-set", "occurredAt": "2026-10-14T11:00:00Z", "payload": { "session": { "status": "ready" } } })),
        json::stringify(&json!({ "type": "thread.some-future-event", "occurredAt": "2026-10-14T12:00:00Z", "payload": { "turn": { "totalCostUsd": 5 } } })),
        json::stringify(&json!({ "type": "thread.meta-updated", "payload": { "modelSelection": "grok-old-shape" } })),
        json::stringify(&json!({ "type": "thread.meta-updated", "payload": { "modelSelection": { "model": 7 } } })),
        // An old or odd settlement: strings and NaN-like values count as nothing, the turn still counts.
        json::stringify(&json!({ "type": "thread.session-set", "occurredAt": "2026-10-14T13:00:00Z", "payload": { "turn": { "turnId": "odd", "totalCostUsd": "0.5", "tokenUsage": { "inputTokens": "10", "outputTokens": null, "cachedInputTokens": 0 } } } })),
        json::stringify(&json!({ "type": "thread.session-set", "occurredAt": "2026-10-14T14:00:00Z", "payload": { "turn": { "turnId": "ok", "totalCostUsd": 0.25, "tokenUsage": "unavailable" } } })),
        "\u{fffd}\u{fffd} binary-ish \0 junk".to_owned(),
    ]
    .join("\n");
    w.thread("g1", &format!("{}{junk}\n{}", created("grok", "grok-4"), settled("2026-10-14T15:00:00Z", Some(0.5), 100, 10, 0)));
    // A log whose first line is not thread.created (an older or damaged log): never read, never thrown on.
    w.thread("g2", &format!("garbage first line\n{}", settled("2026-10-14T15:00:00Z", Some(99.0), 1, 1, 0)));
    // A thread directory with no log at all, and an empty log.
    sync::mkdir(&w.dir.join("empty-dir"), fs::MkdirOptions::RECURSIVE).unwrap();
    w.thread("g3", "");
    assert_eq!(
        w.rows("grok").await,
        json!([{ "day": "2026-10-14", "model": "grok-4", "turns": 3, "costedTurns": 2, "inputTokens": 100, "outputTokens": 10, "cachedInputTokens": 0, "costUsd": 0.75 }])
    );
}

/// an over-long line is skipped and counted, never held whole; lines across read chunks still parse, a multi-byte character
/// across a chunk too
#[rt::test]
async fn an_over_long_line_is_skipped_and_counted() {
    // Tiny reads and a small cap, so the cases fit a test: every line spans several reads.
    let w = World::new(&["grok"], "1970-01-01T00:00:00Z", Some(600), Some(7));
    let huge = line(json!({ "type": "thread.session-set", "occurredAt": "2026-10-14T09:00:00Z", "payload": { "turn": { "turnId": "huge", "totalCostUsd": 100, "pad": "x".repeat(5_000) } } }));
    let named = line(json!({ "type": "thread.meta-updated", "occurredAt": "2026-10-14T09:30:00Z", "payload": { "modelSelection": { "model": "grök-4" } } }));
    w.thread(
        "g1",
        &[
            created("grok", "grok-4"),
            settled("2026-10-14T10:00:00Z", Some(0.25), 10, 1, 0),
            huge.clone(),
            named,
            settled("2026-10-14T11:00:00Z", Some(0.5), 20, 2, 0),
        ]
        .concat(),
    );
    let first = w.scanner.snapshot("grok").await;
    assert_eq!(first.skipped_lines, Some(1));
    let rows: Vec<_> = first.rows.iter().map(|row| (row.model.as_str(), row.turns, row.cost_usd)).collect();
    assert_eq!(
        rows,
        [("grok-4", 1, Some(0.25)), ("grök-4", 1, Some(0.5))],
        "the lines after it count; a multi-byte model name survives the chunking"
    );
    // An over-long line still being written at the end of the log: skipped across scans, counted once.
    w.append("g1", &huge[..2_000]);
    assert_eq!(w.scanner.snapshot("grok").await.skipped_lines, Some(1), "not finished yet");
    w.append("g1", &(huge[2_000..].to_owned() + &settled("2026-10-14T12:00:00Z", Some(1.0), 1, 1, 0)));
    let later = w.scanner.snapshot("grok").await;
    assert_eq!(later.skipped_lines, Some(2));
    assert_eq!(later.rows.iter().find(|row| row.model == "grök-4").unwrap().turns, 2, "the line after it counts, once");
}

/// (Rust only) token counts no agent can mean saturate the sums instead of stopping the scan
#[rt::test]
async fn absurd_token_counts_do_not_stop_the_scan() {
    let w = World::grok();
    let turn = || {
        let usage = json!({ "inputTokens": 1e300, "outputTokens": 1e300, "cachedInputTokens": 1e300, "cacheCreationTokens": 1e300, "reasoningTokens": 1e300 });
        line(json!({ "type": "thread.session-set", "occurredAt": "2026-10-14T10:00:00Z", "payload": { "turn": { "tokenUsage": usage } } }))
    };
    let text = [created("grok", "grok-4"), turn(), turn()].concat();
    w.thread("g1", &text);
    w.thread("g2", &text);
    let row = w.first().await;
    assert_eq!((row.turns, row.input_tokens, row.output_tokens, row.cached_input_tokens), (4, i64::MAX, i64::MAX, i64::MAX));
    let records = w.scanner.history_records().unwrap();
    assert_eq!(records.iter().map(|r| (r.input, r.cache_read, r.cache_write)).collect::<Vec<_>>(), [(0, i64::MAX, i64::MAX); 2]);
}
