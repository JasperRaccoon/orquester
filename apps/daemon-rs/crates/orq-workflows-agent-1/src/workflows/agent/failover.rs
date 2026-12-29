//! Port of apps/daemon/src/workflows/agent/failover.ts
//!
//! The usage-limit / auth failover loop's decisions.
//!
//! The invariant: **a usage limit or an auth failure never fails an agent block while any eligible candidate remains in its chain.** The
//! loop, per block (the executor drives it, persisting every step: see executor.rs):
//!
//!   1. cool the account down (`build_cooldown`: the provider's `resetsAt`, else the reset of the account's burnt window in the usage
//!      snapshot, else 1 h; an auth failure 1 h and unusable for the rest of the run), shared by every workflow through the
//!      `CooldownStore`;
//!   2. interrupt the work (no `turnId`: the turn AND its background work, which run on the same exhausted account) and wait until the
//!      session is idle;
//!   3. the next eligible account of the SAME chain entry: the in-session account switch (`POST /api/sessions/:id/account`) and the
//!      continue message; OpenCode has no accounts, and a switch the host keeps refusing (after one more idle wait) is handed off instead;
//!   4. otherwise the next candidate (the same entry's next account in a new session when the switch was refused, else the next chain
//!      entry) in a NEW session with the handoff prompt;
//!   5. nothing left: `whenAllBurnt: "fail"` fails `all_burnt` with every hop and skip, or `"wait-for-reset"` waits for the earliest
//!      reset (≤ `maxWaitHours` from the first wait), then resumes on that account, in the same session when it is the same chain entry.
//!
//! At most 12 hops (`WORKFLOW_LIMITS.max_agent_hops`, the initial one included); an account is tried at most once unless its cooldown
//! expired meanwhile. A hop never spends a `retry`.
use super::cooldowns::{CooldownInput, build_cooldown};
use super::families::{account_family_of, cooldown_key, cooldown_subject};
use super::select::{BurntWindowInput, SelectAccountInput, burnt_window_reset_at, format_duration, select_account};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AccountSelectionChoice, AccountSelectionDecision, AccountSkip, AgentFailureReason, AgentHop, AgentHopVia, SYSTEM_ACCOUNT_ID, WORKFLOW_LIMITS,
};
use orq_config_3::config_pkg::{AccountCooldown, AccountCooldownReason, AgentChainEntry, AgentModelOption};
use orq_workflows_1::workflows::contracts::{AccountsReader, Clock, CooldownStore, UsageReader};
use rt::date::{self, Date};
use rt::serde_ext::{lenient, lenient_vec};
use rt::{Result, json, str16};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// The entries of a persisted map: a value of the wrong shape reads as `T::default()`, anything that is no object as empty.
fn entries<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(from: D) -> std::result::Result<IndexMap<String, T>, D::Error> {
    Ok(match Value::deserialize(from)? {
        Value::Object(map) => map.into_iter().map(|(key, value)| (key, serde_json::from_value(value).unwrap_or_default())).collect(),
        _ => IndexMap::new(),
    })
}
fn some_entries<'de, D: Deserializer<'de>>(from: D) -> std::result::Result<Option<IndexMap<String, i64>>, D::Error> {
    entries(from).map(Some)
}

/// The agent/model/account a block runs (or is about to run) on. Persisted in the block's wait state, which TS only casts: an odd field
/// costs itself, never the state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentCandidate {
    #[serde(deserialize_with = "lenient")]
    pub chain_index: usize,
    #[serde(deserialize_with = "lenient")]
    pub agent: String,
    #[serde(deserialize_with = "lenient")]
    pub model: String,
    #[serde(deserialize_with = "lenient_vec")]
    pub options: Vec<AgentModelOption>,
    #[serde(deserialize_with = "lenient")]
    pub account_id: String,
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    /// `cooldown_subject(agent, model, account_id).family`: the key family of its cooldowns and exclusions.
    #[serde(deserialize_with = "lenient")]
    pub family: String,
    /// `cooldown_subject(…).account`: the key's account part: the account id, or the provider for an accountless launch. Absent on a
    /// state persisted before it existed (the account id then).
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub cooldown_account: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

/// The live readers the loop decides by. Only `clock.now()` is used.
#[derive(Clone)]
pub struct FailoverDeps {
    pub usage: Rc<dyn UsageReader>,
    pub accounts: Rc<dyn AccountsReader>,
    pub cooldowns: Rc<dyn CooldownStore>,
    pub clock: Rc<dyn Clock>,
}

