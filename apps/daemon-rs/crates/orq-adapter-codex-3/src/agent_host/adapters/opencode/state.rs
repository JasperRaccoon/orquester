//! Port of apps/daemon/src/agent-host/adapters/opencode/state.ts
//!
//! Agent host: the per-thread OpenCode session state and its pure helpers (spec §4.5 OpenCode).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/OpenCodeAdapter.ts` (`OpenCodeSessionContext`,
//! `mergeOpenCodeAssistantText`, `accumulateOpenCodeStepUsage`, `takeOpenCodeTurnTokenUsage`).
//!
//! Everything here is synchronous and side-effect free so the normaliser (`normalize.rs`) can be replayed against a captured
//! fixture without a server.
//!
//! The state is a plain struct, its helpers take `&mut OpenCodeSessionState`; the session keeps it in a `RefCell` and never lends it
//! out over an await or a callback. What TS holds on to across awaits and compares by identity (`promptAdmission`,
//! `pendingIdleReconciliation`, `cancellation`), and the child agents, which the demux changes beside the state they live in, are
//! `Rc<RefCell<…>>`: `Rc::ptr_eq` is TS's `===`.
use super::protocol::{OpenCodeMessageRole, OpenCodePermissionRequest, OpenCodeQuestionRequest, OpenCodeSpan, OpenCodeTextPartType, OpenCodeTokens};
use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_13::api_pkg::agent_chat::{CanonicalItemType, RuntimeMode, RuntimeTaskStatus, RuntimeTaskUsage, TurnTokenUsage, TurnTokenUsageStatus};
use rt::{Regex, str16};
use serde_json::Value;
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

// --- Text parts ---

/// A text or reasoning part of a message, as far as its text went out.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenCodeTextPartState {
    pub id: String,
    pub message_id: String,
    pub r#type: OpenCodeTextPartType,
    pub time: Option<OpenCodeSpan>,
    /// The latest snapshot. `None` once a non-text PATCH cleared it.
    pub text: Option<String>,
    /// Everything already emitted as `content.delta`. Never cleared.
    pub emitted_text: Option<String>,
    pub completed: bool,
}

/// What [`merge_open_code_assistant_text`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergedAssistantText {
    pub latest_text: String,
    pub delta_to_emit: String,
}

/// Snapshot → delta. Keeps the **previous** text when the incoming text is a shorter prefix of it; the prefix length is
/// `previous`'s length when the latest starts with it, otherwise a real common-prefix length.
///
/// In 1.18.5 this is the *defensive* path, not the primary one: text arrives as an empty opening snapshot, then genuinely
/// incremental `message.part.delta {field:"text"}`, then a terminal full snapshot with `time.end` (fixtures README observation 4).
/// Because the delta branch writes **both** `emitted_text` and `text` before emitting, that closing snapshot yields no delta here.
pub fn merge_open_code_assistant_text(previous_text: Option<&str>, next_text: &str) -> MergedAssistantText {
    let previous = previous_text.unwrap_or("");
    let latest = if previous.len() > next_text.len() && previous.starts_with(next_text) { previous } else { next_text };
    let delta = match latest.strip_prefix(previous) {
        Some(delta) => Cow::Borrowed(delta),
        None => str16::slice_from(latest, common_prefix_length(previous, latest) as i64),
    };
    MergedAssistantText { latest_text: latest.to_owned(), delta_to_emit: delta.into_owned() }
}

/// In UTF-16 units.
fn common_prefix_length(left: &str, right: &str) -> usize {
    left.encode_utf16().zip(right.encode_utf16()).take_while(|(left, right)| left == right).count()
}

// --- Running command output ---

/// The head the `bash` tool puts on a command's running output once it passes the 30 000 characters it keeps: `"...\n\n"`, then the
/// last 30 000 (1.18.32's `ShellTool.run`, read from the source, not captured).
const OUTPUT_WINDOW_HEAD: &str = "...\n\n";

/// What [`advance_output_mark`] answers: the mark to keep, and what to show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdvancedOutputMark {
    pub mark: String,
    pub chunk: String,
}

/// Value → chunk, for a running command part's `state.metadata.output`, which restates ALL the output so far on every frame: what
/// `value` adds to what `mark` (the value last seen) already showed, and the mark to keep. Never text that was already shown; where
/// a value cannot prove what it adds, it adds nothing (fixtures README observation 28):
///
/// - `value` extends the mark (every running frame 1.18.5 was captured sending: fixtures 03, 04, 12): the appended text;
/// - `value` is a prefix of the mark, `""` included: nothing, and the mark stays: a snapshot never rewinds what went out;
/// - `value` carries the window head `"...\n\n"`: past 30 000 characters the tool keeps that head and the last 30 000, a window
///   that slides instead of growing. The mark re-bases on it, and what follows the window's longest overlap with the end of the mark
///   is new; a window keeping nothing of the mark is new whole, its head marking the gap;
/// - anything else re-bases the mark and adds nothing: without the head, an overlap proves nothing.
///
/// Repetitive output can overlap further than it really did, and then a repeat is lost, never shown twice.
pub fn advance_output_mark(mark: &str, value: &str) -> AdvancedOutputMark {
    let answer = |mark: &str, chunk: &str| AdvancedOutputMark { mark: mark.to_owned(), chunk: chunk.to_owned() };
    if let Some(chunk) = value.strip_prefix(mark) {
        return answer(value, chunk);
    }
    if mark.starts_with(value) {
        return answer(mark, "");
    }
    let Some(body) = value.strip_prefix(OUTPUT_WINDOW_HEAD) else { return answer(value, "") };
    let overlap = window_overlap(mark, body);
    answer(value, if overlap > 0 { &body[overlap..] } else { value })
}

