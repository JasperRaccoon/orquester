//! Port of packages/api/src/agent-chat/usage-limit.ts
//!
//! Usage-limit recovery for interactive chats: the wire and the one reader.
//!
//! A chat whose account ran out of quota stops: a failed turn (Codex, Grok, OpenCode, a Claude result) or a turn the Claude SDK
//! parks on a rejected window. Every adapter stamps `reason: "usage_limit"` (and, when the provider says, `resetsAt`) on the
//! error or warning it raises then (`failure_reason`). The host projects the thread's CURRENT limit, if any, onto its
//! `GET …/summary` ([`usage_limit_notice_of`]); the daemon turns it into the chat's recovery state ([`ChatUsageLimitState`],
//! persisted on the tab record), schedules the automatic resume at the reset, optionally switches the chat to another account of
//! the same family, and publishes both on `SessionSummary` (`usageLimit`, `limitFailover`) so every surface marks the chat
//! without a thread stream.

use orq_api_agent_chat_4::api_pkg::agent_chat::compaction::is_agent_owned_activity;
use orq_api_agent_chat_4::api_pkg::agent_chat::failure_reason::{AccountFailureReason, failure_reason_of_activity, overload_of_activity};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadItem, ThreadMessageRole, Turn, TurnState};
use rt::{date, str16};
use rt::serde_ext::lenient;
use serde::{Deserialize, Serialize};

/// What the daemon sends into a chat when its limit has reset, automatically or on "Resume now": a limit stops the agent's
/// subagents and background commands with its turn, and an agent that is only told to continue rarely starts them again.
pub const USAGE_LIMIT_CONTINUE_MESSAGE: &str = "Continue where you left off. If subagents or background commands you started stopped at the usage limit, relaunch the ones whose results you still need with the same instructions; check before repeating anything that changes state.";

/// The continue message older builds sent (T3 Code's wording); their logs still hold it.
pub const LEGACY_USAGE_LIMIT_CONTINUE_MESSAGE: &str = "Continue where you left off.";

/// Whether a prompt is the daemon's usage-limit continue message, this build's or an older one's.
pub fn is_usage_limit_continue_message(text: &str) -> bool {
    let trimmed = str16::trim(text);
    trimmed == USAGE_LIMIT_CONTINUE_MESSAGE || trimmed == LEGACY_USAGE_LIMIT_CONTINUE_MESSAGE
}

/// How long after the provider's reset the automatic resume goes out: a reset stamp is the provider's own clock, and a message
/// sent on the second may still meet the old window.
pub const USAGE_LIMIT_RESUME_MARGIN_MS: i64 = 45_000;

/// How long after a chat stopped on a provider's capacity error ([`UsageLimitKind::Overloaded`]) the daemon retries it the
/// first time; each retry that meets the error again waits twice as long, up to [`OVERLOAD_RETRY_MAX_MS`].
pub const OVERLOAD_RETRY_BASE_MS: i64 = 30_000;
/// The longest wait between two such retries.
pub const OVERLOAD_RETRY_MAX_MS: i64 = 5 * 60_000;

rt::string_enum! {
    /// What stopped the chat: absent, the account's usage limit; `Overloaded`, the provider had no capacity for the model
    /// (Codex "Selected model is at capacity"), retried shortly, with no account cooldown and no account switch.
    pub enum UsageLimitKind { Overloaded = "overloaded" }
}

/// How many of a thread's newest rows [`usage_limit_notice_of`] looks through.
const NOTICE_SCAN_ROWS: usize = 500;

/// The thread's current usage limit, as the host reports it on `GET …/summary` (`AgentHostThreadSummary.usageLimit`). `null`
/// there: the thread is not limited now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadUsageLimitNotice {
    /// The failure row's id (`ThreadActivityItem::id`).
    #[serde(default, deserialize_with = "lenient")]
    pub activity_id: String,
    /// The turn the limit hit; `None` when it hit before the provider named the turn, or between turns.
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    /// ISO time the provider says the limit resets, when it said.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// The row's own message.
    #[serde(default, deserialize_with = "lenient")]
    pub message: String,
    /// When the row was written (ISO).
    #[serde(default, deserialize_with = "lenient")]
    pub at: String,
    /// The turn is still open: the Claude SDK parks a turn on a rejected window instead of failing it.
    #[serde(default, deserialize_with = "lenient")]
    pub parked: bool,
    /// Absent: a usage limit.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub kind: Option<UsageLimitKind>,
}

