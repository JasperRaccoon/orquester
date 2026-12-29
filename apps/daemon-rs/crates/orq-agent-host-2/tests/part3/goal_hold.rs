//! Port of apps/daemon/src/agent-host/orchestration/goal-hold.test.ts
//!
//! Goals: a deploy holds a continuing goal between its turns.
//!
//! While the daemon waits on a code-only deploy's drain it renews a lease (`POST /goals/hold`). Under it the host pauses every continuing goal between
//! two of its turns, only once goals are the last thing in the drain's way, marks it `goal_held_for_handover` for the next host, and resumes it itself if
//! the lease runs out with the host still up. The user's own action on a held goal takes the hold back and resumes nothing.
//!
//! Fake adapters only. The Codex stand-in below answers goal commands the way the real one does: the set's own `thread/goal/updated` follows, so the fold
//! reads `paused` once a pause has landed and `active` once a resume has, or trails, and then the stand-in alone knows what it holds (`provider`), which
//! is what a host resume's `only_if_paused` asks it.
use crate::common::{push_goal as fold_goal, *};
use rt::LocalBoxFuture;

type During = Rc<dyn Fn(&'static str, String) -> LocalBoxFuture<'static, Result<()>>>;

/// What the Codex stand-in does besides answering: the knobs a test turns.
#[derive(Default)]
struct FakeCodexGoals {
    /// The next pause fails with this.
    fail_next_pause: RefCell<Option<Error>>,
    /// The next pause is answered in these words instead of pausing ("No goal is set.").
    answer_next_pause: RefCell<Option<String>>,
    /// The next resume is answered in these words instead of resuming.
    answer_next_resume: RefCell<Option<String>>,
    /// Commands whose own `thread/goal/updated` trails the reply: the fold does not hear of them (a test pushes the update itself, or never).
    trailing: RefCell<Vec<&'static str>>,
    /// Runs before the provider answers a command: what happens meanwhile.
    during: RefCell<Option<During>>,
    /// The goal's status as the provider holds it where the fold has not heard of it (a `trailing` command's, or one a test sets), by thread. Every
    /// update that reaches the fold ([`push_goal`]) forgets it: the two agree again.
    provider: RefCell<IndexMap<String, String>>,
}
impl FakeCodexGoals {
    fn set_during<F: Future<Output = Result<()>> + 'static>(&self, during: impl Fn(&'static str, String) -> F + 'static) {
        *self.during.borrow_mut() = Some(Rc::new(move |kind, thread_id| Box::pin(during(kind, thread_id))));
    }
    /// The provider's answer to that command waits for `gate`.
    fn hold_open(&self, command: &'static str, gate: &Gate) {
        let gate = gate.clone();
        self.set_during(move |kind, _| {
            let passed = (kind == command).then(|| gate.pass());
            async move {
                if let Some(passed) = passed {
                    passed.await;
                }
                Ok(())
            }
        });
    }
    fn set_provider(&self, status: &str) {
        self.provider.borrow_mut().insert(THREAD.to_owned(), status.to_owned());
    }
    fn trail(&self, command: &'static str) {
        self.trailing.borrow_mut().push(command);
    }
    async fn answer(&self, host: Option<TestHost>, thread_id: &str, command: HostGoalCommand, options: GoalCommandOptions) -> Result<GoalCommandResult> {
        let kind = command.kind();
        let during = self.during.borrow().clone();
        if let Some(during) = during {
            during(kind, thread_id.to_owned()).await?;
        }
        let said = |summary: String| Ok(GoalCommandResult { summary, ..Default::default() });
        if kind == "pause" {
            if let Some(failure) = self.fail_next_pause.take() {
                return Err(failure);
            }
            if let Some(words) = self.answer_next_pause.take() {
                return said(words);
            }
        }
        if kind == "resume" {
            if let Some(words) = self.answer_next_resume.take() {
                return said(words);
            }
        }
        let folded = || host.as_ref().and_then(|host| goal_of(host, thread_id)["status"].as_str().map(str::to_owned));
        let held = self.provider.borrow().get(thread_id).cloned().or_else(folded);
        // As the real adapter decides it: on what the provider holds, not the fold.
        if kind == "resume" && options.only_if_paused && held.as_deref() != Some("paused") {
            return Ok(GoalCommandResult { summary: String::new(), not_paused: true });
        }
        if let Some(host) = host {
            if self.trailing.borrow().contains(&kind) {
                // What a pause or a resume leaves the goal the provider holds.
                let next = match (held.as_deref(), kind) {
                    (Some("active" | "paused"), "pause") => Some("paused".to_owned()),
                    (Some("active" | "paused"), "resume") => Some("active".to_owned()),
                    _ => held,
                };
                if let Some(next) = next {
                    self.provider.borrow_mut().insert(thread_id.to_owned(), next);
                }
            } else {
                follow_with_update(&host, thread_id, kind).await;
                self.provider.borrow_mut().shift_remove(thread_id);
            }
        }
        said(String::new())
    }
}

/// As Codex does: the set's own `thread/goal/updated` reaches the fold.
async fn follow_with_update(host: &TestHost, thread_id: &str, kind: &str) {
    let goal = goal_of(host, thread_id);
    let update = match (kind, goal["status"].as_str()) {
        ("pause", Some("active")) => goal_set("paused", "paused"),
        ("resume", Some("paused")) => goal_set("active", "resumed"),
        ("clear", Some(status)) => goal_ended("cleared", status),
        _ => return,
    };
    push_goal(host, thread_id, update).await;
}

// Each stand-in by its host's adapter, so an update reaching the fold can reach it too.
thread_local!(static STAND_INS: RefCell<Vec<(Rc<ScriptedAdapter>, Rc<FakeCodexGoals>)>> = const { RefCell::new(vec![]) });

/// An adapter's `thread.goal.updated`, through the real ingestion mapping; the stand-in and the fold agree from then on.
async fn push_goal(host: &TestHost, thread_id: &str, payload: Value) {
    let stand_in = STAND_INS.with_borrow(|all| all.iter().find(|(adapter, _)| Rc::ptr_eq(adapter, &host.adapter)).map(|(_, codex)| codex.clone()));
    if let Some(codex) = stand_in {
        codex.provider.borrow_mut().shift_remove(thread_id);
    }
    fold_goal(host, thread_id, payload).await;
}

fn codex_host_with(options: TestHostOptions) -> (TestHost, Rc<FakeCodexGoals>) {
    let codex: Rc<FakeCodexGoals> = Rc::default();
    let slot: Rc<RefCell<Option<TestHost>>> = Rc::default();
    let (goals, late) = (codex.clone(), slot.clone());
    let goal_command: orq_agent_host_2::agent_host::orchestration::testing::scripted_adapter::ScriptedGoalCommand =
        Rc::new(move |thread_id: &str, command, options| {
            let (goals, host, thread_id) = (goals.clone(), late.borrow().clone(), thread_id.to_owned());
            Box::pin(async move { goals.answer(host, &thread_id, command, options).await })
        });
    let options_of = ScriptedAdapterOptions { goal_command: Some(goal_command), ..Default::default() };
    let adapter = goal_adapter(AgentAdapterId::Codex, Some(host_goals()), options_of);
    let host = create_test_host(TestHostOptions { adapters: adapters(&[&adapter]), ..options });
    *slot.borrow_mut() = Some(host.clone());
    STAND_INS.with_borrow_mut(|all| all.push((adapter, codex.clone())));
    (host, codex)
}
fn codex_host() -> (TestHost, Rc<FakeCodexGoals>) {
    codex_host_with(TestHostOptions::default())
}

/// A Codex thread whose goal CONTINUES: a live session, a resume cursor, an active goal, and, with `running`, the goal's turn still running.
async fn continuing_goal_on(host: &TestHost, thread_id: &str, running: bool) {
    host.create_thread(TestThreadInput {
        account_id: Some("acc1".into()),
        home: Some(AccountHomeKind::Account),
        home_path: Some("/homes/acc1".into()),
        ..named(thread_id, "codex")
    })
    .await
    .unwrap();
    say(host, thread_id, "work").await;
    push_goal(host, thread_id, goal_set("active", "set")).await;
    if !running {
        complete_turn(host, thread_id).await;
    }
}
const RUNNING: bool = true;
const BETWEEN_TURNS: bool = false;
/// A Codex host with one such thread, [`THREAD`].
async fn continuing_goal(running: bool) -> (TestHost, Rc<FakeCodexGoals>) {
    let (host, codex) = codex_host();
    continuing_goal_on(&host, THREAD, running).await;
    (host, codex)
}