/// How much of the stream's end [`final_output_remainder`] looks for, in UTF-16 units.
const FINAL_ANCHOR_CHARS: usize = 512;
/// The shortest end it anchors on. Below it (a line or two) the same text recurs in ordinary output by chance (`ok`, a prompt, a
/// blank line), so finding it proves nothing about where the stream ended.
const FINAL_ANCHOR_FLOOR: usize = 64;

/// The note 1.18.32's `ShellTool.run` opens a final output it cut with, by lines or bytes (read from the source, not captured):
/// `...output truncated...\n\nFull output saved to: <file>\n\n`.
fn final_output_cut_note() -> &'static Regex {
    rt::re!(r"^\.\.\.output truncated\.\.\.\n\nFull output saved to: ([^\n]+)\n\n")
}

/// The note 1.18.32's generic `Truncate.output` closes an output it cut with (read from the source, not captured): every tool but
/// the shell goes through it, each built-in one whose result does not say `metadata.truncated` itself and every MCP tool, and it
/// keeps the HEAD. The hint is one of two lines, by whether the agent may hand the file to the Task tool; an output whose first line
/// alone passes the byte limit keeps nothing before the note.
fn generic_output_cut_note() -> &'static Regex {
    rt::re!(concat!(
        r"\n\n\.\.\.\d+ (?:lines|bytes) truncated\.\.\.\n\n",
        r"The tool call succeeded but the output was truncated\. Full output saved to: [^\n]+\n",
        r"(?:Use Grep to search the full content or Read with offset/limit to view specific sections\.",
        r"|Use the Task tool to have explore agent process this file with Grep and Read \(with offset/limit\)\. ",
        r"Do NOT read the full file yourself - delegate to save context\.)$"
    ))
}

