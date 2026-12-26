//! Port of apps/daemon/src/agent-host/orchestration/fork.ts
//!
//! Thread lineage's fork, the parts that need no runtime (spec 2026-10-14 §6): which turns a fork keeps, the transcript a provider
//! without a native fork is handed, and where that transcript waits for the child's first message.
//!
//! Providers fork at turn boundaries, so a message names a TURN: an assistant message keeps every turn through its own; a user message
//! keeps every turn before its own (the fork starts just before that prompt). Only settled turns are kept: a provider cannot fork a turn
//! in progress (Codex refuses one by contract, and the others would copy half a reply).
use async_trait::async_trait;
use orq_agent_host_support_1::agent_host::host_protocol::ForkContinuation;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ForkHandoffSummary, StartedTurn, ThreadForkPoint, ThreadForkStrategy, ThreadForkTarget, ThreadItem, Turn};
use orq_config_3::config_pkg::ForkHandoffRecord;
use rt::{ErrorClass, Result};
use serde_json::Value;
use std::borrow::Cow;
use std::rc::Rc;

/// A fork the host refuses; the message is the user's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkRefusal {
    pub message: String,
}
impl ForkRefusal {
    /// `new ForkRefusal(message)`.
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for ForkRefusal {
    fn name(&self) -> Cow<'static, str> {
        "ForkRefusal".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

/// Which part of the source a fork keeps. Borrows the source's turns: keep a clone of the fold's `Rc<Vec<Turn>>` beside it across an
/// `.await`, never a `RefCell` borrow.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedForkCut<'a> {
    /// Started turns the fork keeps, in order. Empty: nothing precedes the fork point.
    pub retained: Vec<StartedTurn<'a>>,
    /// The first started turn after them, or `None` when the fork keeps every started turn.
    pub first_removed_turn_id: Option<String>,
    /// The message the fork was taken from, when one was named.
    pub forked_from: Option<ThreadForkPoint>,
}

/// Resolve a [`ThreadForkTarget`] against the source's fold (TS's `state.turns` and `state.items`). The fold's own message wins; the
/// client's `turn_id`/`role` stand in only for a message the retained window no longer holds (one loaded with "Load older"), and then
/// only for a turn the fold knows.
pub fn resolve_fork_cut<'a>(turns: &'a [Turn], items: &[ThreadItem], target: &ThreadForkTarget) -> Result<ResolvedForkCut<'a>, ForkRefusal> {
    todo!()
}

// Transcript handoff

/// The most message text a same-agent transcript carries, in UTF-8 bytes, however large the model's window; within it, what the window
/// leaves (`handoff_budget_bytes`).
pub const FORK_TRANSCRIPT_MAX_BYTES: i64 = 120_000;
/// The most one message contributes, in UTF-16 units; a longer one keeps its head and tail.
const FORK_TRANSCRIPT_MESSAGE_MAX_CHARS: usize = 8_000;

/// What [`build_fork_transcript`] renders.
#[derive(Clone, Copy, Debug)]
pub struct ForkTranscriptInput<'a> {
    pub items: &'a [ThreadItem],
    pub retained: &'a [StartedTurn<'a>],
    pub parent_title: &'a str,
    /// Default [`FORK_TRANSCRIPT_MAX_BYTES`].
    pub budget_bytes: Option<i64>,
}

/// The source's conversation through the kept turns, as plain text: every user prompt and assistant reply of the main conversation (no
/// reasoning, no subagent's words, no tool rows: the provider re-reads files itself), each clipped, picked as a continuation's are
/// (`select_handoff_messages`: the original request and the newest prompt and reply first, then the newest history that fits) within
/// `budget_bytes` (the model's window's share), every omitted run marked where it was. `None` when the kept turns hold no message the
/// fold still has.
pub fn build_fork_transcript(input: ForkTranscriptInput<'_>) -> Option<String> {
    todo!()
}

