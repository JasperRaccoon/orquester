//! Port of apps/daemon/src/usage-parse.ts
use orq_api_5::api_pkg::{AgentUsage, ScopedUsageWindow, UsageWindow};
use rt::date::{self, Date};
use rt::{json, num, re, str16};
use rt::Result;
use serde_json::Value;

/// The plan fields of a Claude credential file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeCreds {
    pub subscription_type: Option<String>,
    pub rate_limit_tier: Option<String>,
}

/// 0–100, or `None` when absent/garbage. Drops the leak-bug value (>101) and clamps 100–101→100.
fn clamp_percent(v: Option<&Value>) -> Option<f64> {
    let v = v.and_then(json::num).filter(|v| v.is_finite())?;
    if v > 101.0 {
        return None;
    }
    if v >= 100.0 {
        return Some(100.0);
    }
    Some(if v < 0.0 { 0.0 } else { v })
}

fn iso_or_undefined(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty() && !date::parse(s).is_nan()).map(str::to_owned)
}

fn epoch_seconds_to_iso(v: Option<&Value>) -> Result<Option<String>> {
    v.and_then(json::num).filter(|v| v.is_finite()).map(|v| Date::new(v * 1000.0).to_iso_string()).transpose()
}

/// `s.charAt(0).toUpperCase() + s.slice(1)`.
fn capitalized(s: &str) -> String {
    str16::char_at(s, 0).to_uppercase() + &str16::slice_from(s, 1)
}

/// `value?.[key]` for a value that may be missing.
fn at<'v>(value: Option<&'v Value>, path: &[&str]) -> Option<&'v Value> {
    value.and_then(|v| json::get(v, path))
}
/// "Max 20x", "Pro", …
pub fn claude_plan_label(creds: &ClaudeCreds) -> Option<String> {
    let base = capitalized(creds.subscription_type.as_deref().filter(|t| !t.is_empty())?);
    Some(match re!(r"(\d+)\s*x", "i").exec(creds.rate_limit_tier.as_deref().unwrap_or("")) {
        Some(m) => format!("{base} {}x", m.str(1)),
        None => base,
    })
}

fn codex_plan_label(plan_type: Option<&Value>) -> Option<String> {
    plan_type.and_then(Value::as_str).filter(|t| !t.is_empty()).map(capitalized)
}
/// A window whose reset time has passed no longer describes current usage (the quota re-filled); serving it would keep e.g. a
/// pre-reset 100% alive. Windows without a parseable resetsAt are assumed current.
pub fn current_window(w: Option<&UsageWindow>, now: i64) -> Option<UsageWindow> {
    let w = w?;
    let passed = w.resets_at.as_deref().and_then(date::parse_ms).is_some_and(|t| t <= now);
    if passed { None } else { Some(w.clone()) }
}

/// The rolling 5h window has no schedule: once its reset passes the quota is whole again and nothing runs until the next message,
/// which the endpoint itself reports as 0% with no reset. So an expired one reads that, not absent.
pub fn current_session_window(w: Option<&UsageWindow>, now: i64) -> Option<UsageWindow> {
    let w = w?;
    if current_window(Some(w), now).is_some() {
        return Some(w.clone());
    }
    Some(UsageWindow { percent: 0.0, window_minutes: w.window_minutes, ..Default::default() })
}

/// Still-current scoped windows, or `None` when none survive (so a stale reading never keeps e.g. a pre-reset Fable 100% alive past
/// its window).
pub fn current_scoped_windows(windows: Option<&[ScopedUsageWindow]>, now: i64) -> Option<Vec<ScopedUsageWindow>> {
    let kept: Vec<_> = windows.unwrap_or_default().iter().filter(|w| current_window(Some(&w.window), now).is_some()).cloned().collect();
    if kept.is_empty() { None } else { Some(kept) }
}

/// Claude's account windows have fixed lengths: the session is 5 hours, the weekly ones 7 days.
pub const CLAUDE_SESSION_WINDOW_MINUTES: f64 = 5.0 * 60.0;
pub const CLAUDE_WEEKLY_WINDOW_MINUTES: f64 = 7.0 * 24.0 * 60.0;

