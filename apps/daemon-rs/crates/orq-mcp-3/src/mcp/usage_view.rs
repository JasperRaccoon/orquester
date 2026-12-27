//! Port of apps/daemon/src/mcp/usage-view.ts
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentAccount, ChatThreadUsageResponse, ScopedUsageWindow, UsageAccount, UsageAggregate, UsageResponse, UsageTokensResponse, UsageWindow};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, ThreadSnapshotPayload, is_settled_conversation_compaction};
use orq_mcp_1::mcp::result::result_bytes;
// The Cost tab's own price table (API-equivalent USD per token class): one table for both views.
use orq_root_1::usage_pricing::{SliceTokens, estimate_cost_parts};
use rt::{date, intl, json, num};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;

/// One quota window. `resets_in` is the top-bar countdown without its "Resets in" prefix.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindowView {
    pub id: String,
    pub label: String,
    pub percent_used: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_in: Option<String>,
}

/// One account's windows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAccountView {
    pub id: String,
    pub label: String,
    pub available: bool,
    pub stale: bool,
    pub windows: Vec<UsageWindowView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_minutes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_reauth: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// One agent's quota. `windows` only when it has neither accounts nor a system row.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAgentView {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub stale: bool,
    pub accounts: Vec<UsageAccountView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_minutes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<UsageAccountView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate: Option<UsageAggregate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<Vec<UsageWindowView>>,
}

/// [`usage_view`]'s `{agents}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageView {
    pub agents: Vec<UsageAgentView>,
}

/// [`usage_view`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UsageViewOptions {
    /// `Some(false)` (chat callers) leaves every account's email out.
    pub with_email: Option<bool>,
}

/// An agent's name as the usage widget shows it; `None` for one it has no name for.
fn agent_name(id: &str) -> Option<&'static str> {
    match id {
        "claude" => Some("Claude Code"),
        "codex" => Some("Codex"),
        "grok" => Some("Grok Build"),
        "opencode" => Some("OpenCode"),
        _ => None,
    }
}

/// The top-bar countdown (`formatCountdown` in the UI) without the "Resets in" prefix.
fn format_resets_in(resets_at: &str, now: i64) -> Option<String> {
    let ms = date::parse_ms(resets_at)? - now;
    if ms <= 60_000 {
        return Some("now".into());
    }
    let mins = ms / 60_000;
    let (d, h, m) = (mins / 1_440, mins % 1_440 / 60, mins % 60);
    Some(match (d, h) {
        (1.., _) => format!("{d}d {h}h {m}m"),
        (_, 1..) => format!("{h}h {m}m"),
        _ => format!("{m}m"),
    })
}

fn age_minutes(as_of: &str, now: i64) -> Option<i64> {
    Some((now - date::parse_ms(as_of)?).div_euclid(60_000).max(0))
}

/// The text, unless absent or empty.
fn truthy(text: Option<&String>) -> Option<String> {
    text.filter(|text| !text.is_empty()).cloned()
}

fn window_view(id: &str, label: &str, percent: f64, resets_at: Option<&String>, now: i64) -> UsageWindowView {
    let resets_at = truthy(resets_at);
    let resets_in = resets_at.as_deref().and_then(|at| format_resets_in(at, now));
    UsageWindowView { id: id.into(), label: label.into(), percent_used: num::round_i64(percent), resets_at, resets_in }
}

fn windows(session: Option<&UsageWindow>, weekly: Option<&UsageWindow>, scoped: Option<&Vec<ScopedUsageWindow>>, now: i64) -> Vec<UsageWindowView> {
    let session = session.map(|w| window_view("session", "5h", w.percent, w.resets_at.as_ref(), now));
    let weekly = weekly.map(|w| window_view("weekly", "Week", w.percent, w.resets_at.as_ref(), now));
    let scoped = scoped.into_iter().flatten().map(|sw| window_view(&format!("scoped:{}", sw.label), &sw.label, sw.percent, sw.resets_at.as_ref(), now));
    session.into_iter().chain(weekly).chain(scoped).collect()
}

