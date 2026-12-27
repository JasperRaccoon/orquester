//! Port of apps/daemon/src/workflows/agent/cooldowns.test.ts
use super::*;
use orq_workflows_1::workflows::contracts::ClockTimer;
use orq_workflows_2::workflows::state_store::WorkflowStateStoreOptions;
use rt::testing::temp_dir;
use std::cell::Cell;

/// 2026-09-28T12:00:00.000Z
const NOW: i64 = 1_790_596_800_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

fn at(ms: i64) -> String {
    date::iso(NOW + ms)
}

fn cd(until_ms: i64, reason: AccountCooldownReason) -> AccountCooldown {
    AccountCooldown { until: at(until_ms), reason, set_at: at(0), detail: None, extra: Default::default() }
}

struct TestClock(Cell<i64>);
impl Clock for TestClock {
    fn now(&self) -> Date {
        Date::from_ms(self.0.get())
    }
    fn set_timeout(&self, _f: Box<dyn FnOnce()>, _ms: i64) -> ClockTimer {
        panic!("the cooldown store sets no timer")
    }
}

fn sorted<'a>(keys: impl Iterator<Item = &'a String>) -> Vec<&'a str> {
    let mut keys: Vec<&str> = keys.map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

/// the cooldown store keys <family>:<accountId>, serves only active ones and prunes expired on write
#[rt::test]
async fn the_store_keys_by_family_and_account_and_prunes_expired_on_write() {
    use AccountCooldownReason::{Auth, UsageLimit};
    assert_eq!(at(0), "2026-09-28T12:00:00.000Z");
    let clock = Rc::new(TestClock(Cell::new(NOW)));
    let root = temp_dir("orq-cooldowns-");
    let path = root.join("state.json");
    let store = WorkflowStateStore::new(WorkflowStateStoreOptions { path: path.clone(), logger: None });
    let cooldowns = create_cooldown_store(store.clone(), clock.clone());
    cooldowns.set("claude", "a1", cd(HOUR, UsageLimit)).await.unwrap();
    cooldowns.set("codex", "system", cd(3 * HOUR, Auth)).await.unwrap();
    assert_eq!(sorted(store.get().cooldowns.keys()), ["claude:a1", "codex:system"]);
    assert_eq!(cooldowns.get("claude", "a1"), Some(cd(HOUR, UsageLimit)));
    assert_eq!(cooldowns.get("claude", "a2"), None);
    assert_eq!(cooldowns.get("codex", "a1"), None, "keyed per family");

    clock.0.set(NOW + 2 * HOUR);
    assert_eq!(cooldowns.get("claude", "a1"), None, "expired");
    assert_eq!(sorted(cooldowns.list().keys()), ["codex:system"]);

    cooldowns.set("grok", "g1", cd(5 * HOUR, UsageLimit)).await.unwrap();
    assert_eq!(sorted(store.get().cooldowns.keys()), ["codex:system", "grok:g1"]);
    let file = json::parse(&rt::fs::read_file_to_string(&path).await.unwrap()).unwrap();
    assert_eq!(sorted(file["cooldowns"].as_object().unwrap().keys()), ["codex:system", "grok:g1"]);
}

/// cooldownUntil: resetsAt, else the burnt window's reset, else an hour; auth always an hour
#[test]
fn until_the_reset_else_the_burnt_windows_else_an_hour() {
    let base = CooldownInput::new(Date::from_ms(NOW), AccountCooldownReason::UsageLimit);
    let until = |resets_at: Option<&str>, usage_reset_at: Option<&str>| build_cooldown(CooldownInput { resets_at, usage_reset_at, ..base }).until;
    assert_eq!(until(Some(&at(3 * HOUR)), Some(&at(DAY))), at(3 * HOUR));
    assert_eq!(until(Some(&at(-HOUR)), Some(&at(DAY))), at(DAY), "a past resetsAt");
    assert_eq!(until(Some(&at(9 * DAY)), Some(&at(DAY))), at(DAY), "beyond 8 days");
    assert_eq!(until(Some("garbage"), Some(&at(8 * DAY))), at(8 * DAY), "8 days is allowed");
    assert_eq!(until(None, Some(&at(9 * DAY))), at(HOUR));
    assert_eq!(build_cooldown(base).until, at(HOUR));
    let resets_at = at(3 * HOUR);
    let auth = CooldownInput { resets_at: Some(&resets_at), ..CooldownInput::new(Date::from_ms(NOW), AccountCooldownReason::Auth) };
    assert_eq!(build_cooldown(auth).until, at(HOUR));
}

/// cooldownUntil: a limit with no known reset escalates per strike (1 h, 2 h, 4 h at most); a known reset never does
#[test]
fn a_limit_with_no_known_reset_escalates_per_strike() {
    let base = CooldownInput::new(Date::from_ms(NOW), AccountCooldownReason::UsageLimit);
    for (strikes, hours) in [(0, 1), (1, 2), (2, 4), (9, 4)] {
        assert_eq!(build_cooldown(CooldownInput { strikes: Some(strikes), ..base }).until, at(hours * HOUR), "{strikes} strikes");
    }
    let soon = at(30 * 60_000);
    assert_eq!(build_cooldown(CooldownInput { strikes: Some(5), resets_at: Some(&soon), ..base }).until, soon);
    let auth = CooldownInput { strikes: Some(5), ..CooldownInput::new(Date::from_ms(NOW), AccountCooldownReason::Auth) };
    assert_eq!(build_cooldown(auth).until, at(HOUR), "auth stays an hour");
}
