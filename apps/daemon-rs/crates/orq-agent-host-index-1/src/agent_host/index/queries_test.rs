//! Port of apps/daemon/src/agent-host/index/queries.test.ts
//!
//! The index's reads (design 2026-09-23 §C "History page", "Search"): paging by cursor and by turn, the rewind gate, search that can never
//! be a query syntax error, and the thread's own prompts (the right rail's History).
use super::super::testing::{
    ActivityInput, CompactionOwnerOn, Draft, LiveTurnInput, TestLog, checkpoint, compaction, created, created_in, delta, done, legacy_compaction,
    live_turn, replayed_turn, reverted, session, stamp_at, subagent_compaction, test_logger, turn_start, user_message, user_message_of,
};
use super::super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadMessageRole::Assistant;
use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadSessionStatus::{Ready, Running};
use orq_api_agent_chat_13::api_pkg::agent_chat::{CompactionMarkerState, DomainEventBody, build_plan_implementation_prompt};
use rt::base64;
use rt::testing::{TempDir, temp_dir};
use serde_json::{Value, json};
use std::collections::HashMap;

/// A list of drafts; `..drafts` spreads.
macro_rules! drafts {
    (@ $list:ident) => {};
    (@ $list:ident ..$more:expr $(, $($rest:tt)*)?) => { $list.extend($more); $(drafts!(@ $list $($rest)*);)? };
    (@ $list:ident $one:expr $(, $($rest:tt)*)?) => { $list.push($one); $(drafts!(@ $list $($rest)*);)? };
    ($($rest:tt)*) => {{
        let mut list: Vec<Draft> = Vec::new();
        drafts!(@ list $($rest)*);
        list
    }};
}

struct Fixture {
    file_path: String,
    index: Rc<dyn ThreadIndex>,
    _dir: TempDir,
}
impl std::ops::Deref for Fixture {
    type Target = dyn ThreadIndex;
    fn deref(&self) -> &Self::Target {
        &*self.index
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.index.close();
    }
}
impl Fixture {
    fn new() -> Self {
        let dir = temp_dir("orq-index-");
        let file_path = dir.join("index.sqlite");
        let index = create_thread_index(ThreadIndexOptions { file_path: file_path.clone(), logger: test_logger(), clock: None });
        Self { file_path, index, _dir: dir }
    }
    /// `index.observe({ threadId, ...meta, ...log.append(...drafts) })`.
    fn append(&self, log: &TestLog, drafts: Vec<Draft>, project_path: &str, title: &str) {
        let batch = log.append(drafts);
        self.observe(ObserveInput {
            meta: IndexedThreadMeta { thread_id: log.thread_id.clone(), project_path: project_path.into(), title: title.into() },
            events: batch.events,
            positions: batch.positions,
        });
    }
    async fn indexed(&self, log: &TestLog, drafts: Vec<Draft>) {
        self.indexed_as(log, drafts, "/w/p", "Thread").await;
    }
    async fn indexed_as(&self, log: &TestLog, drafts: Vec<Draft>, project_path: &str, title: &str) {
        self.append(log, drafts, project_path, title);
        self.drain().await;
    }
    #[track_caller]
    fn turn(&self, thread_id: &str, ordinal: i64) -> IndexedTurn {
        self.turn_by_ordinal(thread_id, ordinal).unwrap()
    }
    /// A newest page, or the one before `before_turn`.
    fn turns(&self, thread_id: &str, before_turn: Option<&IndexedTurn>, limit: i64) -> Vec<IndexedTurn> {
        self.turns_before(thread_id, TurnsBeforeInput { before: None, before_turn: before_turn.cloned(), limit })
    }
    fn found(&self, q: &str, limit: f64, project_path: Option<&str>) -> Vec<ThreadSearchHit> {
        self.search(SearchInput { q: q.into(), limit, project_path: project_path.map(str::to_owned) })
    }
    fn rewindable_turns(&self, thread_id: &str, ordinals: impl IntoIterator<Item = i64>) -> Vec<bool> {
        ordinals.into_iter().map(|n| self.rewindable(thread_id, &self.turn(thread_id, n))).collect()
    }
    #[track_caller]
    fn page(&self, thread_id: &str, limit: f64, before: Option<&str>) -> IndexedPromptsPage {
        self.prompts(thread_id, PromptsInput { limit, before: before.map(str::to_owned) }).expect("an open index answers")
    }
    /// The page of up to 100.
    #[track_caller]
    fn newest(&self, thread_id: &str) -> IndexedPromptsPage {
        self.page(thread_id, 100.0, None)
    }
    /// `prompt()`'s answer: the prompt, `None` for `absent`; a failed read fails the test.
    #[track_caller]
    fn prompt_of(&self, thread_id: &str, message_id: &str) -> Option<IndexedPrompt> {
        match self.prompt(thread_id, message_id) {
            IndexedPromptLookup::Found(prompt) => Some(prompt),
            IndexedPromptLookup::Absent => None,
            IndexedPromptLookup::Failed => panic!("an open index reads"),
        }
    }
}

fn ordinals(turns: &[IndexedTurn]) -> Vec<i64> {
    turns.iter().map(|turn| turn.ordinal).collect()
}
fn turn_ids(turns: &[IndexedTurn]) -> Vec<&str> {
    turns.iter().map(|turn| turn.turn_id.as_str()).collect()
}

/// `liveTurn({ n, prompt })`.
fn live(n: i64, prompt: &str) -> Vec<Draft> {
    live_with(n, prompt, Vec::new())
}
fn live_with(n: i64, prompt: &str, extra: Vec<Draft>) -> Vec<Draft> {
    live_turn(LiveTurnInput { n, prompt: prompt.to_owned(), extra, ..LiveTurnInput::default() })
}

fn seven_turns() -> Vec<Draft> {
    drafts![created(), ..(1..=7).flat_map(|n| live(n, &format!("prompt number {n}")))]
}

fn cursor_at(turn: &IndexedTurn, thread_id: &str) -> HistoryCursor {
    HistoryCursor {
        thread_id: thread_id.to_owned(),
        before_anchor_at: turn.requested_at.clone(),
        before_turn_id: turn.turn_id.clone(),
        before_seq: None,
    }
}
fn before(cursor: HistoryCursor, limit: i64) -> TurnsBeforeInput {
    TurnsBeforeInput { before: Some(cursor), before_turn: None, limit }
}

/// An activity of a turn, with nothing else set.
fn activity_in(id: &str, kind: &str, turn_id: &str) -> Draft {
    super::super::testing::activity(id, kind, ActivityInput { turn_id: Some(turn_id.into()), ..ActivityInput::default() })
}
/// An activity with a summary, of no turn.
fn activity_saying(id: &str, kind: &str, summary: &str) -> Draft {
    super::super::testing::activity(id, kind, ActivityInput { summary: Some(summary.into()), ..ActivityInput::default() })
}

/// `{ seq, ...line(log, seq) }`.
#[track_caller]
fn line(log: &TestLog, seq: i64) -> Option<IndexedItemPosition> {
    let position = log.at(seq);
    Some(IndexedItemPosition { seq, byte_offset: position.byte_offset, byte_length: position.byte_length })
}

// thread index: turnsBefore

