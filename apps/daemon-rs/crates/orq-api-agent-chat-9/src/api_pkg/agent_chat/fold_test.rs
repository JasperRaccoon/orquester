//! Port of packages/api/src/agent-chat/fold.test.ts: the shared thread fold, from T3 Code (MIT):
//! `apps/server/src/orchestration/projector.ts`.
use super::super::test_helpers::*;
use super::fold_thread as fold;
use super::*;
use ThreadMessageRole::{Assistant, Reasoning, User};
use ThreadSessionStatus::{Ready, Running, Starting, Stopped};
use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::{ApprovalDecision, ProviderRequestKind};
use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::{AccountHomeKind, InteractionMode, RuntimeMode};
use orq_api_agent_chat_4::api_pkg::agent_chat::lineage::{ThreadLineage, ThreadLineageRelation};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{CheckpointFile, RuntimeSubagentStatus};
use orq_api_agent_chat_5::api_pkg::agent_chat::domain_events::{
    ThreadApprovalResponseRequestedPayload, ThreadDeletedPayload, ThreadMetaUpdatedPayload, ThreadRevertedPayload, ThreadRuntimeModeSetPayload,
    ThreadTurnInterruptRequestedPayload, ThreadTurnStartSettled, ThreadUserInputResponseRequestedPayload,
};
use serde_json::json;

/// Enough unrelated parent rows, after two early rows, for batch retention to trim once and take both: the window trims only when
/// more than `500 + 50` droppable parent rows pile up, and then cuts back to
/// the limit. The approved design's numbers, independent of the production constants.
const PAST_THE_PARENT_TRIM: usize = 500 + 50 + 10;

fn title(title: &str) -> ThreadMetaUpdatedPayload {
    ThreadMetaUpdatedPayload { title: Some(title.into()), ..Default::default() }
}

fn account(account_id: &str, home: AccountHomeKind) -> ThreadMetaUpdatedPayload {
    ThreadMetaUpdatedPayload { account_id: Some(account_id.into()), home: Some(home), ..Default::default() }
}

fn profile(profile_id: &str) -> ThreadMetaUpdatedPayload {
    ThreadMetaUpdatedPayload { profile_id: Some(profile_id.into()), ..Default::default() }
}

fn reverted(turn_count: i64) -> DomainEvent {
    ev(ThreadRevertedPayload { turn_count, origin: rt::Origin::new() })
}

fn noise(count: usize) -> impl Iterator<Item = DomainEvent> {
    (0..count).map(|i| appended(activity_with_id("tool.started", json!({ "toolUseId": format!("t{i}") }), &format!("noise-{i}"))))
}

fn head(state: &ThreadFoldState) -> &ThreadHead {
    state.head.as_deref().unwrap()
}

fn message_ids(state: &ThreadFoldState) -> Vec<&str> {
    messages(&state.items).iter().map(|message| message.id.as_str()).collect()
}

fn activity_ids(state: &ThreadFoldState) -> Vec<&str> {
    activities(&state.items).iter().map(|entry| entry.id.as_str()).collect()
}

fn turn_ids(state: &ThreadFoldState) -> Vec<Option<&str>> {
    state.turns.iter().map(|turn| turn.turn_id.as_deref()).collect()
}

fn checkpoint_counts(state: &ThreadFoldState) -> Vec<i64> {
    state.checkpoints.iter().map(|entry| entry.checkpoint_turn_count).collect()
}

fn holds_kind(state: &ThreadFoldState, kind: &str) -> bool {
    state.activities.iter().any(|entry| entry.activity_kind == kind)
}

// --- head ---

/// an empty fold has no head and is snapshot-refusing
#[test]
fn an_empty_fold_has_no_head() {
    let state = create_empty_thread_state();
    assert_eq!(state.head, None);
    assert!(to_thread_snapshot(&state).unwrap_err().message().contains("thread.created"));
}

/// thread.created builds the head; meta and mode updates patch it
#[test]
fn created_builds_the_head_and_updates_patch_it() {
    reset();
    let state = fold(&[
        ev(ThreadCreatedPayload {
            title: "First".into(),
            account_id: "acc-old".into(),
            home: AccountHomeKind::Account,
            ..created_payload()
        }),
        ev(account("acc-new", AccountHomeKind::Account)),
        ev(ThreadMetaUpdatedPayload { model_selection: Some(model("opus")), ..title("Renamed") }),
        ev(ThreadRuntimeModeSetPayload { runtime_mode: RuntimeMode::Auto, origin: rt::Origin::new() }),
    ]);
    let patched = head(&state);
    assert_eq!(patched.id, "thread-1");
    assert_eq!(patched.title, "Renamed");
    assert_eq!(patched.model_selection.model, "opus");
    assert_eq!(patched.runtime_mode, RuntimeMode::Auto);
    assert_eq!(patched.session.status, ThreadSessionStatus::Idle);
    assert_eq!(patched.seq, state.seq);
    assert_eq!(patched.account_id, "acc-new", "a title-only update preserves the switched account");
    assert_eq!(patched.home, AccountHomeKind::Account);

    let system = apply_domain_event(state, &ev(account("", AccountHomeKind::System)));
    assert_eq!(head(&system).account_id, "");
    assert_eq!(head(&system).home, AccountHomeKind::System);
}

/// the Agent Profile: created names it, a switch moves it, the empty string is Global, a rename keeps it
#[test]
fn the_agent_profile_follows_created_and_switches() {
    let created_with = |id: &str| {
        ev(ThreadCreatedPayload { profile_id: Some(id.into()), profile_revision: Some("3".into()), ..created_payload() })
    };
    let profile_of = |events: &[DomainEvent]| head(&fold(events)).profile_id.clone();
    reset();
    let mut events = vec![created_with("p1"), ev(title("Renamed")), ev(account("acc-2", AccountHomeKind::Account))];
    assert_eq!(profile_of(&events).as_deref(), Some("p1"), "a rename or an account-only switch keeps it");
    events.push(ev(ThreadMetaUpdatedPayload { profile_revision: Some("1".into()), ..profile("p2") }));
    assert_eq!(profile_of(&events).as_deref(), Some("p2"));
    events.push(ev(profile("")));
    let global = fold(&events);
    assert_eq!(head(&global).profile_id, None, "\"\" switches back to Global");
    assert_eq!(head(&global).account_id, "acc-2");
    assert_eq!(head(&global).title, "Renamed");

    reset();
    assert_eq!(profile_of(&[created()]), None, "an older log is Global");
    reset();
    assert_eq!(profile_of(&[created_with("")]), None, "\"\" is Global on create too");
    reset();
    // A value no build writes says nothing rather than breaking the thread.
    let unreadable = DomainEventBody::from_parts("thread.meta-updated", Some(json!({ "profileId": 7 })));
    assert_eq!(profile_of(&[created_with("p1"), ev(unreadable)]).as_deref(), Some("p1"));
}

