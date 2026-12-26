//! Port of packages/api/src/agent-chat/handoff.ts
//!
//! "Continue in another agent": the budgeted transcript a chat hands a NEW agent session (thread lineage, spec 2026-10-14 §6, a fork
//! whose target agent or account cannot take a native fork).
//!
//! Pure and shared: the agent host renders the handoff with it, and the client's picker counts with the same budget and selection what
//! the handoff will carry ("23 of 41 messages, ≈58 KB").
//!
//! The rules (after T3 Code's `handoffBudget.ts`, adapted):
//! - the budget is what the TARGET model's context window leaves ([`handoff_budget_bytes`]): the window less a reserve for the system
//!   prompt, tool definitions and the reply, less what else the first message carries, at one UTF-8 byte per token, never over
//!   [`HANDOFF_BUDGET_BYTES`]; an unknown window is taken as `HANDOFF_FALLBACK_CONTEXT_WINDOW`;
//! - only user and assistant messages of the main conversation are carried, never reasoning, a subagent's words or tool rows (the new
//!   agent re-reads files itself);
//! - the anchors come first: the newest prompt, the newest reply and the ORIGINAL request; one too long to fit is cut in the middle
//!   with a marker rather than dropped;
//! - then the newest history that fits, whole messages only; a message that does not fit is left out and an older one that does still
//!   goes in;
//! - the rendering is chronological, attributed, names the source chat's agent and model, marks every omitted span where it was, and
//!   tells the new agent how to read it (the Orquester MCP `read_transcript` on the source session).

use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::{ModelSelection, ProviderModel};
use orq_api_agent_chat_4::api_pkg::agent_chat::lineage::ThreadForkTarget;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadItem, Turn};
use orq_api_agent_chat_9::api_pkg::agent_chat::turns::StartedTurn;
use serde::{Deserialize, Serialize};

/// The most message text a handoff carries, in UTF-8 bytes, however large the target's window.
pub const HANDOFF_BUDGET_BYTES: i64 = 64 * 1024;

/// The most `git status --short` text a handoff carries (the workflow handoff's own cap).
pub const HANDOFF_GIT_STATUS_BYTES: i64 = 8 * 1024;

/// What each carried message adds on top of its text: its attribution line and separators.
const MESSAGE_OVERHEAD_BYTES: i64 = 48;

/// Room for one omitted-span marker ("[… 1234 messages omitted (turns 12–345) …]") and its separators.
const OMITTED_MARKER_BYTES: i64 = 64;

/// The least text worth carrying of a message cut to fit: an anchor with less room is left out.
const MIN_CUT_TEXT_BYTES: i64 = 256;

// UTF-8

/// The UTF-8 length of `text`.
pub fn utf8_byte_length(text: &str) -> i64 {
    text.len() as i64
}

/// The longest prefix of `text` within `max_bytes` UTF-8 bytes, never splitting a character. Negative reads as 0.
pub fn utf8_head(text: &str, max_bytes: i64) -> &str {
    todo!()
}

/// The longest suffix of `text` within `max_bytes` UTF-8 bytes, never splitting a character. Negative reads as 0.
pub fn utf8_tail(text: &str, max_bytes: i64) -> &str {
    todo!()
}

/// "≈58 KB": decimal-free kilobytes for a picker or a timeline row (at least 1 KB once non-empty).
pub fn format_handoff_bytes(bytes: i64) -> String {
    todo!()
}

// Which messages a fork point holds

rt::string_enum! {
    /// [`HandoffMessage::role`].
    pub enum HandoffRole { User = "user", Assistant = "assistant" }
}

/// One message a handoff may carry: its author, its text and the transcript turn it belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffMessage {
    pub role: HandoffRole,
    pub text: String,
    /// Its turn's 1-based number in the transcript (`read_transcript`'s numbering); `None` when unknown.
    pub turn: Option<i64>,
}

