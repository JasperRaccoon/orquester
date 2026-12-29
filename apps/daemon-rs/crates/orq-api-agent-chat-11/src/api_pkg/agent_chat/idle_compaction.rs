//! Port of packages/api/src/agent-chat/idle-compaction.ts
//!
//! Idle Claude compaction (beta, T3 Code's "Compact idle threads"): the one rule.
//!
//! A Claude chat's prompt cache lives 5 minutes (API key) or an hour (subscription) after the request that wrote it. A user who
//! comes back to a large chat after that pays a full uncached read of the whole conversation. Compacting it shortly BEFORE the
//! cache expires costs one cached read now instead. Two halves:
//!
//! - the host reads the chat's [`IdleCompactionCandidate`] off its log ([`idle_compaction_candidate_of`]: the latest settled
//!   turn and the prompt-cache expiry the Claude adapter stamped on the context-window row) and reports it on `GET …/summary`;
//! - the daemon's scheduler (`agent-chat/idle-compaction.ts`) puts it together with the tab's own state
//!   ([`idle_compaction_window`]) and sends a visible `/compact` in the window `[expiresAt - 2 min, expiresAt)`.
//!
//! Both halves are derived from the thread's `events.ndjson`, never from timers' own state, so a daemon restart or an
//! agent-host handover rebuilds the same window; one that already closed is left alone (the cache is gone, so compacting would
//! pay the read it was meant to save).

use super::wire::{AgentChatSessionSummaryFields, IDENTITY_CHANGED_ACTIVITY_KIND, PROFILE_CHANGED_ACTIVITY_KIND};
use orq_api_agent_chat_4::api_pkg::agent_chat::compaction::{is_agent_owned_activity, is_compaction_activity};
use orq_api_agent_chat_4::api_pkg::agent_chat::lineage::{PendingMergeBack, PendingMergeBackState, ThreadLineage, ThreadLineageRelation};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    ThreadActivityItem, ThreadItem, ThreadMessageRole, ThreadMessageSentBy, ThreadSessionStatus, Turn, TurnState,
};
use rt::{date, json, str16};
use rt::serde_ext::lenient;
use serde::{Deserialize, Serialize};
use std::ops::{Deref, DerefMut};

/// Context below which a chat is never compacted while idle: Claude Code's own `idleCompaction` default. Below it a cold
/// re-read is cheap, so compacting mostly loses context for little saving. *T3: `COMPACTION_SUGGESTION_MIN_TOKENS`.*
pub const IDLE_COMPACTION_MIN_TOKENS: i64 = 200_000;

/// How long before the cache expires the compaction starts: enough for the session to resume and send it while the cache is
/// still warm. *T3: `LEAD_MS`.*
pub const IDLE_COMPACTION_LEAD_MS: i64 = 2 * 60_000;

/// `ThreadMessageItem::sent_by` of the `/compact` the daemon sends: the timeline labels it automatic.
pub const IDLE_COMPACTION_SENT_BY: ThreadMessageSentBy = ThreadMessageSentBy::IdleCompaction;

/// The command id prefix of an idle compaction; the rest names the chat and the turn.
pub const IDLE_COMPACTION_COMMAND_PREFIX: &str = "idle-compact";

/// How many of a thread's newest rows [`idle_compaction_candidate_of`] looks through.
const CANDIDATE_SCAN_ROWS: usize = 500;

/// The activity kind of a context reading.
const CONTEXT_WINDOW_ACTIVITY_KIND: &str = "context-window.updated";

/// What the host knows about a chat's prompt cache, on `GET …/summary` (`AgentHostThreadSummary.idleCompaction`): its latest
/// turn settled `completed`, and the newest context reading of the conversation names when the cache it wrote expires.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleCompactionCandidate {
    /// The settled turn the window belongs to: a newer turn replaces it.
    #[serde(default, deserialize_with = "lenient")]
    pub turn_id: String,
    /// The context the cache holds.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_int")]
    pub used_tokens: i64,
    /// ISO: the request that wrote the cache, plus its lifetime.
    #[serde(default, deserialize_with = "lenient")]
    pub prompt_cache_expires_at: String,
    /// The lifetime that request wrote (1h or 5m), when known.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub prompt_cache_ttl_ms: Option<i64>,
}

fn is_user_compact(text: &str) -> bool {
    str16::trim(text).to_lowercase() == "/compact"
}

struct ContextReading {
    used_tokens: i64,
    expires_at: Option<String>,
    ttl_ms: Option<i64>,
}

fn context_reading_of(activity: &ThreadActivityItem) -> Option<ContextReading> {
    let record = activity.payload.as_object()?;
    let number = |key: &str| record.get(key).and_then(json::num).filter(|n| n.is_finite()).map(|n| n as i64);
    Some(ContextReading {
        used_tokens: number("usedTokens")?,
        expires_at: json::get_str(&activity.payload, &["promptCacheExpiresAt"]).map(str::to_owned),
        ttl_ms: number("promptCacheTtlMs"),
    })
}