/// pages from the newest turns down, oldest first within a page
#[rt::test]
async fn pages_from_the_newest_turns_down_oldest_first_within_a_page() {
    let index = Fixture::new();
    let log = TestLog::default();
    index.indexed(&log, seven_turns()).await;
    let id = log.thread_id.as_str();

    let newest = index.turns(id, None, 3);
    assert_eq!(ordinals(&newest), [5, 6, 7]);

    let by_turn = index.turns(id, Some(&newest[0]), 3);
    assert_eq!(ordinals(&by_turn), [2, 3, 4]);

    let third = index.turn(id, 3);
    let by_cursor = index.turns_before(id, before(cursor_at(&third, id), 3));
    assert_eq!(ordinals(&by_cursor), [1, 2], "a short last page");

    let first = index.turn(id, 1);
    assert_eq!(index.turns_before(id, before(cursor_at(&first, id), 3)), []);
    assert_eq!(index.turns(id, None, 0), []);
    assert_eq!(index.turns("no-such-thread", None, 3), []);
}

/// the cursor wins over beforeTurn, and a foreign cursor reads as none
#[rt::test]
async fn the_cursor_wins_over_before_turn_and_a_foreign_cursor_reads_as_none() {
    let index = Fixture::new();
    let log = TestLog::default();
    index.indexed(&log, seven_turns()).await;
    let id = log.thread_id.as_str();
    let second = index.turn(id, 2);
    let sixth = index.turn(id, 6);

    let own = TurnsBeforeInput { before_turn: Some(sixth.clone()), ..before(cursor_at(&second, id), 3) };
    assert_eq!(ordinals(&index.turns_before(id, own)), [1]);
    let foreign = TurnsBeforeInput { before_turn: Some(sixth), ..before(cursor_at(&second, "another-thread"), 2) };
    assert_eq!(ordinals(&index.turns_before(id, foreign)), [4, 5]);
}

/// a cursor whose turn is gone still means 'older than its anchor'
#[rt::test]
async fn a_cursor_whose_turn_is_gone_still_means_older_than_its_anchor() {
    let index = Fixture::new();
    let log = TestLog::default();
    index.indexed(&log, seven_turns()).await;
    let id = log.thread_id.as_str();
    let gone = HistoryCursor { before_turn_id: "t-reverted".into(), ..cursor_at(&index.turn(id, 4), id) };
    assert_eq!(ordinals(&index.turns_before(id, before(gone, 10))), [1, 2, 3]);
}

/// pages by the log's order even when turn timestamps tie or run backwards
#[rt::test]
async fn pages_by_the_logs_order_even_when_turn_timestamps_tie_or_run_backwards() {
    let index = Fixture::new();
    let log = TestLog::default();
    let replayed = |prompt: &str, turn_id: &str| {
        let user_id = format!("u-{turn_id}");
        [user_message(&user_id, prompt, None), turn_start(&user_id, Some(turn_id)), session(Ready, None, Some(turn_id))]
            .map(|draft| Draft { occurred_at: Some("2026-01-01T00:00:00.000Z".into()), ..draft })
    };
    // Ordinal order is t-z, t-a, t-m; (requested_at, turn_id) order is not.
    index.indexed(&log, drafts![created(), ..replayed("zulu", "t-z"), ..replayed("alpha", "t-a"), ..replayed("mike", "t-m")]).await;
    let id = log.thread_id.as_str();
    let newest = index.turns(id, None, 1);
    assert_eq!(turn_ids(&newest), ["t-m"]);
    let rest = index.turns(id, Some(&newest[0]), 5);
    assert_eq!(turn_ids(&rest), ["t-z", "t-a"]);
    assert!(
        rest[0].end_byte == rest[1].first_byte && rest[1].end_byte == newest[0].first_byte,
        "the three ranges meet in ordinal order"
    );
}

// thread index: rewindable

/// withholds exactly the turns a settled compaction lies after — mid-turn included
#[rt::test]
async fn withholds_exactly_the_turns_a_settled_compaction_lies_after() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = drafts![
        created(),
        ..live(1, "one"),
        // An auto-compaction INSIDE turn 2: rewinding to turn 2 cuts before it.
        ..live_with(2, "two", vec![compaction("auto", Some("t2"), CompactionMarkerState::Compacted)]),
        ..live(3, "three"),
    ];
    index.indexed(&log, drafts).await;
    assert_eq!(index.rewindable_turns(&log.thread_id, 1..=3), [false, false, true]);
}

/// an in-flight or failed compaction dropped nothing and withholds nothing
#[rt::test]
async fn an_in_flight_or_failed_compaction_dropped_nothing_and_withholds_nothing() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = drafts![
        created(),
        ..live(1, "one"),
        compaction("running", None, CompactionMarkerState::Compacting),
        compaction("failed", None, CompactionMarkerState::CompactionFailed),
    ];
    index.indexed(&log, drafts).await;
    assert_eq!(index.rewindable_turns(&log.thread_id, [1]), [true]);
}

/// the legacy marker — thread.state.changed {state: compacted} — withholds the turns before it
#[rt::test]
async fn the_legacy_marker_withholds_the_turns_before_it() {
    let index = Fixture::new();
    let log = TestLog::default();
    let running = ActivityInput { payload: Some(json!({ "state": "running" })), turn_id: Some("t3".into()), ..ActivityInput::default() };
    let drafts = drafts![
        created(),
        ..live(1, "one"),
        ..live_with(2, "two", vec![legacy_compaction("legacy", Some("t2"))]),
        ..live(3, "three"),
        // Any other thread state is no marker at all.
        super::super::testing::activity("state", "thread.state.changed", running),
    ];
    index.indexed(&log, drafts).await;
    assert_eq!(index.rewindable_turns(&log.thread_id, 1..=3), [false, false, true]);
}

/// a subagent's own compaction withholds nothing, whether the row or its payload names the agent
#[rt::test]
async fn a_subagents_own_compaction_withholds_nothing() {
    let index = Fixture::new();
    let log = TestLog::default();
    let extra = vec![
        subagent_compaction("on-row", Some("t2"), "sub-1", CompactionOwnerOn::Row),
        subagent_compaction("on-payload", Some("t2"), "sub-1", CompactionOwnerOn::Payload),
    ];
    index.indexed(&log, drafts![created(), ..live(1, "one"), ..live_with(2, "two", extra), ..live(3, "three")]).await;
    assert_eq!(index.rewindable_turns(&log.thread_id, 1..=3), [true, true, true]);
}

// thread index: search

/// matches operators, quotes and punctuation as plain text, never as syntax
#[rt::test]
async fn matches_operators_quotes_and_punctuation_as_plain_text_never_as_syntax() {
    let index = Fixture::new();
    let log = TestLog::default();
    let texts = [
        ("m-quote", "She said \"ship it\" twice"),
        ("m-near", "the NEAR operator and OR and AND"),
        ("m-dash", "a foo-bar refactor"),
        ("m-star", "glob with star * only"),
        ("m-cafe", "Meet at the CAFÉ tomorrow"),
        ("m-jp", "日本語 テキスト"),
        ("m-colon", "the text:hello note"),
        ("m-caret", "we say hello later"),
        ("m-first", "hello first"),
    ];
    index.indexed(&log, drafts![created(), ..texts.map(|(id, text)| done(id, None, text, Assistant))]).await;
    for (q, expected) in [
        ("\"ship it\"", &["m-quote"][..]),
        ("said \"ship", &["m-quote"]),
        ("NEAR", &["m-near"]),
        ("OR AND", &["m-near"]),
        ("NEAR(operator", &["m-near"]),
        ("foo-bar", &["m-dash"]),
        ("-bar", &["m-dash"]),
        ("star*", &["m-star"]),
        ("*", &[]),
        ("-", &[]),
        ("\"", &[]),
        ("cafe", &["m-cafe"]), // diacritics fold
        ("café", &["m-cafe"]),
        ("日本語", &["m-jp"]),
        ("テキスト", &["m-jp"]),
        // `text` is the FTS column's name: parsed, `text:hello` is a column filter matching every "hello"; as text it is the phrase
        // "text hello".
        ("text:hello", &["m-colon"]),
        ("text:", &["m-colon"]),
        (":", &[]),
        // Parsed, `^hello` matches "hello" only as a row's FIRST token.
        ("^hello", &["m-caret", "m-colon", "m-first"]),
        ("^", &[]),
    ] {
        let mut ids: Vec<_> = index.found(q, 10.0, None).into_iter().map(|hit| hit.id).collect();
        ids.sort();
        assert_eq!(ids, expected, "{q}");
    }
}