/// The user and assistant messages of the main conversation in `retained` turns, in thread order: every prompt that opened a retained
/// turn and every non-empty reply inside one; no reasoning, no subagent's words. The same set the same-agent transcript fork hands over.
pub fn handoff_messages_of(items: &[ThreadItem], retained: &[StartedTurn<'_>]) -> Vec<HandoffMessage> {
    todo!()
}

/// The started turns a fork keeps, as the client can tell from its own window: the host's `resolve_fork_cut` rule without its refusals.
/// A reply keeps every turn through its own, a prompt every turn before its own, and no message the latest settled turn and all before
/// it. `None` when the window cannot place the fork point (the host then decides). TS takes `{ turns, items }`.
pub fn retained_turns_for_fork<'a>(turns: &'a [Turn], items: &[ThreadItem], target: &ThreadForkTarget) -> Option<Vec<StartedTurn<'a>>> {
    todo!()
}

// The budget: what the target model's context window leaves

/// The context window, in tokens, a handoff assumes when the target model's is unknown (T3 Code's).
const HANDOFF_FALLBACK_CONTEXT_WINDOW: i64 = 128_000;

/// The least room, in tokens, kept out of the target's window for its system prompt, tool definitions and the work after the handoff; a
/// quarter of a larger window is kept instead.
const HANDOFF_MIN_RESERVE_TOKENS: i64 = 16_000;

/// UTF-8 bytes a token is counted as: one. T3 Code's deliberately pessimistic rate (a token of a byte-level tokenizer is never shorter
/// than a byte, and English prose runs near four bytes a token), so a budget sized with it fits whatever the text, multilingual included.
const HANDOFF_BYTES_PER_TOKEN: i64 = 1;

/// Room the rendered handoff's own words take: its preamble, the `read_transcript` call, the coverage line.
pub const HANDOFF_PREAMBLE_BYTES: i64 = 2 * 1024;

/// What [`handoff_budget_bytes`] sizes with.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct HandoffBudgetInput {
    /// Tokens. `None`, or anything that is no finite positive number: unknown.
    pub context_window: Option<f64>,
    /// What else the same first message carries. Default 0.
    pub reserved_bytes: Option<i64>,
    /// Default [`HANDOFF_BUDGET_BYTES`].
    pub cap_bytes: Option<i64>,
}

/// The message bytes a handoff may carry into a model with `context_window` tokens (unknown: `HANDOFF_FALLBACK_CONTEXT_WINDOW`): the
/// window less the reserve (max(`HANDOFF_MIN_RESERVE_TOKENS`, a quarter of it)), at `HANDOFF_BYTES_PER_TOKEN`, less `reserved_bytes`
/// (the handoff's own words, a `git status`, a prompt), and never over `cap_bytes`. Zero when nothing is left.
///
/// The target is always a fresh session, so no usage of its own is subtracted. The new chat's first message is not known when a
/// continuation's handoff is built (it waits for that message), so the reserve covers it too.
// Adapted from T3 Code (MIT): packages/provider-core/src/server/handoffBudget.ts
pub fn handoff_budget_bytes(input: HandoffBudgetInput) -> i64 {
    todo!()
}

/// A continuation's budget: [`handoff_budget_bytes`] with the handoff's own words and the largest `git status` section it may carry
/// reserved, the same whatever the status turns out to be, so the picker's count is the host's.
pub fn continuation_budget_bytes(context_window: Option<i64>) -> i64 {
    handoff_budget_bytes(HandoffBudgetInput {
        context_window: context_window.map(|window| window as f64),
        reserved_bytes: Some(HANDOFF_PREAMBLE_BYTES + HANDOFF_GIT_STATUS_BYTES),
        cap_bytes: None,
    })
}

/// The newest context-window reading's `maxTokens` in a thread's items (the meter's denominator, `context-window.updated`); `None` when
/// the newest usable reading names none. Rows without a usable `usedTokens` are walked past, as the meter does.
pub fn latest_context_window_tokens(items: &[ThreadItem]) -> Option<i64> {
    todo!()
}

/// The chat a handoff comes from, for [`handoff_context_window`].
#[derive(Clone, Copy, Debug)]
pub struct HandoffWindowSource<'a> {
    pub model_selection: Option<&'a ModelSelection>,
    pub items: &'a [ThreadItem],
}

