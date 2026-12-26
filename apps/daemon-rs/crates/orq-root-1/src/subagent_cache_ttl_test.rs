//! Port of apps/daemon/src/subagent-cache-ttl.test.ts
use super::*;
use rt::testing::{TempDir, temp_dir};
use std::cell::Cell;

const MIN: i64 = 60_000;
const DAY: i64 = 24 * 60 * MIN;
/// 2026-10-11T00:00:00Z
const NOW: i64 = 1_791_676_800_000;

fn req(sub: &str, ts: i64, cache_write: i64, cache_read: i64, cache_write1h: i64) -> SubagentRequest {
    SubagentRequest { sub: sub.into(), ts, cache_write, cache_read, cache_write1h }
}

/// `count` subagents on the 5m cache that each wait `gap_min` between two requests and re-write their prefix.
fn idle_agents(count: usize, gap_min: i64) -> Vec<SubagentRequest> {
    (0..count).flat_map(|i| [0, gap_min].map(|gap| req(&format!("idle-{i}"), NOW - DAY + gap * MIN, 100_000, 0, 0))).collect()
}

/// `count` subagents on the 5m cache whose second request follows within a minute and reads the prefix.
fn busy_agents(count: usize) -> Vec<SubagentRequest> {
    (0..count)
        .flat_map(|i| {
            let sub = format!("busy-{i}");
            [req(&sub, NOW - DAY, 100_000, 0, 0), req(&sub, NOW - DAY + MIN, 1_000, 100_000, 0)]
        })
        .collect()
}

#[test]
fn now_is_the_ts_instant() {
    assert_eq!(rt::date::parse_ms("2026-10-11T00:00:00Z"), Some(NOW));
}

/// a 5m subagent that re-writes its prefix after a 10 minute wait would have read it at 1h
#[test]
fn a_5m_subagent_would_have_read_its_prefix_at_1h() {
    let mut requests = idle_agents(1, 10);
    requests.reverse();
    // 5m: two 100k writes at 1.25x. 1h: one 100k write at 2x, then a 100k read at 0.1x.
    assert_eq!(estimate_subagent_cache_costs(&requests), SubagentCacheCosts { requests: 2, cost5m: 250_000.0, cost1h: 210_000.0 });
}

/// a subagent that never waits 5 minutes only pays the dearer 1h write
#[test]
fn a_subagent_that_never_waits_pays_the_dearer_write() {
    // writes 101k, reads 100k: 5m = 126,250 + 10,000; 1h = 202,000 + 10,000
    assert_eq!(estimate_subagent_cache_costs(&busy_agents(1)), SubagentCacheCosts { requests: 2, cost5m: 136_250.0, cost1h: 212_000.0 });
}

/// a wait of an hour or more expires both caches, so only the write price differs
#[test]
fn a_wait_of_an_hour_expires_both_caches() {
    assert_eq!(estimate_subagent_cache_costs(&idle_agents(1, 60)), SubagentCacheCosts { requests: 2, cost5m: 250_000.0, cost1h: 400_000.0 });
}

/// a 1h subagent that read its prefix after a wait would have re-written it at 5m
#[test]
fn a_1h_subagent_would_have_rewritten_its_prefix_at_5m() {
    let costs = estimate_subagent_cache_costs(&[req("a", NOW, 100_000, 5_000, 100_000), req("a", NOW + 10 * MIN, 1_000, 105_000, 1_000)]);
    // 1h is what happened: 2x(101k) + 0.1x(110k) = 213,000.
    // 5m: first request 1.25x100k + 0.1x5k; after the wait only the 5k the agent found warm on its first request is still read,
    // the other 101k is written.
    assert_eq!(costs, SubagentCacheCosts { requests: 2, cost5m: 125_500.0 + 126_750.0, cost1h: 213_000.0 });
}

/// Not in TS: counts no transcript should hold are summed as JS sums them, not overflowed.
#[test]
fn huge_counts_do_not_overflow() {
    let costs = estimate_subagent_cache_costs(&[req("a", NOW, i64::MAX, i64::MAX, 0), req("a", NOW + 10 * MIN, i64::MAX, 0, 0)]);
    assert_eq!(costs, SubagentCacheCosts { requests: 2, cost5m: 23_980_767_295_822_418_000.0, cost1h: 20_291_418_481_080_510_000.0 });
}

