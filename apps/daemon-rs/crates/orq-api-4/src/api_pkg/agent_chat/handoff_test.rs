//! Port of packages/api/src/agent-chat/handoff.test.ts
//!
//! "Continue in another agent": the window-sized budget, the anchored selection (the original request and the newest messages, long
//! anchors cut in the middle, the newest history that fits), the fork point's cut, and the rendering.
use super::*;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadActivityItem, ThreadActivityTone, ThreadMessageItem, TurnState};

const OVERHEAD: i64 = 48;
const MARKER: i64 = 64;

fn message(id: &str, role: ThreadMessageRole, text: &str, turn_id: Option<&str>) -> ThreadMessageItem {
    ThreadMessageItem { turn_id: turn_id.map(str::to_owned), ..ThreadMessageItem::new(id, role, text, "2026-10-20T00:00:00.000Z") }
}

fn turn(turn_id: &str, user_message_id: &str, state: TurnState) -> Turn {
    Turn {
        started_at: Some("x".into()),
        completed_at: Some("x".into()),
        assistant_message_id: Some(format!("a-{turn_id}")),
        user_message_id: Some(user_message_id.into()),
        ..Turn::new(Some(turn_id.into()), state, "x")
    }
}

/// Three exchanges: u1/a1, u2/a2 (+ reasoning, + a subagent's words), u3/a3.
fn thread() -> (Vec<Turn>, Vec<ThreadItem>) {
    use ThreadMessageRole::{Assistant, Reasoning, User};
    let turns = vec![
        turn("t1", "u1", TurnState::Completed),
        turn("t2", "u2", TurnState::Completed),
        turn("t3", "u3", TurnState::Completed),
    ];
    let subagent =
        ThreadMessageItem { agent_id: Some("agent-1".into()), ..message("s2", Assistant, "a subagent's report", Some("t2")) };
    let items = vec![
        message("u1", User, "first question", None).into(),
        message("a-t1", Assistant, "first answer", Some("t1")).into(),
        message("u2", User, "second question", None).into(),
        message("r2", Reasoning, "thinking hard", Some("t2")).into(),
        subagent.into(),
        message("a-t2", Assistant, "second answer", Some("t2")).into(),
        message("u3", User, "third question", None).into(),
        message("a-t3", Assistant, "  third answer  ", Some("t3")).into(),
    ];
    (turns, items)
}

fn user(text: impl Into<String>, turn: i64) -> HandoffMessage {
    HandoffMessage { role: HandoffRole::User, text: text.into(), turn: Some(turn) }
}

fn assistant(text: impl Into<String>, turn: i64) -> HandoffMessage {
    HandoffMessage { role: HandoffRole::Assistant, text: text.into(), turn: Some(turn) }
}

fn texts(selection: &HandoffSelection) -> Vec<&str> {
    selection.messages.iter().map(|message| message.text.as_str()).collect()
}

/// The first character of each carried message.
fn initials(selection: &HandoffSelection) -> String {
    selection.messages.iter().filter_map(|message| message.text.chars().next()).collect()
}

fn span(start: usize, end: usize, from_turn: i64, to_turn: i64) -> HandoffOmittedSpan {
    HandoffOmittedSpan { start, end, from_turn: Some(from_turn), to_turn: Some(to_turn) }
}

// UTF-8 helpers

/// count bytes as UTF-8 does, and cut on character boundaries
#[test]
fn count_bytes_as_utf_8_does_and_cut_on_character_boundaries() {
    assert_eq!(utf8_byte_length("abc"), 3);
    assert_eq!(utf8_byte_length("é"), 2);
    assert_eq!(utf8_byte_length("€"), 3);
    assert_eq!(utf8_byte_length("😀"), 4);
    // A `&str` never holds a lone surrogate or half a pair: slicing one off its boundary would panic.
    for text in ["héllo wörld", "a😀b😀c", "€€€€"] {
        for max in 0..=utf8_byte_length(text) {
            let head = utf8_head(text, max);
            let tail = utf8_tail(text, max);
            assert!(utf8_byte_length(head) <= max && text.starts_with(head), "{text} head {max}");
            assert!(utf8_byte_length(tail) <= max && text.ends_with(tail), "{text} tail {max}");
            // The longest: one character more would be over.
            let next = text[head.len()..].chars().next().map_or(0, char::len_utf8);
            assert!(head == text || head.len() + next > max as usize, "{text} head {max} is the longest");
            let before = text[..text.len() - tail.len()].chars().next_back().map_or(0, char::len_utf8);
            assert!(tail == text || tail.len() + before > max as usize, "{text} tail {max} is the longest");
        }
    }
}

