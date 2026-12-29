//! Port of apps/daemon/src/agent-host/orchestration/fork.ts
//!
//! Thread lineage's fork, the parts that need no runtime: which turns a fork keeps, the transcript a provider
//! without a native fork is handed, and where that transcript waits for the child's first message.
//!
//! Providers fork at turn boundaries, so a message names a TURN: an assistant message keeps every turn through its own; a user message
//! keeps every turn before its own (the fork starts just before that prompt). Only settled turns are kept: a provider cannot fork a turn
//! in progress (Codex refuses one by contract, and the others would copy half a reply).
use async_trait::async_trait;
use orq_agent_host_support_1::agent_host::host_protocol::ForkContinuation;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    FORK_HANDOFF_CLOSE_TAG as CLOSE_TAG, FORK_HANDOFF_OPEN_TAG as OPEN_TAG, ForkHandoffSummary, HandoffMessage, HandoffRole, HandoffSelection,
    HandoffSource, HandoffTranscriptInput, StartedTurn, ThreadForkPoint, ThreadForkRole, ThreadForkStrategy, ThreadForkTarget, ThreadItem,
    ThreadMessageItem, ThreadMessageRole, Turn, escape_fork_handoff_tags, format_handoff_bytes, handoff_blocks, handoff_messages_of,
    handoff_summary_of, lost_turns_text, render_handoff_transcript, select_handoff_messages, started_turns,
};
use orq_config_3::config_pkg::{ForkHandoffRecord, parse_fork_handoff};
use rt::fs::{self, MkdirOptions, WriteFileOptions};
use rt::{ErrorClass, Result, path, str16};
use serde_json::Value;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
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

fn parent_message<'a>(items: &'a [ThreadItem], message_id: &str) -> Option<&'a ThreadMessageItem> {
    items.iter().find_map(|item| match item {
        ThreadItem::Message(message) if message.id == message_id => Some(&**message),
        _ => None,
    })
}

/// Resolve a [`ThreadForkTarget`] against the source's fold (TS's `state.turns` and `state.items`). The fold's own message wins; the
/// client's `turn_id`/`role` stand in only for a message the retained window no longer holds (one loaded with "Load older"), and then
/// only for a turn the fold knows.
pub fn resolve_fork_cut<'a>(turns: &'a [Turn], items: &[ThreadItem], target: &ThreadForkTarget) -> Result<ResolvedForkCut<'a>, ForkRefusal> {
    let started = started_turns(turns);
    let keep = |count: usize, forked_from: Option<ThreadForkPoint>| {
        let retained = started[..count].to_vec();
        if retained.iter().any(|turn| !turn.state.is_settled()) {
            return Err(ForkRefusal::new("That reply is still being written. Fork once the turn has finished."));
        }
        Ok(ResolvedForkCut { retained, first_removed_turn_id: started.get(count).map(|turn| turn.turn_id.to_owned()), forked_from })
    };
    let index_of = |turn_id: &str| started.iter().position(|turn| turn.turn_id == turn_id);

    let Some(message_id) = target.message_id.as_deref() else {
        let Some(turn_id) = &target.turn_id else {
            // The latest settled message: every turn through the last settled one.
            return keep(started.iter().rposition(|turn| turn.state.is_settled()).map_or(0, |last| last + 1), None);
        };
        // By turn alone (the MCP's `throughTurn`): through that turn, or before it for `role: "user"`.
        let Some(index) = index_of(turn_id) else {
            return Err(ForkRefusal::new("That turn is not part of this conversation."));
        };
        if target.role == Some(ThreadForkRole::User) {
            return keep(index, None);
        }
        let reply_id = started[index].assistant_message_id.clone();
        return keep(index + 1, reply_id.map(|message_id| ThreadForkPoint { message_id, turn_id: turn_id.clone(), origin: rt::Origin::new() }));
    };

    let message = parent_message(items, message_id);
    if message.is_some_and(|message| message.agent_id.is_some()) {
        return Err(ForkRefusal::new("Fork from a message of the main conversation, not a subagent's."));
    }
    let (assistant, turn_id) = if let Some(message) = message {
        if message.role == ThreadMessageRole::Reasoning {
            return Err(ForkRefusal::new("Fork from a message, not from the agent's reasoning."));
        }
        let assistant = message.role == ThreadMessageRole::Assistant;
        if message.streaming && assistant {
            return Err(ForkRefusal::new("That reply is still being written. Fork once the turn has finished."));
        }
        // A prompt's turn is the one it opened (`Turn::user_message_id`); a steer into a running turn carries that turn's id itself.
        let opened = if assistant { None } else { started.iter().find(|turn| turn.user_message_id.as_deref() == Some(message_id)) };
        (assistant, opened.map(|turn| turn.turn_id).or(message.turn_id.as_deref()))
    } else if let (Some(turn_id), Some(role)) = (&target.turn_id, target.role) {
        (role == ThreadForkRole::Assistant, Some(turn_id.as_str()))
    } else {
        return Err(ForkRefusal::new("That message is no longer in this thread's loaded history."));
    };
    let Some(turn_id) = turn_id else {
        return Err(ForkRefusal::new("That message has not been answered yet, so there is nothing to fork from."));
    };
    let Some(index) = index_of(turn_id) else {
        return Err(ForkRefusal::new("That message's turn is not part of this conversation any more."));
    };
    let forked_from = ThreadForkPoint { message_id: message_id.to_owned(), turn_id: turn_id.to_owned(), origin: rt::Origin::new() };
    keep(if assistant { index + 1 } else { index }, Some(forked_from))
}

