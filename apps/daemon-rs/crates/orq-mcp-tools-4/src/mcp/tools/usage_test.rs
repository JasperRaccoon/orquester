//! Port of apps/daemon/src/mcp/tools/usage.test.ts
use super::super::direct_testing::{bytes, context, refused, reply, run as run_tool, tool, with};
use super::usage_family;
use orq_contracts_1::mcp::daemon_api_contract::DaemonMethod::Get;
use orq_mcp_3::mcp::fixtures::{chat_summary, head, snapshot, turn};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_3::mcp::usage_view::{CostBucket, CostViewOptions, cost_view};
use orq_mcp_catalog_1::mcp::catalog::contract::{ScopeClaim, ScopeReads, ThreadCaller, ToolCaller};
use rt::{Result, date, json, re};
use serde_json::{Value, json};
use std::rc::Rc;
use zod::z;

const NOW: &str = "2026-09-22T12:00:00.000Z";

fn chat() -> ToolCaller {
    ToolCaller::Thread(ThreadCaller {
        thread_id: "me".into(),
        title: "Me".into(),
        project_path: "".into(),
        workspace: "".into(),
        cwd: "/".into(),
        box_paths: None,
        project_box_id: None,
        agent_id: json::from_value("claude".into()).unwrap(),
        call_id: "c".into(),
        runtime_mode: json::from_value("auto".into()).unwrap(),
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    })
}

/// The arguments as the executor hands them to a tool: parsed, defaults applied.
fn parsed(args: Value) -> Value {
    z::object(tool(usage_family(), "get_usage").input.clone()).strict().parse(&args).unwrap()
}

async fn run_at(api: &Rc<FakeDaemonApi>, args: Value, now: &str, caller: ToolCaller) -> Result<Value> {
    run_tool(&tool(usage_family(), "get_usage"), parsed(args), context(api, now, caller)).await
}

async fn run(api: &Rc<FakeDaemonApi>, args: Value) -> Value {
    run_at(api, args, NOW, ToolCaller::External).await.unwrap()
}

async fn cost(api: &Rc<FakeDaemonApi>, args: Value) -> Value {
    run(api, args).await["cost"].take()
}

async fn session(api: &Rc<FakeDaemonApi>) -> Value {
    run(api, json!({ "sessionId": "s1" })).await["session"].take()
}

async fn scope(api: &Rc<FakeDaemonApi>, args: Value) -> Result<ScopeClaim> {
    let Value::Object(args) = parsed(args) else { unreachable!() };
    tool(usage_family(), "get_usage").scope(args, context(api, NOW, chat())).await
}

fn asked(api: &FakeDaemonApi, path: &str) -> bool {
    api.calls.borrow().iter().any(|call| call.path == path)
}

/// `k` days before today.
fn day_of(k: i64) -> String {
    date::iso(date::utc(2026, 8, 22 - k, 0, 0, 0, 0))[..10].to_owned()
}

/// A day of an agent's token table: one token in and out unless `over` says otherwise.
fn token_row(agent: &str, model: &str, day: &str, cost_usd: impl Into<Value>, over: Value) -> Value {
    let row = json!({
        "agent": agent, "model": model, "day": day, "inputTokens": 1, "outputTokens": 1, "cacheReadTokens": 0, "cacheWriteTokens": 0,
        "costUsd": cost_usd.into(), "costSource": "api_equivalent"
    });
    with(row, over)
}

fn tokens_api(as_of: &str, rows: Vec<Value>) -> Rc<FakeDaemonApi> {
    FakeDaemonApi::new().on(Get, "/api/usage/tokens", reply(200, json!({ "asOf": as_of, "rows": rows })))
}

fn quota_api() -> Rc<FakeDaemonApi> {
    let account = json!({ "id": "acc-1", "label": "Work", "available": true, "stale": false, "session": { "percent": 12 }, "weekly": null });
    let agent = json!({ "id": "codex", "available": true, "stale": false, "session": null, "weekly": null, "accounts": [account] });
    let stored = json!({ "id": "acc-1", "agent": "codex", "label": "Work", "email": "w@x.io", "plan": null, "needsReauth": false, "createdAt": "", "importedAt": "" });
    FakeDaemonApi::new()
        .on(Get, "/api/usage", reply(200, json!({ "agents": [agent] })))
        .on(Get, "/api/agent-accounts", reply(200, json!({ "accounts": [stored], "defaults": {} })))
}