/// What [`handoff_context_window`] decides on.
#[derive(Clone, Copy, Debug)]
pub struct HandoffContextWindowInput<'a> {
    /// The target's model.
    pub target: Option<&'a ModelSelection>,
    /// The target agent's catalogue.
    pub catalog: Option<&'a [ProviderModel]>,
    /// The target runs the source chat's agent (adapter).
    pub same_agent: bool,
    pub source: HandoffWindowSource<'a>,
}

/// The target model's context window for a handoff, in tokens, or `None` (the budget then assumes `HANDOFF_FALLBACK_CONTEXT_WINDOW`):
/// - its catalogue entry's, when the provider lists one (OpenCode, Grok);
/// - else the source chat's newest reading, when the target runs the source's very agent, model and options (another account of it): a
///   reading of another model says nothing of this one.
pub fn handoff_context_window(input: &HandoffContextWindowInput<'_>) -> Option<i64> {
    todo!()
}

// The budgeted selection

/// A message a handoff carries: whole, or (an anchor too long to fit) cut in the middle. TS's `extends HandoffMessage`, flat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarriedHandoffMessage {
    pub role: HandoffRole,
    pub text: String,
    pub turn: Option<i64>,
    /// Its position among the fork point's messages (0: the oldest).
    pub index: usize,
    /// UTF-8 bytes cut from its middle (the marker in `text` says where). `None` when whole.
    pub cut_bytes: Option<i64>,
}

/// A run of messages left out, between carried ones (or before the first, after the last).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct HandoffOmittedSpan {
    /// Positions among the fork point's messages: `start` to `end`, `end` exclusive.
    pub start: usize,
    pub end: usize,
    /// The transcript turns it spans, when known.
    pub from_turn: Option<i64>,
    pub to_turn: Option<i64>,
}

/// What [`select_handoff_messages`] picked.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HandoffSelection {
    /// The carried messages, oldest first.
    pub messages: Vec<CarriedHandoffMessage>,
    /// The runs left out, oldest first.
    pub spans: Vec<HandoffOmittedSpan>,
    /// Every message the fork point holds.
    pub total: i64,
    /// How many of them are left out entirely.
    pub omitted: i64,
    /// UTF-8 bytes of the carried text (cut markers included).
    pub bytes: i64,
    /// UTF-8 bytes cut from the middle of carried messages, all told.
    pub clipped_bytes: i64,
    /// The original request (the first user message) is carried, whole or cut.
    pub first_request: bool,
    /// The transcript turn of the newest word left out (an omitted message, or the cut middle of a carried one), so `read_transcript`
    /// can page back from just after it. `None` when nothing was left out, or its turn is unknown.
    pub last_omitted_turn: Option<i64>,
}

/// [`cut_handoff_text`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffCut {
    pub text: String,
    /// 0 when `text` is whole.
    pub cut_bytes: i64,
}

/// `text` within `max_bytes` UTF-8 bytes: whole when it fits, else its head and tail around a marker saying how much of the middle went,
/// never splitting a character. `None` when less than `MIN_CUT_TEXT_BYTES` of it would be left.
pub fn cut_handoff_text(text: &str, max_bytes: i64) -> Option<HandoffCut> {
    todo!()
}

/// Pick what a handoff carries within `budget_bytes` (`None`: [`HANDOFF_BUDGET_BYTES`]), T3 Code's anchored selection with cutting:
/// 1. the anchors (the newest user message, the newest assistant message, the first user message: the original request) whole when they
///    fit together; else the room is shared among them and the longest are cut in the middle, and when even that leaves one too little,
///    the original request goes first, then the newest reply;
/// 2. then every other message newest first, whole, wherever it still fits.
///
/// Every omitted run is charged its marker's room; the result is chronological.
// Adapted from T3 Code (MIT): packages/provider-core/src/server/handoffBudget.ts
pub fn select_handoff_messages(messages: &[HandoffMessage], budget_bytes: Option<i64>) -> HandoffSelection {
    todo!()
}