/// Whether a command's final `output` is one OpenCode cut, and so holds only part of it: the shell's own cut opens with a note and
/// keeps the END of the output; the generic cut every other tool goes through keeps the HEAD and closes with its note. Either way a
/// completion carrying it holds no whole output, and says so (`emitToolItem`).
pub fn is_cut_final_output(r#final: &str) -> bool {
    final_output_cut_note().test(r#final) || generic_output_cut_note().test(r#final)
}

/// What a command's final `output` holds past the stream a client was shown (`mark`, its last running value) for its completion to
/// append before it closes the call. 1.18.32's final output is not always that value (`ShellTool.run`, read from the source): a
/// command it stopped gains a `<shell_metadata>` note, an output past its limits is cut again behind a note naming the file that
/// holds all of it, and what a running frame the client never got carried shows only there.
///
/// - The final output extends the mark: the rest of it.
/// - Otherwise it was cut: what follows the LAST place it holds the mark's end (its last 512 characters, or all of a shorter mark)
///   is new. A mark shorter than 64 anchors nothing.
/// - Not found: nothing. The stream then stays as it was shown, and the completion's own output is what the row's data keeps.
///
/// A final output the tool cut opens with a note that sits before the stream's end and so is never in what follows it: its pointer
/// (where the whole output was saved) closes the remainder whichever way the rest went.
pub fn final_output_remainder(mark: &str, r#final: &str) -> String {
    if let Some(rest) = r#final.strip_prefix(mark) {
        return rest.to_owned();
    }
    let saved = final_output_cut_note().exec(r#final).and_then(|note| note.get(1));
    let pointer = saved.map(|saved| format!("\n\nFull output saved to: {saved}")).unwrap_or_default();
    if str16::len(mark) < FINAL_ANCHOR_FLOOR {
        return pointer;
    }
    format!("{}{pointer}", after_anchor(mark, r#final).unwrap_or(""))
}

/// What `final` holds after the last place it holds `mark`'s last [`FINAL_ANCHOR_CHARS`] units.
fn after_anchor<'a>(mark: &str, r#final: &'a str) -> Option<&'a str> {
    let cut = str16::len(mark).saturating_sub(FINAL_ANCHOR_CHARS);
    let mut from = str16::byte_index(mark, cut);
    // The cut may fall inside a surrogate pair: the anchor then opens with that character's second half.
    let half = str16::char_code_at(mark, cut).filter(|unit| (0xdc00..=0xdfff).contains(unit));
    if half.is_some() {
        from += '\u{10000}'.len_utf8();
    }
    let anchor = &mark[from..];
    let mut end = r#final.len();
    loop {
        let at = r#final[..end].rfind(anchor)?;
        let before = r#final[..at].chars().next_back().and_then(|before| before.encode_utf16(&mut [0; 2]).get(1).copied());
        if half.is_none() || half == before {
            return Some(&r#final[at + anchor.len()..]);
        }
        end = at + anchor.len() - anchor.chars().next_back().map_or(0, char::len_utf8);
    }
}

/// How many bytes of the window `body` the end of `mark` already showed.
///
/// The window is cut in UTF-16 units, so it may open with the second half of a surrogate pair, which reads as U+FFFD here: the mark
/// then holds the whole character where the overlap begins.
fn window_overlap(mark: &str, body: &str) -> usize {
    let whole = suffix_prefix_overlap(mark, body, |_| true);
    let Some(rest) = body.strip_prefix(char::REPLACEMENT_CHARACTER) else { return whole };
    let after_pair = |overlap: usize| mark[..mark.len() - overlap].chars().next_back().is_some_and(|before| before.len_utf16() == 2);
    match suffix_prefix_overlap(mark, rest, after_pair) {
        0 => whole,
        overlap => whole.max(body.len() - rest.len() + overlap),
    }
}

/// The length in bytes of the longest suffix of `left` that is a prefix of `right` and that `accept` takes, 0 for none, by
/// Knuth-Morris-Pratt: linear in the window whatever the output. TS first tries `lastIndexOf` on the mark's end, which answers the
/// same and is only faster in V8. An overlap starts and ends on a character of both, so the byte offset cuts none.
fn suffix_prefix_overlap(left: &str, right: &str, accept: impl Fn(usize) -> bool) -> usize {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    let size = left.len().min(right.len());
    if size == 0 {
        return 0;
    }
    // `border[i]`: the longest proper prefix of `right[..=i]` that is also its suffix.
    let mut border = vec![0usize; size];
    let mut length = 0;
    for index in 1..size {
        while length > 0 && right[index] != right[length] {
            length = border[length - 1];
        }
        if right[index] == right[length] {
            length += 1;
        }
        border[index] = length;
    }
    let mut matched = 0;
    for byte in &left[left.len() - size..] {
        while matched > 0 && (matched == size || *byte != right[matched]) {
            matched = border[matched - 1];
        }
        if *byte == right[matched] {
            matched += 1;
        }
    }
    while matched > 0 && !accept(matched) {
        matched = border[matched - 1];
    }
    matched
}

// --- Token usage ---

/// A `step-finish` part, as the accumulator counts it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenCodeStepUsage {
    pub id: String,
    pub tokens: OpenCodeTokens,
}

/// Whose turn an assistant message answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenCodeAssistantOwnership {
    Owned,
    Other,
    Unknown,
}

/// One turn's usage so far.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenCodeTurnTokenUsageAccumulator {
    pub part_ids: IndexSet<String>,
    /// The prompts whose replies' steps count as this turn's own: the ids the host minted for it (its prompt, each steer's) and every
    /// prompt the server wrote itself that the turn claimed (`claimReply` in `normalize.rs`: a background answer that woke the
    /// parent, the `continue` prompt an automatic compaction writes). Never a compaction's own prompt: its summary is no reply of the
    /// conversation, and stays off the meter.
    pub prompt_message_ids: IndexSet<String>,
    pub assistant_ownership_by_message_id: IndexMap<String, OpenCodeAssistantOwnership>,
    pub unresolved_steps_by_message_id: IndexMap<String, IndexMap<String, OpenCodeStepUsage>>,
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub cache_creation_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cost_usd: f64,
    pub complete: bool,
    pub has_subagents: bool,
}

/// A fresh accumulator: nothing counted, `complete` until something says otherwise.
pub fn make_turn_token_usage_accumulator() -> OpenCodeTurnTokenUsageAccumulator {
    OpenCodeTurnTokenUsageAccumulator {
        part_ids: IndexSet::new(),
        prompt_message_ids: IndexSet::new(),
        assistant_ownership_by_message_id: IndexMap::new(),
        unresolved_steps_by_message_id: IndexMap::new(),
        input_tokens: 0,
        cached_input_tokens: 0,
        cache_creation_tokens: 0,
        output_tokens: 0,
        reasoning_tokens: 0,
        cost_usd: 0.0,
        complete: true,
        has_subagents: false,
    }
}

/// `sum += count`; a count no sum can hold stops at the end of the range, where JS goes on in floats.
fn add(sum: &mut i64, count: i64) {
    *sum = sum.saturating_add(count);
}