/// No TS counterpart (its fold parses what it is given): the lineage of an event built in this process reads as the one its log
/// line decodes to.
#[test]
fn a_created_lineage_is_read_not_copied() {
    let created_with = |lineage: ThreadLineage| {
        reset();
        ev(ThreadCreatedPayload { lineage: Some(lineage), ..created_payload() })
    };
    let lineage_of = |event: &DomainEvent| head(&fold(std::slice::from_ref(event))).lineage.clone();
    let good = ThreadLineage::new("parent", ThreadLineageRelation::Fork, "2026-01-01T00:00:00.000Z");
    let odd = ThreadLineage { delegation_depth: Some(65), source_model: Some("opus".into()), ..good.clone() };
    assert_eq!(lineage_of(&created_with(odd)), Some(good.clone()), "a field that does not read is dropped on its own");
    let blank = created_with(ThreadLineage { parent_thread_id: " ".into(), ..good });
    assert_eq!(lineage_of(&blank), None, "no readable parent: no lineage, and the thread still folds");
}

/// the box a thread was created in stays on the head
#[test]
fn the_box_a_thread_was_created_in_stays_on_the_head() {
    reset();
    let state = fold(&[ev(ThreadCreatedPayload { box_id: Some("box-1".into()), ..created_payload() }), ev(title("Renamed"))]);
    assert_eq!(head(&state).box_id.as_deref(), Some("box-1"));
    reset();
    assert_eq!(head(&fold(&[created()])).box_id, None, "an older log names none");
}

/// an event with seq <= the state's is dropped (overlapping replay windows)
#[test]
fn an_event_already_applied_is_dropped() {
    reset();
    let first = apply_domain_event(create_empty_thread_state(), &created());
    let replay = apply_domain_event(first, &ev(ThreadCreatedPayload { title: "again".into(), ..created_payload() }));
    assert_eq!(head(&replay).title, "again", "a higher seq applies");

    let mut stale = ev(title("old"));
    stale.seq = 1;
    let state = apply_domain_event(replay, &stale);
    assert_eq!(head(&state).title, "again", "a stale event cannot rename the thread");
    assert_eq!(state.seq, 2);
}

/// an event for another thread is not this fold's
#[test]
fn an_event_for_another_thread_is_not_this_folds() {
    reset();
    let state = apply_domain_event(create_empty_thread_state(), &created());
    let mut hijack = ev(title("hijack"));
    hijack.thread_id = "thread-2".into();
    let other = apply_domain_event(state.clone(), &hijack);
    assert_eq!(head(&other).id, "thread-1");
    assert_eq!(head(&other).title, head(&state).title);
    assert_eq!(other.seq, 1);
}

/// thread.deleted marks the fold deleted
#[test]
fn deleted_marks_the_fold_deleted() {
    reset();
    let state = fold(&[created(), ev(ThreadDeletedPayload { deleted_at: "2026-01-01T00:00:00.000Z".into(), origin: rt::Origin::new() })]);
    assert!(state.deleted);
}

// --- the streaming merge ---

/// streaming deltas append; a non-empty completion replaces; an empty one keeps
#[test]
fn deltas_append_and_a_completion_replaces_or_keeps() {
    reset();
    let state = fold(&[
        created(),
        sent("assistant:1", Assistant, "Hel", true, None),
        sent("assistant:1", Assistant, "lo", true, None),
        sent("assistant:1", Assistant, "", false, None),
    ]);
    let message = messages(&state.items)[0];
    assert_eq!(message.text, "Hello");
    assert!(!message.streaming);

    let replaced = apply_domain_event(state, &sent("assistant:1", Assistant, "Final answer", false, None));
    assert_eq!(messages(&replaced.items)[0].text, "Final answer");
}

/// reasoning is a sibling message with its own role and id namespace
#[test]
fn reasoning_is_a_sibling_message() {
    reset();
    let state = fold(&[
        created(),
        sent("reasoning:1:summary", Reasoning, "thinking", true, Some("turn-1")),
        sent("assistant:1", Assistant, "answer", false, Some("turn-1")),
    ]);
    assert_eq!(messages(&state.items).iter().map(|message| message.role).collect::<Vec<_>>(), [Reasoning, Assistant]);
}

// --- turns ---

fn diff_payload(turn_count: i64, turn_id: Option<&str>) -> ThreadTurnDiffCompletedPayload {
    ThreadTurnDiffCompletedPayload {
        turn_count,
        turn_id: turn_id.map(str::to_owned),
        r#ref: format!("refs/orquester/checkpoints/x/turn/{turn_count}"),
        status: CheckpointStatus::Ready,
        files: vec![],
        assistant_message_id: None,
        completed_at: format!("2026-01-0{turn_count}T00:00:00.000Z"),
        origin: rt::Origin::new(),
    }
}

fn diff(turn_count: i64, turn_id: Option<&str>) -> DomainEvent {
    ev(diff_payload(turn_count, turn_id))
}

/// the turn settles from session status, not from a checkpoint
#[test]
fn the_turn_settles_from_session_status() {
    reset();
    let mut state = fold(&[created(), turn_start("u1"), session_set(Running, Some("T-7")), session_set(Ready, None)]);
    assert_eq!(state.turns[0].state, TurnState::Completed);
    let settled_at = state.turns[0].completed_at.clone();

    // A late diff arrives after the turn already settled.
    state = apply_domain_event(
        state,
        &ev(ThreadTurnDiffCompletedPayload {
            files: vec![CheckpointFile { path: "a.ts".into(), additions: 1, deletions: 0, origin: rt::Origin::new() }],
            assistant_message_id: Some("assistant:1".into()),
            completed_at: "2026-02-01T00:00:00.000Z".into(),
            ..diff_payload(1, Some("T-7"))
        }),
    );
    assert_eq!(state.turns[0].state, TurnState::Completed);
    assert_eq!(state.turns[0].completed_at, settled_at, "a late diff never extends the duration");
    assert_eq!(state.turns[0].turn_count, Some(1));
    assert_eq!(head(&state).turn_count, 1);
}

/// an interrupt settles the turn interrupted and keeps its completedAt
#[test]
fn an_interrupt_settles_the_turn_interrupted() {
    reset();
    let state = fold(&[
        created(),
        turn_start("u1"),
        session_set(Running, Some("T-7")),
        ev(ThreadTurnInterruptRequestedPayload { turn_id: Some("T-7".into()), origin: rt::Origin::new() }),
        session_set(Stopped, None),
    ]);
    assert_eq!(state.turns[0].state, TurnState::Interrupted);
    assert!(
        state.turns[0].completed_at.as_ref().is_some_and(|at| !at.is_empty()),
        "an interrupted turn still records when it ended"
    );
}

