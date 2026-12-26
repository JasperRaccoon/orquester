//! The pooled usage head of an agent with managed accounts.
use orq_api_5::api_pkg::{AgentUsage, UsageAccount};

/// Fold the System ("base") reading plus every managed account into a single head [`AgentUsage`] with the advertised "worst-account"
/// strategy: for the session and weekly windows independently, the still-current window with the highest utilization across all sources,
/// carrying the freshness of the source it came from.
///
/// `base` is the System account (`None` when the user runs managed accounts only) and is also exposed as the `system` row. `now` is ms
/// since the epoch: a window whose `resets_at` has passed is skipped.
pub fn aggregate_worst_account_usage(agent: &str, base: Option<&AgentUsage>, accounts: Vec<UsageAccount>, now: i64) -> AgentUsage {
    let _ = (agent, base, accounts, now);
    todo!()
}
