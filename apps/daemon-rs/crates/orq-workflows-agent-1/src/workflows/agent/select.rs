//! Port of apps/daemon/src/workflows/agent/select.ts
//!
//! Which agent and account an agent block runs on (spec §5.2).
//!
//! Pure: everything it reads is handed in (the in-memory usage snapshot, the managed accounts, the active cooldowns, the clock), so the
//! editor's "Who would run now?" (`POST /api/workflows/account-preview`), the first selection of a block and every failover hop (§5.4)
//! decide by the same function.
//!
//! The owner's invariant (§5.4): a usage limit never stops a workflow while an eligible account remains. Selection therefore never
//! refuses a candidate for NOT KNOWING its usage (unknown usage is tried last unless the policy says `unknownUsage: "exclude"`), and when
//! nothing is eligible it says when the earliest candidate frees up (`earliest_reset_at`), so `wait-for-reset` can wait exactly that long.
//!
//! Rules, per chain entry in order (the first entry with an eligible candidate wins):
//!   1. Family = `account_family_of(ref_id)`. No family (opencode): ONE candidate, "system", subject only to its cooldown.
//!   2. Candidates = the family's managed accounts (+ "system" when `include_system`, or when the allow-list names it). An allow-list
//!      (`accounts`) filters and, for `fixed`, orders them; it matches an account id, else a label.
//!   3. Dropped: needs re-auth, cooling down, already tried in this block (`exclude`), over a threshold. Usage is joined BY ACCOUNT ID
//!      (`agents[family].accounts[]`; "system" is `.system`, or the family's head row when it has no managed accounts), every window
//!      through `current_window` (an expired window is the quota refilled, never a reading). `percent ≥ 100` is always burnt. A window
//!      that is absent is not a threshold breach (Grok has no 5h window). No row, `available: false`, or a reading older than 20 minutes
//!      is unknown usage.
//!   4. Ranked: least-used by the metric ascending (ties: soonest weekly reset, then label); soonest-reset by the chosen window's reset
//!      ascending (unknown resets last; ties: label); fixed by the allow-list order. Unknown usage after every known one (or dropped).
use super::families::{account_family_of, cooldown_key, cooldown_subject};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AccountSelectionChoice, AccountSelectionDecision, AccountSkip, AccountSkipReason, AgentAccount, AgentAccountsResponse, AgentUsage,
    SYSTEM_ACCOUNT_ID, ScopedUsageWindow, UsageAccount, UsageResponse, UsageWindow,
};
use orq_config_3::config_pkg::{
    AccountCooldown, AccountCooldownReason, AccountPolicy, AccountPolicyResetWindow, AccountPolicyStrategy, AccountPolicyUnknownUsage,
    AccountPolicyUsageMetric, AgentChainEntry,
};
use orq_root_4::usage_parse::current_window;
use rt::date::{self, Date};
use rt::{intl, json, num, sort, str16};
use std::cmp::Ordering;

/// A usage reading older than this is unknown (the usage service polls every 5 minutes).
const DEFAULT_USAGE_STALE_AFTER_MS: i64 = 20 * 60_000;

/// What [`select_account`] reads. `Copy`: a variant is `SelectAccountInput { only_chain_index: Some(1), ..input }`.
#[derive(Clone, Copy, Debug)]
pub struct SelectAccountInput<'a> {
    pub chain: &'a [AgentChainEntry],
    pub usage: &'a UsageResponse,
    pub accounts: &'a AgentAccountsResponse,
    /// Active cooldowns keyed by `cooldown_subject` (`CooldownStore::list()`); expired ones are ignored anyway.
    pub cooldowns: &'a IndexMap<String, AccountCooldown>,
    pub now: Date,
    /// `cooldown_subject` keys already tried in this block (`cooldown_key`).
    pub exclude: Option<&'a IndexSet<String>>,
    /// Consider only this chain entry (the in-session account switch).
    pub only_chain_index: Option<usize>,
}

// Usage join