/// an error session fails the turn
#[test]
fn an_error_session_fails_the_turn() {
    reset();
    let failed = ThreadSessionState { last_error: Some("boom".into()), ..session(ThreadSessionStatus::Error, None) };
    let state = fold(&[created(), turn_start("u1"), session_set(Running, Some("T-1")), session_state(failed)]);
    assert_eq!(state.turns[0].state, TurnState::Failed);
    assert_eq!(head(&state).session.last_error.as_deref(), Some("boom"));
}

/// a provider-initiated turn the host never commanded is still recorded
#[test]
fn a_provider_initiated_turn_is_recorded() {
    reset();
    let state = fold(&[created(), session_set(Running, Some("T-continuation"))]);
    let rows: Vec<_> = state.turns.iter().map(|turn| (turn.turn_id.as_deref(), turn.state)).collect();
    assert_eq!(rows, [(Some("T-continuation"), TurnState::Running)]);
}

/// the first assistant message of a turn becomes its anchor
#[test]
fn the_first_assistant_message_anchors_its_turn() {
    reset();
    let state = fold(&[
        created(),
        turn_start("u1"),
        session_set(Running, Some("T-1")),
        sent("assistant:1", Assistant, "hi", true, Some("T-1")),
        sent("assistant:2", Assistant, "second segment", false, Some("T-1")),
    ]);
    assert_eq!(state.turns[0].assistant_message_id.as_deref(), Some("assistant:1"));
}

/// a turn records the prompt that opened it, through adoption, settlement and capture
#[test]
fn a_turn_records_the_prompt_that_opened_it() {
    type Row<'a> = (Option<&'a str>, TurnState, Option<i64>, Option<&'a str>);
    fn rows(state: &ThreadFoldState) -> Vec<Row<'_>> {
        state.turns.iter().map(|t| (t.turn_id.as_deref(), t.state, t.turn_count, t.user_message_id.as_deref())).collect()
    }
    reset();
    let mut state = fold(&[created(), sent("user:1", User, "hi", false, None), turn_start("user:1")]);
    assert_eq!(rows(&state), [(None, TurnState::Pending, None, Some("user:1"))]);

    // `adopt_active_turn`: the pending row takes the provider's id and keeps its prompt.
    state = apply_domain_event(state, &session_set(Running, Some("T-1")));
    assert_eq!(rows(&state), [(Some("T-1"), TurnState::Running, None, Some("user:1"))]);

    state = apply_domain_event(state, &session_set(Ready, None));
    state = apply_domain_event(state, &diff(1, Some("T-1")));
    assert_eq!(rows(&state), [(Some("T-1"), TurnState::Completed, Some(1), Some("user:1"))]);
}

/// `ev("thread.turn-start-requested", { turnId: "H-1", messageId: "", settled: { state: "completed", … } })`: a replayed history
/// turn whose prompt the projection could not name.
fn history_turn(assistant_message_id: Option<&str>) -> DomainEvent {
    ev(ThreadTurnStartRequestedPayload {
        settled: Some(ThreadTurnStartSettled {
            state: TurnState::Completed,
            token_usage: None,
            completed_at: "2026-01-01T00:00:00.000Z".into(),
            assistant_message_id: assistant_message_id.map(str::to_owned),
            origin: rt::Origin::new(),
        }),
        ..ThreadTurnStartRequestedPayload::new(Some("H-1".into()), "", InteractionMode::Default)
    })
}

/// a turn with no nameable prompt records none
#[test]
fn a_turn_with_no_nameable_prompt_records_none() {
    reset();
    // The second is a turn the host never saw a command for (a compaction, a continuation): the fold synthesises its row from
    // `session-set` alone.
    let state = fold(&[created(), history_turn(None), session_set(Running, Some("T-continuation"))]);
    let rows: Vec<_> = state.turns.iter().map(|turn| (turn.turn_id.as_deref(), turn.user_message_id.is_some())).collect();
    assert_eq!(rows, [(Some("H-1"), false), (Some("T-continuation"), false)]);
}

// --- checkpoints ---

/// a missing placeholder never clobbers a captured ready checkpoint
#[test]
fn a_missing_placeholder_never_clobbers_a_ready_checkpoint() {
    reset();
    let missing = ThreadTurnDiffCompletedPayload { status: CheckpointStatus::Missing, ..diff_payload(1, Some("T-1")) };
    let state = fold(&[created(), diff(1, Some("T-1")), ev(missing)]);
    assert_eq!(state.checkpoints.len(), 1);
    assert_eq!(state.checkpoints[0].status, CheckpointStatus::Ready);
}

/// checkpoints stay sorted by turn count and the head mirrors the highest
#[test]
fn checkpoints_stay_sorted_and_the_head_mirrors_the_highest() {
    reset();
    let state = fold(&[created(), diff(2, Some("T-2")), diff(1, Some("T-1"))]);
    assert_eq!(checkpoint_counts(&state), [1, 2]);
    assert_eq!(head(&state).turn_count, 2, "the head never walks backwards");
}

// --- activities, pending and roster ---

/// an activity with a known id is replaced in place, not appended
#[test]
fn an_activity_with_a_known_id_is_replaced_in_place() {
    reset();
    let row = |kind: &str, summary: &str| ThreadActivityItem {
        summary: summary.into(),
        ..activity_with_id(kind, json!({ "toolUseId": "tu" }), "a1")
    };
    let state = fold(&[created(), appended(row("tool.updated", "running")), appended(row("tool.completed", "done"))]);
    assert_eq!(activities(&state.items).len(), 1);
    assert_eq!(activities(&state.items)[0].summary, "done");
    assert_eq!(state.activities.len(), 1);
}

/// a tombstoned request stays closed after its resolution ages out of retention
#[test]
fn a_tombstoned_request_stays_closed_after_retention() {
    // Once the closing row fell outside the window, a replayed `*.requested` must not reopen a dead approval card.
    reset();
    let opened_row =
        Rc::new(activity("approval.requested", json!({ "requestId": "R1", "requestType": "command_execution_approval" })));
    let mut events = vec![
        created(),
        appended(opened_row.clone()),
        appended(activity("approval.resolved", json!({ "requestId": "R1", "decision": "accept" }))),
    ];
    events.extend(noise(PAST_THE_PARENT_TRIM));
    let state = fold(&events);
    assert!(state.closed_request_ids.contains("R1"));
    assert!(!holds_kind(&state, "approval.resolved"), "the closing row really has aged out");

    // A REPLAY of the original request: same row, same stamp. The tombstone outlived the closing row, so it still closes this.
    let state = apply_domain_event(state, &appended(opened_row));
    assert_eq!(state.pending.approvals, [], "a replayed request stays closed");
}