/// The answer of Claude's OAuth usage endpoint.
pub fn parse_claude_usage(body: &Value, creds: &ClaudeCreds, now: i64) -> AgentUsage {
    let window = |percent, resets_at, minutes| UsageWindow { percent, resets_at, window_minutes: Some(minutes), ..Default::default() };
    let mut session = None;
    let mut weekly = None;
    let limits = json::get_array(body, &["limits"]);

    // Model-scoped weekly caps (e.g. Fable on Max plans) exist ONLY as limits[] entries, so scan for them regardless of which
    // branch fills session/weekly.
    let mut scoped = Vec::new();
    for lim in limits.into_iter().flatten() {
        if json::get_str(lim, &["kind"]) != Some("weekly_scoped") {
            continue;
        }
        let Some(label) = json::get_str(lim, &["scope", "model", "display_name"]).filter(|l| !l.is_empty()) else { continue };
        let Some(p) = clamp_percent(lim.get("percent")) else { continue };
        scoped.push(ScopedUsageWindow { window: window(p, iso_or_undefined(lim.get("resets_at")), CLAUDE_WEEKLY_WINDOW_MINUTES), label: label.to_owned() });
    }

    let (five_hour, seven_day) = (body.get("five_hour"), body.get("seven_day"));
    if json::truthy_opt(five_hour) || json::truthy_opt(seven_day) {
        if let Some(s) = clamp_percent(at(five_hour, &["utilization"])) {
            session = Some(window(s, iso_or_undefined(at(five_hour, &["resets_at"])), CLAUDE_SESSION_WINDOW_MINUTES));
        }
        if let Some(w) = clamp_percent(at(seven_day, &["utilization"])) {
            weekly = Some(window(w, iso_or_undefined(at(seven_day, &["resets_at"])), CLAUDE_WEEKLY_WINDOW_MINUTES));
        }
    } else {
        for lim in limits.into_iter().flatten() {
            let Some(p) = clamp_percent(lim.get("percent")) else { continue };
            let resets_at = iso_or_undefined(lim.get("resets_at"));
            match json::get_str(lim, &["kind"]) {
                Some("session") => session = Some(window(p, resets_at, CLAUDE_SESSION_WINDOW_MINUTES)),
                Some("weekly_all") => weekly = Some(window(p, resets_at, CLAUDE_WEEKLY_WINDOW_MINUTES)),
                _ => {}
            }
        }
    }

    let session = current_window(session.as_ref(), now);
    let weekly = current_window(weekly.as_ref(), now);
    let scoped_windows = current_scoped_windows(Some(&scoped), now);
    AgentUsage {
        id: "claude".into(),
        available: session.is_some() || weekly.is_some() || scoped_windows.is_some(),
        stale: false,
        plan: claude_plan_label(creds),
        session,
        weekly,
        scoped_windows,
        ..Default::default()
    }
}

/// The window's length as the provider states it, in whole minutes (absent when it does not).
fn with_window_minutes(win: UsageWindow, limit_seconds: Option<f64>) -> UsageWindow {
    match limit_seconds {
        Some(seconds) => UsageWindow { window_minutes: Some(num::round(seconds / 60.0)), ..win },
        None => win,
    }
}

fn codex_window(w: Option<&Value>, now: i64) -> Result<Option<UsageWindow>> {
    let Some(w) = w.filter(|w| json::truthy(w)) else { return Ok(None) };
    let resets_at = epoch_seconds_to_iso(w.get("resets_at"))?;
    if resets_at.as_deref().is_some_and(|at| date::parse(at) < now as f64) {
        return Ok(None); // stale window
    }
    Ok(clamp_percent(w.get("used_percent"))
        .map(|percent| with_window_minutes(UsageWindow { percent, resets_at, ..Default::default() }, codex_limit_seconds(Some(w)))))
}

/// Codex historically mapped primary→session (5h) and secondary→weekly (7d). Some plans (and current Pro/Plus) expose only a
/// weekly pool, still under `primary` / `primary_window`. Classify each raw window by its advertised duration so a week-only plan
/// lands in `weekly` instead of the 5h slot:
///  - WHAM HTTP: `limit_window_seconds`
///  - rollout token_count: `window_minutes`
///
/// When duration is missing, fall back to remaining time until reset: a real 5h window never has >6h left.
const SESSION_WINDOW_MAX_SECONDS: f64 = 12.0 * 60.0 * 60.0;
const SESSION_REMAINING_MAX_MS: f64 = 6.0 * 60.0 * 60.0 * 1000.0;