/// `quotaApi`'s two reads, with nothing in them.
fn no_quota(api: &Rc<FakeDaemonApi>) {
    api.on(Get, "/api/usage", reply(200, json!({ "agents": [] }))).on(Get, "/api/agent-accounts", reply(200, json!({ "accounts": [] })));
}

/// get_usage forwards the explicit refresh request; quota is the default and stays at the top level (parity)
#[rt::test]
async fn quota_is_the_default_and_refresh_is_forwarded() {
    let api = quota_api();
    let r = run(&api, json!({ "refresh": true })).await;
    run(&api, json!({})).await;
    let queries: Vec<_> = api.calls.borrow().iter().filter(|call| call.path == "/api/usage").map(|call| json::to_value(&call.query)).collect();
    assert_eq!(queries, [json!({ "refresh": "1" }), Value::Null]);
    assert_eq!(r["agents"][0]["id"], "codex");
    assert_eq!(r.get("cost"), None);
    assert_eq!(r.get("session"), None);
    assert_eq!(r["agents"][0]["accounts"][0]["email"], "w@x.io", "external callers keep the account email");
    let as_chat = run_at(&api, json!({}), NOW, chat()).await.unwrap();
    assert!(!json::stringify(&as_chat).contains("w@x.io"), "chat callers never see an account email");
}

/// get_usage cost windows the rows to the last N UTC days and totals them
#[rt::test]
async fn cost_windows_and_totals_the_rows() {
    let api = tokens_api("2026-09-22T11:00:00.000Z", vec![
        token_row("claude", "opus", "2026-09-22", 1.5, json!({ "inputTokens": 10, "outputTokens": 5 })),
        token_row("claude", "opus", "2026-09-21", 0.5, json!({})),
        token_row("codex", "gpt", "2026-09-01", 9, json!({})),
    ]);
    no_quota(&api);
    let r = cost(&api, json!({ "include": ["cost"], "days": 7 })).await;
    assert_eq!(r["days"], 7);
    assert_eq!(r["bucket"], "day");
    assert_eq!(r["totalUsd"], 2);
    assert_eq!(r["byDay"], json!([{ "day": "2026-09-21", "usd": 0.5 }, { "day": "2026-09-22", "usd": 1.5 }]));
    assert_eq!(r["rows"].as_array().unwrap().len(), 2);
    assert_eq!(r["asOf"], "2026-09-22T11:00:00.000Z");
    assert!(!asked(&api, "/api/usage"), "no quota read unless included");
}

/// get_usage cost rounds row costs, keeps an unpriced row's null and projects the row shape
#[rt::test]
async fn cost_rounds_and_projects_the_rows() {
    let priced = json!({
        "inputTokens": 10, "outputTokens": 5, "cacheReadTokens": 3, "cacheWriteTokens": 2, "cacheWrite1hTokens": 1,
        "costBreakdown": { "input": 0.1, "output": 0.02, "cache": 0.003456789 }
    });
    let api = tokens_api("2026-09-22T11:00:00.000Z", vec![
        token_row("claude", "opus", "2026-09-22", 0.123456789, priced),
        token_row("codex", "unpriced", "2026-09-22", Value::Null, json!({ "inputTokens": 7, "costBreakdown": null })),
    ]);
    let r = cost(&api, json!({ "include": ["cost"], "days": 1 })).await;
    assert_eq!(r["rows"], json!([
        { "agent": "claude", "model": "opus", "day": "2026-09-22", "inputTokens": 10, "outputTokens": 5, "cacheReadTokens": 3, "cacheWriteTokens": 2, "costUsd": 0.1235 },
        { "agent": "codex", "model": "unpriced", "day": "2026-09-22", "inputTokens": 7, "outputTokens": 1, "cacheReadTokens": 0, "cacheWriteTokens": 0, "costUsd": null }
    ]));
    assert_eq!(r["byDay"], json!([{ "day": "2026-09-22", "usd": 0.1235 }]));
    assert_eq!(r["totalUsd"], 0.1235, "an unpriced row counts as $0");
    assert_eq!(r.get("truncated"), None);
}