/// `input + cache.read + cache.write` into input, `output + reasoning` into output (§4.5). `false` when this part was counted
/// already.
pub fn accumulate_step_usage(accumulator: &mut OpenCodeTurnTokenUsageAccumulator, part: &OpenCodeStepUsage, cost_usd: Option<f64>) -> bool {
    if !accumulator.part_ids.insert(part.id.clone()) {
        return false;
    }
    let tokens = &part.tokens;
    add(&mut accumulator.input_tokens, tokens.input_total());
    add(&mut accumulator.cached_input_tokens, tokens.cache.read);
    add(&mut accumulator.cache_creation_tokens, tokens.cache.write);
    add(&mut accumulator.output_tokens, tokens.output_total());
    add(&mut accumulator.reasoning_tokens, tokens.reasoning);
    if let Some(cost_usd) = cost_usd.filter(|cost_usd| cost_usd.is_finite()) {
        accumulator.cost_usd += cost_usd;
    }
    true
}

/// One step's own total: the size of the context that model call carried, and therefore the context meter's numerator (§7.6).
///
/// `tokens.total` is present on every step in 1.18.5 (fixtures README observation 23) and equals the parts summed; the sum is the
/// guard for a future step that omits it.
pub fn step_total_tokens(tokens: &OpenCodeTokens) -> i64 {
    if let Some(total) = tokens.total.filter(|total| *total > 0) {
        return total;
    }
    tokens.input_total().saturating_add(tokens.output_total()).max(0)
}

/// Takes the turn's accumulator out of the state. Settles `complete` only when the turn completed *and* every step resolved;
/// otherwise `partial`, or `unavailable` when no part carried tokens (§4.5).
pub fn take_turn_token_usage(state: &mut OpenCodeSessionState, complete: bool) -> TurnTokenUsage {
    let usage = state.turn_token_usage.take();
    let Some(usage) = usage.as_ref().filter(|usage| !usage.part_ids.is_empty()) else {
        let mut turn = TurnTokenUsage::new(TurnTokenUsageStatus::Unavailable, usage.is_some_and(|usage| usage.has_subagents));
        turn.origin = rt::Origin::ordered(&["usageStatus"]);
        return turn;
    };
    let settled = complete && usage.complete && usage.unresolved_steps_by_message_id.is_empty();
    let mut turn = TurnTokenUsage::complete(usage.input_tokens, usage.output_tokens, usage.has_subagents);
    turn.origin = rt::Origin::ordered(&["usageStatus"]);
    if !settled {
        turn.usage_status = TurnTokenUsageStatus::Partial;
    }
    turn.base.cached_input_tokens = Some(usage.cached_input_tokens);
    turn.base.cache_creation_tokens = Some(usage.cache_creation_tokens);
    turn.base.reasoning_tokens = Some(usage.output_tokens.min(usage.reasoning_tokens));
    turn
}

// --- Completion machines (§4.5 "Turn completion is three machines, not a flag") ---

/// An idle seen around a prompt's admission.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenCodeAdmissionIdle {
    pub turn_id: String,
    pub raw: Value,
}

/// Machine (3): `promptAsync` returned, but idle may arrive **before** it did. Fixtures README observation 5 catches this 30 ms
/// after submit in an ordinary two-turn capture: it is the common case, not an edge.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct OpenCodePromptAdmission {
    pub generation: i64,
    pub turn_id: String,
    /// The client-minted user message id; `prompt_async` answers 204 with no id.
    pub message_id: String,
    /// A `session.command` turn is bounded by the user-message receipt, not a submit cap.
    pub requires_message_receipt: bool,
    pub message_observed: bool,
    pub busy_observed: bool,
    pub accepted: bool,
    pub cancelled: bool,
    pub idle_status_confirmations: i64,
    pub idle_during_admission: Option<OpenCodeAdmissionIdle>,
    pub prior_idle: Option<OpenCodeAdmissionIdle>,
    pub prior_awaiting_busy: bool,
    pub recovery_raw: Option<Value>,
    pub recovering: bool,
}

/// Machine (2): reconcile a bare `idle` against `GET /session/status`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct OpenCodeIdleReconciliation {
    pub turn_id: String,
    pub prompt_generation: i64,
    pub raw: Value,
    pub warned: bool,
    pub dirty: bool,
    pub running: bool,
    pub cancelled: bool,
}

// --- Subagents (§7.6 roster) ---

/// [`OpenCodeChildAgent::survival_check`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenCodeSurvivalCheck {
    /// The server is being asked.
    Pending,
    /// It said the run is over.
    NotRunning,
}

