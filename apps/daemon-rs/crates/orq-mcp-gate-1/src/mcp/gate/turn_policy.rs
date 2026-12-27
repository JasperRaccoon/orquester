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
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CausedBy, MAX_EXCHANGE_HOPS, RUNTIME_MODES, RuntimeMode, Turn, exceeds_exchange_limit, next_caused_by, parse_caused_by,
};
use orq_mcp_1::mcp::errors::ToolError;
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

/// A permission mode's breadth: approval-required < auto-accept-edits < auto < full-access.
fn breadth(mode: &str) -> Option<usize> {
    RUNTIME_MODES.iter().position(|known| known.as_str() == mode)
}

/// Whether `target` is broader than `caller`. An unknown mode fails closed by side: a caller's is the narrowest (`None`, below
/// every known one), a target's the broadest.
fn is_broader(target: &str, caller: &str) -> bool {
    Some(breadth(target).unwrap_or(RUNTIME_MODES.len())) > breadth(caller)
}

/// (a) Refuse a target thread whose permission mode is broader than the caller's (`PERMISSION_DENIED`). A `target_runtime_mode`
/// that is no [`RuntimeMode`] is the broadest.
pub fn assert_target_mode_not_broader(caller: &TurnPolicyCaller, target_thread_id: &str, target_runtime_mode: &str) -> Result<()> {
    if is_broader(target_runtime_mode, &caller.runtime_mode) {
        let message = format!(
            "Thread \"{target_thread_id}\" runs in {target_runtime_mode} mode, broader than this thread's {}; only the user can give it work.",
            caller.runtime_mode
        );
        return Err(ToolError::new("PERMISSION_DENIED", message).into());
    }
    Ok(())
}

/// The permission modes no broader than a caller's `mode`, narrowest first (none for an unknown mode: fail closed).
pub fn runtime_modes_up_to(mode: &str) -> Vec<RuntimeMode> {
    RUNTIME_MODES.iter().copied().filter(|known| !is_broader(known.as_str(), mode)).collect()
}

/// (a) for a thread the caller opens: the caller's own permission mode, or the narrower one it names (`requested`); a broader one is
/// refused (`PERMISSION_DENIED`). A caller whose own mode is unknown opens nothing broader than the narrowest mode.
pub fn opened_thread_runtime_mode(caller: &TurnPolicyCaller, requested: Option<RuntimeMode>) -> Result<RuntimeMode> {
    let Some(requested) = requested else {
        return Ok(RuntimeMode::from_name(&caller.runtime_mode).unwrap_or(RuntimeMode::ApprovalRequired));
    };
    if is_broader(requested.as_str(), &caller.runtime_mode) {
        let allowed = runtime_modes_up_to(&caller.runtime_mode).into_iter().map(RuntimeMode::as_str).collect::<Vec<_>>().join(", ");
        let allowed = if allowed.is_empty() { "no mode (yours is unknown)" } else { &allowed };
        let message = format!(
            "runtimeMode {requested} is broader than this thread's {}; a thread you open may run in {allowed}.",
            caller.runtime_mode
        );
        return Err(ToolError::new("PERMISSION_DENIED", message).into());
    }
    Ok(requested)
}

// --- The exchange (§8.4) ---

/// `ScopeClaim::causes_turn_in` entry for a session the call itself creates (`create_session`, `fork_session` with a prompt): the
/// exchange applies to it, the never-broader check does not: the tool opens it no broader than the caller
/// ([`opened_thread_runtime_mode`]).
pub const NEW_SESSION: &str = "(new)";

/// The current exchange of a running turn read from the public thread head.
pub fn exchange_of_turn(turn: Option<&Turn>) -> Option<CallerExchange> {
    // Parsed again: the head is the host's answer, and only a bounded `caused_by` counts.
    let caused_by = parse_caused_by(&serde_json::to_value(turn?.caused_by.as_ref()?).ok()?)?;
    Some(CallerExchange { id: caused_by.exchange_id, hop: caused_by.hop })
}

/// The `caused_by` of a turn a chat caller causes now: its exchange at hop + 1, or a new exchange (`new_exchange_id`) at hop 1 when
/// its running turn is user-authored (`exchange` is `None`). The hop counts every caused turn whatever the reply mode.
pub fn caused_by_for(caller_thread_id: &str, exchange: Option<&CallerExchange>, new_exchange_id: &str) -> CausedBy {
    let running =
        exchange.map(|exchange| CausedBy { thread_id: caller_thread_id.to_owned(), exchange_id: exchange.id.clone(), hop: exchange.hop, origin: rt::Origin::new() });
    next_caused_by(caller_thread_id, running.as_ref(), new_exchange_id)
}

/// Refuse a caused turn past the cap (`EXCHANGE_LIMIT`): only the user's next message starts a fresh exchange.
pub fn assert_exchange_room(caused_by: &CausedBy) -> Result<()> {
    if exceeds_exchange_limit(caused_by.hop) {
        let message = format!(
            "This exchange between agent chats reached its limit of {MAX_EXCHANGE_HOPS} agent-caused turns. Summarise for your user instead; their next message starts a fresh exchange."
        );
        return Err(ToolError::new("EXCHANGE_LIMIT", message).into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "turn_policy_test.rs"]
mod turn_policy_test;
