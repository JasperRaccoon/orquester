//! Port of apps/daemon/src/agent-host/adapters/codex/collab-relaunch.test.ts
//!
//! A collab child re-engaged after it settled launches again.
//!
//! The roster fold reopens a terminal agent only on a `task.started` naming a DIFFERENT launch id than the previous start did, and an `idle`
//! one on any start; a `task.progress` row is replaced in place at its first position and can reopen nothing. So the child's first start must
//! carry a launch id, and a settled child that works again must start again, under a new one.
//!
//! No capture spawns a child (fixtures README observation 19), so these drive the normaliser with frames of the protocol's shapes. They pin OUR
//! contract, not Codex's timing: which calls raise `interacted`, and when `completed` fires, are unverified.
use super::super::test_support::{CHILD, CHILD_PATH, PARENT, notify, parent_normaliser, payload, turn, type_of};
use super::*;
use orq_agent_host_ingestion_1::agent_host::ingestion::activities::{RuntimeEventToActivitiesOptions, runtime_event_to_activities};
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::{LivenessRegistryOptions, create_liveness_registry};
use orq_api_agent_chat_13::api_pkg::agent_chat::{BackgroundLiveness, RosterOptions, RuntimeSubagent, fold_subagent_activities};

const LAUNCH_ITEM: &str = "sub-launch";
const GRANDCHILD: &str = "grandchild-thread";
/// A run starting: its start, before its progress row.
const NEW_RUN: [&str; 2] = ["task.started", "task.progress:running"];

/// The parent's own `subAgentActivity` record about the child.
fn activity(normaliser: &CodexNormaliser, kind: &str, item_id: &str) -> Vec<RuntimeEventDraft> {
    let item = json!({ "type": "subAgentActivity", "id": item_id, "kind": kind, "agentThreadId": CHILD, "agentPath": CHILD_PATH });
    notify(normaliser, "item/completed", &json!({ "item": item, "threadId": PARENT, "turnId": "parent-turn", "completedAtMs": 0 }))
}

fn launch(normaliser: &CodexNormaliser) -> Vec<RuntimeEventDraft> {
    activity(normaliser, "started", LAUNCH_ITEM)
}

fn turn_started_of(normaliser: &CodexNormaliser, turn_id: &str, thread_id: &str) -> Vec<RuntimeEventDraft> {
    notify(normaliser, "turn/started", &json!({ "threadId": thread_id, "turn": turn(turn_id, "inProgress") }))
}

/// A turn of the child's own.
fn turn_started(normaliser: &CodexNormaliser, turn_id: &str) -> Vec<RuntimeEventDraft> {
    turn_started_of(normaliser, turn_id, CHILD)
}

fn turn_completed_of(normaliser: &CodexNormaliser, turn_id: &str, status: &str, thread_id: &str) -> Vec<RuntimeEventDraft> {
    notify(normaliser, "turn/completed", &json!({ "threadId": thread_id, "turn": turn(turn_id, status) }))
}

fn turn_completed(normaliser: &CodexNormaliser, turn_id: &str, status: &str) -> Vec<RuntimeEventDraft> {
    turn_completed_of(normaliser, turn_id, status, CHILD)
}

/// The task rows among `drafts`, as `type:status` (status only where set).
fn task_rows(drafts: &[RuntimeEventDraft]) -> Vec<String> {
    drafts
        .iter()
        .filter(|draft| type_of(draft).starts_with("task."))
        .map(|draft| payload(draft)["status"].as_str().map_or_else(|| type_of(draft), |status| format!("{}:{status}", type_of(draft))))
        .collect()
}

/// The first `task.started`, and its payload.
fn start_of(drafts: &[RuntimeEventDraft]) -> (Option<String>, TaskStartedPayload) {
    let start = drafts.iter().find_map(|draft| match &draft.body {
        RuntimeEventBody::TaskStarted(payload) => Some((draft.agent_id.clone(), payload.clone())),
        _ => None,
    });
    start.unwrap_or_else(|| panic!("no task.started in {:?}", task_rows(drafts)))
}

/// The prompt the first `task.started` carries.
fn prompt_of(drafts: &[RuntimeEventDraft]) -> Option<String> {
    start_of(drafts).1.prompt
}

