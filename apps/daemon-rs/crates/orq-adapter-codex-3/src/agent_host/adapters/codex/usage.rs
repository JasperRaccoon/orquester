//! Port of apps/daemon/src/agent-host/adapters/codex/usage.ts
//!
//! Codex adapter: token usage and rate limits (spec §4.2, §4.1).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/CodexAdapter.ts:538-617, 1589, 2417-2444`.
//!
//! `thread/tokenUsage/updated` carries **both** `total` (the thread) and `last` (the most recent model call), plus
//! `modelContextWindow` (fixtures README observation 6). So there is no running sum: a turn's total is the `total` observed at its
//! end minus the `total` observed when it started, because the notification fires three to five times per turn.
//!
//! `turn/completed` carries **no** token usage at all, so the adapter stamps it from the last observed notification.
use super::generated::protocol::v2::{self, RateLimitSnapshot, RateLimitWindow, ThreadTokenUsageUpdatedNotification, TokenUsageBreakdown};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ProviderUsageWindow, ProviderUsageWindowKind, ThreadTokenUsage, TurnTokenUsage, TurnTokenUsageStatus,
};
use rt::Result;
use rt::date::Date;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

/// How a turn ended, for [`CodexUsageTracker::complete_turn`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompleteTurnOptions {
    pub interrupted: bool,
    pub has_subagents: bool,
}

/// Per-thread usage accumulator. One instance per live session, shared as `Rc` with its normaliser: `&self` methods over cells.
#[derive(Default)]
pub struct CodexUsageTracker {
    latest_total: RefCell<Option<TokenUsageBreakdown>>,
    /// The most recent model call: the context meter's numerator (§7.6).
    latest_last: RefCell<Option<TokenUsageBreakdown>>,
    context_window: Cell<Option<i64>>,
    /// `total` as it stood when the current turn started, keyed by turn id.
    turn_baselines: RefCell<HashMap<String, TokenUsageBreakdown>>,
    /// Whether any usage notification landed inside a given turn.
    turn_observed: RefCell<HashSet<String>>,
}

impl CodexUsageTracker {
    /// `new CodexUsageTracker()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the state at the start of a turn, so its delta is computable.
    pub fn begin_turn(&self, turn_id: &str) {
        let baseline = self.latest_total.borrow().clone().unwrap_or_default();
        self.turn_baselines.borrow_mut().insert(turn_id.to_owned(), baseline);
        self.turn_observed.borrow_mut().remove(turn_id);
    }

    /// Feed one `thread/tokenUsage/updated`. Returns the thread-level snapshot.
    pub fn observe(&self, notification: &ThreadTokenUsageUpdatedNotification) -> ThreadTokenUsage {
        let usage = &notification.token_usage;
        // Captured BEFORE the overwrite: for a turn we never saw start, the thread total as it stood a moment ago is the only
        // honest baseline. Zero instead would charge that turn the whole thread (Q1 finding 18).
        let previous_total = self.latest_total.replace(Some(usage.total.clone()));
        self.latest_last.replace(Some(usage.last.clone()));
        self.context_window.set(usage.model_context_window);
        if !notification.turn_id.is_empty() {
            self.turn_observed.borrow_mut().insert(notification.turn_id.clone());
            // A usage row for a turn we never saw start (a resume that missed `turn/started`, or a compaction turn the server
            // began on its own): the state before this observation is the baseline, so the delta is never the whole thread. With
            // no previous observation either, this notification's own `total` minus its `last` is the closest thing to a pre-turn
            // snapshot that exists.
            let mut baselines = self.turn_baselines.borrow_mut();
            baselines.entry(notification.turn_id.clone()).or_insert_with(|| previous_total.unwrap_or_else(|| subtract_last(usage)));
        }
        self.thread_usage()
    }

    /// The current context-meter snapshot (§7.6).
    ///
    /// The numerator is the **last model call**, never `total`: `total` is the thread's cumulative spend across every turn. Codex's
    /// own TUI measures `last.total_tokens − last.reasoning_output_tokens` against `model_context_window`: reasoning output is
    /// billed but dropped from the next request, so it never occupies the window.
    pub fn thread_usage(&self) -> ThreadTokenUsage {
        let total = self.latest_total.borrow().as_ref().map_or(0, |total| total.total_tokens);
        let used_tokens = self.latest_last.borrow().as_ref().map_or(0, |last| minus(last.total_tokens, last.reasoning_output_tokens));
        ThreadTokenUsage {
            used_tokens,
            max_tokens: self.context_window.get(),
            total_processed_tokens: (total > used_tokens).then_some(total),
            compacts_automatically: Some(true),
            ..Default::default()
        }
    }

