//! Port of apps/daemon/src/agent-host/adapters/claude/rollback.test.ts
//!
//! Rollback alignment (§4.5, §5.5) and the resume cursor (§4.1).
//!
//! The rule under test is "refuse rather than guess": a fork rewrites every uuid, so the retained turns are matched from the truncated end on
//! deep-equal body AND role, and anything that does not line up is a hard error. A rewind that names its cut by turn id resolves that id to
//! exactly one turn start, or refuses.
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::{
    BuildClaudeResumeCursorInput, ClaudeTurnBoundary, build_claude_resume_cursor, claude_turn_boundaries_from_cursor, read_claude_resume_cursor,
};
use orq_adapter_claude_4::agent_host::adapters::claude::rollback::{
    AnchorReachableInput, ClaudeHistoryMessage, ClaudeRollbackByIdPlan, PlacedClaudeTurnBoundary, PlanClaudeRollbackByIdInput,
    PlanClaudeRollbackInput, RollbackPlan, is_anchor_reachable_after_compaction, is_claude_human_turn_start, merge_claude_turn_boundaries,
    plan_claude_rollback, plan_claude_rollback_by_id, remap_claude_fork_turn_boundaries,
};
use orq_agent_host_store_1::agent_host::orchestration::resume::resume_cursor_for;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use rt::Result;
use rt::json::{self, Value};
use serde_json::json;

fn message(row: Value) -> ClaudeHistoryMessage {
    serde_json::from_value(row).unwrap()
}

fn user_row(uuid: &str, content: Value) -> Value {
    json!({ "type": "user", "uuid": uuid, "parent_tool_use_id": null, "message": { "role": "user", "content": content } })
}

fn user(uuid: &str, text: &str) -> ClaudeHistoryMessage {
    message(user_row(uuid, json!([{ "type": "text", "text": text }])))
}

/// The CLI's own compaction summary row: user-shaped, flagged on the row.
fn summary(uuid: &str, text: &str) -> ClaudeHistoryMessage {
    ClaudeHistoryMessage { is_compact_summary: Some(true), ..message(user_row(uuid, json!(text))) }
}

fn tool_result(uuid: &str, id: &str) -> ClaudeHistoryMessage {
    message(user_row(uuid, json!([{ "type": "tool_result", "tool_use_id": id, "content": "ok" }])))
}

fn assistant(uuid: &str, text: &str) -> ClaudeHistoryMessage {
    let body = json!({ "role": "assistant", "content": [{ "type": "text", "text": text }] });
    message(json!({ "type": "assistant", "uuid": uuid, "parent_tool_use_id": null, "message": body }))
}

fn system(uuid: &str) -> ClaudeHistoryMessage {
    message(json!({ "type": "system", "uuid": uuid, "message": { "notice": "compaction" } }))
}

fn ids(uuids: &[&str]) -> Vec<String> {
    uuids.iter().map(|&uuid| uuid.to_owned()).collect()
}

fn known(uuids: &[&str]) -> Vec<Option<String>> {
    uuids.iter().map(|&uuid| Some(uuid.to_owned())).collect()
}

/// `{ turnId, uuid }`.
fn pair(turn_id: &str, uuid: Option<&str>) -> ClaudeTurnBoundary {
    ClaudeTurnBoundary { turn_id: turn_id.to_owned(), uuid: uuid.map(str::to_owned) }
}

/// `{ turnId, uuid, index }`.
fn placed(turn_id: &str, uuid: &str, index: usize) -> PlacedClaudeTurnBoundary {
    PlacedClaudeTurnBoundary { turn_id: turn_id.to_owned(), uuid: uuid.to_owned(), index }
}

/// `assert.throws(…, /needle/i)`.
#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>, needle: &str) {
    let error = result.expect_err(needle).to_string();
    assert!(error.to_lowercase().contains(needle), "{error}");
}

const BOUNDARY: &str = "turn boundary is unavailable";
const HISTORY: &str = "history is unavailable";
const COMPACTED: &str = "compacted after that turn";

// claude rollback: turn starts