fn account_row(row: &UsageAccount, managed: Option<&AgentAccount>, now: i64, with_email: bool) -> UsageAccountView {
    let as_of = truthy(row.as_of.as_ref());
    UsageAccountView {
        id: row.id.clone(),
        label: row.label.as_ref().or(managed.map(|managed| &managed.label)).unwrap_or(&row.id).clone(),
        available: row.available,
        stale: row.stale,
        windows: windows(row.session.as_ref(), row.weekly.as_ref(), row.scoped_windows.as_ref(), now),
        plan: truthy(row.plan.as_ref()),
        age_minutes: as_of.as_deref().and_then(|as_of| age_minutes(as_of, now)),
        as_of,
        needs_reauth: managed.map(|managed| managed.needs_reauth),
        email: truthy(managed.filter(|_| with_email).and_then(|managed| managed.email.as_ref())),
    }
}

/// The quota windows as the usage widget shows them. `now` in epoch ms.
pub fn usage_view(res: &UsageResponse, accounts: &[AgentAccount], now: i64, opts: UsageViewOptions) -> UsageView {
    let with_email = opts.with_email != Some(false);
    let by_id: HashMap<&str, &AgentAccount> = accounts.iter().map(|a| (a.id.as_str(), a)).collect();
    let agents = res.agents.iter().map(|agent| {
        let rows = agent.accounts.iter().flatten();
        let accounts: Vec<_> = rows.map(|row| account_row(row, by_id.get(row.id.as_str()).copied(), now, with_email)).collect();
        let as_of = truthy(agent.as_of.as_ref());
        let system = agent.system.as_ref().map(|system| account_row(system, None, now, true));
        let own = (accounts.is_empty() && system.is_none())
            .then(|| windows(agent.session.as_ref(), agent.weekly.as_ref(), agent.scoped_windows.as_ref(), now));
        UsageAgentView {
            id: agent.id.clone(),
            name: agent_name(&agent.id).unwrap_or(&agent.id).into(),
            available: agent.available,
            stale: agent.stale,
            accounts,
            age_minutes: as_of.as_deref().and_then(|as_of| age_minutes(as_of, now)),
            as_of,
            plan: truthy(agent.plan.as_ref()),
            system,
            aggregate: agent.aggregate.clone(),
            windows: own,
        }
    });
    UsageView { agents: agents.collect() }
}

// Cost by day or ISO week (get_usage `cost`, the usage widget's Cost tab) and one session's usage (`session`)

/// The cost view's own budget, counted as `ok()` counts and 10 000 under its cap: an oversized table is shed here, whole buckets
/// oldest first, so it never reaches `ok()`'s last-resort cut. The head (at most 90 bucket totals, a few KB) is never shed.
const MAX_COST_VIEW_BYTES: i64 = 50_000;

fn round4(usd: f64) -> f64 {
    num::round(usd * 10_000.0) / 10_000.0
}

/// `YYYY-MM-DD` (UTC) → its ISO week, `YYYY-Www`, and that week's Monday.
fn iso_week(day: &str) -> (String, String) {
    const DAY_MS: i64 = 86_400_000;
    let date = date::Date::parse(&format!("{day}T00:00:00.000Z"));
    let weekday = (date.get_utc_day() + 6) % 7; // Monday 0 … Sunday 6
    let monday = date.ms().unwrap_or(0) - weekday * DAY_MS;
    // The ISO week-year is the year of the week's Thursday.
    let thursday = monday + 3 * DAY_MS;
    let year = date::Date::from_ms(thursday).get_utc_full_year();
    let week = 1 + (thursday - date::utc(year, 0, 1, 0, 0, 0, 0)).div_euclid(7 * DAY_MS);
    (format!("{year}-W{week:02}"), date::iso(monday)[..10].into())
}

rt::string_enum! {
    /// [`CostViewOptions::bucket`]: a UTC day or an ISO week.
    pub enum CostBucket { Day = "day", Week = "week" }
}

/// [`cost_view`]'s options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CostViewOptions {
    pub days: i64,
    pub bucket: CostBucket,
    /// Epoch ms.
    pub now: i64,
}

/// An agent counted from Orquester's own chats; `usage: None` when that source could not be read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CostChats {
    pub agent: String,
    pub usage: Option<ChatThreadUsageResponse>,
}