/// What the block remembers across hops (part of the persisted state). A new one is [`empty_memory`].
///
/// The functions here take it as `&RefCell<FailoverMemory>` and never hold a borrow across an await: a knowledge run's workers share one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FailoverMemory {
    /// `<family>:<accountId>` → until when it was cooled down by THIS block. One that is no date stays excluded.
    #[serde(deserialize_with = "entries")]
    pub tried: IndexMap<String, String>,
    /// Keys unusable for the rest of the run (auth failures, an account the daemon refused).
    #[serde(deserialize_with = "lenient_vec")]
    pub unusable: Vec<String>,
    /// Chain indices the catalogue refused (unknown model, agent not installed).
    #[serde(deserialize_with = "lenient_vec")]
    pub bad_chains: Vec<usize>,
    /// Skips this block recorded itself (catalogue, refused accounts), shown with every selection.
    #[serde(deserialize_with = "lenient_vec")]
    pub extra_skips: Vec<AccountSkip>,
    /// `<family>:<accountId>` → how often THIS block cooled it down. A limit that names no reset is cooled 1 h, then 2 h, 4 h …
    /// (`build_cooldown`'s `strikes`), so a long wait-for-reset does not wake hourly to hit the same wall. Absent on a state persisted
    /// before it existed.
    #[serde(deserialize_with = "some_entries", skip_serializing_if = "Option::is_none")]
    pub strikes: Option<IndexMap<String, i64>>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

/// The memory of a block that has not hopped.
pub fn empty_memory() -> FailoverMemory {
    FailoverMemory { strikes: Some(IndexMap::new()), ..FailoverMemory::default() }
}

/// Keys whose cooldown no early reset may end: the ones this block cooled down twice or more. A limit the usage windows do not show would
/// otherwise bounce the block between its accounts.
fn excluded_keys(memory: &FailoverMemory, now: Date) -> IndexSet<String> {
    let mut out = IndexSet::new();
    let now_ms = now.get_time();
    for (key, until) in &memory.tried {
        let t = date::parse(until);
        let strikes = memory.strikes.as_ref().and_then(|strikes| strikes.get(key).copied()).unwrap_or(1);
        if !t.is_finite() || (t > now_ms && strikes > 1) {
            out.insert(key.clone());
        }
    }
    out
}

fn candidate_from_choice(choice: &AccountSelectionChoice) -> AgentCandidate {
    let subject = cooldown_subject(&choice.agent, &choice.model, &choice.account_id);
    AgentCandidate {
        chain_index: choice.chain_index,
        agent: choice.agent.clone(),
        model: choice.model.clone(),
        options: choice.options.clone().unwrap_or_default(),
        account_id: choice.account_id.clone(),
        account_label: json::non_empty(choice.account_label.as_deref()).map(str::to_owned),
        family: subject.family,
        cooldown_account: Some(subject.account),
        extra: Default::default(),
    }
}

/// The account part of the candidate's key.
fn cooldown_account_of(candidate: &AgentCandidate) -> &str {
    candidate.cooldown_account.as_deref().unwrap_or(&candidate.account_id)
}

/// The key of the candidate's cooldowns and exclusions (`cooldown_key`).
pub fn candidate_key(candidate: &AgentCandidate) -> String {
    cooldown_key(&candidate.family, cooldown_account_of(candidate))
}

/// Does this candidate run under a managed account (so an in-session switch means anything)?
pub fn is_accountful(candidate: &AgentCandidate) -> bool {
    account_family_of(&candidate.agent).is_some()
}

/// The account failure [`cool_down`] records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountFailure {
    pub reason: AccountCooldownReason,
    pub resets_at: Option<String>,
    pub message: Option<String>,
}
impl AccountFailure {
    /// A failure that named neither a reset nor a message.
    pub fn new(reason: AccountCooldownReason) -> Self {
        Self { reason, resets_at: None, message: None }
    }
}

