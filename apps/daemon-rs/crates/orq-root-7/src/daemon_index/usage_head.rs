//! The pooled usage head of an agent with managed accounts.
use orq_api_5::api_pkg::{AgentUsage, SYSTEM_ACCOUNT_ID, UsageAccount, UsageAggregate, UsageAggregateStrategy, UsageWindow};
use orq_root_4::usage_parse::{current_scoped_windows, current_window};
use rt::json;

/// The windows of one source, with the freshness of its reading.
struct Source<'a> {
    stale: bool,
    as_of: Option<&'a str>,
    session: Option<&'a UsageWindow>,
    weekly: Option<&'a UsageWindow>,
}

struct Worst {
    window: Option<UsageWindow>,
    stale: bool,
    as_of: Option<String>,
}

/// The still-current window with the highest percent, carrying the freshness of the source it came from (an honest "as of").
fn worst<'a>(sources: &[Source<'a>], now: i64, pick: impl Fn(&Source<'a>) -> Option<&'a UsageWindow>) -> Worst {
    let mut best: Option<(UsageWindow, &Source<'a>)> = None;
    for source in sources {
        let Some(window) = current_window(pick(source), now) else { continue };
        if best.as_ref().is_none_or(|(held, _)| window.percent > held.percent) {
            best = Some((window, source));
        }
    }
    match best {
        Some((window, source)) => Worst { window: Some(window), stale: source.stale, as_of: source.as_of.map(str::to_owned) },
        None => Worst { window: None, stale: true, as_of: None },
    }
}

/// Fold the System ("base") reading plus every managed account into a single head [`AgentUsage`] with the advertised "worst-account"
/// strategy: for the session and weekly windows independently, the still-current window with the highest utilization across all sources,
/// carrying the freshness of the source it came from.
///
/// `base` is the System account (`None` when the user runs managed accounts only) and is also exposed as the `system` row. `now` is ms
/// since the epoch: a window whose `resets_at` has passed is skipped.
pub fn aggregate_worst_account_usage(agent: &str, base: Option<&AgentUsage>, accounts: Vec<UsageAccount>, now: i64) -> AgentUsage {
    let mut sources: Vec<Source> = Vec::new();
    if let Some(base) = base {
        sources.push(Source { stale: base.stale, as_of: base.as_of.as_deref(), session: base.session.as_ref(), weekly: base.weekly.as_ref() });
    }
    for a in &accounts {
        sources.push(Source { stale: a.stale, as_of: a.as_of.as_deref(), session: a.session.as_ref(), weekly: a.weekly.as_ref() });
    }
    let session = worst(&sources, now, |s| s.session);
    let weekly = worst(&sources, now, |s| s.weekly);
    let stale_account_count = accounts.iter().filter(|a| a.stale).count() as i64;
    let base_scoped = base.and_then(|base| current_scoped_windows(base.scoped_windows.as_deref(), now));

    AgentUsage {
        id: base.map_or(agent, |base| &base.id).to_owned(),
        available: base.is_some_and(|base| base.available) || accounts.iter().any(|a| a.available),
        // The chip greys out only when neither shown window is a fresh reading.
        stale: session.stale && weekly.stale,
        plan: base
            .and_then(|base| base.plan.clone())
            .or_else(|| accounts.iter().find(|a| json::non_empty(a.plan.as_deref()).is_some()).and_then(|a| a.plan.clone())),
        session: session.window,
        weekly: weekly.window,
        as_of: session.as_of.or(weekly.as_of).or_else(|| base.and_then(|base| base.as_of.clone())),
        system: base.map(|base| UsageAccount {
            id: SYSTEM_ACCOUNT_ID.to_owned(),
            label: Some("System".to_owned()),
            available: base.available,
            stale: base.stale,
            plan: base.plan.clone(),
            session: current_window(base.session.as_ref(), now),
            weekly: current_window(base.weekly.as_ref(), now),
            scoped_windows: base_scoped,
            as_of: base.as_of.clone(),
            last_known: base.last_known.clone(),
            login_expires_at: json::non_empty(base.login_expires_at.as_deref()).map(str::to_owned),
            needs_reauth: base.needs_reauth,
        }),
        aggregate: Some(UsageAggregate {
            strategy: UsageAggregateStrategy::WorstAccount,
            account_count: accounts.len() as i64,
            stale_account_count: Some(stale_account_count),
        }),
        accounts: Some(accounts),
        ..AgentUsage::default()
    }
}