/// an empty or whitespace query finds nothing
#[rt::test]
async fn an_empty_or_whitespace_query_finds_nothing() {
    let index = Fixture::new();
    let log = TestLog::default();
    index.indexed(&log, vec![created(), done("m1", None, "anything at all", Assistant)]).await;
    assert_eq!(index.found("", 10.0, None), []);
    assert_eq!(index.found(" \t\n ", 10.0, None), []);
}

/// clamps the limit to [1, 50] across both tables
#[rt::test]
async fn clamps_the_limit_to_1_50_across_both_tables() {
    let index = Fixture::new();
    let log = TestLog::default();
    let needles = (0..40).flat_map(|n| {
        [
            done(&format!("m{n}"), None, &format!("needle message {n}"), Assistant),
            activity_saying(&format!("n{n}"), "tool.completed", &format!("needle other {n}")),
        ]
    });
    index.indexed(&log, drafts![created(), ..needles]).await;
    let counts = [1000.0, 5.0, 0.0, f64::NAN].map(|limit| index.found("needle", limit, None).len());
    assert_eq!(counts, [50, 5, 1, 50]);
}

/// filters by project and names each hit's thread
#[rt::test]
async fn filters_by_project_and_names_each_hits_thread() {
    let index = Fixture::new();
    let one = TestLog::new("thread-one");
    let two = TestLog::new("thread-two");
    let keyword = |id: &str| done(id, None, "shared keyword", Assistant);
    index.indexed_as(&one, vec![created_in("/w/alpha", "New thread"), keyword("m1")], "/w/alpha", "Alpha work").await;
    index.indexed_as(&two, vec![created_in("/w/beta", "New thread"), keyword("m2")], "/w/beta", "Beta work").await;

    let mut all: Vec<_> = index.found("keyword", 10.0, None).into_iter().map(|hit| hit.thread_id).collect();
    all.sort();
    assert_eq!(all, ["thread-one", "thread-two"]);
    let beta: Vec<_> =
        index.found("keyword", 10.0, Some("/w/beta")).into_iter().map(|hit| [hit.thread_id, hit.project_path, hit.title]).collect();
    assert_eq!(beta, [["thread-two", "/w/beta", "Beta work"]]);
    assert_eq!(index.found("keyword", 10.0, Some("/w/none")), []);
    assert_eq!(index.found("keyword", 10.0, Some("")).len(), 2);
}

/// follows a renamed thread
#[rt::test]
async fn follows_a_renamed_thread() {
    let index = Fixture::new();
    let log = TestLog::default();
    index.indexed_as(&log, vec![created(), done("m1", None, "renamed content", Assistant)], "/w/p", "Old title").await;
    index.indexed_as(&log, vec![done("m2", None, "more content", Assistant)], "/w/p", "New title").await;
    assert_eq!(index.found("renamed", 1.0, None)[0].title, "New title");
}

// thread index: activity paging

/// seq: 1 created · 2 u1 · 3 row · 4 running t1 · 5 x1 · 6 x2 · 7 a1 · 8 settle · 9 diff
///      10 u2 · 11 row · 12 running t2 · 13 x3 · 14 x1 AGAIN (names t1) · 15 x4 · 16 a2 · 17 settle
/// Items (latest writes): x2@6, x3@13, x1@14, x4@15. Turns: t1 [2, 14] (grown over the late x1), t2 [10, 17].
async fn paged_thread(index: &Fixture) -> TestLog {
    let log = TestLog::default();
    let drafts = vec![
        created(),
        user_message("u1", "one", None),
        turn_start("u1", None),
        session(Running, Some("t1"), None),
        activity_in("x1", "tool.started", "t1"),
        activity_in("x2", "tool.completed", "t1"),
        done("a1", Some("t1"), "answer one", Assistant),
        session(Ready, None, Some("t1")),
        checkpoint("t1", 1),
        user_message("u2", "two", None),
        turn_start("u2", None),
        session(Running, Some("t2"), None),
        activity_in("x3", "tool.started", "t2"),
        activity_in("x1", "tool.completed", "t1"),
        activity_in("x4", "tool.completed", "t2"),
        done("a2", Some("t2"), "answer two", Assistant),
        session(Ready, None, Some("t2")),
    ];
    index.indexed(&log, drafts).await;
    log
}

/// itemPosition: an activity's latest line
#[rt::test]
async fn item_position_an_activitys_latest_line() {
    let index = Fixture::new();
    let log = paged_thread(&index).await;
    let id = log.thread_id.as_str();
    assert_eq!(index.item_position(id, "x1"), line(&log, 14));
    assert_eq!(index.item_position(id, "x2"), line(&log, 6));
    assert_eq!(index.item_position(id, "a1"), None, "messages are not items");
    assert_eq!(index.item_position(id, "nope"), None);
    assert_eq!(index.item_position("other-thread", "x1"), None);
}

/// itemPositionBySeq: only an activity's latest line answers
#[rt::test]
async fn item_position_by_seq_only_an_activitys_latest_line_answers() {
    let index = Fixture::new();
    let log = paged_thread(&index).await;
    let id = log.thread_id.as_str();
    assert_eq!(index.item_position_by_seq(id, 6), line(&log, 6));
    assert_eq!(index.item_position_by_seq(id, 14), line(&log, 14));
    assert_eq!(index.item_position_by_seq(id, 5), None, "x1 was rewritten at 14");
    assert_eq!(index.item_position_by_seq(id, 7), None, "a message line");
    assert_eq!(index.item_position_by_seq(id, 99), None);
    assert_eq!(index.item_position_by_seq(id, -1), None);
}

/// hasItemsBefore
#[rt::test]
async fn has_items_before() {
    let index = Fixture::new();
    let log = paged_thread(&index).await;
    let id = log.thread_id.as_str();
    assert!(!index.has_items_before(id, 6), "x1 no longer sits at 5");
    assert!(index.has_items_before(id, 7));
    assert!(!index.has_items_before(id, 0));
    assert!(index.has_items_before(id, i64::MAX));
    assert!(!index.has_items_before("other-thread", 100));
}

/// activitySeqBefore: `count` back, else the oldest, else null
#[rt::test]
async fn activity_seq_before_count_back_else_the_oldest_else_null() {
    let index = Fixture::new();
    let log = paged_thread(&index).await;
    let of = |thread_id: &str, before_seq, count| index.activity_seq_before(thread_id, ActivitySeqBeforeInput { before_seq, count });
    let id = log.thread_id.as_str();
    // Items below 16, walking down: 15, 14, 13, 6.
    assert_eq!(of(id, 16, 1), Some(15));
    assert_eq!(of(id, 16, 2), Some(14));
    assert_eq!(of(id, 16, 4), Some(6));
    assert_eq!(of(id, 16, 400), Some(6), "fewer remain: the oldest");
    assert_eq!(of(id, 14, 1), Some(13), "exclusive");
    assert_eq!(of(id, 7, 400), Some(6));
    assert_eq!(of(id, 6, 400), None, "nothing precedes");
    assert_eq!(of(id, i64::MAX, 1), Some(15), "no bound: the newest");
    assert_eq!(of(id, 16, 0), Some(15), "count < 1 reads as 1");
    assert_eq!(of("other-thread", 100, 5), None);
}