async fn hold(host: &TestHost) -> Vec<String> {
    host.orchestrator.hold_continuing_goals().await.unwrap()
}
async fn mark(host: &TestHost) -> Vec<String> {
    host.orchestrator.mark_threads_for_continuation().await.unwrap()
}
fn goals(host: &TestHost) -> Vec<String> {
    goal_calls(&host.adapter)
}
fn count(host: &TestHost, kind: ScriptedCallKind) -> usize {
    calls_of(&host.adapter, kind).len()
}
/// Whether a row carries the hold's payload flag.
fn flagged(row: &ThreadActivityItem) -> bool {
    row.payload["heldForUpdate"] == true
}
/// The rows a hold leaves: one `goal.status` info row per hold.
fn held_rows(host: &TestHost, thread_id: &str) -> Vec<Rc<ThreadActivityItem>> {
    activities(host, thread_id).into_iter().filter(|row| row.activity_kind == "goal.status" && flagged(row)).collect()
}
/// The rows that take the hold's promise back: the resume did not happen.
fn resume_failed_rows(host: &TestHost) -> Vec<Rc<ThreadActivityItem>> {
    held_rows(host, THREAD).into_iter().filter(|row| row.summary.contains("/goal resume")).collect()
}
fn held_on(host: &TestHost, thread_id: &str) -> bool {
    head(host, thread_id).goal_held_for_handover
}
fn held(host: &TestHost) -> bool {
    held_on(host, THREAD)
}
fn owed(host: &TestHost) -> bool {
    head(host, THREAD).resume_goal_after_restart
}
/// Another thread whose own turn keeps the drain waiting: neither held nor holdable.
async fn user_turn_elsewhere(host: &TestHost) {
    let made = host.store.heads.borrow().contains_key(OTHER);
    if !made {
        host.create_thread(named(OTHER, "codex")).await.unwrap();
    }
    say(host, OTHER, "a long refactor").await;
}
const OTHER: &str = "thread-other";
/// The event clock on, then the timers, as TS's `clock.advance(ms); tick(ms)`.
async fn lease_runs_out(host: &TestHost) {
    host.clock.advance(120_000);
    rt::time::advance(120_000).await;
}
async fn end_session(host: &TestHost) {
    host.adapter.stop_session(THREAD, StopSessionOptions::default()).await.unwrap();
}
/// A subagent of `thread_id` starting, or completed.
fn task(host: &TestHost, thread_id: &str, task_id: &str, r#type: &str) -> RuntimeEvent {
    let mut payload = json!({ "taskId": task_id, "taskType": "subagent" });
    if r#type == "task.completed" {
        payload["status"] = json!("completed");
    }
    runtime_event(json!({ "eventId": event_id(), "threadId": thread_id, "createdAt": host.clock.now_iso(), "type": r#type, "payload": payload }))
}
async fn background_work_on(host: &TestHost, thread_id: &str) {
    until(|| host.orchestrator.background_work_thread_ids().iter().any(|id| id == thread_id)).await;
}
async fn no_background_work(host: &TestHost) {
    until(|| host.orchestrator.background_work_thread_ids().is_empty()).await;
}

const HELD_SWITCH_REFUSAL: &str = "The goal is paused for an Orquester update and resumes by itself once the agent host has restarted. Send /goal pause to keep it paused, then switch accounts.";
const CONTINUING_SWITCH_REFUSAL: &str = "Pause the goal before switching accounts.";

/// Refused with this code in these words: one code covers what a held and a continuing goal are told.
#[track_caller]
fn assert_refused<T: std::fmt::Debug>(result: Result<T>, code: &str, words: &str) {
    let refusal = refusal(result);
    assert_eq!((refusal.code.as_str(), refusal.message.as_str()), (code, words));
}

// Holding a continuing goal for a deploy

/// "pauses a goal whose turn is running, marks it at once, says why in one row, and answers its id"
#[rt::test(paused)]
async fn pauses_a_goal_whose_turn_is_running_and_marks_it_at_once() {
    let (host, _) = continuing_goal(RUNNING).await;
    assert_eq!(host.orchestrator.active_turn_thread_ids(), [THREAD], "its turn holds the drain");
    assert_eq!(hold(&host).await, [THREAD]);
    assert_eq!(goals(&host), ["pause"]);
    let models: Vec<_> = host.adapter.goal_command_options.borrow().iter().map(|options| options.model_selection.clone()).collect();
    assert_eq!(models, [None]);
    assert_eq!(count(&host, ScriptedCallKind::InterruptTurn), 0, "the running turn finishes as it would have");
    assert!(held(&host), "on meta.json the moment the pause landed");
    let rows = held_rows(&host, THREAD);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].tone, ThreadActivityTone::Info);
    host.stop().await.unwrap();
}

/// "the held goal's settled turn reads continuing: no finished stamp, the switch still refused"
#[rt::test(paused)]
async fn the_held_goals_settled_turn_reads_continuing() {
    let (host, _) = continuing_goal(RUNNING).await;
    hold(&host).await;
    complete_turn(&host, THREAD).await;
    let read = summary(&host, THREAD);
    assert_eq!(read["chatSessionStatus"], "ready");
    assert_eq!(read["latestTurn"]["state"], "completed");
    assert_eq!(read["goal"], ship_it("paused", true), "the fold reads paused, yet only the handover keeps it from going on");
    assert!(host.orchestrator.active_turn_thread_ids().is_empty(), "while the drain may go ahead");

    // Past the grace too: it waits for a host, not for a continuation.
    host.clock.advance(60_000 + 1);
    assert_eq!(continuing(&host, THREAD), Some(true));
    assert_refused(set_identity(&host, THREAD, to_acc2()).await, "COMMAND_REJECTED", HELD_SWITCH_REFUSAL);
    host.stop().await.unwrap();
}

/// "holds a goal between two of its turns — inside the grace and past it"
#[rt::test(paused)]
async fn holds_a_goal_between_two_of_its_turns_inside_the_grace_and_past_it() {
    let (host, _) = continuing_goal(BETWEEN_TURNS).await;
    assert!(host.orchestrator.active_turn_thread_ids().is_empty());
    assert_eq!(continuing(&host, THREAD), Some(true), "Codex is about to start its next turn");
    assert_eq!(hold(&host).await, [THREAD]);
    assert_eq!(goals(&host), ["pause"]);
    host.stop().await.unwrap();

    // The grace is ignored, as at the handover: a late continuation must not slip through.
    let (late, _) = continuing_goal(BETWEEN_TURNS).await;
    late.clock.advance(60_000 + 1);
    assert_eq!(hold(&late).await, [THREAD]);
    late.stop().await.unwrap();
}

/// "holds nothing while another thread's own turn keeps the drain waiting, and holds once it settles"
#[rt::test(paused)]
async fn holds_nothing_while_another_threads_own_turn_keeps_the_drain_waiting() {
    let (host, _) = continuing_goal(BETWEEN_TURNS).await;
    user_turn_elsewhere(&host).await;
    assert_eq!(host.orchestrator.active_turn_thread_ids(), [OTHER]);
    assert!(hold(&host).await.is_empty());
    assert!(goals(&host).is_empty(), "the deploy waits on that turn anyway: the goal works on");
    assert!(!held(&host));
    complete_turn(&host, OTHER).await;
    assert_eq!(hold(&host).await, [THREAD]);
    assert_eq!(goals(&host), ["pause"]);
    host.stop().await.unwrap();
}

/// A Codex adapter whose goal commands say nothing and change nothing, beside this Claude one.
fn quiet_codex_beside(claude: &Rc<ScriptedAdapter>) -> TestHost {
    let options = ScriptedAdapterOptions { goal_command: answers(|_| Ok(GoalCommandResult::default())), ..Default::default() };
    let codex = goal_adapter(AgentAdapterId::Codex, Some(host_goals()), options);
    create_test_host(TestHostOptions { adapters: adapters(&[&codex, claude]), ..Default::default() })
}

/// "holds nothing while another thread's background work keeps the drain waiting"
#[rt::test(paused)]
async fn holds_nothing_while_another_threads_background_work_keeps_the_drain_waiting() {
    let claude = goal_adapter(AgentAdapterId::Claude, None, Default::default());
    let host = quiet_codex_beside(&claude);
    continuing_goal_on(&host, THREAD, BETWEEN_TURNS).await;
    host.create_thread(named("thread-fleet", "claude")).await.unwrap();
    let consumed = host.orchestrator.consume(claude.clone());
    claude.emit(task(&host, "thread-fleet", "agent-1", "task.started"));
    background_work_on(&host, "thread-fleet").await;
    assert!(hold(&host).await.is_empty());
    assert!(goals(&host).is_empty(), "a subagent fleet would leave the goal idle for as long as it runs");
    claude.emit(task(&host, "thread-fleet", "agent-1", "task.completed"));
    no_background_work(&host).await;
    assert_eq!(hold(&host).await, [THREAD]);
    host.stop().await.unwrap();
    consumed.await;
}