struct UsageReading<'a> {
    /// `Err`: why the usage is unknown, e.g. "no usage reading", "usage reading is 34m old".
    known: Result<(), String>,
    as_of: Option<&'a str>,
    /// Current windows only (expired ones are `None` / left out).
    session: Option<UsageWindow>,
    weekly: Option<UsageWindow>,
    scoped: Vec<&'a ScopedUsageWindow>,
}
impl<'a> UsageReading<'a> {
    fn unknown(why: impl Into<String>, as_of: Option<&'a str>) -> Self {
        Self { known: Err(why.into()), as_of, session: None, weekly: None, scoped: Vec::new() }
    }
}

/// What a usage row, of a family or of one account, says of its quota.
struct UsageSource<'a> {
    available: bool,
    stale: bool,
    session: Option<&'a UsageWindow>,
    weekly: Option<&'a UsageWindow>,
    scoped_windows: &'a [ScopedUsageWindow],
    as_of: Option<&'a str>,
}
macro_rules! usage_source_from {
    ($($row:ty),+) => {$(
        impl<'a> From<&'a $row> for UsageSource<'a> {
            fn from(row: &'a $row) -> Self {
                Self {
                    available: row.available,
                    stale: row.stale,
                    session: row.session.as_ref(),
                    weekly: row.weekly.as_ref(),
                    scoped_windows: row.scoped_windows.as_deref().unwrap_or_default(),
                    as_of: row.as_of.as_deref(),
                }
            }
        }
    )+};
}
usage_source_from!(AgentUsage, UsageAccount);

/// The usage row describing one account: a managed account's own row by id; "system" is the family's `system` row, or its head row when the
/// family has no managed accounts (the head IS the system login's reading then). `has_managed_accounts` defaults to what the usage row says
/// (the worst-account aggregate is built only when managed accounts exist).
fn usage_source_for<'a>(
    usage: &'a UsageResponse,
    family: &str,
    account_id: &str,
    has_managed_accounts: Option<bool>,
) -> Option<UsageSource<'a>> {
    let row = usage.agents.iter().find(|agent| agent.id == family)?;
    if account_id == SYSTEM_ACCOUNT_ID {
        if let Some(system) = &row.system {
            return Some(system.into());
        }
        let managed = has_managed_accounts.unwrap_or(row.aggregate.is_some());
        return (!managed).then(|| row.into());
    }
    row.accounts.as_ref()?.iter().find(|account| account.id == account_id).map(Into::into)
}

fn read_usage<'a>(usage: &'a UsageResponse, family: &str, account_id: &str, now_ms: i64, has_managed_accounts: Option<bool>) -> UsageReading<'a> {
    let Some(source) = usage_source_for(usage, family, account_id, has_managed_accounts) else {
        return UsageReading::unknown("no usage reading", None);
    };
    let as_of = json::non_empty(source.as_of);
    if !source.available {
        return UsageReading::unknown("usage unavailable", as_of);
    }
    if let Some(as_of_ms) = as_of.and_then(date::parse_ms) {
        let age = now_ms - as_of_ms;
        if age > DEFAULT_USAGE_STALE_AFTER_MS {
            return UsageReading::unknown(format!("usage reading is {} old", format_duration(age)), as_of);
        }
    } else if source.stale {
        return UsageReading::unknown("usage reading is stale", as_of);
    }
    UsageReading {
        known: Ok(()),
        as_of,
        session: current_window(source.session, now_ms),
        weekly: current_window(source.weekly, now_ms),
        scoped: source.scoped_windows.iter().filter(|window| current_window(Some(window), now_ms).is_some()).collect(),
    }
}

/// What [`burnt_window_reset_at`] reads.
#[derive(Clone, Copy, Debug)]
pub struct BurntWindowInput<'a> {
    pub usage: &'a UsageResponse,
    pub family: &'a str,
    pub account_id: &'a str,
    pub now: Date,
    /// Default: what the usage row says (the worst-account aggregate is built only when managed accounts exist).
    pub has_managed_accounts: Option<bool>,
}