/// turnsInSeqRange: every turn whose range meets [from, to), ordinal order
#[rt::test]
async fn turns_in_seq_range_every_turn_whose_range_meets_from_to_ordinal_order() {
    let index = Fixture::new();
    let log = paged_thread(&index).await;
    for (from_seq, to_seq, expected) in [
        (1, 2, &[][..]), // before the first turn
        (1, 3, &["t1"]),
        (3, 9, &["t1"]),
        (10, 12, &["t1", "t2"]), // t1's late row overlaps t2
        (15, 18, &["t2"]),
        (1, 100, &["t1", "t2"]),
        (18, 30, &[]),
        (5, 5, &[]), // an empty range
        (9, 4, &[]), // a reversed range
    ] {
        let turns = index.turns_in_seq_range(&log.thread_id, SeqRange { from_seq, to_seq });
        assert_eq!(turn_ids(&turns), expected, "[{from_seq}, {to_seq})");
    }
}

/// turnOfSeq: the containing turn, the newest start when ranges overlap
#[rt::test]
async fn turn_of_seq_the_containing_turn_the_newest_start_when_ranges_overlap() {
    let index = Fixture::new();
    let log = paged_thread(&index).await;
    for (seq, expected) in [
        (1, None),       // before the first turn
        (2, Some("t1")), // the prompt opens the turn
        (9, Some("t1")),
        (11, Some("t2")), // inside both ranges: the newer start
        (14, Some("t2")),
        (17, Some("t2")),
    ] {
        assert_eq!(index.turn_of_seq(&log.thread_id, seq).map(|turn| turn.turn_id).as_deref(), expected, "{seq}");
    }
    assert_eq!(index.turn_of_seq("other-thread", 5), None);
}

/// turnOfSeq: a row a revert left between its survivor and the next turn gets the survivor
#[rt::test]
async fn turn_of_seq_a_row_a_revert_left_between_its_survivor_and_the_next_turn_gets_the_survivor() {
    let index = Fixture::new();
    let log = TestLog::default();
    index
        .indexed(&log, drafts![created(), ..live(1, "one"), ..live(2, "two"), reverted(1), activity_saying("after", "info", "Rewound")])
        .await;
    let id = log.thread_id.as_str();
    let after = index.item_position(id, "after").unwrap();
    let survivor = index.turn(id, 1);
    assert!(after.seq > survivor.last_seq, "the row is in no turn's range");
    assert_eq!(index.turn_of_seq(id, after.seq).unwrap().turn_id, "t1");
    let range = SeqRange { from_seq: after.seq, to_seq: after.seq + 1 };
    assert_eq!(index.turns_in_seq_range(id, range), [], "and no range meets it");
}

/// turnOfSeq resolves competing cached ranges and rejects malformed owners without fallback
#[rt::test]
async fn turn_of_seq_resolves_competing_cached_ranges_and_rejects_malformed_owners_without_fallback() {
    let index = Fixture::new();
    // The cache is a supported persistence boundary: another build may have written its rows.
    let db = ::sqlite::Database::new(&index.file_path).unwrap();
    let insert = db
        .prepare(
            "INSERT INTO turns (thread_id, turn_id, ordinal, requested_at,
                                first_seq, last_seq, first_byte, end_byte)
             VALUES (?, ?, ?, '', ?, ?, 0, 1)",
        )
        .unwrap();
    for (id, ordinal, start, end) in [("older", 1, 2, 40), ("same-start-earlier", 2, 20, 25), ("same-start-later", 3, 20, 22), ("latest", 4, 30, 35)] {
        insert.run(::sqlite::params!["thread", id, ordinal, start, end]).unwrap();
    }
    // A missing thread predicate can now pick this competing range, rather than pass vacuously.
    insert.run(::sqlite::params!["other-thread", "foreign", 99, 20, 100]).unwrap();
    let of = |seq| index.turn_of_seq("thread", seq).map(|turn| turn.turn_id);
    assert_eq!(of(28).as_deref(), Some("older"), "a containing turn wins over newer ended ranges");
    assert_eq!(of(21).as_deref(), Some("same-start-later"), "same start: latest content ordinal wins");
    assert_eq!(of(24).as_deref(), Some("same-start-earlier"), "containment wins over the ordinal tie-breaker");
    assert_eq!(of(45).as_deref(), Some("latest"), "a gap uses the nearest preceding start");

    db.exec("UPDATE turns SET first_byte = -1 WHERE thread_id = 'thread' AND turn_id = 'older'").unwrap();
    assert_eq!(of(28), None, "a malformed containing row must not fall back to the valid newer ended row");
    db.exec("UPDATE turns SET first_byte = -1 WHERE thread_id = 'thread' AND turn_id = 'latest'").unwrap();
    assert_eq!(of(45), None, "a malformed nearest row is rejected in a gap too");
    db.close().unwrap();
}

/// latestRevertSeq and firstBoundaryAfter: where a page may end just past the latest revert
#[rt::test]
async fn latest_revert_seq_and_first_boundary_after() {
    let index = Fixture::new();
    let log = TestLog::default();
    index.indexed(&log, drafts![created(), ..live(1, "one"), ..live(2, "two")]).await;
    let id = log.thread_id.as_str();
    assert_eq!(index.latest_revert_seq(id), 0, "never rewound");

    index.indexed(&log, vec![reverted(1)]).await;
    let first_revert = log.last_seq();
    assert_eq!(index.latest_revert_seq(id), first_revert);
    // Nothing a page may end at comes after it yet: no activity, no message.
    index.indexed(&log, vec![session(Ready, None, None)]).await;
    assert_eq!(index.first_boundary_after(id, first_revert), None);

    // A prompt's first line, then an activity: the lower of the two answers.
    index.indexed(&log, vec![user_message("u3", "three", None), activity_saying("after", "info", "Rewound")]).await;
    let prompt = first_revert + 2;
    assert_eq!(index.first_boundary_after(id, first_revert), line(&log, prompt));
    assert_eq!(index.first_boundary_after(id, prompt), line(&log, prompt + 1));

    index.indexed(&log, vec![reverted(1)]).await;
    assert_eq!(index.latest_revert_seq(id), log.last_seq(), "the latest one");
    assert_eq!(index.latest_revert_seq("another-thread"), 0);
}

