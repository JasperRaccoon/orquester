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
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{AccountSelectionDecision, AccountSkip, AgentAccountsResponse, UsageResponse};
use orq_config_3::config_pkg::{AccountCooldown, AgentChainEntry};
use rt::date::Date;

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
    todo!()
}

/// The account the chain runs on now, or none with the earliest instant one frees up; every account passed over, with why.
pub fn select_account(input: SelectAccountInput<'_>) -> AccountSelectionDecision {
    todo!()
}

/// "4d 2h", "3h 12m", "12m", "<1m" (floored).
pub fn format_duration(ms: i64) -> String {
    todo!()
}

/// One line per agent, its skips joined: "claude — therealeduard465: weekly 90% ≥ 85%; …".
pub fn describe_skips(skips: &[AccountSkip]) -> String {
    todo!()
}