/// One OpenCode child session, folded into the roster as a task.
///
/// T3 drops every child frame that is not a permission or a question. The captures show the child is fully observable (38 frames
/// across eight types in fixture 12), so the adapter routes them instead (`demuxChild` in `normalize.rs`). The task id and the agent
/// id are both the **child session id**: it is the only identifier every one of those frames carries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenCodeChildAgent {
    pub session_id: String,
    pub parent_session_id: String,
    /// `"list files (@explore subagent)"`: the child's own session title.
    pub title: Option<String>,
    /// The `task` tool's `description`, falling back to the title.
    pub description: String,
    /// The `subagent_type` the parent asked for (`explore`, `general`, …).
    pub role: Option<String>,
    /// `"<providerID>/<modelID>"`, from the parent tool part's metadata.
    pub model: Option<String>,
    /// The parent `task` call that launched the child's CURRENT run: a `task_id` resume relaunches it under a new one
    /// (`linkChildFromTaskPart`).
    pub tool_use_id: Option<String>,
    /// Every `task` call that has named this child: its launches, and calls it was handed while it worked. A later frame of any of
    /// them is stale: only a call never seen before can relaunch the child.
    pub seen_call_ids: Option<IndexSet<String>>,
    /// Set when this child was itself launched from another child.
    pub parent_agent_id: Option<String>,
    /// What the launching `task` part asked the CURRENT run to do (its `input.prompt`, verbatim, on its `running` frame and later),
    /// held until the run's start carries it, once (`emitTaskStarted`): the top of the agent's drill-in (§7.6). A run that started
    /// before any part named it (`opencode-child:<session id>`) carries none, since a start row is never rewritten. Cleared by a
    /// relaunch, whose own part gives its own.
    pub prompt: Option<String>,
    pub last_tool_name: Option<String>,
    pub last_status: Option<RuntimeTaskStatus>,
    pub started: bool,
    pub completed: bool,
    /// The child's own `session.idle` ended the current run with no result: the parent's `task` part that settles right after it
    /// carries the answer (fixture 12, lines 179-180), and gives it to this run's end once (`linkChildFromTaskPart`); or, for a run
    /// in the background, the answer the tool injects into the parent (`takeBackgroundResult`). Cleared by that, and by a relaunch.
    pub result_pending: bool,
    /// A background run's answer that reached the parent before the child's own `session.idle` ended the run: that end carries it.
    /// Cleared by a relaunch.
    pub pending_result: Option<String>,
    /// The current run's launching part answered in the BACKGROUND (`metadata.background`): only such a run takes an answer the tool
    /// injects into its parent (`takeBackgroundResult`): a foreground run's answer is its part's, and an injected one is an earlier
    /// run's, late. And only such a run, with every run inside it, outlives a turn that fails on its own (`closeLiveChildAgents`).
    /// Cleared by a relaunch.
    pub answers_in_background: bool,
    /// The run's end was the adapter's judgement, not the child's own word: its own close (`closeLiveChildAgents`: a Stop, a failed
    /// admission's abort, a failed turn) or its launching call cut by an abort (`metadata.interrupted` on the `task` part). A report
    /// that the run goes on may relaunch it (`reportChildRun`). Cleared by that relaunch and by the provider's.
    pub ended_by_adapter: bool,
    /// The server is being asked whether a run the adapter ended still runs, or said it does not (its last frames, reaching the
    /// stream late, ask nothing more: only a `busy` asks again). The child's own idle clears it, voiding a check still in flight;
    /// each check is numbered (`survival_check_id`), so one that answers after a newer began is void too.
    pub survival_check: Option<OpenCodeSurvivalCheck>,
    pub survival_check_id: Option<i64>,
    /// The launch id the adapter gives the run's rows in place of the provider's call: `opencode-revive:<callID>:<n>` for the `n`th
    /// relaunch (`revivals`) of a run the adapter ended itself, on the server's word that it runs (`settleChildSurvival`): a changed
    /// `toolUseId` on `task.started` is what reopens the roster's terminal row. `tool_use_id` stays the provider's launching call.
    /// Cleared by a provider relaunch, whose rows name its own new call. (A child no `task` part has named yet starts under
    /// `opencode-child:<session id>`, on that start alone.)
    pub launch_id: Option<String>,
    pub revivals: Option<i64>,
    /// The launch the run's start row named, as the adapter wrote it: the provider's call, a relaunch's id, or
    /// `opencode-child:<session id>` for a child no part had named yet. Every start this adapter writes names one, so the seed
    /// `settleChildSurvival` would write for a run whose start named none is defensive.
    pub start_launch_id: Option<String>,
    /// The child's calls still open (a `pending` or `running` frame and no terminal one yet) keyed by call id, each as its newest row
    /// was written. Only a rewind reads it (`closeChildWorkLeftBehind` in `normalize.rs`): once the thread is on the fork, the
    /// child's frames are a foreign session's and are dropped, so the ones that would close these never land. The newest
    /// [`OPEN_CALLS_PER_CHILD_MAX`].
    pub open_calls: Option<IndexMap<String, OpenCodeOpenCall>>,
    /// Every `step-finish` of the child's own messages, by part id (a part is restated as it settles): the roster's usage, summed as
    /// the parent's turn sums its own steps, never the parent's meter.
    pub step_tokens: Option<IndexMap<String, OpenCodeTokens>>,
    /// The calls the child has finished, by call id: the roster's `toolUses`.
    pub finished_calls: Option<IndexSet<String>>,
}