/// turnByPrompt: the turn that names a message as its opening prompt
#[rt::test]
async fn turn_by_prompt_the_turn_that_names_a_message_as_its_opening_prompt() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = drafts![
        created(),
        ..live(1, "an earlier turn"),
        user_message("shared", "needle prompt", None),
        replayed_turn("shared", "z-first", &stamp_at(20)),
        replayed_turn("shared", "a-second", &stamp_at(21)),
        done("direct", Some("a-second"), "needle answer", Assistant),
        done("unclaimed", None, "needle note", Assistant),
    ];
    index.indexed(&log, drafts).await;
    let other = TestLog::new("other-thread");
    let drafts = vec![
        created_in("/w/other", "New thread"),
        user_message("shared", "needle other", None),
        replayed_turn("shared", "other-first", &stamp_at(1)),
    ];
    index.indexed_as(&other, drafts, "/w/other", "Other").await;

    let hits: HashMap<_, _> =
        index.found("needle", 10.0, Some("/w/p")).into_iter().map(|hit| (hit.id, (hit.turn_id, hit.ordinal))).collect();
    assert_eq!(hits["shared"], (Some("z-first".into()), Some(2)));
    assert_eq!(hits["direct"], (Some("a-second".into()), Some(3)));
    assert_eq!(hits["unclaimed"], (None, None));
    let of = |log: &TestLog, message_id| index.turn_by_prompt(&log.thread_id, message_id).map(|turn| turn.turn_id);
    assert_eq!(of(&log, "shared").as_deref(), Some("z-first"));
    assert_eq!(of(&other, "shared").as_deref(), Some("other-first"));
    assert_eq!(of(&log, "a1"), None, "an answer opens no turn");
    index.indexed(&log, vec![reverted(1)]).await;
    assert_eq!(of(&log, "shared"), None, "a removed turn's prompt opens nothing any more");
    assert_eq!(of(&log, "u1").as_deref(), Some("t1"));
}

/// keepsUserMessage: a user message until a revert drops it by the fold's rule
#[rt::test]
async fn keeps_user_message_a_user_message_until_a_revert_drops_it_by_the_folds_rule() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = drafts![created(), ..live(1, "one"), user_message("note", "an idle note no turn claims", None), ..live(2, "two")];
    index.indexed(&log, drafts).await;
    let id = log.thread_id.as_str();
    assert!(index.keeps_user_message(id, "u1"));
    assert!(index.keeps_user_message(id, "note"), "not judged yet");
    assert!(!index.keeps_user_message(id, "a1"), "an answer is no user message");
    assert!(!index.keeps_user_message(id, "missing"));
    assert!(!index.keeps_user_message("another-thread", "u1"));
    // t1 keeps its own prompt, so the fold's fallback restores nothing: the note goes with u2.
    index.indexed(&log, vec![reverted(1)]).await;
    assert!(index.keeps_user_message(id, "u1"));
    assert!(!index.keeps_user_message(id, "u2"), "a removed turn's prompt");
    assert!(!index.keeps_user_message(id, "note"), "a prompt no kept turn claims, past the fallback");
}

// thread index: message spans

/// seq: 1 created · 2 u1 · 3 row · 4 running t1 · 5 m1 chunk 1 · 6 b1 · 7 m1 chunk 2 · 8 b2
///      9 m1 chunk 3 · 10 m1 final · 11 settle
async fn streamed_around_activities(index: &Fixture) -> TestLog {
    let log = TestLog::default();
    let drafts = vec![
        created(),
        user_message("u1", "go", None),
        turn_start("u1", None),
        session(Running, Some("t1"), None),
        delta("m1", "part one, ", Some("t1"), Assistant),
        activity_in("b1", "tool.started", "t1"),
        delta("m1", "part two, ", Some("t1"), Assistant),
        activity_in("b2", "tool.completed", "t1"),
        delta("m1", "part three", Some("t1"), Assistant),
        done("m1", Some("t1"), "", Assistant),
        session(Ready, None, Some("t1")),
    ];
    index.indexed(&log, drafts).await;
    log
}

/// messagesSpanning: a boundary inside the message returns it, one outside returns nothing
#[rt::test]
async fn messages_spanning_a_boundary_inside_the_message_returns_it_one_outside_returns_nothing() {
    let index = Fixture::new();
    let log = streamed_around_activities(&index).await;
    let id = log.thread_id.as_str();
    let m1 = [SpanningMessage { message_id: "m1".into(), first_seq: 5, first_byte: log.at(5).byte_offset, last_seq: 10 }];
    // A boundary on either activity would cut m1 in two.
    assert_eq!(index.messages_spanning(id, 6), m1);
    assert_eq!(index.messages_spanning(id, 8), m1);
    assert_eq!(index.messages_spanning(id, 10), m1, "its final line is still inside");
    assert_eq!(index.messages_spanning(id, 5), [], "a boundary ON its first line cuts nothing");
    assert_eq!(index.messages_spanning(id, 11), []);
    assert_eq!(index.messages_spanning(id, 3), [], "u1 began and ended at 2");
    assert_eq!(index.messages_spanning("other-thread", 6), []);
}

/// latestSeqs: each id's latest line, activities and messages apart, in one read each
#[rt::test]
async fn latest_seqs_each_ids_latest_line_activities_and_messages_apart() {
    let index = Fixture::new();
    let log = streamed_around_activities(&index).await;
    let id = log.thread_id.as_str();
    let asked = |activities: &[&str], messages: &[&str]| LatestSeqsQuery {
        activities: activities.iter().map(|id| (*id).to_owned()).collect(),
        messages: messages.iter().map(|id| (*id).to_owned()).collect(),
    };
    let seqs = |seqs: IndexMap<String, i64>| seqs.into_iter().collect::<Vec<_>>();
    let latest = index.latest_seqs(id, &asked(&["b1", "b2", "m1", "nope"], &["m1", "b1", "nope"]));
    assert_eq!(seqs(latest.activities), [("b1".to_owned(), 6), ("b2".to_owned(), 8)], "a message is no activity");
    assert_eq!(seqs(latest.messages), [("m1".to_owned(), 10)], "its final chunk; an activity is no message");
    assert_eq!(index.latest_seqs("other-thread", &asked(&["b1"], &["m1"])), LatestSeqs::default());
    assert_eq!(index.latest_seqs(id, &asked(&[], &[])), LatestSeqs::default());
}

/// eventPositionBySeq answers for an activity line and a message's first line, nothing else
#[rt::test]
async fn event_position_by_seq_answers_for_an_activity_line_and_a_messages_first_line_nothing_else() {
    let index = Fixture::new();
    let log = streamed_around_activities(&index).await;
    let id = log.thread_id.as_str();
    assert_eq!(index.event_position_by_seq(id, 6), line(&log, 6), "an activity");
    assert_eq!(index.event_position_by_seq(id, 5), line(&log, 5), "m1 began here");
    assert_eq!(index.event_position_by_seq(id, 2), line(&log, 2), "the prompt");
    assert_eq!(index.event_position_by_seq(id, 7), None, "a middle chunk");
    assert_eq!(index.event_position_by_seq(id, 10), None, "a final chunk");
    assert_eq!(index.event_position_by_seq(id, 3), None, "a turn row");
    assert_eq!(index.item_position_by_seq(id, 5), None, "item_position_by_seq stays activities-only");
}

/// every message has a span, text or not; a reopened one keeps where it began
#[rt::test]
async fn every_message_has_a_span_text_or_not_a_reopened_one_keeps_where_it_began() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = vec![
        created(),                                                                   // 1
        done("empty", None, "", Assistant),                                          // 2
        done("m2", None, "Hello", Assistant),                                        // 3
        super::super::testing::activity("between", "info", ActivityInput::default()), // 4
        delta("m2", " again", None, Assistant),                                      // 5
        done("m2", None, "", Assistant),                                             // 6
    ];
    index.indexed(&log, drafts).await;
    let id = log.thread_id.as_str();
    assert_eq!(index.event_position_by_seq(id, 2), line(&log, 2));
    let span = SpanningMessage { message_id: "m2".into(), first_seq: 3, first_byte: log.at(3).byte_offset, last_seq: 6 };
    assert_eq!(index.messages_spanning(id, 4), [span]);
    assert_eq!(index.found("again", 5.0, None)[0].at, stamp_at(3), "stamped where it began");
}