/// The chat's [`IdleCompactionCandidate`], read off its newest rows, or `None`. `None` unless:
///
/// - its latest turn settled `completed` (a failed, interrupted or running turn is not idle);
/// - its newest user message is not itself `/compact`: never compact a compaction, so one idle spell compacts at most once (a
///   compaction that failed is not retried either);
/// - the newest context reading of the conversation (a `context-window.updated` row of the parent, never a subagent's) names a
///   prompt-cache expiry. A request served whole from the cache wrote no entry and reports none: the expiry is unknown, and the
///   chat is skipped;
/// - nothing newer than that reading moved the cache elsewhere: a compaction marker (the reading describes the context before
///   it), or an account or Agent Profile switch (the next request runs on another home, whose cache is cold).
///
/// A reading with no expiry taken OUTSIDE any turn (`turn_id` `None`) is passed over: it is the context read a (re)started
/// Claude session makes before any request. The cache stays warm across that: Anthropic's prompt cache is server-side, keyed on
/// the request's prefix, and the resumed CLI sends the same transcript, system prompt and tools. (A restart that changes the
/// prefix leaves its own activity row, which voids the candidate above.) Its context size is still the newest one.
///
/// *T3: `IdleCompaction.ts` `idleCompactionWindow`, the record half.*
pub fn idle_compaction_candidate_of(items: &[ThreadItem], turns: &[Turn]) -> Option<IdleCompactionCandidate> {
    let latest = turns.last().filter(|turn| turn.state == TurnState::Completed && turn.completed_at.is_some())?;
    let turn_id = latest.turn_id.as_ref()?;
    // Never a compaction of a compaction: the newest user message decides, wherever the reading is (a compaction's own turn
    // writes a reading after its `/compact`).
    let mut used_tokens = None;
    for item in items.iter().rev().take(CANDIDATE_SCAN_ROWS) {
        match item {
            ThreadItem::Message(message) => {
                if message.agent_id.is_some() || message.role != ThreadMessageRole::User {
                    continue;
                }
                if message.attachments.as_ref().is_none_or(Vec::is_empty) && is_user_compact(&message.text) {
                    return None;
                }
                break;
            }
            ThreadItem::Activity(activity) => {
                if used_tokens.is_none() && activity.activity_kind == CONTEXT_WINDOW_ACTIVITY_KIND && !is_agent_owned_activity(activity) {
                    used_tokens = Some(context_reading_of(activity)?.used_tokens);
                }
            }
        }
    }
    let expiry = prompt_cache_expiry_of(items)?;
    Some(IdleCompactionCandidate {
        turn_id: turn_id.clone(),
        used_tokens: used_tokens?,
        prompt_cache_expires_at: expiry.expires_at,
        prompt_cache_ttl_ms: expiry.ttl_ms,
    })
}

/// What [`prompt_cache_expiry_of`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCacheExpiry {
    #[serde(default, deserialize_with = "lenient")]
    pub expires_at: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<i64>,
}

/// The prompt-cache expiry in force for the conversation, read off its newest rows: the one the newest context reading of the
/// parent names, past readings taken OUTSIDE any turn with no expiry, which made no request (see
/// [`idle_compaction_candidate_of`]). `None` when it is unknown: a reading inside a turn with no expiry (a request that wrote
/// no cache entry), or a compaction marker, an account switch or an Agent Profile switch newer than the stamped reading. The
/// one rule for the daemon's idle compaction and the composer's "When you return" offer, so the two cannot disagree.
pub fn prompt_cache_expiry_of(rows: &[ThreadItem]) -> Option<PromptCacheExpiry> {
    for item in rows.iter().rev().take(CANDIDATE_SCAN_ROWS) {
        let Some(activity) = item.as_activity().filter(|activity| !is_agent_owned_activity(activity)) else {
            continue;
        };
        if is_compaction_activity(activity)
            || activity.activity_kind == IDENTITY_CHANGED_ACTIVITY_KIND
            || activity.activity_kind == PROFILE_CHANGED_ACTIVITY_KIND
        {
            return None;
        }
        if activity.activity_kind != CONTEXT_WINDOW_ACTIVITY_KIND {
            continue;
        }
        let reading = context_reading_of(activity)?;
        if let Some(expires_at) = reading.expires_at {
            return date::parse_ms(&expires_at).is_some().then_some(PromptCacheExpiry { expires_at, ttl_ms: reading.ttl_ms });
        }
        // Outside any turn (a (re)started session's own context read) no request was made, so the expiry the last request
        // named stands. Inside a turn, no expiry means unknown.
        if activity.turn_id.is_some() {
            return None;
        }
    }
    None
}

/// [`IdleCompactionTab::lineage`]: the part of a [`ThreadLineage`] the rule reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleCompactionTabLineage {
    pub relation: ThreadLineageRelation,
}