/// A child's usage for the roster, from its steps and its finished calls; `None` before its first step.
pub fn child_agent_usage(agent: &OpenCodeChildAgent) -> Option<RuntimeTaskUsage> {
    let steps = agent.step_tokens.as_ref().filter(|steps| !steps.is_empty())?;
    let (mut total_tokens, mut input_tokens, mut cached_input_tokens, mut output_tokens, mut reasoning_output_tokens) = (0, 0, 0, 0, 0);
    for tokens in steps.values() {
        let (input, output) = (tokens.input_total(), tokens.output_total());
        add(&mut total_tokens, tokens.total.unwrap_or(input.saturating_add(output)));
        add(&mut input_tokens, input);
        add(&mut cached_input_tokens, tokens.cache.read);
        add(&mut output_tokens, output);
        add(&mut reasoning_output_tokens, tokens.reasoning);
    }
    Some(RuntimeTaskUsage {
        total_tokens,
        input_tokens: Some(input_tokens),
        cached_input_tokens: Some(cached_input_tokens),
        output_tokens: Some(output_tokens),
        reasoning_output_tokens: Some(reasoning_output_tokens),
        tool_uses: agent.finished_calls.as_ref().map(|calls| calls.len() as i64),
        duration_ms: None,
    })
}

/// How many open calls a child's record keeps ([`OpenCodeChildAgent::open_calls`]).
pub const OPEN_CALLS_PER_CHILD_MAX: usize = 64;

/// A child's call still open, as its newest row named it: what its closing row repeats.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenCodeOpenCall {
    pub tool: String,
    pub item_type: CanonicalItemType,
    pub title: String,
    /// Every turn its rows rode (`None`: no turn), the newest last. The timeline keys a call's row by its turn, so its closing row
    /// rides the newest of these a rewind keeps, never a turn the rewind removes: the host's revert drops that turn's rows, and a
    /// closer there would survive, if it landed after the revert, only as a lone failed row.
    pub turns: Vec<Option<String>>,
}

/// A running command part's `state.metadata.output` as last seen (what its `command_output` chunks already showed) and the message
/// holding the part, so a removed message drops its parts' marks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenCodeOutputMark {
    pub message_id: String,
    pub value: String,
}

/// A Stop whose abort is under way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenCodeCancellation {
    /// `None` is a session-wide stop rather than one turn's interrupt.
    pub turn_id: Option<String>,
    /// The turn's idle came while the abort was pending (`onIdle` in `session.rs` defers it to the Stop): the stream has said the run
    /// is over, so an abort whose own request then fails still ends the turn as a Stop does.
    pub deferred_idle: bool,
}

// --- The session state ---

/// One thread's OpenCode session. Made by [`create_session_state`].
#[derive(Debug)]
pub struct OpenCodeSessionState {
    pub thread_id: String,
    /// The upstream `ses_…` id. Re-pointed by a cwd fork and by a rollback fork.
    pub open_code_session_id: String,
    pub directory: String,
    pub runtime_mode: RuntimeMode,

    /// The parent plus every descendant session id seen so far.
    pub related_session_ids: IndexSet<String>,
    /// Every child session folded into the roster, keyed by its session id.
    pub child_agents: IndexMap<String, Rc<RefCell<OpenCodeChildAgent>>>,

    pub active_turn_id: Option<String>,
    /// The prompts whose replies a turn owns: every message the host sent (`sendTurn`: a turn's prompt and each steer's), every prompt
    /// the server wrote itself that a turn claimed when its reply began (`claimReply` in `normalize.rs`), and every prompt a rewind's
    /// fork copied (`rollbackThread`: the past, under new ids). A reply to any other prompt, beginning while no turn runs, is one the
    /// host never started (the parent woken by a background `task` call's answer) and opens a turn of its own. Bounded
    /// ([`claim_prompt`]).
    pub claimed_prompt_ids: IndexSet<String>,
    /// The thread's own session is running: a `busy` (or `retry`) status since its last `idle`; 1.18.32's `SessionPrompt.run` sets it
    /// at the top of every loop iteration, before it writes a reply. A reply the host never started opens a turn only on that
    /// evidence (`claimReply`): with no run behind it no `idle` would ever settle the turn, and `turn.started` alone never arms the
    /// watchdog, so it would hold a deploy's drain until the user acted. Cleared by `idle` and `session.idle`, and by a reconnect,
    /// after which nothing seen before is evidence.
    pub parent_busy: bool,
    /// The host's own `/compact` is running: `compact()` in `session.rs` holds it up across its `summarize` request, which answers
    /// only once the compaction's run has ended. Its summary is no reply, and opens no turn (`claimReply`). A summary written while it
    /// is down and no turn runs is a run's own compaction, and opens the woken turn.
    pub host_compacting: bool,
    pub active_agent: Option<String>,
    pub active_variant: Option<String>,
    /// An interrupt is under way: a Stop from its first settle to its end, a failed admission's abort. What reaches the thread
    /// meanwhile may come from a run the abort is about to end, so a request is held until it is over (`holdsRequests` in
    /// `normalize.rs`). Set by `session.rs`'s `asInterrupt`.
    pub interrupting: bool,
    pub interrupted_turn_id: Option<String>,
    /// The turn a Stop failed to end: its `POST …/abort` failed before the stream said the run was over, so the turn is still the
    /// thread's. A Stop of the turn already interrupted is otherwise nothing (`interruptTurn`); this one may be tried again, and the
    /// run's end, when the stream or the server says so (its idle; Machine 2's status poll), ends the turn as the Stop would have
    /// (`endFailedStopTurn`). A steer into the turn takes it back, which ends the interruption (`sendTurn`). Cleared when an interrupt
    /// begins, when the turn so ends and when the interruption ends.
    pub failed_stop_turn_id: Option<String>,
    pub reconcile_idle_status: bool,
    pub awaiting_busy_after_interruption: bool,
    /// The parent has said idle since the latest interrupt began: the run it interrupted is over (1.18.32 publishes a cancelled run's
    /// idle only once its fiber has ended, after everything that run wrote), so a `busy` from here on is a new run's, and ends the
    /// interruption (`endInterruptionAtNewRun` in `normalize.rs`). Reset when an interrupt begins and when one ends.
    pub idle_after_interrupt: bool,
    /// The interruption ended at the `busy` of a run the provider started, no host turn active (`endInterruptionAtNewRun`), and that
    /// run may yet be one the abort cancels: the stream can deliver its `busy` before the abort's own answer, after an idle that was
    /// not the stopped run's. Its `MessageAbortedError` is then an echo of that abort, not the provider's failure: dropped once, until
    /// the parent's next idle. A host turn's `busy` never arms it: that run began after the abort (`sendTurn` waits for it).
    pub abort_echo_expected: bool,
    pub prompt_generation: i64,
    pub prompt_admission: Option<Rc<RefCell<OpenCodePromptAdmission>>>,
    pub pending_idle_reconciliation: Option<Rc<RefCell<OpenCodeIdleReconciliation>>>,
    pub cancellation: Option<Rc<RefCell<OpenCodeCancellation>>>,

