//! Port of apps/daemon/src/gpt-image/accounts.ts
//!
//! Which Codex account GPT Image uses, and its login (design `docs/superpowers/specs/2026-11-10-gpt-image-plugin-design.md` §5).
//!
//! - **Eligible:** a Codex account that is not `needs_reauth` and whose plan is not Free. The plan comes from the access token's claims
//!   (`parse_codex_plan`), else the account record; unknown counts as eligible (the upstream refusal then says so, §11).
//! - **`auto`:** the eligible accounts in Settings order; the caller fails over once on an exhausted limit. **A pinned account** is the only candidate
//!   and never fails over.
//! - **The login** is read through `AgentAccountsService::codex_login` and renewed only through `refresh_now(Codex, id, { allow_held: true })`, the
//!   daemon's one refresher, safe beside a live Codex chat because Codex adopts a daemon-refreshed `auth.json`. Nothing here posts a refresh token or
//!   writes `auth.json`.
use super::errors::{FREE_PLAN_MESSAGE, GptImageError, GptImageErrorCode, NO_ACCOUNT_MESSAGE, needs_sign_in_message};
use super::upstream::UpstreamCredentials;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentAccount, AgentAccountAgent, GptImageAccountBlock, GptImageAccountInfo};
use orq_root_4::agent_account_refresh::REFRESH_MARGIN_MS;
use orq_root_4::agent_accounts::{AccountRefreshOutcome, AgentAccountsService, ManagedAgent, RefreshNowOptions};
use rt::events::Subscription;
use rt::{Error, Result};
use std::rc::Rc;

pub use orq_root_4::agent_accounts::CodexLogin;

/// What GPT Image needs of [`AgentAccountsService`], which implements it.
#[async_trait(?Send)]
pub trait GptImageAccountsPort {
    /// `list().accounts`: every managed account, in Settings order.
    fn list(&self) -> Vec<AgentAccount>;
    async fn codex_login(&self, id: &str) -> Result<Option<CodexLogin>>;
    /// `agent` is always Codex.
    async fn refresh_now(&self, agent: ManagedAgent, id: &str, options: RefreshNowOptions) -> Result<AccountRefreshOutcome>;
    async fn mark_needs_reauth(&self, id: &str, value: bool) -> Result<()>;
    /// `events?.on("changed", listener)`; `None` (the default) without `events`.
    fn on_changed(&self, _listener: Rc<dyn Fn()>) -> Option<Subscription> {
        None
    }
}

#[async_trait(?Send)]
impl GptImageAccountsPort for AgentAccountsService {
    fn list(&self) -> Vec<AgentAccount> {
        AgentAccountsService::list(self).accounts
    }
    async fn codex_login(&self, id: &str) -> Result<Option<CodexLogin>> {
        Ok(AgentAccountsService::codex_login(self, id).await)
    }
    async fn refresh_now(&self, agent: ManagedAgent, id: &str, options: RefreshNowOptions) -> Result<AccountRefreshOutcome> {
        AgentAccountsService::refresh_now(self, agent, id, options).await
    }
    async fn mark_needs_reauth(&self, id: &str, value: bool) -> Result<()> {
        AgentAccountsService::mark_needs_reauth(self, id, value).await
    }
    fn on_changed(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        Some(self.events.on(move |_| listener()))
    }
}

/// A Codex account as selection sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexAccountView {
    pub id: String,
    pub label: String,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub needs_reauth: bool,
}

/// The Codex accounts in Settings order, with the freshest plan known (`plans`: id → the token's).
pub fn codex_account_views(accounts: &[AgentAccount], plans: &IndexMap<String, Option<String>>) -> Vec<CodexAccountView> {
    accounts
        .iter()
        .filter(|account| account.agent == AgentAccountAgent::Codex)
        .map(|account| CodexAccountView {
            id: account.id.clone(),
            label: account.label.clone(),
            email: account.email.clone(),
            plan: plans.get(&account.id).cloned().flatten().or_else(|| account.plan.clone()),
            needs_reauth: account.needs_reauth,
        })
        .collect()
}

/// Why an account cannot make images now, or `None` when it can.
pub fn account_block(account: &CodexAccountView) -> Option<GptImageAccountBlock> {
    if account.needs_reauth {
        return Some(GptImageAccountBlock::NeedsReauth);
    }
    (account.plan.as_deref() == Some("free")).then_some(GptImageAccountBlock::FreePlan)
}

/// The account as the plugin's pane lists it.
pub fn account_info(account: &CodexAccountView) -> GptImageAccountInfo {
    GptImageAccountInfo {
        id: account.id.clone(),
        label: account.label.clone(),
        email: account.email.clone(),
        plan: account.plan.clone(),
        blocked: account_block(account),
    }
}

/// [`candidate_accounts`]' answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateAccounts {
    /// Never empty.
    pub candidates: Vec<CodexAccountView>,
    /// The setting pinned the one candidate.
    pub pinned: bool,
}