    /// Settle a turn's usage: `complete` when the delta is real; `partial` for an interrupted turn, whose counts are valid but not
    /// the whole story; `unavailable` when the turn produced no observation at all (§4.5).
    pub fn complete_turn(&self, turn_id: &str, options: CompleteTurnOptions) -> TurnTokenUsage {
        let CompleteTurnOptions { interrupted, has_subagents } = options;
        let baseline = self.turn_baselines.borrow_mut().remove(turn_id);
        let observed = self.turn_observed.borrow_mut().remove(turn_id);
        let total = self.latest_total.borrow();

        let (true, Some(baseline), Some(total)) = (observed, baseline, total.as_ref()) else {
            return TurnTokenUsage::new(TurnTokenUsageStatus::Unavailable, has_subagents);
        };

        let input_tokens = minus(total.input_tokens, baseline.input_tokens);
        let output_tokens = minus(total.output_tokens, baseline.output_tokens);
        let cached_input_tokens = minus(total.cached_input_tokens, baseline.cached_input_tokens);
        let cache_creation_tokens = minus(total.cache_write_input_tokens, baseline.cache_write_input_tokens);
        let reasoning_tokens = minus(total.reasoning_output_tokens, baseline.reasoning_output_tokens);

        let mut usage = TurnTokenUsage::complete(input_tokens, output_tokens, has_subagents);
        usage.origin =
            rt::Origin::ordered(&["usageScope", "cachedInputTokens", "cacheCreationTokens", "reasoningTokens", "hasSubagents", "usageStatus"]);
        // The cache subsets are clamped INTO `input_tokens`, never beyond it: a provider that reports a cached count above the
        // input count would otherwise produce a negative "fresh input" in the meter.
        usage.base.cached_input_tokens = Some(cached_input_tokens.min(input_tokens));
        usage.base.cache_creation_tokens = Some(cache_creation_tokens.min(input_tokens));
        usage.base.reasoning_tokens = Some(reasoning_tokens.min(output_tokens));
        if interrupted {
            usage.usage_status = TurnTokenUsageStatus::Partial;
        }
        usage
    }
}

/// `total - last`: the thread's totals as they stood immediately before this model call. The one baseline available for a turn
/// whose start we never saw and for which no earlier observation exists (Q1 finding 18).
fn subtract_last(usage: &v2::ThreadTokenUsage) -> TokenUsageBreakdown {
    let v2::ThreadTokenUsage { total, last, .. } = usage;
    TokenUsageBreakdown {
        total_tokens: minus(total.total_tokens, last.total_tokens),
        input_tokens: minus(total.input_tokens, last.input_tokens),
        cached_input_tokens: minus(total.cached_input_tokens, last.cached_input_tokens),
        cache_write_input_tokens: minus(total.cache_write_input_tokens, last.cache_write_input_tokens),
        output_tokens: minus(total.output_tokens, last.output_tokens),
        reasoning_output_tokens: minus(total.reasoning_output_tokens, last.reasoning_output_tokens),
    }
}

/// `clampNonNegative(a - b)`.
fn minus(a: i64, b: i64) -> i64 {
    a.saturating_sub(b).max(0)
}

// --- Rate limits (§4.1 usage windows) ---

/// A rate-limit snapshot as usage windows (§4.1). `limitId` is the stable per-window id the sparse merge needs; a snapshot without
/// one falls back to `"codex"` so a later update still lands on the same row. `windowDurationMins: 10080` is the weekly window
/// (fixtures README observation 18).
///
/// Fails with `RangeError: Invalid time value` on a `resetsAt` no date can hold.
pub fn usage_windows_from_rate_limits(snapshot: &RateLimitSnapshot) -> Result<Vec<ProviderUsageWindow>> {
    let limit_id = snapshot.limit_id.as_deref().unwrap_or("codex");
    let limit_name = snapshot.limit_name.as_deref();
    let mut windows = Vec::new();
    if let Some(primary) = &snapshot.primary {
        windows.push(to_window(format!("{limit_id}:primary"), primary, limit_name)?);
    }
    if let Some(secondary) = &snapshot.secondary {
        windows.push(to_window(format!("{limit_id}:secondary"), secondary, limit_name)?);
    }
    Ok(windows)
}

fn to_window(id: String, window: &RateLimitWindow, limit_name: Option<&str>) -> Result<ProviderUsageWindow> {
    let duration_mins = window.window_duration_mins;
    Ok(ProviderUsageWindow {
        id,
        kind: window_kind(duration_mins),
        label: window_label(duration_mins, limit_name),
        used_percent: clamp_percent(window.used_percent),
        resets_at: window.resets_at.map(|resets_at| Date::new(resets_at as f64 * 1000.0).to_iso_string()).transpose()?,
        window_duration_mins: duration_mins,
        origin: rt::Origin::new(),
    })
}

fn window_kind(duration_mins: Option<i64>) -> ProviderUsageWindowKind {
    match duration_mins {
        None => ProviderUsageWindowKind::Other,
        Some(mins) if mins <= 24 * 60 => ProviderUsageWindowKind::Session,
        Some(mins) if mins <= 7 * 24 * 60 => ProviderUsageWindowKind::Weekly,
        Some(_) => ProviderUsageWindowKind::Monthly,
    }
}

fn window_label(duration_mins: Option<i64>, limit_name: Option<&str>) -> String {
    let base = match (window_kind(duration_mins), duration_mins) {
        (ProviderUsageWindowKind::Session, Some(mins)) if mins < 60 => format!("{mins}m limit"),
        (ProviderUsageWindowKind::Session, mins) => format!("{}h limit", rt::num::round_i64(mins.unwrap_or(0) as f64 / 60.0)),
        (ProviderUsageWindowKind::Weekly, _) => "Weekly limit".to_owned(),
        (ProviderUsageWindowKind::Monthly, _) => "Monthly limit".to_owned(),
        _ => "Usage limit".to_owned(),
    };
    match limit_name {
        Some(name) if !name.is_empty() => format!("{name} — {base}"),
        _ => base,
    }
}

fn clamp_percent(value: f64) -> f64 {
    if value.is_finite() { value.clamp(0.0, 100.0) } else { 0.0 }
}
