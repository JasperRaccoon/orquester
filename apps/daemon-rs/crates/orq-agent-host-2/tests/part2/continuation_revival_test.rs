//! Port of apps/daemon/src/agent-host/orchestration/continuation-revival.test.ts
//!
//! Host updates Phase 1, headlessly: which chats a restart continues and what the next host tells them. A "deploy" is
//! `/stop`'s marking pass, then the teardown's rows (every live task stopped), then the host's stop; a "crash" is the host stopped with no teardown at
//! all. The continue turn is the next host's `sendTurn`.
use crate::assert_matches_re;
use crate::support::{activities, adapter_from, command, count_calls, domain_event, head_of, ingest, runtime_event, sends_of, text};
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_2::agent_host::orchestration::testing::scripted_adapter::default_scripted_capabilities;
use orq_agent_host_2::agent_host::orchestration::testing::{
    FakeThreadStore, ScriptedAdapter, ScriptedAdapterOptions, ScriptedCallKind, ScriptedFailure, TestHost, TestHostOptions, TestThreadInput,
    create_test_host,
};
use orq_agent_host_boxes_1::agent_host::adapter::AgentAdapter;
use orq_agent_host_ingestion_1::agent_host::ingestion::activities::{RuntimeEventToActivitiesOptions, runtime_event_to_activities};
use orq_agent_host_orchestration_1::agent_host::orchestration::continuation_prompt::is_continuation_prompt;
use orq_agent_host_support_1::agent_host::host_protocol::{
    AUTO_CONTINUE_LOOP_MESSAGE, CONTINUATION_SEND_FAILED_MESSAGE, CRASH_RESUME_LIMIT_MESSAGE, CRASH_RESUME_SUMMARY,
};
use orq_agent_host_support_2::agent_host::support::deadline::DeadlineExceededError;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, AgentChatCommandName, ContinuationStoppedWork, ContinuationStoppedWorkKind, RuntimeEvent, RuntimeEventBody,
    RuntimeTurnState, ThreadHead, ThreadSessionStatus,
};
use rt::{Error, Promise, json, time};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const THREAD: &str = "revival-thread";
const HOUR: i64 = 60 * 60_000;

fn next_id(prefix: &str) -> String {
    thread_local!(static SEQ: Cell<i64> = const { Cell::new(0) });
    SEQ.set(SEQ.get() + 1);
    format!("{prefix}-{}", SEQ.get())
}

/// A provider stand-in that knows which of its tasks still run (the liveness probe).
#[derive(Clone)]
struct Provider {
    adapter: Rc<ScriptedAdapter>,
    live: Rc<RefCell<IndexSet<String>>>,
}
fn provider(first_turn: usize, id: AgentAdapterId, capabilities: AdapterCapabilities) -> Provider {
    let capabilities = AdapterCapabilities {
        wakes_on_background_completion: Some(id == AgentAdapterId::Claude),
        supports_task_stop: Some(true),
        ..capabilities
    };
    let adapter = adapter_from(first_turn, ScriptedAdapterOptions { id: Some(id), capabilities: Some(capabilities), ..Default::default() });
    let live = Rc::<RefCell<IndexSet<String>>>::default();
    let known = live.clone();
    adapter.overrides.background_task_live.set(Rc::new(move |_, task_id| Some(known.borrow().contains(task_id))));
    Provider { adapter, live }
}
fn claude(first_turn: usize) -> Provider {
    provider(first_turn, AgentAdapterId::Claude, default_scripted_capabilities())
}
fn grok(first_turn: usize) -> Provider {
    provider(first_turn, AgentAdapterId::Grok, AdapterCapabilities { background_shells_outlive_session: Some(true), ..default_scripted_capabilities() })
}
fn codex(first_turn: usize) -> Provider {
    provider(first_turn, AgentAdapterId::Codex, AdapterCapabilities { promptless_turn_continuation: Some(true), ..default_scripted_capabilities() })
}