/// "counts only human prompts, never tool results or meta notices"
#[test]
fn counts_only_human_prompts() {
    assert!(is_claude_human_turn_start(&user("u1", "hello")));
    assert!(!is_claude_human_turn_start(&tool_result("u2", "toolu_1")));
    assert!(!is_claude_human_turn_start(&assistant("a1", "hi")));
    assert!(!is_claude_human_turn_start(&ClaudeHistoryMessage { is_meta: Some(true), ..user("u3", "x") }));
    let nested = ClaudeHistoryMessage { parent_tool_use_id: Some(Some("toolu_9".to_owned())), ..user("u4", "x") };
    assert!(!is_claude_human_turn_start(&nested));
    assert!(is_claude_human_turn_start(&message(user_row("u5", json!("a plain string, post compaction")))));
}

// claude rollback: planning

fn three_turns() -> Vec<ClaudeHistoryMessage> {
    vec![
        user("t1", "first"),
        assistant("a1", "ok"),
        user("t2", "second"),
        assistant("a2", "ok"),
        user("t3", "third"),
        assistant("a3", "ok"),
    ]
}

fn plan(messages: &[ClaudeHistoryMessage], boundaries: &[Option<String>], num_turns: i64) -> Result<RollbackPlan> {
    plan_claude_rollback(PlanClaudeRollbackInput { messages, boundaries, num_turns })
}

/// "keeps the turns before the removed one and anchors on the last kept entry"
#[test]
fn keeps_the_turns_before_the_removed_one() {
    let plan = plan(&three_turns(), &known(&["t1", "t2", "t3"]), 1).unwrap();
    assert_eq!(plan.retained_count, 2);
    assert_eq!(plan.retained_boundaries, known(&["t1", "t2"]));
    assert_eq!(plan.rollback_at.as_deref(), Some("a2"));
    assert_eq!(plan.first_removed, Some(4));
}

/// "infers boundaries from history only when the turn counts agree"
#[test]
fn infers_boundaries_only_when_the_counts_agree() {
    let messages = three_turns();
    assert_eq!(plan(&messages, &[None, None, None], 1).unwrap().retained_boundaries, known(&["t1", "t2"]));

    refused(plan(&messages, &[None, None], 1), BOUNDARY);
}

/// "refuses when a boundary is missing from the history"
#[test]
fn refuses_a_boundary_missing_from_the_history() {
    refused(plan(&three_turns(), &known(&["t1", "gone"]), 1), BOUNDARY);
}

/// "refuses an empty history"
#[test]
fn refuses_an_empty_history() {
    refused(plan(&[], &known(&["t1"]), 1), HISTORY);
}

/// "returns no anchor when every turn is removed"
#[test]
fn returns_no_anchor_when_every_turn_is_removed() {
    let plan = plan(&three_turns(), &known(&["t1", "t2", "t3"]), 3).unwrap();
    assert_eq!(plan.retained_count, 0);
    assert_eq!(plan.rollback_at, None);
}

// claude rollback: fork remapping

/// Remap `["t1"]` over the first two rows of `t1 a1 t2`.
fn remap(fork: &[ClaudeHistoryMessage]) -> Option<Vec<Option<String>>> {
    let messages = [user("t1", "first"), assistant("a1", "ok"), user("t2", "second")];
    remap_claude_fork_turn_boundaries(&messages, fork, 2, &known(&["t1"]))
}

/// "remaps onto the fork's rewritten uuids"
#[test]
fn remaps_onto_the_forks_uuids() {
    let fork = [system("fs0"), user("f1", "first"), assistant("f2", "ok")];
    assert_eq!(remap(&fork), Some(known(&["f1"])));
}

/// "refuses when a retained body differs — role matching alone is not enough"
#[test]
fn refuses_when_a_retained_body_differs() {
    assert_eq!(remap(&[user("f1", "DIFFERENT"), assistant("f2", "ok")]), None);
}

/// "refuses when the fork dropped a retained message"
#[test]
fn refuses_when_the_fork_dropped_a_message() {
    assert_eq!(remap(&[assistant("f2", "ok")]), None);
}

fn reachable(anchor_uuid: &str, preserved: Option<&[&str]>, messages: Option<&[ClaudeHistoryMessage]>) -> bool {
    let preserved = preserved.map(ids);
    is_anchor_reachable_after_compaction(AnchorReachableInput { anchor_uuid, preserved_uuids: preserved.as_deref(), messages })
}