/// an aged-out user-input resolution keeps its question closed too
#[test]
fn an_aged_out_user_input_resolution_keeps_its_question_closed() {
    reset();
    // NOT `responseMode: "message"`: a native-callback question is not exempt from retention, so its closing row can genuinely
    // age out.
    let question = json!({
        "requestId": "Q1",
        "questions": [{ "id": "a", "header": "h", "question": "q", "options": [{ "label": "yes" }] }]
    });
    let asked_row = Rc::new(activity("user-input.requested", question));
    let mut events = vec![
        created(),
        appended(asked_row.clone()),
        appended(activity("user-input.resolved", json!({ "requestId": "Q1", "answers": {} }))),
    ];
    events.extend(noise(PAST_THE_PARENT_TRIM));
    let state = fold(&events);
    assert!(!holds_kind(&state, "user-input.resolved"), "the closing row really has aged out");
    let state = apply_domain_event(state, &appended(asked_row));
    assert_eq!(state.pending.user_inputs, []);
}

/// a RECYCLED request id opens a fresh card even across retention
#[test]
fn a_recycled_request_id_opens_a_fresh_card() {
    // The other side of the same rule: a provider that reuses an id for a genuinely new request must not have it swallowed by the
    // old tombstone.
    reset();
    let mut events = vec![
        created(),
        appended(activity("approval.requested", json!({ "requestId": "codex-T-1", "requestType": "command_execution_approval" }))),
        appended(activity("approval.resolved", json!({ "requestId": "codex-T-1", "decision": "accept" }))),
    ];
    events.extend(noise(PAST_THE_PARENT_TRIM));
    let state = fold(&events);
    assert!(!holds_kind(&state, "approval.resolved"), "the closing row really has aged out");
    let state = apply_domain_event(
        state,
        &appended(activity(
            "approval.requested",
            json!({
                "requestId": "codex-T-1",
                "requestKind": "file-change",
                "requestType": "file_change_approval",
                "detail": "/w/p/r2-card.txt"
            }),
        )),
    );
    assert_eq!(
        state.pending.approvals.iter().map(|entry| (entry.request_id.as_str(), entry.request_kind)).collect::<Vec<_>>(),
        [("codex-T-1", ProviderRequestKind::FileChange)],
        "a new request stamped after the tombstone must render"
    );
}

/// retention that drops a request row re-derives pending on that very event
#[test]
fn retention_that_drops_a_request_rederives_pending() {
    // An unrelated append that pushes an open approval out of the window must not leave `pending` referencing a row no longer in
    // the fold.
    reset();
    let mut events = vec![
        created(),
        appended(activity("approval.requested", json!({ "requestId": "R1", "requestType": "command_execution_approval" }))),
    ];
    // Batch retention: the approval is the oldest of LIMIT + SLACK droppable parent rows, past the limit, but nothing trims before
    // the slack is used up.
    events.extend(noise(500 + 50 - 1));
    let state = fold(&events);
    assert_eq!(state.pending.approvals.len(), 1, "still inside the window");

    // One more unrelated row trips the trim, which takes the approval with it.
    let state =
        apply_domain_event(state, &appended(activity_with_id("tool.started", json!({ "toolUseId": "last" }), "last")));
    assert!(!holds_kind(&state, "approval.requested"), "the approval row was dropped by retention");
    assert_eq!(state.pending.approvals, [], "pending must not keep referencing a row the fold no longer holds");
}

/// the roster re-derives on task rows and interrupts live rows when the session dies
#[test]
fn the_roster_rederives_and_a_dead_session_interrupts_it() {
    reset();
    let state = fold(&[
        created(),
        session_set(Running, Some("T-1")),
        appended(activity("task.started", agent_task("t1", json!({ "title": "Reviewer" })))),
    ]);
    assert_eq!(state.roster[0].status, RuntimeSubagentStatus::Running);

    let state = apply_domain_event(state, &session_set(Stopped, None));
    assert_eq!(state.roster[0].status, RuntimeSubagentStatus::Interrupted, "a dead session orphans live agents");
}

// --- revert ---

struct LiveTurnOptions {
    /// The count this turn's checkpoint is captured at; `None` captures none.
    checkpoint: Option<i64>,
    /// Whether `turn-start-requested` names the prompt.
    link_prompt: bool,
    /// A second user message sent while the turn runs (steering).
    steer: bool,
}

/// The defaults for turn `n`: a checkpoint at `n`, the prompt named, no steer.
fn plain(n: i64) -> LiveTurnOptions {
    LiveTurnOptions { checkpoint: Some(n), link_prompt: true, steer: false }
}

/// One live turn as the host writes it: the prompt is persisted with no turn id (the provider has not minted one yet), the turn row
/// adopts the provider's id from `session-set`, and a checkpoint lands after the settle.
fn live_turn_with(n: i64, options: LiveTurnOptions) -> Vec<DomainEvent> {
    let turn_id = format!("T-{n}");
    let turn = Some(turn_id.as_str());
    let (prompt, answer) = (format!("user:{n}"), format!("assistant:{n}"));
    let mut events = vec![
        sent(&prompt, User, &format!("ask {n}"), false, None),
        turn_start(if options.link_prompt { &prompt } else { "" }),
        session_set(Running, turn),
        sent(&answer, Assistant, &format!("answer {n}"), false, turn),
    ];
    if options.steer {
        // Sent while the turn runs: it rides the ACTIVE turn's id and opens no turn of its own, so no `turn-start-requested` names
        // it.
        events.push(sent(&format!("steer:{n}"), User, &format!("and also {n}"), false, turn));
    }
    events.push(appended(ThreadActivityItem {
        turn_id: Some(turn_id.clone()),
        ..activity_with_id("tool.completed", json!({ "toolUseId": format!("tu-{n}") }), &format!("act-{n}"))
    }));
    events.push(session_set(Ready, None));
    if let Some(checkpoint) = options.checkpoint {
        events.push(ev(ThreadTurnDiffCompletedPayload {
            assistant_message_id: Some(answer),
            completed_at: format!("2026-01-0{n}T00:00:00.000Z"),
            ..diff_payload(checkpoint, turn)
        }));
    }
    events
}

fn live_turn(n: i64) -> Vec<DomainEvent> {
    live_turn_with(n, plain(n))
}

fn thread_with_turns(count: i64, options: impl Fn(i64) -> LiveTurnOptions) -> Vec<DomainEvent> {
    let mut events = vec![created()];
    events.extend((1..=count).flat_map(|n| live_turn_with(n, options(n))));
    events
}

