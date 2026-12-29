//! Port of packages/api/src/agent-chat/handoff.ts
//!
//! "Continue in another agent": the budgeted transcript a chat hands a NEW agent session (a fork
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
use orq_api_agent_chat_4::api_pkg::agent_chat::lineage::{ThreadForkRole, ThreadForkTarget};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadItem, ThreadMessageRole, Turn};
use orq_api_agent_chat_9::api_pkg::agent_chat::turns::{StartedTurn, started_turns};
use rt::num::round_i64;
use rt::str16;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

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
    let mut end = usize::try_from(max_bytes).unwrap_or(0).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The longest suffix of `text` within `max_bytes` UTF-8 bytes, never splitting a character. Negative reads as 0.
pub fn utf8_tail(text: &str, max_bytes: i64) -> &str {
    let mut start = text.len().saturating_sub(usize::try_from(max_bytes).unwrap_or(0));
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// "≈58 KB": decimal-free kilobytes for a picker or a timeline row (at least 1 KB once non-empty).
pub fn format_handoff_bytes(bytes: i64) -> String {
    if bytes <= 0 {
        return "0 KB".to_owned();
    }
    format!("≈{} KB", round_i64(bytes as f64 / 1024.0).max(1))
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
    let mut turn_number: HashMap<&str, i64> = HashMap::new();
    let mut prompt_turn: HashMap<&str, i64> = HashMap::new();
    for (turn, number) in retained.iter().zip(1..) {
        turn_number.insert(turn.turn_id, number);
        if let Some(user_message_id) = &turn.turn.user_message_id {
            prompt_turn.insert(user_message_id, number);
        }
    }
    let mut messages = Vec::new();
    for item in items {
        let Some(item) = item.as_message().filter(|item| item.agent_id.is_none()) else { continue };
        let role = match item.role {
            ThreadMessageRole::User => HandoffRole::User,
            ThreadMessageRole::Assistant => HandoffRole::Assistant,
            ThreadMessageRole::Reasoning | ThreadMessageRole::Unknown(_) => continue,
        };
        let turn = prompt_turn.get(item.id.as_str()).or_else(|| turn_number.get(item.turn_id.as_deref()?)).copied();
        let text = str16::trim(&item.text);
        if turn.is_none() || text.is_empty() {
            continue;
        }
        messages.push(HandoffMessage { role, text: text.to_owned(), turn });
    }
    messages
}

/// The started turns a fork keeps, as the client can tell from its own window: the host's `resolve_fork_cut` rule without its refusals.
/// A reply keeps every turn through its own, a prompt every turn before its own, and no message the latest settled turn and all before
/// it. `None` when the window cannot place the fork point (the host then decides). TS takes `{ turns, items }`.
pub fn retained_turns_for_fork<'a>(turns: &'a [Turn], items: &[ThreadItem], target: &ThreadForkTarget) -> Option<Vec<StartedTurn<'a>>> {
    let mut started = started_turns(turns);
    if target.message_id.is_none() && target.turn_id.is_none() {
        let kept = started.iter().rposition(|turn| turn.state.is_settled()).map_or(0, |last| last + 1);
        started.truncate(kept);
        return Some(started);
    }
    let mut role = target.role;
    let mut turn_id = target.turn_id.as_deref();
    if let Some(message_id) = &target.message_id {
        let message = items.iter().filter_map(ThreadItem::as_message).find(|message| message.id == *message_id);
        if let Some(message) = message {
            match message.role {
                ThreadMessageRole::User => {
                    role = Some(ThreadForkRole::User);
                    let opened = started.iter().find(|turn| turn.user_message_id.as_ref() == Some(&message.id));
                    turn_id = opened.map(|turn| turn.turn_id).or(message.turn_id.as_deref());
                }
                ThreadMessageRole::Assistant => {
                    role = Some(ThreadForkRole::Assistant);
                    turn_id = message.turn_id.as_deref();
                }
                ThreadMessageRole::Reasoning | ThreadMessageRole::Unknown(_) => {}
            }
        }
    }
    let turn_id = turn_id?;
    let index = started.iter().position(|turn| turn.turn_id == turn_id)?;
    started.truncate(if role == Some(ThreadForkRole::User) { index } else { index + 1 });
    Some(started)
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