/// get_usage cost keeps an oversized result in budget by dropping the oldest days' rows, never the totals
#[rt::test]
async fn an_oversized_cost_drops_the_oldest_rows() {
    let models: Vec<String> = (0..5).map(|i| format!("模型-{}-{i}", "深度求索".repeat(8))).collect();
    let counted = json!({ "inputTokens": 123_456, "outputTokens": 12_345, "cacheReadTokens": 1_234_567, "cacheWriteTokens": 123_456 });
    // 400 rows over 90 days: four models every day, a fifth on the newest 40 (so $1.25 a day there, $1 before).
    let rows: Vec<Value> = (0..400).map(|i| token_row("claude", &models[i / 90], &day_of(i as i64 % 90), 0.25, counted.clone())).collect();
    let api = tokens_api("2026-09-22T11:00:00.000Z", rows.clone());
    let r = cost(&api, json!({ "include": ["cost"], "days": 90 })).await;
    assert!(bytes(&r) <= 50_000, "within the budget, in bytes");
    assert_eq!(r["truncated"], true);
    let kept = r["rows"].as_array().unwrap();
    let dropped = r["rowsDropped"].as_u64().unwrap() as usize;
    assert!(dropped > 0, "rows were dropped");
    assert_eq!(kept.len() + dropped, 400);
    assert!(!kept.is_empty(), "rows are kept, not all dropped");
    let mut kept_days: Vec<&str> = vec![];
    for row in kept {
        let day = row["day"].as_str().unwrap();
        if !kept_days.contains(&day) {
            kept_days.push(day);
        }
    }
    assert_eq!(kept_days, (0..kept_days.len() as i64).map(day_of).collect::<Vec<_>>(), "the newest days, newest first");
    let whole = rows.iter().filter(|row| kept_days.contains(&row["day"].as_str().unwrap())).count();
    assert_eq!(kept.len(), whole, "whole days: a kept day keeps every row");
    let by_day: Value = (0..90).map(|i| json!({ "day": day_of(89 - i), "usd": if 89 - i < 40 { json!(1.25) } else { json!(1) } })).collect();
    assert_eq!(r["byDay"], by_day);
    assert_eq!(r["totalUsd"], 100);
    assert_eq!(r["days"], 90);
    assert_eq!(r["asOf"], "2026-09-22T11:00:00.000Z");
}

/// weekly cost uses the ISO week-year across December and January
#[rt::test]
async fn weeks_use_the_iso_week_year() {
    for (day, week, from) in [("2027-01-01", "2026-W53", "2026-12-28"), ("2024-12-30", "2025-W01", "2024-12-30")] {
        let tokens = json!({ "asOf": day, "rows": [token_row("codex", "model", day, 1, json!({ "outputTokens": 0 }))] });
        let options = CostViewOptions { days: 1, bucket: CostBucket::Week, now: date::parse(&format!("{day}T12:00:00Z")) as i64 };
        let result = cost_view(&json::from_value(tokens).unwrap(), options, &[]);
        assert_eq!(result["byWeek"], json!([{ "week": week, "from": from, "usd": 1 }]));
    }
}

/// get_usage cost by week extends the window back to the Monday of its first week: no partial week (days 7 on Thursday 2026-10-15)
#[rt::test]
async fn weeks_are_counted_whole() {
    let days = [("2026-10-15", 1), ("2026-10-12", 2), ("2026-10-09", 4), ("2026-10-05", 8), ("2026-10-04", 16)];
    let api = tokens_api("2026-10-15T11:00:00.000Z", days.map(|(day, usd)| token_row("claude", "opus", day, usd, json!({}))).into());
    let cost = async |args| run_at(&api, args, "2026-10-15T12:00:00.000Z", ToolCaller::External).await.unwrap()["cost"].take();
    let weekly = cost(json!({ "include": ["cost"], "bucket": "week", "days": 7 })).await;
    // Seven days back is Friday 2026-10-09; its week began Monday 2026-10-05, so W41 is counted whole.
    assert_eq!(weekly["since"], "2026-10-05");
    assert_eq!(weekly["byWeek"], json!([{ "week": "2026-W41", "from": "2026-10-05", "usd": 12 }, { "week": "2026-W42", "from": "2026-10-12", "usd": 3 }]));
    assert_eq!(weekly["totalUsd"], 15);
    let daily = cost(json!({ "include": ["cost"], "days": 7 })).await;
    assert_eq!(daily["since"], "2026-10-09");
    assert_eq!(daily["totalUsd"], 7, "days stay exactly the window");
}