/// "holds every holdable goal at once, and a thread already held never keeps the others waiting"
#[rt::test(paused)]
async fn holds_every_holdable_goal_at_once() {
    let (host, _) = codex_host();
    continuing_goal_on(&host, "thread-a", RUNNING).await;
    continuing_goal_on(&host, "thread-b", BETWEEN_TURNS).await;
    let hold_sorted = async || {
        let mut held = hold(&host).await;
        held.sort();
        held
    };
    assert_eq!(hold_sorted().await, ["thread-a", "thread-b"]);
    assert_eq!(goals(&host), ["pause", "pause"]);
    assert_eq!(held_rows(&host, "thread-a").len(), 1);
    assert_eq!(held_rows(&host, "thread-b").len(), 1);

    // A goal that starts continuing later is held under the same lease: the held thread whose final turn still runs is no obstacle.
    continuing_goal_on(&host, "thread-c", BETWEEN_TURNS).await;
    assert_eq!(hold_sorted().await, ["thread-a", "thread-b", "thread-c"]);
    host.stop().await.unwrap();
}

/// "never holds a goal that runs inside its turn (Claude), and that turn keeps every other goal going"
#[rt::test(paused)]
async fn never_holds_a_goal_that_runs_inside_its_turn() {
    let claude = goal_adapter(AgentAdapterId::Claude, Some(provider_goals()), Default::default());
    let host = quiet_codex_beside(&claude);
    continuing_goal_on(&host, "thread-codex", BETWEEN_TURNS).await;
    host.create_thread(named("thread-claude", "claude")).await.unwrap();
    say(&host, "thread-claude", "/goal ship it").await;
    push_goal(&host, "thread-claude", goal_set("active", "set")).await;
    assert!(hold(&host).await.is_empty());
    assert!(goals(&host).is_empty());
    host.stop().await.unwrap();
}

/// "two requests that overlap pause once and write one row"
#[rt::test(paused)]
async fn two_requests_that_overlap_pause_once_and_write_one_row() {
    let (host, _) = continuing_goal(RUNNING).await;
    let (first, second) = (host.orchestrator.hold_continuing_goals(), host.orchestrator.hold_continuing_goals());
    assert_eq!(first.await.unwrap(), [THREAD]);
    assert_eq!(second.await.unwrap(), [THREAD]);
    assert_eq!(goals(&host), ["pause"], "decided again on the thread's own queue");
    assert_eq!(held_rows(&host, THREAD).len(), 1);
    host.stop().await.unwrap();
}

/// "a pause that fails holds nothing — the mark written before it goes again — and the next renewal retries"
#[rt::test(paused)]
async fn a_pause_that_fails_holds_nothing_and_the_next_renewal_retries() {
    let (host, codex) = continuing_goal(RUNNING).await;
    *codex.fail_next_pause.borrow_mut() = Some(Error::new("cannot update goal"));
    let mark_while_pausing: Rc<RefCell<Vec<bool>>> = Rc::default();
    let (seen, held_host) = (mark_while_pausing.clone(), host.clone());
    codex.set_during(move |kind, _| {
        if kind == "pause" {
            seen.borrow_mut().push(held(&held_host));
        }
        async { Ok(()) }
    });
    assert!(hold(&host).await.is_empty());
    assert_eq!(*mark_while_pausing.borrow(), [true], "the mark was on meta.json before the pause was asked");
    assert!(!held(&host), "and is gone once the pause failed");
    assert!(held_rows(&host, THREAD).is_empty(), "no row for a pause that did not land");
    assert_eq!(continuing(&host, THREAD), Some(true), "the goal works on");

    assert_eq!(hold(&host).await, [THREAD]);
    assert_eq!(goals(&host), ["pause", "pause"]);
    assert!(held(&host));
    host.stop().await.unwrap();
}

/// "a pause the provider answers in words (no goal left to pause) holds nothing"
#[rt::test(paused)]
async fn a_pause_the_provider_answers_in_words_holds_nothing() {
    let (host, codex) = continuing_goal(RUNNING).await;
    *codex.answer_next_pause.borrow_mut() = Some("No goal is set.".into());
    assert!(hold(&host).await.is_empty());
    assert!(!held(&host));
    assert!(held_rows(&host, THREAD).is_empty());
    host.stop().await.unwrap();
}

/// "a pause that hangs is given up after its deadline, holding nothing"
#[rt::test(paused)]
async fn a_pause_that_hangs_is_given_up_after_its_deadline() {
    let (host, codex) = continuing_goal(RUNNING).await;
    codex.hold_open("pause", &Gate::default());
    let holding = host.orchestrator.hold_continuing_goals();
    until(|| goals(&host).len() == 1).await;
    immediate().await;
    assert!(!holding.is_settled());
    rt::time::advance(1_500).await;
    immediate().await;
    assert!(holding.peek().expect("given up at the deadline").unwrap().is_empty());
    assert!(!held(&host));
    host.stop().await.unwrap();
}

/// "holds nothing once the host has begun to stop"
#[rt::test(paused)]
async fn holds_nothing_once_the_host_has_begun_to_stop() {
    let (host, _) = continuing_goal(RUNNING).await;
    mark(&host).await;
    assert!(hold(&host).await.is_empty());
    assert!(goals(&host).is_empty(), "a pause now would race the teardown");
    host.stop().await.unwrap();
}

// The lease runs out with the host still up

/// A goal between two of its turns, held.
async fn held_goal() -> (TestHost, Rc<FakeCodexGoals>) {
    let (host, codex) = continuing_goal(BETWEEN_TURNS).await;
    assert_eq!(hold(&host).await, [THREAD]);
    (host, codex)
}

/// "resumes a held goal that still reads paused, and clears both marks"
#[rt::test(paused)]
async fn the_leases_end_resumes_a_held_goal_that_still_reads_paused() {
    let (host, _) = held_goal().await;
    let clock = clock_from(&host);
    clock.at(120_000 - 1).await;
    assert_eq!(goals(&host), ["pause"], "not before the lease has run out");
    assert!(held(&host));

    clock.at(120_000).await;
    assert_eq!(goals(&host), ["pause", "resume"]);
    assert!(!held(&host));
    // Its last turn settled two minutes ago; the resume is the idle point Codex continues from, so the goal reads as work until that turn starts.
    assert_eq!(goal_of(&host, THREAD), ship_it("active", true));
    assert_eq!(held_rows(&host, THREAD).len(), 1, "the resume adds no row: the goal's update says it");
    host.clock.advance(60_000);
    assert_eq!(continuing(&host, THREAD), Some(false), "a continuation that never starts is not work");
    host.stop().await.unwrap();
}

/// "a renewal pushes the end back: the timer waits out the remainder"
#[rt::test(paused)]
async fn a_renewal_pushes_the_end_back() {
    let (host, _) = held_goal().await;
    let clock = clock_from(&host);
    clock.at(60_000).await;
    assert_eq!(hold(&host).await, [THREAD]);
    clock.at(120_000).await;
    assert_eq!(goals(&host), ["pause"], "renewed 60 s in: 60 s still to go");
    clock.at(120_000 + 60_000).await;
    assert_eq!(goals(&host), ["pause", "resume"]);
    host.stop().await.unwrap();
}

/// "resumes nothing for a goal achieved, cleared, blocked or limited during its final turn"
#[rt::test(paused)]
async fn resumes_nothing_for_a_goal_that_ended_during_its_final_turn() {
    for (label, ending) in [
        ("achieved", goal_ended("achieved", "complete")),
        ("cleared", goal_ended("cleared", "paused")),
        ("blocked", json!({ "goal": { "objective": "ship it", "status": "blocked", "lastCheck": "no creds" }, "change": "blocked" })),
        ("limited", goal_set("budget-limited", "limited")),
    ] {
        let (host, _) = continuing_goal(RUNNING).await;
        hold(&host).await;
        push_goal(&host, THREAD, ending).await;
        complete_turn(&host, THREAD).await;
        assert_ne!(continuing(&host, THREAD), Some(true), "{label}: nothing to hold up");
        clock_from(&host).at(120_000).await;
        assert_eq!(goals(&host), ["pause"], "{label}: never set going again");
        assert!(!held(&host), "{label}: the marks go");
        host.stop().await.unwrap();
    }
}

/// "a resume that fails says so on the timeline, the marks go anyway, and the goal stays paused"
#[rt::test(paused)]
async fn a_resume_that_fails_says_so_on_the_timeline() {
    let (host, codex) = held_goal().await;
    codex.set_during(|kind, _| async move { if kind == "resume" { Err(Error::new("codex is gone")) } else { Ok(()) } });
    clock_from(&host).at(120_000).await;
    assert_eq!(goals(&host), ["pause", "resume"]);
    assert!(!held(&host));
    assert_eq!(goal_of(&host, THREAD), ship_it("paused", false));
    let failed = resume_failed_rows(&host);
    assert_eq!(failed.len(), 1, "the row that promised a resume is taken back");
    assert_eq!(failed[0].tone, ThreadActivityTone::Info);
    host.stop().await.unwrap();
}