// Transcript handoff

/// The most message text a same-agent transcript carries, in UTF-8 bytes, however large the model's window; within it, what the window
/// leaves (`handoff_budget_bytes`).
pub const FORK_TRANSCRIPT_MAX_BYTES: i64 = 120_000;
/// The most one message contributes, in UTF-16 units; a longer one keeps its head and tail.
const FORK_TRANSCRIPT_MESSAGE_MAX_CHARS: usize = 8_000;

/// `text` within `max` UTF-16 units: its head and tail around a marker, never half a surrogate pair.
fn clip_fork_message(text: &str, max: usize) -> String {
    let units = str16::units(text);
    if units.len() <= max {
        return text.to_owned();
    }
    let half = (max - 40) / 2;
    let head = if (0xd800..=0xdbff).contains(&units[half - 1]) { half - 1 } else { half };
    let tail = units.len() - half;
    let tail = if (0xdc00..=0xdfff).contains(&units[tail]) { tail + 1 } else { tail };
    format!("{}\n[… {} characters omitted …]\n{}", str16::from_units(&units[..head]), tail - head, str16::from_units(&units[tail..]))
}

/// [`select_handoff_messages`] over the messages still held of the `retained` turns, naming the turns the fold's window lost words of
/// (retention evicted them): said, never passed off as the whole story. A turn that never had words (a goal's continuation, a background
/// wake-up) lost nothing. The oldest messages go first, so what is left of them never starts with the original request.
fn select_held_messages(
    items: &[ThreadItem],
    retained: &[StartedTurn<'_>],
    messages: &[HandoffMessage],
    budget_bytes: Option<i64>,
) -> HandoffSelection {
    let held: HashSet<&str> = items.iter().map(ThreadItem::id).collect();
    let turns_with_text: HashSet<Option<i64>> = messages.iter().map(|message| message.turn).collect();
    let lost: Vec<i64> = (1..)
        .zip(retained)
        .filter(|(number, turn)| {
            let prompt_lost = turn.user_message_id.as_deref().is_some_and(|id| !held.contains(id));
            prompt_lost || (turn.assistant_message_id.is_some() && !turns_with_text.contains(&Some(*number)))
        })
        .map(|(number, _)| number)
        .collect();
    let mut selection = select_handoff_messages(messages, budget_bytes);
    if let Some(last) = lost.last() {
        selection.first_request = false;
        selection.lost_turns = Some(lost.len() as i64);
        selection.last_omitted_turn.get_or_insert(*last);
    }
    selection
}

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
    let mut messages = handoff_messages_of(input.items, input.retained);
    for message in &mut messages {
        message.text = clip_fork_message(&message.text, FORK_TRANSCRIPT_MESSAGE_MAX_CHARS);
    }
    if messages.is_empty() {
        return None;
    }
    let selection = select_held_messages(input.items, input.retained, &messages, Some(input.budget_bytes.unwrap_or(FORK_TRANSCRIPT_MAX_BYTES)));
    let omitted = selection.omitted;
    let cut = selection.messages.iter().filter(|message| message.cut_bytes.is_some()).count();
    let title = escape_fork_handoff_tags(str16::trim(&rt::re!(r"\s+", "g").replace(input.parent_title, " ")));
    let title = if title.is_empty() { "the original conversation" } else { &title };
    let mut preamble = format!(
        "This conversation is a fork of \"{title}\". The user branched it off at the point below, so treat the transcript as what was said before \
         their next message and continue from there."
    );
    if let Some(lost) = selection.lost_turns {
        preamble += &format!(" {}, so the start of the conversation is missing from it.", lost_turns_text(lost));
    }
    if omitted > 0 {
        let (messages, they) = if omitted == 1 { (" was", "it was") } else { ("s were", "they were") };
        let kept = if selection.first_request { " (the original request and the newest ones are kept)" } else { "" };
        preamble += &format!(" {omitted} message{messages} left out for length{kept}, marked where {they}.");
    }
    if cut > 0 {
        let messages = if cut == 1 { "One message is".to_owned() } else { format!("{cut} messages are") };
        preamble += &format!(" {messages} cut in the middle to fit, marked where.");
    }
    let blocks = handoff_blocks(&selection, |message| {
        let author = if message.role == HandoffRole::User { "User" } else { "Assistant" };
        format!("[{author}]\n{}", escape_fork_handoff_tags(&message.text))
    });
    Some(format!("{OPEN_TAG}\n{preamble}\n\n{}\n{CLOSE_TAG}", blocks.join("\n\n")))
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
    let messages = handoff_messages_of(input.items, input.retained);
    if messages.is_empty() {
        return None;
    }
    let selection = select_held_messages(input.items, input.retained, &messages, input.budget_bytes);
    let source = HandoffSource {
        session_id: input.parent_thread_id.to_owned(),
        title: input.parent_title.to_owned(),
        label: input.source_label.to_owned(),
    };
    Some(ContinuationTranscript {
        transcript: render_handoff_transcript(&HandoffTranscriptInput {
            selection: &selection,
            source: &source,
            target_label: input.target_label,
            git_status: input.git_status,
        }),
        summary: handoff_summary_of(&selection),
    })
}