/// A cost row and where it came from: the Cost tab's transcript scan, or Orquester's own chat logs (`scoped`: the reported cost).
#[derive(Clone, Copy)]
struct CostRow<'a> {
    agent: &'a str,
    model: &'a str,
    day: &'a str,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    cost_usd: Option<f64>,
    scoped: bool,
}

const ORQUESTER_CHATS: &str = "orquester-chats";

/// What the cost view says of an agent counted from Orquester's own chats only.
fn orquester_chats_only_note(agent: &str) -> String {
    let name = agent_name(agent).unwrap_or(agent);
    format!(
        "{name}: Orquester chats only — the cost and tokens it reported per turn in Orquester's own agent chats (closed ones included). Its use outside Orquester (its own CLI) is not counted."
    )
}

/// The chat-log rows of an agent with no transcript scanner (Grok, OpenCode) as cost rows: the reported cost, input split into fresh
/// and cached (the adapters' input counts the cached tokens).
fn chat_rows_as_cost(chats: &ChatThreadUsageResponse) -> impl Iterator<Item = CostRow<'_>> {
    chats.rows.iter().map(|row| CostRow {
        agent: &chats.agent,
        model: &row.model,
        day: &row.day,
        input_tokens: (row.input_tokens - row.cached_input_tokens).max(0),
        output_tokens: row.output_tokens,
        cache_read_tokens: row.cached_input_tokens,
        cache_write_tokens: 0,
        cost_usd: row.cost_usd,
        scoped: true,
    })
}

/// An object of these fields, in this order.
fn object<const N: usize>(fields: [(&str, Value); N]) -> Map<String, Value> {
    fields.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}

/// `key: count`, unless it is 0.
fn add_count(view: &mut Map<String, Value>, key: &str, count: usize) {
    if count > 0 {
        view.insert(key.into(), count.into());
    }
}

impl CostRow<'_> {
    /// The row as listed under `key` (`day` or `week`): its bucket, its cost rounded.
    fn view(&self, key: &str, bucket: &str) -> Value {
        let mut row = object([
            ("agent", self.agent.into()),
            ("model", self.model.into()),
            (key, bucket.into()),
            ("inputTokens", self.input_tokens.into()),
            ("outputTokens", self.output_tokens.into()),
            ("cacheReadTokens", self.cache_read_tokens.into()),
            ("cacheWriteTokens", self.cache_write_tokens.into()),
            ("costUsd", self.cost_usd.map_or(Value::Null, |usd| json::number(round4(usd)))),
        ]);
        if self.scoped {
            row.insert("scope".into(), ORQUESTER_CHATS.into());
        }
        row.into()
    }
}