/// a revert drops the spans of the messages it removed
#[rt::test]
async fn a_revert_drops_the_spans_of_the_messages_it_removed() {
    let index = Fixture::new();
    let log = TestLog::default();
    index.indexed(&log, drafts![created(), ..live(1, "one"), ..live(2, "two"), reverted(1)]).await;
    let id = log.thread_id.as_str();
    let spans: Vec<_> = index.messages_spanning(id, 6).into_iter().map(|span| span.message_id).collect();
    assert_eq!(spans, ["a1"]);
    assert_eq!(index.messages_spanning(id, 14), []);
    assert_eq!(index.event_position_by_seq(id, 10), None);
}

// thread index: the thread's prompts

/// The seq of the line that first named `message_id`.
#[track_caller]
fn seq_of(log: &TestLog, message_id: &str) -> i64 {
    let events = log.all().events;
    let first = events.iter().find(|event| matches!(&event.body, DomainEventBody::ThreadMessageSent(sent) if sent.message_id == message_id));
    first.unwrap_or_else(|| panic!("no message {message_id}")).seq
}

fn ids(page: &IndexedPromptsPage) -> Vec<&str> {
    page.prompts.iter().map(|entry| entry.message_id.as_str()).collect()
}
/// `[messageId, turnId, turnOrdinal]` of each entry.
fn owners(page: &IndexedPromptsPage) -> Vec<(&str, Option<&str>, Option<i64>)> {
    page.prompts.iter().map(|entry| (entry.message_id.as_str(), entry.turn_id.as_deref(), entry.turn_ordinal)).collect()
}

/// lists the parent's prompts newest first, each with the turn it opened
#[rt::test]
async fn lists_the_parents_prompts_newest_first_each_with_the_turn_it_opened() {
    let index = Fixture::new();
    let log = TestLog::default();
    index.indexed(&log, drafts![created(), ..(1..=3).flat_map(|n| live(n, &format!("prompt number {n}")))]).await;
    let expected = [3, 2, 1].map(|n| {
        let seq = seq_of(&log, &format!("u{n}"));
        ThreadPromptEntry {
            message_id: format!("u{n}"),
            turn_id: Some(format!("t{n}")),
            turn_ordinal: Some(n),
            rewindable: Some(true),
            text: format!("prompt number {n}"),
            truncated: false,
            created_at: stamp_at(seq),
            seq,
        }
    });
    assert_eq!(index.newest(&log.thread_id), IndexedPromptsPage { prompts: expected.into(), before: None });
}

/// lists a steer on the turn it steered, and a prompt no turn has started yet, with no ordinal
#[rt::test]
async fn lists_a_steer_on_the_turn_it_steered_and_a_prompt_no_turn_has_started_yet_with_no_ordinal() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = drafts![
        created(),
        ..live_with(1, "one", vec![user_message("steer", "and this too", Some("t1"))]),
        user_message("u2", "two", None),
        turn_start("u2", None),
    ];
    index.indexed(&log, drafts).await;
    let page = index.newest(&log.thread_id);
    assert_eq!(owners(&page), [("u2", None, None), ("steer", Some("t1"), None), ("u1", Some("t1"), Some(1))]);
    let rewindable: Vec<_> = page.prompts.iter().map(|entry| entry.rewindable).collect();
    assert_eq!(rewindable, [None, None, Some(true)]);
}

/// a replayed prompt opens the replayed turn that names it
#[rt::test]
async fn a_replayed_prompt_opens_the_replayed_turn_that_names_it() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = drafts![
        created(),
        user_message("user:h1", "from the transcript", Some("h1")),
        replayed_turn("user:h1", "h1", &stamp_at(3)),
        ..live(2, "live"),
    ];
    index.indexed(&log, drafts).await;
    assert_eq!(owners(&index.newest(&log.thread_id)), [("u2", Some("t2"), Some(2)), ("user:h1", Some("h1"), Some(1))]);
}

/// refuses what the user did not type, and strips image placeholders from what they did
#[rt::test]
async fn refuses_what_the_user_did_not_type_and_strips_image_placeholders_from_what_they_did() {
    let index = Fixture::new();
    let log = TestLog::default();
    let implement = build_plan_implementation_prompt("# Plan\n- a");
    let sent = [
        ("internal", "<task-notification>agent done</task-notification>"),
        ("command", "  <command-name>/clear</command-name>"),
        ("compact", " /compact "),
        ("implement", &implement),
        ("images", "[Image #1] [Image #2]"),
        ("blank", "   "),
        ("typed", "look at [Image #1] this one"),
        ("slash", "/goal pause"),
    ];
    let drafts = drafts![
        created(),
        ..sent.map(|(id, text)| user_message(id, text, None)),
        done("answer", None, "an assistant's text is never a prompt", Assistant),
    ];
    index.indexed(&log, drafts).await;
    let page = index.newest(&log.thread_id);
    let texts: Vec<_> = page.prompts.iter().map(|entry| (entry.message_id.as_str(), entry.text.as_str())).collect();
    assert_eq!(texts, [("slash", "/goal pause"), ("typed", "look at this one")]);
    for message_id in ["internal", "command", "compact", "implement", "images", "blank", "answer"] {
        assert_eq!(index.prompt_of(&log.thread_id, message_id), None, "{message_id}");
    }
}

/// never lists a subagent's user message; an empty owner is the parent's own
#[rt::test]
async fn never_lists_a_subagents_user_message_an_empty_owner_is_the_parents_own() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = vec![
        created(),
        user_message("parent", "mine", None),
        user_message_of("owned", "the subagent's brief", None, Some("sub-1")),
        user_message_of("unowned", "also mine", None, Some("")),
        // The author is the first line's, as the fold keeps it: a later line naming an owner, or none, moves neither message.
        user_message_of("parent", "mine, restated", None, Some("sub-2")),
        user_message("owned", "restated", None),
    ];
    index.indexed(&log, drafts).await;
    let page = index.newest(&log.thread_id);
    let listed: Vec<_> = page.prompts.iter().map(|entry| (entry.message_id.as_str(), entry.text.as_str(), entry.seq)).collect();
    assert_eq!(listed, [("unowned", "also mine", seq_of(&log, "unowned")), ("parent", "mine, restated", seq_of(&log, "parent"))]);
    assert_eq!(index.prompt_of(&log.thread_id, "owned"), None);
}

/// a revert takes the reverted turns' prompts and their steers with it
#[rt::test]
async fn a_revert_takes_the_reverted_turns_prompts_and_their_steers_with_it() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = drafts![
        created(),
        ..live(1, "one"),
        ..live_with(2, "two", vec![user_message("steer-2", "steer two", Some("t2"))]),
        ..live(3, "three"),
        reverted(1),
        ..live(4, "four"),
    ];
    index.indexed(&log, drafts).await;
    let id = log.thread_id.as_str();
    assert_eq!(owners(&index.newest(id)), [("u4", Some("t4"), Some(2)), ("u1", Some("t1"), Some(1))]);
    for message_id in ["u2", "steer-2", "u3"] {
        assert_eq!(index.prompt_of(id, message_id), None, "{message_id}");
    }
}