fn thread_with_three_turns() -> Vec<DomainEvent> {
    thread_with_turns(3, plain)
}

/// `fold([...events, ...more])`.
fn fold_with(mut events: Vec<DomainEvent>, more: impl IntoIterator<Item = DomainEvent>) -> ThreadFoldState {
    events.extend(more);
    fold(&events)
}

fn user_message_ids(state: &ThreadFoldState) -> Vec<&str> {
    messages(&state.items).iter().filter(|message| message.role == User).map(|message| message.id.as_str()).collect()
}

fn ambient_warning() -> DomainEvent {
    appended(activity_with_id("runtime.warning", json!({ "message": "ambient" }), "no-turn"))
}

/// a revert truncates by retained turn id and recomputes the latest turn
#[test]
fn a_revert_truncates_by_retained_turn_id() {
    reset();
    let events = thread_with_three_turns();
    let state = fold_with(events, [reverted(2)]);
    assert_eq!(checkpoint_counts(&state), [1, 2]);
    assert_eq!(message_ids(&state), ["user:1", "assistant:1", "user:2", "assistant:2"]);
    assert_eq!(activity_ids(&state), ["act-1", "act-2"]);
    assert_eq!(head(&state).turn_count, 2);
    let last = state.turns.last().unwrap();
    assert_eq!(last.turn_id.as_deref(), Some("T-2"));
    assert_eq!(last.state, TurnState::Completed);
}

/// turn-less rows survive a revert
#[test]
fn turnless_rows_survive_a_revert() {
    reset();
    let events = thread_with_three_turns();
    let state = fold_with(events, [ambient_warning(), reverted(1)]);
    assert!(activity_ids(&state).contains(&"no-turn"), "an activity with no turn id is never truncated");
    // The prompts carry no turn id by construction; each follows the turn that names it as its `user_message_id`, and the assistant
    // messages follow their turn id, so only turn 1's survive on either side.
    assert_eq!(user_message_ids(&state), ["user:1"]);
    let answers: Vec<_> = messages(&state.items).into_iter().filter(|m| m.role == Assistant).map(|m| m.id.as_str()).collect();
    assert_eq!(answers, ["assistant:1"]);
}

/// the fallback pass is bounded at `target` per role
#[test]
fn the_fallback_pass_is_bounded_per_role() {
    reset();
    // Three turns whose USER prompts were all persisted before the provider minted a turn id, and which NO turn row names: the first
    // pass sees none of them, so the fallback is what brings the surviving turns' prompts back, and only as many as the target.
    let events = thread_with_turns(3, |n| LiveTurnOptions { link_prompt: false, ..plain(n) });
    let state = fold_with(events, [reverted(2)]);
    assert_eq!(user_message_ids(&state), ["user:1", "user:2"]);
}

/// a message whose turn was truncated is never restored by the fallback
#[test]
fn a_message_of_a_truncated_turn_is_never_restored() {
    reset();
    // Every message carries a turn id, but NO checkpoint does (and no turn row exists, so this is the legacy checkpoint path), so
    // nothing is in the retained set and the fallback has nothing it is allowed to restore.
    let mut events = vec![created()];
    for n in 1..=3 {
        events.push(sent(&format!("user:{n}"), User, &format!("ask {n}"), false, Some(&format!("T-{n}"))));
        events.push(diff(n, None));
    }
    events.push(reverted(2));
    assert_eq!(message_ids(&fold(&events)), Vec::<&str>::new());
}

/// a revert re-derives pending and roster from the surviving activities
#[test]
fn a_revert_rederives_pending_and_roster() {
    reset();
    let events = thread_with_three_turns();
    let late_agent = appended(ThreadActivityItem {
        turn_id: Some("T-3".into()),
        ..activity_with_id("task.started", agent_task("late-agent", json!({})), "task")
    });
    let approval = appended(ThreadActivityItem {
        turn_id: Some("T-3".into()),
        ..activity("approval.requested", json!({ "requestId": "R3", "requestType": "command_execution_approval" }))
    });
    let before = fold_with(events, [late_agent, approval]);
    assert_eq!((before.pending.approvals.len(), before.roster.len()), (1, 1));
    let state = apply_domain_event(before, &reverted(1));
    assert!(state.pending.approvals.is_empty(), "an approval card owned by a truncated turn is gone");
    assert!(state.roster.is_empty(), "a roster row owned by a truncated turn is gone");
}

// A revert's `turn_count` is the number of STARTED turns kept (`turns`), never a checkpoint count: the checkpoint list is empty,
// sparse or densely renumbered exactly where a rewind matters.

#[track_caller]
fn assert_two_turns_and_no_checkpoint(state: &ThreadFoldState) {
    assert_eq!(*state.checkpoints, []);
    assert_eq!(message_ids(state), ["user:1", "assistant:1", "user:2", "assistant:2"]);
    assert_eq!(activity_ids(state), ["act-1", "act-2"]);
    assert_eq!(turn_ids(state), [Some("T-1"), Some("T-2")]);
    assert_eq!(head(state).turn_count, 2);
}

/// a revert on a thread with no checkpoints keeps exactly the first `target` turns
#[test]
fn a_revert_with_no_checkpoints_keeps_the_first_turns() {
    reset();
    // A non-git project captures nothing.
    let events = thread_with_turns(4, |n| LiveTurnOptions { checkpoint: None, ..plain(n) });
    assert_two_turns_and_no_checkpoint(&fold_with(events, [reverted(2)]));
}

/// densely numbered checkpoints go with their turns, not with their counts
#[test]
fn densely_numbered_checkpoints_go_with_their_turns() {
    reset();
    // An older host numbered the checkpoint list densely: counts 1 and 2 belong to the 3rd and 4th turns. Keeping two turns keeps
    // turns 1-2 and drops 3-4 together with both of their checkpoints.
    let events = thread_with_turns(4, |n| LiveTurnOptions { checkpoint: (n >= 3).then_some(n - 2), ..plain(n) });
    assert_two_turns_and_no_checkpoint(&fold_with(events, [reverted(2)]));
}

/// a sparse checkpoint list never reorders the retained turns
#[test]
fn a_sparse_checkpoint_list_never_reorders_the_turns() {
    reset();
    // Only turn 2 was captured. Its checkpoint survives with its turn, but it is not the latest turn: turn 3 is, and the rows stay in
    // start order with their own fields.
    let events = thread_with_turns(4, |n| LiveTurnOptions { checkpoint: (n == 2).then_some(1), ..plain(n) });
    let state = fold_with(events, [reverted(3)]);
    assert_eq!(
        state.turns.iter().map(|t| (t.turn_id.as_deref(), t.user_message_id.as_deref(), t.state)).collect::<Vec<_>>(),
        [
            (Some("T-1"), Some("user:1"), TurnState::Completed),
            (Some("T-2"), Some("user:2"), TurnState::Completed),
            (Some("T-3"), Some("user:3"), TurnState::Completed),
        ]
    );
    assert_eq!(state.checkpoints.iter().map(|entry| entry.turn_id.as_deref()).collect::<Vec<_>>(), [Some("T-2")]);
    assert_eq!(user_message_ids(&state), ["user:1", "user:2", "user:3"]);
}