/// "a compaction makes an anchor outside the preserved set unreachable"
#[test]
fn an_anchor_outside_the_preserved_set_is_unreachable() {
    assert!(reachable("a1", Some(&["a1", "a2"]), None));
    assert!(!reachable("gone", Some(&["a1"]), None));
    // No compaction metadata means nothing is known to be lost.
    assert!(reachable("a1", None, None));
}

/// "with the transcript at hand, the last compaction summary's position decides"
#[test]
fn the_last_compaction_summarys_position_decides() {
    // [h1 a1] compacted → summary s, then [h2 a2] written afterwards. The live boundary preserved only `a1`; the rows after the summary are not
    // in that list and never could be: reading the list as the whole reachable set refused every rewind after a live /compact.
    let transcript = [
        user("h1", "first"),
        assistant("a1", "ok"),
        summary("s", "This session is being continued…"),
        user("h2", "second"),
        assistant("a2", "ok"),
    ];
    let preserved: Option<&[&str]> = Some(&["a1"]);
    // At or after the summary: reachable whatever the list says.
    assert!(reachable("a2", preserved, Some(&transcript)));
    assert!(reachable("s", preserved, Some(&transcript)));
    // Before it: only a preserved row.
    assert!(reachable("a1", preserved, Some(&transcript)));
    assert!(!reachable("h1", preserved, Some(&transcript)));
    // Before it with no list at all (resumed after the compaction): refused, not guessed.
    assert!(!reachable("a1", None, Some(&transcript)));
    // A transcript with no flagged summary falls back to the list alone.
    let without: Vec<_> = transcript.into_iter().filter(|message| message.uuid != "s").collect();
    assert!(!reachable("a2", preserved, Some(&without)));
}

// claude rollback: by turn id

/// A transcript as `getSessionMessages` returns it. Resumed from the CLI, so none of its turns is a boundary this adapter recorded.
fn resumed_transcript() -> Vec<ClaudeHistoryMessage> {
    vec![
        user("h1", "first"),
        assistant("a1", "ok"),
        user("h2", "second"),
        assistant("a2", "ok"),
        user("h3", "third"),
        assistant("a3", "ok"),
    ]
}

fn turn_ids(boundaries: &[PlacedClaudeTurnBoundary]) -> Vec<&str> {
    boundaries.iter().map(|boundary| boundary.turn_id.as_str()).collect()
}

fn plan_by_id(messages: &[ClaudeHistoryMessage], boundaries: &[ClaudeTurnBoundary], first_removed: &str) -> Result<ClaudeRollbackByIdPlan> {
    plan_claude_rollback_by_id(PlanClaudeRollbackByIdInput {
        messages,
        boundaries,
        first_removed_turn_id: first_removed,
        preserved_uuids: None,
    })
}

fn plan_compacted(
    messages: &[ClaudeHistoryMessage],
    boundaries: &[ClaudeTurnBoundary],
    first_removed: &str,
    preserved: &[&str],
) -> Result<ClaudeRollbackByIdPlan> {
    plan_claude_rollback_by_id(PlanClaudeRollbackByIdInput {
        messages,
        boundaries,
        first_removed_turn_id: first_removed,
        preserved_uuids: Some(&ids(preserved)),
    })
}

/// "resolves a history turn no cursor recorded by identity — its id IS its uuid"
#[test]
fn resolves_an_unrecorded_history_turn_by_identity() {
    let plan = plan_by_id(&resumed_transcript(), &[], "h2").unwrap();
    assert_eq!(plan.first_removed, 2);
    assert_eq!(plan.rollback_at.as_deref(), Some("a1"));
    assert_eq!(plan.retained, [placed("h1", "h1", 0)]);
    assert_eq!(turn_ids(&plan.dropped), ["h2", "h3"]);
}

/// "resolves a turn whose uuid a fork rewrote through its recorded pair"
#[test]
fn resolves_a_forked_turn_through_its_pair() {
    // After one rewind the session IS the fork, and the fork rewrote every uuid: only the pairs still say which turn `f2` starts.
    let forked = [user("f1", "first"), assistant("fa1", "ok"), user("f2", "second"), assistant("fa2", "ok")];
    let boundaries = [pair("turn-a", Some("f1")), pair("turn-b", Some("f2"))];
    let plan = plan_by_id(&forked, &boundaries, "turn-b").unwrap();
    assert_eq!(plan.first_removed, 2);
    assert_eq!(plan.rollback_at.as_deref(), Some("fa1"));
    assert_eq!(plan.retained, [placed("turn-a", "f1", 0)]);
    assert_eq!(turn_ids(&plan.dropped), ["turn-b"]);

    // The pair owns its uuid, so the fork uuid is not also an identity turn.
    assert_eq!(turn_ids(&plan.boundaries), ["turn-a", "turn-b"]);
    refused(plan_by_id(&forked, &boundaries, "f2"), BOUNDARY);
}