    pub text_parts_by_message_id: IndexMap<String, IndexMap<String, OpenCodeTextPartState>>,
    pub message_role_by_id: IndexMap<String, OpenCodeMessageRole>,
    /// A running command part's `state.metadata.output` as last seen, by part id: the high-water mark its `command_output` chunks are
    /// cut against (`emitCommandOutput`). Dropped when the part settles or is removed, or its message is; bounded, least recently
    /// written first, for a part whose settle never reached the demux.
    pub output_marks: IndexMap<String, OpenCodeOutputMark>,
    pub turn_token_usage: Option<OpenCodeTurnTokenUsageAccumulator>,

    /// The thread model's `limit.context` from the server's provider catalogue. `None` for a model the catalogue does not describe,
    /// in which case the meter degrades to a bare count rather than inventing a denominator (§7.6).
    pub context_max_tokens: Option<i64>,
    /// Every owned `step-finish` total, summed across the thread: §7.6's "total processed". Deliberately NOT reset with the per-turn
    /// accumulator, and never fed by a child session's steps: those are a different session's spend.
    pub processed_tokens: i64,

    pub pending_permissions: IndexMap<String, OpenCodePermissionRequest>,
    pub pending_questions: IndexMap<String, OpenCodeQuestionRequest>,
    pub resolved_request_ids: IndexSet<String>,
    pub emitted_terminal_request_ids: IndexSet<String>,
    pub auto_replied_request_ids: IndexSet<String>,
    /// Requests that reached the thread while an interrupt was ending its runs, or after one before any run has said `busy`: shown, or
    /// answered, only once the server has said whether their asker still waits (`holdsRequests` in `normalize.rs`, `judgeHeldRequest`
    /// in `session.rs`). A request answered elsewhere meanwhile leaves the set with no row: it never had a card.
    pub held_request_ids: IndexSet<String>,
    /// Child-session request ids awaiting an ancestry probe.
    pub request_relation_retries: IndexSet<String>,

    /// Last `session.error` text for the active turn. A single bad model produces **three** frames, two with a full bun stack trace
    /// (fixtures README observation 13): consecutive duplicates are collapsed.
    pub last_session_error_message: Option<String>,
    /// The last title mirrored onto the thread. `session.updated` re-states it on every recompute, so only a genuine change becomes
    /// `thread.metadata.updated`.
    pub last_emitted_title: Option<String>,
    pub stopped: bool,
}

/// What [`create_session_state`] starts from.
#[derive(Clone, Debug)]
pub struct CreateSessionStateInput {
    pub thread_id: String,
    pub open_code_session_id: String,
    pub directory: String,
    pub runtime_mode: RuntimeMode,
    pub context_max_tokens: Option<i64>,
}