/// "a resume the provider refuses in words puts those words on the timeline"
#[rt::test(paused)]
async fn a_resume_the_provider_refuses_in_words_puts_those_words_on_the_timeline() {
    let (host, codex) = held_goal().await;
    let words = "This goal reached its token budget and can't be resumed. Set a new goal or clear it.";
    *codex.answer_next_resume.borrow_mut() = Some(words.into());
    clock_from(&host).at(120_000).await;
    let rows: Vec<_> = activities(&host, THREAD).into_iter().filter(|row| row.summary == words).collect();
    assert_eq!(rows.len(), 1, "the provider's own advice beats a generic one here");
    assert_eq!(rows[0].activity_kind, "goal.status");
    assert!(flagged(&rows[0]), "carries the hold flag");
    assert!(resume_failed_rows(&host).is_empty());
    assert!(!held(&host));
    host.stop().await.unwrap();
}

/// "the release brings back a provider that died while the goal was held, then resumes it"
#[rt::test(paused)]
async fn the_release_brings_back_a_provider_that_died_while_the_goal_was_held() {
    let (host, _) = held_goal().await;
    end_session(&host).await;
    assert!(!host.adapter.has_session(THREAD), "the Codex child is gone");
    clock_from(&host).at(120_000).await;
    let starts = calls_of(&host.adapter, ScriptedCallKind::StartSession);
    assert_eq!(starts.len(), 2, "started again, as a /goal command would");
    assert_eq!(starts[1]["resumeCursor"], json!({ "cursor": "turn-1" }), "the same conversation");
    assert_eq!(goals(&host), ["pause", "resume"]);
    assert_eq!(goal_of(&host, THREAD)["status"], "active");
    assert!(resume_failed_rows(&host).is_empty());
    host.stop().await.unwrap();
}

/// "a held session that cannot be brought back is a failed resume, said on the timeline"
#[rt::test(paused)]
async fn a_held_session_that_cannot_be_brought_back_is_a_failed_resume() {
    let (host, _) = held_goal().await;
    end_session(&host).await;
    host.adapter.fail_next(ScriptedFailure::StartSession, Error::new("codex is not installed"));
    clock_from(&host).at(120_000).await;
    assert_eq!(goals(&host), ["pause"], "nothing to send a resume to");
    assert_eq!(resume_failed_rows(&host).len(), 1);
    assert!(!held(&host));
    assert_eq!(goal_of(&host, THREAD)["status"], "paused");
    host.stop().await.unwrap();
}

/// "the release starts no session for a goal that ended meanwhile"
#[rt::test(paused)]
async fn the_release_starts_no_session_for_a_goal_that_ended_meanwhile() {
    let (host, _) = held_goal().await;
    end_session(&host).await;
    push_goal(&host, THREAD, goal_ended("cleared", "paused")).await;
    clock_from(&host).at(120_000).await;
    assert_eq!(count(&host, ScriptedCallKind::StartSession), 1, "no child for a goal nothing will resume");
    assert!(!held(&host));
    host.stop().await.unwrap();
}

/// "a session the release starts after a stop began is stopped again, and the mark is kept"
#[rt::test(paused)]
async fn a_session_the_release_starts_after_a_stop_began_is_stopped_again() {
    let (host, _) = held_goal().await;
    end_session(&host).await;
    let start = gate_start(&host);
    lease_runs_out(&host).await;
    until(|| start.reached()).await;
    // The handover begins while the provider child is starting.
    let marking = host.orchestrator.mark_threads_for_continuation();
    start.release();
    marking.await.unwrap();
    host.settle().await.unwrap();
    assert!(!host.adapter.has_session(THREAD), "no child outlives the stop");
    assert_eq!(goals(&host), ["pause"], "never a resume under a stopping host");
    assert!(held(&host), "the next host owes it");
    assert!(resume_failed_rows(&host).is_empty(), "no failure: the next host resumes it");
    host.stop().await.unwrap();
}

/// "…even while the pause's own update trails: the release asks the provider, which holds the goal paused"
///
/// Codex's update of a set trails its reply (fixtures README observation 23): the release runs right behind the pause, before the fold reads `paused`,
/// and the fold's `active` must not pass for a goal going on.
#[rt::test(paused)]
async fn while_the_pauses_own_update_trails_the_release_asks_the_provider() {
    let (host, codex) = continuing_goal(BETWEEN_TURNS).await;
    codex.trail("pause");
    let landing = Gate::default();
    codex.hold_open("pause", &landing);
    let holding = host.orchestrator.hold_continuing_goals();
    until(|| goals(&host).len() == 1).await;
    lease_runs_out(&host).await;
    landing.release();
    holding.await.unwrap();
    host.settle().await.unwrap();
    // A pause given up at its deadline is adopted once it lands, on the effect queue: the release then runs behind it.
    immediate().await;
    host.settle().await.unwrap();
    assert_eq!(goal_of(&host, THREAD)["status"], "active", "the fold never heard of the pause");
    assert_eq!(goals(&host), ["pause", "resume"], "resumed all the same");
    assert!(host.adapter.goal_command_options.borrow().last().unwrap().only_if_paused);
    assert!(!held(&host));
    assert!(resume_failed_rows(&host).is_empty());
    assert_eq!(continuing(&host, THREAD), Some(true));
    host.stop().await.unwrap();
}

/// The marking pass a callback of the stand-in began.
type Marking = Rc<RefCell<Option<Promise<Result<Vec<String>>>>>>;
/// The stop's teardown reaches the stand-in as it is asked to pause: Codex paused the goal, and the connection closed before the reply was read.
fn stop_cuts_the_pause_short(host: &TestHost, codex: &Rc<FakeCodexGoals>) -> Marking {
    let marking: Marking = Rc::default();
    let (host, goals, begun) = (host.clone(), codex.clone(), marking.clone());
    codex.set_during(move |kind, _| {
        if kind == "pause" {
            goals.set_provider("paused");
            *begun.borrow_mut() = Some(host.orchestrator.mark_threads_for_continuation());
        }
        async move { if kind == "pause" { Err(Error::new("the provider connection closed")) } else { Ok(()) } }
    });
    marking
}
/// The marking pass begins while the provider answers a resume.
fn stop_begins_during_the_resume(host: &TestHost, codex: &FakeCodexGoals) -> Marking {
    let marking: Marking = Rc::default();
    let (host, begun) = (host.clone(), marking.clone());
    codex.set_during(move |kind, _| {
        if kind == "resume" {
            *begun.borrow_mut() = Some(host.orchestrator.mark_threads_for_continuation());
        }
        async { Ok(()) }
    });
    marking
}
async fn marked_by(marking: &Marking) -> Vec<String> {
    let begun = marking.borrow().clone().expect("the stop began");
    begun.await.unwrap()
}

/// "a stop that cuts the hold's pause short keeps the thread held; aborted, the lease's end asks the provider"
#[rt::test(paused)]
async fn a_stop_that_cuts_the_holds_pause_short_keeps_the_thread_held() {
    let (host, codex) = continuing_goal(BETWEEN_TURNS).await;
    let marking = stop_cuts_the_pause_short(&host, &codex);
    assert_eq!(hold(&host).await, [THREAD], "counted as held");
    let marked = marked_by(&marking).await;
    assert!(held(&host), "the mark stays: the pause may have landed");
    assert!(held_rows(&host, THREAD).is_empty(), "no row: nobody knows whether it did");

    codex.during.take();
    host.orchestrator.clear_continuation_markers(&marked).await.unwrap();
    clock_from(&host).at(120_000).await;
    assert_eq!(goals(&host), ["pause", "resume"]);
    assert!(host.adapter.goal_command_options.borrow().last().unwrap().only_if_paused);
    assert!(!held(&host));
    host.stop().await.unwrap();
}

/// "a release still queued when a stop begins resumes nothing and keeps the mark"
#[rt::test(paused)]
async fn a_release_still_queued_when_a_stop_begins_resumes_nothing_and_keeps_the_mark() {
    let (host, _) = held_goal().await;
    // The thread's effect queue is busy (the user's next message is being sent) when the lease runs out, so the release waits behind it.
    let sending = gate_send(&host, THREAD);
    command(&host, THREAD, "turn", json!({ "input": "one more thing" })).await.unwrap();
    until(|| sending.reached()).await;
    lease_runs_out(&host).await;
    // …and the handover begins before it gets its turn, with the Codex child already gone, so a release that ran anyway would start a new one.
    mark(&host).await;
    end_session(&host).await;
    sending.release();
    host.settle().await.unwrap();
    assert_eq!(goals(&host), ["pause"], "the next host owes the resume");
    assert_eq!(count(&host, ScriptedCallKind::StartSession), 1, "no child is started while the host stops");
    assert!(held(&host));
    host.stop().await.unwrap();
    assert!(held(&host), "and the stop's own head saves carry it");
}