// handoffMessagesOf

/// keeps the main conversation's user and assistant words of the kept turns, in order
#[test]
fn keeps_the_main_conversation_s_user_and_assistant_words_of_the_kept_turns_in_order() {
    let (turns, items) = thread();
    assert_eq!(
        handoff_messages_of(&items, &started_turns(&turns)),
        [
            user("first question", 1),
            assistant("first answer", 1),
            user("second question", 2),
            assistant("second answer", 2),
            user("third question", 3),
            assistant("third answer", 3),
        ]
    );
}

// retainedTurnsForFork (fork at a message)

fn at(message_id: &str) -> ThreadForkTarget {
    ThreadForkTarget { message_id: Some(message_id.into()), ..Default::default() }
}

fn retained_ids<'a>(turns: &'a [Turn], items: &[ThreadItem], target: &ThreadForkTarget) -> Option<Vec<&'a str>> {
    retained_turns_for_fork(turns, items, target).map(|turns| turns.iter().map(|turn| turn.turn_id).collect())
}

/// a reply keeps its turn, a prompt only the turns before it, nothing named the settled ones
#[test]
fn a_reply_keeps_its_turn_a_prompt_only_the_turns_before_it_nothing_named_the_settled_ones() {
    let (mut turns, items) = thread();
    assert_eq!(retained_ids(&turns, &items, &at("a-t2")), Some(vec!["t1", "t2"]));
    assert_eq!(retained_ids(&turns, &items, &at("u2")), Some(vec!["t1"]));
    assert_eq!(retained_ids(&turns, &items, &ThreadForkTarget::default()), Some(vec!["t1", "t2", "t3"]));
    turns[2] = turn("t3", "u3", TurnState::Running);
    assert_eq!(retained_ids(&turns, &items, &ThreadForkTarget::default()), Some(vec!["t1", "t2"]));
}

/// falls back to the client's turn and role for a message out of the window, and gives up on an unknown turn
#[test]
fn falls_back_to_the_client_s_turn_and_role_for_a_message_out_of_the_window_and_gives_up_on_an_unknown_turn() {
    let (turns, items) = thread();
    let gone = |turn_id: &str, role| ThreadForkTarget { turn_id: Some(turn_id.into()), role: Some(role), ..at("gone") };
    assert_eq!(retained_ids(&turns, &items, &gone("t2", ThreadForkRole::User)), Some(vec!["t1"]));
    assert_eq!(retained_ids(&turns, &items, &gone("t9", ThreadForkRole::Assistant)), None);
}

/// only history up to the fork point reaches the handoff
#[test]
fn only_history_up_to_the_fork_point_reaches_the_handoff() {
    let (turns, items) = thread();
    let retained = retained_turns_for_fork(&turns, &items, &at("a-t2")).unwrap();
    let selection = select_handoff_messages(&handoff_messages_of(&items, &retained), None);
    assert_eq!(texts(&selection), ["first question", "first answer", "second question", "second answer"]);
    assert_eq!(selection.omitted, 0);
}

// describeHandoffSummary

/// never calls a fork a fresh start while older history is only not loaded
#[test]
fn never_calls_a_fork_a_fresh_start_while_older_history_is_only_not_loaded() {
    let unloaded = ForkHandoffSummary::default();
    assert_eq!(
        describe_handoff_summary(&unloaded, true),
        "Carries the older messages that fit (not loaded here, so not counted); the rest stays readable."
    );
    assert_eq!(describe_handoff_summary(&unloaded, false), "Nothing to carry over yet: the new chat starts fresh.");
}