/// auto picks 1h when it would have been more than 5% cheaper
#[test]
fn auto_picks_1h_when_cheaper() {
    let decision = decide_subagent_cache_ttl(&idle_agents(300, 10), SubagentCacheTtl::FiveMinutes);
    assert_eq!(decision, SubagentCacheTtlDecision { outcome: SubagentCacheTtlOutcome::OneHour, ttl: SubagentCacheTtl::OneHour, requests: 600, change_pct: Some(-16.0) });
}

/// auto picks 5m when 1h would have been more than 5% dearer
#[test]
fn auto_picks_5m_when_1h_is_dearer() {
    let decision = decide_subagent_cache_ttl(&busy_agents(300), SubagentCacheTtl::OneHour);
    assert_eq!((decision.outcome, decision.ttl), (SubagentCacheTtlOutcome::FiveMinutes, SubagentCacheTtl::FiveMinutes));
}

/// auto keeps the current choice when the two are within 5%
#[test]
fn auto_keeps_the_current_choice_within_the_margin() {
    // 250 idle agents save 10.0M, 132 busy ones cost 10.0M more: about even.
    let mixed = [idle_agents(250, 10), busy_agents(132)].concat();
    let on = decide_subagent_cache_ttl(&mixed, SubagentCacheTtl::OneHour);
    assert_eq!((on.outcome, on.ttl), (SubagentCacheTtlOutcome::Hold, SubagentCacheTtl::OneHour));
    assert!(on.change_pct.unwrap().abs() <= 5.0, "{:?}", on.change_pct);
    assert_eq!(decide_subagent_cache_ttl(&mixed, SubagentCacheTtl::FiveMinutes).ttl, SubagentCacheTtl::FiveMinutes);
}

/// auto falls back to 5m when there are too few subagent requests to judge
#[test]
fn auto_falls_back_to_5m_with_too_few_requests() {
    let decision = decide_subagent_cache_ttl(&idle_agents(100, 10), SubagentCacheTtl::OneHour);
    assert_eq!(decision, SubagentCacheTtlDecision { outcome: SubagentCacheTtlOutcome::Insufficient, ttl: SubagentCacheTtl::FiveMinutes, requests: 200, change_pct: None });
}

/// A controller over a state file in `dir`, its clock, the usage it sees and the times it asked for it.
struct Setup {
    dir: TempDir,
    now: Rc<Cell<i64>>,
    usage: Rc<RefCell<Option<Vec<SubagentRequest>>>>,
    asked: Rc<RefCell<Vec<i64>>>,
}
impl Setup {
    fn new(usage: Option<Vec<SubagentRequest>>) -> Self {
        Self { dir: temp_dir("orq-sub-ttl-"), now: Rc::new(Cell::new(NOW)), usage: Rc::new(RefCell::new(usage)), asked: Rc::default() }
    }
    fn state_file(&self) -> String {
        self.dir.join("subagent-cache-ttl.json")
    }
    /// `None` as `requests`: the usage of this setup; else its own source.
    async fn controller_with(&self, requests: Rc<dyn Fn(i64) -> Option<Vec<SubagentRequest>>>) -> Rc<SubagentCacheTtlController> {
        let now = self.now.clone();
        let c = SubagentCacheTtlController::new(SubagentCacheTtlControllerOptions { state_file: self.state_file(), now: Rc::new(move || now.get()), requests, logger: None });
        c.init().await;
        c
    }
    async fn controller(&self) -> Rc<SubagentCacheTtlController> {
        let (usage, asked) = (self.usage.clone(), self.asked.clone());
        self.controller_with(Rc::new(move |since| {
            asked.borrow_mut().push(since);
            usage.borrow().clone()
        }))
        .await
    }
}

/// always-1h and always-5m apply as chosen without reading any usage
#[rt::test]
async fn fixed_modes_apply_without_reading_usage() {
    let setup = Setup::new(None);
    let c = setup.controller_with(Rc::new(|_| panic!("usage must not be read"))).await;
    assert_eq!(c.resolve(SubagentCacheTtlMode::OneHour).await, SubagentCacheTtl::OneHour);
    assert_eq!(c.resolve(SubagentCacheTtlMode::FiveMinutes).await, SubagentCacheTtl::FiveMinutes);
}