fn codex_limit_seconds(w: Option<&Value>) -> Option<f64> {
    let w = w?;
    let positive = |v: Option<&Value>| v.and_then(json::num).filter(|n| n.is_finite() && *n > 0.0);
    if let Some(seconds) = positive(w.get("limit_window_seconds")) {
        return Some(seconds);
    }
    // Rollout JSONL token_count events use window_minutes (5h=300, week=10080).
    let minutes = w.get("window_minutes").filter(|v| !v.is_null()).or_else(|| w.get("limit_minutes"));
    positive(minutes).map(|minutes| minutes * 60.0)
}

#[derive(Clone, Copy, PartialEq)]
enum CodexSlot {
    Session,
    Weekly,
}

fn codex_slot_for(win: &UsageWindow, limit_seconds: Option<f64>, now: i64) -> CodexSlot {
    if let Some(seconds) = limit_seconds {
        return if seconds <= SESSION_WINDOW_MAX_SECONDS { CodexSlot::Session } else { CodexSlot::Weekly };
    }
    if let Some(resets_at) = win.resets_at.as_deref().filter(|at| !at.is_empty()) {
        let remaining = date::parse(resets_at) - now as f64;
        if remaining.is_finite() && remaining > SESSION_REMAINING_MAX_MS {
            return CodexSlot::Weekly;
        }
    }
    CodexSlot::Session
}

/// Slot raw Codex windows into (session, weekly) by duration. Primary/secondary only decides when both look like the 5h window: a weekly
/// one does too in its last hours, when its length is not stated.
fn assign_codex_windows(windows: [(Option<UsageWindow>, Option<f64>); 2], now: i64) -> (Option<UsageWindow>, Option<UsageWindow>) {
    let primary_stated = windows[0].1.is_some();
    let mut session = None;
    let mut weekly = None;
    for (win, limit_seconds) in windows {
        let Some(win) = win else { continue };
        match codex_slot_for(&win, limit_seconds, now) {
            CodexSlot::Weekly => weekly = Some(win),
            CodexSlot::Session if session.is_none() => session = Some(win),
            CodexSlot::Session if limit_seconds.is_none() => weekly = Some(win),
            CodexSlot::Session if primary_stated => session = Some(win),
            CodexSlot::Session => weekly = session.replace(win),
        }
    }
    (session, weekly)
}
/// The `rate_limits` of a Codex rollout `token_count` event. Fails with a `RangeError` when a reset time is no valid date.
pub fn parse_codex_usage(rate_limits: &Value, now: i64) -> Result<AgentUsage> {
    let (primary, secondary) = (rate_limits.get("primary"), rate_limits.get("secondary"));
    let windows = [(codex_window(primary, now)?, codex_limit_seconds(primary)), (codex_window(secondary, now)?, codex_limit_seconds(secondary))];
    let (session, weekly) = assign_codex_windows(windows, now);
    Ok(AgentUsage {
        id: "codex".into(),
        available: session.is_some() || weekly.is_some(),
        stale: false,
        plan: codex_plan_label(rate_limits.get("plan_type")),
        session,
        weekly,
        ..Default::default()
    })
}