// handoffBudgetBytes

fn budget(context_window: Option<f64>, reserved_bytes: Option<i64>, cap_bytes: Option<i64>) -> i64 {
    handoff_budget_bytes(HandoffBudgetInput { context_window, reserved_bytes, cap_bytes })
}

/// sizes the budget from a known window, less the reserve and what else the message carries
#[test]
fn sizes_the_budget_from_a_known_window_less_the_reserve_and_what_else_the_message_carries() {
    // 32k window: a 16k reserve (a quarter would be 8k) leaves 16 000 bytes at one byte a token.
    assert_eq!(budget(Some(32_000.0), None, None), 16_000);
    assert_eq!(budget(Some(32_000.0), Some(1_000), None), 15_000);
    // 80k window: a quarter (20k) is the reserve.
    assert_eq!(budget(Some(80_000.0), None, Some(1_000_000)), 60_000);
    // A large window is capped at the handoff ceiling.
    assert_eq!(budget(Some(1_000_000.0), None, None), 65_536);
    assert_eq!(budget(Some(1_000_000.0), None, Some(120_000)), 120_000);
}

/// assumes the documented fallback window when the target's is unknown
#[test]
fn assumes_the_documented_fallback_window_when_the_target_s_is_unknown() {
    for context_window in [None, Some(0.0), Some(-5.0), Some(f64::NAN), Some(f64::INFINITY)] {
        assert_eq!(budget(context_window, None, Some(1_000_000)), 96_000, "{context_window:?}");
        assert_eq!(budget(context_window, None, None), 65_536, "{context_window:?}");
    }
    assert_eq!(handoff_budget_bytes(HandoffBudgetInput::default()), 65_536);
}

/// leaves nothing in a tiny window, never a negative budget
#[test]
fn leaves_nothing_in_a_tiny_window_never_a_negative_budget() {
    assert_eq!(budget(Some(8_000.0), None, None), 0);
    assert_eq!(budget(Some(16_000.0), None, None), 0);
    assert_eq!(budget(Some(17_000.0), None, None), 1_000);
    assert_eq!(budget(Some(17_000.0), Some(5_000), None), 0);
}

/// reserves a continuation's own words and largest git section
#[test]
fn reserves_a_continuation_s_own_words_and_largest_git_section() {
    assert_eq!(continuation_budget_bytes(Some(32_000)), 5_760);
    assert_eq!(continuation_budget_bytes(None), 65_536);
}

// handoffContextWindow

fn reading(id: &str, payload: Value) -> ThreadItem {
    ThreadActivityItem::new(id, ThreadActivityTone::Info, "context-window.updated", payload, "x").into()
}

fn readings() -> Vec<ThreadItem> {
    vec![reading("c1", json!({ "usedTokens": 10, "maxTokens": 200_000 })), reading("c2", json!({ "usedTokens": "bad", "maxTokens": 1 }))]
}

fn selection(value: Value) -> ModelSelection {
    rt::json::from_value(value).unwrap()
}

fn catalog() -> Vec<ProviderModel> {
    rt::json::from_value(json!([
        { "slug": "local/qwen", "name": "Qwen", "capabilities": null, "contextWindow": 32_768 },
        { "slug": "gpt-5", "name": "GPT-5", "capabilities": null }
    ]))
    .unwrap()
}

fn opus() -> ModelSelection {
    selection(json!({ "model": "opus", "options": [{ "id": "effort", "value": "high" }, { "id": "thinking", "value": true }] }))
}

/// reads the newest usable context-window reading
#[test]
fn reads_the_newest_usable_context_window_reading() {
    let mut items = readings();
    assert_eq!(latest_context_window_tokens(&items), Some(200_000), "an unusable row is walked past");
    items.push(reading("c3", json!({ "usedTokens": 5 })));
    assert_eq!(latest_context_window_tokens(&items), None, "the newest reading names no window");
    assert_eq!(latest_context_window_tokens(&[]), None);
}