/// The ingestion the real host runs, for the shapes these tests emit.
fn translate(host: &TestHost) {
    host.ingestion.translate.set(Rc::new(|event: &RuntimeEvent| {
        let envelope = |kind: &str, payload: Value| domain_event(&format!("ingest-{}", event.event_id), &event.thread_id, &event.created_at, kind, payload);
        match &event.body {
            RuntimeEventBody::TurnStarted(_) => {
                vec![envelope("thread.session-set", json!({ "session": { "status": "running", "activeTurnId": event.turn_id } }))]
            }
            RuntimeEventBody::TurnCompleted(payload) => {
                let status = if payload.state == RuntimeTurnState::Interrupted { "stopped" } else { "ready" };
                let settled = json!({ "session": { "status": status, "activeTurnId": null }, "turn": { "turnId": event.turn_id } });
                vec![envelope("thread.session-set", settled)]
            }
            RuntimeEventBody::SessionExited(_) => {
                vec![envelope("thread.session-set", json!({ "session": { "status": "stopped", "activeTurnId": null } }))]
            }
            _ => {
                let rows = runtime_event_to_activities(event, RuntimeEventToActivitiesOptions::default());
                rows.iter().map(|activity| envelope("thread.activity-appended", json!({ "activity": json::to_value(activity) }))).collect()
            }
        }
    }));
}

struct Scene {
    host: TestHost,
    provider: Provider,
    consumed: Promise<()>,
}

#[derive(Default)]
struct ServeOptions {
    store: Option<Rc<FakeThreadStore>>,
    opt_out: bool,
}

/// A host serving [`THREAD`], consuming its adapter's events. Without a store of an earlier host, the thread is created.
async fn serve_with(provider: Provider, options: ServeOptions) -> Scene {
    let opt_in = !options.opt_out;
    let id = provider.adapter.id();
    let create = options.store.is_none();
    let host = create_test_host(TestHostOptions {
        adapters: IndexMap::from([(id, provider.adapter.clone())]),
        store: options.store,
        continuation_enabled: Some(Rc::new(move |_| opt_in)),
        ..Default::default()
    });
    translate(&host);
    if create {
        let input = TestThreadInput { thread_id: Some(THREAD.to_owned()), ref_id: Some(id.as_str().to_owned()), ..Default::default() };
        host.create_thread(input).await.unwrap();
    }
    let consumed = host.orchestrator.consume(provider.adapter.clone());
    Scene { host, provider, consumed }
}
async fn serve(provider: Provider) -> Scene {
    serve_with(provider, ServeOptions::default()).await
}

impl Scene {
    /// An event of the thread, on `turn_id` when one is named.
    fn emit(&self, kind: &str, payload: Value, turn_id: Option<&str>) {
        let mut event = json!({ "eventId": next_id("ev"), "threadId": THREAD, "createdAt": self.host.clock.now_iso(), "type": kind, "payload": payload });
        if let Some(turn_id) = turn_id {
            event["turnId"] = turn_id.into();
        }
        self.provider.adapter.emit(runtime_event(event));
    }
    /// The provider's current turn id.
    fn turn_id(&self) -> String {
        self.provider.adapter.turn_ids.borrow().last().cloned().expect("a turn was sent")
    }
    fn head(&self) -> ThreadHead {
        head_of(&self.host.store, THREAD)
    }
    fn last_error(&self) -> Option<String> {
        self.head().session.last_error
    }
    fn sends(&self) -> Vec<String> {
        sends_of(&self.provider.adapter, THREAD).iter().map(|send| text(&send["input"]).to_owned()).collect()
    }
    fn starts(&self) -> usize {
        count_calls(&self.provider.adapter, ScriptedCallKind::StartSession)
    }
    async fn settle(&self) {
        self.host.settle().await.unwrap();
    }
    async fn turn_starts(&self) {
        self.emit("turn.started", json!({}), Some(&self.turn_id()));
        self.settle().await;
    }
    /// The user's turn, running; `work` tasks launched in it.
    async fn working_turn(&self, work: &[Task]) {
        command(&self.host, THREAD, AgentChatCommandName::Turn, json!({ "commandId": next_id("rv"), "input": "do the job, with subagents" })).await;
        self.settle().await;
        self.emit("turn.started", json!({}), Some(&self.turn_id()));
        for task in work {
            self.launch(task.task_id, task);
        }
        self.settle().await;
    }
    fn launch(&self, task_id: &str, task: &Task) {
        self.provider.live.borrow_mut().insert(task_id.to_owned());
        self.emit("task.started", json!({ "taskId": task_id, "taskType": task.task_type, "title": task.title }), None);
    }
    async fn turn_ends(&self) {
        self.turn_ends_as("completed", &self.turn_id()).await;
    }
    async fn turn_ends_as(&self, state: &str, turn_id: &str) {
        self.emit("turn.completed", json!({ "state": state }), Some(turn_id));
        self.settle().await;
    }
    /// `/stop`: the marking pass, then the teardown's rows: every live task stopped, a cut turn interrupted.
    async fn deploy(self) -> (Vec<String>, Rc<FakeThreadStore>) {
        let marked = self.host.orchestrator.mark_threads_for_continuation().await.unwrap();
        let live = self.provider.live.take();
        for task_id in live {
            // A shell its adapter leaves running (Grok) is closed as such, as the real teardown writes it.
            let left_running = self.provider.adapter.capabilities().background_shells_outlive_session == Some(true) && task_id.starts_with("shell");
            let mut payload = json!({ "taskId": task_id, "status": "stopped" });
            if left_running {
                payload["leftRunning"] = json!(true);
            }
            self.emit("task.completed", payload, None);
        }
        let head = self.host.store.heads.borrow().get(THREAD).cloned();
        if let Some(turn_id) = head.filter(|head| head.session.status == ThreadSessionStatus::Running).and_then(|head| head.session.active_turn_id) {
            self.turn_ends_as("interrupted", &turn_id).await;
        }
        self.settle().await;
        (marked, self.shut_down().await)
    }
    /// The host goes, writing nothing more: after [`Self::deploy`]'s teardown, or as a crash.
    async fn shut_down(self) -> Rc<FakeThreadStore> {
        self.provider.adapter.close();
        self.consumed.await;
        self.host.stop().await.unwrap();
        self.host.store
    }
}