/// get_usage cost by week: one row per agent, model and ISO week, priced when any day is; week totals with their Monday
#[rt::test]
async fn weekly_rows_are_merged() {
    let row = |day: &str, model: &str, usd: Value, input: i64| {
        token_row("codex", model, day, usd, json!({ "inputTokens": input, "outputTokens": 2, "cacheReadTokens": 3 }))
    };
    let api = tokens_api("2026-09-22T11:00:00.000Z", vec![
        row("2026-09-22", "gpt-5.6-sol", json!(1), 1),
        row("2026-09-21", "gpt-5.6-sol", json!(2), 10),
        row("2026-09-20", "gpt-5.6-sol", json!(4), 1),
        row("2026-09-14", "gpt-5.6-sol", json!(8), 1),
        row("2026-09-21", "mystery", Value::Null, 1),
        row("2026-09-13", "gpt-5.6-sol", json!(100), 1),
    ]);
    let r = cost(&api, json!({ "include": ["cost"], "bucket": "week", "days": 9 })).await;
    assert_eq!(r["bucket"], "week");
    assert_eq!(r.get("byDay"), None);
    assert_eq!(r["byWeek"], json!([{ "week": "2026-W38", "from": "2026-09-14", "usd": 12 }, { "week": "2026-W39", "from": "2026-09-21", "usd": 3 }]));
    // Nine days back is Monday the 14th: the window already starts on its week's Monday, so the 13th stays out.
    assert_eq!(r["since"], "2026-09-14");
    assert_eq!(r["totalUsd"], 15, "the 13th is outside nine days");
    assert_eq!(r["rows"], json!([
        { "agent": "codex", "model": "gpt-5.6-sol", "week": "2026-W39", "inputTokens": 11, "outputTokens": 4, "cacheReadTokens": 6, "cacheWriteTokens": 0, "costUsd": 3 },
        { "agent": "codex", "model": "mystery", "week": "2026-W39", "inputTokens": 1, "outputTokens": 2, "cacheReadTokens": 3, "cacheWriteTokens": 0, "costUsd": null },
        { "agent": "codex", "model": "gpt-5.6-sol", "week": "2026-W38", "inputTokens": 2, "outputTokens": 4, "cacheReadTokens": 6, "cacheWriteTokens": 0, "costUsd": 12 }
    ]));
}