/// API-equivalent cost per agent and model, bucketed by UTC day or ISO week (UTC), over the last `days` UTC days; for weeks, from
/// the Monday of the first one (`since`: the first day counted). Unpriced models count as $0 in the totals and keep `costUsd: null`
/// on their rows. Over [`MAX_COST_VIEW_BYTES`] the rows lose whole buckets, oldest first (`truncated`, `rowsDropped`); the totals
/// still count every row.
pub fn cost_view(res: &UsageTokensResponse, opts: CostViewOptions, chats: &[CostChats]) -> Map<String, Value> {
    let today = date::Date::from_ms(opts.now);
    let first = date::utc(today.get_utc_full_year(), today.get_utc_month(), today.get_utc_date() - (opts.days - 1), 0, 0, 0, 0);
    let first_day = date::iso(first)[..10].to_owned();
    let by_day = opts.bucket == CostBucket::Day;
    // Weeks are whole: the window starts on the Monday of its first week, so no week is a partial sum (`since` says so).
    let start = if by_day { first_day } else { iso_week(&first_day).1 };
    let scanned = res.rows.iter().map(|row| CostRow {
        agent: &row.agent,
        model: &row.model,
        day: &row.day,
        input_tokens: row.input_tokens,
        output_tokens: row.output_tokens,
        cache_read_tokens: row.cache_read_tokens,
        cache_write_tokens: row.cache_write_tokens,
        cost_usd: row.cost_usd,
        scoped: false,
    });
    let reported = chats.iter().filter_map(|chat| chat.usage.as_ref()).flat_map(chat_rows_as_cost);
    // Newest first, so a cut below takes the oldest buckets; the daemon's order within a day is kept.
    let mut in_window: Vec<CostRow<'_>> = scanned.chain(reported).filter(|r| r.day >= start.as_str()).collect();
    in_window.sort_by(|a, b| b.day.cmp(a.day));
    let key_of = |day: &str| if by_day { day.to_owned() } else { iso_week(day).0 };
    // Each bucket's sum, and the first day seen of it.
    let mut totals: IndexMap<String, (f64, &str)> = IndexMap::new();
    for r in &in_window {
        totals.entry(key_of(r.day)).or_insert((0.0, r.day)).0 += r.cost_usd.unwrap_or(0.0);
    }
    totals.sort_by(|a, _, b, _| intl::locale_compare(a, b));
    let buckets = totals.iter().map(|(key, (usd, day))| {
        let usd = json::number(round4(*usd));
        let bucket = if by_day {
            object([("day", key.as_str().into()), ("usd", usd)])
        } else {
            object([("week", key.as_str().into()), ("from", iso_week(day).1.into()), ("usd", usd)])
        };
        Value::from(bucket)
    });
    let buckets = Value::Array(buckets.collect());
    let total_usd = round4(totals.values().fold(0.0, |sum, (usd, _)| sum + round4(*usd)));
    // Each row, with its bucket.
    let mut rows: Vec<(String, Value)> = Vec::new();
    if by_day {
        rows.extend(in_window.iter().map(|r| (r.day.to_owned(), r.view("day", r.day))));
    } else {
        // One row per agent, model and week, newest week first; a row is priced when any of its days is.
        let mut merged: IndexMap<String, (String, CostRow<'_>)> = IndexMap::new();
        for r in &in_window {
            let week = key_of(r.day);
            let blank = CostRow { input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, cost_usd: None, ..*r };
            let (_, row) = merged.entry(format!("{week}|{}|{}", r.agent, r.model)).or_insert((week, blank));
            row.input_tokens += r.input_tokens;
            row.output_tokens += r.output_tokens;
            row.cache_read_tokens += r.cache_read_tokens;
            row.cache_write_tokens += r.cache_write_tokens;
            if let Some(usd) = r.cost_usd {
                row.cost_usd = Some(row.cost_usd.unwrap_or(0.0) + usd);
            }
        }
        rows.extend(merged.into_values().map(|(week, row)| {
            let view = row.view("week", &week);
            (week, view)
        }));
    }
    // Agents counted from Orquester's own chats only say so, and an unreadable source says that.
    let chat_only = chats.iter().map(|CostChats { agent, usage }| {
        let mut only = object([("agent", agent.as_str().into()), ("scope", ORQUESTER_CHATS.into())]);
        if usage.is_some() {
            only.insert("note".into(), orquester_chats_only_note(agent).into());
        } else {
            let name = agent_name(agent).unwrap_or(agent);
            only.insert("unavailable".into(), true.into());
            only.insert("note".into(), format!("{name}'s usage from Orquester's chats could not be read; it is not counted.").into());
        }
        Value::from(only)
    });
    let mut head = object([
        ("asOf", res.as_of.as_str().into()),
        ("days", opts.days.into()),
        ("bucket", opts.bucket.as_str().into()),
        ("since", start.as_str().into()),
        ("totalUsd", json::number(total_usd)),
        (if by_day { "byDay" } else { "byWeek" }, buckets),
    ]);
    if !chats.is_empty() {
        head.insert("orquesterChatsOnly".into(), chat_only.collect());
    }
    let with_rows = |rows: &[(String, Value)]| {
        let mut view = head.clone();
        view.insert("rows".into(), rows.iter().map(|(_, row)| row.clone()).collect());
        view
    };
    let whole = with_rows(&rows);
    if result_bytes(&whole) <= MAX_COST_VIEW_BYTES {
        return whole;
    }
    // Over budget: drop whole buckets of rows, oldest first, until the rest fits. Each row is measured once, with the comma that joins
    // it; only the frame around the rows is re-measured, as rowsDropped's digits move.
    let row_bytes: Vec<i64> = rows.iter().map(|(_, row)| result_bytes(row) + 1).collect();
    let mut rows_bytes = row_bytes.iter().sum::<i64>() - 1; // n rows are joined by n - 1 commas
    let mut kept = rows.len();
    let cut = |kept: usize, listed: &[(String, Value)]| {
        let mut view = with_rows(listed);
        view.insert("truncated".into(), true.into());
        view.insert("rowsDropped".into(), (rows.len() - kept).into());
        view
    };
    while let Some((oldest, _)) = rows[..kept].last() {
        while kept > 0 && rows[kept - 1].0 == *oldest {
            kept -= 1;
            rows_bytes -= row_bytes[kept];
        }
        if result_bytes(&cut(kept, &[])) + rows_bytes <= MAX_COST_VIEW_BYTES {
            break;
        }
    }
    cut(kept, &rows[..kept])
}

/// A model's price for `tokens` (fresh `input`, `output`, `cache_read` and `cache_write`), or `None` when the table has no price.
fn price_turn(model: &str, tokens: SliceTokens, writes_one_hour: bool) -> Option<f64> {
    // A model whose price row has no cache-write rate (Codex's) bills written tokens as input, as the Cost tab counts them.
    let one_hour = |written: i64| if writes_one_hour { written } else { 0 };
    let probe = SliceTokens { cache_write: 1_000_000, cache_write1h: one_hour(1_000_000), ..Default::default() };
    let as_input = estimate_cost_parts(model, &probe).is_some_and(|rate| rate.cache == 0.0);
    let priced = if as_input {
        SliceTokens { input: tokens.input + tokens.cache_write, cache_write: 0, cache_write1h: 0, ..tokens }
    } else {
        SliceTokens { cache_write1h: one_hour(tokens.cache_write), ..tokens }
    };
    let parts = estimate_cost_parts(model, &priced)?;
    Some(parts.input + parts.output + parts.cache)
}

/// [`session_usage_view`]'s options.
#[derive(Clone, Copy, Default)]
pub struct SessionUsageViewOptions<'a> {
    /// A model slug as the provider catalogue resolves it (`opus` → the `claude-…` id it runs). Default: the slug itself.
    pub resolve_model: Option<&'a dyn Fn(&str) -> String>,
}