/// The thread's current usage limit, read off its newest rows, or `None`.
///
/// Newest first, the scan stops at the first user message (the user, or a resume, spoke after any limit). The newest
/// usage-limit failure row found before that is the limit, unless:
/// - the main agent made progress after it (an assistant message or a tool row: a parked turn that went on by itself once the
///   window reset);
/// - a newer turn started after it (a provider-started turn, a goal continuing).
///
/// Every subagent row (a message or an activity carrying `agentId`, on the row or its payload: `is_agent_owned_activity`) is
/// passed over: it is neither the user speaking, nor the main agent's progress, nor the thread's limit. Background subagents
/// keep finishing the tool calls they started before the limit, and none of that means the conversation went on; nor does a
/// subagent's own new message after the reset. What clears the limit is the user's next message, or the main agent's own next
/// row. An auth failure is not a limit. A provider's capacity failure (`reason: "overloaded"`) is reported the same way, with
/// `kind` `Overloaded`.
pub fn usage_limit_notice_of(items: &[ThreadItem], turns: &[Turn]) -> Option<ThreadUsageLimitNotice> {
    let mut progress_after = false;
    for item in items.iter().rev().take(NOTICE_SCAN_ROWS) {
        let activity = match item {
            ThreadItem::Message(message) => {
                if message.agent_id.is_some() {
                    continue;
                }
                match message.role {
                    ThreadMessageRole::User => return None,
                    ThreadMessageRole::Assistant => progress_after = true,
                    _ => {}
                }
                continue;
            }
            ThreadItem::Activity(activity) => activity,
        };
        if is_agent_owned_activity(activity) {
            continue;
        }
        let (message, resets_at, kind) = if let Some(message) = overload_of_activity(activity) {
            (message, None, Some(UsageLimitKind::Overloaded))
        } else if let Some(failure) = failure_reason_of_activity(activity) {
            if failure.reason != AccountFailureReason::UsageLimit {
                continue;
            }
            (failure.message, failure.resets_at, None)
        } else {
            if activity.activity_kind.starts_with("tool.") {
                progress_after = true;
            }
            continue;
        };
        if progress_after {
            return None;
        }
        let latest = turns.last();
        if let Some(latest) = latest.filter(|latest| latest.turn_id != activity.turn_id)
            && let (Some(requested), Some(at)) = (date::parse_ms(&latest.requested_at), date::parse_ms(&activity.created_at))
            && requested > at
        {
            return None;
        }
        let own = if activity.turn_id.is_none() { latest } else { turns.iter().rev().find(|turn| turn.turn_id == activity.turn_id) };
        return Some(ThreadUsageLimitNotice {
            activity_id: activity.id.clone(),
            turn_id: activity.turn_id.clone(),
            resets_at,
            message: str16::slice(&message, 0, 500).into_owned(),
            at: activity.created_at.clone(),
            parked: own.is_some_and(|turn| matches!(turn.state, TurnState::Running | TurnState::Pending)),
            kind,
        });
    }
    None
}

rt::string_enum! {
    /// Where the automatic resume of a limited chat stands.
    /// A spelling this build does not know reads as `Off`, as the tab record's schema reads it.
    #[derive(Default)]
    pub enum ChatAutoResumeStatus {
        /// The daemon sends [`USAGE_LIMIT_CONTINUE_MESSAGE`] at `resume_at`.
        Armed = "armed",
        /// It is sending it (or switching the account) now.
        Resuming = "resuming",
        /// The reset is known but nothing is scheduled (cancelled, or the setting is off).
        #[default]
        Off = "off",
        /// No reset time is known, so nothing can be scheduled.
        Unscheduled = "unscheduled",
    }
}

rt::string_enum! {
    /// [`ChatUsageLimitAction::kind`].
    pub enum ChatUsageLimitActionKind {
        Resume = "resume",
        Switch = "switch",
    }
}