/// The reset of an account's burnt windows (`percent ≥ 100`) in the usage snapshot: the latest of them, since the account frees only
/// when every one has reset. `None` when no current window is burnt or a burnt one names no reset. The cooldown's second choice (§5.4
/// step 1).
pub fn burnt_window_reset_at(input: BurntWindowInput<'_>) -> Option<String> {
    let source = usage_source_for(input.usage, input.family, input.account_id, input.has_managed_accounts)?;
    let now_ms = input.now.get_time() as i64;
    let windows: Vec<UsageWindow> = [source.session, source.weekly]
        .into_iter()
        .flatten()
        .chain(source.scoped_windows.iter().map(|scoped| &scoped.window))
        .filter_map(|window| current_window(Some(window), now_ms))
        .filter(|window| window.percent >= 100.0)
        .collect();
    freed_at(windows.iter().map(|window| window.resets_at.as_deref())).map(date::iso)
}

// Thresholds

struct Blocker {
    text: String,
    resets_at: Option<String>,
}

fn pct(value: f64) -> String {
    format!("{}%", num::to_string(num::round(value)))
}
fn same_label(a: &str, b: &str) -> bool {
    str16::trim(a).to_lowercase() == str16::trim(b).to_lowercase()
}

/// Every threshold a known reading breaks for this model (empty = within policy).
fn threshold_blockers(reading: &UsageReading<'_>, policy: &AccountPolicy, model: &str) -> Vec<Blocker> {
    let mut blockers = Vec::new();
    let reached = |name: &str, window: &UsageWindow| Blocker {
        text: format!("{name} {} (limit reached)", pct(window.percent)),
        resets_at: window.resets_at.clone(),
    };
    let over = |name: &str, window: &UsageWindow, max: f64| Blocker {
        text: format!("{name} {} ≥ {}", pct(window.percent), pct(max)),
        resets_at: window.resets_at.clone(),
    };
    for (name, window, max) in [("session", &reading.session, policy.max_session_pct), ("weekly", &reading.weekly, policy.max_weekly_pct)] {
        let Some(window) = window else { continue };
        match max {
            Some(max) if window.percent >= max => blockers.push(over(name, window, max)),
            _ if window.percent >= 100.0 => blockers.push(reached(name, window)),
            _ => {}
        }
    }
    let model_lower = model.to_lowercase();
    for &window in &reading.scoped {
        let rules = || policy.scoped.iter().flatten().filter(|rule| same_label(&rule.label, &window.label));
        let names_model = |models: &Vec<String>| models.iter().any(|named| named == model);
        let breached =
            rules().filter(|rule| rule.only_for_models.as_ref().is_none_or(names_model)).find(|rule| window.percent >= rule.max_pct);
        if let Some(breached) = breached {
            blockers.push(over(&window.label, window, breached.max_pct));
            continue;
        }
        // A burnt scoped window stops only the models it covers: the ones a rule names for it, else a model whose id carries the scope's
        // name (Claude's "Fable" cap and its fable models).
        let covers = rules().any(|rule| rule.only_for_models.as_ref().is_some_and(names_model))
            || model_lower.contains(&str16::trim(&window.label).to_lowercase());
        if covers && window.percent >= 100.0 {
            blockers.push(reached(&window.label, window));
        }
    }
    blockers
}

/// When every one of these resets has passed (the latest), or `None` when one is unknown.
fn freed_at<'a>(resets: impl IntoIterator<Item = Option<&'a str>>) -> Option<i64> {
    let mut latest: Option<i64> = None;
    for resets_at in resets {
        let t = resets_at.and_then(date::parse_ms)?;
        latest = Some(latest.map_or(t, |latest| latest.max(t)));
    }
    latest
}

// One chain entry

struct RankedCandidate<'a> {
    account_id: &'a str,
    label: Option<&'a str>,
    as_of: Option<&'a str>,
    /// The human-readable reason it would be chosen.
    reason: String,
}

#[derive(Clone, Copy)]
struct Candidate<'a> {
    account_id: &'a str,
    label: Option<&'a str>,
    account: Option<&'a AgentAccount>,
    /// Position in the allow-list (fixed order), else in the family list.
    order: usize,
}
impl<'a> Candidate<'a> {
    fn system(order: usize) -> Self {
        Self { account_id: SYSTEM_ACCOUNT_ID, label: Some("System"), account: None, order }
    }
    fn managed(account: &'a AgentAccount, order: usize) -> Self {
        Self { account_id: &account.id, label: Some(&account.label), account: Some(account), order }
    }
    fn label(&self) -> &'a str {
        self.label.unwrap_or(self.account_id)
    }
}

