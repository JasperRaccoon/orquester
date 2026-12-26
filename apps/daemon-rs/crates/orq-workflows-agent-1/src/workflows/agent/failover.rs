//! Port of apps/daemon/src/workflows/agent/failover.ts
//!
//! The usage-limit / auth failover loop's decisions (spec §5.4).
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
use super::families::account_family_of;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AccountSelectionDecision, AccountSkip, AgentHop};
use orq_config_3::config_pkg::{AccountCooldown, AccountCooldownReason, AgentChainEntry, AgentModelOption};
use orq_workflows_1::workflows::contracts::{AccountsReader, Clock, CooldownStore, UsageReader};
use rt::Result;
use rt::date::Date;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::rc::Rc;

/// The agent/model/account a block runs (or is about to run) on. Persisted in the block's wait state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentCandidate {
    pub chain_index: usize,
    pub agent: String,
    pub model: String,
    pub options: Vec<AgentModelOption>,
    pub account_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    /// `cooldown_subject(agent, model, account_id).family`: the key family of its cooldowns and exclusions.
    pub family: String,
    /// `cooldown_subject(…).account`: the key's account part: the account id, or the provider for an accountless launch. Absent on a
    /// state persisted before it existed (the account id then).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cooldown_account: Option<String>,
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
    /// `<family>:<accountId>` → until when it was cooled down by THIS block.
    pub tried: IndexMap<String, String>,
    /// Keys unusable for the rest of the run (auth failures, an account the daemon refused).
    pub unusable: Vec<String>,
    /// Chain indices the catalogue refused (unknown model, agent not installed).
    pub bad_chains: Vec<usize>,
    /// Skips this block recorded itself (catalogue, refused accounts), shown with every selection.
    pub extra_skips: Vec<AccountSkip>,
    /// `<family>:<accountId>` → how often THIS block cooled it down. A limit that names no reset is cooled 1 h, then 2 h, 4 h …
    /// (`build_cooldown`'s `strikes`), so a long wait-for-reset does not wake hourly to hit the same wall. Absent on a state persisted
    /// before it existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strikes: Option<IndexMap<String, i64>>,
}

/// The memory of a block that has not hopped.
pub fn empty_memory() -> FailoverMemory {
    FailoverMemory { strikes: Some(IndexMap::new()), ..FailoverMemory::default() }
}

/// The key of the candidate's cooldowns and exclusions (`cooldown_key`).
pub fn candidate_key(candidate: &AgentCandidate) -> String {
    todo!()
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

/// §5.4 step 1: cool the account down in the shared store and remember it in the block. `memory` is changed before the first await.
pub async fn cool_down(
    deps: &FailoverDeps,
    memory: &RefCell<FailoverMemory>,
    candidate: &AgentCandidate,
    failure: AccountFailure,
) -> Result<AccountCooldown> {
    todo!()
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

/// The first eligible candidate from chain entry `from` on (§5.2, entry by entry), each checked by `check` (the catalogue and the family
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
    todo!()
}

/// The hop cap (§5.4): a block runs on at most this many hops, the initial one included. A hop that RESUMES after a wait for a reset
/// (`via: "resumed"`) is not counted: it is the same work going on once the quota refilled, and `whenAllBurnt: "wait-for-reset"` bounds
/// those by `maxWaitHours` already.
pub fn hop_cap_reached(hops: &[AgentHop]) -> bool {
    todo!()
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
    todo!()
}

/// The hops of an `all_burnt` error, joined: "claude/therealeduard465 → usage limit (resets 22:40)".
pub fn describe_hops(hops: &[AgentHop]) -> String {
    todo!()
}