/// Drafts as the session emits them: with an id, a thread and a time.
fn stamp(drafts: Vec<RuntimeEventDraft>, seq: &Cell<i64>) -> Vec<RuntimeEvent> {
    let stamped = drafts.into_iter().map(|draft| {
        seq.set(seq.get() + 1);
        draft.stamp(format!("e{}", seq.get()), "thread-1".to_owned(), "2026-09-24T00:00:00.000Z".to_owned())
    });
    stamped.collect()
}

/// The child's roster row, folded by ingestion's translation and the real roster fold.
fn roster_row(drafts: Vec<RuntimeEventDraft>) -> Rc<RuntimeSubagent> {
    let events = stamp(drafts, &Cell::new(0));
    let rows = events.iter().flat_map(|event| runtime_event_to_activities(event, RuntimeEventToActivitiesOptions::default()));
    let activities: Vec<_> = rows.map(Rc::new).collect();
    let mut roster = fold_subagent_activities(&activities, RosterOptions::default());
    roster.retain(|agent| agent.id == CHILD);
    roster.pop().expect("the child's roster row")
}

// A settled child's own turn launches it again (I2)

/// "after ${label}: a start under a new id, before the run's progress row"
#[test]
fn a_settled_child_starts_again() {
    // Every way a child's run can settle, each after the launch's first turn.
    type Settle = fn(&CodexNormaliser);
    let settles: [(&str, Settle); 4] = [
        ("its own turn/completed", |n| {
            turn_completed(n, "child-turn-1", "completed");
        }),
        ("subAgentActivity completed", |n| {
            turn_completed(n, "child-turn-1", "completed");
            activity(n, "completed", "sub-completed");
        }),
        ("subAgentActivity interrupted", |n| {
            turn_completed(n, "child-turn-1", "interrupted");
            activity(n, "interrupted", "sub-interrupted");
        }),
        ("its thread/closed", |n| {
            notify(n, "thread/closed", &json!({ "threadId": CHILD }));
        }),
    ];
    for (label, settle) in settles {
        let normaliser = parent_normaliser();
        let (_, launched) = start_of(&launch(&normaliser));
        turn_started(&normaliser, "child-turn-1");
        settle(&normaliser);

        let events = turn_started(&normaliser, "child-turn-2");
        assert_eq!(task_rows(&events), NEW_RUN, "after {label}");
        let (agent_id, relaunch) = start_of(&events);
        assert_eq!(relaunch.task_id, CHILD);
        assert!(relaunch.linkage.tool_use_id.is_some());
        assert_ne!(relaunch.linkage.tool_use_id, launched.linkage.tool_use_id, "after {label}");
        assert_eq!(agent_id.as_deref(), Some(CHILD));
        // The launch record's linkage, so the start reads like the first one.
        assert_eq!(relaunch.linkage.agent_path.as_deref(), Some(CHILD_PATH));
        assert_eq!(relaunch.linkage.title.as_deref(), Some("explorer"));
        assert_eq!(relaunch.description.as_deref(), Some("explorer"));
    }
}

/// "after a Stop closed ${label}: its next turn is a new run"
#[test]
fn a_stopped_child_starts_again() {
    // A Stop closes every live task `stopped` and then forgets the fleet (the session's `stop_background_work` → `forget_agents`); no end of
    // the child's own may follow: a launch whose turn had not begun has none to end, and an interrupt that never lands sends none.
    for mid_turn in [false, true] {
        let normaliser = parent_normaliser();
        launch(&normaliser);
        if mid_turn {
            turn_started(&normaliser, "child-turn-1");
        }
        normaliser.forget_agents();
        assert_eq!(task_rows(&turn_started(&normaliser, "child-turn-2")), NEW_RUN, "mid-turn: {mid_turn}");
    }
}

/// "subAgentActivity ${kind} before the child's first turn: that turn is new"
#[test]
fn a_turn_after_an_end_record_is_new() {
    // An end record settles a run on its own, with no turn of the child's seen.
    for kind in ["completed", "interrupted"] {
        let normaliser = parent_normaliser();
        launch(&normaliser);
        activity(&normaliser, kind, &format!("sub-{kind}"));
        assert_eq!(task_rows(&turn_started(&normaliser, "child-turn-1")), NEW_RUN, "{kind}");
    }
}