/// The resume or account switch the daemon is carrying out, persisted before its side effects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatUsageLimitAction {
    pub kind: ChatUsageLimitActionKind,
    /// The command id the turn goes out under (the switch's account command adds `:account`).
    #[serde(default, deserialize_with = "lenient")]
    pub command_id: String,
    /// `Switch`: the account the chat moves to.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub started_at: String,
    /// Started by the daemon (a scheduled resume, an automatic failover), not by the user.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub automatic: Option<bool>,
}

/// A limited chat's recovery state (`SessionSummary.usageLimit`). Persisted on the tab record (`sessions.json`), so a daemon
/// restart rebuilds the schedule; null when the chat is not limited.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ChatUsageLimitState {
    /// The failure row the limit was read from ([`ThreadUsageLimitNotice::activity_id`]).
    #[serde(default, deserialize_with = "lenient")]
    pub notice_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: Option<String>,
    /// When the daemon noticed the limit.
    #[serde(default, deserialize_with = "lenient")]
    pub detected_at: String,
    /// When the provider reported it (the row's time).
    #[serde(default, deserialize_with = "lenient")]
    pub limited_at: String,
    /// When the account's limit resets: the provider's stamp, else the usage reading's; `None` when unknown.
    #[serde(default, deserialize_with = "lenient")]
    pub reset_at: Option<String>,
    /// The account the chat ran on when the limit hit; "" for the system login.
    #[serde(default, deserialize_with = "lenient")]
    pub account_id: String,
    /// The turn is parked rather than failed (it is interrupted before the resume).
    #[serde(default, deserialize_with = "lenient")]
    pub parked: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub auto_resume: ChatAutoResumeStatus,
    /// When the automatic resume goes out (`Armed` only).
    #[serde(default, deserialize_with = "lenient")]
    pub resume_at: Option<String>,
    /// The user cancelled the automatic resume; the setting turning on again does not re-arm it. `true` or absent.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub user_cancelled: bool,
    /// The provider's message, for a tooltip.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub action: Option<ChatUsageLimitAction>,
    /// Absent: a usage limit. `Overloaded`: `reset_at` is when the retry is due, not an account reset.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub kind: Option<UsageLimitKind>,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(ChatUsageLimitState: [
    "noticeId", "turnId", "detectedAt", "limitedAt", "resetAt", "accountId", "parked", "autoResume", "resumeAt", "userCancelled", "message",
    "kind", "action",
]);

/// The chat moved to another account after a usage limit (`SessionSummary.limitFailover`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatLimitFailover {
    #[serde(default, deserialize_with = "lenient")]
    pub from_account_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub to_account_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub at: String,
    /// The daemon switched on its own (the opt-in setting), not the user from the banner.
    #[serde(default, deserialize_with = "lenient")]
    pub automatic: bool,
}

rt::string_enum! {
    /// An action of `agent_chat_routes::usage_limit`.
    pub enum UsageLimitAction {
        AutoResume = "auto-resume",
        Resume = "resume",
        Switch = "switch",
        DismissFailover = "dismiss-failover",
    }
}

/// The actions of `agent_chat_routes::usage_limit`.
pub const USAGE_LIMIT_ACTIONS: &[UsageLimitAction] = UsageLimitAction::ALL;

/// `POST …/usage-limit/auto-resume`: arm or cancel the automatic resume.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimitAutoResumeRequest {
    pub armed: bool,
}

/// `POST …/usage-limit/resume`: send the continue message now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimitResumeRequest {
    /// Client-minted; a retry with the same id never sends twice.
    pub command_id: String,
}

/// `POST …/usage-limit/switch`: move the chat to another account of its family and continue. Without `account_id` the daemon
/// picks the best account (the workflows' least-used selection).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimitSwitchRequest {
    pub command_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// Every usage-limit action answers the chat's state after it.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimitActionResponse {
    #[serde(default, deserialize_with = "lenient")]
    pub usage_limit: Option<ChatUsageLimitState>,
    #[serde(default, deserialize_with = "lenient")]
    pub limit_failover: Option<ChatLimitFailover>,
}

#[cfg(test)]
#[path = "usage_limit_test.rs"]
mod usage_limit_test;