/// auto decides from the last 14 days and keeps the decision for a week
#[rt::test]
async fn auto_keeps_its_decision_for_a_week() {
    let setup = Setup::new(Some(idle_agents(300, 10)));
    let c = setup.controller().await;
    assert_eq!(c.resolve(SubagentCacheTtlMode::Auto).await, SubagentCacheTtl::OneHour);
    assert_eq!(*setup.asked.borrow(), [NOW - 14 * DAY]);

    // Usage turns against 1h, but the week is not over.
    setup.usage.replace(Some(busy_agents(300)));
    setup.now.set(NOW + 7 * DAY - 1);
    assert_eq!(c.resolve(SubagentCacheTtlMode::Auto).await, SubagentCacheTtl::OneHour);
    assert_eq!(setup.asked.borrow().len(), 1);

    setup.now.set(NOW + 7 * DAY);
    assert_eq!(c.resolve(SubagentCacheTtlMode::Auto).await, SubagentCacheTtl::FiveMinutes);
    assert_eq!(setup.asked.borrow().len(), 2);
    let stored = json::parse(&fs::read_file_to_string(&setup.state_file()).await.unwrap()).unwrap();
    assert_eq!(stored["ttl"], "5m");
}

/// auto's decision survives a daemon restart
#[rt::test]
async fn autos_decision_survives_a_restart() {
    let setup = Setup::new(Some(idle_agents(300, 10)));
    assert_eq!(setup.controller().await.resolve(SubagentCacheTtlMode::Auto).await, SubagentCacheTtl::OneHour);
    let restarted = setup.controller_with(Rc::new(|_| panic!("the stored decision is still current"))).await;
    assert_eq!(restarted.resolve(SubagentCacheTtlMode::Auto).await, SubagentCacheTtl::OneHour);
}

/// auto waits for the transcript scan instead of deciding on nothing
#[rt::test]
async fn auto_waits_for_the_transcript_scan() {
    let setup = Setup::new(None);
    let c = setup.controller().await;
    assert_eq!(c.resolve(SubagentCacheTtlMode::Auto).await, SubagentCacheTtl::FiveMinutes);
    assert_eq!(c.status(SubagentCacheTtlMode::Auto).await.unwrap().last_check, None);
    setup.usage.replace(Some(idle_agents(300, 10)));
    assert_eq!(c.resolve(SubagentCacheTtlMode::Auto).await, SubagentCacheTtl::OneHour);
}

/// auto looks again the next day when there was too little usage to judge
#[rt::test]
async fn auto_looks_again_the_next_day() {
    let setup = Setup::new(Some(idle_agents(10, 10)));
    let c = setup.controller().await;
    assert_eq!(c.resolve(SubagentCacheTtlMode::Auto).await, SubagentCacheTtl::FiveMinutes);
    setup.usage.replace(Some(idle_agents(300, 10)));
    setup.now.set(NOW + DAY - 1);
    assert_eq!(c.resolve(SubagentCacheTtlMode::Auto).await, SubagentCacheTtl::FiveMinutes);
    setup.now.set(NOW + DAY);
    assert_eq!(c.resolve(SubagentCacheTtlMode::Auto).await, SubagentCacheTtl::OneHour);
}

/// an unreadable stored decision is ignored
#[rt::test]
async fn an_unreadable_stored_decision_is_ignored() {
    let setup = Setup::new(Some(idle_agents(300, 10)));
    setup.dir.write("subagent-cache-ttl.json", "{not json");
    assert_eq!(setup.controller().await.resolve(SubagentCacheTtlMode::Auto).await, SubagentCacheTtl::OneHour);
}

/// status reports the mode, what launches get, and auto's last and next check
#[rt::test]
async fn status_reports_the_mode_and_autos_checks() {
    let setup = Setup::new(Some(idle_agents(300, 10)));
    let c = setup.controller().await;
    let status = c.status(SubagentCacheTtlMode::Auto).await.unwrap();
    assert_eq!(
        json::stringify(&status),
        r#"{"mode":"auto","ttl":"1h","lastCheck":{"at":"2026-10-11T00:00:00.000Z","outcome":"1h","requests":600,"windowDays":14,"changePct":-16},"nextCheckAt":"2026-10-18T00:00:00.000Z"}"#
    );
    // A fixed mode reports itself and never schedules a check.
    let fixed = c.status(SubagentCacheTtlMode::FiveMinutes).await.unwrap();
    assert_eq!((fixed.mode, fixed.ttl, fixed.next_check_at), (api::SubagentCacheTtlMode::FiveMinutes, api::SubagentCacheTtl::FiveMinutes, None));
}
