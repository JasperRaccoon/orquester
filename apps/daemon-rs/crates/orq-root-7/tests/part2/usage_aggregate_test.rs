//! Port of apps/daemon/src/usage-aggregate.test.ts
use orq_api_5::api_pkg::{AgentUsage, UsageAccount, UsageLastKnown, UsageWindow};
use orq_root_7::daemon_index::aggregate_worst_account_usage;
use rt::json::to_value;
use serde_json::json;

const PAST: &str = "2026-07-21T07:59:00Z";
const FUTURE: &str = "2026-07-21T12:00:00Z";
fn now() -> i64 {
    rt::date::parse_ms("2026-07-21T08:00:00Z").unwrap()
}

fn percent(percent: f64) -> Option<UsageWindow> {
    Some(UsageWindow { percent, ..Default::default() })
}
fn until(percent: f64, resets_at: &str) -> Option<UsageWindow> {
    Some(UsageWindow { percent, resets_at: Some(resets_at.into()), ..Default::default() })
}
fn acct(id: &str, session: Option<UsageWindow>, weekly: Option<UsageWindow>) -> UsageAccount {
    UsageAccount { id: id.into(), available: true, session, weekly, ..Default::default() }
}
fn stale(account: UsageAccount) -> UsageAccount {
    UsageAccount { stale: true, ..account }
}
fn claude(session: Option<UsageWindow>, weekly: Option<UsageWindow>) -> AgentUsage {
    AgentUsage { id: "claude".into(), available: true, session, weekly, ..Default::default() }
}
fn aggregate(base: Option<&AgentUsage>, accounts: Vec<UsageAccount>) -> AgentUsage {
    aggregate_worst_account_usage("claude", base, accounts, now())
}
fn shown(window: &Option<UsageWindow>) -> Option<f64> {
    window.as_ref().map(|window| window.percent)
}

/// worst-account picks the highest-percent window per field across accounts
#[test]
fn worst_account_picks_the_highest_percent_window_per_field_across_accounts() {
    let head = aggregate(None, vec![acct("a1", percent(20.0), percent(80.0)), acct("a2", percent(65.0), percent(30.0))]);
    assert_eq!(shown(&head.session), Some(65.0), "worst session is a2");
    assert_eq!(shown(&head.weekly), Some(80.0), "worst weekly is a1");
    assert!(head.available);
    assert_eq!(to_value(&head.aggregate), json!({ "strategy": "worst-account", "accountCount": 2, "staleAccountCount": 0 }));
}

/// System base participates in the pool and can be the worst source
#[test]
fn system_base_participates_in_the_pool_and_can_be_the_worst_source() {
    let base = AgentUsage { plan: Some("Max 20x".into()), ..claude(percent(99.0), percent(5.0)) };
    let head = aggregate(Some(&base), vec![acct("a1", percent(40.0), percent(88.0))]);
    assert_eq!(shown(&head.session), Some(99.0), "System is worst for session");
    assert_eq!(shown(&head.weekly), Some(88.0), "account is worst for weekly");
    assert_eq!(head.plan.as_deref(), Some("Max 20x"));
    assert_eq!(head.id, "claude");
}

/// carries the resets/capacity of the chosen worst window and its freshness
#[test]
fn carries_the_resets_and_capacity_of_the_chosen_worst_window_and_its_freshness() {
    let full =
        UsageWindow { percent: 70.0, resets_at: Some(FUTURE.into()), used: Some(700.0), limit: Some(1000.0), remaining: Some(300.0), ..Default::default() };
    let accounts = vec![
        UsageAccount { as_of: Some("2026-07-21T07:00:00Z".into()), ..stale(acct("a1", percent(10.0), None)) },
        UsageAccount { as_of: Some("2026-07-21T08:00:00Z".into()), ..acct("a2", Some(full.clone()), None) },
    ];
    let head = aggregate(None, accounts);
    assert_eq!(head.session, Some(full));
    assert_eq!(head.as_of.as_deref(), Some("2026-07-21T08:00:00Z"), "from the fresh a2 that supplied the shown session");
}

/// null windows everywhere leave head windows null and mark stale
#[test]
fn null_windows_everywhere_leave_head_windows_null_and_mark_stale() {
    let head = aggregate(None, vec![stale(acct("a1", None, None))]);
    assert_eq!(head.session, None);
    assert_eq!(head.weekly, None);
    assert!(head.stale);
    assert_eq!(to_value(&head.aggregate)["staleAccountCount"], 1);
}

/// an expired window (resetsAt in the past) never wins the worst-account pick
#[test]
fn an_expired_window_never_wins_the_worst_account_pick() {
    // The live-bug shape: a stale System reading frozen at 100% from a weekly window that has since reset, next to fresh low per-account
    // readings.
    let base = AgentUsage { stale: true, ..claude(None, until(100.0, PAST)) };
    let head = aggregate(Some(&base), vec![acct("a1", None, until(2.0, FUTURE)), acct("a2", None, until(23.0, FUTURE))]);
    assert_eq!(shown(&head.weekly), Some(23.0));
}

/// windows that all expired leave the head window null
#[test]
fn windows_that_all_expired_leave_the_head_window_null() {
    let head = aggregate(None, vec![acct("a1", until(90.0, PAST), until(100.0, PAST))]);
    assert_eq!(head.session, None);
    assert_eq!(head.weekly, None);
}

/// historical readings stay on account cards without driving current quota aggregates
#[test]
fn historical_readings_stay_on_account_cards_without_driving_current_quota_aggregates() {
    let last_known = UsageLastKnown { session: until(90.0, PAST), weekly: until(100.0, PAST), as_of: Some(PAST.into()), ..Default::default() };
    let account = UsageAccount { last_known: Some(last_known.clone()), needs_reauth: Some(true), ..stale(acct("a", None, None)) };
    let head = aggregate(None, vec![account]);
    assert_eq!(head.session, None);
    assert_eq!(head.weekly, None);
    let accounts = head.accounts.unwrap();
    assert_eq!(accounts[0].last_known, Some(last_known));
    assert_eq!(accounts[0].needs_reauth, Some(true));
}

/// the System base is exposed as a `system` row (expired windows scrubbed)
#[test]
fn the_system_base_is_exposed_as_a_system_row() {
    let base = AgentUsage {
        stale: true,
        plan: Some("Max 20x".into()),
        as_of: Some("2026-07-21T07:00:00Z".into()),
        ..claude(until(10.0, FUTURE), until(100.0, PAST))
    };
    let head = aggregate(Some(&base), vec![acct("a1", None, until(23.0, FUTURE))]);
    let expected = json!({
        "id": "system",
        "label": "System",
        "available": true,
        "stale": true,
        "plan": "Max 20x",
        "session": { "percent": 10, "resetsAt": FUTURE },
        // Its reset already passed: the row must not show the dead 100%.
        "weekly": null,
        "asOf": "2026-07-21T07:00:00Z"
    });
    assert_eq!(to_value(&head.system), expected);
}

/// no System base ⇒ no system row
#[test]
fn no_system_base_no_system_row() {
    assert_eq!(aggregate(None, vec![acct("a1", None, None)]).system, None);
}

/// head is not stale when a fresh window is shown even if another account is stale
#[test]
fn head_is_not_stale_when_a_fresh_window_is_shown_even_if_another_account_is_stale() {
    let head = aggregate(None, vec![stale(acct("a1", None, None)), acct("a2", percent(50.0), percent(50.0))]);
    assert!(!head.stale);
    assert_eq!(to_value(&head.aggregate)["staleAccountCount"], 1);
}