/// a revert to zero turns keeps only the thread's turn-less rows
#[test]
fn a_revert_to_zero_keeps_only_turnless_rows() {
    reset();
    let events = thread_with_three_turns();
    let state = fold_with(events, [ambient_warning(), reverted(0)]);
    assert_eq!(message_ids(&state), Vec::<&str>::new());
    assert_eq!(activity_ids(&state), ["no-turn"]);
    assert_eq!(*state.turns, []);
    assert_eq!(*state.checkpoints, []);
    assert_eq!(head(&state).turn_count, 0);
}

/// a steer follows the turn it was steered into
#[test]
fn a_steer_follows_its_turn() {
    reset();
    let events = thread_with_turns(3, |n| LiveTurnOptions { steer: n == 2, ..plain(n) });
    let kept = fold_with(events.clone(), [reverted(2)]);
    assert_eq!(user_message_ids(&kept), ["user:1", "user:2", "steer:2"]);

    let dropped = fold_with(events, [reverted(1)]);
    assert_eq!(user_message_ids(&dropped), ["user:1"]);
}

/// a retained turn whose prompt no turn row names still keeps it (a /compact turn)
#[test]
fn a_compact_turn_keeps_its_prompt() {
    reset();
    // `/compact` is persisted with no `turn-start-requested`; the compaction reaches the fold only as the session's turn id, so the
    // fold synthesises that turn's row with no prompt to name. The bounded fallback restores it.
    let mut events = vec![created()];
    events.extend(live_turn(1));
    events.extend([
        sent("user:compact", User, "/compact", false, None),
        session_set(Running, Some("T-compact")),
        session_set(Ready, None),
    ]);
    events.extend(live_turn(3));
    events.push(reverted(2));
    let state = fold(&events);
    assert_eq!(turn_ids(&state), [Some("T-1"), Some("T-compact")]);
    assert_eq!(user_message_ids(&state), ["user:1", "user:compact"]);
    assert_eq!(state.checkpoints.iter().map(|entry| entry.turn_id.as_deref()).collect::<Vec<_>>(), [Some("T-1")]);
}

/// a prompt a dropped turn claims is never resurrected by the fallback
#[test]
fn a_prompt_a_dropped_turn_claims_is_never_resurrected() {
    reset();
    // A replayed history turn whose prompt could not be named (`""`) and which has no user message at all, then one live turn.
    // Keeping the history turn leaves the fallback one user message short, and the only turn-less prompt left belongs to the turn the
    // revert drops.
    let mut events = vec![
        created(),
        sent("history:assistant", Assistant, "an old answer", false, Some("H-1")),
        history_turn(Some("history:assistant")),
    ];
    events.extend(live_turn_with(2, LiveTurnOptions { checkpoint: None, ..plain(2) }));
    events.push(reverted(1));
    let state = fold(&events);
    assert_eq!(message_ids(&state), ["history:assistant"]);
    assert_eq!(turn_ids(&state), [Some("H-1")]);
}

/// the legacy fallback: with no started turn, a revert still truncates by checkpoint count
#[test]
fn the_legacy_fallback_truncates_by_checkpoint_count() {
    reset();
    // A log written before turns were recorded: checkpoints, but no turn rows. The checkpoints at or below the target name the
    // retained turns.
    let mut events = vec![created()];
    for n in 1..=3 {
        let turn_id = format!("T-{n}");
        events.push(sent(&format!("user:{n}"), User, &format!("ask {n}"), false, None));
        events.push(sent(&format!("assistant:{n}"), Assistant, &format!("answer {n}"), false, Some(&turn_id)));
        events.push(diff(n, Some(&turn_id)));
    }
    let before = fold(&events);
    assert_eq!(*before.turns, [], "no turn was ever recorded");

    let state = fold_with(events, [reverted(2)]);
    assert_eq!(checkpoint_counts(&state), [1, 2]);
    assert_eq!(message_ids(&state), ["user:1", "assistant:1", "user:2", "assistant:2"]);
    // The latest turn is synthesised from the last surviving checkpoint.
    let rows: Vec<_> = state.turns.iter().map(|turn| (turn.turn_id.as_deref(), turn.state)).collect();
    assert_eq!(rows, [(Some("T-2"), TurnState::Completed)]);
    assert_eq!(head(&state).turn_count, 2);
}

// --- snapshot ---

/// toThreadSnapshot projects the read shape
#[test]
fn to_thread_snapshot_projects_the_read_shape() {
    reset();
    let state = fold(&thread_with_three_turns());
    let snapshot = to_thread_snapshot(&state).unwrap();
    assert_eq!(snapshot.head.id, "thread-1");
    assert_eq!(snapshot.seq, state.seq);
    assert_eq!(
        messages(&snapshot.items).iter().map(|message| message.id.as_str()).collect::<Vec<_>>(),
        ["user:1", "assistant:1", "user:2", "assistant:2", "user:3", "assistant:3"]
    );
    assert_eq!(snapshot.checkpoints.len(), 3);
    assert_eq!(snapshot.pending, PendingRequests { approvals: vec![], user_inputs: vec![], origin: rt::Origin::new() });
}

/// toThreadSnapshot carries each turn's prompt through, before and after a revert
#[test]
fn to_thread_snapshot_carries_each_turns_prompt() {
    let prompts = |state: &ThreadFoldState| -> Vec<Option<String>> {
        to_thread_snapshot(state).unwrap().turns.into_iter().map(|turn| turn.user_message_id).collect()
    };
    reset();
    let events = thread_with_three_turns();
    assert_eq!(prompts(&fold(&events)), ["user:1", "user:2", "user:3"].map(|id| Some(id.to_owned())));
    let reverted = fold_with(events, [reverted(2)]);
    assert_eq!(prompts(&reverted), ["user:1", "user:2"].map(|id| Some(id.to_owned())));
}

