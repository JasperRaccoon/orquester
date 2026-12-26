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
use super::upstream::UpstreamCredentials;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentAccount, GptImageAccountBlock, GptImageAccountInfo};
use orq_root_4::agent_account_refresh::REFRESH_MARGIN_MS;
use orq_root_4::agent_accounts::{AccountRefreshOutcome, AgentAccountsService, ManagedAgent, RefreshNowOptions};
use rt::Result;
use rt::events::Subscription;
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
    todo!()
}

/// Why an account cannot make images now, or `None` when it can.
pub fn account_block(account: &CodexAccountView) -> Option<GptImageAccountBlock> {
    todo!()
}

/// The account as the plugin's pane lists it.
pub fn account_info(account: &CodexAccountView) -> GptImageAccountInfo {
    todo!()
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
    todo!()
}

/// The first account `auto` (or the pinned id) would use now, or `None`.
pub fn active_account_id(accounts: &[CodexAccountView], setting: &str) -> Option<String> {
    todo!()
}

/// A token with less than this left is renewed before use.
pub const TOKEN_REFRESH_MARGIN_MS: i64 = REFRESH_MARGIN_MS;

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
    todo!()
}