/// get_usage cost counts Grok and OpenCode from Orquester's own chats (their reported cost), labelled Orquester chats only; an
/// unreadable source says so
#[rt::test]
async fn grok_and_opencode_are_counted_from_orquester_chats() {
    let chat_row = |day: &str, usd: Value, model: &str| {
        let costed = if usd.is_null() { 0 } else { 2 };
        json!({ "day": day, "model": model, "turns": 2, "costedTurns": costed, "inputTokens": 1_000, "outputTokens": 100, "cachedInputTokens": 400, "costUsd": usd })
    };
    let chat_rows = json!({
        "grok": [
            chat_row("2026-10-14", json!(0.25), "grok-4"), chat_row("2026-10-07", json!(0.5), "grok-4"),
            chat_row("2026-10-01", json!(9), "grok-4"), chat_row("2026-10-13", Value::Null, "grok-4")
        ],
        "opencode": [chat_row("2026-10-14", json!(0.75), "anthropic/claude-sonnet-4-5")]
    });
    let claude = |day: &str, usd: i64| token_row("claude", "opus", day, usd, json!({}));
    let api = tokens_api("2026-10-15T11:00:00.000Z", vec![claude("2026-10-15", 1), claude("2026-10-06", 2)]);
    api.on_fn(Get, "/api/usage/chat-threads", move |call| {
        let agent = &call.query.as_ref().unwrap()["agent"];
        let rows = chat_rows.get(agent).unwrap_or_else(|| panic!("{agent}"));
        Ok(reply(200, json!({ "agent": agent, "scope": "orquester-chats", "asOf": "2026-10-15T11:00:00.000Z", "rows": rows })))
    });
    let cost = async |args| run_at(&api, args, "2026-10-15T12:00:00.000Z", ToolCaller::External).await.unwrap()["cost"].take();
    let from_chats = |cost: &Value| -> Value {
        cost["rows"].as_array().unwrap().iter().filter(|row| row["agent"] == "grok" || row["agent"] == "opencode").cloned().collect()
    };
    // Ten days back from Thursday the 15th is Tuesday the 6th: weeks W41 (from Monday the 5th) and W42; the 1st is outside.
    let weekly = cost(json!({ "include": ["cost"], "bucket": "week", "days": 10 })).await;
    assert_eq!(weekly["byWeek"], json!([{ "week": "2026-W41", "from": "2026-10-05", "usd": 2.5 }, { "week": "2026-W42", "from": "2026-10-12", "usd": 2 }]));
    // Fresh input = input − cached; the reported cost; a turn without one adds tokens only.
    assert_eq!(from_chats(&weekly), json!([
        { "agent": "grok", "model": "grok-4", "week": "2026-W42", "inputTokens": 1_200, "outputTokens": 200, "cacheReadTokens": 800, "cacheWriteTokens": 0, "costUsd": 0.25, "scope": "orquester-chats" },
        { "agent": "opencode", "model": "anthropic/claude-sonnet-4-5", "week": "2026-W42", "inputTokens": 600, "outputTokens": 100, "cacheReadTokens": 400, "cacheWriteTokens": 0, "costUsd": 0.75, "scope": "orquester-chats" },
        { "agent": "grok", "model": "grok-4", "week": "2026-W41", "inputTokens": 600, "outputTokens": 100, "cacheReadTokens": 400, "cacheWriteTokens": 0, "costUsd": 0.5, "scope": "orquester-chats" }
    ]));
    let entries = |cost: &Value, key: &str| -> Value { cost["orquesterChatsOnly"].as_array().unwrap().iter().map(|entry| entry[key].clone()).collect() };
    let note = |cost: &Value, i: usize| cost["orquesterChatsOnly"][i]["note"].as_str().unwrap().to_owned();
    assert_eq!(entries(&weekly, "agent"), json!(["grok", "opencode"]));
    assert!(re!(r"Orquester chats only.*outside Orquester .*not counted").test(&note(&weekly, 0)));
    assert!(note(&weekly, 1).starts_with("OpenCode: Orquester chats only"));
    // The source unreadable (an older daemon): neither is counted, and the result says so.
    let missing = json!({ "code": "NOT_FOUND", "message": "x", "agent": "grok", "scope": "orquester-chats", "rows": [chat_row("2026-10-14", json!(0.25), "grok-4")] });
    api.on(Get, "/api/usage/chat-threads", reply(404, missing));
    let without = cost(json!({ "include": ["cost"], "bucket": "week", "days": 14 })).await;
    assert_eq!(from_chats(&without), json!([]));
    assert_eq!(entries(&without, "unavailable"), json!([true, true]));
    assert!(note(&without, 0).contains("could not be read"));
}

/// A chat session `s1` whose snapshot holds `turns`; `over` replaces parts of the snapshot.
fn session_api(adapter: &str, model: &str, turns: Vec<Value>, over: Value) -> Rc<FakeDaemonApi> {
    let head = with(head(), json!({ "id": "s1", "refId": adapter, "adapter": adapter, "modelSelection": { "model": model, "options": [] } }));
    let thread = with(with(snapshot(), json!({ "head": head, "turns": turns })), over);
    let summary = with(chat_summary(), json!({ "id": "s1", "refId": adapter, "projectPath": "" }));
    FakeDaemonApi::new()
        .on(Get, "/api/agent/providers", reply(200, json!({ "hostInstanceId": "h", "providers": [] })))
        .on(Get, "/api/sessions", reply(200, json!([summary])))
        .on(Get, "/api/sessions/s1/thread", reply(200, json!({ "kind": "snapshot", "thread": thread })))
}