/// The next host's boot: reconcile, and what it sent [`THREAD`].
async fn boot(store: Rc<FakeThreadStore>, provider: Provider) -> (Scene, Vec<String>) {
    let next = serve_with(provider, ServeOptions { store: Some(store), ..Default::default() }).await;
    next.host.orchestrator.reconcile().await;
    next.settle().await;
    let sends = next.sends();
    (next, sends)
}

struct Task {
    task_id: &'static str,
    task_type: &'static str,
    title: &'static str,
}
const SUBAGENT: Task = Task { task_id: "agent-1", task_type: "local_agent", title: "S34: shrink shipped player size" };
const SHELL: Task = Task { task_id: "shell-1", task_type: "local_bash", title: "Wait for F check completion" };
const NONE: [&str; 0] = [];

// a restart continues every chat that had live work

/// a running turn: continued, and told which subagents the restart stopped
#[rt::test]
async fn a_running_turn_is_continued_and_told_what_stopped() {
    let first = serve(claude(1)).await;
    first.working_turn(&[SUBAGENT]).await;
    let (marked, store) = first.deploy().await;
    assert_eq!(marked, [THREAD]);
    let stopped = ContinuationStoppedWork { name: SUBAGENT.title.to_owned(), kind: ContinuationStoppedWorkKind::Subagent, origin: rt::Origin::new() };
    assert_eq!(head_of(&store, THREAD).continue_after_restart.unwrap().stopped_work, Some(vec![stopped]));

    let (next, sends) = boot(store, claude(2)).await;
    assert_eq!(sends.len(), 1);
    assert!(sends[0].starts_with("Orquester restarted while you were working, so your last turn was cut short."), "{}", sends[0]);
    assert!(
        sends[0].contains(r#"The restart stopped these subagents: "S34: shrink shipped player size" (subagent). Relaunch the subagents"#),
        "{}",
        sends[0]
    );
    assert_eq!(next.head().continue_after_restart, None);
    next.shut_down().await;
}

/// a revival: the turn had ended, but its subagents still ran — the agent is woken to relaunch them
#[rt::test]
async fn a_revival_wakes_the_agent_to_relaunch_its_subagents() {
    let first = serve(claude(1)).await;
    first.working_turn(&[SUBAGENT, SHELL]).await;
    first.turn_ends().await;
    let (marked, store) = first.deploy().await;
    assert_eq!(marked, [THREAD], "marked although no turn runs");
    let marker = head_of(&store, THREAD).continue_after_restart.unwrap();
    assert!(marker.revival);
    assert_eq!(marker.turn_id, "turn-1", "it names the turn that ended");

    let (next, sends) = boot(store, claude(2)).await;
    assert_eq!(sends.len(), 1);
    assert!(
        sends[0].starts_with(
            "Orquester restarted while your subagents and background commands were still running. Continue where you left off."
        ),
        "{}",
        sends[0]
    );
    assert!(
        sends[0].contains(r#""S34: shrink shipped player size" (subagent), "Wait for F check completion" (background command)"#),
        "{}",
        sends[0]
    );
    assert_eq!(next.head().session.status, ThreadSessionStatus::Running);
    next.shut_down().await;
}

/// background commands alone revive a chat whose last turn ended less than 6 h before the stop
#[rt::test]
async fn background_commands_alone_revive_a_recent_chat() {
    let first = serve(claude(1)).await;
    first.working_turn(&[SHELL]).await;
    first.turn_ends().await;
    first.host.clock.advance(5 * HOUR);
    let (marked, store) = first.deploy().await;
    assert_eq!(marked, [THREAD]);
    let (next, sends) = boot(store, claude(2)).await;
    assert!(sends[0].starts_with("Orquester restarted while your background commands were still running."), "{}", sends[0]);
    next.shut_down().await;
}

/// …but not a days-old one: a dev server left running wakes nobody
#[rt::test]
async fn background_commands_do_not_revive_an_old_chat() {
    let first = serve(claude(1)).await;
    first.working_turn(&[SHELL]).await;
    first.turn_ends().await;
    first.host.clock.advance(7 * HOUR);
    assert_eq!(first.host.orchestrator.background_work_thread_ids(), [THREAD], "the shell still runs");
    let (marked, store) = first.deploy().await;
    assert_eq!(marked, NONE);
    let (next, sends) = boot(store, claude(2)).await;
    assert_eq!(sends, NONE);
    next.shut_down().await;
}

/// an opted-out project is never marked, revival or not
#[rt::test]
async fn an_opted_out_project_is_never_marked() {
    let first = serve_with(claude(1), ServeOptions { opt_out: true, ..Default::default() }).await;
    first.working_turn(&[SUBAGENT]).await;
    first.turn_ends().await;
    assert_eq!(first.deploy().await.0, NONE);
}

/// the user's Stop under way when the restart begins is not undone
#[rt::test]
async fn a_stop_under_way_is_not_undone() {
    let first = serve(claude(1)).await;
    first.working_turn(&[SUBAGENT]).await;
    command(&first.host, THREAD, AgentChatCommandName::Interrupt, json!({ "commandId": next_id("rv"), "turnId": first.turn_id() })).await;
    first.settle().await;
    assert_eq!(first.head().session.status, ThreadSessionStatus::Running, "the provider has not settled the turn yet");
    assert_eq!(first.deploy().await.0, NONE);
}

/// a turn the user stopped is not revived for the subagents it left running
#[rt::test]
async fn a_turn_the_user_stopped_is_not_revived() {
    let first = serve(claude(1)).await;
    first.working_turn(&[SUBAGENT]).await;
    first.turn_ends_as("interrupted", &first.turn_id()).await;
    assert_eq!(first.deploy().await.0, NONE);
}

/// a turn cut while it waited on an approval is continued, and told the request was cancelled
#[rt::test]
async fn a_turn_cut_on_an_approval_is_told_the_request_was_cancelled() {
    let first = serve(claude(1)).await;
    first.working_turn(&[]).await;
    let now = first.host.clock.now_iso();
    let activity = json!({
        "kind": "activity", "id": "approval:req-1", "tone": "approval", "activityKind": "approval.requested", "summary": "Run a command?",
        "payload": { "requestId": "req-1", "requestKind": "command" }, "turnId": first.turn_id(), "createdAt": now, "updatedAt": now
    });
    ingest(&first.host, THREAD, "ingest-approval", "thread.activity-appended", json!({ "activity": activity })).await;
    first.settle().await;
    let (marked, store) = first.deploy().await;
    assert_eq!(marked, [THREAD]);
    assert!(head_of(&store, THREAD).continue_after_restart.unwrap().request_cancelled);
    let (next, sends) = boot(store, claude(2)).await;
    assert_eq!(sends.len(), 1);
    assert_matches_re!(sends[0], "cancelled by the restart: ask again if the action is still needed");
    next.shut_down().await;
}

// work that outlives the stop is never counted as stopped (Grok's shells)

/// a restart: a shell left running neither revives the chat nor is named to the agent
#[rt::test]
async fn a_shell_left_running_by_a_restart_is_neither_revived_nor_named() {
    let shell_only = serve(grok(1)).await;
    shell_only.working_turn(&[SHELL]).await;
    shell_only.turn_ends().await;
    assert_eq!(shell_only.deploy().await.0, NONE, "the shell runs on: nothing to revive");

    let both = serve(grok(1)).await;
    both.working_turn(&[SUBAGENT, SHELL]).await;
    both.turn_ends().await;
    let (marked, store) = both.deploy().await;
    assert_eq!(marked, [THREAD], "the subagent did stop");
    let (next, sends) = boot(store, grok(2)).await;
    assert_eq!(sends.len(), 1);
    assert!(sends[0].contains(r#"The restart stopped these subagents: "S34: shrink shipped player size" (subagent)."#), "{}", sends[0]);
    assert!(!sends[0].contains("Wait for F check completion"), "never asked to start the running shell again");
    next.shut_down().await;
}

/// a crash: the shell survives the host's death too, so it revives nothing
#[rt::test]
async fn a_shell_surviving_a_crash_revives_nothing() {
    let first = serve(grok(1)).await;
    first.working_turn(&[SHELL]).await;
    first.turn_ends().await;
    let store = first.shut_down().await; // a crash
    let (next, sends) = boot(store.clone(), grok(2)).await;
    assert_eq!(sends, NONE);
    // The timeline says it runs on, as Grok's own teardown would: never "stopped with the host".
    let rows = activities(&store, THREAD);
    let closer = rows.iter().find(|row| row["activityKind"] == "task.completed" && row["payload"]["taskId"] == SHELL.task_id);
    assert_eq!(closer.expect("the shell's closing row")["payload"]["leftRunning"], true, "the shell's closing row says it was left running");
    assert!(!rows.iter().any(|row| text(&row["summary"]).contains("stopped with the agent host")), "no notice says it stopped");
    next.shut_down().await;
}

// Codex's promptless continuation only when nothing else was stopped

/// a bare cut turn: promptless
#[rt::test]
async fn a_bare_cut_turn_continues_promptless() {
    let first = serve(codex(1)).await;
    first.working_turn(&[]).await;
    let (_, store) = first.deploy().await;
    let (next, _) = boot(store, codex(2)).await;
    let send = &sends_of(&next.provider.adapter, THREAD)[0];
    assert_eq!((&send["input"], &send["continuation"]), (&json!(""), &json!(true)));
    next.shut_down().await;
}

/// a cut turn whose subagents were stopped: the full prompt, so it learns what to relaunch
#[rt::test]
async fn a_cut_turn_with_stopped_subagents_gets_the_full_prompt() {
    let first = serve(codex(1)).await;
    first.working_turn(&[SUBAGENT]).await;
    let (_, store) = first.deploy().await;
    let (next, sends) = boot(store, codex(2)).await;
    assert_eq!(sends.len(), 1);
    assert!(is_continuation_prompt(&sends[0]));
    assert!(sends[0].contains("S34: shrink shipped player size"));
    next.shut_down().await;
}

// a crash revives what it stopped too

/// an idle chat whose subagent the crash killed is continued, and the chat says the host stopped unexpectedly
#[rt::test]
async fn an_idle_chat_whose_subagent_a_crash_killed_is_continued() {
    let first = serve(claude(1)).await;
    first.working_turn(&[SUBAGENT]).await;
    first.turn_ends().await;
    assert!(first.head().background_work_live, "meta.json says work runs");
    let store = first.shut_down().await; // a crash: no marker, no teardown

    let (next, sends) = boot(store, claude(2)).await;
    assert_eq!(sends.len(), 1);
    assert!(sends[0].starts_with("Orquester stopped unexpectedly while your subagents were still running."), "{}", sends[0]);
    assert!(sends[0].contains(r#""S34: shrink shipped player size" (subagent)"#), "{}", sends[0]);
    assert_eq!(activities(&next.host.store, THREAD).iter().filter(|row| row["summary"] == CRASH_RESUME_SUMMARY).count(), 1);
    assert!(!next.head().background_work_live, "the mark has done its job");
    next.shut_down().await;
}

/// an idle chat whose work had ended is left alone
#[rt::test]
async fn an_idle_chat_whose_work_had_ended_is_left_alone() {
    let first = serve(claude(1)).await;
    first.working_turn(&[SUBAGENT]).await;
    first.provider.live.borrow_mut().shift_remove(SUBAGENT.task_id);
    first.emit("task.completed", json!({ "taskId": SUBAGENT.task_id, "status": "completed", "summary": "done" }), None);
    first.turn_ends().await;
    assert!(!first.head().background_work_live, "cleared when the last task ended");
    let store = first.shut_down().await;
    let (next, sends) = boot(store, claude(2)).await;
    assert_eq!(sends, NONE);
    next.shut_down().await;
}

/// a host that keeps dying while the subagents run: revived twice, then settled — no loop
#[rt::test]
async fn a_host_that_keeps_dying_while_subagents_run_revives_twice() {
    let scene = serve(claude(1)).await;
    scene.working_turn(&[SUBAGENT]).await;
    scene.turn_ends().await;
    let mut store = scene.shut_down().await; // a crash
    for attempt in 1..=2 {
        let (next, sends) = boot(store, claude(attempt + 1)).await;
        assert_eq!(sends.len(), 1, "revival {attempt}");
        // The revival's turn relaunches the subagent and ends; the subagent works on…
        next.emit("turn.started", json!({}), Some(&next.turn_id()));
        next.launch(&format!("agent-relaunch-{attempt}"), &SUBAGENT);
        next.settle().await;
        next.turn_ends().await;
        store = next.shut_down().await; // …and the host dies again
    }
    let (next, sends) = boot(store, claude(4)).await;
    assert_eq!(sends, NONE, "not a third time");
    assert_eq!(next.last_error().as_deref(), Some(CRASH_RESUME_LIMIT_MESSAGE));
    next.shut_down().await;
}

// the loop cap

/// turns the agent started on its own in between are no message of the user's: still a chain
#[rt::test]
async fn turns_the_agent_started_by_itself_keep_the_chain() {
    let mut scene = serve(claude(1)).await;
    scene.working_turn(&[]).await;
    for restart in 1..=3 {
        let (_, store) = scene.deploy().await;
        let (next, sends) = boot(store, claude(10 * restart)).await;
        assert_eq!(sends.len(), 1, "restart {restart} continues");
        next.turn_starts().await;
        next.turn_ends().await;
        // A subagent's end woke the agent: a turn the provider started by itself.
        next.emit("turn.started", json!({}), Some(&format!("wake-{restart}")));
        next.settle().await;
        scene = next;
    }
    let (_, store) = scene.deploy().await;
    let (next, sends) = boot(store, claude(40)).await;
    assert_eq!(sends, NONE, "not a fourth time");
    assert_eq!(next.last_error().as_deref(), Some(AUTO_CONTINUE_LOOP_MESSAGE));
    next.shut_down().await;
}

/// three automatic continues in a row within 10 minutes, nobody writing: the fourth restart settles the chat
#[rt::test]
async fn the_fourth_restart_in_a_row_settles_the_chat() {
    let mut scene = serve(claude(1)).await;
    scene.working_turn(&[]).await;
    for restart in 1..=3 {
        let (_, store) = scene.deploy().await;
        let (next, sends) = boot(store, claude(restart + 1)).await;
        assert_eq!(sends.len(), 1, "restart {restart} continues");
        next.turn_starts().await;
        scene = next;
    }
    let (_, store) = scene.deploy().await;
    let (next, sends) = boot(store, claude(5)).await;
    assert_eq!(sends, NONE, "not a fourth time");
    assert_eq!(next.last_error().as_deref(), Some(AUTO_CONTINUE_LOOP_MESSAGE));
    next.shut_down().await;
}

/// a message of the user's in between starts the count again
#[rt::test]
async fn a_message_of_the_users_starts_the_count_again() {
    let mut scene = serve(claude(1)).await;
    scene.working_turn(&[]).await;
    for restart in 1..=4 {
        let (_, store) = scene.deploy().await;
        let (next, sends) = boot(store, claude(2 * restart)).await;
        assert_eq!(sends.len(), 1, "restart {restart} continues");
        next.turn_starts().await;
        if restart == 2 {
            next.turn_ends().await;
            next.working_turn(&[]).await;
        }
        scene = next;
    }
    scene.shut_down().await;
}

// a continuation whose start fails

fn timed_out() -> Error {
    DeadlineExceededError::new("session-open:claude", 30_000).into()
}
/// A chat a deploy cut mid-turn, booted by a host whose first session start fails with `error`.
async fn boot_failing(error: Error) -> (Scene, Vec<String>) {
    let first = serve(claude(1)).await;
    first.working_turn(&[]).await;
    let (_, store) = first.deploy().await;
    let provider = claude(2);
    provider.adapter.fail_next(ScriptedFailure::StartSession, error);
    boot(store, provider).await
}

/// a restart that stops the starting agent leaves the continuation to the next host
#[rt::test]
async fn a_restart_during_the_start_leaves_the_continuation_to_the_next_host() {
    let first = serve(claude(1)).await;
    first.working_turn(&[]).await;
    let (_, store) = first.deploy().await;
    let second = Rc::new(serve_with(claude(2), ServeOptions { store: Some(store), ..Default::default() }).await);
    let stopping = Rc::downgrade(&second);
    second.provider.adapter.overrides.start_session.set(Rc::new(move |_| {
        let second = stopping.upgrade().unwrap();
        rt::spawn(async move {
            second.host.orchestrator.mark_threads_for_continuation().await.unwrap();
            second.emit("session.exited", json!({ "recoverable": true, "exitKind": "graceful" }), None);
            Err(Error::new("session stopped"))
        })
    }));
    second.host.orchestrator.reconcile().await;
    second.settle().await;
    second.provider.adapter.close();
    second.consumed.clone().await;
    second.host.stop().await.unwrap();
    assert_eq!(second.last_error(), None, "not settled as failed");
    assert_eq!(second.head().continue_after_restart.unwrap().prepared, Some(true));

    let (next, sends) = boot(second.host.store.clone(), claude(3)).await;
    assert_eq!(sends.len(), 1);
    assert_eq!(next.head().session.status, ThreadSessionStatus::Running);
    next.shut_down().await;
}

/// the user's Stop while it waits to retry cancels it: nothing is started later
#[rt::test(paused)]
async fn a_stop_while_it_waits_to_retry_cancels_it() {
    let (next, _) = boot_failing(timed_out()).await;
    command(&next.host, THREAD, AgentChatCommandName::Interrupt, json!({ "commandId": next_id("rv") })).await;
    next.settle().await;
    let head = next.head();
    assert_eq!(head.continue_after_restart, None, "nothing left for a later host to continue either");
    assert_eq!(head.session.status, ThreadSessionStatus::Stopped, "no longer reads starting");

    time::advance(150_000).await;
    next.settle().await;
    assert_eq!(next.starts(), 1, "never retried");
    assert_eq!(next.sends(), NONE);
    next.shut_down().await;
}

/// a transient failure is retried at 30 s and then at 120 s
#[rt::test(paused)]
async fn a_transient_failure_is_retried_at_30_s_and_then_at_120_s() {
    let (next, sends) = boot_failing(timed_out()).await;
    assert_eq!(sends, NONE, "the first start timed out");
    assert_ne!(next.head().session.status, ThreadSessionStatus::Error, "not settled: it is tried again");

    next.provider.adapter.fail_next(ScriptedFailure::StartSession, timed_out());
    time::advance(30_000).await;
    next.settle().await;
    assert_eq!(next.starts(), 2, "retried after 30 s");

    time::advance(120_000).await;
    next.settle().await;
    assert_eq!(next.sends().len(), 1, "the second retry got through");
    assert_eq!(next.head().session.status, ThreadSessionStatus::Running);
    next.shut_down().await;
}

/// is retried twice at most: a third transient failure settles it
#[rt::test(paused)]
async fn a_third_transient_failure_settles_it() {
    let (next, _) = boot_failing(timed_out()).await;
    for wait in [30_000, 120_000] {
        next.provider.adapter.fail_next(ScriptedFailure::StartSession, timed_out());
        time::advance(wait).await;
        next.settle().await;
    }
    assert_eq!(next.starts(), 3);
    assert_eq!(next.last_error().as_deref(), Some(CONTINUATION_SEND_FAILED_MESSAGE));
    next.shut_down().await;
}

/// a refusal — a usage limit — is not retried: settled at once
#[rt::test(paused)]
async fn a_refusal_is_not_retried() {
    let (next, _) = boot_failing(Error::new("You've hit your usage limit")).await;
    assert_eq!(next.last_error().as_deref(), Some(CONTINUATION_SEND_FAILED_MESSAGE));
    time::advance(150_000).await;
    next.settle().await;
    assert_eq!(next.starts(), 1);
    next.shut_down().await;
}
