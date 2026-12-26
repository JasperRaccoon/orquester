//! Port of apps/daemon/src/mcp/gate/turn-policy.ts
//!
//! The turn policy (unified MCP design 2026-10-15 §5.3, §8.4): the one rule every catalog tool that causes a turn follows, applied
//! generically by the executor (`mcp/executor.rs`) to every session a call names in `ScopeClaim::causes_turn_in`, cross-project
//! included, checked at call time. Every Orquester tool is pre-approved at the provider, so without it a supervised or planning
//! agent could get unsupervised or editing work done by asking another chat for it.
//!
//! - **Never broader.** A turn may not be caused in a chat whose permission mode is broader than the caller's
//!   ([`assert_target_mode_not_broader`]); a chat the tool opens runs in the caller's own mode, or a narrower one it names
//!   ([`opened_thread_runtime_mode`]). A narrower chat answers a broader one only through the reply the broader chat asked for
//!   (`reply: "wait" | "notify"`), which is no new send.
//! - **Plan carries on.** A planning caller's caused turn plans too (the executor's `turn`).
//! - **Provenance.** The caused turn's text carries the v2 header (`build_thread_message`).
//! - **The exchange.** Every agent-caused turn carries `caused_by {thread_id, exchange_id, hop}` ([`caused_by_for`]), refused past
//!   `MAX_EXCHANGE_HOPS` (`EXCHANGE_LIMIT`, [`assert_exchange_room`]).
//!
//! A caller's and a target's mode are text here (`RuntimeMode::as_str()`), because one this build does not know fails closed by
//! side: as the CALLER's (what it may reach) it is the narrowest, as a TARGET's (what it would be given) the broadest.
use orq_api_agent_chat_13::api_pkg::agent_chat::{CausedBy, RuntimeMode, Turn};
use orq_mcp_catalog_1::mcp::catalog::contract::{CallerExchange, ThreadCaller};
use rt::Result;

/// What the policy knows about the calling thread. A [`ThreadCaller`] converts into it (`&caller.into()`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnPolicyCaller {
    pub thread_id: String,
    /// Its tab title: the provenance names it.
    pub title: String,
    /// Its permission mode as spelled; one that is no [`RuntimeMode`] is the narrowest.
    pub runtime_mode: String,
    /// Its running turn is in plan mode.
    pub planning: bool,
}

impl From<&ThreadCaller> for TurnPolicyCaller {
    fn from(caller: &ThreadCaller) -> Self {
        Self {
            thread_id: caller.thread_id.clone(),
            title: caller.title.clone(),
            runtime_mode: caller.runtime_mode.as_str().to_owned(),
            planning: caller.planning,
        }
    }
}

/// (a) Refuse a target thread whose permission mode is broader than the caller's (`PERMISSION_DENIED`). A `target_runtime_mode`
/// that is no [`RuntimeMode`] is the broadest.
pub fn assert_target_mode_not_broader(caller: &TurnPolicyCaller, target_thread_id: &str, target_runtime_mode: &str) -> Result<()> {
    let _ = (caller, target_thread_id, target_runtime_mode);
    todo!()
}

/// The permission modes no broader than a caller's `mode`, narrowest first (none for an unknown mode: fail closed).
pub fn runtime_modes_up_to(mode: &str) -> Vec<RuntimeMode> {
    let _ = mode;
    todo!()
}

/// (a) for a thread the caller opens: the caller's own permission mode, or the narrower one it names (`requested`); a broader one is
/// refused (`PERMISSION_DENIED`). A caller whose own mode is unknown opens nothing broader than the narrowest mode.
pub fn opened_thread_runtime_mode(caller: &TurnPolicyCaller, requested: Option<RuntimeMode>) -> Result<RuntimeMode> {
    let _ = (caller, requested);
    todo!()
}

// --- The exchange (§8.4) ---

/// `ScopeClaim::causes_turn_in` entry for a session the call itself creates (`create_session`, `fork_session` with a prompt): the
/// exchange applies to it, the never-broader check does not: the tool opens it no broader than the caller
/// ([`opened_thread_runtime_mode`]).
pub const NEW_SESSION: &str = "(new)";

/// The current exchange of a running turn read from the public thread head.
pub fn exchange_of_turn(turn: Option<&Turn>) -> Option<CallerExchange> {
    let _ = turn;
    todo!()
}

/// The `caused_by` of a turn a chat caller causes now: its exchange at hop + 1, or a new exchange (`new_exchange_id`) at hop 1 when
/// its running turn is user-authored (`exchange` is `None`). The hop counts every caused turn whatever the reply mode.
pub fn caused_by_for(caller_thread_id: &str, exchange: Option<&CallerExchange>, new_exchange_id: &str) -> CausedBy {
    let _ = (caller_thread_id, exchange, new_exchange_id);
    todo!()
}

/// Refuse a caused turn past the cap (`EXCHANGE_LIMIT`): only the user's next message starts a fresh exchange.
pub fn assert_exchange_room(caused_by: &CausedBy) -> Result<()> {
    let _ = caused_by;
    todo!()
}
