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

use super::wire::AgentChatSessionSummaryFields;
use orq_api_agent_chat_4::api_pkg::agent_chat::lineage::{PendingMergeBack, PendingMergeBackState, ThreadLineage, ThreadLineageRelation};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadItem, ThreadMessageSentBy, Turn};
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

/// What the host knows about a chat's prompt cache, on `GET …/summary` (`AgentHostThreadSummary.idleCompaction`): its latest
/// turn settled `completed`, and the newest context reading of the conversation names when the cache it wrote expires.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleCompactionCandidate {
    /// The settled turn the window belongs to: a newer turn replaces it.
    pub turn_id: String,
    /// The context the cache holds.
    #[serde(with = "rt::serde_ext::int")]
    pub used_tokens: i64,
    /// ISO: the request that wrote the cache, plus its lifetime.
    pub prompt_cache_expires_at: String,
    /// The lifetime that request wrote (1h or 5m), when known.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub prompt_cache_ttl_ms: Option<i64>,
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
pub fn idle_compaction_candidate_of(_items: &[ThreadItem], _turns: &[Turn]) -> Option<IdleCompactionCandidate> {
    todo!()
}

/// What [`prompt_cache_expiry_of`] answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCacheExpiry {
    pub expires_at: String,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<i64>,
}

/// The prompt-cache expiry in force for the conversation, read off its newest rows: the one the newest context reading of the
/// parent names, past readings taken OUTSIDE any turn with no expiry, which made no request (see
/// [`idle_compaction_candidate_of`]). `None` when it is unknown: a reading inside a turn with no expiry (a request that wrote
/// no cache entry), or a compaction marker, an account switch or an Agent Profile switch newer than the stamped reading. The
/// one rule for the daemon's idle compaction and the composer's "When you return" offer, so the two cannot disagree.
pub fn prompt_cache_expiry_of(_rows: &[ThreadItem]) -> Option<PromptCacheExpiry> {
    todo!()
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
    pub id: String,
    #[serde(flatten)]
    pub fields: AgentChatSessionSummaryFields,
    /// `None` for TS's `null` and for absent: the rule reads both the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<IdleCompactionTabLineage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_merges: Option<Vec<IdleCompactionTabMerge>>,
    /// Set when a workflow run drives the chat: its engine sends the next message, not the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
    _tab: &IdleCompactionTab,
    _candidate: Option<&IdleCompactionCandidate>,
    _now_ms: i64,
) -> Option<IdleCompactionWindow> {
    todo!()
}