/// A context window as a catalogue or a reading states it: a positive number of tokens, else unknown.
fn known_window(value: f64) -> Option<i64> {
    (value.is_finite() && value > 0.0).then_some(value as i64)
}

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
    let window = input.context_window.and_then(known_window).unwrap_or(HANDOFF_FALLBACK_CONTEXT_WINDOW);
    let reserve = HANDOFF_MIN_RESERVE_TOKENS.max(window / 4 + i64::from(window % 4 != 0));
    let room = (window - reserve) * HANDOFF_BYTES_PER_TOKEN - input.reserved_bytes.unwrap_or(0).max(0);
    input.cap_bytes.unwrap_or(HANDOFF_BUDGET_BYTES).min(room).max(0)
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
    for item in items.iter().rev() {
        let Some(item) = item.as_activity().filter(|item| item.activity_kind == "context-window.updated") else { continue };
        if item.payload.get("usedTokens").and_then(Value::as_f64).is_none_or(|used| used < 0.0) {
            continue;
        }
        return item.payload.get("maxTokens").and_then(Value::as_f64).and_then(known_window);
    }
    None
}

fn same_model_selection(a: &ModelSelection, b: &ModelSelection) -> bool {
    let options = |selection: &ModelSelection| {
        let mut options = selection.options.clone().unwrap_or_default();
        options.sort_by(|x, y| rt::intl::locale_compare(&x.id, &y.id));
        options
    };
    a.model == b.model && options(a) == options(b)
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
    let target = input.target?;
    let entry = input.catalog.and_then(|catalog| catalog.iter().find(|model| model.slug == target.model));
    let listed = entry.and_then(|model| known_window(model.context_window? as f64));
    if listed.is_some() {
        return listed;
    }
    if !input.same_agent || !input.source.model_selection.is_some_and(|source| same_model_selection(source, target)) {
        return None;
    }
    latest_context_window_tokens(input.source.items)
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
    /// Exchanges whose words are not all held any more, and so not among `total`. `None`: none.
    pub lost_turns: Option<i64>,
    /// The transcript turn of the newest word left out (an omitted message, or the cut middle of a carried one), so `read_transcript`
    /// can page back from just after it. `None` when nothing was left out, or its turn is unknown.
    pub last_omitted_turn: Option<i64>,
}

/// The cost of carrying `text` as one message.
fn carry_cost(text: &str) -> i64 {
    utf8_byte_length(text) + MESSAGE_OVERHEAD_BYTES
}

/// The marker standing in a cut message for its middle ("[… 812 bytes …]", "[… ≈40 KB …]").
fn cut_marker(bytes: i64) -> String {
    let size = if bytes < 1024 { format!("{bytes} bytes") } else { format_handoff_bytes(bytes) };
    format!("\n[… {size} of this message omitted …]\n")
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
    let bytes = utf8_byte_length(text);
    if bytes <= max_bytes {
        return Some(HandoffCut { text: text.to_owned(), cut_bytes: 0 });
    }
    // The widest marker this text can need: fewer bytes cut never print more digits, except that under 1 KB the bytes are spelled out.
    let marker = utf8_byte_length(&cut_marker(bytes)).max(utf8_byte_length(&cut_marker(bytes.min(1023))));
    let room = max_bytes - marker;
    if room < MIN_CUT_TEXT_BYTES {
        return None;
    }
    let head = utf8_head(text, (room + 1) / 2);
    let tail = utf8_tail(text, room - utf8_byte_length(head));
    let cut_bytes = bytes - utf8_byte_length(head) - utf8_byte_length(tail);
    Some(HandoffCut { text: format!("{head}{}{tail}", cut_marker(cut_bytes)), cut_bytes })
}

/// How many runs of left-out messages `carried` (positions, any order) leaves among `count`.
fn count_spans(count: usize, carried: impl Iterator<Item = usize>) -> i64 {
    let mut kept: Vec<usize> = carried.collect();
    kept.sort_unstable();
    let mut spans = 0;
    let mut next = 0;
    for index in kept {
        if index > next {
            spans += 1;
        }
        next = index + 1;
    }
    if next < count { spans + 1 } else { spans }
}