const SOL: &str = "gpt-5.6-sol";

fn codex_api(turns: Vec<Value>) -> Rc<FakeDaemonApi> {
    session_api("codex", SOL, turns, json!({}))
}

fn usage(input: i64, output: i64, extra: Value) -> Value {
    let usage = json!({ "usageScope": "main_agent", "usageStatus": "complete", "inputTokens": input, "outputTokens": output, "hasSubagents": false });
    with(usage, extra)
}

fn a_turn(id: &str, over: Value) -> Value {
    with(with(turn(), json!({ "turnId": id })), over)
}

fn used(id: &str, input: i64, output: i64) -> Value {
    a_turn(id, json!({ "tokenUsage": usage(input, output, json!({})) }))
}

/// get_usage session: sums the snapshot's turn tokens and prices Codex turns from the cost table (costSource estimated)
#[rt::test]
async fn a_codex_session_is_priced_from_the_cost_table() {
    let api = codex_api(vec![
        // 1M fresh input, 200k cached (in inputTokens), 100k output at gpt-5.6-sol ($5 / $0.5 / $30 per M).
        a_turn("t1", json!({ "tokenUsage": usage(1_200_000, 100_000, json!({ "cachedInputTokens": 200_000, "reasoningTokens": 40_000 })) })),
        used("t2", 0, 0),
        a_turn("t3", json!({ "state": "running", "completedAt": null })),
    ]);
    no_quota(&api);
    assert_eq!(session(&api).await, json!({
        "sessionId": "s1", "agent": "codex", "model": "gpt-5.6-sol", "turnsCounted": 3, "partial": false,
        "inputTokens": 1_200_000, "outputTokens": 100_000, "cachedInputTokens": 200_000, "cacheCreationTokens": 0, "reasoningTokens": 40_000,
        "costUsd": 8.1, "costSource": "estimated", "estimatedUsd": 8.1, "turnsWithoutUsage": 1, "mainAgentOnly": true
    }));
    // A sessionId alone means the session view; quota is not read.
    assert!(!asked(&api, "/api/usage"));
}

/// get_usage session: a per-turn reported cost (OpenCode, Grok) wins; reported + estimated is mixed; a turn's own model prices it;
/// unpriced and partial are said
#[rt::test]
async fn a_reported_cost_wins() {
    let ask = json!({ "include": ["session"], "sessionId": "s1" });
    let turns = vec![with(used("t1", 10, 5), json!({ "totalCostUsd": 0.42 })), a_turn("t2", json!({ "totalCostUsd": 0.08 }))];
    let reported = run(&session_api("grok", "grok-4.6", turns, json!({})), ask.clone()).await["session"].take();
    assert_eq!(reported["costUsd"], 0.5);
    assert_eq!(reported["costSource"], "reported");
    assert_eq!(reported.get("estimatedUsd"), None);
    let turns = vec![
        with(used("t1", 1_000_000, 0), json!({ "totalCostUsd": 1 })),
        with(used("t2", 1_000_000, 0), json!({ "model": "gpt-5.6-luna" })),
        with(used("t3", 5, 5), json!({ "model": "no-such-model" })),
    ];
    let older = json!({ "history": { "indexed": true, "hasOlder": true, "beforeCursor": "c", "oldestRetainedOrdinal": 4, "totalTurns": 9 } });
    let mixed = run(&session_api("opencode", SOL, turns, older), ask).await["session"].take();
    assert_eq!(mixed["costSource"], "mixed");
    assert_eq!(mixed["costUsd"], 2, "$1 reported + 1M luna input at $1/M");
    assert_eq!(mixed["unpricedTurns"], 1);
    assert_eq!(mixed["partial"], true, "older turns lie outside the snapshot");
    assert_eq!(mixed["totalTurns"], 9);
    let none = session(&session_api("codex", "no-such-model", vec![used("t1", 5, 5)], json!({}))).await;
    assert_eq!((&none["costUsd"], none.get("costSource"), &none["unpricedTurns"]), (&Value::Null, None, &json!(1)));
}