/// takes the target's catalogue window first
#[test]
fn takes_the_target_s_catalogue_window_first() {
    let (items, catalog, opus) = (readings(), catalog(), opus());
    let window = |target: Option<Value>| {
        let source = HandoffWindowSource { model_selection: Some(&opus), items: &items };
        let target = target.map(selection);
        handoff_context_window(&HandoffContextWindowInput { target: target.as_ref(), catalog: Some(&catalog), same_agent: false, source })
    };
    assert_eq!(window(Some(json!({ "model": "local/qwen" }))), Some(32_768));
    assert_eq!(window(Some(json!({ "model": "gpt-5" }))), None);
    assert_eq!(window(None), None);
}

/// uses the source's reading only for the very same agent, model and options
#[test]
fn uses_the_source_s_reading_only_for_the_very_same_agent_model_and_options() {
    let items = readings();
    let window = |target: &ModelSelection, catalog: Option<&[ProviderModel]>, same_agent: bool, source: &ModelSelection| {
        let source = HandoffWindowSource { model_selection: Some(source), items: &items };
        handoff_context_window(&HandoffContextWindowInput { target: Some(target), catalog, same_agent, source })
    };
    let reordered =
        selection(json!({ "model": "opus", "options": [{ "id": "thinking", "value": true }, { "id": "effort", "value": "high" }] }));
    let bare = selection(json!({ "model": "opus" }));
    let sonnet = selection(json!({ "model": "sonnet" }));
    assert_eq!(window(&reordered, Some(&[]), true, &opus()), Some(200_000));
    assert_eq!(window(&reordered, Some(&[]), false, &opus()), None, "another agent");
    assert_eq!(window(&bare, Some(&[]), true, &opus()), None, "other options");
    assert_eq!(window(&sonnet, None, true, &bare), None, "another model");
}

/// Every selection must fit its budget: carried text, per-message overhead and one marker per omitted run. (TS also checks for half a
/// surrogate pair, which no `String` can hold.)
fn assert_within_budget(selection: &HandoffSelection, budget: i64) {
    let cost = selection.messages.iter().map(|message| message.text.len() as i64 + OVERHEAD).sum::<i64>()
        + selection.spans.len() as i64 * MARKER;
    assert!(cost <= budget, "cost {cost} over budget {budget}");
    assert_eq!(selection.omitted, selection.spans.iter().map(|span| (span.end - span.start) as i64).sum::<i64>());
    assert_eq!(selection.messages.len() as i64 + selection.omitted, selection.total);
    assert!(selection.messages.is_sorted_by(|a, b| a.index < b.index), "chronological");
}

// selectHandoffMessages

fn four() -> Vec<HandoffMessage> {
    vec![user("a".repeat(100), 1), assistant("b".repeat(100), 1), user("c".repeat(100), 2), assistant("d".repeat(100), 2)]
}

/// takes everything that fits, in order
#[test]
fn takes_everything_that_fits_in_order() {
    let messages = four();
    let selection = select_handoff_messages(&messages, Some(10_000));
    assert_eq!(selection.omitted, 0);
    assert_eq!(selection.bytes, 400);
    assert_eq!(selection.clipped_bytes, 0);
    assert_eq!(selection.spans, []);
    let whole = |(index, message): (usize, &HandoffMessage)| {
        let HandoffMessage { role, text, turn } = message.clone();
        CarriedHandoffMessage { role, text, turn, index, cut_bytes: None }
    };
    assert_eq!(selection.messages, messages.iter().enumerate().map(whole).collect::<Vec<_>>());
    assert_eq!(selection.last_omitted_turn, None);
    assert_eq!(handoff_summary_of(&selection), ForkHandoffSummary { carried: 4, total: 4, bytes: 400, ..Default::default() });
}