/// pages by its cursor, and refused rows never cost a page a slot
#[rt::test]
async fn pages_by_its_cursor_and_refused_rows_never_cost_a_page_a_slot() {
    let index = Fixture::new();
    let log = TestLog::default();
    let turns = (1..=7).flat_map(|n| {
        drafts![
            ..live(n, &format!("prompt {n}")),
            // Refused rows next to every prompt, and so at every page's boundary.
            user_message(&format!("notice-{n}"), &format!("<task-notification>{n}</task-notification>"), None),
            user_message(&format!("compact-{n}"), "/compact", None),
        ]
    });
    index.indexed(&log, drafts![created(), ..turns]).await;
    let id = log.thread_id.as_str();

    let first = index.page(id, 3.0, None);
    assert_eq!(ids(&first), ["u7", "u6", "u5"]);
    let second = index.page(id, 3.0, first.before.as_deref());
    assert_eq!(ids(&second), ["u4", "u3", "u2"]);
    assert_ne!(second.before, None);
    let third = index.page(id, 3.0, second.before.as_deref());
    assert_eq!(ids(&third), ["u1"]);
    assert_eq!(third.before, None);

    let whole = index.page(id, 7.0, None);
    assert_eq!(whole.prompts.len(), 7);
    assert_eq!(whole.before, None, "a page ending on the first prompt has nothing below it");
}

/// clamps the limit to [1, 500], and anything not a number is the default
#[rt::test]
async fn clamps_the_limit_to_1_500_and_anything_not_a_number_is_the_default() {
    let index = Fixture::new();
    let log = TestLog::default();
    let prompts = (0..500 + 5).map(|n| user_message(&format!("m{n}"), &format!("prompt {n}"), None));
    index.indexed(&log, drafts![created(), ..prompts]).await;
    let id = log.thread_id.as_str();
    let counts = [0.0, -7.0, 2.9, f64::NAN, f64::INFINITY].map(|limit| index.page(id, limit, None).prompts.len());
    assert_eq!(counts, [1, 1, 2, 100, 100]);
    let max = index.page(id, 10_000.0, None);
    assert_eq!(max.prompts.len(), 500);
    assert_ne!(max.before, None);
}

/// cuts an entry's text at 4_000, never inside a surrogate pair
#[rt::test]
async fn cuts_an_entrys_text_at_4_000_never_inside_a_surrogate_pair() {
    let index = Fixture::new();
    let max = 4_000;
    let exact = "a".repeat(max);
    let long = "b".repeat(max + 10);
    let astral = format!("{}😀 tail", "c".repeat(max - 1));
    let log = TestLog::default();
    let sent = [("exact", &exact), ("long", &long), ("astral", &astral)];
    index.indexed(&log, drafts![created(), ..sent.map(|(id, text)| user_message(id, text, None))]).await;
    let id = log.thread_id.as_str();
    let by_id: HashMap<_, _> =
        index.newest(id).prompts.into_iter().map(|entry| (entry.message_id, (entry.text, entry.truncated))).collect();
    assert_eq!(by_id["exact"], (exact.clone(), false));
    assert_eq!(by_id["long"], ("b".repeat(max), true));
    assert_eq!(by_id["astral"], ("c".repeat(max - 1), true), "the pair is left out whole");
    assert_eq!(index.prompt_of(id, "long").unwrap().text, long, "by id, the whole text");
    assert_eq!(index.prompt_of(id, "astral").unwrap().text, astral);
}

/// reads a malformed or foreign cursor as a first page
#[rt::test]
async fn reads_a_malformed_or_foreign_cursor_as_a_first_page() {
    let index = Fixture::new();
    let log = TestLog::default();
    index.indexed(&log, drafts![created(), ..(1..=3).flat_map(|n| live(n, &format!("p{n}")))]).await;
    let id = log.thread_id.as_str();
    let page = |before: &str| index.page(id, 2.0, Some(before));
    let first_page = index.page(id, 2.0, None);
    assert_eq!(ids(&first_page), ["u3", "u2"]);
    let encode = |value: Value| base64::encode_url(value.to_string());
    let second = seq_of(&log, "u2");
    let valid = encode(json!({ "t": id, "s": second }));
    for before in [
        String::new(),
        "!! not base64 !!".into(),
        "abcde".into(),
        format!("{valid}="),
        encode(json!({ "t": id })),
        encode(json!({ "t": id, "s": 0 })),
        encode(json!({ "t": id, "s": -3 })),
        encode(json!({ "t": id, "s": 2.5 })),
        encode(json!({ "t": id, "s": "9" })),
        encode(json!([id, 9])),
        encode(json!({ "t": "another-thread", "s": second })),
    ] {
        assert_eq!(ids(&page(&before)), ["u3", "u2"], "{before}");
    }
    assert_eq!(ids(&page(&valid)), ["u1"]);
    assert_eq!(ids(&page(&encode(json!({ "t": id, "s": second, "later": "field" })))), ["u1"]);
    // A cursor names a seq and nothing else: past the log's end, everything is older.
    assert_eq!(ids(&page(&encode(json!({ "t": id, "s": 10_000 })))), ["u3", "u2"]);
}

/// answers a read it cannot make with null or failed — never an empty page; no prompts is an empty page
#[rt::test]
async fn answers_a_read_it_cannot_make_with_null_or_failed_never_an_empty_page() {
    let five = || PromptsInput { before: None, limit: 5.0 };
    let unavailable = create_unavailable_thread_index();
    assert_eq!(unavailable.prompts("thread-1", five()), None);
    assert_eq!(unavailable.prompt("thread-1", "u1"), IndexedPromptLookup::Failed);
    assert_eq!(unavailable.coverage("thread-1", 5).await, IndexCoverage::Unavailable);

    let index = Fixture::new();
    let quiet = TestLog::new("thread-quiet");
    index.indexed(&quiet, vec![created(), done("a1", None, "an assistant speaks first", Assistant)]).await;
    assert_eq!(index.coverage(&quiet.thread_id, quiet.last_seq()).await, IndexCoverage::Complete);
    assert_eq!(index.newest(&quiet.thread_id), IndexedPromptsPage::default());

    let log = TestLog::default();
    let id = log.thread_id.as_str();
    index.indexed(&log, vec![created(), user_message("u1", "hello", None)]).await;
    assert_eq!(ids(&index.newest(id)), ["u1"]);
    index.close();
    assert_eq!(index.prompts(id, five()), None, "a closed index answers nothing");
    assert_eq!(index.prompt(id, "u1"), IndexedPromptLookup::Failed);
    assert_eq!(index.coverage(id, log.last_seq()).await, IndexCoverage::Unavailable);
}

/// coverage: whole once every line is indexed; catching up while a catch-up will close the gap; behind when none will
#[rt::test]
async fn coverage_whole_once_every_line_is_indexed_catching_up_while_a_catch_up_will_close_the_gap() {
    let index = Fixture::new();
    let coverage = |log: &TestLog| index.coverage(&log.thread_id, log.last_seq());
    // Written while the index saw nothing of it: a rebuilt file.
    let rebuilt = Rc::new(TestLog::new("thread-rebuilt"));
    rebuilt.append(drafts![created(), ..live(1, "before the rebuild")]);
    let unreached = TestLog::new("thread-unreached");
    unreached.append([created(), user_message("x1", "never caught up", None)]);
    assert_eq!(coverage(&rebuilt).await, IndexCoverage::Behind, "no catch-up is coming");

    let sweep = index.begin_catch_up_sweep();
    assert_eq!(coverage(&rebuilt).await, IndexCoverage::CatchingUp, "the sweep has not reached it");
    let running = index.catch_up(CatchUpInput {
        meta: IndexedThreadMeta { thread_id: rebuilt.thread_id.clone(), project_path: "/w/p".into(), title: "Thread".into() },
        log_seq: rebuilt.last_seq(),
        read: rebuilt.reader(),
    });
    assert_eq!(coverage(&rebuilt).await, IndexCoverage::CatchingUp, "its catch-up is queued");
    running.await;
    assert_eq!(coverage(&rebuilt).await, IndexCoverage::Complete);
    assert_eq!(ids(&index.newest(&rebuilt.thread_id)), ["u1"]);

    // A thread born during the sweep is indexed from its first line.
    let born = TestLog::new("thread-born");
    index.indexed(&born, vec![created(), user_message("b1", "new", None)]).await;
    assert_eq!(coverage(&born).await, IndexCoverage::Complete);
    // A live append still queued is waited for: a moment's lag is no gap.
    index.append(&born, vec![user_message("b2", "newer", None)], "/w/p", "Thread");
    assert_eq!(coverage(&born).await, IndexCoverage::Complete);

    assert_eq!(coverage(&unreached).await, IndexCoverage::CatchingUp);
    sweep.end();
    sweep.end();
    assert_eq!(coverage(&unreached).await, IndexCoverage::Behind, "the sweep is over");

    // A live write the index cannot apply (a line it never got) leaves the thread behind for good: no catch-up will read it before a
    // restart.
    born.append([user_message("b3", "lost", None)]);
    index.append(&born, vec![user_message("b4", "after the hole", None)], "/w/p", "Thread");
    assert_eq!(coverage(&born).await, IndexCoverage::Behind);
}

