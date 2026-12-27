//! Port of apps/daemon/src/agent-account-removal.ts
use orq_api_5::api_pkg::{AgentAccountAgent, AgentAccountsResponse, RegistryKind, SYSTEM_ACCOUNT_ID, SessionActivityState, SessionSummary};
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// What [`AccountReleaseDeps::switch_account`] is called with, beside the session's id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountSwitchInput {
    pub command_id: String,
    pub account_id: String,
}

/// Removing a managed account frees it first: every chat tab still pinned to it that is not working moves to another account of the
/// same agent, so only a working session keeps an account from being removed.
#[derive(Clone)]
pub struct AccountReleaseDeps {
    pub sessions: Vec<SessionSummary>,
    pub accounts: AgentAccountsResponse,
    /// The composer's account switch (`AgentChatService::switch_account`), applied on the chat's next message. First the session's id.
    pub switch_account: Rc<dyn Fn(String, AccountSwitchInput) -> LocalBoxFuture<'static, Result<()>>>,
    pub new_command_id: Rc<dyn Fn() -> String>,
}

/// What came of [`release_account_for_removal`]. TS: `{ ok, … }`.
#[derive(Clone, Debug, PartialEq)]
pub enum AccountReleaseOutcome {
    /// `ok: true`. `moved_to`: `None` when no chat had to move.
    Released { moved_to: Option<String>, moved: Vec<SessionSummary> },
    /// `ok: false`: the sentence for the user.
    Refused { error: String },
}
impl AccountReleaseOutcome {
    /// TS `outcome.ok`.
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Released { .. })
    }
}

/// Frees `account_id`: refuses while a session on it works, else moves its idle chats one after another.
pub async fn release_account_for_removal(account_id: &str, deps: &AccountReleaseDeps) -> AccountReleaseOutcome {
    let using: Vec<&SessionSummary> = deps.sessions.iter().filter(|session| session.account_id.as_deref() == Some(account_id)).collect();
    let busy: Vec<&&SessionSummary> = using.iter().filter(|session| is_busy(session)).collect();
    if !busy.is_empty() {
        let titles = busy.iter().map(|session| format!("\"{}\"", session.title)).collect::<Vec<_>>().join(", ");
        let (what, them) = if busy.len() == 1 { ("a session that is", "it") } else { ("sessions that are", "them") };
        let error =
            format!("This account is in use by {what} still working: {titles}. Wait for {them} to finish or stop {them}, then remove the account.");
        return AccountReleaseOutcome::Refused { error };
    }
    let idle_chats: Vec<&SessionSummary> = using.into_iter().filter(|session| session.kind == RegistryKind::AgentChat).collect();
    if idle_chats.is_empty() {
        return AccountReleaseOutcome::Released { moved_to: None, moved: vec![] };
    }

    let moved_to = replacement_for(account_id, &deps.accounts);
    let mut moved = Vec::new();
    for session in idle_chats {
        let input = AccountSwitchInput { command_id: (deps.new_command_id)(), account_id: moved_to.clone() };
        if let Err(error) = (deps.switch_account)(session.id.clone(), input).await {
            let (title, reason) = (&session.title, error.message());
            let error = format!("Could not move \"{title}\" to another account ({reason}). Try removing the account again.");
            return AccountReleaseOutcome::Refused { error };
        }
        moved.push(session.clone());
    }
    AccountReleaseOutcome::Released { moved_to: Some(moved_to), moved }
}

/// Working means what the sidebar's status light shows as working: the daemon's activity state, nothing else.
fn is_busy(session: &SessionSummary) -> bool {
    session.activity.as_ref().is_some_and(|activity| activity.state == SessionActivityState::Working)
}

/// The account the removed one's chats move to: the agent's default, then any other signed-in account of the same agent, then any other
/// one, and the server's own login when it was the last.
fn replacement_for(account_id: &str, accounts: &AgentAccountsResponse) -> String {
    let Some(removed) = accounts.accounts.iter().find(|account| account.id == account_id) else { return SYSTEM_ACCOUNT_ID.into() };
    let others: Vec<_> = accounts.accounts.iter().filter(|account| account.agent == removed.agent && account.id != account_id).collect();
    let default_id = match removed.agent {
        AgentAccountAgent::Claude => &accounts.defaults.claude,
        AgentAccountAgent::Codex => &accounts.defaults.codex,
        AgentAccountAgent::Grok => &accounts.defaults.grok,
    };
    let is_default = |id: &str| default_id.as_deref() == Some(id);
    others
        .iter()
        .find(|account| is_default(&account.id) && !account.needs_reauth)
        .or_else(|| others.iter().find(|account| !account.needs_reauth))
        .or_else(|| others.iter().find(|account| is_default(&account.id)))
        .or_else(|| others.first())
        .map_or_else(|| SYSTEM_ACCOUNT_ID.into(), |account| account.id.clone())
}

#[cfg(test)]
#[path = "agent_account_removal_test.rs"]
mod agent_account_removal_test;