/// fold — the resume cursor outlives a session block that omits it (kept across a settle, replaced only explicitly)
#[test]
fn the_resume_cursor_outlives_a_block_that_omits_it() {
    let starting = |id: &str, turn_count: i64| {
        session_state(ThreadSessionState {
            provider_thread_id: Some(id.into()),
            resume_cursor: Some(json!({ "resume": id, "turnCount": turn_count })),
            ..session(Starting, None)
        })
    };
    reset();
    let state = fold(&[created(), starting("e5914086", 0), session_set(Ready, None)]);
    let kept = &head(&state).session;
    assert_eq!(kept.resume_cursor, Some(json!({ "resume": "e5914086", "turnCount": 0 })));
    assert_eq!(kept.provider_thread_id.as_deref(), Some("e5914086"));
    assert_eq!(kept.status, Ready);

    let state = apply_domain_event(state, &starting("new", 1));
    assert_eq!(head(&state).session.resume_cursor, Some(json!({ "resume": "new", "turnCount": 1 })));
    assert_eq!(head(&state).session.provider_thread_id.as_deref(), Some("new"));
}

// --- an approval answered, its resolution still on its way ---

fn approval_opened(request_id: &str, created_at: Option<&str>) -> DomainEvent {
    let payload = json!({ "requestId": request_id, "requestType": "command_execution_approval" });
    appended(activity_at("approval.requested", payload, created_at))
}

fn approval_answer(request_id: &str) -> ThreadApprovalResponseRequestedPayload {
    ThreadApprovalResponseRequestedPayload { request_id: request_id.into(), decision: ApprovalDecision::Accept, origin: rt::Origin::new() }
}

fn answered_ids(answered: &Option<Rc<IndexMap<String, String>>>) -> Vec<&str> {
    answered.as_ref().unwrap().keys().map(String::as_str).collect()
}

/// an answer to a pending approval is remembered until the approval resolves
#[test]
fn an_answer_to_a_pending_approval_is_remembered() {
    reset();
    let mut state = fold(&[
        created(),
        approval_opened("r1", None),
        approval_opened("r2", None),
        ev(approval_answer("r1")),
        ev(approval_answer("nobody")),
    ]);
    assert_eq!(answered_ids(&state.answered_approvals), ["r1"], "only a pending approval's answer counts");
    assert_eq!(state.pending.approvals.len(), 2, "the card stays pending until the provider resolves it");

    // The provider's resolution closes the card and forgets the answer.
    let resolved = activity("approval.resolved", json!({ "requestId": "r1", "decision": "accept" }));
    state = apply_domain_event(state, &appended(resolved));
    assert!(answered_ids(&state.answered_approvals).is_empty());

    // A failed answer (not a stale request) leaves the card open to answer again.
    state = apply_domain_event(state, &ev(approval_answer("r2")));
    assert_eq!(answered_ids(&state.answered_approvals), ["r2"]);
    let failed = activity("provider.approval.respond.failed", json!({ "requestId": "r2", "detail": "transport closed" }));
    state = apply_domain_event(state, &appended(failed));
    assert!(answered_ids(&state.answered_approvals).is_empty());
    assert!(state.pending.approvals.iter().any(|approval| approval.request_id == "r2"));
}

/// an answer to an older request under a recycled id does not answer the new one
#[test]
fn an_answer_under_a_recycled_id_does_not_answer_the_new_request() {
    reset();
    let state = fold(&[
        created(),
        approval_opened("codex-T-1", Some("2026-01-01T00:00:01.000Z")),
        ev_at(approval_answer("codex-T-1"), "2026-01-01T00:00:02.000Z"),
        // The provider restarted and reused the id for a new request before the old one resolved.
        approval_opened("codex-T-1", Some("2026-01-01T00:00:03.000Z")),
    ]);
    assert_eq!(state.pending.approvals.len(), 1);
    assert!(answered_ids(&state.answered_approvals).is_empty());
}

/// an answer to a pending question is remembered until it resolves, fails, or the id is reused
#[test]
fn an_answer_to_a_pending_question_is_remembered() {
    let question = |request_id: &str, created_at: Option<&str>| {
        let payload = json!({
            "requestId": request_id,
            "dismissible": false,
            "questions": [{ "id": "q", "header": "Q", "question": "Which?", "options": [{ "label": "a", "description": "" }] }]
        });
        appended(activity_at("user-input.requested", payload, created_at))
    };
    let answer = |request_id: &str| ThreadUserInputResponseRequestedPayload {
        request_id: request_id.into(),
        answers: json!({ "q": "a" }).as_object().unwrap().clone(),
        question_text_by_id: None,
        origin: rt::Origin::new(),
    };
    reset();
    let mut state = fold(&[created(), question("q1", None), question("q2", None), ev(answer("q1")), ev(answer("nobody"))]);
    assert_eq!(answered_ids(&state.answered_questions), ["q1"]);
    assert_eq!(state.pending.user_inputs.len(), 2);
    let told = to_thread_snapshot(&state).unwrap().answered_questions.unwrap();
    assert_eq!(told.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["q1"], "clients are told");

    let resolved = activity("user-input.resolved", json!({ "requestId": "q1", "answers": { "q": "a" } }));
    state = apply_domain_event(state, &appended(resolved));
    assert!(answered_ids(&state.answered_questions).is_empty());
    assert_eq!(to_thread_snapshot(&state).unwrap().answered_questions, None);

    state = apply_domain_event(state, &ev(answer("q2")));
    let failed = activity("provider.user-input.respond.failed", json!({ "requestId": "q2", "detail": "transport closed" }));
    state = apply_domain_event(state, &appended(failed));
    assert!(answered_ids(&state.answered_questions).is_empty(), "a failed answer can be given again");

    reset();
    let recycled = fold(&[
        created(),
        question("q9", Some("2026-01-01T00:00:01.000Z")),
        ev_at(answer("q9"), "2026-01-01T00:00:02.000Z"),
        question("q9", Some("2026-01-01T00:00:03.000Z")),
    ]);
    assert!(answered_ids(&recycled.answered_questions).is_empty());
}

// --- the Rust port's own invariants: a step changes the state it is given in place ---