/// One chain entry being evaluated.
struct ChainEntryEvaluation<'a> {
    input: SelectAccountInput<'a>,
    entry: &'a AgentChainEntry,
    /// The entry's account family; `None` for an accountless agent.
    family: Option<&'static str>,
    now_ms: i64,
    /// Best first.
    ranked: Vec<RankedCandidate<'a>>,
    skipped: Vec<AccountSkip>,
    /// The earliest instant (ms) a skipped candidate frees up, when any names one.
    earliest_free_at: Option<i64>,
}

impl<'a> ChainEntryEvaluation<'a> {
    fn frees_at(&mut self, t: Option<i64>) {
        if let Some(t) = t.filter(|&t| t > self.now_ms) {
            self.earliest_free_at = Some(self.earliest_free_at.map_or(t, |earliest| earliest.min(t)));
        }
    }

    fn skip(&mut self, account_id: &str, label: Option<&str>, why: AccountSkipReason, detail: impl Into<String>) {
        self.skipped.push(AccountSkip {
            agent: self.entry.agent.clone(),
            account_id: account_id.to_owned(),
            label: json::non_empty(label).map(str::to_owned),
            why,
            detail: detail.into(),
            origin: rt::Origin::new(),
        });
    }

    /// A usage-limit cooldown ends early once a usage reading taken after it shows the account's session and weekly windows under 100%
    /// again: the limit was reset (a banked reset, a plan change, a provider-wide reset) before the reset time the rejection named.
    fn limit_reset(&self, account_id: &str, set_at: &str) -> bool {
        let Some(family) = self.family else { return false };
        let reading = read_usage(self.input.usage, family, account_id, self.now_ms, Some(true));
        let (Some(read_at), Some(set)) = (reading.as_of.and_then(date::parse_ms), date::parse_ms(set_at)) else { return false };
        if reading.known.is_err() || read_at <= set {
            return false;
        }
        [&reading.session, &reading.weekly].into_iter().flatten().all(|window| window.percent < 100.0)
    }

    /// Cooldown, then "already tried": true when the candidate is out.
    fn cooled_or_tried(&mut self, candidate: &Candidate<'a>) -> bool {
        let subject = cooldown_subject(&self.entry.agent, &self.entry.model, candidate.account_id);
        let key = cooldown_key(&subject.family, &subject.account);
        if let Some(cooldown) = self.input.cooldowns.get(&key)
            && let Some(until) = date::parse_ms(&cooldown.until).filter(|&until| until > self.now_ms)
            && !(cooldown.reason == AccountCooldownReason::UsageLimit && self.limit_reset(candidate.account_id, &cooldown.set_at))
        {
            let cause = if cooldown.reason == AccountCooldownReason::Auth { "sign-in failed" } else { "usage limit" };
            let detail = format!("{cause} — cooling down until {} (in {})", date::iso(until), format_duration(until - self.now_ms));
            self.skip(candidate.account_id, candidate.label, AccountSkipReason::Cooldown, detail);
            self.frees_at(Some(until));
            return true;
        }
        if self.input.exclude.is_some_and(|exclude| exclude.contains(&key)) {
            self.skip(candidate.account_id, candidate.label, AccountSkipReason::Unavailable, "already tried in this block");
            return true;
        }
        false
    }