/// Cool the account down in the shared store and remember it in the block. `memory` is changed before the first await.
pub async fn cool_down(
    deps: &FailoverDeps,
    memory: &RefCell<FailoverMemory>,
    candidate: &AgentCandidate,
    failure: AccountFailure,
) -> Result<AccountCooldown> {
    let now = deps.clock.now();
    // The usage snapshot describes managed accounts and a family's system login only: an accountless launch (OpenCode) has no row of
    // its own.
    let usage_reset_at = match account_family_of(&candidate.agent) {
        Some(family) if failure.reason == AccountCooldownReason::UsageLimit => burnt_window_reset_at(BurntWindowInput {
            usage: &deps.usage.snapshot(),
            family: family.as_str(),
            account_id: &candidate.account_id,
            now,
        }),
        _ => None,
    };
    let key = candidate_key(candidate);
    let strikes = memory.borrow().strikes.as_ref().and_then(|strikes| strikes.get(&key).copied()).unwrap_or(0);
    let detail = failure.message.as_deref().map(|message| str16::slice(message, 0, 500));
    let cooldown = build_cooldown(CooldownInput {
        resets_at: failure.resets_at.as_deref(),
        usage_reset_at: usage_reset_at.as_deref(),
        now,
        reason: failure.reason,
        strikes: Some(strikes),
        detail: detail.as_deref(),
    });
    {
        let mut memory = memory.borrow_mut();
        memory.tried.insert(key.clone(), cooldown.until.clone());
        memory.strikes.get_or_insert_default().insert(key.clone(), strikes + 1);
        if failure.reason == AccountCooldownReason::Auth && !memory.unusable.contains(&key) {
            memory.unusable.push(key);
        }
    }
    deps.cooldowns.set(&candidate.family, cooldown_account_of(candidate), cooldown.clone()).await?;
    Ok(cooldown)
}

/// Selection over the live readers, for one chain entry.
fn select_entry(deps: &FailoverDeps, chain: &[AgentChainEntry], memory: &RefCell<FailoverMemory>, index: usize) -> AccountSelectionDecision {
    let now = deps.clock.now();
    let (usage, accounts, cooldowns) = (deps.usage.snapshot(), deps.accounts.list(), deps.cooldowns.list());
    let exclude = excluded_keys(&memory.borrow(), now);
    let unusable: IndexSet<String> = memory.borrow().unusable.iter().cloned().collect();
    select_account(SelectAccountInput {
        chain,
        usage: &usage,
        accounts: &accounts,
        cooldowns: &cooldowns,
        now,
        exclude: Some(&exclude),
        unusable: Some(&unusable),
        only_chain_index: Some(index),
    })
}

rt::string_enum! {
    /// What a refused [`CandidateCheck`] rules out for the rest of the block.
    pub enum CandidateScope { Chain = "chain", Account = "account" }
}

/// What the catalogue says of a candidate.
#[derive(Clone, Debug, PartialEq)]
pub enum CandidateCheck {
    /// `{ ok: true, candidate }`: runnable, as this (its model and options resolved).
    Ok(AgentCandidate),
    /// `{ ok: false, scope, skip }`
    Refused { scope: CandidateScope, skip: AccountSkip },
}

/// [`pick_candidate`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub enum PickResult {
    Chosen { candidate: AgentCandidate, decision: AccountSelectionDecision },
    None { decision: AccountSelectionDecision },
}
impl PickResult {
    /// The decision, either way.
    pub fn decision(&self) -> &AccountSelectionDecision {
        match self {
            Self::Chosen { decision, .. } | Self::None { decision } => decision,
        }
    }
}