/// No TS counterpart: there every step copies, here a clone shares its lists with the state that folds on. A kept clone never
/// moves, and the caches a state carries never change what it folds to.
#[test]
fn a_kept_state_never_moves_and_caches_change_nothing() {
    reset();
    let owned = |agent: &str, row: ThreadActivityItem| appended(ThreadActivityItem { agent_id: Some(agent.into()), ..row });
    let mut events = thread_with_turns(2, |n| LiveTurnOptions { steer: true, ..plain(n) });
    events.extend([
        session_set(Running, Some("T-3")),
        appended(activity_with_id("tool.started", json!({ "toolUseId": "call", "command": "make" }), "opening")),
        appended(activity_with_id("task.started", agent_task("agent", json!({})), "launch")),
        appended(activity_with_id("task.started", json!({ "taskId": "shell" }), "shell-start")),
        approval_opened("r1", None),
        ev(approval_answer("r1")),
    ]);
    for i in 0..600 {
        events.push(appended(activity_with_id("tool.output", json!({ "toolUseId": "call" }), &format!("out-{i}"))));
        if i % 2 == 0 {
            events.push(owned("agent", activity_with_id("tool.updated", json!({ "toolUseId": "own" }), &format!("own-{i}"))));
        }
        if i % 40 == 0 {
            events.push(appended(activity_with_id("task.progress", agent_task("agent", json!({ "summary": i })), "progress")));
            events.push(sent(&format!("m-{}", i / 80), Assistant, "delta", true, Some("T-3")));
        }
    }
    events.extend([session_set(Ready, None), reverted(1), sent("after", User, "again", false, None)]);

    let mut state = create_empty_thread_state();
    let mut trims = 0;
    for event in &events {
        let kept = state.clone();
        let before = format!("{kept:?}");
        let bare = apply_domain_event(ThreadFoldState { side: FoldSideTable::default(), ..state.clone() }, event);
        state = apply_domain_event(state, event);
        assert_eq!(state, bare, "seq {}", event.seq);
        assert_eq!(items_dropped_by_retention(&state), items_dropped_by_retention(&bare));
        assert_eq!(format!("{kept:?}"), before, "seq {}", event.seq);
        if !items_dropped_by_retention(&state).is_empty() {
            trims += 1;
            for id in ["opening", "launch", "shell-start"] {
                assert!(activity_ids(&state).contains(&id), "{id} still runs, or anchors its agent");
            }
        }
    }
    assert!(trims >= 2);
    assert_eq!(state, fold(&events), "folding in place gives what folding beside kept clones gives");
}

/// No TS counterpart: `{ ...incoming, resumeCursor, providerThreadId }` and `{ ...existing, attachments, … }` put what they add
/// last, whatever the rest of the block looks like.
#[test]
fn what_a_step_adds_to_a_block_comes_last() {
    reset();
    let logged = |kind: &str, payload: Value| {
        let DomainEvent { body, .. } = serde_json::from_value(json!({
            "eventId": "e", "threadId": "thread-1", "occurredAt": "2026-01-01T00:00:01.000Z", "commandId": null, "causationEventId": null,
            "metadata": {}, "type": kind, "payload": payload, "seq": 1,
        }))
        .unwrap();
        ev(body)
    };
    let state = fold(&[
        created(),
        logged("thread.session-set", json!({ "session": { "status": "running", "resumeCursor": { "n": 1 }, "providerThreadId": "p", "activeTurnId": "t" } })),
        logged("thread.session-set", json!({ "session": { "newer": 1, "status": "ready", "activeTurnId": null, "lastError": "e" } })),
        sent("m", Assistant, "a", true, None),
        logged("thread.message-sent", json!({ "messageId": "m", "role": "assistant", "text": "b", "streaming": true, "turnId": null, "messageKind": "answer" })),
        logged("thread.message-sent", json!({ "messageId": "m", "role": "assistant", "text": "", "streaming": false, "turnId": null, "context": [] })),
    ]);
    assert_eq!(
        rt::json::stringify(&head(&state).session),
        r#"{"newer":1,"status":"ready","activeTurnId":null,"lastError":"e","resumeCursor":{"n":1},"providerThreadId":"p"}"#
    );
    let row = rt::json::stringify(&state.items[0]);
    assert!(row.ends_with(r#""messageKind":"answer","context":[]}"#), "{row}");

    // An explicit null names a provider thread id: nothing is carried over it.
    let state = fold(&[
        created(),
        logged("thread.session-set", json!({ "session": { "status": "running", "activeTurnId": "t", "providerThreadId": "p" } })),
        logged("thread.session-set", json!({ "session": { "status": "ready", "activeTurnId": null, "providerThreadId": null } })),
    ]);
    assert_eq!(rt::json::stringify(&head(&state).session), r#"{"status":"ready","activeTurnId":null,"providerThreadId":null}"#);
}

#[test]
fn a_failed_session_names_its_error_last() {
    reset();
    let running = json!({ "session": { "status": "running", "activeTurnId": "t", "resumeCursor": { "n": 1 } } });
    let ready = json!({ "session": { "status": "ready", "activeTurnId": null } });
    let mut events = vec![created()];
    for payload in [running, ready] {
        events.push(ev(serde_json::from_value::<ThreadSessionSetPayload>(payload).unwrap()));
    }
    // The cursor read with the session, and the one the fold carried over: `{ ...session, lastError }` follows both.
    for at in [2, 3] {
        let failed = head(&fold(&events[..at])).session.clone().failed("boom".to_owned());
        assert_eq!(rt::json::stringify(&failed), r#"{"status":"error","activeTurnId":null,"resumeCursor":{"n":1},"lastError":"boom"}"#);
        // One it has already keeps its place.
        let again = failed.failed("again".to_owned());
        assert_eq!(rt::json::stringify(&again), r#"{"status":"error","activeTurnId":null,"resumeCursor":{"n":1},"lastError":"again"}"#);
    }
}

#[test]
fn a_thread_of_an_adapter_this_build_does_not_know_folds_and_keeps_its_name() {
    reset();
    let mut payload = rt::json::to_value(&created_payload());
    payload["adapter"] = json!("newer");
    let state = fold(&[ev(serde_json::from_value::<ThreadCreatedPayload>(payload).unwrap())]);
    let written = rt::json::to_value(&to_thread_snapshot(&state).unwrap());
    assert_eq!(written["head"]["adapter"], "newer");
    // What a daemon does with a host's snapshot.
    let read: ThreadSnapshotPayload = serde_json::from_value(written.clone()).unwrap();
    assert_eq!(rt::json::to_value(&read), written);
}

/// No TS counterpart: `meta.json` is what TS's literals and spreads write.
#[test]
fn a_head_is_written_in_the_key_order_of_its_literals() {
    let keys = |events: Vec<DomainEvent>| {
        let head = serde_json::to_value(head(&fold(events))).unwrap();
        head.as_object().unwrap().keys().skip_while(|key| *key != "turnCount").cloned().collect::<Vec<_>>().join(" ")
    };
    reset();
    let with_profile = ev(ThreadCreatedPayload { profile_id: Some("p1".into()), box_id: Some("b1".into()), ..created_payload() });
    assert_eq!(keys(vec![with_profile, ev(profile("p2"))]), "turnCount seq createdAt updatedAt profileId boxId");
    reset();
    let in_a_box = ev(ThreadCreatedPayload { box_id: Some("b1".into()), ..created_payload() });
    assert_eq!(keys(vec![in_a_box, ev(profile("p1"))]), "turnCount seq createdAt updatedAt boxId profileId");
}