/// A session's state before its first turn: the upstream session is its only related one.
pub fn create_session_state(input: CreateSessionStateInput) -> OpenCodeSessionState {
    let CreateSessionStateInput { thread_id, open_code_session_id, directory, runtime_mode, context_max_tokens } = input;
    OpenCodeSessionState {
        thread_id,
        related_session_ids: IndexSet::from([open_code_session_id.clone()]),
        open_code_session_id,
        directory,
        runtime_mode,
        context_max_tokens,
        processed_tokens: 0,
        child_agents: IndexMap::new(),
        active_turn_id: None,
        claimed_prompt_ids: IndexSet::new(),
        parent_busy: false,
        host_compacting: false,
        active_agent: None,
        active_variant: None,
        interrupting: false,
        interrupted_turn_id: None,
        failed_stop_turn_id: None,
        reconcile_idle_status: false,
        awaiting_busy_after_interruption: false,
        idle_after_interrupt: false,
        abort_echo_expected: false,
        prompt_generation: 0,
        prompt_admission: None,
        pending_idle_reconciliation: None,
        cancellation: None,
        text_parts_by_message_id: IndexMap::new(),
        message_role_by_id: IndexMap::new(),
        output_marks: IndexMap::new(),
        turn_token_usage: None,
        pending_permissions: IndexMap::new(),
        pending_questions: IndexMap::new(),
        resolved_request_ids: IndexSet::new(),
        emitted_terminal_request_ids: IndexSet::new(),
        auto_replied_request_ids: IndexSet::new(),
        held_request_ids: IndexSet::new(),
        request_relation_retries: IndexSet::new(),
        last_session_error_message: None,
        last_emitted_title: None,
        stopped: false,
    }
}

/// Re-point the state at a forked upstream session (cwd change or rollback).
pub fn repoint_session(state: &mut OpenCodeSessionState, session_id: &str) {
    state.open_code_session_id = session_id.to_owned();
    state.related_session_ids.clear();
    state.related_session_ids.insert(session_id.to_owned());
    state.child_agents.clear();
    state.message_role_by_id.clear();
    state.text_parts_by_message_id.clear();
    state.output_marks.clear();
    state.turn_token_usage = None;
    state.active_turn_id = None;
    // A fork re-mints every message id (fixtures README observation 17): no prompt the source session held is named in this one, and
    // no run of the source is the fork's.
    state.claimed_prompt_ids.clear();
    state.parent_busy = false;
    end_interruption(state);
    state.abort_echo_expected = false;
    state.pending_idle_reconciliation = None;
    state.last_session_error_message = None;
    state.last_emitted_title = None;
}

/// An interrupt and its leftovers are over: a later turn settled (`endInterruptionBefore` in `session.rs`), a new run said `busy`
/// after the stopped run's idle (`endInterruptionAtNewRun` in `normalize.rs`), or the thread moved to a fork. Nothing the stream
/// sends is dropped or held for it any more.
pub fn end_interruption(state: &mut OpenCodeSessionState) {
    state.interrupted_turn_id = None;
    state.failed_stop_turn_id = None;
    state.reconcile_idle_status = false;
    state.awaiting_busy_after_interruption = false;
    state.idle_after_interrupt = false;
}

/// Open turn `turn_id`: a new prompt generation (so no completion machine armed for an earlier turn can settle this one), a fresh
/// usage accumulator, no `session.error` carried over, and, after a Stop, the wait for the new run's first `busy`. The one setup both
/// ways a turn opens share, so they cannot drift: the host's own prompt (`sendTurn` in `session.rs`) and a reply the server started on
/// its own (`claimReply` in `normalize.rs`). Returns the generation.
pub fn open_turn(state: &mut OpenCodeSessionState, turn_id: &str) -> i64 {
    state.prompt_generation += 1;
    state.active_turn_id = Some(turn_id.to_owned());
    state.turn_token_usage = Some(make_turn_token_usage_accumulator());
    state.last_session_error_message = None;
    state.awaiting_busy_after_interruption = state.interrupted_turn_id.is_some();
    state.prompt_generation
}

/// How many prompts [`OpenCodeSessionState::claimed_prompt_ids`] keeps.
const CLAIMED_PROMPTS_CAP: usize = 256;

/// Record that a turn owns the replies to `prompt_id`. The newest 256 are remembered: a reply names the prompt it answers as it
/// begins (the newest user message of its run), so only recent prompts are ever named.
pub fn claim_prompt(state: &mut OpenCodeSessionState, prompt_id: &str) {
    state.claimed_prompt_ids.shift_remove(prompt_id);
    state.claimed_prompt_ids.insert(prompt_id.to_owned());
    while state.claimed_prompt_ids.len() > CLAIMED_PROMPTS_CAP {
        state.claimed_prompt_ids.shift_remove_index(0);
    }
}

/// Record a child session of this thread. A child seen during a live turn means that turn used subagents, whether the relation came
/// from `session.created` or from a later ancestry lookup after a reconnect.
pub fn add_related_session(state: &mut OpenCodeSessionState, session_id: &str) {
    if state.related_session_ids.len() < 512 {
        state.related_session_ids.insert(session_id.to_owned());
    }
    if let (Some(_), Some(usage)) = (&state.active_turn_id, &mut state.turn_token_usage) {
        usage.has_subagents = true;
    }
}

/// The role of the message a part belongs to; `None` while it is still unseen.
pub fn message_role_for_part(state: &OpenCodeSessionState, message_id: &str) -> Option<OpenCodeMessageRole> {
    state.message_role_by_id.get(message_id).copied()
}

#[cfg(test)]
#[path = "state_test.rs"]
mod state_test;