/// "a stop that begins while the provider answers the release keeps the mark"
#[rt::test(paused)]
async fn a_stop_that_begins_while_the_provider_answers_the_release_keeps_the_mark() {
    let (host, codex) = held_goal().await;
    let marking = stop_begins_during_the_resume(&host, &codex);
    clock_from(&host).at(120_000).await;
    marked_by(&marking).await;
    assert_eq!(goals(&host), ["pause", "resume"]);
    assert!(held(&host), "the session is the one the stop kills: the next host owes it");
    host.stop().await.unwrap();
    assert!(held(&host));
}

/// "a stop under way suspends the lease; an aborted stop brings it back"
#[rt::test(paused)]
async fn a_stop_under_way_suspends_the_lease_and_an_aborted_stop_brings_it_back() {
    let (host, _) = held_goal().await;
    let marked = mark(&host).await;
    assert!(held(&host), "the handover leaves the hold's mark as it is");
    clock_from(&host).at(120_000).await;
    assert_eq!(goals(&host), ["pause"], "the next host owes the resume, not this one");
    assert!(held(&host));

    // The stop is aborted: this host lives on, and the lease that ran out meanwhile is released at once.
    host.orchestrator.clear_continuation_markers(&marked).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(goals(&host), ["pause", "resume"]);
    assert!(!held(&host));
    host.stop().await.unwrap();
}

// The user's own action takes a hold back

/// "/goal pause: the hold goes, nothing is resumed, and the goal stays paused"
#[rt::test(paused)]
async fn goal_pause_takes_the_hold_and_the_goal_stays_paused() {
    let (host, _) = held_goal().await;
    say(&host, THREAD, "/goal pause").await;
    assert_eq!(goals(&host), ["pause", "pause"], "the command ran as usual");
    assert!(!held(&host));
    assert_eq!(continuing(&host, THREAD), Some(false), "a paused goal of the user's own");
    assert!(hold(&host).await.is_empty());
    clock_from(&host).at(120_000).await;
    assert_eq!(goals(&host), ["pause", "pause"], "the lease's end resumes nothing");
    host.stop().await.unwrap();
}

/// "/goal resume: the goal goes again, renewals leave it alone, and a new lease holds it"
#[rt::test(paused)]
async fn goal_resume_sets_it_going_again_and_only_a_new_lease_holds_it() {
    let (host, _) = held_goal().await;
    say(&host, THREAD, "/goal resume").await;
    assert_eq!(goals(&host), ["pause", "resume"]);
    assert!(!held(&host));
    assert_eq!(goal_of(&host, THREAD)["status"], "active");

    // For the rest of this lease the drain waits for it, as before holds existed.
    assert!(hold(&host).await.is_empty());
    assert_eq!(goals(&host), ["pause", "resume"]);

    // Once the lease has run out, the user's word is forgotten with it.
    clock_from(&host).at(120_000).await;
    assert_eq!(hold(&host).await, [THREAD]);
    assert_eq!(goals(&host), ["pause", "resume", "pause"]);
    host.stop().await.unwrap();
}

/// "a Stop: the hold goes, and the Stop is an ordinary interrupt of the turn it names"
#[rt::test(paused)]
async fn a_stop_takes_the_hold_and_is_an_ordinary_interrupt() {
    let (host, _) = continuing_goal(RUNNING).await;
    assert_eq!(hold(&host).await, [THREAD]);
    run(&host, THREAD, "interrupt", json!({ "turnId": "turn-1" })).await;
    assert_eq!(calls_of(&host.adapter, ScriptedCallKind::InterruptTurn), ["turn-1"]);
    assert_eq!(goals(&host), ["pause"], "no second pause: the goal is paused already");
    assert!(!held(&host));
    // Not held again under this lease, even should the goal go again.
    push_goal(&host, THREAD, goal_set("active", "resumed")).await;
    assert!(hold(&host).await.is_empty());
    host.stop().await.unwrap();
}

/// "a session stop: the hold goes with the session, and nothing is resumed"
#[rt::test(paused)]
async fn a_session_stop_takes_the_hold_with_the_session() {
    let (host, _) = held_goal().await;
    run(&host, THREAD, "session/stop", json!({})).await;
    assert!(!host.adapter.has_session(THREAD));
    assert!(!held(&host));
    assert!(!owed(&host));
    assert_eq!(continuing(&host, THREAD), Some(false));
    clock_from(&host).at(120_000).await;
    assert_eq!(goals(&host), ["pause"]);
    host.stop().await.unwrap();
}

/// "deleting the thread: nothing is held any more, and nothing is resumed"
#[rt::test(paused)]
async fn deleting_the_thread_leaves_nothing_held_and_nothing_resumed() {
    let (host, _) = held_goal().await;
    host.orchestrator.delete_thread(THREAD).await.unwrap();
    assert!(hold(&host).await.is_empty());
    clock_from(&host).at(120_000).await;
    assert_eq!(goals(&host), ["pause"]);
    host.stop().await.unwrap();
}

/// "/goal status reads the goal and keeps the hold: a read must not cancel the promised resume"
#[rt::test(paused)]
async fn goal_status_reads_the_goal_and_keeps_the_hold() {
    let (host, _) = held_goal().await;
    say(&host, THREAD, "/goal status").await;
    assert_eq!(goals(&host), ["pause", "status"]);
    assert!(held(&host));
    assert_eq!(hold(&host).await, [THREAD]);
    clock_from(&host).at(120_000 * 2).await;
    assert_eq!(goals(&host), ["pause", "status", "resume"]);
    host.stop().await.unwrap();
}

// A held goal's refusals never ask for the pause it has had

/// "/compact while its final turn runs gets the plain refusal: a held goal starts no next turn"
#[rt::test(paused)]
async fn compact_while_its_final_turn_runs_gets_the_plain_refusal() {
    let (host, _) = continuing_goal(RUNNING).await;
    assert_eq!(hold(&host).await, [THREAD]);
    assert_eq!(continuing(&host, THREAD), Some(true));
    let words = "Context compaction is unavailable while a provider turn is running.";
    assert_refused(command(&host, THREAD, "compact", json!({})).await, "COMPACTION_UNAVAILABLE", words);
    assert_refused(command(&host, THREAD, "turn", json!({ "input": "/compact" })).await, "COMPACTION_UNAVAILABLE", words);

    // Waiting was the right advice: the turn ends, none follows it, and the compaction goes ahead, the goal still held for the next host.
    complete_turn(&host, THREAD).await;
    run(&host, THREAD, "compact", json!({})).await;
    assert_eq!(count(&host, ScriptedCallKind::Compact), 1);
    assert!(held(&host));
    host.stop().await.unwrap();
}

/// "taken back with /goal pause, as the refusal advises, the goal stays paused and the switch applies"
#[rt::test(paused)]
async fn taken_back_with_goal_pause_the_goal_stays_paused_and_the_switch_applies() {
    let (host, _) = held_goal().await;
    assert_refused(set_identity(&host, THREAD, to_acc2()).await, "COMMAND_REJECTED", HELD_SWITCH_REFUSAL);
    say(&host, THREAD, "/goal pause").await;
    assert!(!held(&host), "the pause is the user's own now: nothing resumes it");
    assert_eq!(goal_of(&host, THREAD), ship_it("paused", false));
    set_identity(&host, THREAD, to_acc2()).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(head(&host, THREAD).account_id, "acc2");

    // The next message restarts the session under the new account and takes the goal along, still paused, for the user to resume there.
    say(&host, THREAD, "carry on").await;
    let start = to_value(&host.adapter.last_start().unwrap());
    assert_eq!(start["carryGoal"], true);
    assert_eq!(start["knownGoal"], json!({ "objective": "ship it", "status": "paused" }));
    host.stop().await.unwrap();
}

/// "a held goal the host has set going again is no longer held: the pause advice is back"
#[rt::test(paused)]
async fn a_held_goal_the_host_has_set_going_again_is_no_longer_held() {
    let host = resumed_with_update_trailing().await;
    assert_eq!(continuing(&host, THREAD), Some(true));
    assert_refused(set_identity(&host, THREAD, to_acc2()).await, "COMMAND_REJECTED", CONTINUING_SWITCH_REFUSAL);
    host.stop().await.unwrap();
}

// a busy account switch of a held goal

fn busy_switch(host: &TestHost) -> Promise<Result<SetThreadIdentityResponse>> {
    let mut request = to_acc2();
    request["busySwitch"] = json!(true);
    set_identity(host, THREAD, request)
}

/// "switches at once, keeps the hold for the next host, and still refuses what the stop cannot clear"
#[rt::test(paused)]
async fn a_busy_switch_switches_at_once_and_keeps_the_hold_for_the_next_host() {
    let (host, _) = continuing_goal(RUNNING).await;
    assert_eq!(hold(&host).await, [THREAD]);
    // Its final turn still runs: the busy switch lifts the goal refusals only.
    let words = "Wait for the agent to finish the current turn before switching accounts.";
    assert_eq!(refusal(busy_switch(&host).await).message, words);
    complete_turn(&host, THREAD).await;
    busy_switch(&host).await.unwrap();
    host.settle().await.unwrap();
    assert_eq!(head(&host, THREAD).account_id, "acc2");
    assert!(held(&host), "the hold stays on meta.json: the next host resumes the goal");
    assert_eq!(continuing(&host, THREAD), Some(true));
    assert_eq!(count(&host, ScriptedCallKind::InterruptTurn), 0, "nothing was stopped");
    host.stop().await.unwrap();
}