/// Water-filling: each cost in full while an equal share of what is left covers it, the rest an equal share each, so a short anchor is
/// never cut to make room for a long one.
fn share_room(costs: &[i64], room: i64) -> Vec<i64> {
    let mut shares = vec![0; costs.len()];
    let mut order: Vec<usize> = (0..costs.len()).collect();
    order.sort_by_key(|&index| costs[index]);
    let mut left = room;
    for (position, &index) in order.iter().enumerate() {
        shares[index] = costs[index].min(left.div_euclid((order.len() - position) as i64));
        left -= shares[index];
    }
    shares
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
    let budget = budget_bytes.unwrap_or(HANDOFF_BUDGET_BYTES).max(0);
    let count = messages.len();
    let mut carried: HashMap<usize, HandoffCut> = HashMap::new();
    let mut used = 0;

    let first_user = messages.iter().position(|message| message.role == HandoffRole::User);
    let last_of = |role: HandoffRole| messages.iter().rposition(|message| message.role == role);
    let mut anchors: Vec<usize> = Vec::new();
    for index in [last_of(HandoffRole::User), last_of(HandoffRole::Assistant), first_user].into_iter().flatten() {
        if !anchors.contains(&index) {
            anchors.push(index);
        }
    }
    for kept in (1..=anchors.len()).rev() {
        let candidates = &anchors[..kept];
        let room = budget - count_spans(count, candidates.iter().copied()) * OMITTED_MARKER_BYTES;
        let costs: Vec<i64> = candidates.iter().map(|&index| carry_cost(&messages[index].text)).collect();
        let shares = share_room(&costs, room);
        let cut = |(&index, share): (&usize, i64)| cut_handoff_text(&messages[index].text, share - MESSAGE_OVERHEAD_BYTES);
        let Some(cuts) = candidates.iter().zip(shares).map(cut).collect::<Option<Vec<_>>>() else { continue };
        for (&index, cut) in candidates.iter().zip(cuts) {
            used += carry_cost(&cut.text);
            carried.insert(index, cut);
        }
        break;
    }

    // The newest history that fits, whole. Adding a message changes the runs left out by one at most: it splits a run (+1), shortens one
    // (0) or closes one (−1).
    let mut spans = count_spans(count, carried.keys().copied());
    for index in (0..count).rev() {
        if carried.contains_key(&index) {
            continue;
        }
        let before = index > 0 && !carried.contains_key(&(index - 1));
        let after = index < count - 1 && !carried.contains_key(&(index + 1));
        let next_spans = spans
            + match (before, after) {
                (true, true) => 1,
                (false, false) => -1,
                _ => 0,
            };
        let cost = carry_cost(&messages[index].text);
        if used + cost + next_spans * OMITTED_MARKER_BYTES > budget {
            continue;
        }
        carried.insert(index, HandoffCut { text: messages[index].text.clone(), cut_bytes: 0 });
        used += cost;
        spans = next_spans;
    }

    let first_request = first_user.is_some_and(|index| carried.contains_key(&index));
    let mut kept: Vec<CarriedHandoffMessage> = Vec::new();
    let mut omitted_spans: Vec<HandoffOmittedSpan> = Vec::new();
    let mut last_omitted_turn = None;
    let mut bytes = 0;
    let mut clipped_bytes = 0;
    let mut span_start: Option<usize> = None;
    let mut close_span = |span_start: &mut Option<usize>, end: usize| {
        if let Some(start) = span_start.take() {
            omitted_spans.push(HandoffOmittedSpan { start, end, from_turn: messages[start].turn, to_turn: messages[end - 1].turn });
        }
    };
    for (index, message) in messages.iter().enumerate() {
        let Some(pick) = carried.remove(&index) else {
            span_start.get_or_insert(index);
            last_omitted_turn = message.turn.or(last_omitted_turn);
            continue;
        };
        close_span(&mut span_start, index);
        bytes += utf8_byte_length(&pick.text);
        clipped_bytes += pick.cut_bytes;
        if pick.cut_bytes > 0 {
            last_omitted_turn = message.turn.or(last_omitted_turn);
        }
        let cut_bytes = (pick.cut_bytes > 0).then_some(pick.cut_bytes);
        kept.push(CarriedHandoffMessage { role: message.role, text: pick.text, turn: message.turn, index, cut_bytes });
    }
    close_span(&mut span_start, count);
    HandoffSelection {
        total: count as i64,
        omitted: (count - kept.len()) as i64,
        messages: kept,
        spans: omitted_spans,
        bytes,
        clipped_bytes,
        first_request,
        lost_turns: None,
        last_omitted_turn,
    }
}

/// What a handoff carried, as the fork's answer and its timeline row say it. An odd field reads as absent: TS only casts the host's answer.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForkHandoffSummary {
    /// Messages carried (cut ones count).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub carried: i64,
    /// Messages the fork point held.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub total: i64,
    /// UTF-8 bytes of the carried text.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub bytes: i64,
    /// Set when a message too long to fit was carried cut in the middle. `true` or absent.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub clipped: bool,
    /// Set when messages were left out but the original request is carried. `true` or absent.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "rt::serde_ext::is_false")]
    pub first_request: bool,
    /// Exchanges the host no longer held in full, which `total` does not count. Absent: none.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub lost_turns: Option<i64>,
}