/// keeps the original request with the newest messages, and marks the run between
#[test]
fn keeps_the_original_request_with_the_newest_messages_and_marks_the_run_between() {
    // Room for the three anchors whole and one omitted run, not a fourth message.
    let selection = select_handoff_messages(&four(), Some(3 * (100 + OVERHEAD) + MARKER));
    assert_eq!(initials(&selection), "acd");
    assert_eq!(selection.spans, [span(1, 2, 1, 1)]);
    assert_eq!(selection.omitted, 1);
    assert!(selection.first_request);
    assert_eq!(selection.last_omitted_turn, Some(1));
    assert_eq!(
        handoff_summary_of(&selection),
        ForkHandoffSummary { carried: 3, total: 4, bytes: 300, first_request: true, ..Default::default() }
    );
    assert!(selection.messages.iter().all(|kept| kept.text.len() == 100), "whole messages only");
}

/// fills with the newest history that fits, past a message too large to carry whole
#[test]
fn fills_with_the_newest_history_that_fits_past_a_message_too_large_to_carry_whole() {
    let history = [
        user("original", 1),
        assistant("small old", 1),
        user("x".repeat(5_000), 2),
        assistant("small", 2),
        user("newest", 3),
        assistant("reply", 3),
    ];
    let selection = select_handoff_messages(&history, Some(1_000));
    assert_eq!(texts(&selection), ["original", "small old", "small", "newest", "reply"]);
    assert_eq!(selection.spans, [span(2, 3, 2, 2)]);
    assert_eq!(selection.last_omitted_turn, Some(2));
    assert_within_budget(&selection, 1_000);
}

/// cuts a huge newest message in the middle, keeping its head and tail
#[test]
fn cuts_a_huge_newest_message_in_the_middle_keeping_its_head_and_tail() {
    let huge = [user("older", 3), assistant(format!("THE START {}THE END", "middle ".repeat(400)), 3)];
    let selection = select_handoff_messages(&huge, Some(800));
    assert_eq!(selection.messages.len(), 2, "the prompt is an anchor too");
    let reply = &selection.messages[1];
    assert!(reply.text.starts_with("THE START") && reply.text.ends_with("THE END"));
    assert!(reply.text.contains("\n[… ≈2 KB of this message omitted …]\n"), "{}", reply.text);
    assert_eq!(reply.cut_bytes, Some(selection.clipped_bytes));
    assert_eq!(selection.omitted, 0);
    assert_eq!(selection.last_omitted_turn, Some(3), "the cut middle is what read_transcript must page back to");
    assert_eq!(
        handoff_summary_of(&selection),
        ForkHandoffSummary { carried: 2, total: 2, bytes: selection.bytes, clipped: true, ..Default::default() }
    );
    assert_within_budget(&selection, 800);
}

/// cuts a huge original request with a marker rather than dropping it
#[test]
fn cuts_a_huge_original_request_with_a_marker_rather_than_dropping_it() {
    let history = [
        user(format!("GOAL: {}END OF SPEC", "spec ".repeat(20_000)), 1),
        assistant("Started.", 1),
        user("Keep going.", 2),
        assistant("Done.", 2),
    ];
    let selection = select_handoff_messages(&history, Some(4_000));
    let first = &selection.messages[0];
    assert_eq!(first.index, 0);
    assert!(first.text.starts_with("GOAL: ") && first.text.ends_with("END OF SPEC"));
    assert!(rt::re!(r"\[… ≈\d+ KB of this message omitted …\]").test(&first.text), "{}", first.text);
    assert_eq!(texts(&selection)[1..], ["Started.", "Keep going.", "Done."], "short messages are never cut for a long one");
    assert!(selection.first_request);
    assert_within_budget(&selection, 4_000);
}