/// "a turn before the launch record: two starts in ONE run, the second only metadata"
#[test]
fn a_turn_before_the_launch_record_is_one_run() {
    // The order of `subAgentActivity started` against the child's own notifications is unverified (fixtures README observation 19). A child
    // whose turn comes first is one this session never saw launched, so its turn starts it; the launch record then starts it again. The fold
    // finds the agent running at that second start and only fills its metadata.
    let normaliser = parent_normaliser();
    let mut events = turn_started(&normaliser, "child-turn-1");
    events.extend(launch(&normaliser));
    assert_eq!(task_rows(&events), ["task.started", "task.progress:running", "task.started"]);

    let row = roster_row(events);
    assert_eq!(json!(row.status), "running");
    assert_eq!(row.activation_count, 1, "one run, not two");
    assert_eq!(row.title, "explorer", "the launch record's name fills in the metadata");
}

/// "a child launched before this session (a host restart) starts on its turn"
#[test]
fn a_child_of_an_earlier_session_starts_on_its_turn() {
    assert_eq!(task_rows(&turn_started(&parent_normaliser(), "child-turn-9")), NEW_RUN);
}

/// "the parent turn that re-engages a settled child reports subagents"
#[test]
fn the_re_engaging_turn_reports_subagents() {
    let normaliser = parent_normaliser();
    turn_started_of(&normaliser, "parent-turn-1", PARENT);
    launch(&normaliser);
    turn_started(&normaliser, "child-turn-1");
    turn_completed(&normaliser, "child-turn-1", "completed");
    turn_completed_of(&normaliser, "parent-turn-1", "completed", PARENT);

    turn_started_of(&normaliser, "parent-turn-2", PARENT);
    activity(&normaliser, "interacted", "sub-interacted");
    turn_started(&normaliser, "child-turn-2");
    let settled = turn_completed_of(&normaliser, "parent-turn-2", "completed", PARENT);
    let completed = settled.iter().find(|draft| type_of(draft) == "turn.completed").expect("the turn's end");
    assert_eq!(payload(completed)["tokenUsage"]["hasSubagents"], true);
}

// An end record never ends a run a relaunch opened (I4)
//
// How `subAgentActivity` records are ordered against the child's own notifications is unverified (fixtures README observation 19). A
// `completed`/`interrupted` record that arrives while a turn a relaunch opened is in progress is about the run before: it writes no end, which
// would settle the NEW run, and the run ends at its own `turn/completed`.

/// The record's kind, which is the turn's status too; the row of the run's own end; the row of the record's.
const END_RECORDS: [(&str, &str, &str); 2] = [
    ("completed", "task.updated:idle", "task.completed:completed"),
    ("interrupted", "task.updated:interrupted", "task.completed:stopped"),
];

/// Launched, one run settled by its own turn: the child's next turn is a relaunch.
fn settled_child() -> CodexNormaliser {
    let normaliser = parent_normaliser();
    launch(&normaliser);
    turn_started(&normaliser, "child-turn-1");
    turn_completed(&normaliser, "child-turn-1", "completed");
    normaliser
}

/// [`settled_child`], and the child's next turn.
fn relaunched() -> CodexNormaliser {
    let normaliser = settled_child();
    turn_started(&normaliser, "child-turn-2");
    normaliser
}

/// "subAgentActivity ${kind} DURING the relaunched turn writes no end; the turn's does"
#[test]
fn an_end_record_during_a_relaunch_writes_no_end() {
    for (kind, run_end, _) in END_RECORDS {
        let normaliser = relaunched();
        assert!(task_rows(&activity(&normaliser, kind, &format!("sub-{kind}"))).is_empty(), "{kind}");
        assert_eq!(task_rows(&turn_completed(&normaliser, "child-turn-2", kind)), [run_end]);
        // Settled all the same: its next turn launches it again.
        assert_eq!(task_rows(&turn_started(&normaliser, "child-turn-3")), NEW_RUN);
    }
}

/// "subAgentActivity ${kind} AFTER the relaunched turn's own end is the run's end"
#[test]
fn an_end_record_after_a_relaunch_ends_it() {
    for (kind, _, end) in END_RECORDS {
        let normaliser = relaunched();
        turn_completed(&normaliser, "child-turn-2", kind);
        assert_eq!(task_rows(&activity(&normaliser, kind, &format!("sub-{kind}"))), [end]);
    }
}

/// "subAgentActivity ${kind} during the LAUNCH's first turn still ends that run"
#[test]
fn an_end_record_during_the_launch_ends_it() {
    for (kind, _, end) in END_RECORDS {
        let normaliser = parent_normaliser();
        launch(&normaliser);
        turn_started(&normaliser, "child-turn-1");
        assert_eq!(task_rows(&activity(&normaliser, kind, &format!("sub-{kind}"))), [end]);
    }
}