/// The most `git status --short` text a continuation request may carry (the handoff cuts it further), in UTF-16 units.
const CONTINUATION_GIT_STATUS_MAX_CHARS: usize = 64 * 1024;

/// `ForkHostThreadRequest.continuation`, read tolerantly: an object is a continuation (its `gitStatus` kept only as a string, capped);
/// anything else is none. `Null` stands for an absent one, so `rt::json::to_value(&request.continuation)` can be passed.
pub fn parse_fork_continuation(raw: &Value) -> Option<ForkContinuation> {
    let git_status = raw.as_object()?.get("gitStatus").and_then(Value::as_str);
    Some(ForkContinuation { git_status: git_status.map(|text| str16::slice(text, 0, CONTINUATION_GIT_STATUS_MAX_CHARS as i64).into_owned()) })
}

/// The continuation row's second line: what was carried over, and when the new agent reads it.
pub fn continuation_detail(strategy: ThreadForkStrategy, handoff: Option<&ForkHandoffSummary>, target_label: &str) -> String {
    if strategy == ThreadForkStrategy::Empty {
        return format!("Continued before the first message: {target_label} starts fresh.");
    }
    let Some(handoff) = handoff.filter(|_| strategy == ThreadForkStrategy::Transcript) else {
        return format!(
            "The conversation before this point could not be carried over: its messages are no longer held here, so {target_label} starts fresh."
        );
    };
    let detail = carried_detail(handoff, target_label);
    match handoff.lost_turns {
        Some(lost) => format!("{detail} {}, so the start of the conversation is missing from it.", lost_turns_text(lost)),
        None => detail,
    }
}

