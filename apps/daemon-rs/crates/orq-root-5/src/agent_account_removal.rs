//! Port of apps/daemon/src/agent-account-removal.ts
use orq_api_5::api_pkg::{AgentAccountAgent, AgentAccountsResponse, RegistryKind, SYSTEM_ACCOUNT_ID, SessionActivityState, SessionStatus, SessionSummary};
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// What [`AccountReleaseDeps::switch_account`] is called with, beside the session's id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountSwitchInput {
    pub command_id: String,
    pub account_id: String,
}

/// Removing a managed account frees it first: every chat tab still pinned to it that is not working moves to another account of the
/// same agent, so only a working session or an open terminal tab keeps an account from being removed.
#[derive(Clone)]
pub struct AccountReleaseDeps {
    pub sessions: Vec<SessionSummary>,
    pub accounts: AgentAccountsResponse,
    /// The composer's account switch (`AgentChatService::switch_account`), applied on the chat's next message. First the session's id.
    pub switch_account: Rc<dyn Fn(String, AccountSwitchInput) -> LocalBoxFuture<'static, Result<()>>>,
    pub new_command_id: Rc<dyn Fn() -> String>,
}

/// Frees `account_id`: refuses while a session on it works or a terminal tab on it is open, else moves its idle chats one after
/// another. `Err` is the sentence for the user.
pub async fn release_account_for_removal(account_id: &str, deps: &AccountReleaseDeps) -> std::result::Result<(), String> {
    let using: Vec<&SessionSummary> = deps.sessions.iter().filter(|session| session.account_id.as_deref() == Some(account_id)).collect();
    let busy: Vec<&&SessionSummary> = using.iter().filter(|session| is_busy(session)).collect();
    if !busy.is_empty() {
        let titles = busy.iter().map(|session| format!("\"{}\"", session.title)).collect::<Vec<_>>().join(", ");
        let (what, them) = if busy.len() == 1 { ("a session that is", "it") } else { ("sessions that are", "them") };
        let error =
            format!("This account is in use by {what} still working: {titles}. Wait for {them} to finish or stop {them}, then remove the account.");
        return Err(error);
    }
    let (chats, others): (Vec<&SessionSummary>, Vec<_>) = using.into_iter().partition(|session| session.kind == RegistryKind::AgentChat);
    // Nothing can move a terminal tab off its account, so it refuses before any chat moves.
    let open_tabs: Vec<_> = others.into_iter().filter(|session| session.status == SessionStatus::Running).collect();
    if !open_tabs.is_empty() {
        return Err(account_still_in_use_error(open_tabs));
    }

    let moved_to = replacement_for(account_id, &deps.accounts);
    for session in chats {
        let input = AccountSwitchInput { command_id: (deps.new_command_id)(), account_id: moved_to.clone() };
        if let Err(error) = (deps.switch_account)(session.id.clone(), input).await {
            let (title, reason) = (&session.title, error.message());
            return Err(format!("Could not move \"{title}\" to another account ({reason}). Try removing the account again."));
        }
    }
    Ok(())
}

/// The refusal that names the tabs to close; `using` may be empty when the holder is not listed.
pub fn account_still_in_use_error<'a>(using: impl IntoIterator<Item = &'a SessionSummary>) -> String {
    let titles: Vec<String> = using.into_iter().map(|session| format!("\"{}\"", session.title)).collect();
    let used_by = if titles.is_empty() { "an open tab".to_owned() } else { titles.join(", ") };
    let which = if titles.len() == 1 { "that tab" } else { "those tabs" };
    format!("This account is still in use by {used_by}. Close {which} first, then remove it.")
}

/// The refusal while a terminal that lost its tab record runs under the account, or may.
pub const ACCOUNT_IN_UNCLAIMED_PANE_ERROR: &str = "A terminal that lost its tab when the server's session list could not be read is still running and may use this account. End that terminal's command first, then remove the account.";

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