/// The first eligible candidate from chain entry `from` on (entry by entry), each checked by `check` (the catalogue and the family
/// re-check). A refused chain entry is passed over for the rest of the block; a refused account is excluded and its entry evaluated
/// again. The decision carries every skip (selection's and the block's own) and, when nothing is eligible, the earliest instant a
/// candidate frees up. Fails only when `check` does.
pub async fn pick_candidate(
    deps: &FailoverDeps,
    chain: &[AgentChainEntry],
    memory: &RefCell<FailoverMemory>,
    from: usize,
    check: impl AsyncFn(AgentCandidate) -> Result<CandidateCheck>,
) -> Result<PickResult> {
    let mut skipped: Vec<AccountSkip> = Vec::new();
    let mut fallen_from: IndexSet<&str> = IndexSet::new();
    let mut earliest: Option<i64> = None;
    let mut usage_as_of: Option<String> = None;
    let with_extra = |skipped: &[AccountSkip]| -> Vec<AccountSkip> { memory.borrow().extra_skips.iter().chain(skipped).cloned().collect() };
    for (index, entry) in chain.iter().enumerate().skip(from) {
        if memory.borrow().bad_chains.contains(&index) {
            continue;
        }
        for _ in 0..64 {
            let decision = select_entry(deps, chain, memory, index);
            if let Some(as_of) = json::non_empty(decision.usage_as_of.as_deref())
                && usage_as_of.as_deref().is_none_or(|newest| date::parse(as_of) > date::parse(newest))
            {
                usage_as_of = Some(as_of.to_owned());
            }
            let Some(chosen) = &decision.chosen else {
                skipped.extend(decision.skipped);
                if let Some(t) = decision.earliest_reset_at.as_deref().and_then(date::parse_ms) {
                    earliest = Some(earliest.map_or(t, |earliest| earliest.min(t)));
                }
                fallen_from.insert(&entry.agent);
                break;
            };
            let candidate = candidate_from_choice(chosen);
            let checked = match check(candidate.clone()).await? {
                CandidateCheck::Ok(checked) => checked,
                CandidateCheck::Refused { scope, skip } => {
                    let mut memory = memory.borrow_mut();
                    memory.extra_skips.push(skip);
                    if scope == CandidateScope::Chain {
                        memory.bad_chains.push(index);
                        fallen_from.insert(&entry.agent);
                        break;
                    }
                    let key = candidate_key(&candidate);
                    if !memory.unusable.contains(&key) {
                        memory.unusable.push(key);
                    }
                    continue;
                }
            };
            let fallback = if fallen_from.is_empty() {
                String::new()
            } else {
                let from = fallen_from.iter().copied().collect::<Vec<_>>().join(", ");
                format!(" — fallback to {} (chain entry {}): no eligible account for {from}", candidate.agent, index + 1)
            };
            let mut choice = chosen.clone();
            choice.model = checked.model.clone();
            if !checked.options.is_empty() {
                choice.options = Some(checked.options.clone());
            }
            let decision = AccountSelectionDecision {
                chosen: Some(choice),
                reason: format!("{}{fallback}", decision.reason),
                usage_as_of: decision.usage_as_of.or(usage_as_of).filter(|as_of| !as_of.is_empty()),
                skipped: with_extra(&skipped).into_iter().chain(decision.skipped).collect(),
                earliest_reset_at: None,
                origin: rt::Origin::new(),
            };
            return Ok(PickResult::Chosen { candidate: checked, decision });
        }
    }
    let now = deps.clock.now().get_time() as i64;
    let frees_up = earliest.map_or(String::new(), |earliest| format!(" — the earliest frees up in {}", format_duration(earliest - now)));
    Ok(PickResult::None {
        decision: AccountSelectionDecision {
            chosen: None,
            reason: format!("No eligible account left in the chain{frees_up}."),
            usage_as_of,
            skipped: with_extra(&skipped),
            earliest_reset_at: earliest.map(date::iso),
            origin: rt::Origin::new(),
        },
    })
}

/// The hop cap: a block runs on at most this many hops, the initial one included. A hop that RESUMES after a wait for a reset
/// (`via: "resumed"`) is not counted: it is the same work going on once the quota refilled, and `whenAllBurnt: "wait-for-reset"` bounds
/// those by `maxWaitHours` already.
pub fn hop_cap_reached(hops: &[AgentHop]) -> bool {
    hops.iter().filter(|hop| hop.via != AgentHopVia::Resumed).count() >= WORKFLOW_LIMITS.max_agent_hops
}

/// What [`reset_wait_until`] counts from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResetWaitInput {
    pub now: Date,
    pub first_wait_at: Date,
    pub max_wait_hours: f64,
}

/// `whenAllBurnt: "wait-for-reset"`: until when to wait, or `None` when the earliest reset is unknown or beyond `max_wait_hours` counted
/// from the block's first wait.
pub fn reset_wait_until(decision: &AccountSelectionDecision, input: ResetWaitInput) -> Option<Date> {
    let earliest = decision.earliest_reset_at.as_deref().map_or(f64::NAN, date::parse);
    if !earliest.is_finite() {
        return None;
    }
    let limit = input.first_wait_at.get_time() + input.max_wait_hours * 60.0 * 60_000.0;
    if earliest > limit {
        return None;
    }
    // A reset already past (a stale reading): look again shortly rather than spin.
    Some(Date::new(earliest.max(input.now.get_time() + 1_000.0)))
}

/// The hops of an `all_burnt` error, joined: "claude/therealeduard465 → usage limit (resets 22:40)".
pub fn describe_hops(hops: &[AgentHop]) -> String {
    let line = |hop: &AgentHop| {
        let account = match &hop.account_label {
            Some(label) => label,
            None if hop.account_id == SYSTEM_ACCOUNT_ID => "system",
            None => &hop.account_id,
        };
        let who = format!("{}/{account}", hop.agent);
        let Some(reason) = hop.reason else { return who };
        let why = if reason == AgentFailureReason::Auth { "sign-in failed" } else { "usage limit" };
        let resets = json::non_empty(hop.resets_at.as_deref()).map_or(String::new(), |at| format!(" (resets {at})"));
        format!("{who} → {why}{resets}")
    };
    hops.iter().map(line).collect::<Vec<_>>().join(" → ")
}

#[cfg(test)]
#[path = "failover_test.rs"]
mod failover_test;