fn carried_detail(handoff: &ForkHandoffSummary, target_label: &str) -> String {
    let ForkHandoffSummary { carried, total, .. } = *handoff;
    let size = format_handoff_bytes(handoff.bytes);
    let when = format!("handed to {target_label} with your first message");
    let s = if total == 1 { "" } else { "s" };
    if carried == 0 {
        return format!("None of the {total} message{s} fits {target_label}'s context window, so only a pointer to the original chat's history is {when}.");
    }
    let cut = if handoff.clipped { ", the longest cut in the middle to fit" } else { "" };
    if carried >= total {
        if handoff.lost_turns.is_some() {
            let comma = if handoff.clipped { "," } else { "" };
            return format!("Every message still held here ({total}, {size}){cut}{comma} is {when}; the full text stays readable in the original chat.");
        }
        return if handoff.clipped {
            format!("All {total} message{s} ({size}){cut}, are {when}; the full text stays readable in the original chat.")
        } else {
            format!("The whole conversation ({total} message{s}, {size}) is {when}.")
        };
    }
    let which = if handoff.first_request { "the original request and the newest history" } else { "the newest history" };
    format!("{carried} of {total} messages ({size}) — {which}{cut} — are {when}; the rest stays readable in the original chat.")
}

/// The child's first real message, with the pending transcript in front of it. A `/command` is never prefixed (it must still dispatch),
/// so `None`: the transcript waits for the next ordinary message.
pub fn with_fork_handoff(input: &str, transcript: &str) -> Option<String> {
    if rt::str16::trim_start(input).starts_with('/') { None } else { Some(format!("{transcript}\n\n{input}")) }
}

/// Strip a handoff transcript from a replayed prompt, so a resumed history shows what the user typed. The first close tag ends it: the
/// transcript's own text never holds one (`escape_fork_handoff_tags`), while the user's message after it may. Strips either kind of
/// handoff, a fork's or a continuation's.
pub fn strip_fork_handoff(text: &str) -> String {
    if !text.starts_with(OPEN_TAG) {
        return text.to_owned();
    }
    match text.split_once(CLOSE_TAG) {
        Some((_, rest)) => rest.trim_start_matches('\n').to_owned(),
        None => text.to_owned(),
    }
}

// The pending handoff's store

/// Where a fork's transcript waits.
#[async_trait(?Send)]
pub trait ForkHandoffStore {
    /// The record, or `None` when there is none or it does not read.
    async fn load(&self, thread_id: &str) -> Result<Option<ForkHandoffRecord>>;
    async fn save(&self, thread_id: &str, record: &ForkHandoffRecord) -> Result<()>;
}

struct FileForkHandoffStore {
    path_for: Rc<dyn Fn(&str) -> String>,
}
#[async_trait(?Send)]
impl ForkHandoffStore for FileForkHandoffStore {
    async fn load(&self, thread_id: &str) -> Result<Option<ForkHandoffRecord>> {
        let Ok(text) = fs::read_file_to_string(&(self.path_for)(thread_id)).await else { return Ok(None) };
        Ok(rt::json::parse(&text).ok().and_then(|value| parse_fork_handoff(&value)))
    }
    async fn save(&self, thread_id: &str, record: &ForkHandoffRecord) -> Result<()> {
        let path = (self.path_for)(thread_id);
        fs::mkdir(&path::dirname(&path), MkdirOptions::RECURSIVE).await?;
        let tmp = format!("{path}.tmp");
        fs::write_file_with(&tmp, rt::json::stringify(record), WriteFileOptions::new().mode(0o600)).await?;
        fs::rename(&tmp, &path).await
    }
}

#[derive(Default)]
struct MemoryForkHandoffStore {
    records: RefCell<HashMap<String, ForkHandoffRecord>>,
}
#[async_trait(?Send)]
impl ForkHandoffStore for MemoryForkHandoffStore {
    async fn load(&self, thread_id: &str) -> Result<Option<ForkHandoffRecord>> {
        Ok(self.records.borrow().get(thread_id).cloned())
    }
    async fn save(&self, thread_id: &str, record: &ForkHandoffRecord) -> Result<()> {
        self.records.borrow_mut().insert(thread_id.to_owned(), record.clone());
        Ok(())
    }
}

/// `fork-handoff.json` beside `meta.json`: 0600, written atomically, read tolerantly. `path_for(thread_id)` names the file.
pub fn create_file_fork_handoff_store(path_for: Rc<dyn Fn(&str) -> String>) -> Rc<dyn ForkHandoffStore> {
    Rc::new(FileForkHandoffStore { path_for })
}

/// For tests and a host built without a state dir.
pub fn create_memory_fork_handoff_store() -> Rc<dyn ForkHandoffStore> {
    Rc::new(MemoryForkHandoffStore::default())
}