/// The summary of a selection.
pub fn handoff_summary_of(selection: &HandoffSelection) -> ForkHandoffSummary {
    ForkHandoffSummary {
        carried: selection.messages.len() as i64,
        total: selection.total,
        bytes: selection.bytes,
        clipped: selection.clipped_bytes > 0,
        first_request: selection.first_request && selection.omitted > 0,
        lost_turns: selection.lost_turns,
    }
}

/// "2 earlier exchanges are no longer available in full": what a handoff says of evicted history.
pub fn lost_turns_text(count: i64) -> String {
    format!("{count} earlier exchange{} no longer available in full", if count == 1 { " is" } else { "s are" })
}

/// "" for one, "s" for any other count.
const fn plural(count: i64) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// The picker's line for a handoff: "Carries 23 of 41 messages (≈58 KB): the original request and the newest history that fits; the rest
/// stays readable." `more_older` (TS's absent is `false`): the client's window does not hold the oldest turns, so the total is a floor
/// ("41+").
pub fn describe_handoff_summary(summary: &ForkHandoffSummary, more_older: bool) -> String {
    let ForkHandoffSummary { carried, total: held, bytes, clipped, first_request, .. } = *summary;
    let total = format!("{held}{}", if more_older { "+" } else { "" });
    if held == 0 {
        return if more_older {
            "Carries the older messages that fit (not loaded here, so not counted); the rest stays readable."
        } else {
            "Nothing to carry over yet: the new chat starts fresh."
        }
        .to_owned();
    }
    if carried == 0 {
        return format!("None of the {total} messages fits this model's context window, so nothing is carried; the history stays readable.");
    }
    let size = format_handoff_bytes(bytes);
    let cut = if clipped { ", the longest cut in the middle to fit" } else { "" };
    if carried >= held && !more_older {
        let s = plural(held);
        return if clipped {
            format!("Carries all {held} message{s} ({size}){cut}.")
        } else {
            format!("Carries the whole conversation: {held} message{s} ({size}).")
        };
    }
    let which = if first_request { "the original request and the newest history that fits" } else { "the newest history that fits" };
    format!("Carries {carried} of {total} messages ({size}): {which}{cut}; the rest stays readable.")
}

// Rendering

/// The handoff block's delimiters: the host strips a replayed prompt's block by them.
pub const FORK_HANDOFF_OPEN_TAG: &str = "<forked-conversation>";
pub const FORK_HANDOFF_CLOSE_TAG: &str = "</forked-conversation>";

/// The source's own words with the delimiters spelled as entities: a message (or title) that quotes `</forked-conversation>` must not end
/// the block early, or the stripping of a replayed prompt would show the rest of the transcript as the user's message.
pub fn escape_fork_handoff_tags(text: &str) -> String {
    rt::re!(r"<(\/?)(forked-conversation)>", "gi").replace(text, "&lt;$1$2&gt;")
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
    let model = model_name.map_or("", str16::trim);
    if model.is_empty() {
        return agent_label.to_owned();
    }
    if model.to_lowercase().starts_with(&agent_label.to_lowercase()) { model.to_owned() } else { format!("{agent_label} · {model}") }
}

/// `git status --short` as a handoff section, within `max_bytes` (`None`: [`HANDOFF_GIT_STATUS_BYTES`]): the same words the workflow
/// handoff (`build_handoff_prompt`) uses, so both read the same.
pub fn git_status_section(status: &str, max_bytes: Option<i64>) -> String {
    let trimmed = str16::trim_end(status);
    let text = utf8_head(trimmed, max_bytes.unwrap_or(HANDOFF_GIT_STATUS_BYTES));
    let cut = if text.len() < trimmed.len() { " (cut)" } else { "" };
    format!("`git status --short` of the project{cut}:\n\n{}", if text.is_empty() { "(clean)" } else { text })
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
    let count = (span.end - span.start) as i64;
    let turns = match (span.from_turn, span.to_turn) {
        (Some(from), Some(to)) if from == to => format!(" (turn {from})"),
        (Some(from), Some(to)) => format!(" (turns {from}–{to})"),
        _ => String::new(),
    };
    format!("[… {count} message{} omitted{turns} …]", plural(count))
}

/// The selection's blocks in thread order: each carried message (`render`) and each omitted run's marker.
pub fn handoff_blocks(selection: &HandoffSelection, mut render: impl FnMut(&CarriedHandoffMessage) -> String) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut spans = selection.spans.iter().peekable();
    for message in &selection.messages {
        while let Some(span) = spans.next_if(|span| span.start < message.index) {
            blocks.push(omitted_span_marker(span));
        }
        blocks.push(render(message));
    }
    blocks.extend(spans.map(omitted_span_marker));
    blocks
}

