//! Port of apps/daemon/src/workflows/agent/cooldowns.ts
//!
//! Account cooldowns (spec §5.4 step 1). An account that hit a usage limit (or failed to sign in) is cooled down in
//! `workflow-state.json`, keyed `<family>:<accountId>` (`cooldown_key`), and every workflow's selection skips it until then: the same
//! account is not burnt again by the next block or the next run. `list()` serves only the active ones; expired ones are pruned on every
//! write.
use super::families::cooldown_key;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_config_3::config_pkg::{AccountCooldown, AccountCooldownReason};
use orq_workflows_1::workflows::contracts::{Clock, CooldownStore};
use orq_workflows_2::workflows::state_store::WorkflowStateStore;
use rt::date::{self, Date};
use rt::{Result, json};
use std::rc::Rc;

/// A provider reset further out than this is not believed (a misparsed or epoch-shifted stamp).
const MAX_COOLDOWN_MS: i64 = 8 * 24 * 60 * 60_000;
/// No reset known, or an auth failure: try again in an hour.
const DEFAULT_COOLDOWN_MS: i64 = 60 * 60_000;
/// A limit with no known reset that repeats on the same account doubles its cooldown, up to this.
const MAX_ESCALATED_COOLDOWN_MS: i64 = 4 * 60 * 60_000;

fn is_active(cooldown: &AccountCooldown, now_ms: f64) -> bool {
    let until = date::parse(&cooldown.until);
    until.is_finite() && until > now_ms
}

/// `createCooldownStore`'s object.
struct StateCooldowns {
    state_store: Rc<WorkflowStateStore>,
    clock: Rc<dyn Clock>,
}

#[async_trait(?Send)]
impl CooldownStore for StateCooldowns {
    fn get(&self, family: &str, account_id: &str) -> Option<AccountCooldown> {
        let cooldown = self.state_store.with(|state| state.cooldowns.get(&cooldown_key(family, account_id)).cloned())?;
        is_active(&cooldown, self.clock.now().get_time()).then_some(cooldown)
    }
    async fn set(&self, family: &str, account_id: &str, cooldown: AccountCooldown) -> Result<()> {
        let landed = self.state_store.update(|draft| {
            let now_ms = self.clock.now().get_time();
            draft.cooldowns.retain(|_, existing| is_active(existing, now_ms));
            draft.cooldowns.insert(cooldown_key(family, account_id), cooldown);
            Ok(())
        });
        landed.await
    }
    fn list(&self) -> IndexMap<String, AccountCooldown> {
        let now_ms = self.clock.now().get_time();
        self.state_store.with(|state| {
            state.cooldowns.iter().filter(|(_, cooldown)| is_active(cooldown, now_ms)).map(|(key, cooldown)| (key.clone(), cooldown.clone())).collect()
        })
    }
}

/// The cooldowns of `workflow-state.json`. Only `clock.now()` is used.
pub fn create_cooldown_store(state_store: Rc<WorkflowStateStore>, clock: Rc<dyn Clock>) -> Rc<dyn CooldownStore> {
    Rc::new(StateCooldowns { state_store, clock })
}

/// What [`build_cooldown`] decides by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CooldownInput<'a> {
    /// The reset the provider's failure named.
    pub resets_at: Option<&'a str>,
    /// The reset of the account's burnt window in the usage snapshot (`burnt_window_reset_at`).
    pub usage_reset_at: Option<&'a str>,
    pub now: Date,
    pub reason: AccountCooldownReason,
    /// How often the same block cooled the same key down before. Default 0.
    pub strikes: Option<i64>,
    pub detail: Option<&'a str>,
}
impl CooldownInput<'_> {
    /// Nothing known but when and why. The base for `CooldownInput { resets_at: …, ..CooldownInput::new(…) }`.
    pub fn new(now: Date, reason: AccountCooldownReason) -> Self {
        Self { resets_at: None, usage_reset_at: None, now, reason, strikes: None, detail: None }
    }
}

fn cooldown_until(input: &CooldownInput<'_>) -> Date {
    let now_ms = input.now.get_time();
    if input.reason == AccountCooldownReason::Auth {
        return Date::new(now_ms + DEFAULT_COOLDOWN_MS as f64);
    }
    for stamp in [input.resets_at, input.usage_reset_at] {
        let t = stamp.map_or(f64::NAN, date::parse);
        if t.is_finite() && t > now_ms && t - now_ms <= MAX_COOLDOWN_MS as f64 {
            return Date::new(t);
        }
    }
    let strikes = input.strikes.unwrap_or(0).clamp(0, 16);
    Date::new(now_ms + (DEFAULT_COOLDOWN_MS << strikes).min(MAX_ESCALATED_COOLDOWN_MS) as f64)
}

/// The record `CooldownStore::set` takes. Until when an account cools down:
///   - auth failure: now + 1 h (the account is also unusable for the rest of the run: the engine's `exclude` set, not this);
///   - usage limit: the provider's `resets_at` when it is in the future and at most 8 days out; else `usage_reset_at` under the same
///     bounds; else now + 1 h, doubled for every earlier cooldown the same block gave the same key (`strikes`: 1 h, 2 h, then 4 h at
///     most), so a wait-for-reset on an account that never names its reset does not wake every hour to hit the same limit again.
pub fn build_cooldown(input: CooldownInput<'_>) -> AccountCooldown {
    AccountCooldown {
        until: cooldown_until(&input).to_iso_string().unwrap_or_default(),
        reason: input.reason,
        set_at: input.now.to_iso_string().unwrap_or_default(),
        detail: json::non_empty(input.detail).map(str::to_owned),
        extra: Default::default(),
    }
}

#[cfg(test)]
#[path = "cooldowns_test.rs"]
mod cooldowns_test;