/// "refuses an id the history cannot place, rather than guessing"
#[test]
fn refuses_an_id_the_history_cannot_place() {
    refused(plan_by_id(&resumed_transcript(), &[pair("turn-a", Some("h1"))], "turn-unknown"), BOUNDARY);
}

/// "refuses a cut whose anchor a later compaction dropped"
#[test]
fn refuses_a_cut_whose_anchor_a_compaction_dropped() {
    // `preserved_messages.all_uuids` names only the tail, so `a1`, the entry a rewind to before `h2` would fork at, is gone.
    let preserved = ["a2", "h3", "a3"];
    refused(plan_compacted(&resumed_transcript(), &[], "h2", &preserved), COMPACTED);
    // An anchor the compaction preserved is still reachable.
    let plan = plan_compacted(&resumed_transcript(), &[], "h3", &preserved).unwrap();
    assert_eq!(plan.rollback_at.as_deref(), Some("a2"));
}

/// "a turn written after a live compaction rewinds although the list never named it"
#[test]
fn a_turn_after_a_live_compaction_rewinds() {
    // The owner's case: /compact, then two more turns, then "rewind to the last one". `preserved_messages.all_uuids` lists pre-compaction rows
    // only.
    let compacted = [
        user("h1", "first"),
        assistant("a1", "ok"),
        summary("s", "This session is being continued…"),
        user("h2", "second"),
        assistant("a2", "ok"),
        user("h3", "third"),
        assistant("a3", "ok"),
    ];
    let boundaries = [pair("turn-2", Some("h2")), pair("turn-3", Some("h3"))];
    let plan = plan_compacted(&compacted, &boundaries, "turn-3", &["a1"]).unwrap();
    assert_eq!(plan.rollback_at.as_deref(), Some("a2"));
    // The first turn after the compaction anchors ON the summary: still fine.
    let to_first = plan_compacted(&compacted, &boundaries[..1], "turn-2", &["a1"]).unwrap();
    assert_eq!(to_first.rollback_at.as_deref(), Some("s"));
    // A turn before the compaction whose anchor the list does not preserve is gone: h1's anchor is a0, and only a1 survived.
    let two_before: Vec<_> = [user("h0", "zeroth"), assistant("a0", "ok")].into_iter().chain(compacted).collect();
    refused(plan_compacted(&two_before, &[], "h1", &["a1"]), COMPACTED);
}

/// "drops a pair whose uuid the transcript no longer holds, so its id is refused"
#[test]
fn drops_a_pair_whose_uuid_is_gone() {
    let transcript = resumed_transcript();
    let boundaries = [pair("turn-gone", Some("vanished")), pair("turn-1", Some("h1")), pair("turn-unplaced", None)];
    let merged = merge_claude_turn_boundaries(&transcript, &boundaries);
    assert_eq!(merged, [placed("turn-1", "h1", 0), placed("h2", "h2", 2), placed("h3", "h3", 4)]);
    for first_removed in ["turn-gone", "turn-unplaced"] {
        refused(plan_by_id(&transcript, &boundaries, first_removed), BOUNDARY);
    }
}

/// "orders recorded and identity boundaries by transcript index, not by record order"
#[test]
fn orders_boundaries_by_transcript_index() {
    // A synthetic turn, background output between prompts, is anchored on the assistant message that opened it.
    let with_background = [
        user("h1", "first"),
        assistant("a1", "ok"),
        assistant("bg", "background output"),
        user("live-2", "second"),
        assistant("a2", "ok"),
    ];
    let boundaries = [pair("live-2", Some("live-2")), pair("synthetic", Some("bg"))];
    let merged = merge_claude_turn_boundaries(&with_background, &boundaries);
    assert_eq!(merged, [placed("h1", "h1", 0), placed("synthetic", "bg", 2), placed("live-2", "live-2", 3)]);
    let plan = plan_by_id(&with_background, &boundaries, "synthetic").unwrap();
    assert_eq!(plan.rollback_at.as_deref(), Some("a1"));
    assert_eq!(turn_ids(&plan.retained), ["h1"]);
    assert_eq!(turn_ids(&plan.dropped), ["synthetic", "live-2"]);
}