fn wham_window(w: Option<&Value>, now: i64) -> Result<Option<UsageWindow>> {
    let Some(pct) = at(w, &["used_percent"]).and_then(json::num) else { return Ok(None) };
    let mut win = UsageWindow { percent: num::max(0.0, num::min(100.0, pct)), ..Default::default() };
    if let Some(reset_sec) = at(w, &["reset_at"]).and_then(json::num)
        && reset_sec * 1000.0 > (now - 86_400_000) as f64
    {
        win.resets_at = Some(Date::new(reset_sec * 1000.0).to_iso_string()?);
    }
    Ok(Some(with_window_minutes(win, codex_limit_seconds(w))))
}
/// The answer of the ChatGPT backend's usage endpoint. Fails with a `RangeError` when a reset time is no valid date.
pub fn parse_codex_wham_usage(json: &Value, now: i64) -> Result<AgentUsage> {
    let window = |key: &str| json::get(json, &["rate_limit", key]);
    let (primary, secondary) = (window("primary_window"), window("secondary_window"));
    let windows = [(wham_window(primary, now)?, codex_limit_seconds(primary)), (wham_window(secondary, now)?, codex_limit_seconds(secondary))];
    let (session, weekly) = assign_codex_windows(windows, now);
    let available = session.is_some() || weekly.is_some();
    Ok(AgentUsage {
        id: "codex".into(),
        available,
        stale: false,
        plan: codex_plan_label(json.get("plan_type")),
        session,
        weekly,
        as_of: available.then(|| date::iso(now)),
        ..Default::default()
    })
}

/// Grok Build subscription usage from `GET {cli-chat-proxy}/billing?format=credits` (the endpoint behind the grok CLI's own /usage
/// command). Paid SuperGrok tiers expose exactly ONE window, a shared credit pool over `currentPeriod` (weekly today), so it lands
/// in the `weekly` slot and `session` stays null. Proto3 gotcha: an omitted `creditUsagePercent` on a live period means 0%, not
/// "unknown": never render it as unavailable.
pub fn parse_grok_billing(json: &Value, now: i64) -> AgentUsage {
    let mut weekly = None;
    if let Some(cfg) = json.get("config").filter(|c| c.is_object() || c.is_array()) {
        let period = |key: &str| json::get(cfg, &["currentPeriod", key]);
        let used = cfg.get("creditUsagePercent").filter(|v| !v.is_null());
        if let Some(percent) = if used.is_some() { clamp_percent(used) } else { Some(0.0) } {
            let resets_at = iso_or_undefined(period("end").filter(|v| !v.is_null()).or_else(|| cfg.get("billingPeriodEnd")));
            let mut window = UsageWindow { percent, resets_at, ..Default::default() };
            // The period's length, when it states both ends.
            if let (Some(start), Some(end)) = (iso_or_undefined(period("start")), iso_or_undefined(period("end"))) {
                let minutes = num::round((date::parse(&end) - date::parse(&start)) / 60_000.0);
                if minutes > 0.0 {
                    window.window_minutes = Some(minutes);
                }
            }
            weekly = Some(window);
        }
    }
    let weekly = current_window(weekly.as_ref(), now);
    AgentUsage {
        id: "grok".into(),
        available: weekly.is_some(),
        stale: false,
        plan: json::get_str(json, &["subscriptionTier"]).filter(|t| !t.is_empty()).map(str::to_owned),
        session: None,
        as_of: weekly.as_ref().map(|_| date::iso(now)),
        weekly,
        ..Default::default()
    }
}

/// A rollout's token count.
#[derive(Clone, Debug)]
pub struct CodexTokenCount {
    pub rate_limits: Value,
    /// When it was logged (ms epoch, NaN when the line does not say).
    pub at: f64,
}

/// Scan rollout JSONL lines from the end for the last token_count event's rate_limits, and when it was logged.
pub fn find_last_codex_token_count(lines: &[&str]) -> Option<CodexTokenCount> {
    for line in lines.iter().rev() {
        let line = str16::trim(line);
        if line.is_empty() {
            continue;
        }
        let Ok(obj) = json::parse(line) else { continue };
        if json::get_str(&obj, &["type"]) == Some("event_msg") && json::get_str(&obj, &["payload", "type"]) == Some("token_count") {
            let rate_limits = json::get(&obj, &["payload", "rate_limits"]);
            if let Some(rate_limits) = rate_limits.filter(|limits| json::truthy(limits)) {
                let at = json::get_str(&obj, &["timestamp"]).map_or(f64::NAN, date::parse);
                return Some(CodexTokenCount { rate_limits: rate_limits.clone(), at });
            }
        }
    }
    None
}

#[cfg(test)]
#[path = "usage_parse_check.rs"]
mod usage_parse_check;

#[cfg(test)]
#[path = "usage_codex_wham_test.rs"]
mod usage_codex_wham_test;

#[cfg(test)]
#[path = "usage_expiry_test.rs"]
mod usage_expiry_test;
