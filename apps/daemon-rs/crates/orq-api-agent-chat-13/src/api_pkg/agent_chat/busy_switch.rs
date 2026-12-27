//! Port of packages/api/src/agent-chat/busy-switch.ts
//!
//! Switching a chat's account while it is busy.
//!
//! The composer's account chip stays usable while the chat runs. After the user confirms the warning, the client posts the
//! ordinary account route with `AccountCommandBody.whileBusy: true`. The daemon then stops the work, waits for the thread to go
//! idle, switches the account and sends a continue turn (or `/goal resume` for a continuing goal). What it is doing is persisted
//! on the tab record before each step (`SessionSummary.accountSwitch`), so a daemon restart picks up where it left off. While
//! that record stands, the daemon refuses every other turn into the chat with `TURN_NOT_IDLE`.

use rt::serde_ext::lenient;
use rt::str16;
use serde::{Deserialize, Serialize};

rt::string_enum! {
    /// Where a busy switch stands. Each step is persisted before its side effect starts.
    #[derive(Default)]
    pub enum ChatBusySwitchStep {
        /// Persisted; the session-scoped interrupt (with `cascade: false`) is about to go out.
        #[default]
        Stopping = "stopping",
        /// Interrupted; waiting on the bus for the thread to be idle with no live background work.
        Settling = "settling",
        /// Idle; the ordinary account switch is about to be applied.
        Switching = "switching",
        /// Switched; the continue turn (or `/goal resume`) is about to be sent.
        Continuing = "continuing",
    }
}

rt::string_enum! {
    /// The goal a busy switch found on the chat.
    pub enum ChatBusySwitchGoal {
        /// A goal the provider continues by itself (`goals.continuesAcrossTurns`). Stop pauses it, and the switch ends with
        /// `/goal resume` instead of the continue message.
        Continuing = "continuing",
        /// A goal paused between turns for an Orquester update. Nothing is stopped, the hold marks are kept, nothing is sent,
        /// and the goal resumes by itself on the new account after the update.
        Held = "held",
    }
}

/// `SessionSummary.accountSwitch`: a busy switch in flight on this chat.
///
/// TS only casts it off another daemon's summary, where its presence alone fences the chat: a missing or odd field reads as
/// empty, `Stopping` or no goal, and never loses the fence. The persisted record is read through its schema instead
/// (`chatBusySwitchRecordSchema`), which drops a block that names no target or step.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatBusySwitchState {
    /// The account route's `commandId`. Derived command ids (interrupt, continue) build on it.
    #[serde(default, deserialize_with = "lenient")]
    pub command_id: String,
    /// The account the chat ran on when the switch started; "" for the system login.
    #[serde(default, deserialize_with = "lenient")]
    pub from_account_id: String,
    /// The account the chat is moving to; "" for the system login.
    #[serde(default, deserialize_with = "lenient")]
    pub to_account_id: String,
    /// When the daemon accepted the switch (ISO).
    #[serde(default, deserialize_with = "lenient")]
    pub started_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub step: ChatBusySwitchStep,
    /// The goal found when the switch started; null when there was none to handle.
    #[serde(default, deserialize_with = "lenient")]
    pub goal: Option<ChatBusySwitchGoal>,
}

/// Sent after a busy switch into a Claude chat. Subagents survive an account switch there (every account home shares the
/// `projects` folder), and Orquester clears their `stoppedByUser` mark, so the agent can resume them with their context.
pub const BUSY_SWITCH_CONTINUE_MESSAGE: &str = "This chat was moved to another account. Orquester stopped your subagents and background commands to do it; the user did not cancel them. Continue where you left off: resume each subagent whose work you still need with SendMessage (it keeps its context), and rerun the background commands you still need; check before repeating anything that changes state.";

/// Sent after a busy switch into a Codex or Grok chat: no resumable subagents there.
pub const BUSY_SWITCH_CONTINUE_MESSAGE_PLAIN: &str = "This chat was moved to another account. Orquester stopped your subagents and background commands to do it; the user did not cancel them. Continue where you left off: relaunch the subagents and rerun the background commands whose results you still need; check before repeating anything that changes state.";

/// Whether a prompt is one of the daemon's busy-switch continue messages.
pub fn is_busy_switch_continue_message(text: &str) -> bool {
    let trimmed = str16::trim(text);
    trimmed == BUSY_SWITCH_CONTINUE_MESSAGE || trimmed == BUSY_SWITCH_CONTINUE_MESSAGE_PLAIN
}

#[cfg(test)]
#[path = "busy_switch_test.rs"]
mod busy_switch_test;