impl From<&ThreadLineage> for IdleCompactionTabLineage {
    fn from(lineage: &ThreadLineage) -> Self {
        IdleCompactionTabLineage { relation: lineage.relation }
    }
}

/// An entry of [`IdleCompactionTab::pending_merges`]: the part of a [`PendingMergeBack`] the rule reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleCompactionTabMerge {
    #[serde(default, deserialize_with = "lenient")]
    pub parent_session_id: String,
    pub state: PendingMergeBackState,
}

impl From<&PendingMergeBack> for IdleCompactionTabMerge {
    fn from(merge: &PendingMergeBack) -> Self {
        IdleCompactionTabMerge { parent_session_id: merge.parent_session_id.clone(), state: merge.state }
    }
}

/// What the daemon's tab record says about the chat (`SessionSummary`), as the rule reads it. `extends
/// AgentChatSessionSummaryFields`: derefs to it, and is one flat JSON object.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleCompactionTab {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(flatten)]
    pub fields: AgentChatSessionSummaryFields,
    /// `None` for TS's `null` and for absent: the rule reads both the same.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub lineage: Option<IdleCompactionTabLineage>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_list", skip_serializing_if = "Option::is_none")]
    pub pending_merges: Option<Vec<IdleCompactionTabMerge>>,
    /// Set when a workflow run drives the chat: its engine sends the next message, not the user.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub workflow_owned: Option<bool>,
}

impl Deref for IdleCompactionTab {
    type Target = AgentChatSessionSummaryFields;
    fn deref(&self) -> &AgentChatSessionSummaryFields {
        &self.fields
    }
}

impl DerefMut for IdleCompactionTab {
    fn deref_mut(&mut self) -> &mut AgentChatSessionSummaryFields {
        &mut self.fields
    }
}

/// The window an idle compaction goes out in, for the turn it belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleCompactionWindow {
    pub turn_id: String,
    #[serde(with = "rt::serde_ext::int")]
    pub start_ms: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub end_ms: i64,
}

/// When an idle Claude chat should compact, or `None` when it should not. The window ends when the prompt cache of Claude's
/// last request expires; compacting after that pays a full uncached read. `None` when:
///
/// - the host reported no candidate ([`idle_compaction_candidate_of`]);
/// - the chat is a delegated child (T3's subagent threads) or a workflow's;
/// - its latest turn is no longer the candidate's, or not settled `completed`, or its session is starting or running;
/// - anything is pending: an approval, a question (the daemon's own secret and approval cards included), a plan waiting to be
///   implemented, a merge or reply queued for it, live background work (it reports into the next turn; compaction would swallow
///   it), or a goal the provider continues by itself;
/// - the context is under [`IDLE_COMPACTION_MIN_TOKENS`];
/// - the cache has expired already (`now_ms >= end_ms`).
///
/// *T3: `IdleCompaction.ts` `idleCompactionWindow`.*
// Adapted from T3 Code (MIT): apps/server/src/orchestration-v2/IdleCompaction.ts
pub fn idle_compaction_window(
    tab: &IdleCompactionTab,
    candidate: Option<&IdleCompactionCandidate>,
    now_ms: i64,
) -> Option<IdleCompactionWindow> {
    let candidate = candidate?;
    if tab.lineage.is_some_and(|lineage| lineage.relation == ThreadLineageRelation::Delegate) || tab.workflow_owned == Some(true) {
        return None;
    }
    let latest = tab.latest_turn.as_ref()?.as_ref()?;
    if latest.turn_id.as_deref() != Some(candidate.turn_id.as_str()) || latest.state != TurnState::Completed {
        return None;
    }
    if matches!(tab.chat_session_status, Some(ThreadSessionStatus::Starting | ThreadSessionStatus::Running)) {
        return None;
    }
    // A queued merge-back, reply or message belongs to the chat's next turn.
    let queued_for_it = |merge: &IdleCompactionTabMerge| merge.parent_session_id == tab.id && merge.state == PendingMergeBackState::Queued;
    if tab.has_pending_approvals == Some(true)
        || tab.has_pending_user_input == Some(true)
        || tab.has_actionable_proposed_plan == Some(true)
        || tab.pending_merges.iter().flatten().any(queued_for_it)
        || tab.background_liveness.flatten().is_some()
        || tab.goal.iter().flatten().any(|goal| goal.continuing)
    {
        return None;
    }
    if candidate.used_tokens < IDLE_COMPACTION_MIN_TOKENS {
        return None;
    }
    let end_ms = date::parse_ms(&candidate.prompt_cache_expires_at).filter(|end_ms| now_ms < *end_ms)?;
    Some(IdleCompactionWindow { turn_id: candidate.turn_id.clone(), start_ms: end_ms - IDLE_COMPACTION_LEAD_MS, end_ms })
}

#[cfg(test)]
#[path = "idle_compaction_test.rs"]
mod idle_compaction_test;