/// "the head read tells the daemon what the summary cannot: a running compaction, a goal the Stop pauses"
#[rt::test(paused)]
async fn the_head_read_tells_the_daemon_what_the_summary_cannot() {
    let (host, _) = continuing_goal(BETWEEN_TURNS).await;
    let read = async || host.orchestrator.read_thread_head(THREAD, ThreadHeadQuery::default()).await.unwrap();
    let head = read().await;
    assert!(head.goal_continues_across_turns);
    assert!(!head.compacting);
    // Hold the compaction open inside the adapter call.
    let compacting = gate_compact(&host);
    command(&host, THREAD, "compact", json!({})).await.unwrap();
    assert!(read().await.compacting);
    compacting.release();
    host.settle().await.unwrap();
    assert!(!read().await.compacting);
    host.stop().await.unwrap();
}

/// "a goal still going on — active, or just set going again — is refused even for a busy switch"
#[rt::test(paused)]
async fn a_goal_still_going_on_is_refused_even_for_a_busy_switch() {
    let (host, codex) = continuing_goal(BETWEEN_TURNS).await;
    assert_refused(busy_switch(&host).await, "COMMAND_REJECTED", CONTINUING_SWITCH_REFUSAL);
    hold(&host).await;
    // The lease runs out and the host sets the goal going again; Codex's own update trails.
    codex.trail("resume");
    clock_from(&host).at(120_000).await;
    assert!(!held(&host));
    assert_eq!(continuing(&host, THREAD), Some(true));
    assert_refused(busy_switch(&host).await, "COMMAND_REJECTED", CONTINUING_SWITCH_REFUSAL);
    assert_eq!(head(&host, THREAD).account_id, "acc1");
    host.stop().await.unwrap();
}

/// "a goal whose resume is owed after a restart is going on: refused too, its mark kept"
#[rt::test(paused)]
async fn a_goal_whose_resume_is_owed_after_a_restart_is_refused_too() {
    let (first, _) = continuing_goal(BETWEEN_TURNS).await;
    mark(&first).await;
    first.stop().await.unwrap();
    let (next, _) = next_host(&first);
    snapshot(&next, THREAD).await;
    assert_eq!(continuing(&next, THREAD), Some(true), "the resume is owed");
    busy_switch(&next).await.unwrap_err();
    assert_eq!(head(&next, THREAD).account_id, "acc1");
    assert!(owed(&next));
    next.stop().await.unwrap();
}

// The handover, and the next host

fn next_options(first: &TestHost) -> TestHostOptions {
    TestHostOptions { store: Some(first.store.clone()), launch_configs: Some(first.launch_configs.clone()), ..Default::default() }
}
fn next_host(first: &TestHost) -> (TestHost, Rc<FakeCodexGoals>) {
    codex_host_with(next_options(first))
}
/// The old host holds the goal while its turn runs, the turn settles, the drain goes ahead and the handover stops the host. `final_turn` is what the goal
/// did during that last turn, if anything.
async fn held_then_handed_over(final_turn: Option<Value>) -> TestHost {
    let (first, _) = continuing_goal(RUNNING).await;
    assert_eq!(hold(&first).await, [THREAD]);
    if let Some(final_turn) = final_turn {
        push_goal(&first, THREAD, final_turn).await;
    }
    complete_turn(&first, THREAD).await;
    assert!(first.orchestrator.active_turn_thread_ids().is_empty(), "the drain goes ahead");
    mark(&first).await;
    first.stop().await.unwrap();
    first
}
fn provider_order(host: &TestHost) -> Vec<String> {
    call_order(&host.adapter, &[ScriptedCallKind::StartSession, ScriptedCallKind::SendTurn, ScriptedCallKind::GoalCommand])
}
const RESUMED: [&str; 2] = ["startSession", "goalCommand:resume"];
async fn boot(host: &TestHost) {
    host.orchestrator.reconcile().await;
    host.settle().await.unwrap();
}
fn asked_only_if_paused(host: &TestHost) -> Vec<bool> {
    host.adapter.goal_command_options.borrow().iter().map(|options| options.only_if_paused).collect()
}

/// "the next host resumes nothing before its gate opens: never on the readiness path"
#[rt::test(paused)]
async fn the_next_host_resumes_nothing_before_its_gate_opens() {
    let first = held_then_handed_over(None).await;
    let (next, _) = codex_host_with(TestHostOptions { open_gate: Some(false), ..next_options(&first) });
    boot(&next).await;
    assert!(provider_order(&next).is_empty(), "the reconcile only collects it");
    assert!(held(&next), "still owed");
    next.orchestrator.open_gate();
    next.settle().await.unwrap();
    assert_eq!(provider_order(&next), RESUMED);
    assert!(!held(&next));
    next.stop().await.unwrap();
}

/// "the next host resumes the session, THEN the goal — and clears both marks"
#[rt::test(paused)]
async fn the_next_host_resumes_the_session_then_the_goal_and_clears_both_marks() {
    let first = held_then_handed_over(None).await;
    let (next, _) = next_host(&first);
    // Loaded but not resumed yet: the gap reads as work, not as finished.
    snapshot(&next, THREAD).await;
    assert!(!next.adapter.has_session(THREAD));
    assert_eq!(goal_of(&next, THREAD), ship_it("paused", true));

    boot(&next).await;
    assert_eq!(provider_order(&next), RESUMED, "never a turn");
    assert_eq!(asked_only_if_paused(&next), [true]);
    let start = to_value(&next.adapter.last_start().unwrap());
    assert_eq!(start["resumeCursor"], json!({ "cursor": "turn-1" }), "the same conversation");
    assert_eq!(start["knownGoal"], json!({ "objective": "ship it", "status": "paused" }));
    assert!(!held(&next));
    assert!(!owed(&next));
    assert_eq!(goal_of(&next, THREAD), ship_it("active", true), "going again, inside the resumed session's grace");
    next.stop().await.unwrap();
}

/// "…and resumes only the session when the goal no longer reads paused"
#[rt::test(paused)]
async fn the_next_host_resumes_only_the_session_when_the_goal_no_longer_reads_paused() {
    for ending in [goal_ended("achieved", "complete"), goal_set("blocked", "blocked")] {
        let first = held_then_handed_over(Some(ending.clone())).await;
        let (next, _) = next_host(&first);
        boot(&next).await;
        assert_eq!(provider_order(&next), ["startSession"], "{ending}");
        assert!(!held(&next), "{ending}");
        next.stop().await.unwrap();
    }
}

/// "keeps the mark when its own stop cuts the session resume short"
#[rt::test(paused)]
async fn keeps_the_mark_when_its_own_stop_cuts_the_session_resume_short() {
    let first = held_then_handed_over(None).await;
    let (next, _) = next_host(&first);
    let start = gate_start(&next);
    next.orchestrator.reconcile().await;
    until(|| start.reached()).await;
    let stopping = next.orchestrator.stop();
    start.release();
    stopping.await.unwrap();
    assert!(!next.adapter.has_session(THREAD), "no provider child outlives the stop");
    assert!(goals(&next).is_empty(), "the goal is not set going under a stopping host");
    assert!(held(&next), "the host after this one owes it");
}

/// "keeps the mark when a stop begins while the goal's resume is answered"
#[rt::test(paused)]
async fn keeps_the_mark_when_a_stop_begins_while_the_goals_resume_is_answered() {
    let first = held_then_handed_over(None).await;
    let (next, codex) = next_host(&first);
    let marking = stop_begins_during_the_resume(&next, &codex);
    boot(&next).await;
    marked_by(&marking).await;
    assert_eq!(goals(&next), ["resume"]);
    assert!(!next.adapter.has_session(THREAD), "the session it started is stopped again");
    assert!(held(&next));
    next.stop().await.unwrap();
    assert!(held(&next), "and still after the stop");
}

/// "a crash while holding leaves the mark, and the next host resumes the goal all the same"
///
/// No handover at all: the host dies mid-turn with the goal held.
#[rt::test(paused)]
async fn a_crash_while_holding_leaves_the_mark() {
    let (first, _) = continuing_goal(RUNNING).await;
    hold(&first).await;
    assert!(held(&first), "written at the pause, not at a stop");
    let (next, _) = next_host(&first);
    boot(&next).await;
    assert_eq!(provider_order(&next), RESUMED);
    assert!(!held(&next));
    assert_eq!(goal_of(&next, THREAD)["status"], "active");
    next.stop().await.unwrap();
}