    /// The candidates, in allow-list order when there is one.
    fn candidates(&mut self, managed: &[&'a AgentAccount], family: &str) -> Vec<Candidate<'a>> {
        let policy = &self.entry.accounts;
        let Some(allowed) = policy.accounts.as_ref().filter(|accounts| !accounts.is_empty()) else {
            let mut candidates: Vec<_> = managed.iter().enumerate().map(|(order, account)| Candidate::managed(account, order)).collect();
            if policy.include_system {
                candidates.push(Candidate::system(managed.len()));
            }
            return candidates;
        };
        let mut candidates = Vec::new();
        let mut seen: IndexSet<&str> = IndexSet::new();
        for (order, wanted) in allowed.iter().enumerate() {
            if wanted == SYSTEM_ACCOUNT_ID {
                if seen.insert(SYSTEM_ACCOUNT_ID) {
                    candidates.push(Candidate::system(order));
                }
                continue;
            }
            let account = managed.iter().find(|account| account.id == *wanted).or_else(|| managed.iter().find(|account| same_label(&account.label, wanted)));
            let Some(account) = account else {
                self.skip(wanted, None, AccountSkipReason::Unavailable, format!("not a {family} account"));
                continue;
            };
            if seen.insert(&account.id) {
                candidates.push(Candidate::managed(account, order));
            }
        }
        if policy.include_system && !seen.contains(SYSTEM_ACCOUNT_ID) {
            candidates.push(Candidate::system(allowed.len()));
        }
        candidates
    }
}

/// A candidate within the policy, with what is known of its usage.
type Eligible<'a> = (Candidate<'a>, UsageReading<'a>);

/// Infinite when the window is absent or names no reset.
fn reset_ms(window: Option<&UsageWindow>) -> f64 {
    let t = window.and_then(|window| window.resets_at.as_deref()).map_or(f64::NAN, date::parse);
    if t.is_finite() { t } else { f64::INFINITY }
}

fn metric_of(policy: &AccountPolicy, reading: &UsageReading<'_>) -> f64 {
    let percent = |window: &Option<UsageWindow>| window.as_ref().map_or(0.0, |window| window.percent);
    let (session, weekly) = (percent(&reading.session), percent(&reading.weekly));
    match policy.least_used_metric {
        AccountPolicyUsageMetric::Session => session,
        AccountPolicyUsageMetric::Weekly => weekly,
        AccountPolicyUsageMetric::Max | AccountPolicyUsageMetric::Unknown(_) => num::max(session, weekly),
    }
}

fn sort_known(known: &mut Vec<Eligible<'_>>, policy: &AccountPolicy) {
    let compare = |a: f64, b: f64| a.partial_cmp(&b).unwrap_or(Ordering::Equal);
    let by_label = |a: &Eligible<'_>, b: &Eligible<'_>| intl::locale_compare(a.0.label(), b.0.label());
    let by_reset = |a: &Option<UsageWindow>, b: &Option<UsageWindow>| compare(reset_ms(a.as_ref()), reset_ms(b.as_ref()));
    match policy.strategy {
        AccountPolicyStrategy::Fixed => known.sort_by_key(|(candidate, _)| candidate.order),
        AccountPolicyStrategy::SoonestReset => sort::sort_by(known, |a, b| {
            let resets = match policy.soonest_reset_window {
                AccountPolicyResetWindow::Session => by_reset(&a.1.session, &b.1.session),
                AccountPolicyResetWindow::Weekly | AccountPolicyResetWindow::Unknown(_) => by_reset(&a.1.weekly, &b.1.weekly),
            };
            resets.then_with(|| by_label(a, b))
        }),
        AccountPolicyStrategy::LeastUsed | AccountPolicyStrategy::Unknown(_) => sort::sort_by(known, |a, b| {
            compare(metric_of(policy, &a.1), metric_of(policy, &b.1))
                .then_with(|| by_reset(&a.1.weekly, &b.1.weekly))
                .then_with(|| by_label(a, b))
        }),
    }
}

/// Why the candidate at `position` of the ranking would be chosen.
fn known_reason((candidate, reading): &Eligible<'_>, position: usize, policy: &AccountPolicy, now_ms: i64) -> String {
    let label = candidate.label();
    match policy.strategy {
        AccountPolicyStrategy::SoonestReset => {
            let which = policy.soonest_reset_window;
            let (window, max) = match which {
                AccountPolicyResetWindow::Session => (&reading.session, policy.max_session_pct),
                AccountPolicyResetWindow::Weekly | AccountPolicyResetWindow::Unknown(_) => (&reading.weekly, policy.max_weekly_pct),
            };
            let t = reset_ms(window.as_ref());
            let when = if t.is_finite() { format!("in {}", format_duration(t as i64 - now_ms)) } else { "reset time unknown".to_owned() };
            let under = max.map_or(String::new(), |max| format!(" under {}", pct(max)));
            format!("{label}: soonest {which} reset ({when}){under}")
        }
        AccountPolicyStrategy::Fixed => {
            let nth = if position == 0 { "first".to_owned() } else { format!("#{}", position + 1) };
            format!("{label}: {nth} eligible in the fixed order")
        }
        AccountPolicyStrategy::LeastUsed | AccountPolicyStrategy::Unknown(_) => {
            let session = policy.max_session_pct.map(|max| format!("session {}", pct(max)));
            let weekly = policy.max_weekly_pct.map(|max| format!("weekly {}", pct(max)));
            let limits = session.into_iter().chain(weekly).collect::<Vec<_>>().join(", ");
            let under = if limits.is_empty() { String::new() } else { format!(" under {limits}") };
            format!("{label}: least used ({} {}){under}", policy.least_used_metric, pct(metric_of(policy, reading)))
        }
    }
}

fn rank_chain_entry<'a>(input: SelectAccountInput<'a>, entry: &'a AgentChainEntry) -> ChainEntryEvaluation<'a> {
    let policy = &entry.accounts;
    let account_family = account_family_of(&entry.agent);
    let mut out = ChainEntryEvaluation {
        input,
        entry,
        family: account_family.map(|family| family.as_str()),
        now_ms: input.now.get_time() as i64,
        ranked: Vec::new(),
        skipped: Vec::new(),
        earliest_free_at: None,
    };
    let (Some(account_family), Some(family)) = (account_family, out.family) else {
        let system = Candidate::system(0);
        if !out.cooled_or_tried(&system) {
            let reason = format!("{}: has no managed accounts — runs on the system login", entry.agent);
            out.ranked.push(RankedCandidate { account_id: system.account_id, label: system.label, as_of: None, reason });
        }
        return out;
    };

    let managed: Vec<&AgentAccount> = input.accounts.accounts.iter().filter(|account| account.agent == account_family).collect();
    let candidates = out.candidates(&managed, family);
    let mut known: Vec<Eligible<'_>> = Vec::new();
    let mut unknown: Vec<Eligible<'_>> = Vec::new();
    for candidate in candidates {
        if candidate.account.is_some_and(|account| account.needs_reauth) {
            out.skip(candidate.account_id, candidate.label, AccountSkipReason::NeedsReauth, "needs signing in again");
            continue;
        }
        if out.cooled_or_tried(&candidate) {
            continue;
        }
        let reading = read_usage(input.usage, family, candidate.account_id, out.now_ms, Some(!managed.is_empty()));
        if let Err(why) = &reading.known {
            if policy.unknown_usage == AccountPolicyUnknownUsage::Exclude {
                out.skip(candidate.account_id, candidate.label, AccountSkipReason::UnknownUsage, format!("usage unknown ({why})"));
            } else {
                unknown.push((candidate, reading));
            }
            continue;
        }
        let blockers = threshold_blockers(&reading, policy, &entry.model);
        if !blockers.is_empty() {
            let detail = blockers.iter().map(|blocker| blocker.text.as_str()).collect::<Vec<_>>().join(", ");
            out.skip(candidate.account_id, candidate.label, AccountSkipReason::Threshold, detail);
            out.frees_at(freed_at(blockers.iter().map(|blocker| blocker.resets_at.as_deref())));
            continue;
        }
        known.push((candidate, reading));
    }

    unknown.sort_by_key(|(candidate, _)| candidate.order);
    sort_known(&mut known, policy);
    let ranked = |(candidate, reading): &Eligible<'a>, reason: String| RankedCandidate {
        account_id: candidate.account_id,
        label: json::non_empty(candidate.label),
        as_of: reading.as_of,
        reason,
    };
    for (position, eligible) in known.iter().enumerate() {
        out.ranked.push(ranked(eligible, known_reason(eligible, position, policy, out.now_ms)));
    }
    for eligible in &unknown {
        let why = eligible.1.known.as_ref().err().map_or("", String::as_str);
        let reason = format!("{}: usage unknown ({why}) — tried after every account with known usage", eligible.0.label());
        out.ranked.push(ranked(eligible, reason));
    }
    out
}

// The decision

/// The account the chain runs on now, or none with the earliest instant one frees up; every account passed over, with why.
pub fn select_account(input: SelectAccountInput<'_>) -> AccountSelectionDecision {
    let indices = match input.only_chain_index {
        Some(index) if index < input.chain.len() => index..index + 1,
        Some(_) => 0..0,
        None => 0..input.chain.len(),
    };
    let mut skipped: Vec<AccountSkip> = Vec::new();
    let mut earliest: Option<i64> = None;
    let mut newest_as_of: Option<&str> = None;
    let mut fallen_from: IndexSet<&str> = IndexSet::new();
    for index in indices.clone() {
        let entry = &input.chain[index];
        let evaluation = rank_chain_entry(input, entry);
        skipped.extend(evaluation.skipped);
        if let Some(free_at) = evaluation.earliest_free_at {
            earliest = Some(earliest.map_or(free_at, |earliest| earliest.min(free_at)));
        }
        for as_of in evaluation.ranked.iter().filter_map(|candidate| candidate.as_of) {
            if newest_as_of.is_none_or(|newest| date::parse(as_of) > date::parse(newest)) {
                newest_as_of = Some(as_of);
            }
        }
        let Some(best) = evaluation.ranked.first() else {
            fallen_from.insert(&entry.agent);
            continue;
        };
        let chosen = AccountSelectionChoice {
            agent: entry.agent.clone(),
            model: entry.model.clone(),
            options: entry.options.clone().filter(|options| !options.is_empty()),
            account_id: best.account_id.to_owned(),
            account_label: best.label.map(str::to_owned),
            chain_index: index,
            origin: rt::Origin::new(),
        };
        let fallback = if fallen_from.is_empty() {
            String::new()
        } else {
            let from = fallen_from.iter().copied().collect::<Vec<_>>().join(", ");
            format!(" — fallback to {} (chain entry {}): no eligible account for {from}", entry.agent, index + 1)
        };
        return AccountSelectionDecision {
            chosen: Some(chosen),
            reason: format!("{}{fallback}", best.reason),
            usage_as_of: best.as_of.map(str::to_owned),
            skipped,
            earliest_reset_at: None,
            origin: rt::Origin::new(),
        };
    }
    let reason = if indices.is_empty() {
        "No chain entry to choose from.".to_owned()
    } else {
        let entries = if indices.len() == 1 { "the chain entry".to_owned() } else { format!("any of {} chain entries", indices.len()) };
        let now_ms = input.now.get_time() as i64;
        let frees_up = earliest.map_or(String::new(), |earliest| format!(" — the earliest frees up in {}", format_duration(earliest - now_ms)));
        format!("No eligible account in {entries}{frees_up}.")
    };
    AccountSelectionDecision {
        chosen: None,
        reason,
        usage_as_of: newest_as_of.map(str::to_owned),
        skipped,
        earliest_reset_at: earliest.map(date::iso),
        origin: rt::Origin::new(),
    }
}

// Text

/// "4d 2h", "3h 12m", "12m", "<1m" (floored).
pub fn format_duration(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    if minutes < 1 {
        return "<1m".to_owned();
    }
    let (days, hours, mins) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

/// One line per agent, its skips joined: "claude — therealeduard465: weekly 90% ≥ 85%; …".
pub fn describe_skips(skips: &[AccountSkip]) -> String {
    let mut by_agent: IndexMap<&str, Vec<String>> = IndexMap::new();
    for skip in skips {
        let line = format!("{}: {}", skip.label.as_deref().unwrap_or(&skip.account_id), skip.detail);
        by_agent.entry(&skip.agent).or_default().push(line);
    }
    by_agent.iter().map(|(agent, lines)| format!("{agent} — {}", lines.join("; "))).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
#[path = "select_test.rs"]
mod select_test;