// Interacted is no evidence of a run

/// "interacted alone does not make a settled agent live; its own turn does"
#[test]
fn an_interaction_starts_no_run() {
    // `send_message` "does not trigger a new turn": an interaction that is not followed by one left the thread reading "working" with nothing
    // to end it.
    let normaliser = parent_normaliser();
    let registry = create_liveness_registry(LivenessRegistryOptions::default());
    let seq = Cell::new(0);
    let observe = |drafts: Vec<RuntimeEventDraft>| stamp(drafts, &seq).iter().for_each(|event| registry.observe(event));
    observe(launch(&normaliser));
    observe(turn_started(&normaliser, "child-turn-1"));
    observe(turn_completed(&normaliser, "child-turn-1", "completed"));
    observe(activity(&normaliser, "completed", "sub-completed"));
    assert_eq!(registry.liveness("thread-1"), None);

    observe(activity(&normaliser, "interacted", "sub-interacted"));
    assert_eq!(registry.liveness("thread-1"), None, "an interaction starts no run");

    observe(turn_started(&normaliser, "child-turn-2"));
    assert_eq!(registry.liveness("thread-1"), Some(BackgroundLiveness::Working));
    observe(turn_completed(&normaliser, "child-turn-2", "completed"));
    assert_eq!(registry.liveness("thread-1"), None);
}

// A child's start carries the prompt its collab call gave it (§7.6)

/// A collab tool call: `prompt` is "Prompt text sent as part of the collab tool call, when available", and `receiverThreadIds` names the agents
/// it addresses: for a spawn, "the newly spawned agent" (`ThreadItem`).
#[derive(Clone, Copy)]
struct Call<'a> {
    id: &'a str,
    tool: &'a str,
    receivers: &'a [&'a str],
    prompt: Option<&'a str>,
    /// The sending thread, and its own turn the call runs in.
    thread_id: &'a str,
    turn_id: &'a str,
}

impl<'a> Call<'a> {
    /// A call of the parent's, in `parent-turn`.
    fn new(id: &'a str, tool: &'a str, receivers: &'a [&'a str], prompt: &'a str) -> Self {
        Self { id, tool, receivers, prompt: Some(prompt), thread_id: PARENT, turn_id: "parent-turn" }
    }

    fn send(&self, normaliser: &CodexNormaliser, method: &str, status: &str) -> Vec<RuntimeEventDraft> {
        let item = json!({
            "type": "collabAgentToolCall", "id": self.id, "tool": self.tool, "status": status, "senderThreadId": self.thread_id,
            "receiverThreadIds": self.receivers, "prompt": self.prompt, "model": null, "reasoningEffort": null, "agentsStates": {},
        });
        let stamp = if method == "item/started" { "startedAtMs" } else { "completedAtMs" };
        notify(normaliser, method, &json!({ "item": item, "threadId": self.thread_id, "turnId": self.turn_id, stamp: 0 }))
    }

    fn started(&self, normaliser: &CodexNormaliser) {
        self.send(normaliser, "item/started", "inProgress");
    }

    fn completed(&self, normaliser: &CodexNormaliser) {
        self.ended(normaliser, "completed");
    }

    fn ended(&self, normaliser: &CodexNormaliser, status: &str) {
        self.send(normaliser, "item/completed", status);
    }
}

const SPAWN: &str = "Survey packages/ui and list every store.";
const REFACTOR: &str = "Refactor the store.";

/// "a spawn naming the child as its receiver: the launch record's start carries the spawn's prompt"
#[test]
fn a_launch_carries_the_spawns_prompt() {
    let normaliser = parent_normaliser();
    Call::new("call-spawn", "spawnAgent", &[], SPAWN).started(&normaliser);
    Call::new("call-spawn", "spawnAgent", &[CHILD], SPAWN).completed(&normaliser);
    assert_eq!(prompt_of(&launch(&normaliser)).as_deref(), Some(SPAWN));
}

/// "a spawn that is the launch record's own call — the same item id — before it names a receiver"
#[test]
fn a_launch_carries_its_own_calls_prompt() {
    let normaliser = parent_normaliser();
    Call::new(LAUNCH_ITEM, "spawnAgent", &[], SPAWN).started(&normaliser);
    assert_eq!(prompt_of(&launch(&normaliser)).as_deref(), Some(SPAWN));
}