/// "a crash after the final turn settled is found off meta.json alone, and resumed the same way"
#[rt::test(paused)]
async fn a_crash_after_the_final_turn_settled_is_resumed_the_same_way() {
    let (first, _) = continuing_goal(RUNNING).await;
    hold(&first).await;
    complete_turn(&first, THREAD).await;
    let (next, _) = next_host(&first);
    boot(&next).await;
    assert_eq!(provider_order(&next), RESUMED);
    assert!(!held(&next));
    next.stop().await.unwrap();
}

/// "the user's own goal command before the boot's resume wins over the mark"
#[rt::test(paused)]
async fn the_users_own_goal_command_before_the_boots_resume_wins_over_the_mark() {
    let first = held_then_handed_over(None).await;
    let (next, _) = next_host(&first);
    say(&next, THREAD, "/goal pause").await;
    boot(&next).await;
    assert_eq!(goals(&next), ["pause"], "the paused goal is not set going behind the user's back");
    assert!(!held(&next));
    next.stop().await.unwrap();
}

/// "the user's own session stop before the boot's resume clears the mark"
#[rt::test(paused)]
async fn the_users_own_session_stop_before_the_boots_resume_clears_the_mark() {
    let first = held_then_handed_over(None).await;
    let (next, _) = next_host(&first);
    run(&next, THREAD, "session/stop", json!({})).await;
    boot(&next).await;
    assert!(provider_order(&next).is_empty());
    assert!(!held(&next));
    next.stop().await.unwrap();
}

/// "a thread that cannot be loaded has both marks cleared off meta.json"
#[rt::test(paused)]
async fn a_thread_that_cannot_be_loaded_has_both_marks_cleared() {
    let first = held_then_handed_over(None).await;
    let (next, _) = next_host(&first);
    next.store.overrides.read_events_from.set(Rc::new(|_, _| Promise::resolved(Err(Error::new("the log is unreadable")))));
    boot(&next).await;
    next.settle().await.unwrap();
    assert!(provider_order(&next).is_empty());
    assert!(!held(&next));
    next.stop().await.unwrap();
}

/// "a goal resume that fails on the next host takes the hold's promise back on the timeline"
#[rt::test(paused)]
async fn a_goal_resume_that_fails_on_the_next_host_takes_the_holds_promise_back() {
    let first = held_then_handed_over(None).await;
    let (next, codex) = next_host(&first);
    codex.set_during(|kind, _| async move { if kind == "resume" { Err(Error::new("cannot update goal")) } else { Ok(()) } });
    boot(&next).await;
    assert_eq!(provider_order(&next), RESUMED);
    assert_eq!(resume_failed_rows(&next).len(), 1);
    assert!(!held(&next), "cleared, as §5.5 clears its own");
    assert_eq!(goal_of(&next, THREAD)["status"], "paused");
    next.stop().await.unwrap();
}

/// "a held goal whose session the next host cannot start says so too"
#[rt::test(paused)]
async fn a_held_goal_whose_session_the_next_host_cannot_start_says_so_too() {
    let first = held_then_handed_over(None).await;
    let (next, _) = next_host(&first);
    next.adapter.fail_next(ScriptedFailure::StartSession, Error::new("codex is gone"));
    boot(&next).await;
    assert!(goals(&next).is_empty(), "no session to send a resume to");
    assert_eq!(resume_failed_rows(&next).len(), 1);
    assert!(!held(&next));
    next.stop().await.unwrap();
}

/// "a resume that fails writes no such row: only a held goal was promised one"
///
/// A continuing goal handed over WITHOUT a hold (a manual stop): its mark is `resume_goal_after_restart`, and no row ever promised it anything.
#[rt::test(paused)]
async fn a_resume_that_fails_without_a_hold_writes_no_such_row() {
    let (first, _) = continuing_goal(BETWEEN_TURNS).await;
    mark(&first).await;
    first.stop().await.unwrap();
    assert!(owed(&first));
    let (next, _) = next_host(&first);
    next.adapter.fail_next(ScriptedFailure::StartSession, Error::new("codex is gone"));
    boot(&next).await;
    assert!(resume_failed_rows(&next).is_empty());
    next.stop().await.unwrap();
}

/// "a pause whose update never reached the old host: the next host asks Codex, which holds the goal paused"
///
/// The old host stopped between the pause's reply and its update, so its log still says `active` (the handover marks the goal for too).
#[rt::test(paused)]
async fn a_pause_whose_update_never_reached_the_old_host_the_next_host_asks_codex() {
    let (first, codex) = continuing_goal(BETWEEN_TURNS).await;
    codex.trail("pause");
    assert_eq!(hold(&first).await, [THREAD]);
    mark(&first).await;
    first.stop().await.unwrap();
    assert!(held(&first));

    let (next, codex) = next_host(&first);
    codex.set_provider("paused");
    boot(&next).await;
    assert_eq!(provider_order(&next), RESUMED);
    assert_eq!(asked_only_if_paused(&next), [true]);
    assert!(!held(&next));
    assert!(!owed(&next));
    assert!(resume_failed_rows(&next).is_empty());
    next.stop().await.unwrap();
}

/// "a stop that cuts the hold's pause short hands the mark over, and the next host asks Codex"
#[rt::test(paused)]
async fn a_stop_that_cuts_the_holds_pause_short_hands_the_mark_over() {
    let (first, codex) = continuing_goal(BETWEEN_TURNS).await;
    let marking = stop_cuts_the_pause_short(&first, &codex);
    hold(&first).await;
    marked_by(&marking).await;
    first.stop().await.unwrap();
    assert!(held(&first), "carried by the stop's saves");

    let (next, codex) = next_host(&first);
    codex.set_provider("paused");
    boot(&next).await;
    assert_eq!(provider_order(&next), RESUMED);
    assert!(!held(&next));
    next.stop().await.unwrap();
}

/// "a crash after the mark but before the pause leaves a mark the next host clears safely"
///
/// The hold writes its mark FIRST: a host that dies between it and the pause leaves a mark on a goal Codex still runs. The next host resumes the session
/// and asks Codex to resume the goal only if it holds it paused; it does not: nothing is set, Codex continues the goal by itself, and the mark goes.
#[rt::test(paused)]
async fn a_crash_after_the_mark_but_before_the_pause_leaves_a_mark_the_next_host_clears_safely() {
    let (first, codex) = continuing_goal(BETWEEN_TURNS).await;
    codex.hold_open("pause", &Gate::default());
    first.orchestrator.hold_continuing_goals().detach();
    until(|| goals(&first).len() == 1).await;
    // The host dies here: the pause never reached Codex.
    assert!(held(&first));

    let (next, _) = next_host(&first);
    boot(&next).await;
    assert_eq!(provider_order(&next), RESUMED, "the session comes back, and Codex is asked");
    assert_eq!(asked_only_if_paused(&next), [true], "only if it holds the goal paused");
    assert!(!held(&next));
    assert!(resume_failed_rows(&next).is_empty(), "nothing failed");
    assert_eq!(goal_of(&next, THREAD), ship_it("active", true));
    next.stop().await.unwrap();
}

// A held goal idle behind other work is let go of

/// A goal held between its turns while goals were the last thing in the way; then another thread's own turn starts, and the daemon keeps renewing.
struct BehindOtherWork {
    host: TestHost,
    start: i64,
}
async fn held_behind_other_work() -> BehindOtherWork {
    let (host, _) = held_goal().await;
    user_turn_elsewhere(&host).await;
    BehindOtherWork { start: now_ms(&host), host }
}
impl BehindOtherWork {
    fn set_clock(&self, ms: i64) {
        self.host.clock.set(self.start + ms);
    }
    /// A renewal `ms` after that other work began.
    async fn at(&self, ms: i64) -> Vec<String> {
        self.set_clock(ms);
        let held = hold(&self.host).await;
        self.host.settle().await.unwrap();
        held
    }
}
const IDLE_MS: i64 = 180_000;

/// "is let go of after three minutes behind other work — not before — and held again once goals are last"
#[rt::test(paused)]
async fn a_held_goal_is_let_go_of_after_three_minutes_behind_other_work() {
    let behind = held_behind_other_work().await;
    let host = &behind.host;
    assert_eq!(behind.at(0).await, [THREAD], "its idle clock starts");
    assert_eq!(behind.at(IDLE_MS - 1).await, [THREAD]);
    assert_eq!(goals(host), ["pause"], "a short wait causes no pause/resume churn");

    behind.at(IDLE_MS).await;
    assert_eq!(goals(host), ["pause", "resume"], "let go of: the goal goes on");
    assert!(!held(host), "both marks go, as at the lease's end");
    assert_eq!(goal_of(host, THREAD)["status"], "active");
    assert!(behind.at(IDLE_MS + 1).await.is_empty(), "not held again while the other work runs");

    // A HOST release bars nothing: goals the last thing in the way again, it is held again.
    complete_turn(host, OTHER).await;
    assert_eq!(behind.at(IDLE_MS + 2).await, [THREAD]);
    assert_eq!(goals(host), ["pause", "resume", "pause"]);
    assert_eq!(held_rows(host, THREAD).len(), 2);
    host.stop().await.unwrap();
}