/// prompt(): a listed prompt by id, with its line; null for anything the list would not show
#[rt::test]
async fn prompt_a_listed_prompt_by_id_with_its_line_null_for_anything_the_list_would_not_show() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = drafts![
        created(),
        ..live(1, "  first prompt [Image #1] "),
        user_message_of("owned", "brief", None, Some("sub-1")),
        ..live(2, "second"),
        reverted(1),
    ];
    index.indexed(&log, drafts).await;
    let id = log.thread_id.as_str();
    let seq = seq_of(&log, "u1");
    let expected =
        IndexedPrompt { message_id: "u1".into(), text: "first prompt".into(), cut: false, line: line(&log, seq).unwrap(), last_seq: seq };
    assert_eq!(index.prompt_of(id, "u1"), Some(expected));
    for message_id in ["a1", "owned", "u2", "nope", ""] {
        assert_eq!(index.prompt_of(id, message_id), None, "{message_id}");
    }
    assert_eq!(index.prompt_of("other-thread", "u1"), None);
}

/// prompt(): says when the index's copy may be only the head of a longer prompt
#[rt::test]
async fn prompt_says_when_the_indexs_copy_may_be_only_the_head_of_a_longer_prompt() {
    let index = Fixture::new();
    let log = TestLog::default();
    let sent = [
        ("long", format!("{} and more", "x".repeat(131_072))),
        ("below", "y".repeat(131_072 - 2)),
        ("twice", "z".repeat(131_072 + 1)),
        ("twice", "z".repeat(131_072 + 2)),
    ];
    index.indexed(&log, drafts![created(), ..sent.map(|(id, text)| user_message(id, &text, None))]).await;
    let id = log.thread_id.as_str();
    let long = index.prompt_of(id, "long").unwrap();
    assert!(long.cut);
    assert_eq!(long.text, "x".repeat(131_072));
    assert_eq!(long.last_seq, long.line.seq, "one line: the host can read it whole");
    assert!(!index.prompt_of(id, "below").unwrap().cut, "a copy below the cap is whole");
    let twice = index.prompt_of(id, "twice").unwrap();
    assert!(twice.cut);
    assert!(twice.last_seq > twice.line.seq, "written twice: no one line holds it");
    assert!(index.newest(id).prompts.iter().find(|entry| entry.message_id == "long").unwrap().truncated);
}

/// a revert drops a turn-less prompt no turn claims, before the cut — as the fold does
#[rt::test]
async fn a_revert_drops_a_turn_less_prompt_no_turn_claims_before_the_cut_as_the_fold_does() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = drafts![
        created(),
        ..live(1, "one"),
        // Sent while idle: the host starts no turn for it, and no turn claims it.
        user_message("goal-idle", "/goal pause", None),
        ..live(2, "two"),
        reverted(1),
    ];
    index.indexed(&log, drafts).await;
    assert_eq!(ids(&index.newest(&log.thread_id)), ["u1"]);
    assert_eq!(index.prompt_of(&log.thread_id, "goal-idle"), None);
}

/// …unless the fold's fallback restores it, for retained turns that have no prompt
#[rt::test]
async fn unless_the_folds_fallback_restores_it_for_retained_turns_that_have_no_prompt() {
    let index = Fixture::new();
    let log = TestLog::default();
    let drafts = drafts![
        created(),
        // A turn the provider started by itself: no prompt claims it.
        session(Running, Some("p1"), None),
        session(Ready, None, Some("p1")),
        user_message("goal-idle", "/goal status", None),
        ..live(2, "two"),
        reverted(1),
    ];
    index.indexed(&log, drafts).await;
    assert_eq!(ids(&index.newest(&log.thread_id)), ["goal-idle"]);
}

/// a resumed thread's first live prompt, requested before the replay, goes with its turn
#[rt::test]
async fn a_resumed_threads_first_live_prompt_requested_before_the_replay_goes_with_its_turn() {
    let index = Fixture::new();
    // The live turn is numbered FIRST, but `open_turn` begins its range at its adoption, after the replay: the position of its prompt is
    // before every removed row, and only the claim says whose it is.
    let resumed = |to: i64| {
        vec![
            created(),
            user_message("u-live", "carry on", None),
            turn_start("u-live", None),
            user_message("user:h1", "from the transcript", Some("h1")),
            replayed_turn("user:h1", "h1", &stamp_at(4)),
            session(Running, Some("t-live"), None),
            delta("a-live", "Carrying on.", Some("t-live"), Assistant),
            done("a-live", Some("t-live"), "", Assistant),
            session(Ready, None, Some("t-live")),
            reverted(to),
        ]
    };
    let to_zero = TestLog::new("thread-to-zero");
    index.indexed(&to_zero, resumed(0)).await;
    assert_eq!(ids(&index.newest(&to_zero.thread_id)), [""; 0]);

    let to_one = TestLog::new("thread-to-one");
    index.indexed(&to_one, resumed(1)).await;
    assert_eq!(ids(&index.newest(&to_one.thread_id)), ["u-live"]);
}

/// continues a short page after the prompt scan budget is exhausted
#[rt::test]
async fn continues_a_short_page_after_the_prompt_scan_budget_is_exhausted() {
    let index = Fixture::new();
    let log = TestLog::default();
    let notices = (0..3000).map(|n| user_message(&format!("notice-{n}"), "<task-notification>done</task-notification>", None));
    index.indexed(&log, drafts![created(), user_message("p", "the one prompt", None), ..notices]).await;
    let first = index.page(&log.thread_id, 1.0, None);
    assert_eq!(ids(&first), [""; 0]);
    assert_ne!(first.before, None);
    let second = index.page(&log.thread_id, 1.0, first.before.as_deref());
    assert_eq!(ids(&second), ["p"]);
    assert_eq!(second.before, None);
}

/// walks past a user message that never had text, counting it
#[rt::test]
async fn walks_past_a_user_message_that_never_had_text_counting_it() {
    let index = Fixture::new();
    let log = TestLog::default();
    let sent = [("p1", "older"), ("empty", ""), ("p2", "newer")];
    index.indexed(&log, drafts![created(), ..sent.map(|(id, text)| user_message(id, text, None))]).await;
    assert_eq!(ids(&index.newest(&log.thread_id)), ["p2", "p1"]);
    assert_eq!(index.prompt_of(&log.thread_id, "empty"), None);
}