/// shares a tight budget among long anchors, then drops the original request, then the reply
#[test]
fn shares_a_tight_budget_among_long_anchors_then_drops_the_original_request_then_the_reply() {
    let history = [user("f".repeat(10_000), 1), user("u".repeat(10_000), 2), assistant("a".repeat(10_000), 2)];
    let three = select_handoff_messages(&history, Some(3_000));
    assert_eq!(initials(&three), "fua");
    assert!(three.messages.iter().all(|message| message.cut_bytes.is_some()));
    assert_within_budget(&three, 3_000);
    let two = select_handoff_messages(&history, Some(800));
    assert_eq!(initials(&two), "ua", "the original request goes first");
    assert_within_budget(&two, 800);
    let one = select_handoff_messages(&history, Some(500));
    assert_eq!(initials(&one), "u", "then the newest reply");
    assert_within_budget(&one, 500);
    let none = select_handoff_messages(&history, Some(200));
    assert_eq!(none.messages, []);
    assert_eq!(none.spans, [span(0, 3, 1, 2)]);
    assert_eq!(none.last_omitted_turn, Some(2));
    assert_eq!(select_handoff_messages(&history, Some(0)).messages.len(), 0);
}

/// never splits a surrogate pair or a multi-byte character where it cuts
#[test]
fn never_splits_a_surrogate_pair_or_a_multi_byte_character_where_it_cuts() {
    for unit in ["😀", "é", "€", "a😀", "𝒳y"] {
        let history = [user(unit.repeat(3_000), 1), assistant(format!("{unit}b").repeat(2_000), 1)];
        for budget in [700, 701, 702, 703, 1_337, 2_000] {
            let selection = select_handoff_messages(&history, Some(budget));
            assert_within_budget(&selection, budget);
            assert_eq!(selection.messages.len(), 2, "{unit} {budget}");
        }
    }
}

/// an empty conversation carries nothing
#[test]
fn an_empty_conversation_carries_nothing() {
    let nothing = HandoffSelection {
        messages: vec![],
        spans: vec![],
        total: 0,
        omitted: 0,
        bytes: 0,
        clipped_bytes: 0,
        first_request: false,
        lost_turns: None,
        last_omitted_turn: None,
    };
    assert_eq!(select_handoff_messages(&[], None), nothing);
}

// cutHandoffText

/// keeps whole text that fits and refuses a cut too small to be worth carrying
#[test]
fn keeps_whole_text_that_fits_and_refuses_a_cut_too_small_to_be_worth_carrying() {
    assert_eq!(cut_handoff_text("short", 100), Some(HandoffCut { text: "short".into(), cut_bytes: 0 }));
    assert_eq!(cut_handoff_text(&"x".repeat(10_000), 200), None);
    let cut = cut_handoff_text(&"x".repeat(10_000), 1_000).unwrap();
    assert!(cut.text.len() <= 1_000);
    assert_eq!(cut.cut_bytes as usize + rt::re!(r"\n\[….*…\]\n").replace(&cut.text, "").len(), 10_000);
}

// renderHandoffTranscript

fn source() -> HandoffSource {
    HandoffSource { session_id: "parent-1".into(), title: "Fix the login".into(), label: "Claude Opus 4.1".into() }
}

fn history() -> Vec<HandoffMessage> {
    vec![
        user("Build the login page.", 1),
        assistant("o".repeat(400), 1),
        user("Add tests.", 2),
        assistant("Tests added.", 2),
        user("Now fix the CSS.", 3),
        assistant(format!("Fixed: {} done.", "x".repeat(1_000)), 3),
    ]
}

fn render(selection: &HandoffSelection, target_label: &str, git_status: Option<&str>) -> String {
    render_handoff_transcript(&HandoffTranscriptInput { selection, source: &source(), target_label, git_status })
}