struct ClaudeTokens {
    input: i64,
    read: i64,
    write: i64,
    output: i64,
}

/// The Claude CLI's `result.total_cost_usd` is CUMULATIVE per CLI process: fixture 11
/// (`test/fixtures/claude/11-resume-and-fork.ndjson`) reports 0.0348223 then 0.0455023 in one process, then 0.0108531 after a resume. The
/// per-turn `usage` blocks of those frames (claude-sonnet-5; cache writes at the 1-hour TTL) are what the turns carry.
const FIXTURE_11: [(ClaudeTokens, f64); 3] = [
    (ClaudeTokens { input: 2, read: 30_681, write: 4_159, output: 4 }, 0.03482230000000001),
    (ClaudeTokens { input: 2, read: 34_840, write: 27, output: 4 }, 0.04550230000000001),
    (ClaudeTokens { input: 2, read: 34_867, write: 27, output: 15 }, 0.010853100000000001),
];

fn claude_turn(id: &str, t: &ClaudeTokens, over: Value) -> Value {
    let cached = json!({ "cachedInputTokens": t.read, "cacheCreationTokens": t.write });
    with(a_turn(id, json!({ "tokenUsage": usage(t.input + t.read + t.write, t.output, cached) })), over)
}

/// get_usage session: a Claude session is priced from its turns' own tokens, never by summing the CLI's cumulative total_cost_usd
/// (fixtures 11, 12, 17, 19)
#[rt::test]
async fn a_claude_session_is_priced_from_its_tokens() {
    let turns = FIXTURE_11.iter().enumerate().map(|(i, (tokens, total))| claude_turn(&format!("t{i}"), tokens, json!({ "totalCostUsd": total }))).collect();
    let r = session(&session_api("claude", "claude-sonnet-5", turns, json!({}))).await;
    assert_eq!(r["costSource"], "estimated");
    // The per-turn costs the fixture's cumulative totals imply for the sonnet model (process 1: 0.0342243, then +0.01068; process 2:
    // 0.0108531).
    assert_eq!(r["costUsd"], 0.0558);
    assert!((r["estimatedUsd"].as_f64().unwrap() - (0.0342243 + 0.01068 + 0.0108531)).abs() < 0.0001);
    let summed: f64 = FIXTURE_11.iter().map(|(_, total)| total).sum();
    assert!(summed > r["costUsd"].as_f64().unwrap() * 1.6, "summing the cumulative values would report {summed}");
    let tokens = ["inputTokens", "cachedInputTokens", "cacheCreationTokens", "outputTokens"].map(|key| r[key].as_i64().unwrap());
    assert_eq!(tokens, [6 + 100_388 + 4_213, 100_388, 4_213, 23]);
    // Fixtures 17 and 19 (two turns each, one process): the tokens of both turns are summed, the cumulative costs never.
    let opus = |total: f64| json!({ "totalCostUsd": total, "model": "claude-opus-5-5" });
    let turns = vec![
        claude_turn("t1", &ClaudeTokens { input: 4, read: 29_426, write: 6_900, output: 333 }, opus(0.06897020000000001)),
        claude_turn("t2", &ClaudeTokens { input: 4, read: 18_714, write: 954, output: 33 }, opus(0.161081)),
    ];
    let workflow = session(&session_api("claude", SOL, turns, json!({}))).await;
    let counted = ["outputTokens", "cachedInputTokens", "cacheCreationTokens", "costSource"].map(|key| workflow[key].clone());
    assert_eq!(counted, [json!(366), json!(48_140), json!(7_854), json!("estimated")]);
    // Turn 1 is exactly the CLI's opus charge; turn 2's cumulative also carries the workflow's agents, which no main-agent usage holds
    // (hence mainAgentOnly: the estimate is a floor).
    let cost = workflow["costUsd"].as_f64().unwrap();
    assert_eq!(cost, ((0.0677612 + 0.0120508) * 10_000.0_f64).round() / 10_000.0);
    assert!(cost < 0.161081 + 0.06897020000000001 - 0.05, "not the sum of the cumulative totals");
}

