//! Port of apps/daemon/src/agent-account-removal.ts
use orq_api_5::api_pkg::{AgentAccountsResponse, SessionSummary};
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
    todo!()
}