/// "its clock restarts when the held thread runs a turn of its own"
#[rt::test(paused)]
async fn its_idle_clock_restarts_when_the_held_thread_runs_a_turn_of_its_own() {
    let behind = held_behind_other_work().await;
    let host = &behind.host;
    behind.at(0).await;
    // Halfway, the user sends the held thread a quick message, answered between two renewals.
    behind.set_clock(IDLE_MS / 2);
    say(host, THREAD, "quick question").await;
    complete_turn(host, THREAD).await;
    assert_eq!(behind.at(IDLE_MS).await, [THREAD], "idle only since that turn settled");
    assert_eq!(goals(host), ["pause"]);

    // A turn still running at a renewal has no clock at all.
    behind.set_clock(IDLE_MS + 1000);
    say(host, THREAD, "and another").await;
    assert_eq!(behind.at(2 * IDLE_MS).await, [THREAD]);
    complete_turn(host, THREAD).await;
    assert_eq!(behind.at(2 * IDLE_MS + 1).await, [THREAD], "starts afresh here");
    assert_eq!(behind.at(3 * IDLE_MS).await, [THREAD]);
    assert_eq!(goals(host), ["pause"]);
    behind.at(3 * IDLE_MS + 1).await;
    assert_eq!(goals(host), ["pause", "resume"]);
    host.stop().await.unwrap();
}

/// "its clock resets whenever nothing but goals is in the way"
#[rt::test(paused)]
async fn its_idle_clock_resets_whenever_nothing_but_goals_is_in_the_way() {
    let behind = held_behind_other_work().await;
    let host = &behind.host;
    behind.at(0).await;
    complete_turn(host, OTHER).await;
    assert_eq!(behind.at(IDLE_MS - 1).await, [THREAD], "nothing else in the way: clocks cleared");
    user_turn_elsewhere(host).await;
    assert_eq!(behind.at(IDLE_MS).await, [THREAD], "counted afresh from here");
    assert_eq!(behind.at(2 * IDLE_MS - 1).await, [THREAD]);
    assert_eq!(goals(host), ["pause"]);
    behind.at(2 * IDLE_MS).await;
    assert_eq!(goals(host), ["pause", "resume"]);
    host.stop().await.unwrap();
}

/// "a thread's OWN background work is in the way: nothing new is held, and a held goal is let go of"
#[rt::test(paused)]
async fn a_threads_own_background_work_is_in_the_way() {
    let (host, _) = continuing_goal(BETWEEN_TURNS).await;
    let consumed = host.orchestrator.consume(host.adapter.clone());
    // Holdable, but its own background work runs on: a hold would not end it.
    host.adapter.emit(task(&host, THREAD, "agent-1", "task.started"));
    background_work_on(&host, THREAD).await;
    assert!(hold(&host).await.is_empty());
    assert!(goals(&host).is_empty());
    host.adapter.emit(task(&host, THREAD, "agent-1", "task.completed"));
    no_background_work(&host).await;
    assert_eq!(hold(&host).await, [THREAD]);

    // Held, then its own background work starts: the goal idles behind it.
    host.adapter.emit(task(&host, THREAD, "agent-2", "task.started"));
    background_work_on(&host, THREAD).await;
    assert_eq!(hold(&host).await, [THREAD]);
    host.clock.advance(IDLE_MS);
    hold(&host).await;
    host.settle().await.unwrap();
    assert_eq!(goals(&host), ["pause", "resume"]);
    assert!(!held(&host));
    host.stop().await.unwrap();
    consumed.await;
}

// Races between the user and a hold

/// "a user pause racing a hold queued behind it wins: the hold does nothing"
#[rt::test(paused)]
async fn a_user_pause_racing_a_hold_queued_behind_it_wins() {
    let (host, codex) = continuing_goal(BETWEEN_TURNS).await;
    user_turn_elsewhere(&host).await;
    assert!(hold(&host).await.is_empty(), "the lease runs, the other turn in the way");

    // The goal thread's effect queue is busy (the user's next message is being sent) when the user pauses the goal; Codex's own `paused` update will
    // trail the reply.
    let sending = gate_send(&host, THREAD);
    command(&host, THREAD, "turn", json!({ "input": "one more thing" })).await.unwrap();
    until(|| sending.reached()).await;
    codex.trail("pause");
    command(&host, THREAD, "turn", json!({ "input": "/goal pause" })).await.unwrap();

    // The other turn settles, and the next renewal decides on a fold that still reads `active`: a hold is queued BEHIND the user's pause.
    session_set(&host, OTHER, json!({ "status": "ready", "activeTurnId": null })).await;
    let holding = host.orchestrator.hold_continuing_goals();
    sending.release();
    assert!(holding.await.unwrap().is_empty());
    host.settle().await.unwrap();

    assert_eq!(goals(&host), ["pause"], "the user's own pause, and no other");
    assert!(!held(&host));
    assert!(held_rows(&host, THREAD).is_empty(), "no promise to resume a goal the user paused");
    // The trailing update lands: the goal is the user's, paused, and stays so.
    push_goal(&host, THREAD, goal_set("paused", "paused")).await;
    assert_eq!(continuing(&host, THREAD), Some(false));
    assert!(hold(&host).await.is_empty());
    host.stop().await.unwrap();
}

/// "a pause that lands after its deadline is adopted as a hold — mark, then row"
#[rt::test(paused)]
async fn a_pause_that_lands_after_its_deadline_is_adopted_as_a_hold() {
    let (host, codex) = continuing_goal(BETWEEN_TURNS).await;
    let landing = Gate::default();
    codex.hold_open("pause", &landing);
    let holding = host.orchestrator.hold_continuing_goals();
    until(|| goals(&host).len() == 1).await;
    rt::time::advance(1_500).await;
    assert!(holding.await.unwrap().is_empty(), "given up on in time");
    assert!(!held(&host), "and its mark with it");

    // Codex answers after all: a goal it paused must not be left unmarked.
    landing.release();
    until(|| held(&host)).await;
    host.settle().await.unwrap();
    assert_eq!(held_rows(&host, THREAD).len(), 1);
    assert_eq!(goal_of(&host, THREAD)["status"], "paused");
    assert_eq!(hold(&host).await, [THREAD], "held after all");
    host.stop().await.unwrap();
}

// No finished window after the host resumes a held goal

/// A held goal the lease's end resumes, Codex's own `active` update still on its way: the fold reads `paused`, yet the goal is going again.
async fn resumed_with_update_trailing() -> TestHost {
    let (host, codex) = held_goal().await;
    codex.trail("resume");
    clock_from(&host).at(120_000).await;
    assert_eq!(goals(&host), ["pause", "resume"]);
    assert!(!held(&host), "the marks are gone");
    host
}

/// "reads continuing while the fold still says paused — no finished stamp, no push"
#[rt::test(paused)]
async fn a_resumed_goal_reads_continuing_while_the_fold_still_says_paused() {
    let host = resumed_with_update_trailing().await;
    assert_eq!(goal_of(&host, THREAD), ship_it("paused", true));
    // …and only through the grace: an update that never comes is not work forever.
    host.clock.advance(60_000);
    assert_eq!(continuing(&host, THREAD), Some(false));
    host.stop().await.unwrap();
}

/// "a Stop in that moment still pauses the goal: Codex would start its next turn once its update lands"
#[rt::test(paused)]
async fn a_stop_in_that_moment_still_pauses_the_goal() {
    let host = resumed_with_update_trailing().await;
    run(&host, THREAD, "interrupt", json!({})).await;
    assert_eq!(goals(&host), ["pause", "resume", "pause"]);
    assert_eq!(continuing(&host, THREAD), Some(false));
    host.stop().await.unwrap();
}

/// "the user's own /goal resume opens the same moment: working, and a Stop in it pauses"
#[rt::test(paused)]
async fn the_users_own_goal_resume_opens_the_same_moment() {
    let (host, codex) = continuing_goal(BETWEEN_TURNS).await;
    say(&host, THREAD, "/goal pause").await;
    assert_eq!(goal_of(&host, THREAD)["status"], "paused");
    codex.trail("resume");
    say(&host, THREAD, "/goal resume").await;
    assert_eq!(goal_of(&host, THREAD), ship_it("paused", true), "Codex's own update is still on its way");
    run(&host, THREAD, "interrupt", json!({})).await;
    assert_eq!(goals(&host), ["pause", "resume", "pause"]);
    assert_eq!(continuing(&host, THREAD), Some(false));
    host.stop().await.unwrap();
}

/// "the user's own pause right after ends it"
#[rt::test(paused)]
async fn the_users_own_pause_right_after_ends_it() {
    let host = resumed_with_update_trailing().await;
    assert_eq!(continuing(&host, THREAD), Some(true));
    say(&host, THREAD, "/goal pause").await;
    assert_eq!(continuing(&host, THREAD), Some(false));
    host.stop().await.unwrap();
}