/// "removing every turn yields no anchor: a fresh session, never a fork"
#[test]
fn removing_every_turn_yields_no_anchor() {
    let transcript = resumed_transcript();
    let plan = plan_by_id(&transcript, &[], "h1").unwrap();
    assert_eq!(plan.rollback_at, None);
    assert_eq!(plan.retained, []);
    assert_eq!(turn_ids(&plan.dropped), ["h1", "h2", "h3"]);

    // A system notice ahead of the first prompt is not conversation.
    let with_notice: Vec<_> = [system("s0")].into_iter().chain(transcript).collect();
    assert_eq!(plan_by_id(&with_notice, &[], "h1").unwrap().rollback_at, None);
}

/// "refuses an empty history" (by turn id)
#[test]
fn by_id_refuses_an_empty_history() {
    refused(plan_by_id(&[], &[], "h1"), HISTORY);
}

// claude resume cursor: a bad cursor means no resume, never an error

const SESSION_ID: &str = "b46b654b-57bb-40e4-8c82-d3536bd06a28";

/// The cursor read from `value`, as JSON; null when there is none.
fn read(value: Value) -> Value {
    json::to_value(&read_claude_resume_cursor(Some(&value), None))
}

/// "accepts the minimal {threadId, resume} the §6.1 resume picker builds"
#[test]
fn accepts_the_resume_pickers_minimal_cursor() {
    // The host builds this shape in `orchestration/resume.rs`; a uuid-only rule here would silently degrade a real resume into a fresh session.
    let built = resume_cursor_for(AgentAdapterId::Claude, "thread-1", SESSION_ID);
    assert_eq!(read(built), json!({ "threadId": "thread-1", "resume": SESSION_ID }));

    // The picker's ids are not guaranteed to be uuids, only usable.
    let usable = json!({ "threadId": "t", "resume": "conv_2026-09-21.01" });
    assert_eq!(read(usable.clone()), usable);
}

/// "accepts every id the host's own resume rule accepts"
#[test]
fn accepts_every_id_the_hosts_rule_accepts() {
    for id in [SESSION_ID, "conv_2026-09-21.01", "a", "a/b/c", "x.y-z_0"] {
        assert_eq!(read(json!({ "resume": id }))["resume"], id, "{id}");
    }
}

/// "rejects a cursor that names a different thread"
#[test]
fn rejects_a_cursor_of_a_different_thread() {
    let cursor = json::to_value(&build_claude_resume_cursor(BuildClaudeResumeCursorInput {
        thread_id: "thread-1",
        session_id: SESSION_ID,
        turn_start_message_ids: &known(&["t1"]),
        ..Default::default()
    }));
    // "one live session per thread, a resume cursor must never be advanced by two processes" (§3.1) is what this guard protects.
    assert_eq!(read_claude_resume_cursor(Some(&cursor), Some("thread-2")), None);
    assert!(read_claude_resume_cursor(Some(&cursor), Some("thread-1")).is_some());
    // A cursor that names no thread is still usable: the minimal §6.1 form may omit it.
    assert!(read_claude_resume_cursor(Some(&json!({ "resume": SESSION_ID })), Some("thread-2")).is_some());
}

/// "rejects an unusable resume, without throwing"
#[test]
fn rejects_an_unusable_resume() {
    assert_eq!(read_claude_resume_cursor(None, None), None);
    for bad in [
        json!(null),
        json!(42),
        json!("a string"),
        json!({}),
        json!({ "resume": "" }),
        json!({ "resume": "a string with spaces" }),
        // A leading `-` could arrive at the CLI as a flag.
        json!({ "resume": "-rf" }),
        json!({ "resume": "../../etc/passwd" }),
        json!({ "resume": "a\nb" }),
        json!({ "resume": "x".repeat(257) }),
        json!({ "resume": 7 }),
    ] {
        assert_eq!(read_claude_resume_cursor(Some(&bad), None), None, "{bad}");
    }
}