/// renders kept messages and omitted runs in order with a recoverable history cursor
#[test]
fn renders_kept_messages_and_omitted_runs_in_order_with_a_recoverable_history_cursor() {
    let selection = select_handoff_messages(&history(), Some(900));
    let text = render(&selection, "Codex", Some(" M src/app.ts"));
    let pieces = [
        "[User]\nBuild the login page.".to_owned(),
        "[… 3 messages omitted (turns 1–2) …]".to_owned(),
        "[User]\nNow fix the CSS.".to_owned(),
        format!("[Assistant (Claude Opus 4.1)]\n{}", selection.messages.last().unwrap().text),
        " M src/app.ts".to_owned(),
    ];
    let mut previous = None;
    for piece in &pieces {
        let at = text.find(piece);
        assert!(at > previous, "missing or out-of-order transcript: {piece}");
        previous = at;
    }
    assert!(text.starts_with(FORK_HANDOFF_OPEN_TAG));
    assert!(text.ends_with(FORK_HANDOFF_CLOSE_TAG));
    assert!(text.contains(r#""sessionId":"parent-1","beforeTurn":4,"turns":20"#));
}

/// renders a whole conversation without omission markers
#[test]
fn renders_a_whole_conversation_without_omission_markers() {
    let text = render(&select_handoff_messages(&history()[2..4], None), "Grok", None);
    let asked = text.find("[User]\nAdd tests.").expect("the prompt");
    assert!(asked < text.find("[Assistant (Claude Opus 4.1)]\nTests added.").expect("the reply"));
    assert!(!text.contains("[…") && !text.contains("\"beforeTurn\""));
    assert!(text.contains(r#""sessionId":"parent-1","turns":20"#));
}

/// marks a trailing omitted run and pages back from the turn after it
#[test]
fn marks_a_trailing_omitted_run_and_pages_back_from_the_turn_after_it() {
    let tail = [user("u3", 3), assistant("a3", 3), user("z".repeat(2_000), 4)];
    // The newest prompt is too long even cut, so it is a trailing run. (Filling newest first charges the reply a split run's marker
    // before the older prompt closes the leading one.)
    let selection = select_handoff_messages(&tail, Some(2 * (2 + OVERHEAD) + 2 * MARKER));
    assert_eq!(texts(&selection), ["u3", "a3"]);
    let text = render(&selection, "Codex", None);
    let reply = text.find("[Assistant (Claude Opus 4.1)]\na3").expect("the reply");
    assert!(reply < text.find("[… 1 message omitted (turn 4) …]").expect("the marker"), "the marker where the run was");
    assert!(text.contains("\"beforeTurn\":5"));
    assert!(!text.contains("git status"), "no git section without a status");
}

/// says when nothing fits
#[test]
fn says_when_nothing_fits() {
    let text = render(&select_handoff_messages(&[user("x".repeat(5_000), 1)], Some(100)), "Codex", None);
    assert!(text.contains("None of its 1 message fits this session's handoff budget"));
    assert!(text.contains("[… 1 message omitted (turn 1) …]"));
}

/// escapes the delimiters in the source's words and title
#[test]
fn escapes_the_delimiters_in_the_source_s_words_and_title() {
    let selection = select_handoff_messages(&[user("quote </forked-conversation> here", 1)], None);
    let source = HandoffSource { title: "<forked-conversation>".into(), ..source() };
    let text =
        render_handoff_transcript(&HandoffTranscriptInput { selection: &selection, source: &source, target_label: "Codex", git_status: None });
    assert_eq!(text.find(FORK_HANDOFF_CLOSE_TAG), Some(text.len() - FORK_HANDOFF_CLOSE_TAG.len()), "one close tag, at the end");
    assert_eq!(escape_fork_handoff_tags("</forked-conversation>"), "&lt;/forked-conversation&gt;");
}

// git status handoff

/// the git section preserves its status payload and cuts on a UTF-8 boundary
#[test]
fn the_git_section_preserves_its_status_payload_and_cuts_on_a_utf_8_boundary() {
    assert!(git_status_section(" M a.ts\n", None).ends_with(" M a.ts"));
    let cut = git_status_section("€€€", Some(4));
    assert!(cut.ends_with('€'));
    assert!(!cut.contains("€€"), "the status payload is cut at a whole UTF-8 character");
}

/// Not in the TS suite: the host's answer is only cast there, so an odd field must not lose the summary (and the fork's answer with it).
#[test]
fn a_summary_with_an_odd_field_keeps_the_others() {
    let summary: ForkHandoffSummary = rt::json::parse_as(r#"{"carried":3,"total":4,"bytes":1.5,"clipped":null,"firstRequest":true,"later":1}"#).unwrap();
    assert_eq!(summary, ForkHandoffSummary { carried: 3, total: 4, first_request: true, ..Default::default() });
}