/// "a follow-up re-engaging a settled child: the relaunch carries ITS prompt, once, and never the launch's"
#[test]
fn a_relaunch_carries_the_follow_ups_prompt() {
    let normaliser = parent_normaliser();
    Call::new("call-spawn", "spawnAgent", &[CHILD], SPAWN).completed(&normaliser);
    assert_eq!(prompt_of(&launch(&normaliser)).as_deref(), Some(SPAWN));
    turn_started(&normaliser, "child-turn-1");
    turn_completed(&normaliser, "child-turn-1", "completed");

    let follow_up = Call::new("call-followup", "followupTask", &[CHILD], "Now list the hooks too.");
    follow_up.started(&normaliser);
    assert_eq!(prompt_of(&turn_started(&normaliser, "child-turn-2")).as_deref(), follow_up.prompt);

    // The call's own completion, and a later run nothing prompted: no prompt.
    follow_up.completed(&normaliser);
    turn_completed(&normaliser, "child-turn-2", "completed");
    follow_up.completed(&normaliser);
    assert_eq!(prompt_of(&turn_started(&normaliser, "child-turn-3")), None);
}

/// "input sent to a child mid-run joins that run: no later start carries it"
#[test]
fn input_mid_run_joins_that_run() {
    let normaliser = parent_normaliser();
    launch(&normaliser);
    turn_started(&normaliser, "child-turn-1");
    Call::new("call-input", "sendInput", &[CHILD], "Also check tests.").started(&normaliser);
    turn_completed(&normaliser, "child-turn-1", "completed");
    assert_eq!(prompt_of(&turn_started(&normaliser, "child-turn-2")), None);
}

/// "a call that starts no work — a wait, a message — gives no start its text"
#[test]
fn a_call_that_starts_no_work_prompts_nothing() {
    let normaliser = parent_normaliser();
    Call { prompt: None, ..Call::new("call-wait", "wait", &[CHILD], "") }.completed(&normaliser);
    Call::new("call-message", "sendMessage", &[CHILD], "FYI.").completed(&normaliser);
    assert_eq!(prompt_of(&launch(&normaliser)), None);
}

/// "a child this session never saw launched: its first turn's start carries the call that addressed it"
#[test]
fn an_unlaunched_childs_start_carries_its_call() {
    let normaliser = parent_normaliser();
    Call::new("call-spawn", "spawnAgent", &[CHILD], SPAWN).completed(&normaliser);
    assert_eq!(prompt_of(&turn_started(&normaliser, "child-turn-1")).as_deref(), Some(SPAWN));
}

/// "a grandchild: a child's own spawn gives the grandchild's first start its prompt"
#[test]
fn a_grandchilds_start_carries_the_childs_spawn() {
    let normaliser = parent_normaliser();
    launch(&normaliser);
    turn_started(&normaliser, "child-turn-1");
    Call { thread_id: CHILD, ..Call::new("call-inner", "spawnAgent", &[GRANDCHILD], "Read one file.") }.completed(&normaliser);
    let (_, start) = start_of(&turn_started_of(&normaliser, "grandchild-turn-1", GRANDCHILD));
    assert_eq!(start.task_id, GRANDCHILD);
    assert_eq!(start.prompt.as_deref(), Some("Read one file."));
}

/// "a call that fails prompts nothing: the child's next run, which no call prompted, carries no prompt"
#[test]
fn a_failed_call_prompts_nothing() {
    let normaliser = settled_child();
    let call = Call::new("call-failed", "followupTask", &[CHILD], "Delete the old fixtures.");
    call.started(&normaliser);
    call.ended(&normaliser, "failed");
    assert_eq!(prompt_of(&turn_started(&normaliser, "child-turn-2")), None);
}

// Each mechanism that keeps a stale prompt off a later run is pinned on its own below: remove any one and exactly its test fails.

/// "a call the server ends `interrupted` prompts nothing — with no Stop and no turn's end"
#[test]
fn an_interrupted_call_prompts_nothing() {
    // The binding's other way a call does not complete (whatever raises it: not captured). Its end names its prompt and receivers again, and
    // nothing else (no Stop, no turn's end) would drop what it left waiting.
    let normaliser = settled_child();
    let call = Call::new("call-interrupted", "followupTask", &[CHILD], REFACTOR);
    call.started(&normaliser);
    call.ended(&normaliser, "interrupted");
    assert_eq!(prompt_of(&turn_started(&normaliser, "child-turn-2")), None);
}