/// The accounts one call may use, in order, and whether the setting pinned one. Fails with the §11 refusal (a `GptImageError`) when none can: a pinned
/// account that is gone, needs signing in or is on Free; no eligible account for `auto`.
pub fn candidate_accounts(accounts: &[CodexAccountView], setting: &str) -> Result<CandidateAccounts> {
    let free_plan = || GptImageError::new(GptImageErrorCode::GptImageFreePlan, FREE_PLAN_MESSAGE);
    if setting != "auto" {
        let Some(pinned) = accounts.iter().find(|account| account.id == setting) else {
            let message = "The ChatGPT account chosen for GPT Image no longer exists. Pick another in Settings → Plugins → GPT Image.";
            return Err(GptImageError::new(GptImageErrorCode::GptImageNoAccount, message).into());
        };
        return match account_block(pinned) {
            Some(GptImageAccountBlock::NeedsReauth) => Err(sign_in(pinned)),
            Some(GptImageAccountBlock::FreePlan) => Err(free_plan().into()),
            None => Ok(CandidateAccounts { candidates: vec![pinned.clone()], pinned: true }),
        };
    }
    let eligible: Vec<_> = accounts.iter().filter(|account| account_block(account).is_none()).cloned().collect();
    if eligible.is_empty() {
        if !accounts.is_empty() && accounts.iter().all(|account| account_block(account) == Some(GptImageAccountBlock::FreePlan)) {
            return Err(free_plan().into());
        }
        return Err(GptImageError::new(GptImageErrorCode::GptImageNoAccount, NO_ACCOUNT_MESSAGE).into());
    }
    Ok(CandidateAccounts { candidates: eligible, pinned: false })
}

/// The first account `auto` (or the pinned id) would use now, or `None`.
pub fn active_account_id(accounts: &[CodexAccountView], setting: &str) -> Option<String> {
    candidate_accounts(accounts, setting).ok()?.candidates.into_iter().next().map(|account| account.id)
}

/// A token with less than this left is renewed before use.
pub const TOKEN_REFRESH_MARGIN_MS: i64 = REFRESH_MARGIN_MS;

/// A token whose renewal failed for a passing reason is still used while it has this much left.
const STALE_TOKEN_FLOOR_MS: i64 = 2 * 60_000;

fn sign_in(account: &CodexAccountView) -> Error {
    GptImageError::new(GptImageErrorCode::GptImageNeedsSignIn, needs_sign_in_message(&account.label)).into()
}

/// The account's login is gone: flags it (`needs_reauth`) and answers the refusal.
pub(super) async fn needs_sign_in(port: &dyn GptImageAccountsPort, account: &CodexAccountView) -> Error {
    _ = port.mark_needs_reauth(&account.id, true).await;
    sign_in(account)
}

/// [`credentials_for`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CredentialsForOptions {
    /// The endpoint refused the token: renew it whatever it has left.
    pub force: bool,
}

/// [`credentials_for`]'s answer.
#[derive(Clone, PartialEq, Eq)]
pub struct CallCredentials {
    pub credentials: UpstreamCredentials,
    pub plan: Option<String>,
    /// The token was renewed now, so a 401 with it means the login itself is gone.
    pub refreshed: bool,
}

/// Credentials for one call: the current login, renewed through `refresh_now` when it expires within [`TOKEN_REFRESH_MARGIN_MS`] or when `force`.
pub async fn credentials_for(port: &dyn GptImageAccountsPort, account: &CodexAccountView, now: i64, options: CredentialsForOptions) -> Result<CallCredentials> {
    let Some(mut login) = port.codex_login(&account.id).await? else {
        return Err(needs_sign_in(port, account).await);
    };
    let mut refreshed = false;
    // A token's claim may name any time at all: the subtraction must not overflow.
    let expiring = login.expires_at.is_some_and(|at| at.saturating_sub(now) < TOKEN_REFRESH_MARGIN_MS);
    if options.force || expiring {
        let outcome = port.refresh_now(ManagedAgent::Codex, &account.id, RefreshNowOptions { allow_held: true }).await?;
        if outcome == AccountRefreshOutcome::Refreshed {
            login = match port.codex_login(&account.id).await? {
                Some(login) => login,
                None => return Err(needs_sign_in(port, account).await),
            };
            refreshed = true;
        } else if outcome == AccountRefreshOutcome::InvalidGrant {
            // The sign-in service refused the refresh token: the login itself is gone (refresh_now flagged it already).
            return Err(needs_sign_in(port, account).await);
        } else {
            // No renewal now, but nothing says the login is gone: `Failed` (the sign-in service could not be reached), `Held` (a live Codex chat holds the
            // account and renews it; an `allow_held` caller can get it from a refresh another caller started) or `Unavailable` (no refresh token to read
            // just now). The current token while it still works, as the box broker does; else a passing refusal, never a flag that signs the account out
            // everywhere.
            let usable = !options.force && login.expires_at.is_none_or(|at| at.saturating_sub(now) > STALE_TOKEN_FLOOR_MS);
            if !usable {
                let held = outcome == AccountRefreshOutcome::Held;
                let why = if held { "is being renewed by a running Codex chat" } else { "could not be renewed just now" };
                let message = format!("The ChatGPT login of {} {why}. Try again shortly.", account.label);
                return Err(GptImageError::new(GptImageErrorCode::GptImageUnavailable, message).into());
            }
        }
    }
    Ok(CallCredentials {
        credentials: UpstreamCredentials { access_token: login.access_token, chatgpt_account_id: login.chatgpt_account_id },
        plan: login.plan,
        refreshed,
    })
}