/// get_usage session: a Claude alias slug is priced as the model the provider catalogue resolves it to
#[rt::test]
async fn a_claude_alias_is_priced_as_its_model() {
    let providers = json!({ "hostInstanceId": "h", "providers": [{
        "id": "claude", "installed": true, "status": "ready", "auth": { "status": "authenticated" },
        "models": [{ "slug": "default", "name": "Default · Sonnet", "subProvider": "claude-sonnet-5", "capabilities": null }, { "slug": "opus", "name": "Opus", "capabilities": null }]
    }] });
    let api = |model: &str, over: Value| {
        let api = session_api("claude", model, vec![claude_turn("t1", &FIXTURE_11[0].0, over)], json!({}));
        api.on(Get, "/api/agent/providers", reply(200, providers.clone()))
    };
    assert_eq!(session(&api("default", json!({ "totalCostUsd": 0.0348 }))).await["costUsd"], 0.0342);
    let alias = session(&api("opus", json!({}))).await;
    // An alias the catalogue does not resolve stays unpriced, never guessed.
    assert_eq!((&alias["costUsd"], &alias["unpricedTurns"]), (&Value::Null, &json!(1)));
}

/// get_usage session: Codex cache-written tokens bill at the input price (its row has no cache-write rate), as the Cost tab counts them
#[rt::test]
async fn codex_cache_writes_bill_as_input() {
    let written = json!({ "tokenUsage": usage(1_000_000, 0, json!({ "cacheCreationTokens": 400_000 })) });
    let r = session(&codex_api(vec![a_turn("t1", written)])).await;
    assert_eq!(r["costUsd"], 5, "1M input at $5/M, the 400k written ones included");
}

/// get_usage session needs a sessionId and a chat session; its scope is that session's metadata
#[rt::test]
async fn the_session_view_needs_a_session() {
    let api = codex_api(vec![]);
    let run = async |args| run_at(&api, args, NOW, ToolCaller::External).await;
    refused(run(json!({ "include": ["session"] })).await, "INVALID_ARGUMENT");
    // A sessionId the call would ignore is refused, in scope too (before any card).
    assert!(refused(run(json!({ "include": ["quota"], "sessionId": "s1" })).await, "INVALID_ARGUMENT").contains("sessionId"));
    refused(scope(&api, json!({ "include": ["cost"], "sessionId": "s1" })).await, "INVALID_ARGUMENT");
    refused(run(json!({ "sessionId": "nope" })).await, "SESSION_NOT_FOUND");
    let metadata = |sessions: Vec<String>| ScopeClaim { sessions, reads: ScopeReads::Metadata, ..Default::default() };
    assert_eq!(scope(&api, json!({ "sessionId": "s1" })).await.unwrap(), metadata(vec!["s1".into()]));
    assert_eq!(scope(&api, json!({})).await.unwrap(), metadata(vec![]));
}

/// get_usage session: mainAgentOnly always, with the turns that ran subagents and the conversation's compactions counted (the estimate
/// is a floor there)
#[rt::test]
async fn subagent_turns_and_compactions_are_counted() {
    let compaction = |id: &str, state: &str| {
        json!({
            "kind": "activity", "id": id, "tone": "info", "activityKind": "context-compaction", "summary": "Compacted", "payload": { "state": state },
            "turnId": "t2", "createdAt": "2026-10-15T00:00:00.000Z", "updatedAt": "2026-10-15T00:00:00.000Z"
        })
    };
    let turns = vec![a_turn("t1", json!({ "tokenUsage": usage(10, 5, json!({ "hasSubagents": true })) })), used("t2", 10, 5)];
    let items = json!({ "items": [compaction("k1", "compacted"), compaction("k2", "compacting")] });
    let r = session(&session_api("codex", SOL, turns, items)).await;
    let counted = |r: &Value| json!([r["mainAgentOnly"], r["turnsWithSubagents"], r["compactions"]]);
    assert_eq!(counted(&r), json!([true, 1, 1]), "only a settled compaction counts");
    let plain = session(&codex_api(vec![used("t1", 1, 1)])).await;
    assert_eq!(counted(&plain), json!([true, null, null]));
}