/// "a call that fails after one receiver's run took its prompt still drops what it left for another"
#[test]
fn a_failed_call_drops_the_other_receivers_prompt() {
    const OTHER: &str = "other-child-thread";
    let normaliser = parent_normaliser();
    for child in [CHILD, OTHER] {
        turn_started_of(&normaliser, &format!("{child}-turn-1"), child);
        turn_completed_of(&normaliser, &format!("{child}-turn-1"), "completed", child);
    }
    let call = Call::new("call-both", "sendInput", &[CHILD, OTHER], "Both of you: rebase.");
    call.started(&normaliser);
    assert_eq!(prompt_of(&turn_started(&normaliser, "child-turn-2")).as_deref(), Some("Both of you: rebase."));
    call.ended(&normaliser, "failed");
    assert_eq!(prompt_of(&turn_started_of(&normaliser, "other-turn-2", OTHER)), None);
}

/// "a Stop with no turn running drops every prompt still waiting — a delivered call's included"
#[test]
fn a_stop_drops_every_waiting_prompt() {
    let normaliser = settled_child();
    let call = Call::new("call-delivered", "followupTask", &[CHILD], REFACTOR);
    call.started(&normaliser);
    call.completed(&normaliser);
    // The session-scoped Stop's (and the exit's) teardown: the open calls closed (this one is not open), then the agents forgotten. No later
    // end comes.
    normaliser.close_open_items(RuntimeItemStatus::Failed, None, None);
    normaliser.forget_agents();
    assert_eq!(prompt_of(&turn_started(&normaliser, "child-turn-2")), None);
}

/// The Stop a user presses while the parent's turn runs: `turn/interrupt`, which never reaches `forget_agents()`. The turn ends `interrupted`
/// and a call it abandons gets no `item/completed` of its own (fixtures README observation 5): the turn's end closes it `failed`
/// (`close_open_items`).
fn stopped_mid_call(call: &Call<'_>) -> CodexNormaliser {
    let normaliser = settled_child();
    turn_started_of(&normaliser, "parent-turn", PARENT);
    call.started(&normaliser);
    let closers = turn_completed_of(&normaliser, "parent-turn", "interrupted", PARENT);
    let closed = closers.iter().any(|draft| type_of(draft) == "item.completed" && draft.item_id.as_deref() == Some(call.id));
    assert!(closed, "precondition: the turn's end closes the call");
    normaliser
}

const ABANDONED: Call<'_> = Call {
    id: "call-abandoned",
    tool: "followupTask",
    receivers: &[CHILD],
    prompt: Some(REFACTOR),
    thread_id: PARENT,
    turn_id: "parent-turn",
};

/// "a Stop of the running parent turn drops what the calls it abandons left waiting"
#[test]
fn a_stop_mid_turn_drops_the_abandoned_prompts() {
    let normaliser = stopped_mid_call(&ABANDONED);
    assert_eq!(prompt_of(&turn_started(&normaliser, "child-turn-2")), None);
}

/// "a call its turn's end closed is spent: its own end, arriving later after all, records nothing"
#[test]
fn a_call_its_turn_closed_is_spent() {
    let normaliser = stopped_mid_call(&ABANDONED);
    ABANDONED.completed(&normaliser);
    assert_eq!(prompt_of(&turn_started(&normaliser, "child-turn-2")), None);
}

/// "a child's own call its interrupted turn abandons drops what it left for the grandchild"
#[test]
fn a_childs_abandoned_call_drops_its_prompt() {
    let normaliser = parent_normaliser();
    launch(&normaliser);
    turn_started(&normaliser, "child-turn-1");
    let call = Call::new("call-inner", "spawnAgent", &[GRANDCHILD], "Read one file.");
    Call { thread_id: CHILD, turn_id: "child-turn-1", ..call }.started(&normaliser);
    // The Stop interrupts the child's turn: it ends `interrupted`, and its open call gets no end of its own: the child's turn's end closes it.
    let closers = turn_completed(&normaliser, "child-turn-1", "interrupted");
    assert!(closers.iter().any(|draft| type_of(draft) == "item.completed"), "precondition: the child's call is closed");
    let (_, start) = start_of(&turn_started_of(&normaliser, "grandchild-turn-1", GRANDCHILD));
    assert_eq!(start.task_id, GRANDCHILD);
    assert_eq!(start.prompt, None);
}