/// What [`build_continuation_transcript`] renders.
#[derive(Clone, Copy, Debug)]
pub struct ContinuationTranscriptInput<'a> {
    pub items: &'a [ThreadItem],
    pub retained: &'a [StartedTurn<'a>],
    pub parent_thread_id: &'a str,
    pub parent_title: &'a str,
    /// "Claude Opus 4.1": the parent's agent and model.
    pub source_label: &'a str,
    /// "Codex": the child's agent.
    pub target_label: &'a str,
    pub git_status: Option<&'a str>,
    /// Default `HANDOFF_BUDGET_BYTES`.
    pub budget_bytes: Option<i64>,
}

/// What [`build_continuation_transcript`] answers.
#[derive(Clone, Debug, PartialEq)]
pub struct ContinuationTranscript {
    pub transcript: String,
    pub summary: ForkHandoffSummary,
}

/// "Continue in another agent" (a fork onto another adapter or account): the kept turns' user and assistant messages within
/// `budget_bytes` (`continuation_budget_bytes` of the target model's window), the original request and the newest prompt and reply first,
/// then the newest history that fits, rendered with the source's agent and model, what was left out and how the new agent reads it
/// (`read_transcript` on the parent). `None` when the kept turns hold no message the fold still has: the child then starts fresh
/// (`unavailable`), as a same-agent fork does.
pub fn build_continuation_transcript(input: ContinuationTranscriptInput<'_>) -> Option<ContinuationTranscript> {
    todo!()
}

/// The most `git status --short` text a continuation request may carry (the handoff cuts it further), in UTF-16 units.
const CONTINUATION_GIT_STATUS_MAX_CHARS: usize = 64 * 1024;

/// `ForkHostThreadRequest.continuation`, read tolerantly: an object is a continuation (its `gitStatus` kept only as a string, capped);
/// anything else is none. `Null` stands for an absent one, so `rt::json::to_value(&request.continuation)` can be passed.
pub fn parse_fork_continuation(raw: &Value) -> Option<ForkContinuation> {
    todo!()
}

/// The continuation row's second line: what was carried over, and when the new agent reads it.
pub fn continuation_detail(strategy: ThreadForkStrategy, handoff: Option<&ForkHandoffSummary>, target_label: &str) -> String {
    todo!()
}

/// The child's first real message, with the pending transcript in front of it. A `/command` is never prefixed (it must still dispatch,
/// §4.6.9), so `None`: the transcript waits for the next ordinary message.
pub fn with_fork_handoff(input: &str, transcript: &str) -> Option<String> {
    if rt::str16::trim_start(input).starts_with('/') { None } else { Some(format!("{transcript}\n\n{input}")) }
}

/// Strip a handoff transcript from a replayed prompt, so a resumed history shows what the user typed. The first close tag ends it: the
/// transcript's own text never holds one (`escape_fork_handoff_tags`), while the user's message after it may. Strips either kind of
/// handoff, a fork's or a continuation's.
pub fn strip_fork_handoff(text: &str) -> String {
    todo!()
}

// The pending handoff's store

/// Where a fork's transcript waits.
#[async_trait(?Send)]
pub trait ForkHandoffStore {
    /// The record, or `None` when there is none or it does not read.
    async fn load(&self, thread_id: &str) -> Result<Option<ForkHandoffRecord>>;
    async fn save(&self, thread_id: &str, record: &ForkHandoffRecord) -> Result<()>;
}

/// `fork-handoff.json` beside `meta.json`: 0600, written atomically, read tolerantly. `path_for(thread_id)` names the file.
pub fn create_file_fork_handoff_store(path_for: Rc<dyn Fn(&str) -> String>) -> Rc<dyn ForkHandoffStore> {
    todo!()
}

/// For tests and a host built without a state dir.
pub fn create_memory_fork_handoff_store() -> Rc<dyn ForkHandoffStore> {
    todo!()
}