/// What a handoff carried, as the fork's answer and its timeline row say it.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForkHandoffSummary {
    /// Messages carried (cut ones count).
    pub carried: i64,
    /// Messages the fork point held.
    pub total: i64,
    /// UTF-8 bytes of the carried text.
    pub bytes: i64,
    /// Set when a message too long to fit was carried cut in the middle. `true` or absent.
    #[serde(skip_serializing_if = "rt::serde_ext::is_false")]
    pub clipped: bool,
    /// Set when messages were left out but the original request is carried. `true` or absent.
    #[serde(skip_serializing_if = "rt::serde_ext::is_false")]
    pub first_request: bool,
}

/// The summary of a selection.
pub fn handoff_summary_of(selection: &HandoffSelection) -> ForkHandoffSummary {
    ForkHandoffSummary {
        carried: selection.messages.len() as i64,
        total: selection.total,
        bytes: selection.bytes,
        clipped: selection.clipped_bytes > 0,
        first_request: selection.first_request && selection.omitted > 0,
    }
}

/// The picker's line for a handoff: "Carries 23 of 41 messages (≈58 KB): the original request and the newest history that fits; the rest
/// stays readable." `more_older` (TS's absent is `false`): the client's window does not hold the oldest turns, so the total is a floor
/// ("41+").
pub fn describe_handoff_summary(summary: &ForkHandoffSummary, more_older: bool) -> String {
    todo!()
}

// Rendering

/// The handoff block's delimiters: the host strips a replayed prompt's block by them.
pub const FORK_HANDOFF_OPEN_TAG: &str = "<forked-conversation>";
pub const FORK_HANDOFF_CLOSE_TAG: &str = "</forked-conversation>";

/// The source's own words with the delimiters spelled as entities: a message (or title) that quotes `</forked-conversation>` must not end
/// the block early, or the stripping of a replayed prompt would show the rest of the transcript as the user's message.
pub fn escape_fork_handoff_tags(text: &str) -> String {
    todo!()
}

/// An adapter's display name, falling back to its id.
pub fn agent_adapter_label(adapter: &str) -> &str {
    match adapter {
        "claude" => "Claude",
        "codex" => "Codex",
        "grok" => "Grok",
        "opencode" => "OpenCode",
        "antigravity" => "Antigravity",
        other => other,
    }
}

/// "Claude Opus 4.1", "Codex · GPT-5": the agent and its model as one label: the model's own name when it already starts with the
/// agent's, else both.
pub fn agent_model_label(agent_label: &str, model_name: Option<&str>) -> String {
    todo!()
}

/// `git status --short` as a handoff section, within `max_bytes` (`None`: [`HANDOFF_GIT_STATUS_BYTES`]): the same words the workflow
/// handoff (`build_handoff_prompt`) uses, so both read the same.
pub fn git_status_section(status: &str, max_bytes: Option<i64>) -> String {
    todo!()
}

/// The chat a handoff transcript names.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HandoffSource {
    /// The source chat's session (= thread) id, for `read_transcript`.
    pub session_id: String,
    pub title: String,
    /// "Claude Opus 4.1": the source's agent and model ([`agent_model_label`]).
    pub label: String,
}

/// "[… 18 messages omitted (turns 2–10) …]": an omitted run, where it was.
pub fn omitted_span_marker(span: &HandoffOmittedSpan) -> String {
    todo!()
}

/// The selection's blocks in thread order: each carried message (`render`) and each omitted run's marker.
pub fn handoff_blocks(selection: &HandoffSelection, render: impl FnMut(&CarriedHandoffMessage) -> String) -> Vec<String> {
    todo!()
}

/// What [`render_handoff_transcript`] renders.
#[derive(Clone, Copy, Debug)]
pub struct HandoffTranscriptInput<'a> {
    pub selection: &'a HandoffSelection,
    pub source: &'a HandoffSource,
    /// The new chat's agent ("Codex").
    pub target_label: &'a str,
    /// `git status --short` at the fork; `None` when it could not be read.
    pub git_status: Option<&'a str>,
}

/// The handoff as the new agent reads it with the user's first message: a preamble that says what it is and how to read what was left
/// out, the carried messages oldest first with attribution and every omitted run marked, and the project's `git status --short` when
/// known. Wrapped in [`FORK_HANDOFF_OPEN_TAG`] so a replayed prompt shows only what the user typed.
pub fn render_handoff_transcript(input: &HandoffTranscriptInput<'_>) -> String {
    todo!()
}