/// The handoff's coverage line: how much of the conversation it carries, how, and what was no longer held.
fn coverage_line(selection: &HandoffSelection) -> String {
    let line = carried_line(selection);
    match selection.lost_turns {
        Some(lost) => format!("{line} {}, so the start of that conversation is missing here.", lost_turns_text(lost)),
        None => line,
    }
}

fn carried_line(selection: &HandoffSelection) -> String {
    let (total, omitted, carried) = (selection.total, selection.omitted, selection.messages.len());
    let size = format_handoff_bytes(selection.bytes);
    if total == 0 {
        return "No message of that chat could be carried over.".to_owned();
    }
    let s = plural(total);
    if carried == 0 {
        return format!("None of its {total} message{s} fits this session's handoff budget, so none is carried here.");
    }
    let cut = selection.messages.iter().filter(|message| message.cut_bytes.is_some()).count();
    let cut_note = match cut {
        0 => String::new(),
        1 => "; one message too long to carry whole is cut in the middle, marked where".to_owned(),
        _ => format!("; {cut} messages too long to carry whole are cut in the middle, marked where"),
    };
    if omitted == 0 {
        if selection.lost_turns.is_some() {
            return format!("This carries every message of that chat still held: {total} ({size}){cut_note}.");
        }
        return if cut == 0 {
            format!("This carries the whole conversation so far: {total} message{s} ({size}).")
        } else {
            format!("This carries all {total} message{s} of the conversation so far ({size}){cut_note}.")
        };
    }
    let which = if selection.first_request {
        ": the original request and the newest history that fits the handoff budget"
    } else {
        ": the newest history that fits the handoff budget"
    };
    let (are, were) = if omitted == 1 { ("is", "it was") } else { ("are", "they were") };
    format!(
        "This carries {carried} of {total} messages ({size}){which}; the {omitted} left out for length {are} marked where {were}{cut_note}."
    )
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
    let HandoffTranscriptInput { selection, source, target_label, git_status } = *input;
    let title = escape_fork_handoff_tags(str16::trim(&rt::re!(r"\s+", "g").replace(&source.title, " ")));
    let title = if title.is_empty() { "the original conversation" } else { &title };
    let source_label = escape_fork_handoff_tags(&source.label);
    let target_label = escape_fork_handoff_tags(target_label);
    let session_id = &source.session_id;
    // Page back from just after the newest word left out, so its whole turn is read.
    let before_turn = selection.last_omitted_turn.map(|turn| (turn + 1).max(2));
    let read_call = match before_turn {
        Some(before_turn) => json!({ "sessionId": session_id, "beforeTurn": before_turn, "turns": 20 }),
        None => json!({ "sessionId": session_id, "turns": 20 }),
    };
    let read_call = rt::json::stringify(&read_call);
    let partial = selection.omitted > 0 || selection.clipped_bytes > 0 || selection.lost_turns.is_some();
    let lines = [
        format!(
            "This conversation continues \"{title}\", a chat that ran on {source_label} (Orquester session {session_id}). \
             The user continued it here, in a new {target_label} session, from the point below: treat the transcript as what was said before \
             their next message and carry on from there. The assistant messages below were written in that chat, not by you in this session; \
             its tool calls, file reads and reasoning are not replayed, so re-read any file you need."
        ),
        coverage_line(selection),
        format!(
            "The full history of that chat{} stays readable: call the Orquester MCP tool `read_transcript` with {read_call} and page further \
             back with `beforeTurn` set to the result's `olderTurns` + 1.",
            if partial { ", the omitted part included," } else { ", tool calls included," }
        ),
    ];
    let blocks = handoff_blocks(selection, |message| {
        let text = escape_fork_handoff_tags(&message.text);
        match message.role {
            HandoffRole::User => format!("[User]\n{text}"),
            HandoffRole::Assistant => format!("[Assistant ({source_label})]\n{text}"),
        }
    });
    let mut out = vec![FORK_HANDOFF_OPEN_TAG.to_owned(), lines.join("\n")];
    if !blocks.is_empty() {
        out.extend([String::new(), blocks.join("\n\n")]);
    }
    if let Some(status) = git_status {
        out.extend([String::new(), git_status_section(&escape_fork_handoff_tags(status), None)]);
    }
    out.push(FORK_HANDOFF_CLOSE_TAG.to_owned());
    out.join("\n")
}

#[cfg(test)]
#[path = "handoff_test.rs"]
mod handoff_test;