/// One chat session's token usage and cost (get_usage `session`): the per-turn `token_usage` of the turns its snapshot holds, summed
/// (`turnsCounted`; `partial` when older turns lie outside the snapshot's window). Reads its `head`, `turns`, `history` and `items`.
///
/// Cost per turn:
/// - **Claude**: always the API-equivalent ESTIMATE from the turn's own tokens and the Cost tab's price table. The turn's
///   `total_cost_usd` is the CLI result's, which is CUMULATIVE per CLI process (fixture 11: 0.0348 then 0.0455 in one process, 0.0109
///   after a resume): summing it overstates, so it is never used. Claude Code writes the conversation's prompt cache with the 1-hour
///   TTL (every result frame of fixtures 11, 12, 17, 19), so cache writes are priced at that rate. The model is the turn's (else the
///   head's) slug through `resolve_model`.
/// - **Other agents** (OpenCode, Grok report a per-turn cost): the provider's `total_cost_usd` where reported, else the estimate
///   (Codex reports tokens only).
///
/// `costSource`: `reported`, `estimated` or `mixed`. A turn neither reported nor priceable counts in `unpricedTurns` and adds $0;
/// with no priced turn `costUsd` is null. `mainAgentOnly: true` always: turn usage is the main agent's, so `turnsWithSubagents` and
/// `compactions` (settled conversation compactions in the snapshot) say where the totals and the estimate are a floor.
pub fn session_usage_view(snapshot: &ThreadSnapshotPayload, opts: SessionUsageViewOptions<'_>) -> Map<String, Value> {
    let head = &snapshot.head;
    let claude = head.adapter == AgentAdapterId::Claude;
    let (mut input_tokens, mut output_tokens, mut cached_input_tokens, mut cache_creation_tokens, mut reasoning_tokens) = (0, 0, 0, 0, 0);
    let (mut reported, mut estimated) = (0.0, 0.0);
    let (mut reported_turns, mut estimated_turns, mut unpriced_turns, mut turns_without_usage, mut turns_with_subagents) = (0, 0, 0, 0, 0);
    for turn in &snapshot.turns {
        let usage = turn.token_usage.as_ref();
        if usage.is_some_and(|usage| usage.has_subagents) {
            turns_with_subagents += 1;
        }
        let (input, output) = (usage.and_then(|usage| usage.input_tokens), usage.and_then(|usage| usage.output_tokens));
        let has_tokens = input.is_some() || output.is_some();
        let reported_cost = turn.total_cost_usd.filter(|usd| !claude && usd.is_finite());
        if !has_tokens && reported_cost.is_none() {
            turns_without_usage += 1;
            continue;
        }
        let (input, output) = (input.unwrap_or(0), output.unwrap_or(0));
        let cached = usage.and_then(|usage| usage.cached_input_tokens).unwrap_or(0);
        let written = usage.and_then(|usage| usage.cache_creation_tokens).unwrap_or(0);
        if has_tokens {
            input_tokens += input;
            output_tokens += output;
            cached_input_tokens += cached;
            cache_creation_tokens += written;
            reasoning_tokens += usage.and_then(|usage| usage.reasoning_tokens).unwrap_or(0);
        }
        if let Some(usd) = reported_cost {
            reported += usd;
            reported_turns += 1;
            continue;
        }
        // `input_tokens` holds the cached and cache-written tokens too (the adapters' convention): the fresh rest bills as input.
        let slug = json::non_empty(turn.model.as_deref()).unwrap_or(&head.model_selection.model);
        let model = opts.resolve_model.map_or_else(|| slug.to_owned(), |resolve| resolve(slug));
        let tokens = SliceTokens { input: (input - cached - written).max(0), output, cache_read: cached, cache_write: written, cache_write1h: 0 };
        if let Some(cost) = price_turn(&model, tokens, claude) {
            estimated += cost;
            estimated_turns += 1;
        } else {
            unpriced_turns += 1;
        }
    }
    let compactions = snapshot.items.iter().filter(|item| is_settled_conversation_compaction(item)).count();
    let cost_source = match (reported_turns > 0, estimated_turns > 0) {
        (true, true) => Some("mixed"),
        (true, false) => Some("reported"),
        (false, true) => Some("estimated"),
        (false, false) => None,
    };
    let turns_counted = snapshot.turns.len() as i64;
    let mut view = object([
        ("sessionId", head.id.as_str().into()),
        ("agent", head.ref_id.as_str().into()),
        ("model", head.model_selection.model.as_str().into()),
        ("turnsCounted", turns_counted.into()),
    ]);
    if let Some(history) = &snapshot.history {
        view.insert("totalTurns".into(), history.total_turns.max(turns_counted).into());
    }
    view.extend(object([
        ("partial", snapshot.history.as_ref().is_some_and(|history| history.has_older).into()),
        ("inputTokens", input_tokens.into()),
        ("outputTokens", output_tokens.into()),
        ("cachedInputTokens", cached_input_tokens.into()),
        ("cacheCreationTokens", cache_creation_tokens.into()),
        ("reasoningTokens", reasoning_tokens.into()),
        ("costUsd", cost_source.map_or(Value::Null, |_| json::number(round4(reported + estimated)))),
    ]));
    if let Some(source) = cost_source {
        view.insert("costSource".into(), source.into());
    }
    if estimated_turns > 0 {
        view.insert("estimatedUsd".into(), json::number(round4(estimated)));
    }
    add_count(&mut view, "unpricedTurns", unpriced_turns);
    add_count(&mut view, "turnsWithoutUsage", turns_without_usage);
    // Every turn's usage is the main agent's (`usageScope: "main_agent"`): subagents' and compactions' tokens are not in it, so the
    // totals and an estimate are a floor where either happened.
    view.insert("mainAgentOnly".into(), true.into());
    add_count(&mut view, "turnsWithSubagents", turns_with_subagents);
    add_count(&mut view, "compactions", compactions);
    view
}

#[cfg(test)]
#[path = "usage_view_test.rs"]
mod usage_view_test;