/// "keeps a rollback anchor and normalises unknown boundaries to null"
#[test]
fn keeps_a_rollback_anchor_and_normalises_unknown_boundaries() {
    let anchor = "a8a2167c-1111-2222-3333-444444444444";
    let cursor = read(json!({ "resume": SESSION_ID, "resumeSessionAt": anchor, "turnStartMessageIds": ["t1", 5, "", null] }));
    assert_eq!(cursor["resumeSessionAt"], anchor);
    assert_eq!(cursor["turnStartMessageIds"], json!(["t1", null, null, null]));
}

/// "round-trips turnBoundaries next to the legacy list"
#[test]
fn round_trips_turn_boundaries() {
    let turn_boundaries = [pair("turn-1", Some("fork-1")), pair("turn-2", Some("turn-2"))];
    let cursor = build_claude_resume_cursor(BuildClaudeResumeCursorInput {
        thread_id: "thread-1",
        session_id: SESSION_ID,
        turn_start_message_ids: &known(&["fork-1", "turn-2"]),
        turn_boundaries: Some(&turn_boundaries),
        ..Default::default()
    });
    // Through JSON, as `binding.json` stores it.
    let stored = json::parse(&json::stringify(&cursor)).unwrap();
    let read = read_claude_resume_cursor(Some(&stored), None);
    let expected = json!({
        "threadId": "thread-1",
        "resume": SESSION_ID,
        "turnCount": 2,
        "turnStartMessageIds": ["fork-1", "turn-2"],
        "turnBoundaries": [{ "turnId": "turn-1", "uuid": "fork-1" }, { "turnId": "turn-2", "uuid": "turn-2" }],
    });
    assert_eq!(json::to_value(&read), expected);
    assert_eq!(claude_turn_boundaries_from_cursor(read.as_ref()), turn_boundaries);
}

/// "a legacy cursor without turnBoundaries still reads, and pairs each uuid with itself"
#[test]
fn a_legacy_cursor_pairs_each_uuid_with_itself() {
    let stored = json!({ "threadId": "thread-1", "resume": SESSION_ID, "turnCount": 3, "turnStartMessageIds": ["t1", null, "t3"] });
    let legacy = read_claude_resume_cursor(Some(&stored), None);
    assert_eq!(json::to_value(&legacy), stored);
    // For a turn this adapter started the uuid IS the turn id; an unknown boundary pairs with nothing, while the legacy list keeps its place.
    assert_eq!(claude_turn_boundaries_from_cursor(legacy.as_ref()), [pair("t1", Some("t1")), pair("t3", Some("t3"))]);
    let minimal = read_claude_resume_cursor(Some(&json!({ "resume": SESSION_ID })), None);
    assert!(minimal.is_some());
    assert_eq!(claude_turn_boundaries_from_cursor(minimal.as_ref()), []);
    assert_eq!(claude_turn_boundaries_from_cursor(None), []);
}

/// "validates turnBoundaries field-wise, and never fails the cursor over them"
#[test]
fn validates_turn_boundaries_field_wise() {
    let cursor = read(json!({
        "resume": SESSION_ID,
        "turnStartMessageIds": ["t1"],
        "turnBoundaries": [
            { "turnId": "t1", "uuid": "u1" },
            { "turnId": "", "uuid": "u2" },
            { "uuid": "u3" },
            { "turnId": "t4", "uuid": 7 },
            { "turnId": "t5", "uuid": "" },
            { "turnId": "t6", "uuid": null },
            { "turnId": "t7" },
            "t8",
            null,
            ["t9", "u9"],
        ],
    }));
    // No turn id names no turn and is dropped; an unusable uuid is a known turn whose start is unknown.
    let expected = json!([
        { "turnId": "t1", "uuid": "u1" },
        { "turnId": "t4", "uuid": null },
        { "turnId": "t5", "uuid": null },
        { "turnId": "t6", "uuid": null },
        { "turnId": "t7", "uuid": null },
    ]);
    assert_eq!(cursor["turnBoundaries"], expected);

    // A field that is not an array is absent: the legacy list decides.
    let stored = json!({ "resume": SESSION_ID, "turnStartMessageIds": ["t1"], "turnBoundaries": { "t1": "u1" } });
    let not_an_array = read_claude_resume_cursor(Some(&stored), None).unwrap();
    assert_eq!(not_an_array.turn_boundaries, None);
    assert_eq!(claude_turn_boundaries_from_cursor(Some(&not_an_array)), [pair("t1", Some("t1"))]);
}
